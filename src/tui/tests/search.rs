//! Narrowed, heading and tree search, origin faces, endpoints and editing.

use super::support::{app, rgb};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{
    App, Canvas, SearchMode, clip_outline_path, colored_outline_path, line_search_result_rows,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;
use unicode_width::UnicodeWidthChar;

#[test]
fn drawer_reveals_drop_the_search_cache_rendered_without_drawers() {
    let source = "* A\n:PROPERTIES:\n:NOTE: drawerword\n:END:\nbody text\n* B\nother\n";
    let mut app = App::new(source, Path::new("d.org"), 80, 24);
    let search = |app: &mut App, query: &str| {
        app.start_search(1);
        for ch in query.chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let found = app.search().unwrap().matches.len();
        let projection = app.view.clone();
        app.cancel_search();
        super::support::settle_document_search(app);
        (found, projection)
    };
    // Fold A, then fill the whole-document cache with a search.
    app.set_fold(Some(true));
    let (found, hidden_drawers) = search(&mut app, "body");
    assert_eq!(found, 1);
    assert!(
        app.full_plain_lines.is_empty(),
        "unfolded corpus stays on the worker"
    );
    // A link into the drawer shows drawers.
    let target = InitialTarget::Jump(JumpTarget::Line(3));
    app.reveal_link_target(&target);
    assert!(app.show_drawers);
    let a = app.outline[0].offset;
    app.select_heading(a);
    app.set_fold(Some(true));
    let (found, shown_drawers) = search(&mut app, "drawerword");
    assert_eq!(found, 1);
    assert!(!std::sync::Arc::ptr_eq(&hidden_drawers, &shown_drawers));
    // A mark in the drawer does the same through pop_mark.
    let mut app = App::new(source, Path::new("d.org"), 80, 24);
    app.set_fold(Some(true));
    assert_eq!(search(&mut app, "body").0, 1);
    let mark = app.mark_for_line(3, 0, 0).unwrap();
    app.buffer.marks().push(mark);
    assert!(app.pop_mark());
    let a = app.outline[0].offset;
    app.select_heading(a);
    app.set_fold(Some(true));
    assert_eq!(search(&mut app, "drawerword").0, 1);
}

#[test]
fn search_stays_inside_the_narrowed_subtree() {
    let mut source = "* A\nonly under a\n".to_owned();
    for index in 0..20 {
        source.push_str(&format!("filler {index}\n\n"));
    }
    source.push_str("* B\nshared word\n** B child\nshared again\n* C\nshared outside\n");
    let mut app = App::new(&source, Path::new("n.org"), 80, 24);
    let b = app
        .outline
        .iter()
        .find(|item| item.path == "B")
        .unwrap()
        .offset;
    app.select_heading(b);
    app.zoom_content().unwrap();
    let (start, end) = app.content_range();
    let type_query = |app: &mut App, query: &str| {
        for ch in query.chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
    };
    app.start_search(1);
    type_query(&mut app, "only under");
    assert!(app.search().unwrap().matches.is_empty());
    app.cancel_search();
    super::support::settle_document_search(&mut app);
    app.start_search(1);
    type_query(&mut app, "shared");
    let matches = app.search().unwrap().matches.clone();
    assert_eq!(matches.len(), 2);
    assert!(matches.iter().all(|row| (start..end).contains(row)));
    assert!((start..end).contains(&app.top) && (start..end).contains(&app.cursor));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!((start..end).contains(&app.cursor));
    assert_eq!(app.narrowed_to, Some(b));
    // Heading search offers only the subtree, and starts on the heading
    // point is under, counted within the subtree.
    let child = app
        .outline
        .iter()
        .position(|item| item.path.ends_with("B child"))
        .unwrap();
    app.select_heading(app.outline[child].offset);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    let search = app.search().unwrap();
    assert_eq!(search.matches.len(), 2);
    assert_eq!(search.matches[search.selected], child);
    let prompt = pere_text::strip_ansi(&{
        let mut frame = Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        frame.ansi()
    });
    assert!(prompt.contains("2/2"), "{prompt:?}");
    let offered: Vec<_> = app
        .search()
        .unwrap()
        .matches
        .iter()
        .map(|index| app.outline[*index].path.clone())
        .collect();
    assert!(!offered.is_empty());
    assert!(
        offered.iter().all(|path| path.starts_with('B')),
        "{offered:?}"
    );
}

#[test]
fn isearch_centers_selected_content_even_near_file_end() {
    let mut source = "* Notes\n".to_owned();
    for index in 0..30 {
        source.push_str(&format!(" ordinary line {index}\n"));
    }
    source.push_str("final needle\n");
    let mut app = App::new(&source, Path::new("x.org"), 100, 30);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 1);
    assert_eq!(
        app.cursor - app.frame_layout().content_top(app.top),
        app.viewport_height() / 2
    );
}

