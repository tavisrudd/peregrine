fn test_layout(screen: crate::tui::ScreenSize) -> crate::tui::window::FrameLayout {
    use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};

    FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::HalfFrame),
        },
        1,
    )
}

use super::{
    Action, CandidateSource, FilePicker, RootChange, SearchSelection, SessionData, candidate_facts,
    ranked_order,
};
use crate::tui::label::color_directory_segments;
use crate::tui::message_log::MessageLog;
use crate::tui::navigation::buffer_list::finish_existence_check;
use crate::tui::tests::support as appearance;
use crate::tui::{
    App, ScreenSize,
    canvas::Canvas,
    navigation::{Buffer, Navigation},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The buffer on screen when a test's picker opens, where no test
/// selects it.
fn test_origin() -> (PathBuf, Option<String>) {
    (PathBuf::from("/nonexistent/pere-picker-origin.org"), None)
}

#[test]
fn open_picker_keeps_its_catalog_across_registration_publication() {
    use crate::tui::frame_state::{Fixture, session};
    use crate::tui::keymap::registry::prepare_fixture_registration;
    let fixture = Fixture::new("picker-registration");
    let mut runtime = session(&fixture, 100);
    let file = fixture.path("new.derived");
    fs::write(&file, "* Registered heading\n").unwrap();
    let picker = |catalog| {
        FilePicker::marked_buffers_with_navigation(
            &file,
            std::slice::from_ref(&file),
            test_origin(),
            None,
            catalog,
        )
    };
    let old = picker(runtime.registry.modes.clone());
    let pending = prepare_fixture_registration(runtime.frame.input.keymap.registration_source());
    runtime.publish_registration(pending).unwrap();
    let fresh = picker(runtime.registry.modes.clone());
    assert!(!std::sync::Arc::ptr_eq(&old.catalog, &fresh.catalog));
    assert_ne!(old.catalog.mode_for(&file), fresh.catalog.mode_for(&file));
    assert_eq!(
        fresh.catalog.mode_for(&file).name.namespace.segments(),
        &["ext"]
    );
    assert_ne!(old.labels[0].icon.glyph, fresh.labels[0].icon.glyph);
}

/// A window on `origin`, `height` rows tall.
fn window(origin: &Path, height: usize) -> Navigation {
    let app = App::new("* Origin\n", origin, 80, height);
    Navigation::new(app, None, false, origin.to_owned())
}

fn release_test_picker(
    root: &Path,
) -> (
    FilePicker,
    std::sync::mpsc::Receiver<super::release::Observation>,
) {
    let mut picker = FilePicker::from_directory(root, test_origin());
    picker.scan_job.as_mut().unwrap().wait_ready();
    assert!(picker.poll_scan());
    let (send, receive) = std::sync::mpsc::channel();
    picker.release_ticket = Some(super::release::Ticket::with_observer(move |observation| {
        send.send(observation).unwrap();
    }));
    (picker, receive)
}

fn queued_release_scan(picker: &mut FilePicker, files: Vec<PathBuf>) {
    let root = picker.root.clone();
    let ranks = picker.candidate_ranks.clone();
    let ticket = picker.release_ticket.clone();
    let mut job = super::WorkerJob::spawn("picker-release-test-result", move |permit| {
        let result = super::prepare_scan_result(
            permit,
            &root,
            &ranks,
            files,
            None,
            &crate::test_fixtures::CATALOG,
        );
        drop(ranks);
        let mut result = result?;
        result.release_ticket = ticket;
        Ok(result)
    });
    job.wait_ready();
    picker.scan_job = Some(job);
}

fn assert_final_release(receive: &std::sync::mpsc::Receiver<super::release::Observation>) {
    let observation = receive.recv().unwrap();
    assert!(observation.worker);
    assert!(matches!(receive.recv(), Err(std::sync::mpsc::RecvError)));
}

#[test]
fn cancel_retires_queued_listing_after_superseded_scan_releases() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
    let (mut picker, receive) = release_test_picker(fixture.path());
    let ticket = picker.release_ticket.clone();
    let ranks = picker.candidate_ranks.clone();
    let (proceed, wait) = std::sync::mpsc::channel();
    let (started, start) = std::sync::mpsc::channel();
    let superseded = super::WorkerJob::spawn("picker-release-test-old", move |_| {
        started.send(()).unwrap();
        wait.recv().unwrap();
        drop(ranks);
        drop(ticket);
        Ok(())
    });
    start.recv().unwrap();
    // Replacing a scan cancels its handle while its temporary storage may
    // remain live until its next cancellation boundary.
    drop(superseded);
    queued_release_scan(&mut picker, vec![fixture.path().join("entry.org")]);
    let screen = ScreenSize {
        width: 80,
        height: 30,
    };
    let origin = test_origin().0;
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    let action = picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        None,
        &mut nav,
        &SessionData::with_log(&messages),
        screen,
        test_layout(screen),
    );
    assert_eq!(action, Action::Closed);
    assert_eq!(nav.location().path, origin);
    drop(picker);
    assert!(matches!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    proceed.send(()).unwrap();
    assert_final_release(&receive);
}

#[test]
fn accepted_picker_releases_after_opening_a_ready_preview() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("entry.org", b"* Entry\n"),
        ("origin.org", b"* Origin\n"),
    ]);
    let (mut picker, receive) = release_test_picker(fixture.path());
    let origin = fixture.path().join("origin.org");
    let target = fixture.path().join("entry.org");
    picker.selected = picker
        .matches
        .iter()
        .position(|index| picker.candidates[*index] == target)
        .unwrap();
    picker.preview = super::Preview::new(super::PreviewOptions::FIND_FILE, (origin.clone(), None));
    let screen = ScreenSize {
        width: 80,
        height: 30,
    };
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    picker.show_selection(&mut nav, &session, screen.height);
    picker.preview.settle(&mut nav);
    let action = picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        &mut nav,
        &SessionData::with_log(&messages),
        screen,
        test_layout(screen),
    );
    assert_eq!(action, Action::Accepted { new_root: None });
    assert_eq!(nav.location().path, target);
    assert!(matches!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(picker);
    assert_final_release(&receive);
}

#[test]
fn parked_picker_retains_listing_and_query_until_final_replacement() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
    let (mut picker, receive) = release_test_picker(fixture.path());
    picker.query = "entry".into();
    picker.input_cursor = picker.query.len();
    let candidates = picker.candidates.clone();
    let mut overlay = crate::tui::overlay::Overlay::FilePicker(Box::new(picker));
    let parked = overlay.take_file_picker().unwrap();
    assert_eq!(parked.candidates, candidates);
    assert_eq!(parked.query, "entry");
    assert!(matches!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    // Zoxide cancellation restores this same owned picker rather than
    // rebuilding its listing or closing its release fence.
    overlay = crate::tui::overlay::Overlay::FilePicker(parked);
    assert!(matches!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(overlay);
    assert_final_release(&receive);
}

#[test]
fn successful_scan_merge_keeps_release_fence_until_picker_closes() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
    let (mut picker, receive) = release_test_picker(fixture.path());
    let discovered = fixture.path().join("discovered.org");
    queued_release_scan(&mut picker, vec![discovered.clone()]);
    assert!(picker.poll_scan());
    assert!(picker.candidates.contains(&discovered));
    assert!(picker.scan_job.is_none());
    assert!(matches!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(picker);
    assert_final_release(&receive);
}

#[test]
fn drawn_file_icon_retains_strict_measured_boundary() {
    let path = PathBuf::from("x.org");
    let mut picker = FilePicker::from_directory(Path::new("/nonexistent"), test_origin());
    picker.candidates = vec![path.clone()];
    picker.labels = vec![super::candidate_label(
        &picker.catalog,
        Path::new(""),
        &path,
    )];
    picker.matches = vec![0];
    let glyph = crate::mode::mode_for(&path).icon().glyph;
    let boundary = crate::tui::visible_width(glyph) + 4;
    for width in [boundary, boundary + 1] {
        let screen = ScreenSize { width, height: 30 };
        let layout = test_layout(screen);
        let mut canvas = Canvas::new(width, 30);
        picker.draw(&mut canvas, screen, layout).unwrap();
        assert_eq!(
            canvas.row_text(layout.panel.candidates.y).contains(glyph),
            width > boundary
        );
    }
}

#[test]
fn panel_draw_and_mouse_use_their_explicit_layouts() {
    use crate::tui::{search_ui, window::CandidateCapacity};
    let root = std::env::temp_dir().join(format!("pere-c305-panel-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let paths: Vec<_> = (0..32)
        .map(|i| {
            let path = root.join(format!("item{i:02}.org"));
            std::fs::write(&path, "* Item\n").unwrap();
            path
        })
        .collect();
    let mut picker = FilePicker::marked_buffers(&paths[0], &paths, test_origin());
    let app = App::new("* Heading\n", &paths[0], 54, 30);
    let mut nav = Navigation::new(app, None, false, paths[0].clone());
    let messages = MessageLog::default();
    let matches = picker.matches.clone();
    search_ui::check_presented_panel_mouse(
        CandidateCapacity::HalfFrame,
        |event, screen, layout, empty| {
            picker.selected = 0;
            picker.matches = if empty { Vec::new() } else { matches.clone() };
            picker.handle(
                event,
                None,
                &mut nav,
                &SessionData::with_log(&messages),
                screen,
                layout,
            );
            picker.selected
        },
    );
    search_ui::check_resolved_panel_draw(
        CandidateCapacity::HalfFrame,
        |canvas, screen, layout, empty| {
            picker.matches = if empty { Vec::new() } else { matches.clone() };
            picker.draw(canvas, screen, layout).unwrap();
        },
    );
    drop(picker);
    drop(nav);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn handle_cancels_to_the_origin_or_quits_the_launcher() {
    let dir = std::env::temp_dir().join(format!("pere-picker-handle-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.org");
    fs::write(&file, "* A\n").unwrap();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let esc = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let app = App::new("* Origin\n", &file, 80, 24);
    let mut nav = Navigation::new(app, None, false, file.clone());
    let mut picker = FilePicker::from_directory(&dir, test_origin());
    let action = picker.handle(
        esc.clone(),
        None,
        &mut nav,
        &session,
        screen,
        test_layout(screen),
    );
    assert_eq!(action, Action::Closed);
    // In the directory launcher's buffer, cancelling quits.
    let launcher = dir.join(crate::mode::LAUNCHER_NAME);
    let app = App::new("", &launcher, 80, 24);
    let mut nav = Navigation::new(app, None, false, launcher);
    let mut picker = FilePicker::from_directory(&dir, test_origin());
    let action = picker.handle(esc, None, &mut nav, &session, screen, test_layout(screen));
    assert_eq!(action, Action::Quit);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn page_keys_move_the_selection_a_page_and_the_preview_follows() {
    use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pere-picker-page-{unique}"));
    fs::create_dir_all(&dir).unwrap();
    let origin = dir.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files: Vec<_> = (0..40)
        .map(|index| {
            let path = dir.join(format!("note-{index:02}.org"));
            fs::write(&path, format!("* Note {index}\n")).unwrap();
            path
        })
        .collect();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let key = |code, kind| {
        Event::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    };
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &crate::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::FindFile],
        &[],
    );
    let mut resolved_event = |key, command| {
        assert_eq!(keymap.feed(key), Resolution::Command(command));
        Event::Key(key)
    };
    let messages = MessageLog::default();
    let app = App::new("* Origin\n", &origin, 80, 24);
    let mut nav = Navigation::new(app, None, false, origin.clone());
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    picker.query = "note".to_owned();
    picker.refresh();
    let page = crate::tui::half_page(picker.visible_candidate_rows(screen.height));
    let last = picker.match_count() - 1;
    assert!(page > 1 && page * 2 < last, "page {page}, last {last}");
    let start = picker.selected;
    let press_event = |picker: &mut FilePicker, nav: &mut Navigation, input: Event| {
        let action = picker.handle(
            input,
            None,
            nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        );
        assert_eq!(action, Action::Keep);
    };
    let press = |picker: &mut FilePicker, nav: &mut Navigation, code, kind| {
        press_event(picker, nav, key(code, kind));
    };
    let query = picker.query.clone();
    let input_cursor = picker.input_cursor;
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        ),
    );
    assert_eq!(picker.selected, start + page);
    assert_eq!(picker.query, query, "paging leaves the query unchanged");
    assert_eq!(picker.input_cursor, input_cursor);
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            Command::SelectionStart,
        ),
    );
    assert_eq!(picker.selected, 0);
    assert_eq!(picker.query, query, "Home leaves the query unchanged");
    assert_eq!(picker.input_cursor, input_cursor);
    let last = picker.match_count() - 1;
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            Command::SelectionEnd,
        ),
    );
    assert_eq!(picker.selected, last);
    assert_eq!(picker.query, query, "End leaves the query unchanged");
    assert_eq!(picker.input_cursor, input_cursor);
    picker.preview.pending_accept = true;
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            Command::SelectionEnd,
        ),
    );
    assert!(
        picker.preview.pending_accept,
        "an endpoint no-op preserves acceptance"
    );
    picker.preview.pending_accept = false;
    // Leave the legacy page-key assertions at their original starting
    // point after exercising the new endpoint commands.
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            Command::SelectionStart,
        ),
    );
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        ),
    );
    assert_eq!(picker.selected, start + page);
    press(
        &mut picker,
        &mut nav,
        KeyCode::PageDown,
        KeyEventKind::Press,
    );
    assert_eq!(picker.selected, start + 2 * page);
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            Command::HalfPageUp,
        ),
    );
    assert_eq!(picker.selected, start + page);
    // A kitty-protocol release does not move it again; a repeat does.
    press(
        &mut picker,
        &mut nav,
        KeyCode::PageDown,
        KeyEventKind::Release,
    );
    assert_eq!(picker.selected, start + page);
    press(
        &mut picker,
        &mut nav,
        KeyCode::PageDown,
        KeyEventKind::Repeat,
    );
    assert_eq!(picker.selected, start + 2 * page);
    press(&mut picker, &mut nav, KeyCode::PageUp, KeyEventKind::Press);
    assert_eq!(picker.selected, start + page);
    for _ in 0..10 {
        press(
            &mut picker,
            &mut nav,
            KeyCode::PageDown,
            KeyEventKind::Press,
        );
    }
    assert_eq!(picker.selected, last, "clamped at the end");
    picker.preview.settle(&mut nav);
    let selected = picker.selected_path().unwrap().to_owned();
    assert!(
        picker.preview.ready_for(&(selected, None)),
        "the preview follows the page key"
    );
    for _ in 0..10 {
        press(&mut picker, &mut nav, KeyCode::PageUp, KeyEventKind::Press);
    }
    assert_eq!(picker.selected, 0, "clamped at the start");
    picker.query = "no-matching-file".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 0);
    let empty_query = picker.query.clone();
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        ),
    );
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            Command::HalfPageUp,
        ),
    );
    assert_eq!(picker.selected, 0, "empty result lists stay at zero");
    assert_eq!(picker.query, empty_query);
    picker.query = "note-00".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 1);
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        ),
    );
    press_event(
        &mut picker,
        &mut nav,
        resolved_event(
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            Command::HalfPageUp,
        ),
    );
    assert_eq!(picker.selected, 0, "a one-result list stays selected");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recent_project_files_are_first_and_match_orderless_terms() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-files-{}-{unique}", std::process::id()));
    fs::create_dir_all(root.join(".git")).unwrap();
    let current = root.join("notes/alpha.org");
    let recent = root.join("src/beta.rs");
    fs::create_dir_all(current.parent().unwrap()).unwrap();
    fs::create_dir_all(recent.parent().unwrap()).unwrap();
    fs::write(&current, "* Alpha\n").unwrap();
    fs::write(&recent, "fn beta() {}\n").unwrap();
    let mut picker = FilePicker::new(
        &current,
        &[PathBuf::from("/outside/file.rs"), recent.clone()],
        test_origin(),
    );
    assert_eq!(picker.selected_path(), Some(current.as_path()));
    picker.query = "rs beta".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 1);
    assert_eq!(picker.selected_path(), Some(recent.as_path()));
    // Affixes apply to the path; the picker has no annotation to match.
    for (query, expected) in [
        ("^src", Some(&recent)),
        ("!src", Some(&current)),
        ("^beta", None),
        (",nb", None),
        ("~sbr", Some(&recent)),
    ] {
        picker.query = query.to_owned();
        picker.refresh();
        assert_eq!(
            picker.selected_path().filter(|_| picker.match_count() == 1),
            expected.map(PathBuf::as_path),
            "{query}"
        );
    }
    picker.query = "&zzz".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 2, "no annotation to match");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn flat_picker_paste_filters_query_without_accepting_embedded_newline() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("alphaz.org", b"* Alpha Z\n")]);
    let current = fixture.path().join("alphaz.org");
    let mut picker = FilePicker::new(&current, &[], test_origin());
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    let origin = test_origin().0;
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);

    assert_eq!(
        picker.handle(
            Event::Paste("alpha\n".to_owned()),
            Some(crate::tui::ViewCommand::InputSelfInsert),
            &mut nav,
            &session,
            screen,
            test_layout(screen),
        ),
        Action::Keep
    );
    assert_eq!(picker.query, "alpha");
    let key = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
    assert_eq!(
        picker.handle(
            Event::Key(key),
            None,
            &mut nav,
            &session,
            screen,
            test_layout(screen),
        ),
        Action::Keep
    );
    assert_eq!(picker.query, "alphaz");
    assert_eq!(picker.match_count(), 1);
    assert_eq!(picker.selected_path(), Some(current.as_path()));
}

