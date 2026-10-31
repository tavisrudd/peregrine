//! Narrowing, jump placement and wrapped headings.

use super::support::{app, narrowing_command, outline_offset};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::motion::PointMotion;
use crate::tui::App;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn narrowing_toggle_narrows_then_widens_a_document() {
    let mut app = app();
    app.next_heading();
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    let toggle = ViewCommand::NarrowToSubtreeToggle;
    narrowing_command(&mut app, toggle);
    let child = outline_offset(&app, "Child");
    assert_eq!(app.narrowed_to, Some(child));
    let (start, end) = app.content_range();
    let shown = app.plain_rows()[start..end].join("\n");
    assert!(
        shown.contains("Child") && shown.contains("A berry."),
        "{shown}"
    );
    assert!(
        !shown.contains("First") && !shown.contains("Second"),
        "{shown}"
    );
    // Narrowed, the toggle widens whatever point is on.
    narrowing_command(&mut app, toggle);
    assert_eq!(app.narrowed_to, None);
    assert_eq!(app.content_range(), (0, app.rows().len()));
    // `M-x outline-narrow-to-subtree` narrows even when narrowed, and
    // `widen` widens.
    narrowing_command(&mut app, ViewCommand::NarrowToSubtree);
    narrowing_command(&mut app, ViewCommand::NarrowToSubtree);
    assert_eq!(app.narrowed_to, Some(child));
    narrowing_command(&mut app, ViewCommand::Widen);
    assert_eq!(app.narrowed_to, None);
    // Above the first heading there is nothing to narrow to.
    let mut app = App::new("Preamble.\n* Heading\n", Path::new("x.org"), 80, 24);
    narrowing_command(&mut app, toggle);
    assert_eq!(app.narrowed_to, None);
    assert_eq!(app.echo_message.as_deref(), Some("No heading at point"));
}

#[test]
fn narrowing_toggle_from_the_tree_narrows_to_the_selection_and_widens() {
    let mut app = app();
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let toggle = ViewCommand::NarrowToSubtreeToggle;
    narrowing_command(&mut app, toggle);
    assert!(!app.tree_only());
    assert_eq!(app.narrowed_to, Some(outline_offset(&app, "Child")));
    // From the tree while narrowed, the toggle widens and leaves it.
    app.enter_tree();
    narrowing_command(&mut app, toggle);
    assert!(!app.tree_only());
    assert_eq!(app.narrowed_to, None);
    assert_eq!(app.content_range(), (0, app.rows().len()));
    // `w` from the tree widens too.
    narrowing_command(&mut app, toggle);
    assert!(app.narrowed_to.is_some());
    app.enter_tree();
    narrowing_command(&mut app, ViewCommand::Widen);
    assert!(!app.tree_only());
    assert_eq!(app.narrowed_to, None);
    assert_eq!(app.content_range(), (0, app.rows().len()));
}

/// A document with a short heading (`Short`, two rows) and a long one
/// (`Long`, taller than any window) between filler.
fn jump_document() -> String {
    let filler = |name: &str| format!("* {name}\n{}", "filler\n\n".repeat(20));
    format!(
        "{}* Short\none line\n* Long\n{}{}",
        filler("Before"),
        "long body\n\n".repeat(30),
        filler("After"),
    )
}

fn heading_row(app: &App, title: &str) -> usize {
    let offset = app
        .outline
        .iter()
        .find(|item| item.path == title)
        .unwrap()
        .offset;
    app.view
        .headings
        .iter()
        .find(|heading| heading.offset == offset)
        .unwrap()
        .row
}

/// Point's row in the contents body as drawn: below the top of the file
/// the header covers the window's first logical row.
fn point_screen_row(app: &App) -> usize {
    app.cursor - app.frame_layout().content_top(app.top)
}

/// Where the placement rule puts a heading: centred when its subtree
/// fits (`fits`), else one fifth down, in a window `rows` tall.
fn placed_row(rows: usize, fits: bool) -> usize {
    if fits {
        rows / 2
    } else {
        rows / 5
    }
}

#[test]
fn a_link_to_a_heading_centres_it_or_puts_a_long_one_one_fifth_down() {
    for (title, fits) in [("Short", true), ("Long", false)] {
        let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(title.to_owned())))
            .unwrap();
        assert_eq!(app.cursor, heading_row(&app, title));
        assert_eq!(
            point_screen_row(&app),
            placed_row(app.viewport_height(), fits),
            "{title}"
        );
    }
}