#[test]
fn repeated_heading_key_restores_origin_and_meta_slash_exits() {
    let mut app = app();
    app.set_fold(Some(true));
    let origin = app.cursor;
    let folded = app.folded.clone();
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    for ch in "Child".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_ne!(app.folded, folded);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    let search = app.search().unwrap();
    assert_eq!(search.mode, SearchMode::Headings);
    assert!(search.query.is_empty());
    assert_eq!(search.selected, search.origin_candidate);
    assert_eq!(app.cursor, origin);
    assert_eq!(app.folded, folded);
    assert!(app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT)));
}

#[test]
fn documents_render_at_window_widths_below_the_old_floor() {
    let org = "#+TITLE: Narrow\n* TODO Heading with several words\nA paragraph of words that wraps.\n\
                   - item one that is long\n  - nested item two that is long\n\
                   | a | long header |\n|---+---|\n| 1 | a long cell value |\n\
                   #+begin_src rust\nfn main() { println!(\"a long line\"); }\n#+end_src\n";
    let markdown = "# Heading with several words\n\nA paragraph of words that wraps.\n\n\
                        - item one that is long\n  - nested item two that is long\n\n\
                        | a | long header |\n|---|---|\n| 1 | a long cell value |\n\n\
                        ```rust\nfn main() { println!(\"a long line\"); }\n```\n";
    for (source, path) in [(org, "n.org"), (markdown, "n.md")] {
        for width in 3..=9usize {
            let mut app = App::new(source, Path::new(path), width, 20);
            let mut canvas = Canvas::new(width, 20);
            app.draw(&mut canvas).unwrap();
            for row in canvas.text_rows() {
                assert!(
                    crate::tui::visible_width(&row) <= width,
                    "{path} at {width}: {row:?}"
                );
            }
            for ch in ['j', 'j', 'j', 'G'] {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                app.draw(&mut canvas).unwrap();
            }
        }
    }
}

#[test]
fn heading_search_shows_the_whole_keyword_at_any_width() {
    let source = "#+SEQ_TODO: 待办(t) | 已办(d) e\u{301}\n\
                      * TODO A rather long heading title that fills the whole picker row width\n\
                      ** DONE Another long heading title that fills the whole picker row width\n\
                      ** 待办 Wide keyword heading path that fills the whole picker row width\n\
                      ** 已办 Combining e\u{301} keyword heading path that fills the whole picker row width\n\
                      ** e\u{301} Combining keyword badge path that fills the whole picker row width\n";
    for width in [100, 54, 30] {
        let mut app = App::new(source, Path::new("x.org"), width, 20);
        app.start_outline_search();
        for ch in "heading".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        // Put the selected face on a child result while leaving the other
        // badges unselected; every badge should share the same cell edge.
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let mut canvas = Canvas::new(width, 20);
        app.draw(&mut canvas).unwrap();
        let rows = canvas.text_rows();
        let mut badge_ends = Vec::new();
        for keyword in ["TODO", "DONE", "待办", "已办", "e\u{301}"] {
            let row = rows
                .iter()
                .find(|row| row.trim_end().ends_with(keyword))
                .unwrap_or_else(|| panic!("{keyword} at {width}: {rows:#?}"));
            let trimmed = row.trim_end();
            let badge_start = trimmed.len() - keyword.len();
            badge_ends.push(
                crate::tui::visible_width(&trimmed[..badge_start])
                    + crate::tui::visible_width(keyword),
            );
        }
        let selected = rows
            .iter()
            .find(|row| row.contains('»'))
            .unwrap_or_else(|| panic!("selected result at {width}: {rows:#?}"));
        assert!(
            selected.trim_end().ends_with("DONE"),
            "selected result at {width}: {selected:?}"
        );
        assert!(
            badge_ends.iter().all(|end| *end == badge_ends[0]),
            "badge cell ends at {width}: {badge_ends:?}; {rows:#?}"
        );
    }
}

