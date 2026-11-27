//! Wheels, candidates and tree double-click.

use crate::tui::keymap::Command as ViewCommand;
use crate::tui::motion::PointMotion;
use crate::tui::{App, Canvas, HEADER_ROWS, first_visible_match};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn mouse_wheel_scrolls_and_candidate_click_selects() {
    let source = format!(
        "* Root\n{}",
        (0..30).map(|n| format!("- item {n}\n")).collect::<String>()
    );
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    // No header at the top of the file: screen row 1 is contents row 1.
    assert!(app.mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    }));
    // One row down, the header appears over the first logical row, and point
    // stays on the first drawn row below it.
    assert_eq!(app.top, 1);
    assert_eq!(app.frame_layout().rects.header.height, HEADER_ROWS);
    assert_eq!(app.cursor, 2);
    assert_eq!(app.screen_row(app.cursor), HEADER_ROWS);
    app.mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: app.screen_row(3) as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.cursor, 3);
    app.start_search(1);
    for ch in "item".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let panel = app.frame_layout().frame_panel();
    let search = app.search().unwrap();
    let first = first_visible_match(
        crate::tui::SearchSelection::match_count(search),
        crate::tui::SearchSelection::selected_index(search),
        app.search_rows(),
    );
    let click = |row: usize| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    // The prompt row is not a result.
    let before = crate::tui::SearchSelection::selected_index(app.search().unwrap());
    app.mouse(click(panel.prompt.y));
    assert_eq!(
        crate::tui::SearchSelection::selected_index(app.search().unwrap()),
        before
    );
    // The first painted result row selects the first visible match.
    app.mouse(click(panel.candidates.y));
    assert_eq!(
        crate::tui::SearchSelection::selected_index(app.search().unwrap()),
        first
    );
    app.mouse(click(panel.candidates.y + 1));
    assert_eq!(
        crate::tui::SearchSelection::selected_index(app.search().unwrap()),
        first + 1
    );
    // The drawn result rows match these rows.
    let mut frame = Canvas::new(app.width, app.height);
    app.draw(&mut frame).unwrap();
    let painted = frame.row_text(panel.candidates.y + 1);
    let selected = app.search().unwrap().occurrences.at(first + 1).unwrap().row;
    assert!(
        painted.contains(app.plain_rows()[selected].trim()),
        "{painted:?} vs {:?}",
        app.plain_rows()[selected]
    );
    app.mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 5,
        row: panel.candidates.y as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        crate::tui::SearchSelection::selected_index(app.search().unwrap()),
        first + 2
    );
}

#[test]
fn tree_wheel_keeps_point_visible() {
    let source = (0..30)
        .map(|index| format!("* Heading {index}\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    app.enter_tree();
    assert!(app.tree_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 1,
        row: HEADER_ROWS as u16,
        modifiers: KeyModifiers::NONE,
    }));
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.top, 1);
    assert_eq!(tree.cursor, 1);
}

#[test]
fn tree_double_click_opens_selected_heading() {
    let mut app = App::new(
        "#+TITLE: Review\n* Root\nRoot body.\n** Child\nBody.\n",
        Path::new("x.org"),
        80,
        12,
    );
    let origin = app.current_mark().unwrap();
    app.enter_tree();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: (HEADER_ROWS + 2) as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.tree_mouse(click));
    assert!(app.tree_only());
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
    app.tree_cache.as_mut().unwrap().repeated_click = true;
    assert!(app.tree_mouse(click));
    assert!(!app.tree_only());
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    assert_eq!(app.buffer.marks().last(), Some(origin.clone()));
    assert!(!app.buffer.marks().active());
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin));

    app.enter_tree();
    let root = MouseEvent {
        row: (HEADER_ROWS + 1) as u16,
        ..click
    };
    app.tree_cache.as_mut().unwrap().repeated_click = false;
    assert!(app.tree_mouse(root));
    app.tree_cache.as_mut().unwrap().repeated_click = true;
    assert!(app.tree_mouse(root));
    assert!(!app.tree_only());
    assert_eq!(app.heading_at_cursor().unwrap().title, "Root");

    app.move_point(1);
    assert_eq!(app.view.source_lines[app.cursor], Some(3));
    app.enter_tree();
    app.tree_cache.as_mut().unwrap().repeated_click = false;
    assert!(app.tree_mouse(root));
    app.tree_cache.as_mut().unwrap().repeated_click = true;
    assert!(app.tree_mouse(root));
    assert_eq!(app.view.source_lines[app.cursor], Some(2));
}

#[test]
fn tree_wheel_moves_selection_when_all_headings_fit() {
    let mut app = App::new(
        "* First\n* Second\n* Third\n",
        Path::new("sample.org"),
        80,
        24,
    );
    app.enter_tree();
    let before = app.tree_cache.as_ref().unwrap().cursor;
    assert!(app.tree_mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 1,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(app.tree_cache.as_ref().unwrap().cursor > before);
}
