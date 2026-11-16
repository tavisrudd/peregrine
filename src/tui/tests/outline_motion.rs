//! Parent, sibling and list navigation, tree movement and preview wheel.

use super::support::{app, narrowing_command};
use crate::tui::eof_max_top;
use crate::tui::keymap::{Command as ViewCommand, Keymap, Resolution};
use crate::tui::motion::{OutlineMotion, PointMotion};
use crate::tui::{App, ViewportPreview, half_page};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn outline_navigation_and_folds_keep_the_selected_heading() {
    let mut app = app();
    app.next_heading();
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    app.up_entry();
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    app.set_fold(Some(true));
    assert!(app.view.text.contains("First ⤷"));
    assert!(!app.view.text.contains("Child"));
    app.set_fold(Some(false));
    assert!(app.view.text.contains("Child"));
    narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
    app.key(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT));
    assert_eq!(app.view.headings.len(), 3);
}

#[test]
fn up_from_content_visits_its_heading_before_the_parent() {
    let mut app = app();
    app.next_heading();
    app.move_point(1);
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");

    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.cursor, app.heading_at_cursor().unwrap().row);
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");

    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.cursor, app.heading_at_cursor().unwrap().row);
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
}

#[test]
fn up_from_zoom_root_reveals_and_zooms_to_parent() {
    let mut app = app();
    app.next_heading();
    app.zoom_content().unwrap();
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    assert_eq!(app.content_range().0, app.cursor);

    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    assert_eq!(
        app.narrowed_to,
        Some(app.heading_at_cursor().unwrap().offset)
    );
    assert_eq!(app.content_range().0, app.cursor);
    assert!(app.content_range().1 > app.cursor + 1);
}

#[test]
fn sibling_navigation_skips_children_and_stays_within_parent() {
    let source = "* Parent\n** First\n*** Grandchild\n** Second\nSecond body.\n*** Other grandchild\n* Elsewhere\n** Unrelated\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.next_heading();
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
    app.move_point(1);
    app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
}

#[test]
fn bracket_navigation_prefers_list_items_then_headings() {
    let source = "* First\n- one\n  wrapped text\n- two\n  - nested\n- three\n\n* Second\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.move_point(1);
    // The first item's continuation line joins its row, so each row is
    // read by the source line it starts on.
    let line = |app: &App| app.view.source_first_lines[app.cursor];
    assert_eq!(line(&app), Some(2));
    assert_eq!(app.view.source_lines[app.cursor], Some(3));
    app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(line(&app), Some(4));
    app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(line(&app), Some(5));
    app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(line(&app), Some(6));
    app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert_eq!(line(&app), Some(5));
    app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
}

#[test]
fn tree_h_and_l_skip_children_to_sibling_headings() {
    let source =
        "* Parent\n** First\n*** Grandchild\n** Second\n*** Other grandchild\n* Elsewhere\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    app.tree_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    app.tree_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    app.tree_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
    app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 5);
}

#[test]
fn tree_u_moves_to_parent_heading() {
    let source = "* Parent\n** Child\n*** Grandchild\n** Sibling\n* Elsewhere\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 12);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
    app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
    app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
    assert!(app.tree_only());
}

#[test]
fn named_endpoints_select_document_tree_search_results() {
    use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
    let source = (0..4)
        .map(|index| format!("* Entry {index} needle\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("tree.org"), 80, 20);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for ch in "needle".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.wait_tree_labels();
    assert_eq!(app.tree_search().unwrap().matches.len(), 4);
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::TreeSearch],
        &[],
    );
    let mut press = |app: &mut App, code, command| {
        assert_eq!(
            map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
            Resolution::Command(command)
        );
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        app.tree_key(key);
    };
    press(&mut app, KeyCode::Home, Command::SelectionStart);
    assert_eq!(app.tree_search().unwrap().selected, 0);
    press(&mut app, KeyCode::End, Command::SelectionEnd);
    assert_eq!(app.tree_search().unwrap().selected, 3);
}

