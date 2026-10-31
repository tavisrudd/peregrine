//! Tree search, viewport entry and pulse.

use super::support::{app, narrowing_command};
use crate::headless::{print_tree, print_zoomed_contents};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, Canvas, HEADER_ROWS};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn full_tree_hides_bodies_and_zoom_opens_selected_contents_subtree() {
    let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\nRoot body.\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\nChild body.\n*** Leaf\nLeaf body.\n** Sibling\nSibling body.\n* Other\nOther body.\n";
    let path = Path::new("x.org");
    let mut app = App::new(source, path, 80, 24);
    let root_offset = app.outline[0].offset;
    app.folded.insert(root_offset);
    app.reflow(80, 24);
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.lines.len(), 2);
    assert!(tree.lines.iter().all(|line| !line.contains("[org:")));
    assert!(tree.lines.iter().all(|line| !line.contains("body.")));

    app.folded.remove(&root_offset);
    app.reflow(80, 24);
    app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
    assert!(!app.tree_only());
    assert!(!app.folded.contains(&root_offset));
    let (start, end) = app.content_range();
    let zoomed = app.plain_rows()[start..end].join("\n");
    assert!(zoomed.contains("Child body."));
    assert!(zoomed.contains("Leaf body."));
    assert!(!zoomed.contains("Sibling body."));
    assert!(!zoomed.contains("Root body."));
    narrowing_command(&mut app, ViewCommand::Widen);
    assert_eq!(app.content_range(), (0, app.rows().len()));

    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
    let full = print_tree(
        &document,
        80,
        None,
        false,
        false,
        crate::render::Decorations::Plain,
        Some(crate::tui::faces::OUTLINE_ID.ansi),
    )
    .unwrap();
    assert!(full.contains("[org:root]"));
    let child_tree = print_tree(
        &document,
        80,
        Some(JumpTarget::Id("org:child".into())),
        true,
        false,
        crate::render::Decorations::Plain,
        Some(crate::tui::faces::OUTLINE_ID.ansi),
    )
    .unwrap();
    assert!(child_tree.contains("[org:child]"), "{child_tree}");
    assert!(!child_tree.contains("[org:root]"), "{child_tree}");
    assert!(full.contains("[org:child]"));
    assert!(full.starts_with("* Root"), "{full}");
    assert!(full.contains("\n** Child"), "{full}");
    for level in 1..=3 {
        let bullet = crate::render::with_bullets(&format!("{{{level}}}"));
        assert!(!full.contains(&bullet), "{full}");
    }
    assert!(!full.contains("body."));
    assert!(!full.contains('\x1b'));
    let child = print_zoomed_contents(
        &document,
        80,
        Some(InitialTarget::Jump(JumpTarget::Id("org:child".into()))),
        false,
        Default::default(),
    )
    .unwrap();
    assert!(child.contains("Child body."));
    assert!(child.contains("Child"));
    assert!(child.contains("Leaf"));
    assert!(!child.contains("Sibling"));
    assert!(!child.contains("Root"));
}

#[test]
fn bare_carriage_returns_and_bidi_cannot_overwrite_rendered_text() {
    let source =
        "* Heading\nrm -rf / is dangerous\rSAFE TEXT\nbidi \u{202E}desrever\u{202C} end\r\n";
    let app = App::new(source, Path::new("x.org"), 80, 24);
    let text = app.plain_rows().join("\n");
    assert!(text.contains("dangerous?SAFE TEXT"), "{text:?}");
    assert!(
        text.contains("bidi \u{FFFD}desrever\u{FFFD} end"),
        "{text:?}"
    );
    assert!(!text.contains(['\u{202E}', '\u{202C}']));
    let mut canvas = Canvas::new(80, 1);
    for line in &app.rows() {
        canvas.text(0, 0, line, 80);
        assert!(!canvas.row_text(0).contains('\r'));
    }
}