#[test]
fn the_org_search_prompt_shows_the_match_count_like_the_source_view() {
    let source = "* A\ncommon word common\n* B\nmore common here\ncommon again\n";
    for width in [100, 54] {
        let mut app = App::new(source, Path::new("x.org"), width, 20);
        app.start_search(1);
        for ch in "common".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let count = app.search().unwrap().occurrences.occurrences.len();
        assert!(count > 1);
        let mut canvas = Canvas::new(width, 20);
        app.draw(&mut canvas).unwrap();
        let rows = canvas.text_rows();
        let prompt = rows
            .iter()
            .find(|row| row.contains("Isearch"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        assert!(
            prompt.trim_start().starts_with(&format!("1/{count}")),
            "{prompt:?}"
        );
    }
}

#[test]
fn repeated_heading_key_restores_the_original_viewport() {
    let source = (1..=30)
        .map(|index| format!("* Heading {index}\nBody {index}.\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 100, 30);
    app.set_point_row(20);
    app.top = 12;
    app.start_outline_search();
    for ch in "Heading 29".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_ne!(app.top, 12);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    assert_eq!(app.cursor, 20);
    assert_eq!(app.top, 12);
    assert!(app.search().unwrap().query.is_empty());
}

#[test]
fn control_g_in_heading_search_matches_escape() {
    for cancel in [KeyCode::Esc, KeyCode::Char('g')] {
        let mut app = app();
        app.set_fold(Some(true));
        let origin = app.cursor;
        let folded = app.folded.clone();
        app.start_outline_search();
        for ch in "Child".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let modifiers = if cancel == KeyCode::Esc {
            KeyModifiers::NONE
        } else {
            KeyModifiers::CONTROL
        };
        assert!(!app.key(KeyEvent::new(cancel, modifiers)));
        assert!(app.search().is_none());
        assert_eq!(app.cursor, origin);
        assert_eq!(app.folded, folded);
    }
}

#[test]
fn tree_search_reveals_folded_descendants_and_cancel_restores_folds() {
    let mut app = app();
    app.set_fold(Some(true));
    let origin = app.cursor;
    assert!(!app.view.text.contains("Child"));
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    assert_eq!(app.search().unwrap().mode, SearchMode::Headings);
    for ch in "Child".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 1);
    assert_eq!(app.outline[1].path, "First / Child");
    assert!(app.view.text.contains("Child"));
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.search().is_none());
    assert_eq!(app.cursor, origin);
    assert!(!app.view.text.contains("Child"));
    assert!(app.folded.contains(&app.outline[0].offset));

    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    for ch in "Child".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.search().is_none());
    assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
    assert!(!app.folded.contains(&app.outline[0].offset));
}

#[test]
fn long_heading_paths_keep_the_leaf_visible() {
    let path =
        "C1190 — lowering of admitted Rel programs into Ergodis rules end to end / Next step";
    let clipped = clip_outline_path(path, 36);
    assert!(clipped.starts_with("… "));
    assert!(clipped.ends_with(" / Next step"));
    assert!(
        clipped
            .chars()
            .map(|ch| ch.width().unwrap_or(0))
            .sum::<usize>()
            <= 36
    );
}

#[test]
fn tree_preview_reveals_every_folded_ancestor() {
    let mut app = App::new(
        "* Root\n** Mid\n*** Leaf\nBody.\n* Other\n",
        Path::new("x.org"),
        80,
        24,
    );
    let root = app.outline[0].offset;
    let mid = app.outline[1].offset;
    app.folded.extend([root, mid]);
    app.reflow(80, 24);
    app.start_outline_search();
    for ch in "Leaf".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.heading_at_cursor().unwrap().title, "Leaf");
    assert!(!app.folded.contains(&root));
    assert!(!app.folded.contains(&mid));
    app.cancel_search();
    super::support::settle_document_search(&mut app);
    assert!(app.folded.contains(&root));
    assert!(app.folded.contains(&mid));
}

#[test]
fn incremental_search_accepts_then_uses_normal_navigation() {
    let mut app = app();
    app.start_search(1);
    for ch in "banana".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let first = app.cursor;
    assert!(app.plain_rows()[first].contains("banana"));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
    app.start_search(1);
    app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.search().is_none());
}

