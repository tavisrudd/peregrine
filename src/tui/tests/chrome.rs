//! Breadcrumb hover, tree chrome and file names.

use crate::tui::motion::PointMotion;
use crate::tui::App;
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn breadcrumb_hover_text_leaves_with_the_pointer() {
    let source = "* Top\n** Middle\n*** Deep\n".to_owned() + &"body line\n\n".repeat(40);
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    app.move_point(30);
    let (_, hits) = app.breadcrumb(80);
    let Some(hit) = hits.first() else {
        panic!("no breadcrumb");
    };
    let moved = |row, column| MouseEvent {
        kind: MouseEventKind::Moved,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    // header_mouse alone clears it, as the tree and preview modes need.
    app.header_mouse(moved(0, hit.start as u16));
    assert!(app.echo_message.is_some());
    let (_, changed) = app.header_mouse(moved(3, 0));
    assert!(changed);
    assert_eq!(app.echo_message, None);
}

#[test]
fn modeline_label_drops_the_markdown_extension_like_org() {
    let path = "docs/some/very/long/directory/name/README.md";
    assert_eq!(crate::tui::modeline_file_label(path, 6, true), "README");
    let path = "docs/some/very/long/directory/name/notes.org";
    assert_eq!(crate::tui::modeline_file_label(path, 5, true), "notes");
    // A source file keeps it: its mode shows no document.
    let path = "src/some/very/long/directory/name/main.rs";
    assert_eq!(crate::tui::modeline_file_label(path, 6, false), "main.…");
}

#[test]
fn tree_view_uses_compact_header_and_modeline() {
    let source = "#+TITLE: Project review\n* Root\n** Child\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.buffer
        .set_modified_label_for_test(Some("09-26 12:00".to_owned()));
    app.enter_tree();
    // Point starts on the title row, which stands for line 1.
    assert_eq!(app.position_indicator(), "1/3");
    let line = pere_text::strip_ansi(&app.modeline(80));
    assert!(line.contains("x.org"));
    assert!(!line.contains("line "));
    assert!(!line.contains("09-26 12:00"));
    app.exit_tree();
    assert!(!pere_text::strip_ansi(&app.modeline(80)).contains("09-26 12:00"));

    let mut untitled = App::new("* Root\n", Path::new("x.org"), 80, 24);
    untitled.enter_tree();
}

/// The binary searches over the view's headings and the outline find what a
/// linear scan finds, preamble and repeated titles included.
#[test]
fn heading_lookups_by_offset_match_a_linear_scan() {
    let source = "Front matter text.\n* A\nbody\n** Same\nbody\n** Same\n*** Deep\nbody\n* B\n"
        .to_owned()
        + &"* Later\ntext\n".repeat(20);
    for width in [80, 30] {
        let mut app = App::new(&source, Path::new("x.org"), width, 12);
        assert!(app.view.headings.len() > 20);
        for heading in app.view.headings.clone() {
            assert_eq!(
                app.shown_heading(heading.offset).map(|shown| shown.row),
                Some(heading.row)
            );
            assert!(app.shown_heading(heading.offset + 1).is_none());
        }
        for row in 0..app.view.row_count() {
            app.cursor = row;
            let linear = app.heading_at_cursor().and_then(|heading| {
                app.outline
                    .iter()
                    .position(|item| item.offset == heading.offset)
            });
            assert_eq!(app.outline_index_at_cursor(), linear, "row {row}");
        }
    }
}