#[test]
fn picker_junk_check_and_mode_binary_rule_read_one_extension_list() {
    for extension in crate::mode::HIDDEN_EXTENSIONS {
        for name in [
            format!("x.{extension}"),
            format!("x.{}", extension.to_uppercase()),
        ] {
            assert!(super::known_junk(Path::new(&name)), "{name}");
            assert!(crate::mode::is_binary(Path::new(&name)), "{name}");
        }
    }
    // Formerly only in the picker's own list, and only in lower case.
    for name in ["a.beam", "a.ELC", "a.Pyo"] {
        assert!(super::known_junk(Path::new(name)), "{name}");
    }
    assert!(!super::known_junk(Path::new("a.svg")));
    assert!(!super::known_junk(Path::new("a.rs")));
}

#[test]
fn root_inside_a_junk_named_directory_still_lists_its_files() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let outer = std::env::temp_dir().join(format!("pere-junk-ancestor-{unique}"));
    let root = outer.join("target/proj");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    let current = root.join("notes/alpha.org");
    fs::write(&current, "* Alpha\n").unwrap();
    fs::write(root.join("beta.md"), "# Beta\n").unwrap();
    fs::write(root.join("target/built.rs"), "fn built() {}\n").unwrap();
    let mut picker = FilePicker::new(&current, &[], test_origin());
    assert_eq!(picker.root, root);
    assert_eq!(picker.selected_path(), Some(current.as_path()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let listed: Vec<_> = picker
        .candidates
        .iter()
        .map(|path| path.strip_prefix(&root).unwrap().to_owned())
        .collect();
    assert!(
        listed.contains(&PathBuf::from("notes/alpha.org")),
        "{listed:?}"
    );
    assert!(listed.contains(&PathBuf::from("beta.md")), "{listed:?}");
    assert!(
        !listed.contains(&PathBuf::from("target/built.rs")),
        "{listed:?}"
    );
    fs::remove_dir_all(outer).unwrap();
}

fn toggle_fixture(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-{name}-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("notes/deep")).unwrap();
    fs::write(root.join("top.md"), "# Top\n").unwrap();
    fs::write(root.join("notes/deep/leaf.org"), "* Leaf\n").unwrap();
    root
}

