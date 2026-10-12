//! Pending search jobs, supersession, accept and cancel, and visibility barriers.

use super::support::{land_stage, outline_offset, type_query};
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
    crate::text::strip_ansi(&app.rows()[app.cursor])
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
    let plan = nav.app.stage_start.clone().unwrap();
    let revealed = plan.folded;
    let landing = plan.landing;
    assert_ne!(revealed, shown);
    assert_eq!(landing, Some(2 * 25 + 2));
    // The prompt state is current: the query is typed.
    assert_eq!(nav.app.search().unwrap().query, "marker25");
    // A burst of keys starts one stage, for the last key.
    assert!(!crate::tui::run_search_stage(&mut nav, true));
    assert!(nav.stage_rx.is_none());
    assert!(crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.stage_rx.is_some());
    assert_eq!(nav.app.reflows, reflows);
}

#[test]
fn a_longer_query_scans_the_earlier_matches_and_finds_what_a_full_scan_does() {
    let keys = |character: char| match character {
        '<' => KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        character => KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
    };
    // Extending, deleting, extending again, and a widening punctuation.
    let typed = "marker2<<5marker25 b0<<.";
    let mut cached = folded_search_window();
    let mut full = folded_search_window();
    cached.app.start_search(1);
    full.app.start_search(1);
    for character in typed.chars() {
        cached.app.edit_search(keys(character));
        full.app.full_matches = None;
        full.app.layout_matches = None;
        full.app.edit_search(keys(character));
        assert_eq!(
            cached.app.stage_start, full.app.stage_start,
            "after {character:?}"
        );
        let rows = |app: &App| {
            app.search()
                .map(|search| (search.matches.clone(), search.selected))
        };
        assert_eq!(rows(&cached.app), rows(&full.app), "after {character:?}");
    }
}

#[test]
fn a_newer_isearch_key_drops_the_pending_stage() {
    let mut nav = folded_search_window();
    let shown = nav.app.folded.clone();
    nav.app.start_search(1);
    type_query(&mut nav, "marker2");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.app.pending_view.is_some());
    assert_ne!(nav.app.folded, shown);
    type_query(&mut nav, "5");
    // The layout shown is what the superseded stage started from.
    assert_eq!(nav.app.folded, shown);
    assert!(nav.app.pending_view.is_none());
    assert!(nav.app.stage_drop);
    assert!(nav.app.stage_start.is_some());
    assert!(crate::tui::run_search_stage(&mut nav, false));
    assert!(!nav.app.stage_drop);
    assert!(nav.stage_rx.is_some());
    land_stage(&mut nav);
    assert_eq!(nav.app.search().unwrap().query, "marker25");
    assert!(
        cursor_text(&nav.app).trim() == "Body marker25",
        "{:?}",
        (
            cursor_text(&nav.app),
            nav.app.cursor,
            nav.app.search().map(|s| s.matches.clone())
        )
    );
}

#[test]
fn a_query_that_leaves_the_layout_unchanged_drops_the_stage_and_stages_nothing() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    // Deleting back to the empty query shows the layout again.
    for _ in 0..8 {
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    assert!(nav.app.stage_start.is_none());
    assert!(nav.app.stage_drop);
    assert!(!crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.stage_rx.is_none());
}

#[test]
fn esc_during_a_pending_isearch_stage_restores_the_folds_and_point() {
    let mut nav = folded_search_window();
    let shown = nav.app.folded.clone();
    let (cursor, top) = (nav.app.cursor, nav.app.top);
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(nav.app.search().is_none());
    assert_eq!(nav.app.folded, shown);
    assert_eq!((nav.app.cursor, nav.app.top), (cursor, top));
    assert!(nav.app.pending_view.is_none());
    assert!(!crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.stage_rx.is_none());
}

#[test]
fn a_landed_isearch_stage_puts_point_on_the_selected_match() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    land_stage(&mut nav);
    assert!(
        cursor_text(&nav.app).trim() == "Body marker250",
        "{:?}",
        (
            cursor_text(&nav.app),
            nav.app.cursor,
            nav.app.search().map(|s| s.matches.clone())
        )
    );
    let search = nav.app.search().unwrap();
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.matches[search.selected], nav.app.cursor);
    assert!(nav.app.search_stage.is_none());
    // It is what the synchronous layout gives.
    let mut sync = App::new(&nav.app.source, Path::new("big.org"), 80, 24);
    sync.folded = nav.app.folded.clone();
    sync.reflow(80, 24);
    assert_eq!(sync.view.text, nav.app.view.text);
}

