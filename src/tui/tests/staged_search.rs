//! Pending search jobs, supersession, accept and cancel, and visibility barriers.

use super::support::{land_stage, outline_offset, settle_document_search, type_query};
use crate::folds::Fold;
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, FoldLanding};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

/// A folded document of many headings, each with a distinct body line
/// (`marker<N>`), larger than a buffer that stages its folds.
fn folded_search_window() -> crate::tui::navigation::Navigation {
    let mut source = String::new();
    for index in 0..400 {
        source.push_str(&format!(
            "* Heading {index}\nBody marker{index} {}\n",
            "x".repeat(150)
        ));
    }
    assert!(source.len() > 64 * 1024);
    let path = Path::new("big.org");
    let mut app = App::new(&source, path, 80, 24);
    let (folded, _) = app.global_cycle_folds().unwrap();
    app.apply_folds(folded, FoldLanding::Heading);
    crate::tui::navigation::Navigation::new(app, None, false, path.to_owned())
}

fn cursor_text(app: &App) -> String {
    pere_text::strip_ansi(&app.rows()[app.cursor])
}

#[test]
fn a_narrowing_isearch_key_on_a_folded_document_does_not_reflow() {
    let mut nav = folded_search_window();
    let shown = nav.app.folded.clone();
    nav.app.start_search(1);
    let reflows = nav.app.reflows;
    type_query(&mut nav, "marker25");
    assert_eq!(nav.app.reflows, reflows, "no layout on the UI thread");
    assert_eq!(nav.app.folded, shown);
    assert!(nav.app.search_work_pending());
    assert_eq!(nav.app.search().unwrap().matches.len(), 0);
    nav.app.wait_for_search_work();
    assert_ne!(nav.app.folded, shown);
    assert_eq!(nav.app.search().unwrap().matches.len(), 11);
    let revealed = nav.app.view.clone();
    type_query(&mut nav, "0");
    nav.app.wait_for_search_work();
    assert_eq!(nav.app.search().unwrap().matches.len(), 1);
    assert!(!std::sync::Arc::ptr_eq(&revealed, &nav.app.view));
    for _ in 0..9 {
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    nav.app.wait_for_search_work();
    assert_eq!(nav.app.folded, shown);
    assert!(!std::sync::Arc::ptr_eq(&revealed, &nav.app.view));
}

#[test]
fn a_longer_query_scans_the_earlier_matches_and_finds_what_a_full_scan_does() {
    let mut cached = folded_search_window();
    cached.app.start_search(1);
    let mut prefix = String::new();
    for character in "marker25".chars() {
        prefix.push(character);
        cached
            .app
            .edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        cached.app.wait_for_search_work();
        let mut fresh = folded_search_window();
        fresh.app.start_search(1);
        type_query(&mut fresh, &prefix);
        fresh.app.wait_for_search_work();
        assert_eq!(cached.app.folded, fresh.app.folded, "after {prefix}");
        assert_eq!(
            cached.app.search().unwrap().matches,
            fresh.app.search().unwrap().matches
        );
    }
}

#[test]
fn a_newer_isearch_key_replaces_the_pending_worker_request() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker2");
    let generation = nav.app.search_work_generation();
    assert!(nav.app.search_work_pending());
    type_query(&mut nav, "5");
    assert_ne!(nav.app.search_work_generation(), generation);
    nav.app.wait_for_search_work();
    assert_eq!(nav.app.search().unwrap().query, "marker25");
    assert_eq!(nav.app.search().unwrap().matches.len(), 11);
    assert!(cursor_text(&nav.app).contains("marker25"));
}

#[test]
fn empty_query_replaces_pending_reveals_with_the_original_folds() {
    let mut nav = folded_search_window();
    let shown = nav.app.folded.clone();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    for _ in 0..8 {
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    nav.app.wait_for_search_work();
    assert_eq!(nav.app.search().unwrap().query, "");
    assert_eq!(nav.app.folded, shown);
    assert!(nav.app.stage_start.is_none());
}

#[test]
fn esc_during_pending_worker_search_preserves_folds_and_point() {
    let mut nav = folded_search_window();
    let shown = nav.app.folded.clone();
    let point = nav.app.source_point().cloned();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    assert!(nav.app.search_work_pending());
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    settle_document_search(&mut nav.app);
    assert!(nav.app.search().is_none());
    assert_eq!(nav.app.folded, shown);
    assert_eq!(nav.app.source_point(), point.as_ref());
}

#[test]
fn a_worker_prepared_query_puts_point_on_the_proved_match() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    nav.app.wait_for_search_work();
    assert!(cursor_text(&nav.app).contains("Body marker250"));
    let search = nav.app.search().unwrap();
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.matches[0], nav.app.cursor);
    assert!(search.session.selected_endpoint().is_some());
}