#[test]
fn external_directory_choice_resets_same_root_and_installs_new_endpoints() {
    let root = toggle_fixture("zoxide-fresh-root");
    let mut picker = FilePicker::from_directory(&root, test_origin());
    picker.scan_job.as_mut().unwrap().wait_ready();
    assert!(picker.poll_scan());
    picker.query = "top".to_owned();
    picker.input_cursor = 2;
    picker.refresh();
    picker.jump_to(
        root.clone(),
        super::super::root_policy::RootPolicy {
            invocation_directory: root.clone(),
            project_root: Some(root.clone()),
        },
    );
    assert_eq!(picker.root(), root);
    assert!(picker.query.is_empty());
    assert_eq!(picker.input_cursor, 0);
    assert!(!picker.selection_explicit);
    assert!(picker.wanted_selection.is_none());
    assert_eq!(picker.root_policy.invocation_directory, root);
    picker.scan_job.as_mut().unwrap().wait_ready();
    assert!(picker.poll_scan());
    assert_eq!(
        picker.toggle_root(),
        Err("The project root is this directory".to_owned())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn toggle_root_alternates_between_the_buffers_directory_and_the_project_root() {
    let root = toggle_fixture("toggle-file");
    let current = root.join("notes/deep/leaf.org");
    let mut picker = FilePicker::new(&current, &[], test_origin());
    assert_eq!(picker.root, root);
    assert_eq!(picker.toggle_root(), Ok(true));
    assert_eq!(picker.root, root.join("notes/deep"));
    assert_eq!(picker.toggle_root(), Ok(true));
    assert_eq!(picker.root, root);
    // From an unrelated directory the first press goes home.
    picker.change_root(picker.new_search(root.join("notes")), RootChange::New);
    assert_eq!(picker.toggle_root(), Ok(true));
    assert_eq!(picker.root, root.join("notes/deep"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn toggle_root_from_a_directory_start_uses_the_start_directory() {
    let root = toggle_fixture("toggle-dir");
    let start = root.join("notes");
    let mut picker = FilePicker::from_directory(&start, test_origin());
    assert_eq!(picker.root, start);
    assert_eq!(picker.toggle_root(), Ok(true));
    assert_eq!(picker.root, root);
    assert_eq!(picker.toggle_root(), Ok(true));
    assert_eq!(picker.root, start);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_directory_start_lists_that_directorys_files_not_the_projects() {
    let root = toggle_fixture("start-dir");
    let start = root.join("notes");
    let mut picker = FilePicker::from_directory(&start, test_origin());
    assert_eq!(picker.root, start);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let listed: Vec<_> = picker
        .candidates
        .iter()
        .map(|path| path.strip_prefix(&start).unwrap().to_owned())
        .collect();
    assert!(
        listed.contains(&PathBuf::from("deep/leaf.org")),
        "{listed:?}"
    );
    assert!(
        picker
            .candidates
            .iter()
            .all(|path| path.starts_with(&start)),
        "{listed:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn toggle_root_says_so_when_home_is_the_project_root() {
    let root = toggle_fixture("toggle-same");
    let mut picker = FilePicker::new(&root.join("top.md"), &[], test_origin());
    assert_eq!(
        picker.toggle_root(),
        Err("The project root is this directory".to_owned())
    );
    assert_eq!(picker.root, root);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn toggle_root_without_a_project_says_so() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pere-toggle-none-{unique}"));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.md");
    fs::write(&file, "# A\n").unwrap();
    let mut picker = FilePicker::new(&file, &[], test_origin());
    if picker.root_policy.project_root.is_none() {
        assert!(picker.toggle_root().is_err());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn related_map_alt_root_sets_initial_project_picker_root() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-alt-root-{unique}"));
    let notes = root.join(".claude/notes");
    fs::create_dir_all(notes.join("review")).unwrap();
    fs::create_dir_all(notes.join(".git")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(notes.join(".pere-related-map"), "alt-root: ../..\n").unwrap();
    let current = notes.join("review/review.org");
    fs::write(&current, "* Review\n").unwrap();
    let picker = FilePicker::new(&current, &[], test_origin());
    assert_eq!(picker.root, root);
    assert_eq!(picker.selected_path(), Some(current.as_path()));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn included_directory_keeps_files_when_a_symlink_target_is_missing() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-broken-include-{unique}"));
    fs::create_dir_all(root.join(".claude/notes")).unwrap();
    fs::write(root.join(".fzfxinclude"), "notes\n").unwrap();
    fs::write(root.join(".claude/notes/review.org"), "* Review\n").unwrap();
    std::os::unix::fs::symlink(".claude/notes", root.join("notes")).unwrap();
    std::os::unix::fs::symlink("missing", root.join(".claude/notes/broken")).unwrap();
    let mut picker = FilePicker::from_directory(&root, test_origin());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(picker.echo().is_none(), "{:?}", picker.echo());
    assert!(
        picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/review.org"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tall_file_picker_uses_up_to_half_the_screen() {
    let mut picker = FilePicker::marked_buffers(Path::new("note.org"), &[], test_origin());
    picker.matches = vec![0; 100];
    assert_eq!(picker.panel_rows(80), 40);
    assert_eq!(picker.panel_rows(24), 12);
    assert_eq!(picker.panel_rows(10), 5);
}

#[test]
fn project_scan_keeps_picker_geometry_stable() {
    let mut picker =
        FilePicker::from_directory(Path::new("/tmp/pere-picker-layout"), test_origin());
    assert_eq!(picker.panel_rows(80), 40);
    picker.scan_job = None;
    picker.matches = vec![0; 50];
    assert_eq!(picker.panel_rows(80), 40);
    picker.matches.clear();
    assert_eq!(picker.panel_rows(80), 40);
    picker.matches.push(0);
    assert_eq!(picker.panel_rows(80), 40);
}

#[test]
fn startup_buffers_include_explicit_files_in_ignored_directories() {
    let root = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("node_modules/explicit.js", b"const value = 1;\n"),
    ]);
    let paths = [
        root.path().join(".git/config"),
        root.path().join("node_modules/explicit.js"),
    ];
    let picker = FilePicker::marked_buffers(&paths[0], &paths, test_origin());
    assert_eq!(picker.candidates, paths);
}

#[test]
fn startup_buffer_refresh_keeps_query_selection_and_argument_order() {
    let root = crate::test_fixtures::FixtureDir::new(&[
        ("first.org", b"* Heading\n"),
        ("second.org", b"* Heading\n"),
        ("third.org", b"* Heading\n"),
    ]);
    let first = root.path().join("first.org");
    let second = root.path().join("second.org");
    let third = root.path().join("third.org");
    let mut picker =
        FilePicker::marked_buffers(&first, &[first.clone(), second.clone()], test_origin());
    picker.query = ".org".to_owned();
    picker.input_cursor = picker.query.len();
    picker.refilter(Some(&second));
    assert_eq!(picker.selected_path(), Some(second.as_path()));
    assert!(picker.refresh_buffers(&[first.clone(), third.clone(), second.clone()]));
    assert_eq!(
        picker.candidates,
        [first.clone(), third.clone(), second.clone()]
    );
    assert_eq!(picker.query, ".org");
    assert_eq!(picker.input_cursor, 4);
    assert_eq!(picker.selected_path(), Some(second.as_path()));
    assert!(picker.refresh_buffers(&[first.clone(), third.clone()]));
    assert_eq!(picker.match_count(), 2);
    assert!(picker.selected_path().is_some());
}

#[test]
fn marked_buffers_deduplicate_files_and_filter_by_query() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("pere-buffer-{}-{unique}.org", std::process::id()));
    fs::write(&path, "* Heading\n").unwrap();
    let mut picker =
        FilePicker::marked_buffers(&path, &[path.clone(), path.clone()], test_origin());
    assert_eq!(picker.match_count(), 1);
    assert_eq!(picker.selected_path(), Some(path.as_path()));
    picker.query = "no-such-candidate".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 0);
    picker.query = "messages".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 0);
    fs::remove_file(path).unwrap();
}

#[test]
fn accepting_an_empty_buffer_picker_publishes_the_shared_notice() {
    let origin = PathBuf::from("/nonexistent/pere-empty-buffer-picker.org");
    let mut nav = window(&origin, 24);
    let mut picker = FilePicker::marked_buffers(&origin, &[], test_origin());
    let size = ScreenSize {
        width: 80,
        height: 24,
    };
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let action = picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        &mut nav,
        &session,
        size,
        test_layout(size),
    );
    std::assert_matches!(action, Action::Keep);
    assert_eq!(nav.app.echo_message.as_deref(), Some("No match"));
}

#[test]
fn marked_buffers_keep_virtual_resources_and_refresh_their_selection() {
    let root = crate::test_fixtures::FixtureDir::new(&[("open.org", b"* Open\n")]);
    let file = root.path().join("open.org");
    let first = crate::frontend::virtual_path("cards:C354").unwrap();
    let second = crate::frontend::virtual_path("cards:C353").unwrap();
    assert!(!first.exists());
    assert!(!second.exists());

    let mut picker = FilePicker::marked_buffers(
        &first,
        &[first.clone(), file.clone(), first.clone(), second.clone()],
        test_origin(),
    );
    assert_eq!(
        picker.candidates,
        [first.clone(), file.clone(), second.clone()]
    );
    picker.query = "C353".to_owned();
    picker.refresh();
    assert_eq!(picker.match_count(), 1);
    assert_eq!(picker.selected_path(), Some(second.as_path()));

    picker.query = "cards".to_owned();
    picker.refresh();
    picker.selected = 1;
    assert_eq!(picker.selected_path(), Some(second.as_path()));
    assert!(
        picker.refresh_buffers(&[second.clone(), first.clone(), second.clone(), file.clone(),])
    );
    assert_eq!(picker.query, "cards");
    assert_eq!(picker.match_count(), 2);
    assert_eq!(picker.candidates, [second.clone(), first, file]);
    assert_eq!(picker.selected_path(), Some(second.as_path()));
}

#[test]
fn narrow_prompt_sanitizes_the_root_directory_name() {
    let picker = FilePicker::from_directory(Path::new("/tmp/ev\x1b[31mRED"), test_origin());
    assert_eq!(picker.root_label(54), "Find file (ev?[31mRED)");
    assert!(!picker.root_label(100).contains('\x1b'));
    assert_eq!(picker.root_label(63), picker.root_label(54));
    assert!(!picker.root_label(64).contains("Find file ("));
    assert_eq!(picker.root_label(64), picker.root_label(65));
}

#[test]
fn log_stays_out_of_buffer_search() {
    let picker = FilePicker::marked_buffers(Path::new("note.org"), &[], test_origin());
    assert_eq!(picker.match_count(), 0);
}

/// Any generated buffer, not only `*log*`, previews the text its mode's
/// generator makes from the session data, and accepting keeps it.
#[test]
fn a_generated_buffer_previews_the_text_its_mode_generates() {
    let mut messages = MessageLog::default();
    messages.push("first".to_owned());
    messages.push("second".to_owned());
    let (origin, _) = test_origin();
    let tally = PathBuf::from(crate::mode::TALLY_PATH);
    let mut picker = FilePicker::marked_buffers(&origin, &[], test_origin());
    picker.labels.push(super::candidate_label(
        &picker.catalog,
        Path::new(""),
        &tally,
    ));
    picker.candidates.push(tally.clone());
    picker.matches.push(0);
    assert_eq!(picker.labels[0].text, "*tally*");
    let mut nav = window(&origin, 24);
    let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: "/session-launch".into(),
        project_root: None,
    });
    let mut session = SessionData::with_log(&messages);
    session.navigation = Some(&defaults);
    picker.show_selection(&mut nav, &session, 24);
    picker.preview.settle(&mut nav);
    assert!(picker.preview.ready_for(&(tally.clone(), None)));
    assert_eq!(nav.app.buffer.path(), tally);
    assert!(nav.app.source.contains("2 messages"), "{}", nav.app.source);
    assert!(nav.filesystem_navigation_context().is_none());
    assert!(std::sync::Arc::ptr_eq(
        nav.app
            .buffer
            .prepared_document()
            .resource()
            .navigation
            .as_ref()
            .unwrap(),
        &defaults,
    ));
    picker.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), origin);
    assert!(nav.filesystem_navigation_context().is_none());
    picker.show_selection(&mut nav, &session, 24);
    picker.preview.settle(&mut nav);
    assert!(picker.preview.ready_for(&(tally.clone(), None)));
    let Some(((path, None), Buffer::Document(document))) = picker
        .preview
        .accept(&mut nav)
        .map(|(key, provider)| (key, provider.split().1))
    else {
        panic!("a generated buffer is a document");
    };
    assert_eq!(path, tally);
    assert!(document.app.source.contains("2 messages"));
    assert!(std::sync::Arc::ptr_eq(
        document
            .app
            .buffer
            .prepared_document()
            .resource()
            .navigation
            .as_ref()
            .unwrap(),
        &defaults,
    ));
    nav.accept_picked((path, None), Buffer::Document(document));
    assert!(
        !nav.refresh_generated(&session),
        "acceptance records the actual prepared input version"
    );
}

/// A generated buffer opened by `?` or `g l` is made afresh, not
/// taken from its buried copy: `*help*` opened from another buffer lists
/// that buffer's keys. Its data version is recorded, so the refresh once
/// it is shown does not make it a second time.
#[test]
fn a_generated_buffer_is_made_afresh_over_its_buried_copy() {
    let mut messages = MessageLog::default();
    messages.push("first".to_owned());
    let (origin, _) = test_origin();
    let tally = PathBuf::from(crate::mode::TALLY_PATH);
    let mut nav = window(&origin, 24);
    let stale = crate::tui::App::new("* Stale\n", &tally, 80, 24);
    nav.buffers.bury(
        (tally.clone(), None),
        Buffer::Document(Box::new(crate::tui::navigation::DocumentBuffer {
            app: stale,
            source: None,
            stage_rx: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        })),
    );
    let session = SessionData::with_log(&messages);
    nav.open_generated(&tally, &session, 80, 24);
    nav.finish_generated_for_test(80, 24);
    assert_eq!(nav.current_path, tally);
    assert!(nav.app.source.contains("1 messages"), "{}", nav.app.source);
    assert!(!nav.refresh_generated(&session));
    assert!(nav.buffers.take(&(tally, None)).is_none());
}

