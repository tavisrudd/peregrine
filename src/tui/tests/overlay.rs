//! Mode exclusion and panel ownership during rendering.

use crate::tui::{App, Canvas};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn view_modes_exclude_each_other() {
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = App::new("* Root\n** Child\nText\n", Path::new("x.org"), 80, 24);
    assert!(matches!(app.mode, crate::tui::ViewMode::Contents));
    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.search().is_some() && !app.tree_only());
    app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    assert!(matches!(app.mode, crate::tui::ViewMode::Contents));
    app.key(press(KeyCode::Char('t')));
    if !app.tree_only() {
        app.key(press(KeyCode::Char('t')));
    }
    assert!(app.tree_only() && app.search().is_none());
    app.key(press(KeyCode::Char('/')));
    assert!(app.tree_search().is_some());
    // Leaving the tree drops its heading search with it.
    app.exit_tree();
    assert!(matches!(app.mode, crate::tui::ViewMode::Contents));
    assert!(app.tree_search().is_none());
    // Outside the tree there is no heading search to clear.
    app.set_tree_search(None);
    assert!(matches!(app.mode, crate::tui::ViewMode::Contents));
}

#[test]
fn external_menu_owns_footer_space_over_document_search() {
    let mut app = App::new("* Root\n** Child\n", Path::new("x.org"), 80, 24);
    app.start_outline_search();
    app.picker_rows = Some(5);
    assert_eq!(app.viewport_height(), 24 - 2 - 5 - 1);
}

#[test]
fn a_picker_keeps_its_panel_when_the_loading_buffer_renders_again() {
    // `x f` pressed while a large buffer still loads: the next stage
    // (`adopt_stage`) replaces the view, and the window must stay above
    // the picker panel rather than draw its rows and modeline under it.
    let source = "* Root\nBody.\n".repeat(40);
    let path = Path::new("x.org");
    let mut app = App::new(&source, path, 80, 24);
    app.picker_rows = Some(8);
    let viewport = app.viewport_height();
    app.adopt_stage(App::new(&source, path, 80, 24));
    assert_eq!(app.picker_rows, Some(8));
    assert_eq!(app.viewport_height(), viewport);
    let mut canvas = Canvas::new(80, 24);
    app.draw(&mut canvas).unwrap();
    let panel = app.frame_layout().frame_panel();
    for row in panel.prompt.y..24 {
        assert_eq!(canvas.row_text(row).trim_end(), "", "row {row}");
    }
}