#[test]
fn isearch_keeps_its_panel_height_while_query_changes() {
    let mut app = app();
    let original_cursor = app.cursor;
    let normal_viewport = app.viewport_height();
    app.start_search(1);
    assert!(app.search().unwrap().matches.is_empty());
    let search_rows = app.search_rows();
    assert_eq!(search_rows, line_search_result_rows(app.height));
    assert_eq!(app.viewport_height(), normal_viewport - search_rows - 1);
    app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert!(!app.search().unwrap().matches.is_empty());
    assert_eq!(app.search_rows(), search_rows);
    assert_ne!(app.cursor, original_cursor);
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(app.search().unwrap().matches.is_empty());
    assert_eq!(app.search_rows(), search_rows);
    assert_eq!(app.viewport_height(), normal_viewport - search_rows - 1);
    assert_eq!(app.cursor, original_cursor);
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.start_outline_search();
    assert_eq!(app.search().unwrap().matches.len(), app.outline.len());
    assert!(app.search_rows() > 0);
}

#[test]
fn swiper_candidates_preview_and_accept_the_selected_line() {
    let mut app = app();
    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for ch in "banana".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.search().unwrap().matches.len(), 2);
    let first = app.cursor;
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(app.cursor > first);
    let second = app.cursor;
    app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(app.cursor, second);
    assert_eq!(app.search().unwrap().direction, -1);
    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(app.cursor, second);
    assert_eq!(app.search().unwrap().direction, 1);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.search().is_none());
    assert_eq!(app.cursor, first);
    assert_eq!(app.active_query(), "");
}

#[test]
fn isearch_line_faces_keep_origin_through_repeat_wrap_resize_and_direction() {
    let text = format!(
        "* Heading\n- needle BEFORE\n- gap\n- needle ORIGIN {} needle\n- gap\n- needle AFTER\n",
        "padding ".repeat(7)
    );
    let text = text.as_str();
    for width in [100, 54] {
        for direction in [1, -1] {
            let mut app = App::new(text, Path::new("origin.org"), width, 30);
            let row = app.view.row_for_line(4).unwrap();
            app.set_point_row(row);
            app.set_prepared_point_from_row_byte(
                row,
                app.view.plain_row(row).find("ORIGIN").unwrap(),
            );
            assert_eq!(
                app.source_point().unwrap().byte(),
                text.find("ORIGIN").unwrap()
            );
            app.start_search(direction);
            app.search_mut().unwrap().query = "needle".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
            let projection = app.view.clone();
            let original = app.search().unwrap().origin_mark.clone();
            let check = |app: &mut App, reverse: bool| {
                let mut canvas = Canvas::new(app.width, app.height);
                app.draw(&mut canvas).unwrap();
                let rect = app.frame_layout().panel.candidates;
                let expected = if app.search().unwrap().query == "needle ORIGIN" {
                    vec![(4, false); if app.width == 100 { 3 } else { 2 }]
                } else {
                    vec![(2, !reverse), (4, false), (4, false), (6, reverse)]
                };
                assert_eq!(
                    crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                    expected
                );
                assert_eq!(app.search().unwrap().origin_mark, original);
            };
            for _ in 0..9 {
                check(&mut app, direction < 0);
                app.key(KeyEvent::new(
                    KeyCode::Char(if direction < 0 { 'r' } else { 's' }),
                    KeyModifiers::CONTROL,
                ));
            }
            app.search_mut().unwrap().query = "needle ORIGIN".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
            check(&mut app, direction < 0);
            assert!(std::sync::Arc::ptr_eq(&projection, &app.view));
            app.search_mut().unwrap().query = "needle".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
            assert!(std::sync::Arc::ptr_eq(&projection, &app.view));
            let old_rows = app.view.row_count();
            app.reflow(if width == 100 { 54 } else { 100 }, 30);
            assert!(!std::sync::Arc::ptr_eq(&projection, &app.view));
            super::support::settle_document_search(&mut app);
            assert_ne!(
                app.view.row_count(),
                old_rows,
                "resize changes wrapped rows"
            );
            check(&mut app, direction < 0);
            app.key(KeyEvent::new(
                KeyCode::Char(if direction < 0 { 's' } else { 'r' }),
                KeyModifiers::CONTROL,
            ));
            check(&mut app, direction >= 0);
            app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
            assert!(app.search().is_none());
            assert_eq!(app.current_mark().unwrap().source_line, 4);
            app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(6)))
                .unwrap();
            app.start_search(1);
            app.search_mut().unwrap().query = "needle".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
            let mut canvas = Canvas::new(app.width, app.height);
            app.draw(&mut canvas).unwrap();
            let rect = app.frame_layout().panel.candidates;
            assert_eq!(
                crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                vec![(2, true), (4, true), (4, true), (6, false)]
            );
            let old_theme_rows = app.view.clone();
            crate::tui::faces::show_emphasis_markers();
            app.search_mut().unwrap().query = "needl".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
            assert!(!std::sync::Arc::ptr_eq(&old_theme_rows, &app.view));
            crate::tui::faces::activate(&[]);
        }
    }
}