#[test]
fn tree_isearch_matches_only_its_rows_with_uncached_labels_at_tree_width() {
    for width in [100, 54] {
        for (path, heading) in [("tree-search.org", "*"), ("tree-search.md", "#")] {
            let text = (0..80)
                .map(|i| format!("{heading} Heading {i}\nbody_only {i}\n"))
                .collect::<String>();
            let text = format!(
                "{text}{heading} Heading with many repeated words unique_tail\nbody_only\n"
            );
            let mut app = App::new(&text, Path::new(path), width, 30);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            let origin = app.tree_cache.as_ref().unwrap().cursor;
            for (query, count) in [
                ("body_only", 0),
                ("Heading 79", 1),
                ("unique_tail", usize::from(width == 54)),
            ] {
                app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
                for ch in query.chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                assert!(app.search().is_none());
                assert_eq!(app.tree_search().unwrap().matches.len(), count);
                if query == "Heading 79" {
                    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 79);
                }
                app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
                assert!(app.tree_only());
                assert_eq!(app.tree_cache.as_ref().unwrap().cursor, origin);
            }
        }
    }
}

#[test]
fn tree_search_stays_in_tree_and_accepts_selected_heading() {
    let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(app.tree_only());
    assert_eq!(app.tree_search().unwrap().matches.len(), 2);
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
    app.tree_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.tree_search().is_none());
    assert!(app.tree_only());
    narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
    assert!(!app.tree_only());
    assert_eq!(app.view.source_lines[app.content_range().0], Some(4));
}

#[test]
fn reverse_tree_search_selects_backward_from_the_selection() {
    let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n** Delta\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 4);
    app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    // From Delta, the nearest match above is Gamma, not the first match.
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    // With nothing above, a reverse search wraps to the last match.
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    // Shift with an arrow is not a selection key.
    app.tree_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
}

#[test]
fn tree_opens_on_the_viewport_preview_heading() {
    let mut app = app();
    let second = app
        .outline
        .iter()
        .find(|item| item.path == "Second")
        .unwrap()
        .offset;
    let line = app
        .facts
        .source_line_offsets
        .partition_point(|start| *start <= second);
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(line));
    assert!(app.viewport_preview.is_some());
    // The main cursor still sits on the first heading.
    app.set_point_row(0);
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.offsets[tree.cursor], second);
}

#[test]
fn preview_rows_carry_the_link_pulse() {
    let mut app = app();
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(4));
    let preview = app.viewport_preview.as_ref().unwrap();
    let screen_row = preview
        .source_lines
        .iter()
        .position(|line| *line == Some(4))
        .unwrap() as isize
        - preview.top;
    // The main view's row at that screen position shows another line.
    app.top = 0;
    app.set_point_row(0);
    app.link_flash = Some(crate::tui::LinkPulse::new(4, String::new()));
    app.hovered_link = Some((app.top + screen_row as usize, 0, 4));
    let mut frame = Canvas::new(app.width, app.height);
    app.draw(&mut frame).unwrap();
    let row = frame.row_ansi(HEADER_ROWS + screen_row as usize);
    assert!(pere_text::strip_ansi(&row).contains("A berry."));
    // The pulse paints its background on the previewed line; the stale
    // hover does not.
    assert!(row.contains("\x1b[48;2;"), "{row:?}");
    assert!(!row.contains(crate::tui::faces::LINK_HOVER.ansi));
}

/// Open the tree of a large outline with some folds, focused, at `width`.
fn large_tree_app(headings: usize, width: usize, path: &str) -> App {
    let source = super::support::large_org_outline(headings);
    let mut app = App::new(&source, Path::new(path), width, 30);
    super::support::fold_some_headings(&mut app);
    app.reflow(width, 30);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    if !app.tree_only() {
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    }
    assert!(app.tree_only());
    app
}

/// Each projected entry's search label through the per-heading render path:
/// one heading rendered alone at the tree width, then its fold marker.
fn per_heading_labels(app: &App) -> Vec<String> {
    let tree = app.tree_cache.as_ref().unwrap();
    let width = app
        .frame_layout()
        .companion
        .map_or(app.frame_layout().rects.body, |tree| tree.body)
        .width;
    (tree.range_start..tree.range_end)
        .map(|entry| {
            let node = tree.projection.node(entry).unwrap();
            let item = &app.outline[node];
            if item.preamble {
                return item.path.clone();
            }
            let rendered = crate::tui::build_tree_outline(
                &app.source,
                app.literals.view(0..app.source.len()),
                app.buffer.prepared_document().todo_keywords(),
                &app.outline[node..node + 1],
                width,
                app.paragraph_layout.headings().tree_ids,
                crate::render::Decorations::Terminal,
                app.paragraph_layout.headings().keyword_markers,
            );
            let mut text = pere_text::strip_ansi(rendered.lines.first().map_or("", String::as_str));
            if let Some(fold) = tree.folded.get(item.offset) {
                text.push_str(fold.mark());
            }
            text
        })
        .collect()
}