#[test]
fn markdown_preview_and_acceptance_keep_the_shared_outline() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-md-picker-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let markdown = root.join("target.md");
    fs::write(&origin, "* Origin\n").unwrap();
    fs::write(&markdown, "# Parent\nIntro\n## Child\nBody\n").unwrap();
    let mut picker =
        FilePicker::marked_buffers(&origin, std::slice::from_ref(&markdown), test_origin());
    picker.query = "target.md".to_owned();
    picker.refresh();
    let mut nav = window(&origin, 24);
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    picker.preview.settle(&mut nav);
    assert_eq!(nav.app.outline.len(), 2);
    assert_eq!(nav.app.outline[1].path, "Parent / Child");
    let Some((_, Buffer::Document(document))) = picker
        .preview
        .accept(&mut nav)
        .map(|(key, provider)| (key, provider.split().1))
    else {
        panic!("a Markdown preview is a document");
    };
    assert!(document.source.unwrap().starts_with("* Parent\n"));
    assert_eq!(
        nav.app.buffer.path(),
        origin,
        "accepting puts the origin back first"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rust_preview_is_presented_only_after_visible_syntax_is_ready() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-rust-preview-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let rust = root.join("sample.rs");
    fs::write(&origin, "* Origin\n").unwrap();
    let source = (0..500)
        .map(|index| format!("fn item_{index}() -> usize {{ {index} }}\n"))
        .collect::<String>();
    fs::write(&rust, source).unwrap();
    let mut picker = FilePicker::marked_buffers(&origin, &[rust], test_origin());
    picker.query = "sample.rs".to_owned();
    picker.refresh();
    let mut nav = window(&origin, 12);
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 12);
    assert!(nav.source_view.is_none());
    picker.preview.settle(&mut nav);
    let mut view = nav.source_view.take().unwrap();
    assert!(view.first_viewport_ready());
    let mut frame = Canvas::new(80, 12);
    view.draw(&mut frame).unwrap();
    assert!(appearance::row_has_rgb_foreground(&frame, 1));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_scan_honors_gitignore_includes_and_generated_cache_exclusions() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-ignore-scan-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("__pycache__")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::write(root.join(".gitignore"), "ignored.py\nnotes/\n").unwrap();
    fs::write(
        root.join(".fzfxinclude"),
        "# Include project notes\nnotes\n",
    )
    .unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("notes/plan.org"), "* Plan\n").unwrap();
    fs::write(root.join("notes/cache.pyc"), b"\0bytecode").unwrap();
    fs::write(root.join("ignored.py"), "print('ignored')\n").unwrap();
    fs::write(root.join("cache.pyc"), b"\0bytecode").unwrap();
    fs::write(root.join("__pycache__/module.pyc"), b"\0bytecode").unwrap();
    let mut picker = FilePicker::from_directory(&root, test_origin());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        picker
            .candidates
            .iter()
            .any(|path| path.ends_with("src/main.rs"))
    );
    assert!(
        picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/plan.org"))
    );
    assert!(
        !picker
            .candidates
            .iter()
            .any(|path| path.ends_with("ignored.py"))
    );
    assert!(
        !picker
            .candidates
            .iter()
            .any(|path| path.ends_with("cache.pyc"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn binary_preview_keeps_the_current_view_and_reports_an_error() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-binary-preview-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let binary = root.join("blob.dat");
    fs::write(&origin, "* Origin\n").unwrap();
    fs::write(&binary, b"header\n\0\x1b[2Jcorrupt").unwrap();
    let mut picker = FilePicker::marked_buffers(&origin, &[binary], test_origin());
    let mut nav = window(&origin, 24);
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    picker.preview.settle(&mut nav);
    assert!(nav.source_view.is_none());
    assert_eq!(nav.app.buffer.path(), origin);
    assert!(
        picker
            .echo()
            .is_some_and(|status| status.contains("binary file"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn superseded_preview_cannot_replace_the_selected_file() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-stale-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let first = root.join("one.md");
    let second = root.join("two.md");
    fs::write(&first, "# First\n").unwrap();
    fs::write(&second, "# Second\n").unwrap();
    let mut picker = FilePicker::marked_buffers(&origin, &[first, second.clone()], test_origin());
    let mut nav = window(&origin, 24);
    picker.query = "one.md".to_owned();
    picker.refresh();
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    picker.query = "two.md".to_owned();
    picker.refresh();
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    // The first load may show on the way; the second one ends it.
    picker.preview.settle(&mut nav);
    assert!(picker.preview.ready_for(&(second, None)));
    assert_eq!(nav.app.outline[0].path, "Second");
    fs::remove_dir_all(root).unwrap();
}

/// `x b` in one window lists a buffer another window shows; choosing it
/// reuses that buffer, folds included, through the guarded reuse, while
/// each window keeps its own point, and cancelling leaves the other
/// window as it was.
#[test]
fn switching_to_another_window_buffer_shares_folds_and_keeps_each_window_point() {
    use crate::tui::navigation::{DocumentBuffer, Leave};
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-peer-buffer-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let (a, c) = (root.join("a.org"), root.join("c.org"));
    let mut text = String::new();
    for line in 0..40 {
        text.push_str(&format!("* Gamma {line}\nGamma body {line}\n\n"));
    }
    fs::write(&a, "* Alpha\nAlpha body\n").unwrap();
    fs::write(&c, &text).unwrap();
    let right = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    let mut nav = Navigation::new(
        App::new("* Alpha\nAlpha body\n", &a, 80, 24),
        None,
        false,
        a.clone(),
    );
    assert!(nav.split_window(right, 40, 24));
    assert!(nav.select_parked(right));
    let document = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &text, &c);
    let app = App::from_document(&document, &c, 80, 24);
    assert!(nav.switch_buffer(
        (c.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
        Leave::FORWARD,
    ));
    // Fold the first heading, then put point in a later body.
    nav.app.set_point_row(0);
    nav.app
        .key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    nav.app.set_point_row(8);
    let (right_point, folded) = (nav.app.cursor, nav.app.folded.clone());
    assert!(!folded.is_empty());
    assert!(nav.select_parked(WindowRef::PRIMARY));
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    // Folds belong to the buffer; point is this window's own, at the
    // buffer's start until this window has shown it.
    let open = |nav: &mut Navigation, point: usize| {
        let list = nav.buffer_list([WindowRef::PRIMARY, right]).paths();
        assert_eq!(list[0], nav.current_path);
        assert!(list.contains(&c));
        let mut picker = FilePicker::marked_buffers(&nav.current_path, &list, nav.key());
        picker.query = "c.org".to_owned();
        picker.refresh();
        picker.show_selection(nav, &session, 24);
        picker.preview.settle(nav);
        assert_eq!(nav.app.buffer.path(), c);
        assert_eq!((nav.app.cursor, &nav.app.folded), (point, &folded));
        picker
    };
    let accept = |nav: &mut Navigation, picker: &mut FilePicker| {
        let layout = nav.app.frame_layout();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let action = picker.handle(enter, None, nav, &session, screen, layout);
        std::assert_matches!(action, Action::Accepted { .. });
    };
    let start = nav.app.cursor;
    let mut picker = open(&mut nav, start);
    picker.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), a);
    assert!(nav.select_parked(right));
    assert_eq!(nav.current_path, c);
    assert_eq!((nav.app.cursor, &nav.app.folded), (right_point, &folded));
    assert!(nav.select_parked(WindowRef::PRIMARY));

    let mut picker = open(&mut nav, start);
    accept(&mut nav, &mut picker);
    assert_eq!(nav.current_path, c);
    assert!(nav.parked_view(right).is_some());
    nav.app.set_point_row(14);
    let left_point = nav.app.cursor;
    let buffer = nav.reuse(&(a.clone(), None)).unwrap();
    assert!(nav.switch_buffer((a.clone(), None), buffer, Leave::FORWARD));
    // Coming back, this window finds the buffer where it left it.
    let mut picker = open(&mut nav, left_point);
    accept(&mut nav, &mut picker);
    assert_eq!((nav.app.cursor, &nav.app.folded), (left_point, &folded));
    assert!(nav.select_parked(right));
    assert_eq!(nav.current_path, c);
    assert_eq!((nav.app.cursor, &nav.app.folded), (right_point, &folded));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn preview_error_stays_out_of_completion_rows() {
    let path = std::path::Path::new("/tmp/pere-preview-error-test.org");
    let mut picker = FilePicker::marked_buffers(path, &[], test_origin());
    picker.query = "search".to_owned();
    picker.input_cursor = 6;
    picker.preview.error = Some("Preview failed: invalid UTF-8".to_owned());
    let app = App::new("* Heading\n", path, 80, 20);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    picker.adjust_viewport(&mut nav, 20);
    let app = &nav.app;
    let layout = app.frame_layout();
    let panel = layout.frame_panel();
    let mut frame = Canvas::new(80, 20);
    picker
        .draw(
            &mut frame,
            ScreenSize {
                width: 80,
                height: 20,
            },
            layout,
        )
        .unwrap();
    let prompt = pere_text::strip_ansi(&frame.row_ansi(panel.prompt.y));
    let candidates = pere_text::strip_ansi(&frame.row_ansi(panel.candidates.y));
    assert!(prompt.contains("search"));
    assert!(!prompt.contains("Preview failed"));
    assert!(!candidates.contains("Preview failed"));
    assert_eq!(picker.echo(), Some("Preview failed: invalid UTF-8"));
    assert_eq!(
        picker.candidate_row_start(panel.candidates.y),
        panel.candidates.y
    );
}

#[test]
fn file_results_use_colored_type_icons_and_selected_chevron() {
    crate::test_fixtures::activate_catalog_faces();
    let path = std::env::temp_dir().join(format!("pere-picker-icon-{}.rs", std::process::id()));
    fs::write(&path, "fn main() {}\n").unwrap();
    let mut picker = FilePicker::marked_buffers(&path, std::slice::from_ref(&path), test_origin());
    let app = App::new("* Heading\n", &path, 80, 20);
    let mut nav = Navigation::new(app, None, false, path.clone());
    picker.adjust_viewport(&mut nav, 20);
    let app = &nav.app;
    let layout = app.frame_layout();
    let panel = layout.frame_panel();
    let mut frame = Canvas::new(80, 20);
    picker
        .draw(
            &mut frame,
            ScreenSize {
                width: 80,
                height: 20,
            },
            layout,
        )
        .unwrap();
    let result = frame.row_ansi(panel.candidates.y);
    let icon = frame.row(panel.candidates.y)[2];
    assert_eq!(
        frame.palette.rgb_of(icon.fg),
        Some([222, 143, 74]),
        "{result:?}"
    );
    assert!(pere_text::strip_ansi(&result).starts_with("»  "));
    fs::remove_file(path).unwrap();
}

#[test]
fn file_result_directories_fade_with_distance_from_basename() {
    let label = "outer/middle/near/file.rs";
    let styled = color_directory_segments(label);
    assert_eq!(pere_text::strip_ansi(&styled), label);
    assert!(styled.contains("\x1b[38;2;163;163;163mouter/"));
    assert!(styled.contains("\x1b[38;2;181;181;181mmiddle/"));
    assert!(styled.contains("\x1b[38;2;199;199;199mnear/"));
    assert!(styled.ends_with("\x1b[0mfile.rs"));
}

#[test]
fn find_file_scope_moves_by_parent_child_and_selected_directory() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-file-scope-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    let file = root.join("outer/inner/example.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "# Example\n").unwrap();
    let mut picker = FilePicker::new(&file, &[], test_origin());
    assert_eq!(picker.root, root);
    picker.query = "example".to_owned();
    picker.refresh();
    assert!(picker.selected_child_directory(1));
    assert_eq!(picker.root, root.join("outer"));
    assert_eq!(picker.query, "example");
    assert_eq!(picker.selected_path(), Some(file.as_path()));
    assert!(picker.parent_directory());
    assert!(picker.query.is_empty());
    assert!(picker.selected_directory());
    assert_eq!(picker.root, root.join("outer/inner"));
    assert!(!picker.selected_child_directory(1));
    assert!(picker.parent_directory());
    assert_eq!(picker.root, root.join("outer"));
    fs::remove_dir_all(root).unwrap();
}

/// `M-1` to `M-4` move the root that many directories toward the
/// selected file and stop at its directory, keeping the query and the
/// selected file.
/// `C-<up>` and `C-<down>` step through the roots this picker searched
/// from, restoring each one's query and selected file, also when only
/// the scan lists that file again; both ends wrap.
#[test]
fn root_history_steps_back_and_forward_restoring_query_and_selection() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-file-roots-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    let file = root.join("outer/example.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "# Example\n").unwrap();
    let top = root.join("top.md");
    fs::write(&top, "# Top\n").unwrap();
    let mut picker = FilePicker::new(&file, &[], test_origin());
    assert!(!picker.step_root(true));
    assert_eq!(picker.scan_notice(), Some("No other directory"));
    finish_scan(&mut picker);
    picker.query = "top".to_owned();
    picker.input_cursor = 3;
    picker.refresh();
    assert_eq!(picker.selected_path(), Some(top.as_path()));

    let outer = root.join("outer");
    assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
    finish_scan(&mut picker);
    assert_eq!(picker.selected_path(), Some(file.as_path()));

    // Back at the root, the query is restored at once; `top.md` left
    // the listing with the move down and comes back with the scan.
    assert!(picker.step_root(true));
    assert_eq!(picker.root, root);
    assert_eq!((picker.query.as_str(), picker.input_cursor), ("top", 3));
    assert_eq!(picker.selected_path(), None);
    finish_scan(&mut picker);
    assert_eq!(picker.selected_path(), Some(top.as_path()));

    // Both ends wrap, and stepping keeps the order.
    assert!(picker.step_root(true));
    assert_eq!(picker.root, outer);
    assert!(picker.query.is_empty());
    assert!(picker.step_root(true));
    assert_eq!(picker.root, root);
    assert!(picker.step_root(false));
    assert_eq!(picker.root, outer);
    let order: Vec<_> = picker
        .roots
        .iter()
        .map(|visit| visit.root.clone())
        .collect();
    assert_eq!(order, [outer, root.clone()]);

    let mut buffers = FilePicker::marked_buffers(&file, std::slice::from_ref(&file), test_origin());
    assert!(!buffers.step_root(true));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn child_directory_moves_by_a_count_and_stops_at_the_files_directory() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-file-levels-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    let file = root.join("a/b/c/deep.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "# Deep\n").unwrap();
    for (levels, expected) in [(1, "a"), (2, "a/b"), (3, "a/b/c"), (4, "a/b/c")] {
        let mut picker = FilePicker::new(&file, &[], test_origin());
        assert_eq!(picker.root, root);
        picker.query = "deep".to_owned();
        picker.input_cursor = 2;
        picker.refresh();
        assert!(picker.selected_child_directory(levels), "{levels}");
        assert_eq!(picker.root, root.join(expected), "{levels}");
        assert_eq!(picker.query, "deep", "{levels}");
        assert_eq!(picker.input_cursor, 2, "{levels}");
        assert_eq!(picker.selected_path(), Some(file.as_path()), "{levels}");
    }
    // At the file's directory every count stays put.
    let mut picker = FilePicker::new(&file, &[], test_origin());
    assert!(picker.selected_child_directory(4));
    for levels in 1..=4 {
        assert!(!picker.selected_child_directory(levels), "{levels}");
    }
    assert_eq!(picker.root, root.join("a/b/c"));
    fs::remove_dir_all(root).unwrap();
}

/// A directory outside any project: a hidden folder with a file, a
/// hidden file, and visible files, one under a visible folder.
fn hidden_fixture(name: &str, git: bool) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-{name}-{unique}"));
    fs::create_dir_all(root.join(".secret")).unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    if git {
        fs::create_dir_all(root.join(".git")).unwrap();
    }
    fs::write(root.join(".secret/vault.org"), "* Vault\n").unwrap();
    fs::write(root.join(".dotfile.org"), "* Dot\n").unwrap();
    fs::write(root.join("open.org"), "* Open\n").unwrap();
    fs::write(root.join("sub/plain.org"), "* Plain\n").unwrap();
    root
}

fn finish_scan(picker: &mut FilePicker) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn prepared_scan_job(
    picker: &FilePicker,
    name: &'static str,
    files: Vec<PathBuf>,
) -> super::WorkerJob<super::ScanResult> {
    let root = picker.root.clone();
    let existing_ranks = picker.candidate_ranks.clone();
    super::WorkerJob::spawn(name, move |permit| {
        super::prepare_scan_result(
            permit,
            &root,
            &existing_ranks,
            files,
            None,
            &crate::test_fixtures::CATALOG,
        )
    })
}

fn listed(picker: &FilePicker) -> Vec<String> {
    let mut names: Vec<String> = picker
        .candidates
        .iter()
        .map(|path| {
            path.strip_prefix(&picker.root)
                .unwrap()
                .display()
                .to_string()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn outside_a_project_the_scan_omits_hidden_files_and_the_prompt_says_so() {
    let root = hidden_fixture("hidden-off", false);
    let mut picker = FilePicker::from_directory(&root, test_origin());
    finish_scan(&mut picker);
    assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
    for width in [100, 54] {
        assert!(
            picker.scope_label(width).ends_with("hidden off"),
            "{}",
            picker.scope_label(width)
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn inside_a_project_hidden_files_stay_listed() {
    let root = hidden_fixture("hidden-project", true);
    let mut picker = FilePicker::from_directory(&root, test_origin());
    finish_scan(&mut picker);
    assert_eq!(
        listed(&picker),
        [
            ".dotfile.org",
            ".secret/vault.org",
            "open.org",
            "sub/plain.org"
        ]
    );
    assert!(!picker.scope_label(100).contains("hidden"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_query_order_prefers_depth_then_raw_path_length_and_stable_index() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("a/b/tui.rs", b"fn deep() {}\n"),
        ("src/tui.rs", b"fn shallow() {}\n"),
        ("src/tui/deep.rs", b"fn deeper() {}\n"),
        ("very-long-directory/tui.rs", b"fn long_shallow() {}\n"),
        ("a/é.rs", b"fn short_unicode() {}\n"),
        ("a/中.rs", b"fn long_unicode() {}\n"),
        ("z/tie.rs", b"fn first_tie() {}\n"),
        ("a/tie.rs", b"fn second_tie() {}\n"),
    ]);
    let root = fixture.path();
    let current = root.join("a/b/tui.rs");
    let recent = [
        "very-long-directory/tui.rs",
        "src/tui/deep.rs",
        "src/tui.rs",
        "a/中.rs",
        "a/é.rs",
        "z/tie.rs",
        "a/tie.rs",
    ]
    .map(|path| root.join(path));
    let mut picker = FilePicker::new(&current, &recent, test_origin());
    finish_scan(&mut picker);

    picker.query = "tui rs".to_owned();
    picker.refresh();
    assert_eq!(
        picker
            .matches
            .iter()
            .map(|index| picker.candidates[*index]
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned())
            .collect::<Vec<_>>(),
        [
            "src/tui.rs",
            "very-long-directory/tui.rs",
            "a/b/tui.rs",
            "src/tui/deep.rs"
        ],
        "directory depth precedes byte length; byte length orders peers"
    );

    picker.query = "tie rs".to_owned();
    picker.refresh();
    assert_eq!(
        picker
            .matches
            .iter()
            .map(|index| picker.candidates[*index]
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned())
            .collect::<Vec<_>>(),
        ["z/tie.rs", "a/tie.rs"],
        "equal depth and path length keep the original candidate order"
    );

    picker.query = "rs".to_owned();
    picker.refresh();
    let unicode_positions = [root.join("a/é.rs"), root.join("a/中.rs")].map(|path| {
        picker
            .matches
            .iter()
            .position(|index| picker.candidates[*index] == path)
            .unwrap()
    });
    assert!(
        unicode_positions[0] < unicode_positions[1],
        "relative path byte length, not rendered character count, ranks Unicode names"
    );

    picker.query.clear();
    picker.refresh();
    assert_eq!(
        picker.matches,
        (0..picker.candidates.len()).collect::<Vec<_>>(),
        "an empty query keeps current/recent listing order"
    );
    picker.query = "   ".to_owned();
    picker.refresh();
    assert_eq!(
        picker.matches,
        (0..picker.candidates.len()).collect::<Vec<_>>(),
        "a query with no terms keeps current/recent listing order"
    );
    picker.query = " | | ".to_owned();
    picker.refresh();
    assert_eq!(
        picker.matches,
        (0..picker.candidates.len()).collect::<Vec<_>>(),
        "empty OR groups keep current/recent listing order"
    );
}

#[test]
fn keyboard_choice_survives_a_better_async_candidate() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("deep/a-needle.rs", b"fn first() {}\n"),
        ("deep/b-needle.rs", b"fn second() {}\n"),
        ("needle.rs", b"fn shallow() {}\n"),
        ("origin.org", b"* Origin\n"),
    ]);
    let root = fixture.path();
    let first = root.join("deep/a-needle.rs");
    let chosen = root.join("deep/b-needle.rs");
    let shallow = root.join("needle.rs");
    let origin = root.join("origin.org");
    let mut picker = FilePicker::new(
        &first,
        std::slice::from_ref(&chosen),
        (origin.clone(), None),
    );
    picker.query = "needle".to_owned();
    picker.refresh();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    assert_eq!(
        picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        ),
        super::Action::Keep
    );
    assert_eq!(picker.selected_path(), Some(chosen.as_path()));

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "ranked arrow test",
        vec![shallow],
    ));
    finish_scan(&mut picker);
    assert_eq!(picker.selected_path(), Some(chosen.as_path()));
}

#[test]
fn pointer_choice_survives_a_better_async_candidate() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("deep/a-needle.rs", b"fn first() {}\n"),
        ("deep/b-needle.rs", b"fn second() {}\n"),
        ("needle.rs", b"fn shallow() {}\n"),
        ("origin.org", b"* Origin\n"),
    ]);
    let root = fixture.path();
    let first = root.join("deep/a-needle.rs");
    let chosen = root.join("deep/b-needle.rs");
    let shallow = root.join("needle.rs");
    let origin = root.join("origin.org");
    let mut picker = FilePicker::new(
        &first,
        std::slice::from_ref(&chosen),
        (origin.clone(), None),
    );
    picker.query = "needle".to_owned();
    picker.refresh();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = test_layout(screen);
    let panel = layout.frame_panel();
    let row = (picker.candidate_row_start(panel.candidates.y) + 1) as u16;
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    assert_eq!(
        picker.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left,),
                column: 0,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            layout,
        ),
        super::Action::Keep
    );
    assert_eq!(picker.selected_path(), Some(chosen.as_path()));

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "ranked pointer test",
        vec![shallow],
    ));
    finish_scan(&mut picker);
    assert_eq!(picker.selected_path(), Some(chosen.as_path()));
}

