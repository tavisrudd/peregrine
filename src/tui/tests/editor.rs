//! Click-to-source editor coordinates.

use super::support::app;
use crate::document::generated::Region;
use crate::position::{Affinity, SnapshotPosition};
use crate::{document::prepared_text::PreparedPosition, tui::App};
use std::path::Path;

#[test]
fn editor_location_uses_clicked_source_column() {
    let mut view = app();
    let row = view
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(2))
        .unwrap();
    view.set_point_row(row);
    let text = &view.plain_rows()[row];
    let clicked = text.find("banana").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.current_mark().unwrap().source_line, 2);
    assert_eq!(view.editor_origin().unwrap().line_column(), (2, 6));
}

#[test]
fn editor_location_on_a_reflowed_row_names_the_clicked_source_line() {
    let source = "* Notes\nalpha beta\ngamma delta\nepsilon zeta\n";
    let mut view = App::new(source, Path::new("x.org"), 80, 24);
    // The three body lines reflow into one row.
    let row = view
        .plain_rows()
        .iter()
        .position(|line| line.contains("alpha beta gamma"))
        .unwrap();
    view.set_point_row(row);
    let mark_line = view.current_mark().unwrap().source_line;
    assert_eq!(mark_line, 2);
    let text = view.plain_rows()[row].clone();
    let clicked = text.find("delta").unwrap() + 2;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_origin().unwrap().line_column(), (3, 9));
    let clicked = text.find("alpha").unwrap();
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_origin().unwrap().line_column(), (2, 1));
    let clicked = text.find("zeta").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_origin().unwrap().line_column(), (4, 12));
}

#[test]
fn selected_document_editor_location_is_the_point_origin() {
    use crate::tui::buffer::StorePoint;
    let mut view = app();
    let row = view
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(2))
        .unwrap();
    view.set_point_row(row);
    let clicked = view.plain_rows()[row].find("banana").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    let location = view.editor_location().unwrap();
    assert_eq!(
        (location.path.as_path(), location.line, location.column),
        (Path::new("x.org"), 2, 6)
    );
    // The location is point's resolved origin.
    let origin = view.editor_origin().unwrap();
    assert_eq!(origin.line_column(), (location.line, location.column));
}

#[test]
fn selected_source_editor_location_is_the_point_line_and_column() {
    use crate::tui::buffer::StorePoint;
    use crate::tui::frame_state::{Fixture, rust_session};
    let fixture = Fixture::new("editor-location-source");
    let mut runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.source_view.as_mut().unwrap();
    assert!(view.named_input_command(crate::tui::keymap::Command::LineDown));
    runtime.frame.input.admit_controller();
    crate::tui::cursor_dispatch::run(&mut runtime, crate::tui::keymap::Command::ForwardWord, None);
    let view = runtime.navigation.source_view.as_ref().unwrap();
    let location = view.editor_location().unwrap();
    assert_eq!(location.path, fixture.path("arrows.rs"));
    assert_eq!((location.line, location.column), (2, view.editor_column()));
}

/// The editor location of `app`'s point: path, line and column.
fn handoff(app: &App) -> (std::path::PathBuf, usize, usize) {
    use crate::tui::buffer::StorePoint;
    let location = app.editor_location().expect("point has a file location");
    (location.path, location.line, location.column)
}

/// Search `needle` and install the match as point.
fn search_to(app: &mut App, needle: &str) {
    app.start_search(1);
    app.search_mut().unwrap().query = needle.into();
    app.select_search_match(false);
    super::support::settle_document_search(app);
    app.take_search();
}

/// Put point exactly on prepared `byte`, and the cursor on its row.
fn point_at(app: &mut App, byte: usize) -> PreparedPosition {
    let document = app.buffer.prepared_document().clone();
    let position = document.position(byte, Affinity::Before).unwrap();
    app.cursor = app
        .view
        .row_for_position(&document, app.source_byte_base(), &position)
        .unwrap();
    app.point = Some(position.clone());
    position
}