#[test]
fn accepting_a_ready_worker_query_keeps_the_selected_point() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    nav.app.wait_for_search_work();
    let point = nav.app.source_point().cloned();
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    settle_document_search(&mut nav.app);
    assert!(nav.app.search().is_none());
    assert_eq!(nav.app.source_point(), point.as_ref());
    assert!(cursor_text(&nav.app).contains("Body marker250"));
}

#[test]
fn isearch_accept_keeps_only_the_selected_context_and_peer_edits() {
    for width in [100, 54] {
        for direction in [1, -1] {
            let source = "* Root\n** First\nA *needle* here.\n** Second\nAnother *needle* here.\n* Peer\nUnrelated body.\n* Closed\nUnrelated body.\n";
            let mut app = App::new(source, Path::new("accept.org"), width, 24);
            let [root, first, second, peer_key, closed] =
                ["Root", "First", "Second", "Peer", "Closed"]
                    .map(|title| outline_offset(&app, title));
            app.folded.extend([root, first, second, peer_key]);
            app.reflow(width, 24);
            let mut peer = app.attached_view(width, 24, None);
            app.start_search(direction);
            for ch in "needle".chars() {
                app.edit_search(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            app.wait_for_search_work();
            app.move_search_match(1, true);
            app.wait_for_search_work();
            app.wait_for_search_work();
            let selected = app.source_point().unwrap().clone();
            let selected_heading = if selected.byte() < second {
                first
            } else {
                second
            };
            let other = if selected_heading == first {
                second
            } else {
                first
            };
            peer.folded.remove(&peer_key);
            peer.folded.insert(closed);
            // A different fold kind on a search-touched key must also survive.
            peer.folded.set(other, Some(crate::folds::Fold::Children));
            peer.synchronize_buffer_state();
            app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            settle_document_search(&mut app);
            settle_document_search(&mut app);
            assert!(app.search().is_none());
            assert_eq!(app.source_point(), Some(&selected));
            assert!(!app.folded.contains(&root));
            assert!(!app.folded.contains(&selected_heading));
            assert_eq!(app.folded.get(other), Some(crate::folds::Fold::Children));
            assert!(!app.folded.contains(&peer_key));
            assert!(app.folded.contains(&closed));
            assert!(cursor_text(&app).contains("needle"));
            peer.refresh_buffer_state();
            assert_eq!(peer.folded, app.folded);
        }
    }
}

#[test]
fn isearch_accept_refolds_unselected_numeric_matches() {
    let mut nav = folded_search_window();
    let original = nav.app.folded.clone();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    nav.app.wait_for_search_work();
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    settle_document_search(&mut nav.app);
    let mut expected = original;
    expected.remove(&outline_offset(&nav.app, "Heading 25"));
    assert_eq!(nav.app.folded, expected);
    assert!(cursor_text(&nav.app).contains("Body marker25"));
}

#[test]
fn isearch_accept_preserves_heading_body_folds_and_nested_element_landing() {
    let source = "* Root\n** First\n- item\n  needle first\n** Second\n- item\n  needle second\n";
    for query in ["First", "needle"] {
        let mut app = App::new(source, Path::new("elements.org"), 54, 24);
        let [root, first, second] =
            ["Root", "First", "Second"].map(|title| outline_offset(&app, title));
        let first_item = source.find("- item").unwrap();
        let second_item = source.rfind("- item").unwrap();
        app.folded
            .extend([root, first, second, first_item, second_item]);
        app.reflow(54, 24);
        app.start_search(1);
        for ch in query.chars() {
            app.edit_search(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.wait_for_search_work();
        let selected = app.source_point().unwrap().clone();
        app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        settle_document_search(&mut app);
        assert_eq!(app.source_point(), Some(&selected));
        assert!(!app.folded.contains(&root));
        assert!(app.folded.contains(&second));
        assert!(app.folded.contains(&second_item));
        if query == "First" {
            assert_eq!(app.folded.get(first), Some(crate::folds::Fold::Subtree));
            assert!(app.folded.contains(&first_item));
        } else {
            assert!(!app.folded.contains(&first));
            assert!(!app.folded.contains(&first_item));
            assert!(cursor_text(&app).contains("needle first"));
        }
    }
}

#[test]
fn stepping_uses_worker_prepared_selected_correspondence() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    nav.app.wait_for_search_work();
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    nav.app.wait_for_search_work();
    assert!(cursor_text(&nav.app).contains("Body marker250"));
    assert!(
        nav.app
            .search()
            .unwrap()
            .session
            .selected_endpoint()
            .is_some()
    );
}

#[test]
fn endpoint_during_a_ready_search_prepares_the_last_point() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    nav.app.wait_for_search_work();
    nav.app
        .edit_search(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    nav.app.wait_for_search_work();
    let search = nav.app.search().unwrap();
    assert_eq!(nav.app.cursor, search.occurrences.selected().unwrap().row);
    assert!(search.session.selected_endpoint().is_some());
}

#[test]
fn home_during_a_ready_single_match_query_keeps_the_match() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    nav.app.wait_for_search_work();
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    nav.app.wait_for_search_work();
    let search = nav.app.search().unwrap();
    assert_eq!(nav.app.cursor, search.occurrences.selected().unwrap().row);
    assert!(search.session.selected_endpoint().is_some());
}

#[test]
fn visibility_commands_wait_for_the_stage_then_run() {
    use crate::tui::{ScreenSize, run_visibility_command, run_waiting_command, spawn_view_update};
    let mut source = String::from("* Big\n** Inner\n");
    for line in 0..400 {
        source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
    }
    source.push_str("* Second\nTail\n");
    assert!(source.len() > 64 * 1024);
    let path = Path::new("big.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &source,
        path,
    );
    let app = App::new(&source, path, 80, 24);
    let [big, second] = ["Big", "Second"].map(|t| outline_offset(&app, t));
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    let screen = ScreenSize {
        width: 54,
        height: 24,
    };
    // A resize restages the whole buffer; `f 1` right after it waits.
    nav.app.record_resize(screen.width, screen.height);
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    let before = nav.app.folded.clone();
    let run = |nav: &mut crate::tui::navigation::Navigation, command| {
        run_visibility_command(nav, &document, None, command, screen, None)
    };
    assert_eq!(run(&mut nav, ViewCommand::FoldLevel(1)), None);
    assert_eq!(
        nav.stage_wait.map(|d| d.command),
        Some(ViewCommand::FoldLevel(1))
    );
    assert_eq!(nav.app.folded, before);
    assert!(nav.app.echo_message.is_none());
    assert_eq!(
        run_waiting_command(&mut nav, &document, None, screen),
        (false, None)
    );
    land_stage(&mut nav);
    assert_eq!(nav.app.width, 54);
    let depth = nav.app.depth_folds(ViewCommand::FoldLevel(1)).unwrap();
    assert_eq!(
        run_waiting_command(&mut nav, &document, None, screen),
        (true, None)
    );
    assert_eq!(nav.stage_wait.map(|d| d.command), None);
    assert_eq!(nav.app.folded, depth);
    // It staged: `TAB` right after it waits for that stage.
    assert!(nav.staging());
    assert_eq!(run(&mut nav, ViewCommand::OrgShifttab), None);
    land_stage(&mut nav);
    run_waiting_command(&mut nav, &document, None, screen);
    assert_eq!(nav.app.echo_message.as_deref(), Some("OVERVIEW"));
    assert_eq!(nav.app.folded.get(big), Some(Fold::Subtree));
    assert_eq!(nav.app.folded.get(second), Some(Fold::Subtree));
    // `z` behind a stage narrows once it lands.
    land_stage(&mut nav);
    nav.app.record_resize(80, 24);
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    assert_eq!(run(&mut nav, ViewCommand::NarrowToSubtreeToggle), None);
    assert_eq!(nav.app.narrowed_to, None);
    land_stage(&mut nav);
    run_waiting_command(&mut nav, &document, None, screen);
    assert_eq!(nav.app.narrowed_to, Some(big));
    // The named drawer action starts its next worker stage without a fake key.
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    assert_eq!(run(&mut nav, ViewCommand::ToggleDrawers), None);
    land_stage(&mut nav);
    assert_eq!(
        run_waiting_command(&mut nav, &document, None, screen),
        (true, None)
    );
    land_stage(&mut nav);
    // With no stage, a command runs at once.
    assert_eq!(run(&mut nav, ViewCommand::Widen), None);
    assert_eq!(nav.stage_wait.map(|d| d.command), None);
    assert_eq!(nav.app.narrowed_to, None);
}