#[test]
fn a_failed_scan_still_ranks_the_known_files() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("nested/z.rs", b"fn z() {}\n"),
        ("a.rs", b"fn a() {}\n"),
    ]);
    let root = fixture.path();
    let later = root.join("nested/z.rs");
    let first = root.join("a.rs");
    let mut picker = FilePicker::new(&later, std::slice::from_ref(&first), test_origin());
    picker.query = "rs".to_owned();
    picker.refresh();
    // A missing scan root fails before discovery. Existing candidates and
    // their cached facts remain usable and must still get their rank order.
    picker.scan_job = Some(super::spawn_scan(
        &root.join("missing"),
        false,
        &picker.candidate_ranks,
        picker.release_ticket.clone(),
        picker.catalog.clone(),
    ));
    finish_scan(&mut picker);
    assert_eq!(picker.candidates, [later, first]);
    assert_eq!(picker.matches, [1, 0]);
    assert!(picker.scan_notice.is_some());
}

#[test]
fn scan_publishes_worker_order_even_when_every_discovered_path_is_a_duplicate() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("nested/z.rs", b"fn z() {}\n"),
        ("a.rs", b"fn a() {}\n"),
    ]);
    let root = fixture.path();
    let later = root.join("nested/z.rs");
    let first = root.join("a.rs");
    let mut picker = FilePicker::new(&later, std::slice::from_ref(&first), test_origin());
    picker.query = "rs".to_owned();
    picker.refresh();
    assert_eq!(
        picker.matches,
        [0, 1],
        "pending scan uses valid listing order"
    );

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "duplicate ranked scan test",
        vec![later.clone(), first.clone()],
    ));
    finish_scan(&mut picker);

    assert_eq!(picker.candidates, [later, first]);
    assert_eq!(picker.matches, [1, 0]);
}