#[test]
fn enter_during_a_pending_isearch_stage_lands_the_layout_once_and_keeps_the_match() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    let reflows = nav.app.reflows;
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(nav.app.reflows, reflows + 1);
    assert!(nav.app.search().is_none());
    assert!(
        cursor_text(&nav.app).trim() == "Body marker250",
        "{:?}",
        (
            cursor_text(&nav.app),
            nav.app.cursor,
            nav.app.search().map(|s| s.matches.clone())
        )
    );
    assert!(!crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.stage_rx.is_none());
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
            app.move_search_match(1, true);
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
fn isearch_accept_refolds_other_numeric_matches_in_every_stage_state() {
    for stage in [0, 1, 2] {
        let mut nav = folded_search_window();
        let original = nav.app.folded.clone();
        nav.app.start_search(1);
        type_query(&mut nav, "marker25");
        if stage > 0 {
            assert!(crate::tui::run_search_stage(&mut nav, false));
            if stage == 2 {
                land_stage(&mut nav);
            }
        }
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut expected = original;
        expected.remove(&outline_offset(&nav.app, "Heading 25"));
        assert_eq!(nav.app.folded, expected, "stage state {stage}");
        assert_eq!(cursor_text(&nav.app).trim(), "Body marker25");
        assert!(nav.app.search().is_none());
        assert!(!crate::tui::run_search_stage(&mut nav, false));
        assert!(nav.stage_rx.is_none());
    }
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
        let selected = app.source_point().unwrap().clone();
        app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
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
fn stepping_to_the_next_match_during_a_pending_stage_lands_it_first() {
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    nav.app
        .edit_search(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(nav.app.search_stage.is_none());
    assert!(nav.app.stage_drop);
    assert!(nav.app.search().unwrap().matches.len() > 1);
    assert!(
        cursor_text(&nav.app).trim() == "Body marker250",
        "{:?}",
        (
            cursor_text(&nav.app),
            nav.app.cursor,
            nav.app.search().map(|s| s.matches.clone())
        )
    );
}

#[test]
fn endpoint_during_a_pending_search_stage_lands_and_previews_once() {
    use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
    use crossterm::event::Event;
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker25");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.app.search_stage.is_some());
    let reflows = nav.app.reflows;
    let mut keymap = Keymap::document_defaults();
    keymap.set_modes(
        &crate::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Isearch],
        &[],
    );
    let Resolution::Command(command) = keymap.feed(KeyEvent::new(KeyCode::End, KeyModifiers::NONE))
    else {
        panic!("End did not resolve to a named result command");
    };
    assert_eq!(command, Command::SelectionEnd);
    let Event::Key(key) = crate::tui::palette_event(command).unwrap() else {
        panic!("endpoint command did not adapt to the search handler");
    };
    nav.app.edit_search(key);
    let search = nav.app.search().unwrap();
    assert!(search.matches.len() > 1);
    assert_eq!(
        search.occurrences.selected,
        search.occurrences.occurrences.len() - 1
    );
    assert_eq!(nav.app.cursor, search.occurrences.selected().unwrap().row);
    assert_eq!(nav.app.reflows, reflows + 1);
    assert!(nav.app.search_stage.is_none());
    assert!(nav.app.pending_view.is_none());
}

#[test]
fn home_during_a_pending_single_match_stage_previews_the_match() {
    use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
    use crossterm::event::Event;
    let mut nav = folded_search_window();
    nav.app.start_search(1);
    type_query(&mut nav, "marker250");
    assert!(crate::tui::run_search_stage(&mut nav, false));
    assert!(nav.app.search_stage.is_some());
    let mut keymap = Keymap::document_defaults();
    keymap.set_modes(
        &crate::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Isearch],
        &[],
    );
    let Resolution::Command(command) =
        keymap.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE))
    else {
        panic!("Home did not resolve to a named result command");
    };
    assert_eq!(command, Command::SelectionStart);
    let Event::Key(key) = crate::tui::palette_event(command).unwrap() else {
        panic!("endpoint command did not adapt to the search handler");
    };
    nav.app.edit_search(key);
    let search = nav.app.search().unwrap();
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.selected, 0);
    assert_eq!(nav.app.cursor, search.matches[0]);
    assert_eq!(cursor_text(&nav.app).trim(), "Body marker250");
    assert!(nav.app.search_stage.is_none());
}

#[test]
fn visibility_commands_wait_for_the_stage_then_run() {
    use crate::tui::{run_visibility_command, run_waiting_command, spawn_view_update, ScreenSize};
    use crossterm::event::Event;
    let mut source = String::from("* Big\n** Inner\n");
    for line in 0..400 {
        source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
    }
    source.push_str("* Second\nTail\n");
    assert!(source.len() > 64 * 1024);
    let path = Path::new("big.org");
    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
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
        run_visibility_command(nav, &document, None, command, screen)
    };
    assert_eq!(run(&mut nav, ViewCommand::FoldLevel(1)), None);
    assert_eq!(nav.stage_wait, Some(ViewCommand::FoldLevel(1)));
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
    assert_eq!(nav.stage_wait, None);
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
    // A command the key handler carries out (`d`) comes back as its key.
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    assert_eq!(run(&mut nav, ViewCommand::ToggleDrawers), None);
    land_stage(&mut nav);
    assert_eq!(
        run_waiting_command(&mut nav, &document, None, screen),
        (
            true,
            Some(Event::Key(KeyEvent::new(
                KeyCode::Char('d'),
                KeyModifiers::NONE
            )))
        )
    );
    // With no stage, a command runs at once.
    assert_eq!(run(&mut nav, ViewCommand::Widen), None);
    assert_eq!(nav.stage_wait, None);
    assert_eq!(nav.app.narrowed_to, None);
}
