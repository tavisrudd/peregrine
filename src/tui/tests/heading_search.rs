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

/// A heading written `main part :: sub-parts` is named by its main part in
/// the tree, tree search and `M-t`, at desktop and phone width; the header
/// line, the outline path used across reloads and the body keep it whole.
#[test]
fn tree_and_heading_search_use_the_main_part_before_the_separator() {
    use crate::tui::header_line::HeaderOutline;
    use crate::tui::{colored_outline_path, Canvas};
    let source = "* TODO [#A] Alpha :: beta gamma :tag:\nbody\n** Child :: delta\n** Plain\n* Rust std::fs notes\n";
    for width in [100, 54] {
        let mut app = App::new(source, Path::new("x.org"), width, 30);
        assert_eq!(app.outline[0].path, "Alpha :: beta gamma TODO");
        assert_eq!(app.outline[0].short_path(), "Alpha TODO");
        assert_eq!(app.outline[1].short_path(), "Alpha / Child");
        assert_eq!(app.outline[2].short_path(), "Alpha / Plain");
        assert_eq!(app.outline[3].short_path(), "Rust std::fs notes");
        assert!(app.outline[3].short.is_none());
        let mut label = String::new();
        app.entry_segment(0, &mut label);
        assert_eq!(label, "TODO Alpha :: beta gamma");
        assert!(app.view.text.contains("Alpha :: beta gamma"));

        // M-t: what the query matches and the displayed path.
        assert!(app
            .search_candidates(SearchMode::Headings, "beta")
            .is_empty());
        assert!(app
            .search_candidates(SearchMode::Headings, "delta")
            .is_empty());
        assert_eq!(
            app.search_candidates(SearchMode::Headings, "alpha"),
            vec![0, 1, 2]
        );
        assert_eq!(
            app.search_candidates(SearchMode::Headings, "alpha todo"),
            vec![0]
        );
        assert_eq!(
            ov_text::strip_ansi(&colored_outline_path(&app.outline[1], width)),
            "Alpha / Child"
        );
        app.start_outline_search();
        let mut frame = Canvas::new(width, 30);
        app.draw(&mut frame).unwrap();
        let panel = app.frame_layout().panel.candidates;
        let rows: Vec<_> = (panel.y..panel.y + panel.height)
            .map(|row| frame.row_text(row))
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("Alpha / Child")),
            "{rows:#?}"
        );
        assert!(rows.iter().all(|row| !row.contains("beta")), "{rows:#?}");
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // The tree rows and tree search.
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap();
        let lines: Vec<_> = tree
            .lines
            .iter()
            .map(|line| ov_text::strip_ansi(line))
            .collect();
        assert!(lines[0].contains("TODO"), "{lines:?}");
        assert!(lines[0].contains("Alpha"), "{lines:?}");
        assert!(lines[0].contains("tag"), "{lines:?}");
        assert!(!lines[0].contains("beta"), "{lines:?}");
        assert!(lines[1].contains("Child") && !lines[1].contains("delta"));
        assert!(lines[3].contains("Rust std::fs notes"), "{lines:?}");
        for (query, expected) in [
            ("beta", Vec::<usize>::new()),
            ("alpha", vec![0]),
            ("std::fs", vec![3]),
        ] {
            app.set_tree_search(Some(crate::tui::TreeSearch {
                query: query.to_owned(),
                input_cursor: query.len(),
                matches: Vec::new(),
                selected: 0,
                origin_cursor: 0,
                origin_top: 0,
                direction: 1,
            }));
            app.refresh_tree_search();
            assert_eq!(app.tree_search().unwrap().matches, expected, "{query}");
        }
    }
}