#[test]
fn isearch_origin_line_uses_section_base_and_explicit_missing_proof_policy() {
    let text = "* Heading\n- needle BEFORE\n- gap\n- needle ORIGIN needle\n- gap\n- needle AFTER\n";
    let earlier = "\n".repeat(17);
    let full = format!("{earlier}{text}");
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        &full,
        Path::new("section.org"),
    );
    let mut whole = App::from_document(&document, Path::new("section.org"), 54, 30);
    whole.start_search(1);
    whole.search_mut().unwrap().query = "needle".into();
    whole.refresh_search();
    super::support::settle_document_search(&mut whole);
    let whole_rows = whole.view.clone();
    let mut app = App::from_document(
        &document.section(earlier.len()..full.len()),
        Path::new("section.org"),
        54,
        30,
    );
    app.source_byte_base = earlier.len();
    app.source_line_base = 17;
    app.reflow(54, 30);
    app.set_point_row(app.view.row_for_line(4).unwrap());
    app.search_work = whole.search_work.take();
    app.start_search(1);
    app.search_mut().unwrap().query = "needle".into();
    app.refresh_search();
    super::support::settle_document_search(&mut app);
    assert!(!std::sync::Arc::ptr_eq(&whole_rows, &app.view));
    let painted = |app: &mut App| {
        let mut canvas = Canvas::new(app.width, app.height);
        app.draw(&mut canvas).unwrap();
        let rect = app.frame_layout().panel.candidates;
        crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height)
    };
    assert_eq!(
        app.search()
            .unwrap()
            .origin_mark
            .as_ref()
            .unwrap()
            .source_line,
        21
    );
    assert_eq!(
        painted(&mut app),
        vec![(19, true), (21, false), (21, false), (23, false)]
    );
    app.search_mut().unwrap().origin_mark = None;
    assert_eq!(
        painted(&mut app),
        vec![(19, true), (21, false), (21, false), (23, false)]
    );
    app.search_mut().unwrap().origin = usize::MAX;
    assert_eq!(
        painted(&mut app),
        vec![(19, false), (21, false), (21, false), (23, false)]
    );

    let mut leading = App::new(
        "#+TITLE: Title\n* Heading\n- needle body\n",
        Path::new("title.org"),
        54,
        30,
    );
    leading.cursor = 0;
    leading.point = None;
    leading.start_search(-1);
    assert_eq!(
        leading
            .search()
            .unwrap()
            .origin_mark
            .as_ref()
            .unwrap()
            .source_line,
        1
    );
    leading.search_mut().unwrap().query = "needle".into();
    leading.refresh_search();
    super::support::settle_document_search(&mut leading);
    assert_eq!(painted(&mut leading), vec![(3, true)]);
}

#[test]
fn line_search_reaches_results_on_both_sides_of_origin() {
    let mut app = App::new(
        "* Root\n needle one\n needle two\n needle three\n needle four\n",
        Path::new("x.org"),
        80,
        24,
    );
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(3))
            .unwrap(),
    );
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let lines = |app: &App| {
        app.search()
            .unwrap()
            .matches
            .iter()
            .map(|row| app.view.source_lines[*row].unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(&app), [2, 3, 4, 5]);
    assert_eq!(
        app.search().unwrap().occurrences.selected().unwrap().row,
        app.view.row_for_line(3).unwrap()
    );
    for _ in 0..3 {
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(app.view.source_lines[app.cursor], Some(2));
    assert_eq!(lines(&app), [2, 3, 4, 5]);
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.view.source_lines[app.cursor], Some(3));
    app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(lines(&app), [2, 3, 4, 5]);
    assert_eq!(app.view.source_lines[app.cursor], Some(3));
}

#[test]
fn raw_line_jump_finds_a_line_folded_into_a_reflowed_paragraph() {
    let source = "* Root\nA short opening\ncontinued by the next source line.\n";
    let mut app = App::new(source, Path::new("x.org"), 120, 24);
    let row = app.view.row_for_line(2).unwrap();
    assert_eq!(app.view.row_for_line(3), Some(row));
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(2)))
        .unwrap();
    assert_eq!(app.cursor, row);
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(3)))
        .unwrap();
    assert_eq!(app.cursor, row);
}

