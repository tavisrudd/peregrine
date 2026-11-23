use super::*;
use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::mode::LOG_MODE;
use crate::selection::Target;
use crate::tui::buffer::SelectedView;
use crate::tui::frame_state::{Fixture, rust_session, session, show};
use crate::tui::selection::SelectionSession;
use pere_core::mode::MajorMode;

const ORG: &str = "* Top\n:PROPERTIES:\n:ID: top-id\n:END:\n** Child\nbody line\n";
const MARKDOWN: &str = "# Top\n\n## Child\n\nbody line\n";

/// A document view of `text` in a real file `name`, read at `revision`.
fn document_app(
    fixture: &Fixture,
    name: &str,
    mode: &'static MajorMode,
    text: &str,
    revision: Option<&str>,
) -> (App, PathBuf) {
    let path = fixture.path(name);
    std::fs::write(&path, text).unwrap();
    let resource = crate::resource::ResourceData::from_file(
        text.as_bytes().to_vec(),
        revision.map(str::to_owned),
        &path,
    );
    let document = crate::document::OutlineDocument::from_resource(mode, resource, &path).unwrap();
    (App::from_test_document(&document, &path, 100, 30), path)
}

/// Put `app`'s point on the rendered row that shows buffer line `line`.
fn point_on_line(app: &mut App, line: usize) {
    let row = (0..app.view.source_lines.len())
        .find(|row| {
            app.mark_at(*row, 0)
                .is_some_and(|mark| mark.source_line == line)
        })
        .expect("a rendered row shows the line");
    app.set_point_row(row);
}

fn select(
    view: &dyn SelectedView,
    path: &Path,
    revision: Option<&str>,
    mode: &'static MajorMode,
    selections: &mut SelectionSession,
) -> Result<String, String> {
    select_at_point(
        view.selectable(path, revision),
        path,
        "buffer".to_owned(),
        mode,
        Some(selections),
    )
}

/// Point in a rendered Org or Markdown view selects its exact position in
/// the file, with the outline path, the enclosing entry's ID and the line.
#[test]
fn rendered_documents_select_exact_locations_with_their_outline() {
    let fixture = Fixture::new("selectable-documents");
    for (name, mode, text, id) in [
        ("notes.org", &ORG_MODE, ORG, Some("top-id")),
        ("notes.md", &MARKDOWN_MODE, MARKDOWN, None),
    ] {
        let (mut app, path) = document_app(&fixture, name, mode, text, None);
        let line = text.lines().position(|line| line == "body line").unwrap() + 1;
        point_on_line(&mut app, line);
        let mut selections = SelectionSession::new();
        let message = select(&app, &path, None, mode, &mut selections).unwrap();
        assert!(message.starts_with("Selected "), "{message}");
        let Target::Location {
            path: selected,
            hint,
        } = &selections.members()[0].target
        else {
            panic!("point selects a location in {name}");
        };
        assert_eq!(selected, &path);
        assert_eq!(hint.byte, text.find("body line").unwrap());
        let details = &selections.details()[0];
        assert_eq!(details.captured.line_column, Some((line, 1)), "{name}");
        assert_eq!(details.captured.outline_path, ["Top", "Child"], "{name}");
        assert_eq!(details.captured.entry_id.as_deref(), id, "{name}");
        assert_eq!(details.captured.context, "body line");
        assert!(std::ptr::eq(details.captured.mode, mode));
        assert_eq!(details.order, 0);
        assert!(details.annotation.is_none());

        // Selecting again at the same point unselects it.
        let message = select(&app, &path, None, mode, &mut selections).unwrap();
        assert!(message.starts_with("Unselected "), "{message}");
        assert_eq!(selections.len(), 0);
    }
}

