//! Heading match, picker sizing and landing.

use crate::tui::{App, Orderless, SearchMode};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn heading_search_matches_orderless_terms_including_todo_state() {
    let app = App::new(
        "* TODO xx yy\n* DONE yy xx\n* TODO xx only\n",
        Path::new("x.org"),
        80,
        24,
    );
    assert_eq!(
        app.search_candidates(SearchMode::Headings, "TODO xx yy"),
        vec![0]
    );
    assert_eq!(
        app.search_candidates(SearchMode::Headings, "yy TODO xx"),
        vec![0]
    );
    assert_eq!(
        app.search_candidates(SearchMode::Headings, "xx yy"),
        vec![0, 1]
    );
    assert_eq!(
        app.search_candidates(SearchMode::Lines, "yy TODO xx"),
        vec![0]
    );
    for (query, expected) in [
        ("xx !only", vec![0, 1]),
        ("^xx todo", vec![0, 2]),
        ("^todo", vec![]),
        (",yxd", vec![1]),
        ("~yyt", vec![0]),
        ("&todo", vec![0, 1, 2]),
    ] {
        assert_eq!(
            app.search_candidates(SearchMode::Headings, query),
            expected,
            "{query}"
        );
    }
    let matcher = Orderless::new("TODO x. yy");
    assert_eq!(matcher.ranges("xx yy TODO").len(), 3);
    assert!(!Orderless::new("zz xx").matches("xx yy TODO"));
    assert!(!Orderless::new("fo-ba").matches("foo-bar"));
    assert!(
        Orderless::with_options("fo-ba", crate::search_pattern::QueryOptions::PATH)
            .matches("foo-bar")
    );
    assert!(!Orderless::new("fo-ba").matches("foo qux bar"));
}

#[test]
fn heading_picker_uses_available_height_for_all_eighteen_candidates() {
    let source = (1..=18)
        .map(|index| format!("* Heading {index}\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 100, 40);
    app.start_outline_search();
    assert_eq!(app.search_rows(), 20);
    // At the top of the file the window has no header row.
    assert_eq!(app.viewport_height(), 17);
}

#[test]
fn markdown_uses_shared_heading_folding_and_search_commands() {
    let raw = "# Parent\nintro\n## Child\nneedle\n```md\n# fenced text\n```\n## Sibling\nother\n";
    let mut app = App::new(raw, Path::new("example.md"), 80, 24);
    assert_eq!(app.outline.len(), 3);
    assert_eq!(app.outline[1].path, "Parent / Child");
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    for ch in "Child".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 1);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.search().is_none());
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.folded.contains(&app.outline[1].offset));
    assert!(!app.view.text.contains("needle"));
    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 1);
    assert!(app.view.text.contains("needle"));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.search().is_none());
    app.enter_tree();
    assert_eq!(app.tree_cache.as_ref().unwrap().lines.len(), 3);
}

#[test]
fn space_pages_down_without_folding() {
    let source = format!(
        "* Root\n{}",
        (0..40).map(|n| format!(" Line {n}.\n")).collect::<String>()
    );
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    let page = app.viewport_height();
    app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert_eq!(app.cursor, page);
    assert!(app.folded.is_empty());
    assert!(app.view.text.contains("Line 0."));
}

#[test]
fn heading_search_centers_selected_content_even_near_file_end() {
    let source = (1..=30)
        .map(|index| format!("* Heading {index}\nBody {index}.\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 100, 30);
    app.start_outline_search();
    for ch in "Heading 30".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 1);
    assert_eq!(
        app.cursor - app.frame_layout().content_top(app.top),
        app.viewport_height() / 2
    );
}
