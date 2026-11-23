use super::super::entry_view::{EntryLaunch, EntryRootStart};
use super::super::keymap::Command;
use super::super::{App, ScreenSize};
use super::*;
use crate::test_fixtures::{FixtureDir, fixture};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;
use std::time::{Duration, Instant};

fn navigation(root: &Path) -> Navigation {
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "",
        &root.join("origin.org"),
    );
    let app = App::from_document(&document, &root.join("origin.org"), 100, 30);
    let mut nav = Navigation::new(app, None, false, root.join("origin.org"));
    let launch = EntryLaunch {
        mode: crate::test_fixtures::CATALOG.launcher(),
        invocation_directory: root.to_owned(),
        root: EntryRootStart::Explicit(root.to_owned()),
        pick_startup: None,
        query: String::new(),
    };
    let opening = launch
        .admit(
            &mut nav,
            ScreenSize {
                width: 100,
                height: 30,
            },
        )
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while opening.poll(&mut nav).is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    nav.primary.pick_invocation = Some(Invocation::new(Options {
        single: false,
        format: pick::Format::Text,
        types: pick::Types::DEFAULT,
        invocation_cwd: root.to_owned(),
        initial_query: "agents-guide".to_owned(),
        resume: None,
    }));
    configure(&mut nav);
    loop {
        let entries = nav.app.entries.as_mut().unwrap();
        entries.poll();
        entries.poll_selection(Some(&mut nav.selections));
        if entries.pick_ready() {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    nav
}

#[test]
fn ready_validation_is_rejected_after_query_collection_or_runtime_changes() {
    let fixture = FixtureDir::new(&[fixture!("tests/corpus/agents-guide.md")]);
    for mutation in 0..3 {
        let mut nav = navigation(fixture.path());
        let owner = nav.selected_window_ref();
        let authority = Invocation::authority(
            owner,
            nav.primary.runtime,
            nav.app.entries.as_ref().unwrap(),
            &nav.selections,
        );
        let candidate = nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .focused_candidate()
            .unwrap();
        let options = nav
            .primary
            .pick_invocation
            .as_ref()
            .unwrap()
            .options
            .clone();
        let (send, receive) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn_waking("pick-guard-test", move |permit| {
            let accepted = pick::validate_and_encode(&[candidate], &options, permit)?;
            send.send(()).unwrap();
            Ok(accepted)
        });
        receive.recv_timeout(Duration::from_secs(10)).unwrap();
        nav.primary.pick_invocation.as_mut().unwrap().acceptance =
            Some(Acceptance { authority, job });
        match mutation {
            0 => {
                nav.app.entries.as_mut().unwrap().command(
                    Command::InputSelfInsert,
                    KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
                );
            }
            1 => {
                let candidate = nav
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .focused_candidate()
                    .unwrap();
                nav.selections
                    .collect(candidate, crate::tui::selection::Captured::bare())
                    .unwrap();
            }
            _ => nav.primary.runtime = None,
        }
        assert!(poll(&mut nav, true).is_none());
        assert!(!nav.primary.pick_invocation.as_ref().unwrap().pending());
    }
}

#[test]
fn input_cancels_pending_accept_only_for_actionable_events() {
    use crossterm::event::{KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
    let fixture = FixtureDir::new(&[fixture!("tests/corpus/agents-guide.md")]);
    let mut nav = navigation(fixture.path());
    let invocation = nav.primary.pick_invocation.as_mut().unwrap();
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
    };
    for (event, cancels) in [
        (
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            false,
        ),
        (
            Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
            false,
        ),
        (mouse(MouseEventKind::Moved), false),
        (
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            true,
        ),
        (Event::Paste("x".into()), true),
        (mouse(MouseEventKind::Down(MouseButton::Left)), true),
        (mouse(MouseEventKind::Drag(MouseButton::Left)), true),
        (mouse(MouseEventKind::ScrollUp), true),
        (mouse(MouseEventKind::ScrollDown), true),
    ] {
        invocation.pending_explicit = true;
        invocation.on_input(&event, nav.app.entries.as_mut());
        assert_eq!(!invocation.pending_explicit, cancels, "{event:?}");
    }
}

#[test]
fn pick_eligibility_keeps_hosted_help_exception() {
    assert!(!Invocation::eligible(Command::Help, true, false));
    assert!(Invocation::eligible(Command::Help, true, true));
    assert!(!Invocation::eligible(Command::OpenProjectFile, true, true));
    assert!(Invocation::eligible(Command::OpenProjectFile, false, false));
    assert!(Invocation::eligible(Command::InputSelfInsert, true, false));
}

// The gate is the only refusal of `picker-mode` during a pick: raw key and
// pointer dispatch call `eligible` on the resolved command, and M-x availability
// asks it through `Command::available`.
#[test]
fn pick_gate_refuses_picker_mode_by_key_and_by_name() {
    for hosted in [false, true] {
        assert!(!Invocation::eligible(Command::PickerMode, true, hosted));
    }
    assert!(Invocation::eligible(Command::PickerMode, false, false));
    let mut context = super::super::keymap::CommandContext::for_mode(&crate::mode::DIRECTORY_MODE);
    context.minor.window = Some(super::super::keymap::Mode::EntrySearch);
    assert!(Command::PickerMode.available(&context));
    context.pick_invocation = true;
    assert!(!Command::PickerMode.available(&context));
}

/// `M-p` leaves the pick for browsing and, from the listing, returns to it:
/// the listing loses and regains the pick's configuration, and a
/// `--single` pick or an ordinary listing has nothing to leave.
#[test]
fn browse_and_resume_toggle_the_pick_on_its_listing() {
    let fixture = FixtureDir::new(&[fixture!("tests/corpus/agents-guide.md")]);
    let mut nav = navigation(fixture.path());
    assert!(nav.app.entries.as_ref().unwrap().pick_configured());
    let mut hook = browse(&mut nav);
    assert!(hook.is_some(), "a collecting pick can be left");
    assert!(nav.primary.pick_invocation.is_none());
    assert!(!nav.app.entries.as_ref().unwrap().pick_configured());
    assert!(
        browse(&mut nav).is_none(),
        "an ordinary listing has no pick"
    );
    resume(&mut nav, &mut hook);
    assert!(hook.is_none());
    assert!(nav.primary.pick_invocation.is_some());
    assert!(nav.app.entries.as_ref().unwrap().pick_configured());

    nav.primary.pick_invocation.as_mut().unwrap().options.single = true;
    assert!(browse(&mut nav).is_none(), "a single pick stays");
    assert!(nav.primary.pick_invocation.is_some());
}