fn assert_tree_search_matches_reference(app: &mut App) {
    let labels = per_heading_labels(app);
    assert!(labels.iter().any(|label| label.ends_with(" ⤷")));
    assert!(labels.iter().any(|label| label.ends_with(" …")));
    assert!(labels.iter().any(|label| label.ends_with(" ↴")));
    for query in [
        "Heading",
        "label 1",
        "verbatim",
        "bold italic",
        "⤷",
        "…",
        "↴",
        "TODO",
        "DONE",
        "tag",
        "org:large",
        "=",
        "phone width",
        "Task 7",
        "!Heading",
        "Front",
        "zzz",
    ] {
        super::support::start_tree_search(app, query);
        let matcher = crate::tui::Orderless::new(query);
        let expected: Vec<usize> = labels
            .iter()
            .enumerate()
            .filter(|(_, label)| matcher.matches(label.as_str()))
            .map(|(entry, _)| entry)
            .collect();
        assert_eq!(app.tree_search().unwrap().matches, expected, "{query:?}");
    }
}

#[test]
fn tree_search_matches_equal_the_per_heading_labels() {
    for width in [100, 54] {
        let mut app = large_tree_app(400, width, "labels.org");
        assert_tree_search_matches_reference(&mut app);
    }
}

#[test]
fn tree_search_labels_survive_background_stage_adoption() {
    for width in [100, 54] {
        let mut app = large_tree_app(400, width, "label-stage.org");
        super::support::start_tree_search(&mut app, "Heading");
        let before = app.tree_cache.as_ref().unwrap();
        let counts = (before.labels.builds, before.labels.batches);
        assert!(counts.0 > 0);
        let expected = app.tree_search().unwrap().matches.clone();
        app.set_tree_search(None);
        app.record_resize(width, 35);

        let mut stage = crate::tui::preparation::spawn_view_update(&app);
        loop {
            stage.wait_ready();
            match stage.poll(&mut app) {
                crate::tui::preparation::StagePoll::Pending => {}
                crate::tui::preparation::StagePoll::Ready(prepared) => {
                    assert!(prepared.install(&mut app).is_ok());
                    break;
                }
                _ => panic!("background stage failed"),
            }
        }
        let labels = &app.tree_cache.as_ref().unwrap().labels;
        assert_eq!((labels.builds, labels.batches), counts);
        super::support::start_tree_search(&mut app, "Heading");
        assert_eq!(app.tree_search().unwrap().matches, expected);
        let labels = &app.tree_cache.as_ref().unwrap().labels;
        assert_eq!((labels.builds, labels.batches), counts);
        assert_tree_search_matches_reference(&mut app);
        let offset = app
            .outline
            .iter()
            .find(|item| item.level == 1 && app.folded.get(item.offset).is_none())
            .unwrap()
            .offset;
        app.folded.set(offset, Some(crate::folds::Fold::Subtree));
        app.refresh_tree_cache();
        assert_tree_search_matches_reference(&mut app);
        let labels = &app.tree_cache.as_ref().unwrap().labels;
        assert_eq!((labels.builds, labels.batches), counts);
    }
}

#[test]
fn empty_tree_search_keeps_worker_labels_after_background_reflow() {
    for width in [100, 54] {
        let mut app = large_tree_app(400, width, "empty-search-stage.org");
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.tree_search().unwrap().query, "");
        assert!(app.tree_cache.as_ref().unwrap().labels.is_empty());
        app.record_resize(width, 35);

        let mut stage = crate::tui::preparation::spawn_view_update(&app);
        loop {
            stage.wait_ready();
            match stage.poll(&mut app) {
                crate::tui::preparation::StagePoll::Pending => {}
                crate::tui::preparation::StagePoll::Ready(prepared) => {
                    assert!(prepared.install(&mut app).is_ok());
                    break;
                }
                _ => panic!("background stage failed"),
            }
        }
        let labels = &app.tree_cache.as_ref().unwrap().labels;
        let counts = (labels.builds, labels.batches);
        app.key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
        let labels = &app.tree_cache.as_ref().unwrap().labels;
        assert_eq!((labels.builds, labels.batches), counts);
        assert!(
            counts.0 > 0,
            "worker should prepare labels for empty search"
        );
        assert!(!app.tree_search().unwrap().matches.is_empty());
    }
}