#[test]
fn ranking_preparation_is_bounded_and_repeated_filtering_reuses_match_capacity() {
    let root = Path::new("/project");
    let candidates: Vec<_> = (0..512)
        .map(|index| root.join(format!("dir-{}/file-{index:04}.rs", index % 8)))
        .collect();
    let ranks: Vec<_> = candidates
        .iter()
        .map(|path| candidate_facts(&crate::test_fixtures::CATALOG, root, path).1)
        .collect();
    let permit = super::WorkerPermit::for_test();
    let (ranked, preparation_allocations) =
        crate::alloc_count::count_allocations(|| ranked_order(&permit, &[], &ranks).unwrap());
    assert_eq!(ranked.len(), candidates.len());
    assert!(
        preparation_allocations <= 2,
        "worker rank ordering allocated {preparation_allocations} times"
    );

    let mut picker = FilePicker::from_directory(root, test_origin());
    picker.candidates = candidates;
    (picker.labels, picker.candidate_ranks) =
        super::prepare_candidate_facts(&picker.catalog, root, &picker.candidates);
    picker.ranked_candidates = ranked
        .into_iter()
        .map(|candidate| match candidate {
            CandidateSource::Existing(index) | CandidateSource::Discovered(index) => index,
        })
        .collect();
    picker.matches = (0..picker.candidates.len()).collect();
    picker.query = "rs".to_owned();
    picker.refresh();
    let ranked_before = picker.ranked_candidates.clone();
    let capacity = picker.matches.capacity();
    picker.filter_history.clear();
    let (_, broad_allocations) = crate::alloc_count::count_allocations(|| picker.refilter(None));
    picker.query = "not-a-match".to_owned();
    picker.refilter(None);
    assert!(picker.matches.is_empty());
    assert_eq!(picker.matches.capacity(), capacity);
    picker.query = "rs".to_owned();
    picker.filter_history.clear();
    let (_, broad_again_allocations) =
        crate::alloc_count::count_allocations(|| picker.refilter(None));
    assert_eq!(picker.matches.len(), picker.candidates.len());
    assert_eq!(picker.matches.capacity(), capacity);
    assert_eq!(picker.ranked_candidates, ranked_before);
    assert_eq!(
        broad_again_allocations, broad_allocations,
        "repeated broad filtering has no ranking rebuild or match-growth work"
    );
}

#[test]
fn an_untouched_query_default_adopts_a_better_async_result() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("deep/needle.rs", b"fn deep() {}\n"),
        ("needle.rs", b"fn shallow() {}\n"),
    ]);
    let root = fixture.path();
    let current = root.join("deep/needle.rs");
    let shallow = root.join("needle.rs");
    let mut picker = FilePicker::new(&current, &[], test_origin());
    picker.query = "needle".to_owned();
    picker.refresh();
    assert_eq!(picker.selected_path(), Some(current.as_path()));

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "ranked picker test",
        vec![shallow],
    ));
    finish_scan(&mut picker);

    assert_eq!(
        picker.selected_path(),
        Some(root.join("needle.rs").as_path())
    );
}

#[test]
fn a_noop_home_choice_survives_a_better_async_candidate_without_cancelling_enter() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("deep/needle.rs", b"fn deep() {}\n"),
        ("needle.rs", b"fn shallow() {}\n"),
        ("origin.org", b"* Origin\n"),
    ]);
    let root = fixture.path();
    let current = root.join("deep/needle.rs");
    let shallow = root.join("needle.rs");
    let origin = root.join("origin.org");
    let mut picker = FilePicker::new(&current, &[], (origin.clone(), None));
    picker.query = "needle".to_owned();
    picker.refresh();
    picker.preview.pending_accept = true;
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    assert_eq!(
        picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        ),
        super::Action::Keep
    );
    assert_eq!(picker.selected_path(), Some(current.as_path()));
    assert!(
        picker.preview.pending_accept,
        "Home on the first match is a no-op"
    );

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "ranked Home test",
        vec![shallow],
    ));
    finish_scan(&mut picker);

    assert_eq!(picker.selected_path(), Some(current.as_path()));
    assert!(picker.preview.pending_accept);
}

#[test]
fn an_entered_selection_survives_async_ranking_and_keeps_pending_acceptance() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("deep/needle.rs", b"fn deep() {}\n"),
        ("needle.rs", b"fn shallow() {}\n"),
        ("origin.org", b"* Origin\n"),
    ]);
    let root = fixture.path();
    let current = root.join("deep/needle.rs");
    let shallow = root.join("needle.rs");
    let origin = root.join("origin.org");
    let mut picker = FilePicker::new(&current, &[], (origin.clone(), None));
    picker.query = "needle".to_owned();
    picker.refresh();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let mut nav = window(&origin, screen.height);
    let messages = MessageLog::default();
    let action = picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        &mut nav,
        &SessionData::with_log(&messages),
        screen,
        test_layout(screen),
    );
    assert_eq!(action, super::Action::Keep);
    assert!(picker.preview.pending_accept);
    assert_eq!(picker.selected_path(), Some(current.as_path()));

    picker.scan_job = Some(prepared_scan_job(
        &picker,
        "ranked pending-enter test",
        vec![shallow],
    ));
    finish_scan(&mut picker);

    assert_eq!(picker.selected_path(), Some(current.as_path()));
    assert!(picker.preview.pending_accept);
}