#[test]
fn sibling_and_parent_motion_in_a_document_place_by_the_jump_rule() {
    let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
    let press = |app: &mut App, ch| app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    let rows = |app: &App| app.viewport_height();
    press(&mut app, 'l');
    assert_ne!(heading_row(&app, "Before"), heading_row(&app, "Short"));
    assert_eq!(app.cursor, heading_row(&app, "Short"));
    assert_eq!(point_screen_row(&app), placed_row(rows(&app), true));
    press(&mut app, 'l');
    assert_eq!(app.cursor, heading_row(&app, "Long"));
    assert_eq!(point_screen_row(&app), placed_row(rows(&app), false));
    press(&mut app, 'h');
    assert_eq!(app.cursor, heading_row(&app, "Short"));
    assert_eq!(point_screen_row(&app), placed_row(rows(&app), true));
    // From inside a section, `u` goes to its own heading, placed too.
    app.move_point(1);
    press(&mut app, 'u');
    assert_eq!(app.cursor, heading_row(&app, "Short"));
    assert_eq!(point_screen_row(&app), placed_row(rows(&app), true));
}

#[test]
fn jump_placement_measures_wrapped_rows() {
    // Three source lines under the heading: they fit at a wide width,
    // but wrap past the window's height at a narrow one.
    let body = "word ".repeat(150);
    let source = format!(
        "* Before\n{}* Wrapped\n{body}\n* After\n{}",
        "filler\n\n".repeat(20),
        "filler\n\n".repeat(20)
    );
    for (width, fits) in [(500, true), (30, false)] {
        let mut app = App::new(&source, Path::new("x.org"), width, 24);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
            "Wrapped".to_owned(),
        )))
        .unwrap();
        assert_eq!(
            point_screen_row(&app),
            placed_row(app.viewport_height(), fits),
            "width {width}"
        );
    }
}

#[test]
fn heading_search_places_its_match_by_the_jump_rule() {
    for (title, fits) in [("Short", true), ("Long", false)] {
        let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        for ch in title.chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.cursor, heading_row(&app, title));
        let searching = app.viewport_height();
        assert_eq!(
            point_screen_row(&app),
            placed_row(searching, fits),
            "{title}"
        );
        // Accepting gives the window its full height, placed again.
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search().is_none());
        assert!(app.viewport_height() > searching);
        assert_eq!(
            point_screen_row(&app),
            placed_row(app.viewport_height(), fits),
            "{title} accepted"
        );
    }
}

#[test]
fn landing_on_a_mark_places_it_by_the_jump_rule() {
    use crate::tui::buffer::LandOnMark;
    for (title, fits) in [("Short", true), ("Long", false)] {
        let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
        app.set_point_row(heading_row(&app, title));
        // Saved with the heading on the window's top row.
        app.top = app.cursor;
        let mark = crate::tui::FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: Path::new("x.org").to_owned(),
            revision: None,
            mark: app.current_mark().unwrap(),
        };
        app.set_point_row(0);
        app.top = 0;
        assert!(app.land_on_mark(&mark));
        assert_eq!(app.cursor, heading_row(&app, title));
        assert_eq!(
            point_screen_row(&app),
            placed_row(app.viewport_height(), fits),
            "{title}"
        );
    }
}

#[test]
fn org_tree_search_places_its_match_by_the_jump_rule() {
    // In the tree a heading's subtree is its child headings' rows.
    let children: String = (0..40).map(|index| format!("** Child {index}\n")).collect();
    let source = format!(
        "{}* Leaf\n* Parent\n{children}{}",
        (0..40)
            .map(|index| format!("* Filler {index}\n"))
            .collect::<String>(),
        (0..40)
            .map(|index| format!("* Tail {index}\n"))
            .collect::<String>(),
    );
    for (query, fits) in [("Leaf", true), ("Parent", false)] {
        let mut app = App::new(&source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        for ch in query.chars() {
            app.tree_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.wait_tree_labels();
        let height = app.viewport_height();
        let tree = app.tree_cache.as_ref().unwrap();
        assert!(pere_text::strip_ansi(&tree.lines[tree.cursor]).contains(query));
        assert_eq!(tree.cursor - tree.top, placed_row(height, fits), "{query}");
    }
}

#[test]
fn a_search_match_in_a_wrapped_heading_lands_on_its_row() {
    let source =
        "* TODO Alpha bravo charlie delta echo foxtrot golf hotel india :tag:\nbody\n* Next\n";
    let view = App::new(source, Path::new("x.org"), 30, 24);
    let row = view
        .plain_rows()
        .iter()
        .position(|line| line.contains("hotel"))
        .unwrap();
    assert!(row > 0, "{:?}", view.plain_rows());
    assert_eq!(view.matches("hotel"), vec![row]);
    assert_eq!(view.view.source_lines[row], Some(1));
    assert_eq!(view.view.headings[0].row, 0);
    // The match's row is the heading's last, with the tag; the body follows.
    assert_eq!(view.view.headings[1].row, row + 2);
}