#[test]
fn tab_completes_selected_isearch_word() {
    let mut app = App::new(
        "* Root\nResolve named objects.\n",
        Path::new("x.org"),
        80,
        24,
    );
    app.start_search(1);
    for ch in "reso".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let search = app.search().unwrap();
    assert_eq!(search.query, "Resolve");
    assert_eq!(search.input_cursor, 7);
    assert_eq!(search.matches.len(), 1);
}

#[test]
fn swiper_control_g_cancels_without_exiting_explorer() {
    let mut app = app();
    let origin = app.cursor;
    app.start_search(1);
    app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_ne!(app.cursor, origin);
    assert!(!app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
    assert!(app.search().is_none());
    assert_eq!(app.cursor, origin);
    assert!(!app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
    assert!(!app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
}

#[test]
fn empty_outline_keeps_contents_visible() {
    let mut app = App::new("plain paragraph\n", Path::new("plain.org"), 80, 24);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    if !app.tree_only() {
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    }
    assert!(!app.tree_only());
    assert_eq!(
        app.echo_message.as_deref(),
        Some("No outline for this file")
    );
}

#[test]
fn escape_cancels_tree_and_restores_contents_position() {
    let mut app = app();
    let origin = (app.cursor, app.top);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(!app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    assert!(!app.tree_only());
    assert_eq!((app.cursor, app.top), origin);
}

#[test]
fn line_search_matches_words_in_any_order_and_unicode_case() {
    let app = App::new("One banana again\n\nİstanbul\n", Path::new("x.org"), 80, 24);
    assert_eq!(app.matches("ban aga"), vec![0]);
    assert_eq!(app.matches("aga ban"), vec![0]);
    assert_eq!(app.matches("i"), vec![0]);
    assert_eq!(app.matches("!ban i"), Vec::<usize>::new());
    assert_eq!(app.matches("İ"), vec![2]);
    assert_eq!(app.matches("one"), vec![0]);
    assert_eq!(app.matches("One"), vec![0]);
    assert_eq!(app.matches("ONE"), Vec::<usize>::new());
    assert_eq!(app.matches("^one"), vec![0]);
    assert_eq!(app.matches("^ban"), Vec::<usize>::new());
}

#[test]
fn line_search_reveals_folded_text_and_cancel_restores_folds() {
    let mut app = App::new(
        "* Root\n** Child\nA secret value.\n* Other\nUnrelated.\n",
        Path::new("x.org"),
        80,
        24,
    );
    let root = app.outline[0].offset;
    let child = app.outline[1].offset;
    app.folded.extend([root, child]);
    app.reflow(80, 24);
    app.start_search(1);
    for ch in "secret".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(app.view.text.contains("secret"));
    assert!(!app.folded.contains(&root));
    assert!(!app.folded.contains(&child));
    assert_eq!(app.search().unwrap().matches.len(), 1);
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(app.folded.contains(&root));
    assert!(app.folded.contains(&child));
    app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert!(app.view.text.contains("secret"));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.folded.contains(&root));
    assert!(app.folded.contains(&child));
}

#[test]
fn search_word_keys_work_in_both_modes() {
    for mode in [SearchMode::Lines, SearchMode::Headings] {
        let mut app = app();
        if mode == SearchMode::Lines {
            app.start_search(1);
        } else {
            app.start_outline_search();
        }
        for ch in "alpha beta".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(app.search().unwrap().input_cursor, 6);
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
        assert_eq!(app.search().unwrap().query, "alpha ");
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(app.search().unwrap().input_cursor, 0);
        app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
        assert_eq!(app.search().unwrap().input_cursor, 5);
    }
}

#[test]
fn named_endpoints_select_native_search_results_without_moving_query_point() {
    use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
    let source = (0..5)
        .map(|index| format!("* Row {index}\nneedle\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("search.org"), 80, 18);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(app.search().unwrap().matches.len() >= 2);
    app.move_search_match(2, false);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    let query = app.search().unwrap().query.clone();
    let cursor = app.search().unwrap().input_cursor;
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Isearch],
        &[],
    );
    let press_command = |app: &mut App, map: &mut Keymap, key: KeyEvent, expected| {
        let Resolution::Command(command) = map.feed(key) else {
            panic!("picker key did not resolve to a named command");
        };
        assert_eq!(command, expected);
        app.key(key);
    };
    press_command(
        &mut app,
        &mut map,
        KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
        Command::SelectionStart,
    );
    assert_eq!(app.search().unwrap().occurrences.selected, 0);
    assert_eq!(app.search().unwrap().query, query);
    assert_eq!(app.search().unwrap().input_cursor, cursor);
    let last = app.search().unwrap().occurrences.occurrences.len() - 1;
    press_command(
        &mut app,
        &mut map,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
        Command::InputEnd,
    );
    assert_eq!(
        app.search().unwrap().occurrences.selected,
        0,
        "C-e only moves query point"
    );
    assert_eq!(app.search().unwrap().input_cursor, query.chars().count());
    press_command(
        &mut app,
        &mut map,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        Command::SelectionEnd,
    );
    assert_eq!(app.search().unwrap().occurrences.selected, last);
    assert_eq!(app.search().unwrap().query, query);
    press_command(
        &mut app,
        &mut map,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        Command::InputStart,
    );
    assert_eq!(
        app.search().unwrap().occurrences.selected,
        last,
        "C-a only moves query point"
    );
    assert_eq!(app.search().unwrap().input_cursor, 0);
}

#[test]
fn shifted_minus_enters_underscore_in_org_search_modes() {
    let source = "* sample_day\nThe sample_day value.\n";
    for mode in [SearchMode::Lines, SearchMode::Headings] {
        let mut app = App::new(source, Path::new("x.org"), 80, 16);
        if mode == SearchMode::Lines {
            app.start_search(1);
        } else {
            app.start_outline_search();
        }
        for key in [
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('-'), KeyModifiers::SHIFT),
        ] {
            app.key(key);
        }
        assert_eq!(app.search().unwrap().query, "s_");
    }
}

#[test]
fn outline_menu_preamble_uses_the_tree_face_and_keeps_match_italics() {
    let mut app = App::new(
        "Preamble.\n* First\nbody\n",
        Path::new("preamble.org"),
        80,
        24,
    );
    app.start_outline_search();
    let mut frame = Canvas::new(80, 24);
    app.draw(&mut frame).unwrap();
    let panel = app.frame_layout().panel.candidates;
    let column = panel.x + crate::tui::search_ui::RESULT_INDENT;
    let cell = frame.row(panel.y)[column];
    assert!(frame.row_text(panel.y).contains("Front Matter"));
    assert_eq!(
        frame.palette.rgb_of(cell.fg),
        crate::tui::faces::OUTLINE_FRONT_MATTER.get().fg
    );
    assert_ne!(cell.attrs & pere_render::Face::ITALIC, 0);
    let ordinary = frame.row(panel.y + 1)[column];
    assert_eq!(ordinary.attrs & pere_render::Face::ITALIC, 0);
    app.key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::NONE));
    app.draw(&mut frame).unwrap();
    let cell = frame.row(panel.y)[column];
    assert_eq!(
        frame.palette.rgb_of(cell.fg),
        crate::tui::faces::SEARCH_CURRENT_MATCH.get().fg
    );
    assert_ne!(cell.attrs & pere_render::Face::ITALIC, 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            colored_outline_path(&app.outline[0], 80);
        }
    });
    assert!(
        allocations <= 40,
        "preamble label formatting allocated {allocations} times"
    );
}