#[test]
fn tree_pages_edges_recentre_and_wheel_use_the_list_rules() {
    let source = (0..60)
        .map(|index| format!("* Heading {index}\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    let height = app.viewport_height();
    let press = |app: &mut App, code| {
        app.tree_key(KeyEvent::new(code, KeyModifiers::NONE));
        let tree = app.tree_cache.as_ref().unwrap();
        (tree.cursor, tree.top)
    };
    assert_eq!(press(&mut app, KeyCode::PageDown), (half_page(height), 0));
    assert_eq!(
        press(&mut app, KeyCode::Char(' ')),
        (half_page(height) + height, height)
    );
    // The end fills the window, flush with the last row.
    assert_eq!(press(&mut app, KeyCode::End), (59, 60 - height));
    assert_eq!(press(&mut app, KeyCode::Home), (0, 0));
    // `C-l` stops short of the end, then cycles middle, top, bottom.
    press(&mut app, KeyCode::End);
    let recenter = |app: &mut App| {
        app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        app.tree_cache.as_ref().unwrap().top
    };
    assert_eq!(recenter(&mut app), 60 - height);
    press(&mut app, KeyCode::Home);
    for _ in 0..30 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(recenter(&mut app), 30 - height / 2);
    assert_eq!(recenter(&mut app), 30);
    press(&mut app, KeyCode::Up);
    assert_eq!(
        recenter(&mut app),
        29 - height / 2,
        "a key restarts the cycle"
    );
    // The wheel scrolls the list and drags the selection at the edge.
    let wheel = |app: &mut App, kind| {
        app.tree_mouse(MouseEvent {
            kind,
            column: 0,
            row: 3,
            modifiers: KeyModifiers::NONE,
        });
        let tree = app.tree_cache.as_ref().unwrap();
        (tree.cursor, tree.top)
    };
    press(&mut app, KeyCode::Home);
    assert_eq!(wheel(&mut app, MouseEventKind::ScrollDown), (1, 1));
    // A tree that fits moves its selection with the wheel.
    let mut short = App::new("* One\n* Two\n* Three\n", Path::new("y.org"), 80, 24);
    short.enter_tree();
    assert_eq!(wheel(&mut short, MouseEventKind::ScrollDown), (1, 0));
}

#[test]
fn document_edges_and_page_keys_share_the_window_rules() {
    let source = (0..80)
        .map(|index| format!("* Heading {index}\nBody {index}.\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 80, 20);
    let viewport = app.viewport_height();
    let end = app.content_range().1;
    app.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    assert_eq!(app.cursor, end - 1);
    assert_eq!(app.top, eof_max_top(0, end, viewport));
    assert_eq!(app.buffer.marks().len(), 1, "End leaves a mark");
    app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!((app.cursor, app.top), (0, 0));
    app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    // A page from the top: the header covers the logical row above the
    // first drawn one, which is point's.
    assert_eq!(
        (app.cursor, app.frame_layout().content_top(app.top)),
        (viewport, viewport)
    );
    app.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.cursor, viewport - half_page(viewport));
    // `C-l` cycles middle, top, bottom and restarts after another key.
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    let middle = app.top;
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    // Point on the first drawn row, below the header.
    assert_eq!(app.frame_layout().content_top(app.top), app.cursor);
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    assert_eq!(app.top, middle);
}

#[test]
fn named_half_page_commands_match_document_page_keys() {
    let event_for = |key, command| {
        let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        assert_eq!(keymap.feed(key), Resolution::Command(command));
        command
    };
    let source = (0..100)
        .map(|index| format!("* Heading {index}\nBody {index}.\n"))
        .collect::<String>();
    let mut alias = App::new(&source, Path::new("paging.org"), 80, 20);
    let mut page_key = App::new(&source, Path::new("paging.org"), 80, 20);
    let down = event_for(
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        ViewCommand::HalfPageDown,
    );
    assert!(alias.named_input_command(down));
    assert!(!page_key.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)));
    assert_eq!((alias.cursor, alias.top), (page_key.cursor, page_key.top));
    assert_eq!(alias.cursor, half_page(alias.viewport_height()));

    let up = event_for(
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        ViewCommand::HalfPageUp,
    );
    assert!(alias.named_input_command(up));
    assert!(!page_key.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)));
    assert_eq!((alias.cursor, alias.top), (page_key.cursor, page_key.top));
    assert_eq!((alias.cursor, alias.top), (0, 0));
}

#[test]
fn preview_keys_and_wheel_move_its_own_rows() {
    let mut app = App::new("* A\nbody\n", Path::new("x.org"), 80, 20);
    app.viewport_preview = Some(ViewportPreview {
        lines: (0..100).map(|index| format!("row {index}")).collect(),
        source_lines: (0..100).map(|index| Some(index + 1)).collect(),
        code_blocks: Vec::new(),
        code_work: Default::default(),
        highlighted_code: Vec::new(),
        source_start: 0,
        first_line: 1,
        point: None,
        source_end: 0,
        render_width: 80,
        cursor: 3,
        top: -2,
        wheel_scrolled: false,
        point_first: false,
        header_end: None,
        meta_points: Vec::new(),
        projection: Default::default(),
    });
    let height = app.viewport_height();
    let at = |app: &App| {
        let preview = app.viewport_preview.as_ref().unwrap();
        (preview.cursor, preview.top, preview.wheel_scrolled)
    };
    // Point keeps its screen row: the top above the first row stays.
    app.preview_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(at(&app), (4, -2, false));
    // TAB is org-cycle, which waits for the stage: it moves nothing.
    assert!(!app.preview_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
    assert_eq!(at(&app), (4, -2, false));
    let preview = app.viewport_preview.as_mut().unwrap();
    preview.cursor = 10;
    preview.top = 10;
    app.preview_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 0,
        row: 3,
        modifiers: KeyModifiers::NONE,
    });
    // With the top at row 10, the wheel drags point along.
    assert_eq!(at(&app), (11, 11, true));
    app.preview_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert_eq!(at(&app).0, 11 + height);
    assert!(!at(&app).2);
}
