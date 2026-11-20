//! Tree search, viewport entry and pulse.

use crate::tui::outline_tree::TreeSearchOwner;

use super::support::{app, narrowing_command};
use crate::headless::{print_tree, print_zoomed_contents};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::tests::support as appearance;
use crate::tui::{App, Canvas};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use std::path::Path;

fn hold_tree_labels(app: &mut App) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (gate, started, release) = crate::tui::outline_tree::tests::held_labels();
    app.tree_cache.as_mut().unwrap().label_gate = Some(gate);
    (started, release)
}

#[test]
fn first_tree_search_edit_returns_while_label_producer_is_held() {
    use std::sync::mpsc;
    use std::time::Duration;

    let mut app = App::new("* Alpha\n* Beta target\n", Path::new("gate.org"), 100, 30);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let previous_rows = app.tree_cache.as_ref().unwrap().lines.lines.clone();
    let (started_rx, release_tx) = hold_tree_labels(&mut app);
    let (returned_tx, returned_rx) = mpsc::channel();
    let dispatch = std::thread::spawn(move || {
        app.tree_search_input_command(
            None,
            Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
        );
        returned_tx.send(app).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let returned = returned_rx.recv_timeout(Duration::from_secs(5));
    if returned.is_err() {
        let _ = release_tx.send(());
    }
    let mut app = returned.expect("dispatch waited for label rendering");
    dispatch.join().unwrap();
    assert_eq!(app.tree_search().unwrap().query, "t");
    assert!(app.tree_search().unwrap().matches.is_empty());
    let origin = app.tree_cache.as_ref().unwrap().cursor;
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
    );
    app.tree_search_input_command(Some(ViewCommand::MenuNext), None);
    app.tree_search_input_command(Some(ViewCommand::MenuAccept), None);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.tree_search().is_some(),
        "Enter cannot accept pending labels"
    );
    let tree = app.tree_cache.as_mut().unwrap();
    let end = tree.range_end;
    assert!(!tree.state.click(
        (0, 1),
        crate::tui::outline_tree::TreeViewport {
            body_start: 0,
            height: 20,
            width: 80,
        },
        end,
        std::time::Instant::now(),
        true,
    ));
    assert_eq!(app.tree_search().unwrap().query, "ta");
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, origin);
    assert_eq!(app.tree_cache.as_ref().unwrap().lines.lines, previous_rows);
    assert_eq!(app.tree_cache.as_ref().unwrap().labels.builds, 0);
    let mut frame = Canvas::default();
    frame.begin_frame(100, 30);
    app.draw(&mut frame).unwrap();
    assert!((0..30).any(|row| {
        let text = frame.row_text(row);
        text.contains("Tree search") && text.contains("ta")
    }));
    assert!(
        started_rx.try_recv().is_err(),
        "edits must share one producer"
    );
    release_tx.send(()).unwrap();
    app.wait_tree_labels();
    assert_eq!(app.tree_search().unwrap().matches, [1]);
}

#[test]
fn pending_tree_search_selects_match_after_background_reflow() {
    use std::time::Duration;

    for width in [100, 54] {
        let mut app = App::new(
            "* Alpha\n* Beta target\n",
            Path::new("reflow.org"),
            width,
            30,
        );
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        let (started, release) = hold_tree_labels(&mut app);
        app.tree_search_input_command(
            None,
            Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
        );
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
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
        let _ = release.send(());
        assert_eq!(app.tree_search().unwrap().matches, [1]);
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        app.tree_search_input_command(Some(ViewCommand::MenuAccept), None);
        assert!(app.tree_search().is_none());
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    }
}

#[test]
fn completed_tree_search_keeps_selection_after_background_reflow() {
    for width in [100, 54] {
        let mut app = App::new(
            "* Alpha target\n* Beta target\n",
            Path::new("reflow-ready.org"),
            width,
            30,
        );
        app.enter_tree();
        super::support::start_tree_search(&mut app, "target");
        app.tree_search_input_command(Some(ViewCommand::MenuNext), None);
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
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
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        assert_eq!(app.tree_search().unwrap().selected, 1);
    }
}

#[test]
fn tree_label_result_is_rejected_after_outline_replacement() {
    use std::sync::Arc;
    use std::time::Duration;

    let mut app = App::new("* Alpha\n* Beta target\n", Path::new("stale.org"), 100, 30);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let (started, release) = hold_tree_labels(&mut app);
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let old = app.outline.clone();
    app.outline = Arc::new(crate::tui::outline_items(&app.source, false));
    assert_eq!(old.len(), app.outline.len());
    release.send(()).unwrap();
    app.wait_tree_labels();
    assert!(app.tree_search().unwrap().matches.is_empty());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    app.wait_tree_labels();
    assert_eq!(app.tree_search().unwrap().matches, [1]);
}