#[test]
fn heading_paths_keep_outline_colors_and_line_highlight() {
    let app = App::new("* TODO Parent\n** DONE Child\n", Path::new("x.org"), 80, 24);
    let path = colored_outline_path(&app.outline[1], 40);
    assert!(path.contains(&format!("{}Parent", crate::tui::faces::ORG_LEVEL_1.ansi)));
    assert!(path.contains(&format!("{}Child", crate::tui::faces::ORG_LEVEL_2.ansi)));
    assert_eq!(pere_text::strip_ansi(&path), "Parent / Child");
    assert_eq!(app.outline[1].keyword.as_deref(), Some("DONE"));
    let mut line = Canvas::new(14, 1);
    line.text(
        0,
        0,
        &format!("{}Title\x1b[0m", crate::tui::faces::ORG_LEVEL_1.ansi),
        12,
    );
    line.fill_background(0, 0, 12, crate::tui::faces::SELECTED_LINE.bg.unwrap());
    let row = line.row(0);
    assert_eq!(rgb(&line, row[0].bg), Some([38, 38, 38]));
    assert_eq!(
        rgb(&line, row[0].fg),
        crate::tui::faces::ORG_LEVEL_1.get().fg
    );
    assert_eq!(rgb(&line, row[11].bg), Some([38, 38, 38]));
    assert_eq!(rgb(&line, row[12].bg), None);
}

