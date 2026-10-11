//! Drawer visibility and point preservation.

use crate::tui::{strip_ansi, App};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn drawer_toggle_preserves_cursor_and_fold_state() {
    let mut app = App::new(
        "* First\n:PROPERTIES:\n:ID: abc\n:END:\nBody.\n** Child\nChild body.\n",
        Path::new("x.org"),
        80,
        24,
    );
    app.next_heading();
    app.set_fold(Some(true));
    let heading = app.heading_at_cursor().unwrap().offset;
    assert!(!app.view.text.contains(":ID: abc"));
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(strip_ansi(&app.view.text).contains(":ID: abc"));
    assert_eq!(app.heading_at_cursor().unwrap().offset, heading);
    assert!(app.folded.contains(&heading));
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(!app.view.text.contains(":ID: abc"));
}

#[test]
fn drawer_toggle_keeps_selected_source_line_at_screen_row() {
    let source = format!(
        "* COMMENT hidden\nHidden body.\n* First\n:PROPERTIES:\n:ID: abc\n:END:\n{}",
        (0..30)
            .map(|index| format!(" Line {index}.\n"))
            .collect::<String>()
    );
    let mut app = App::new(&source, Path::new("x.org"), 80, 10);
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(17))
            .unwrap(),
    );
    app.top = app.cursor - 3;
    for _ in 0..2 {
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(app.view.source_lines[app.cursor], Some(17));
        assert_eq!(app.cursor - app.top, 3);
    }
}