#[test]
fn cancelling_tree_search_revokes_held_preparation() {
    use std::time::Duration;

    let mut app = App::new("* Alpha\n* Beta target\n", Path::new("cancel.org"), 100, 30);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let (started, release) = hold_tree_labels(&mut app);
    let origin = app.tree_cache.as_ref().unwrap().cursor;
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    app.tree_search_input_command(Some(ViewCommand::MenuCancel), None);
    assert!(app.tree_search().is_none());
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, origin);
    let _ = release.send(());
    assert!(!app.poll_tree_labels());
    assert!(app.tree_cache.as_ref().unwrap().labels.is_empty());
}

#[test]
fn destroying_tree_owner_releases_held_outline_after_cancellation() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let mut app = App::new(
        "* Alpha\n* Beta target\n",
        Path::new("destroy.org"),
        100,
        30,
    );
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let (started, release) = hold_tree_labels(&mut app);
    let outline = Arc::downgrade(&app.outline);
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(app);
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while outline.strong_count() != 0 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(outline.strong_count(), 0);
}

#[test]
fn tree_labels_publish_only_to_the_displayed_window() {
    use std::time::{Duration, Instant};

    let path = Path::new("owner.org");
    let mut app = App::new("* Alpha\n* Beta target\n", path, 100, 30);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let (started, release) = hold_tree_labels(&mut app);
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    let link = crate::tui::FileLink {
        path: Path::new("crates/pere-bin/src/main.rs").to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    nav.source_view = Some(crate::tui::source_view::SourceView::open(&link, 100, 30).unwrap());
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !nav.app.tree_label_result_ready() && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(nav.app.tree_label_result_ready());
    assert!(!nav.window().tree_label_result_ready());
    assert!(nav.app.tree_search().unwrap().matches.is_empty());
    nav.source_view = None;
    assert!(nav.window().tree_label_result_ready());
    assert!(nav.window_mut().poll_tree_labels());
    assert_eq!(nav.app.tree_search().unwrap().matches, [1]);
}

#[test]
fn tree_label_result_is_rejected_after_projection_change() {
    use std::time::Duration;

    let mut app = App::new(
        "* Alpha\n* Beta target\n",
        Path::new("projection.org"),
        100,
        30,
    );
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let (started, release) = hold_tree_labels(&mut app);
    app.tree_search_input_command(
        None,
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    app.tree_cache.as_mut().unwrap().range_end = 1;
    release.send(()).unwrap();
    app.wait_tree_labels();
    assert!(app.tree_search().unwrap().matches.is_empty());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    app.wait_tree_labels();
    assert!(app.tree_search().unwrap().matches.is_empty());
}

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
        Some(crate::faces::OUTLINE_ID.ansi),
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
        Some(crate::faces::OUTLINE_ID.ansi),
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
            for (query, count) in [("body_only", 0), ("Heading 79", 1), ("unique_tail", 1)] {
                app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
                for ch in query.chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                app.wait_tree_labels();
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
    app.wait_tree_labels();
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
    app.wait_tree_labels();
    // From Delta, the nearest match above is Gamma, not the first match.
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    // With nothing above, a reverse search wraps to the last match.
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.wait_tree_labels();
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
    // The preview's top is above the first heading's row, so, as in the
    // landed view, no contents header shows above it.
    let body = app.frame_layout().rects.body.y;
    assert_eq!(body, 0);
    let row = frame.row_ansi(body + screen_row as usize);
    assert!(pere_text::strip_ansi(&row).contains("A berry."));
    // The pulse paints its background on the previewed line; the stale
    // hover does not.
    assert!(
        appearance::row_has_other_background(
            &frame,
            body + screen_row as usize,
            crate::faces::LINK_HOVER.bg.unwrap(),
        ),
        "{row:?}"
    );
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
/// one heading rendered alone, unwrapped, then its fold marker.
fn per_heading_labels(app: &App) -> Vec<String> {
    let tree = app.tree_cache.as_ref().unwrap();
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
                app.paragraph_layout.headings().tree_ids,
                crate::render::Decorations::Terminal,
                app.paragraph_layout.headings().keyword_markers,
            );
            let mut text =
                pere_text::strip_ansi(rendered.lines.first().map_or_default(String::as_str));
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
            app.wait_tree_labels();
            let tree = app.tree_cache.as_ref().unwrap();
            let labelled = app.outline.iter().filter(|item| !item.preamble).count();
            assert_eq!(tree.labels.builds, labelled, "one label per heading");
            assert_eq!(tree.labels.batches, labelled);
            let (_, idle_allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    assert!(!app.tree_label_result_ready());
                    assert!(!app.poll_tree_labels());
                }
            });
            assert_eq!(idle_allocations, 0, "idle readiness polling allocated");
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

#[test]
fn cut_heading_rows_end_with_an_ellipsis_and_fitting_rows_do_not() {
    for (path, heading) in [("cut-tree.org", "*"), ("cut-tree.md", "#")] {
        let long = "Long heading that cannot possibly fit a phone width tree pane";
        let text = format!("{heading} Short\n{heading} {long}\n");
        let mut app = App::new(&text, Path::new(path), 40, 12);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        app.reflow(40, 12);
        let mut frame = Canvas::new(40, 12);
        frame.begin_frame(40, 12);
        app.draw(&mut frame).unwrap();
        let rows: Vec<String> = (0..12)
            .map(|y| {
                pere_text::strip_ansi(&frame.row_text(y))
                    .trim_end()
                    .to_string()
            })
            .collect();
        let cut = rows.iter().find(|row| row.contains("Long")).unwrap();
        assert!(cut.ends_with('…'), "{rows:?}");
        assert!(crate::tui::label_width(cut) <= 40, "{cut}");
        let short = rows.iter().find(|row| row.contains("Short")).unwrap();
        assert!(!short.contains('…'), "{short}");
    }
}

#[test]
fn no_movement_tree_step_keeps_recentered_document_screen() {
    let text = (0..80)
        .map(|i| {
            format!(
                "* Heading {i}{}\n",
                if i == 40 { " unique_target" } else { "" }
            )
        })
        .collect::<String>();
    let mut app = App::new(&text, Path::new("step.org"), 100, 20);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for ch in "unique_target".chars() {
        app.tree_search_input_command(
            None,
            Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
        );
    }
    app.wait_tree_labels();
    assert_eq!(app.tree_search().unwrap().matches, [40]);
    app.tree_search_input_command(Some(ViewCommand::Recenter), None);
    app.tree_search_input_command(Some(ViewCommand::Recenter), None);
    let before_top = app.tree_cache.as_ref().unwrap().top;
    let mut before = Canvas::new(100, 20);
    before.begin_frame(100, 20);
    app.draw(&mut before).unwrap();
    let before_rows: Vec<_> = (0..20)
        .map(|row| pere_text::strip_ansi(&before.row_text(row)))
        .collect();
    app.tree_search_input_command(Some(ViewCommand::MenuNext), None);
    let after_top = app.tree_cache.as_ref().unwrap().top;
    let mut after = Canvas::new(100, 20);
    after.begin_frame(100, 20);
    app.draw(&mut after).unwrap();
    let after_rows: Vec<_> = (0..20)
        .map(|row| pere_text::strip_ansi(&after.row_text(row)))
        .collect();
    assert_eq!(before_top, after_top);
    assert_eq!(before_rows, after_rows);
}

#[test]
fn warm_tree_search_steps_allocate_nothing() {
    let mut app = App::new(
        "* target one\n* target two\n",
        Path::new("steps.org"),
        100,
        20,
    );
    app.enter_tree();
    app.start_tree_search(false);
    app.tree_search_mut().unwrap().query = "target".into();
    app.refresh_tree_search();
    app.wait_tree_labels();
    app.tree_search_step(1, false);
    app.tree_search_step(-1, false);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        app.tree_search_step(1, false);
        app.tree_search_step(-1, false);
    });
    assert_eq!(allocations, 0);
}

#[test]
fn tree_search_step_restores_match_after_wheel_moves_cursor() {
    let text = (0..80)
        .map(|i| {
            format!(
                "* Heading {i}{}\n",
                if i == 40 { " unique_target" } else { "" }
            )
        })
        .collect::<String>();
    for command in [ViewCommand::MenuNext, ViewCommand::SelectionEnd] {
        let mut app = App::new(&text, Path::new("step-wheel.org"), 100, 20);
        app.enter_tree();
        app.start_tree_search(false);
        app.tree_search_mut().unwrap().query = "unique_target".into();
        app.refresh_tree_search();
        app.wait_tree_labels();
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 40);
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..10 {
            assert!(app.tree_mouse(wheel));
        }
        assert_ne!(app.tree_cache.as_ref().unwrap().cursor, 40);
        app.tree_search_input_command(Some(command), None);
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 40);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.tree_search().is_none());
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 40);
    }
}