/// The buffer line of prepared `byte`.
fn buffer_line(app: &App, byte: usize) -> usize {
    app.buffer
        .prepared_document()
        .facts()
        .source_line_offsets
        .partition_point(|start| *start <= byte)
}

/// Point without an exact position on the row showing `needle`, then a
/// viewport preview of that row's buffer line: both hand the file line at
/// column 1.
fn line_handoffs(app: &mut App, needle: &str) -> [(std::path::PathBuf, usize, usize); 2] {
    let byte = app.buffer.prepared_document().find(needle).unwrap();
    point_at(app, byte);
    app.point = None;
    let without_point = handoff(app);
    let line = buffer_line(app, byte);
    app.viewport_preview = app.prepare_viewport_preview(app.show_drawers, &app.folded, Some(line));
    let previewed = handoff(app);
    app.viewport_preview = None;
    [without_point, previewed]
}

/// Markdown's projection rewrites heading markers and links, so prepared
/// columns differ from the file's: the editor gets the file's, and the
/// rewritten heading marker keeps its exact source line and column.
#[test]
fn markdown_editor_handoff_names_the_file_line_and_column() {
    let markdown = "# Top\n\nSee [a](b.md) then target here\n\n## Sub λ\n\nbody\n";
    let path = Path::new("handoff.md");
    let mut app = App::new(markdown, path, 100, 30);
    let prepared = app.buffer.prepared_document().prepared_text().to_owned();
    let target = prepared.find("target").unwrap();
    let line_start = prepared[..target].rfind('\n').unwrap() + 1;
    assert_ne!(
        prepared[line_start..target].chars().count(),
        "See [a](b.md) then ".chars().count(),
        "the fixture needs a rewritten column"
    );
    search_to(&mut app, "target");
    // Search leaves point after the match, as isearch does.
    assert_eq!(handoff(&app), (path.to_owned(), 3, 26));
    let marker = prepared.find("Sub λ").unwrap() - 3;
    let position = point_at(&mut app, marker);
    assert_eq!(position.copied_origin().unwrap().line_column(), (5, 1));
    assert_eq!(handoff(&app), (path.to_owned(), 5, 1));
    for location in line_handoffs(&mut app, "target") {
        assert_eq!(location, (path.to_owned(), 3, 1));
    }
    for (markdown, column) in [
        ("## Installation ##\n", 6),
        ("Installation\n------------\n", 3),
    ] {
        let mut app = App::new(markdown, path, 100, 30);
        let byte = app.buffer.prepared_document().find("Installation").unwrap() + 2;
        point_at(&mut app, byte);
        assert_eq!(handoff(&app), (path.to_owned(), 1, column));
    }
}

/// An included member's text hands the member's line and column; the
/// host's text after the include hands the host's own line, not the
/// buffer's; the member heading's re-levelled stars (anchored) hand the
/// member heading's line at column 1; a control character the include
/// sanitizes is anchored to its own byte and hands its real column.
#[cfg(unix)]
#[test]
fn included_editor_handoff_names_each_files_line_and_column() {
    let host = "* Start\nreturn body\n* Results\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format include\n#+END:\n* Peer\npeer omega body\n";
    let member =
        "* COMMENT meta\n:PROPERTIES:\n:GROUPS: C14\n:END:\n* Member\nmember λ alpha te\u{1}xt\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("host.org", host.as_bytes()),
        ("member.org", member.as_bytes()),
    ]);
    let root = std::fs::canonicalize(fixture.path()).unwrap();
    let path = root.join("host.org");
    let resource = crate::resource::ResourceData::from_file(host.as_bytes().to_vec(), None, &path);
    let document = crate::document::OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        &path,
    )
    .unwrap();
    assert!(document.contains("alpha"), "the member is included");
    let mut app = App::from_document(&document, &path, 100, 30);
    let member_path = root.join("member.org");
    search_to(&mut app, "alpha");
    assert_eq!(handoff(&app), (member_path.clone(), 6, 15));
    search_to(&mut app, "omega");
    assert_ne!(
        buffer_line(&app, app.source_point().unwrap().byte()),
        7,
        "the fixture needs host lines that differ from buffer lines"
    );
    assert_eq!(handoff(&app), (path.clone(), 7, 11));
    for location in line_handoffs(&mut app, "omega") {
        assert_eq!(location, (path.clone(), 7, 1));
    }
    let stars = document.find("* Member").unwrap() - 1;
    let position = point_at(&mut app, stars);
    assert!(
        position.copied_origin().is_none(),
        "re-levelled stars are anchored"
    );
    assert_eq!(handoff(&app), (member_path.clone(), 5, 1));
    let control = document.find("alpha te").unwrap() + "alpha te".len();
    let position = point_at(&mut app, control);
    assert!(
        position.copied_origin().is_none(),
        "the control is replaced"
    );
    assert_eq!(handoff(&app), (member_path, 6, 18));
}