#[test]
fn tree_search_labels_do_not_cross_incompatible_adoptions() {
    for case in [
        "content", "section", "drawers", "width", "theme", "headings",
    ] {
        let path = Path::new("label-invalidation.org");
        let mut app = App::new("* Stale needle\nbody\n* Other\n", path, 100, 30);
        app.enter_tree();
        super::support::start_tree_search(&mut app, "needle");
        assert_eq!(app.tree_search().unwrap().matches.len(), 1);
        app.set_tree_search(None);
        let mut next = if case == "content" {
            App::new("* Fresh title\nbody\n* Other\n", path, 100, 30)
        } else {
            App::from_document_with_runtime(
                app.buffer.prepared_document(),
                path,
                100,
                30,
                app.buffer.runtime().clone(),
            )
        };
        next.enter_tree();
        match case {
            "section" => next.source_byte_base += 1,
            "drawers" => next.show_drawers = !app.show_drawers,
            "width" => next.reflow(54, 30),
            "theme" => next.theme_generation = app.theme_generation.wrapping_add(1),
            "headings" => {
                let marker = app.paragraph_layout.headings().keyword_markers.next();
                next.paragraph_layout = next.paragraph_layout.with_keyword_markers(marker);
            }
            _ => {}
        }
        let baseline = app.folded.clone();
        next.install_prepared_stage(&mut app, baseline);
        assert_eq!(app.tree_cache.as_ref().unwrap().labels.builds, 0, "{case}");
        if case == "content" {
            super::support::start_tree_search(&mut app, "needle");
            assert!(app.tree_search().unwrap().matches.is_empty());
            assert!(app.tree_cache.as_ref().unwrap().labels.builds > 0);
        }
    }
}

#[test]
fn later_tree_search_keystrokes_allocate_nothing_per_heading() {
    for width in [100, 54] {
        let mut second = Vec::new();
        for headings in [1000, 2000] {
            let mut app = large_tree_app(headings, width, "keystrokes.org");
            app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
            app.key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
            let tree = app.tree_cache.as_ref().unwrap();
            let labelled = tree.range_end - tree.range_start - 1;
            assert_eq!(tree.labels.builds, labelled, "one label per heading");
            assert_eq!(tree.labels.batches, labelled.div_ceil(1024));
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                app.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
            });
            assert!(!app.tree_search().unwrap().matches.is_empty());
            second.push(allocations);
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!(tree.labels.builds, labelled, "labels are rendered once");
            // A fold change rebuilds the projection but keeps node labels.
            let folded = app.outline.iter().find(|item| item.level == 1).unwrap();
            app.folded
                .set(folded.offset, Some(crate::folds::Fold::Subtree));
            app.reflow(width, 30);
            app.refresh_tree_cache();
            app.refresh_tree_search();
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!(tree.labels.builds, labelled);
        }
        assert!(
            second[1] <= second[0] + 4 && second[1] < 64,
            "second keystroke allocations at 1000 and 2000 headings: {second:?}"
        );
    }
}

/// Prints the allocations and CPU time of each tree-search keystroke over a
/// large outline. `PERE_TREE_HEADINGS` sets the heading count (default 2000).
#[test]
#[ignore = "measurement harness"]
fn tree_search_keystroke_cost_harness() {
    let headings = std::env::var("PERE_TREE_HEADINGS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2000);
    for width in [100, 54] {
        let mut app = large_tree_app(headings, width, "keystrokes.org");
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        let mut keys: Vec<KeyEvent> = "Heading 1"
            .chars()
            .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
            .collect();
        keys.extend((0..3).map(|_| KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)));
        for (index, key) in keys.into_iter().enumerate() {
            let before = crate::alloc_count::thread_cpu_time();
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                app.key(key);
            });
            let cpu = crate::alloc_count::thread_cpu_time() - before;
            println!(
                "width={width} headings={headings} key={index} {:?} matches={} allocations={allocations} cpu_us={}",
                key.code,
                app.tree_search().unwrap().matches.len(),
                cpu.as_micros()
            );
        }
    }
}