#[test]
fn contents_search_printable_events_resolve_shared_insertion() {
    use crate::tui::interaction_input::InputEvent;
    use crate::tui::interaction_statistics::Kind;
    use crate::tui::keymap::{Keymap, Mode, Resolution};
    use crossterm::event::Event;
    use std::time::Instant;

    for major in [&crate::mode::ORG_MODE, &crate::mode::RUST_MODE] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(major, &[Mode::Minibuffer, Mode::Isearch], &[]);
        let mut ids = std::collections::HashSet::new();
        for key in [
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('1'), KeyModifiers::SHIFT),
        ] {
            let input = InputEvent::observed(Event::Key(key), Kind::Key, Instant::now());
            assert!(ids.insert(input.stamp.as_ref().unwrap().id));
            let fresh = map.resolve_single(key);
            let resolved = map.feed(key);
            assert_eq!(fresh, resolved);
            let Resolution::Command(command) = resolved else {
                panic!("printable contents-search input lacks a command: {key:?}");
            };
            assert_eq!(command.identity().mode, Some(Mode::Minibuffer));
            assert_eq!(command.identity().short, "self-insert");
            assert_eq!(input.event, Event::Key(key), "raw observation is unchanged");
            assert_eq!(
                map.last_key_sequence().unwrap().keys[0].code,
                KeyCode::Char(crate::tui::keymap::typed_char(key).unwrap())
            );
            assert!(map.last_resolution().is_some());
        }
        map.bind_kbd_in(
            crate::tui::keymap::Scope::Minor(Mode::Isearch),
            "x z",
            crate::tui::keymap::Command::MenuNext,
        )
        .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE)),
            Resolution::Undefined
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Resolution::Unbound
        );
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(crate::tui::keymap::Command::InputSelfInsert)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            Resolution::Command(crate::tui::keymap::Command::MenuCancel)
        );
    }
}

#[test]
fn named_shared_insertion_edits_document_search_with_unicode_and_shift() {
    use crate::tui::keymap::Command;
    let mut app = App::new("* Search\né界A!\n", Path::new("query.org"), 80, 24);
    app.start_search(1);
    super::support::named_search_insertion(&crate::mode::ORG_MODE, |command, key| {
        app.search_input_command(Some(command), Some(key), None)
    });
    assert_eq!(app.search().unwrap().query, "é界A!");
    assert_eq!(app.search().unwrap().input_cursor, "é界A!".len());
    assert!(app.search_input_command(Some(Command::InputSelfInsert), None, None));
    assert_eq!(app.search().unwrap().query, "é界A!", "no invented payload");
    // Explicitly rebound printable keys retain their command's behavior.
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    assert!(app.search_input_command(Some(Command::InputStart), Some(key), None));
    assert_eq!(app.search().unwrap().input_cursor, 0);
    assert_eq!(app.search().unwrap().query, "é界A!");

    let mut pasted = App::new("* Search\nalpha\nalphaz\n", Path::new("paste.org"), 80, 24);
    pasted.start_search(1);
    assert!(pasted.search_input_command(Some(Command::InputSelfInsert), None, Some("alpha\n"),));
    assert_eq!(pasted.search().unwrap().query, "alpha");
    let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
    assert!(pasted.search_input_command(Some(Command::InputSelfInsert), Some(z), None));
    assert_eq!(pasted.search().unwrap().query, "alphaz");
    super::support::settle_document_search(&mut pasted);
    assert_eq!(pasted.search().unwrap().matches.len(), 1);
}

#[test]
#[ignore = "pinned document-search projection sharing attribution"]
fn document_search_projection_profile() {
    use std::hash::{Hash, Hasher};

    let iterations: usize = std::env::var("PERE_SEARCH_PROFILE_ITERATIONS")
        .unwrap_or_else(|_| "20".to_owned())
        .parse()
        .unwrap();
    let text = format!(
        "* Hidden\n{}needle body\n* Other\nother\n",
        "body text\n".repeat(2000)
    );
    let mut app = App::new(&text, Path::new("search-profile.org"), 54, 24);
    app.folded.insert(0);
    app.reflow(54, 24);
    app.start_search(1);
    app.search_mut().unwrap().session.query = "needle".into();
    app.refresh_search();
    super::support::settle_document_search(&mut app);
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    for index in 0..iterations {
        app.search_mut().unwrap().session.query =
            if index % 2 == 0 { "needl" } else { "needle" }.into();
        app.refresh_search();
        super::support::settle_document_search(&mut app);
    }
    app.view.text.hash(&mut digest);
    app.view.position_layout().hash(&mut digest);
    app.source_point()
        .map(|point| point.byte())
        .hash(&mut digest);
    println!("document-search projection digest={}", digest.finish());
}