#[test]
fn toggling_hidden_rescans_both_ways_and_keeps_the_query_and_selection() {
    let root = hidden_fixture("hidden-toggle", false);
    let mut picker = FilePicker::from_directory(&root, test_origin());
    finish_scan(&mut picker);
    picker.query = "org".to_owned();
    picker.input_cursor = 3;
    picker.refresh();
    let kept = root.join("sub/plain.org");
    let position = picker
        .matches
        .iter()
        .position(|index| picker.candidates[*index] == kept)
        .unwrap();
    picker.selected = position;
    assert!(picker.toggle_hidden());
    finish_scan(&mut picker);
    assert_eq!(listed(&picker).len(), 4, "{:?}", listed(&picker));
    assert!(!picker.scope_label(100).contains("hidden off"));
    assert_eq!(picker.query, "org");
    assert_eq!(picker.selected_path(), Some(kept.as_path()));
    // Hidden files are matched too, not only listed.
    picker.query = "vault".to_owned();
    picker.refresh();
    assert_eq!(
        picker.selected_path(),
        Some(root.join(".secret/vault.org").as_path())
    );
    picker.query = "org".to_owned();
    picker.refilter(Some(&kept));
    assert!(picker.toggle_hidden());
    // The hidden entries go at once, before the rescan lands.
    assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
    finish_scan(&mut picker);
    assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
    assert_eq!(picker.query, "org");
    assert_eq!(picker.selected_path(), Some(kept.as_path()));
    assert!(picker.scope_label(54).ends_with("hidden off"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_root_decides_hidden_again_unless_the_user_chose() {
    let outer = hidden_fixture("hidden-root", false);
    let project = outer.join("proj");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(project.join(".hid")).unwrap();
    fs::write(project.join(".hid/h.org"), "* H\n").unwrap();
    let mut picker = FilePicker::from_directory(&outer, test_origin());
    assert!(!picker.show_hidden);
    assert!(picker.change_root(picker.new_search(project.clone()), RootChange::New));
    assert!(picker.show_hidden);
    finish_scan(&mut picker);
    assert!(listed(&picker).contains(&".hid/h.org".to_owned()));
    assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
    assert!(!picker.show_hidden);
    // An explicit choice sticks across roots.
    assert!(picker.toggle_hidden());
    assert!(picker.show_hidden);
    assert!(picker.change_root(picker.new_search(project), RootChange::New));
    assert!(picker.show_hidden);
    assert!(picker.toggle_hidden());
    assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
    assert!(!picker.show_hidden);
    fs::remove_dir_all(outer).unwrap();
}

#[test]
fn hidden_means_a_dot_name_anywhere_in_the_relative_path() {
    for hidden in [".a", "x/.b/c", "x/.c"] {
        assert!(super::is_hidden(Path::new(hidden)), "{hidden}");
    }
    for shown in ["a", "x/b.org", "a.b/c"] {
        assert!(!super::is_hidden(Path::new(shown)), "{shown}");
    }
}

#[test]
fn a_project_scan_lists_no_binary_files() {
    let root = std::env::temp_dir().join(format!("pere-binary-scan-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for (name, bytes) in [
        ("keep.txt", &b"text"[..]),
        ("keep.svg", b"<svg/>"),
        ("pic.png", b"x"),
        ("data.gz", b"x"),
        ("blob", b"a\0b"),
    ] {
        fs::write(root.join(name), bytes).unwrap();
    }
    let scan = super::scan_project(
        &super::WorkerPermit::for_test(),
        &root,
        true,
        &[],
        &crate::test_fixtures::CATALOG,
    )
    .unwrap();
    let names: Vec<_> = scan
        .files
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["keep.svg", "keep.txt"]);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_cut_short_listing_drops_only_its_unterminated_last_entry() {
    let root = Path::new("/r");
    assert_eq!(
        super::listed_paths(root, b"a.rs\0b.rs\0c.r", true),
        [root.join("a.rs"), root.join("b.rs")]
    );
    assert_eq!(
        super::listed_paths(root, b"a.rs\0b.rs\0", true),
        [root.join("a.rs"), root.join("b.rs")]
    );
    assert!(super::listed_paths(root, b"a.r", true).is_empty());
    assert_eq!(
        super::listed_paths(root, b"a.rs", false),
        [root.join("a.rs")]
    );
}

#[cfg(unix)]
#[test]
fn a_timed_out_scan_is_a_partial_listing_not_an_error() {
    if !crate::test_fixtures::run_isolated(
        "tui::file_picker::tests::a_timed_out_scan_is_a_partial_listing_not_an_error",
        |_| {},
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("a.md", b"# A\n")]);
    fixture.executable("rg", b"#!/bin/sh\nexec sleep 30\n");
    fixture.prepend_to_path();
    let scan_root = fixture.path().to_owned();
    // The fixture cannot complete before the expired deadline stops it.
    let job = super::WorkerJob::spawn_with_deadline(
        "Project scan",
        std::time::Duration::ZERO,
        move |permit| {
            super::scan_project(
                permit,
                &scan_root,
                true,
                &[],
                &crate::test_fixtures::CATALOG,
            )
        },
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let result = loop {
        if let Some(result) = job.poll() {
            break result;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let scanned = result.expect("a timed-out scan still returns its listing");
    assert!(
        scanned
            .notice
            .as_ref()
            .is_some_and(|notice| notice.contains("partial"))
    );
}

#[cfg(unix)]
#[test]
fn a_failed_include_scan_keeps_the_main_listing() {
    use std::os::unix::fs::PermissionsExt;
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-include-fails-{unique}"));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("locked")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join(".fzfxinclude"), "locked\n").unwrap();
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let mut picker = FilePicker::from_directory(&root, test_origin());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        picker
            .candidates
            .iter()
            .any(|path| path.ends_with("src/main.rs"))
    );
    assert!(
        picker
            .echo()
            .is_some_and(|status| status.starts_with("Include scan failed")),
        "{:?}",
        picker.echo()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn preview_follows_a_held_key_during_the_run() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-held-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files: Vec<_> = (0..20)
        .map(|index| {
            let path = root.join(format!("note-{index:02}.org"));
            fs::write(&path, format!("* Note {index}\n{}", "body\n".repeat(200))).unwrap();
            path
        })
        .collect();
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    let mut nav = window(&origin, 24);
    // Key repeat: a move every 15 ms, polled between moves as the event
    // loop does. A debounce that waits for 30 ms of quiet would show
    // nothing until the run ended.
    let mut shown = Vec::new();
    for _ in 0..files.len() {
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        std::thread::sleep(std::time::Duration::from_millis(15));
        while picker.preview.poll(&mut nav).is_some() {}
        if let Some(line) = nav.app.outline.first()
            && shown.last() != Some(&line.path)
        {
            shown.push(line.path.clone());
        }
        picker.step(1, false);
    }
    assert!(
        shown.len() >= 3,
        "the preview stood still during the run: {shown:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

/// Org files `note-00.org`… with `body_lines` lines each.
fn notes(root: &Path, count: usize, body_lines: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|index| {
            let path = root.join(format!("note-{index:02}.org"));
            fs::write(
                &path,
                format!("* Note {index}\n{}", "body\n".repeat(body_lines)),
            )
            .unwrap();
            path
        })
        .collect()
}

#[test]
fn after_a_run_stops_only_the_landed_selection_is_published() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-stop-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files = notes(&root, 12, 4000);
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    let mut nav = window(&origin, 24);
    // A held key: a move every 5 ms, polled between moves.
    for _ in 0..files.len() - 1 {
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        std::thread::sleep(std::time::Duration::from_millis(5));
        while picker.preview.poll(&mut nav).is_some() {}
        picker.step(1, false);
    }
    // The run stops on the last file: whatever older load finishes now,
    // nothing but the landed file is ever published.
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    let landed = "Note 11".to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut published = Vec::new();
    while picker.preview.waiting() {
        if picker.preview.poll(&mut nav).is_some() {
            published.push(nav.app.outline[0].path.clone());
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(published, [landed]);
    fs::remove_dir_all(root).unwrap();
}

/// Runs `moves` inputs over the preview of small Org notes as a held key
/// or wheel faster than the event loop polls: every load finishes
/// before the next input and nothing is polled until the run stops.
/// Returns what the first poll after the run publishes.
fn run_without_polls(moves: usize, input: impl Fn(&FilePicker, usize) -> Event) -> String {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-pile-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files = notes(&root, moves + 1, 1);
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    let mut nav = window(&origin, screen.height);
    picker.show_selection(&mut nav, &session, screen.height);
    for _ in 0..moves {
        picker.preview.wait_loaded();
        let event = input(&picker, screen.height);
        assert_eq!(
            picker.handle(event, None, &mut nav, &session, screen, test_layout(screen)),
            Action::Keep
        );
    }
    picker.preview.wait_loaded();
    // One poll: the landed file's own load is there, behind the loads
    // of every file the run passed.
    assert!(picker.preview.poll(&mut nav).is_some(), "nothing published");
    let shown = nav.app.outline[0].path.clone();
    fs::remove_dir_all(root).unwrap();
    shown
}

#[test]
fn a_held_key_that_outruns_the_polls_lands_on_its_selection_at_once() {
    let down =
        |_: &FilePicker, _: usize| Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(run_without_polls(8, down), "Note 8");
}

#[test]
fn a_wheel_run_that_outruns_the_polls_lands_on_its_selection_at_once() {
    let wheel = |picker: &FilePicker, height: usize| {
        let panel = test_layout(ScreenSize { width: 80, height }).frame_panel();
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: 4,
            row: picker.candidate_row_start(panel.candidates.y) as u16,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert_eq!(run_without_polls(8, wheel), "Note 8");
}

#[test]
fn loaded_preview_adoption_does_not_wait_for_a_second_frame_clock() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-adoption-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files = notes(&root, 4, 1);
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    let mut nav = window(&origin, 24);
    // The frame's output clock is tested by frame pacing. Lending an
    // interval to nested preparation must not gate state adoption too.
    picker
        .preview
        .set_frame_interval(std::time::Duration::from_secs(10));
    for _ in 0..files.len() {
        let expected = picker.selected_path().unwrap().to_owned();
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.preview.wait_loaded();
        assert!(picker.preview.poll(&mut nav).is_some());
        assert!(!picker.preview.waiting());
        assert_eq!(nav.app.buffer.path(), expected);
        picker.step(1, false);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ready_previews_adopt_during_scroll_runs_at_phone_and_desktop_widths() {
    use crate::tui::input_pace::Motion;
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-scroll-adoption-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files = notes(&root, 4, 1);
    for width in [54, 100] {
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, 24);
        nav.window_mut().fit(width, 24);
        picker
            .preview
            .set_frame_interval(std::time::Duration::from_secs(10));
        for _ in 0..files.len() {
            nav.pace.motion(Motion::Line(1), std::time::Instant::now());
            let expected = picker.selected_path().unwrap().to_owned();
            picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
            picker.preview.wait_loaded();
            assert!(picker.preview.poll(&mut nav).is_some());
            assert!(!picker.preview.waiting());
            assert_eq!(nav.app.buffer.path(), expected);
            picker.step(1, false);
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rapid_selection_ends_on_the_final_file() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-preview-burst-{unique}"));
    fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    fs::write(&origin, "* Origin\n").unwrap();
    let files: Vec<_> = (0..30)
        .map(|index| {
            let path = root.join(format!("note-{index:02}.org"));
            fs::write(&path, format!("* Note {index}\n{}", "body\n".repeat(2000))).unwrap();
            path
        })
        .collect();
    let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
    let mut nav = window(&origin, 24);
    for _ in 0..files.len() {
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.step(1, false);
    }
    picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
    picker.preview.settle(&mut nav);
    let last = files.last().unwrap();
    assert!(picker.preview.ready_for(&(last.clone(), None)));
    assert_eq!(nav.app.outline[0].path, "Note 29");
    assert!(!picker.waiting());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_landing_scan_keeps_a_pending_enter_the_selection_and_the_status() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-pending-enter-{unique}"));
    fs::create_dir_all(root.join(".git")).unwrap();
    let current = root.join("origin.org");
    let target = root.join("target.md");
    fs::write(&current, "* Origin\n").unwrap();
    fs::write(&target, "# Target\n").unwrap();
    for index in 0..20 {
        fs::write(root.join(format!("a-{index:02}.md")), "# A\n").unwrap();
    }
    let mut picker = FilePicker::new(&current, std::slice::from_ref(&target), test_origin());
    picker.step(1, false);
    assert_eq!(picker.selected_path(), Some(target.as_path()));
    // Enter while the preview is still loading, and a status to keep.
    picker.preview.pending_accept = true;
    picker.preview.error = Some("Preview failed for x: y".to_owned());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(picker.match_count() > 20);
    assert_eq!(picker.selected_path(), Some(target.as_path()));
    assert!(picker.preview.pending_accept);
    assert_eq!(picker.echo(), Some("Preview failed for x: y"));
    // Editing the query is what resets them.
    picker.query = "a-0".to_owned();
    picker.refresh();
    assert!(!picker.preview.pending_accept);
    assert!(picker.preview.error.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn non_utf8_names_and_include_aliases_list_real_files_once() {
    use crate::platform::ffi::OsStrExt;
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-names-{unique}"));
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::write(root.join(".gitignore"), "notes/\n").unwrap();
    let odd = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.org"));
    // Some filesystems (this host's /tmp) refuse names that are not UTF-8.
    let odd_created = fs::write(&odd, "* Odd\n").is_ok();
    fs::write(root.join("notes/plan.org"), "* Plan\n").unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    fs::write(
        root.join(".fzfxinclude"),
        format!(
            "notes\n./notes\n../{name}/notes\n{}\n",
            root.join("notes").display()
        ),
    )
    .unwrap();
    let mut picker = FilePicker::from_directory(&root, test_origin());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !picker.poll_scan() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if odd_created {
        assert!(picker.candidates.contains(&odd), "{:?}", picker.candidates);
    }
    assert_eq!(
        super::listed_paths(&root, b"caf\xe9.org\0", false),
        std::slice::from_ref(&odd)
    );
    assert!(picker.candidates.iter().all(|path| path.exists()));
    let plans = picker
        .candidates
        .iter()
        .filter(|path| path.ends_with("notes/plan.org"))
        .count();
    assert_eq!(plans, 1, "{:?}", picker.candidates);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn published_navigation_overrides_virtual_defaults_and_keeps_explicit_roots() {
    let root = toggle_fixture("provider-navigation");
    let home = root.join("notes/deep");
    let navigation = crate::resource::NavigationContext {
        directory: home.clone(),
        project_root: Some(root.clone()),
    };
    let current = crate::frontend::virtual_path("cards:other-project/packet.org").unwrap();
    let target = root.join("top.md");
    let mut picker = FilePicker::with_navigation(
        &current,
        std::slice::from_ref(&target),
        &HashSet::new(),
        test_origin(),
        Some(&navigation),
        crate::test_fixtures::catalog(),
    );
    assert_eq!(picker.root, root);
    assert_eq!(picker.root_policy.invocation_directory, home);
    assert_eq!(picker.selected_path(), Some(target.as_path()));
    assert!(picker.toggle_root().unwrap());
    assert_eq!(picker.root, home);
    assert!(picker.toggle_root().unwrap());
    assert_eq!(picker.root, root);
    let explicit = crate::frontend::root(&current).unwrap();
    let explicit_picker = FilePicker::starting_at(
        &current,
        &[],
        &HashSet::new(),
        test_origin(),
        (Some(explicit.clone()), Some(&navigation)),
        crate::test_fixtures::catalog(),
    );
    assert_eq!(explicit_picker.root, explicit);
    assert_eq!(explicit_picker.root_policy.project_root, Some(root.clone()));
    let launcher = FilePicker::from_directory(&explicit, test_origin());
    assert_eq!(launcher.root, explicit);
    let default = FilePicker::with_navigation(
        &current,
        &[],
        &HashSet::new(),
        test_origin(),
        None,
        crate::test_fixtures::catalog(),
    );
    assert_eq!(default.root, explicit);
    let marks = FilePicker::marked_buffers_with_navigation(
        &current,
        &[current.clone(), target],
        test_origin(),
        Some(&navigation),
        crate::test_fixtures::catalog(),
    );
    assert_eq!(marks.root, root);
    assert_eq!(marks.match_count(), 2);
    drop((picker, explicit_picker, launcher, default, marks));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn directory_only_navigation_does_not_infer_a_project_from_the_resource_uri() {
    let root = toggle_fixture("directory-only-navigation");
    let navigation = crate::resource::NavigationContext {
        directory: root.join("notes/deep"),
        project_root: None,
    };
    let current = crate::frontend::virtual_path("cards:project/single.org").unwrap();
    let picker = FilePicker::with_navigation(
        &current,
        &[],
        &HashSet::new(),
        test_origin(),
        Some(&navigation),
        crate::test_fixtures::catalog(),
    );
    assert_eq!(picker.root, navigation.directory);
    assert_eq!(
        picker.root_policy.invocation_directory,
        navigation.directory
    );
    assert!(picker.root_policy.project_root.is_none());
    drop(picker);
    fs::remove_dir_all(root).unwrap();
}

/// A picker under `$HOME` with long nested labels, so the root label shows
/// `~` and every row label truncates at phone width.
fn drawing_picker(query: &str) -> FilePicker {
    drawing_picker_in(query, crate::test_fixtures::catalog(), "rs")
}

/// [`drawing_picker`] under `catalog`, its candidates named with `extension`.
fn drawing_picker_in(
    query: &str,
    catalog: std::sync::Arc<pere_core::mode::Catalog>,
    extension: &str,
) -> FilePicker {
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set for tests"));
    let root = home.join("pere-c707");
    let mut picker = FilePicker::from_directory(&root, test_origin());
    picker.catalog = catalog;
    picker.candidates = (0..40)
        .map(|index| {
            root.join(format!(
                "gamma-directory/delta-directory/epsilon-directory/file-{index:02}.{extension}"
            ))
        })
        .collect();
    (picker.labels, picker.candidate_ranks) =
        super::prepare_candidate_facts(&picker.catalog, &root, &picker.candidates);
    picker.ranked_candidates = (0..picker.candidates.len()).collect();
    picker.query = query.to_owned();
    picker.input_cursor = query.len();
    picker.refresh();
    picker
}

#[test]
fn resolved_commands_own_file_query_and_cancellation() {
    use crate::tui::keymap::Command;
    let mut picker = drawing_picker("file");
    picker.input_cursor = 0;
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    let mut nav = window(Path::new("/nonexistent/origin.org"), screen.height);
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    assert_eq!(
        picker.handle_command(
            key(KeyCode::Esc),
            Some(Command::InputEnd),
            &mut nav,
            &session,
            screen,
            test_layout(screen)
        ),
        Action::Keep
    );
    assert_eq!(picker.input_cursor, 4);
    for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Backspace] {
        assert_eq!(
            picker.handle_command(
                key(code),
                None,
                &mut nav,
                &session,
                screen,
                test_layout(screen)
            ),
            Action::Keep
        );
        assert_eq!(picker.query, "file");
    }
    assert_eq!(
        picker.handle_command(
            key(KeyCode::Char('!')),
            Some(Command::MenuCancel),
            &mut nav,
            &session,
            screen,
            test_layout(screen)
        ),
        Action::Closed
    );
}

/// A warmed frame allocates only what the matcher costs to build, which
/// C172 owns: no scope label, prompt, row label or range allocation.
#[test]
fn warmed_draw_allocates_only_the_matcher() {
    fn marked(mode: &mut pere_core::mode::MajorMode) {
        mode.icon = Some(pere_core::mode::Icon {
            glyph: "Ж",
            ..crate::mode::RUST_MODE.icon()
        });
    }
    let (registered, _) = crate::tui::keymap::registry::registered_catalog(
        crate::tui::keymap::registry::DerivedMode {
            adjust: marked,
            ..crate::tui::keymap::registry::DerivedMode::of(&crate::mode::RUST_MODE)
        },
    );
    // Registered candidates keep the icon chosen when they were prepared.
    for (width, catalog, extension) in [
        (100, crate::test_fixtures::catalog(), "rs"),
        (54, crate::test_fixtures::catalog(), "rs"),
        (100, registered.clone(), "derived"),
        (54, registered.clone(), "derived"),
    ] {
        let picker = drawing_picker_in("file", catalog, extension);
        let screen = ScreenSize { width, height: 30 };
        let layout = test_layout(screen);
        let mut canvas = Canvas::new(width, 30);
        picker.draw(&mut canvas, screen, layout).unwrap();
        assert!(picker.matches.len() >= layout.panel.candidates.height);
        let (_, matcher) = crate::alloc_count::count_allocations(|| {
            std::hint::black_box(crate::tui::Orderless::with_options(
                &picker.query,
                crate::search_pattern::QueryOptions::PATH,
            ))
        });
        let (_, drawn) = crate::alloc_count::count_allocations(|| {
            picker.draw(&mut canvas, screen, layout).unwrap()
        });
        let prompt = canvas.row_text(layout.panel.prompt.y);
        let first = canvas.row_text(layout.panel.candidates.y);
        // Not vacuous: the frame shows the `~` scope and cut row labels.
        if width == 100 {
            assert!(prompt.contains("Find file ~/"), "{prompt:?}");
        }
        assert!(first.contains("file-"), "{first:?}");
        assert_eq!(first.contains('…'), width == 54, "{first:?}");
        assert_eq!(first.contains('Ж'), extension == "derived", "{first:?}");
        assert_eq!(
            drawn, matcher,
            "width {width}: draw allocated {drawn} times, the matcher {matcher}"
        );
    }
}

#[test]
fn scope_label_is_cached_per_root_width_and_hidden_flag() {
    let mut picker = drawing_picker("file");
    let draw = |picker: &FilePicker, width: usize| {
        let screen = ScreenSize { width, height: 30 };
        let layout = test_layout(screen);
        let mut canvas = Canvas::new(width, 30);
        picker.draw(&mut canvas, screen, layout).unwrap();
        canvas.row_text(layout.panel.prompt.y)
    };
    let sentinel = |picker: &FilePicker| {
        picker.draw_cache.borrow_mut().scope = "SENTINEL".to_owned();
    };
    let before = draw(&picker, 100);
    assert!(before.contains("Find file ~/"), "{before:?}");
    // A repeated frame reuses the label rather than building it again.
    sentinel(&picker);
    assert!(draw(&picker, 100).contains("SENTINEL"));
    // A different width, root or hidden flag rebuilds it.
    let narrow = draw(&picker, 54);
    assert!(!narrow.contains("SENTINEL"), "{narrow:?}");
    sentinel(&picker);
    assert!(draw(&picker, 54).contains("SENTINEL"));
    assert!(!draw(&picker, 100).contains("SENTINEL"));
    sentinel(&picker);
    picker.show_hidden = !picker.show_hidden;
    let toggled = draw(&picker, 100);
    assert!(!toggled.contains("SENTINEL"), "{toggled:?}");
    assert_eq!(toggled.contains("hidden off"), !picker.show_hidden);
    sentinel(&picker);
    picker.root = picker.root.join("gamma-directory");
    let moved = draw(&picker, 100);
    assert!(!moved.contains("SENTINEL"), "{moved:?}");
    assert!(moved.contains("gamma-directory"), "{moved:?}");
}

#[test]
fn include_listing_rejects_oversized_file() {
    let root = toggle_fixture("include-oversized");
    let include = root.join(".fzfxinclude");
    fs::write(&include, vec![b'x'; 1024 * 1024 + 1]).unwrap();
    let error = super::include_listing(
        &crate::worker::WorkerPermit::for_test(),
        &root,
        &include,
        false,
    )
    .unwrap_err();
    assert!(error.contains("byte limit"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn include_entries_stop_between_path_probes() {
    let root = toggle_fixture("include-cancel");
    let mut checks = 0;
    let result = super::include_entries(&root, "top.md\nnotes\ntop.md\n", || {
        checks += 1;
        if checks == 2 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(checks, 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_history_narrows_file_results_and_invalidates_replaced_candidates() {
    let mut picker = drawing_picker("=file-0");
    let old_count = picker.matches.len();
    picker.query = "=file-00".to_owned();
    picker.refresh();
    assert_eq!(picker.filter_history.visits(), old_count);
    let full = |picker: &FilePicker| {
        let matcher = crate::search_pattern::Orderless::with_options(
            &picker.query,
            crate::search_pattern::QueryOptions::PATH,
        );
        picker
            .ranked_candidates
            .iter()
            .copied()
            .filter(|&index| matcher.matches(&picker.labels[index].text))
            .collect::<Vec<_>>()
    };
    assert_eq!(picker.matches, full(&picker));
    for query in ["file-0", "file-0 | other", "!file-0", "!file-00", "file.*"] {
        picker.query = query.to_owned();
        picker.refresh();
        assert_eq!(picker.matches, full(&picker), "{query}");
    }
    let root = Path::new("/picker-history");
    let mut buffers = FilePicker::marked_buffers(
        root,
        &[root.join("alpha"), root.join("beta")],
        test_origin(),
    );
    buffers.query = "alp".to_owned();
    buffers.refresh();
    assert!(buffers.refresh_buffers(&[root.join("beta"), root.join("alpine")]));
    assert_eq!(buffers.matches.len(), 1);
    assert_eq!(buffers.candidates[buffers.matches[0]], root.join("alpine"));
}

#[test]
fn recent_files_list_as_last_known_and_a_gone_one_drops_after_the_check() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("a.org", b"* A\n"),
        ("b.org", b"* B\n"),
        ("gone.org", b"* Gone\n"),
    ]);
    let root = fixture.path();
    let (a, b, gone) = (
        root.join("a.org"),
        root.join("b.org"),
        root.join("gone.org"),
    );
    let mut nav = window(&a, 30);
    fs::remove_file(&gone).unwrap();
    let recent = [gone.clone(), b.clone()];
    let mut picker = FilePicker::with_navigation(
        &a,
        &recent,
        nav.known_absent(),
        test_origin(),
        None,
        crate::test_fixtures::catalog(),
    );
    // Nothing is known gone yet, so building the picker lists the deleted
    // file: it never asked the disk.
    assert_eq!(
        picker.candidate_paths(),
        [a.clone(), gone.clone(), b.clone()]
    );
    picker.selected = 2;
    picker.selection_explicit = true;
    nav.check_files(picker.candidate_paths().to_vec());
    assert!(finish_existence_check(&mut nav));
    assert!(nav.known_absent().contains(&gone));
    // The answer drops the row while the scan is still under way; the scan
    // then merges against the rows that stay.
    assert!(picker.scan_job.is_some());
    assert!(picker.drop_known_absent(nav.known_absent()));
    assert!(
        !picker.drop_known_absent(nav.known_absent()),
        "nothing left to drop"
    );
    assert_eq!(picker.candidate_paths(), [a.clone(), b.clone()]);
    assert_eq!(picker.selected_path(), Some(b.as_path()));
    finish_scan(&mut picker);
    assert!(!picker.candidate_paths().contains(&gone));
    assert_eq!(picker.selected_path(), Some(b.as_path()));
    // The next picker leaves the known-gone file out from the start.
    let again = FilePicker::with_navigation(
        &a,
        &recent,
        nav.known_absent(),
        test_origin(),
        None,
        crate::test_fixtures::catalog(),
    );
    assert_eq!(again.candidate_paths(), [a.clone(), b.clone()]);
    // A later check covers it again, so a recreated file returns.
    fs::write(&gone, b"* Back\n").unwrap();
    nav.check_files(again.candidate_paths().to_vec());
    assert!(finish_existence_check(&mut nav));
    let back = FilePicker::with_navigation(
        &a,
        &recent,
        nav.known_absent(),
        test_origin(),
        None,
        crate::test_fixtures::catalog(),
    );
    assert_eq!(back.candidate_paths(), [a, gone, b]);
}

#[test]
fn a_recent_file_gone_after_the_scan_drops_from_the_ranked_matches() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("a.rs", b"fn a() {}\n"),
        ("nested/z.rs", b"fn z() {}\n"),
        ("nested/y.rs", b"fn y() {}\n"),
    ]);
    let root = fixture.path();
    let (a, z, y) = (
        root.join("a.rs"),
        root.join("nested/z.rs"),
        root.join("nested/y.rs"),
    );
    let mut nav = window(&a, 30);
    let mut picker = FilePicker::with_navigation(
        &a,
        &[z.clone(), y.clone()],
        nav.known_absent(),
        test_origin(),
        None,
        crate::test_fixtures::catalog(),
    );
    finish_scan(&mut picker);
    picker.query = "rs".to_owned();
    picker.refresh();
    let before: Vec<PathBuf> = picker
        .matches
        .iter()
        .map(|index| picker.candidates[*index].clone())
        .collect();
    assert_eq!(before.len(), 3);
    let index = before.iter().position(|path| *path == y).unwrap();
    picker.selected = index;
    picker.selection_explicit = true;
    fs::remove_file(&z).unwrap();
    nav.check_files(picker.candidate_paths().to_vec());
    assert!(finish_existence_check(&mut nav));
    assert!(picker.drop_known_absent(nav.known_absent()));
    let after: Vec<PathBuf> = picker
        .matches
        .iter()
        .map(|index| picker.candidates[*index].clone())
        .collect();
    let expected: Vec<PathBuf> = before.into_iter().filter(|path| *path != z).collect();
    assert_eq!(
        after, expected,
        "the ranked order stays, less the gone file"
    );
    assert_eq!(picker.query, "rs");
    assert_eq!(picker.selected_path(), Some(y.as_path()));
    assert_eq!(picker.ranked_candidates.len(), picker.candidates.len());
}

#[test]
fn recent_candidates_take_their_mode_from_the_session_catalog() {
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("a.org", b"* A\n"),
        ("x.derived", b"launcher\n"),
    ]);
    let root = fixture.path();
    let (a, launcher) = (root.join("a.org"), root.join("x.derived"));
    let recent = [launcher.clone()];
    let listed = |catalog| {
        FilePicker::with_navigation(&a, &recent, &HashSet::new(), test_origin(), None, catalog)
            .candidate_paths()
            .to_vec()
    };
    assert_eq!(
        listed(crate::test_fixtures::catalog()),
        [a.clone(), launcher.clone()]
    );
    // A registered mode derived from the transient launcher visits no file.
    let (registered, _) = registered_catalog(DerivedMode::of(&crate::mode::FILES_MODE));
    assert_eq!(listed(registered), [a]);
}