/// A viewport preview whose cursor is on a generated metadata row carries
/// that row's own point, and the handoff names the file position that
/// point's text copies (the `#+title:` line), as the window's own point
/// on the row does, rather than the start of a line.
#[test]
fn preview_on_a_metadata_row_hands_the_copied_file_position() {
    use crate::tui::buffer::StorePoint;
    let card = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:  C9001\n:TODO_STATE: STARTED\n:GROUPS:   C1154\n:END:\n#+title: Fixture card\n\n* Context\nBody.\n";
    let path = Path::new("notes/C9001/index.org");
    let mut app = App::new(card, path, 100, 30);
    // Point on the title row's `card`, past the line start.
    let region = app.buffer.prepared_document().generated().unwrap().clone();
    let value = Region::new(&region).title().unwrap().value.0;
    let card_byte = value + "Fixture ".len();
    point_at(&mut app, card_byte);
    app.viewport_preview = app.prepare_viewport_preview(app.show_drawers, &app.folded, None);
    let preview = app.viewport_preview.as_ref().expect("a preview");
    let point = preview
        .point
        .clone()
        .expect("the preview holds a metadata point");
    assert!(
        app.buffer
            .prepared_document()
            .generated()
            .is_some_and(|region| region.contains(point.byte())),
        "the preview point is on a generated row"
    );
    let (line, column) = point.copied_origin().expect("copied text").line_column();
    assert_eq!((line, column), (7, 18), "`card` on the title line");
    let previewed = handoff(&app);
    assert_eq!(previewed, (path.to_owned(), line, column));
    assert!(app.editor_supported());
    app.viewport_preview = None;
    app.point = Some(point);
    assert_eq!(handoff(&app), previewed);
}

#[test]
fn markdown_heading_and_list_marks_keep_exact_source_positions() {
    for (path, text, needle, expected) in [
        ("example.md", "## Heading\n", "Heading", (1, 1)),
        ("example.md", "* item\n", "item", (1, 1)),
    ] {
        let mut view = App::new(text, Path::new(path), 80, 24);
        let row = view
            .plain_rows()
            .iter()
            .position(|row| row.contains(needle))
            .unwrap();
        view.set_point_row(row);
        let mark = view.current_mark().unwrap();
        let origin = mark
            .exact
            .as_ref()
            .and_then(SnapshotPosition::prepared)
            .and_then(|point| point.copied_origin())
            .expect("the mark has an exact source position");
        assert_eq!(origin.line_column(), expected, "{path}");
    }
}

#[test]
fn balanced_markdown_rewrites_do_not_prove_interior_positions() {
    let mut exact = Vec::new();
    for (text, needle) in [
        ("See **bold** and [docs](https://x.org) here.\n", "and"),
        ("Read ~~old~~ then [go](https://z.org) now\n", "then"),
    ] {
        let mut app = App::new(text, Path::new("shift.md"), 80, 24);
        let byte = app.buffer.prepared_document().find(needle).unwrap();
        let point = point_at(&mut app, byte);
        exact.push(point.copied_origin().is_some());
    }
    assert_eq!(exact, [false, false]);
}