/// Buffers without a physical, unrevised file refuse, and the collection
/// stays as it was: a pinned revision, a generated buffer such as `*log*`,
/// and text without a file stamp (what standard input gives).
#[test]
fn buffers_without_an_unrevised_file_refuse() {
    let fixture = Fixture::new("selectable-refusals");
    let mut selections = SelectionSession::new();
    let (app, path) = document_app(&fixture, "pinned.org", &ORG_MODE, ORG, Some("HEAD"));
    assert!(select(&app, &path, Some("HEAD"), &ORG_MODE, &mut selections).is_err());

    let (app, path) = document_app(&fixture, "log.org", &ORG_MODE, ORG, None);
    let refusal = select(&app, &path, None, &LOG_MODE, &mut selections).unwrap_err();
    assert_eq!(refusal, NO_FILE);

    let unstamped = crate::resource::ResourceData::new(ORG.as_bytes().to_vec(), None);
    let document =
        crate::document::OutlineDocument::from_resource(&ORG_MODE, unstamped, &path).unwrap();
    let app = App::from_test_document(&document, &path, 100, 30);
    assert!(select(&app, &path, None, &ORG_MODE, &mut selections).is_err());

    assert_eq!(selections.len(), 0);
    assert!(
        select_at_point(
            app.selectable(&path, None),
            &path,
            String::new(),
            &ORG_MODE,
            None
        )
        .unwrap_err()
        .contains("one result")
    );
}

/// A source view selects point's exact position with its symbol path.
#[test]
fn source_point_selects_a_location_with_its_symbol_path() {
    let fixture = Fixture::new("selectable-source");
    let runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.source_view.as_ref().unwrap();
    let path = runtime.navigation.current_path.clone();
    let mut selections = SelectionSession::new();
    select(
        view,
        &path,
        None,
        &pere_lang::modes::RUST_MODE,
        &mut selections,
    )
    .unwrap();
    let Target::Location { hint, .. } = &selections.members()[0].target else {
        panic!("point selects a location");
    };
    assert_eq!(hint.byte, 0);
    let captured = &selections.details()[0].captured;
    assert_eq!(captured.line_column, Some((1, 1)));
    assert_eq!(captured.outline_path, ["arrows"]);
    assert_eq!(captured.context, "fn arrows() {");
}

/// The selections belong to the session: they survive switching buffers,
/// and the selected window's modeline shows their count.
#[test]
fn selections_survive_buffer_switches() {
    let fixture = Fixture::new("selectable-session");
    let mut runtime = session(&fixture, 100);
    run(&mut runtime);
    assert_eq!(runtime.navigation.selections.len(), 1);
    show(&mut runtime, &fixture, "b.org");
    assert_eq!(runtime.navigation.selections.len(), 1);
    run(&mut runtime);
    assert_eq!(runtime.navigation.selections.len(), 2);
    let paths: Vec<_> = runtime
        .navigation
        .selections
        .members()
        .iter()
        .map(|member| member.target.path().to_owned())
        .collect();
    assert_eq!(paths, [fixture.path("a.org"), fixture.path("b.org")]);
    let orders: Vec<_> = runtime
        .navigation
        .selections
        .details()
        .iter()
        .map(|details| details.order)
        .collect();
    assert_eq!(orders, [0, 1]);
    let details = runtime.navigation.selections.details();
    assert!(details[0].selected_at <= details[1].selected_at);
    let modeline = pere_text::strip_ansi(runtime.navigation.app.modeline_text(100, 2));
    assert!(modeline.ends_with("2 selected"), "{modeline}");
    let modeline = pere_text::strip_ansi(runtime.navigation.app.modeline_text(100, 0));
    assert!(!modeline.contains("selected"), "{modeline}");
}

#[test]
fn symbol_paths_hold_only_enclosing_symbols() {
    let symbol = |line, end_line, depth, name: &str| pere_syntax::outline::Symbol {
        line,
        end_line,
        depth,
        name: name.to_owned(),
        ..Default::default()
    };
    let outline = [
        symbol(1, 3, 0, "first"),
        symbol(2, 2, 1, "inner"),
        symbol(5, 20, 0, "Outer"),
        symbol(6, 8, 1, "done"),
        symbol(9, 15, 1, "method"),
        symbol(10, 10, 2, "closure"),
    ];
    assert_eq!(symbol_path(&outline, 12), ["Outer", "method"]);
    assert_eq!(symbol_path(&outline, 2), ["first", "inner"]);
    assert!(symbol_path(&outline, 4).is_empty());
}
