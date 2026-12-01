//! The executor's route, fall-through and loop effects, through the same
//! `execute` call the event loop makes.

use super::{Executed, Executor, Invocation, execute};
#[cfg(feature = "ext")]
use crate::tui::buffer::{BufferMarks, CommandEffects, SharedFreshness};
use crate::tui::frame_state::{Fixture, SessionRuntime, Turn, rust_session, session, show};
use crate::tui::input_orchestration::activate_key_modes;
use crate::tui::keymap::{Command, Resolution};
use crate::tui::navigation::PendingVisit;
use crate::tui::tests::support::TestOutput;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};

mod follow_links;
mod region;
mod sample_mode;
mod selections;

/// The loop locals an `Executor` borrows, owned for one test.
struct Locals {
    source: crate::document::OutlineDocument,
    output: crate::tui::presenter::UiOutput,
    captured_output: Rc<RefCell<TestOutput>>,
    pending_visit: Option<PendingVisit>,
    pending_entries: Option<crate::tui::entry_view::Opening>,
    root: PathBuf,
    recent: Vec<PathBuf>,
    picker_command: Option<Command>,
    admitted_scroll: bool,
}

impl Locals {
    fn new(runtime: &SessionRuntime) -> Self {
        let path = runtime.navigation.current_path.clone();
        let source = crate::document::OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            &std::fs::read_to_string(&path).unwrap_or_default(),
            &path,
        );
        let captured_output = Rc::new(RefCell::new(TestOutput::new()));
        Self {
            source,
            output: crate::tui::presenter::UiOutput::memory(captured_output.clone()),
            captured_output,
            pending_visit: None,
            pending_entries: None,
            root: path.parent().unwrap().to_owned(),
            recent: vec![path],
            picker_command: None,
            admitted_scroll: false,
        }
    }

    fn run(
        &mut self,
        runtime: &mut SessionRuntime,
        command: Command,
        invocation: Invocation<'_>,
    ) -> Executed {
        execute(
            command,
            invocation,
            &mut Executor {
                runtime,
                source: &self.source,
                target: None,
                output: &mut self.output,
                pending_visit: &mut self.pending_visit,
                pending_entries: &mut self.pending_entries,
                root_path: &self.root,
                recent_files: &self.recent,
                picker_command: &mut self.picker_command,
                admitted_scroll: &mut self.admitted_scroll,
            },
        )
    }
}

fn named() -> Invocation<'static> {
    Invocation {
        repeated: false,
        shift_translated: false,
        key: None,
        pointer_column: None,
        cancelled_step: None,
        cancelled_mode_toggle: false,
    }
}

fn keyed(code: KeyCode) -> Invocation<'static> {
    Invocation {
        key: Some(KeyEvent::new(code, KeyModifiers::NONE)),
        ..named()
    }
}

fn echo(runtime: &SessionRuntime) -> Option<String> {
    runtime
        .navigation
        .app
        .echo_message
        .as_deref()
        .map(str::to_owned)
}

/// The turn as a comparable label; `None` is the loop's fall-through.
fn turn(executed: Executed) -> Option<&'static str> {
    executed
        .expect("command execution succeeds")
        .map(|turn| match turn {
            Turn::Continue => "continue",
            Turn::Redraw => "redraw",
            Turn::Exit(crate::pick::Outcome::Cancelled) => "quit",
            Turn::Exit(_) => "exit",
        })
}

// Commands that leave the process or its terminal, run elsewhere below.
fn leaves_the_session(command: Command) -> bool {
    matches!(command, Command::Suspend | Command::EditInEditor)
}

#[test]
fn every_named_command_ends_its_turn_or_hands_off_to_the_picker() {
    let fixture = Fixture::new("executor-route");
    for command in Command::all().filter(|command| !leaves_the_session(*command)) {
        let mut runtime = session(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        let executed = turn(locals.run(&mut runtime, command, named()));
        let picker = matches!(
            command,
            Command::FindFileParentDirectory
                | Command::FindFileChildDirectory(_)
                | Command::FindFileAnchorDirectory
                | Command::FindFileToggleRoot
                | Command::FindFileToggleHidden
                | Command::FindFilePreviousRoot
                | Command::FindFileNextRoot
        );
        // Only find-file commands continue to the loop's picker; any other
        // named command must end the turn, with a mode notice when unhandled.
        assert_eq!(executed.is_none(), picker, "{command:?}");
        assert_eq!(
            locals.picker_command,
            picker.then_some(command),
            "{command:?}"
        );
        assert!(!locals.admitted_scroll, "{command:?}");
    }
}

#[test]
fn physical_page_and_unhandled_keys_fall_through() {
    let fixture = Fixture::new("executor-fall-through");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let point = runtime.navigation.app.cursor;

    // A physical PageDown leaves the half-page to the scroll-burst path.
    let page = keyed(KeyCode::PageDown);
    assert!(turn(locals.run(&mut runtime, Command::HalfPageDown, page)).is_none());
    assert!(locals.admitted_scroll);
    assert_eq!(runtime.navigation.app.cursor, point);

    // The same command by name runs in the view and ends the turn.
    locals.admitted_scroll = false;
    assert_eq!(
        turn(locals.run(&mut runtime, Command::HalfPageDown, named())),
        Some("redraw")
    );
    assert!(!locals.admitted_scroll);
    assert_ne!(runtime.navigation.app.cursor, point);

    // A key the view leaves unhandled continues to later input handling,
    // while the same command by name reports the mode it needs.
    let mode_command = Command::IsearchCompleteWord;
    assert!(mode_command.identity().mode.is_some());
    assert!(turn(locals.run(&mut runtime, mode_command, keyed(KeyCode::Tab))).is_none());
    assert_eq!(echo(&runtime), None);
    assert_eq!(
        turn(locals.run(&mut runtime, mode_command, named())),
        Some("redraw")
    );
    assert!(
        echo(&runtime).is_some_and(|text| text.contains("works only in")),
        "{:?}",
        echo(&runtime)
    );
}

#[test]
fn window_commands_wait_for_stages_and_split() {
    let fixture = Fixture::new("executor-windows");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let key = KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE);

    runtime.navigation.stage_rx = Some(crate::tui::spawn_view_update(&runtime.navigation.app));
    let staged = Invocation {
        key: Some(key),
        ..named()
    };
    assert_eq!(
        turn(locals.run(&mut runtime, Command::SplitWindowRight, staged)),
        Some("redraw")
    );
    assert_eq!(runtime.frame.selection.windows().len(), 1);
    assert_eq!(
        runtime
            .navigation
            .take_stage_wait()
            .map(|(d, key)| (d.command, key)),
        Some((Command::SplitWindowRight, Some(key)))
    );
    let stage = runtime.navigation.stage_rx.take().unwrap().recv().unwrap();
    runtime.navigation.app.adopt_stage(stage);

    assert_eq!(
        turn(locals.run(&mut runtime, Command::SplitWindowRight, named())),
        Some("redraw")
    );
    assert_eq!(runtime.frame.selection.windows().len(), 2);
    assert_eq!(
        turn(locals.run(&mut runtime, Command::DeleteOtherWindows, named())),
        Some("redraw")
    );
    assert_eq!(runtime.frame.selection.windows().len(), 1);
}

#[test]
fn kill_and_bury_wait_for_a_pending_return_and_quit_on_the_last_buffer() {
    let fixture = Fixture::new("executor-buffers");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    show(&mut runtime, &fixture, "b.org");
    assert_eq!(runtime.navigation.current_path, fixture.path("b.org"));

    assert_eq!(
        turn(locals.run(&mut runtime, Command::BuryBuffer, named())),
        Some("redraw")
    );
    // The return re-reads its file in the loop's pending visit.
    assert!(locals.pending_visit.is_some());
    // Meanwhile kill and bury wait, and window commands queue behind it.
    assert_eq!(
        turn(locals.run(&mut runtime, Command::KillBuffer, named())),
        Some("continue")
    );
    assert_eq!(runtime.navigation.current_path, fixture.path("b.org"));
    assert_eq!(
        turn(locals.run(&mut runtime, Command::SplitWindowRight, named())),
        Some("redraw")
    );
    std::assert_matches!(
        runtime.frame.input.window_wait,
        Some(crate::tui::frame_state::WindowWait::Command(
            Command::SplitWindowRight,
            None
        ))
    );
    assert_eq!(runtime.frame.selection.windows().len(), 1);

    // In a split, killing a window's last buffer deletes that window.
    let mut alone = session(&fixture, 100);
    let mut alone_locals = Locals::new(&alone);
    alone_locals
        .run(&mut alone, Command::SplitWindowRight, named())
        .unwrap();
    assert_eq!(alone.frame.selection.windows().len(), 2);
    assert_eq!(
        turn(alone_locals.run(&mut alone, Command::KillBuffer, keyed(KeyCode::Char('q')))),
        Some("continue")
    );
    assert_eq!(alone.frame.selection.windows().len(), 1);

    // The last buffer of the last window quits the session.
    assert_eq!(
        turn(alone_locals.run(&mut alone, Command::KillBuffer, named())),
        Some("quit")
    );
}

/// `core/exit` and `core/exit-quietly` both end the session; the quit wait
/// records which one, for the session's result.
#[test]
fn exit_and_exit_quietly_record_their_intent() {
    use crate::tui::quit_wait::ExitIntent;
    let fixture = Fixture::new("executor-exit");
    for (command, intent) in [
        (Command::Quit, ExitIntent::Quit),
        (Command::QuitQuietly, ExitIntent::Cancel),
    ] {
        let mut runtime = session(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        assert_eq!(runtime.quit_wait.exit_intent(), None);
        assert_eq!(
            turn(locals.run(&mut runtime, command, named())),
            Some("quit")
        );
        assert_eq!(runtime.quit_wait.exit_intent(), Some(intent));
    }
}

#[test]
fn diagnostics_and_overlays_report_through_their_owners() {
    let fixture = Fixture::new("executor-overlays");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    assert_eq!(
        turn(locals.run(&mut runtime, Command::ToggleDamageOverlay, named())),
        Some("redraw")
    );
    assert!(echo(&runtime).is_some());
    assert_eq!(
        turn(locals.run(&mut runtime, Command::Execute, named())),
        Some("redraw")
    );
    assert!(matches!(
        runtime.frame.input.overlay,
        crate::tui::overlay::Overlay::CommandPalette(_)
    ));
    // M-x refuses to replace an open prompt.
    assert_eq!(
        turn(locals.run(&mut runtime, Command::Execute, named())),
        Some("redraw")
    );
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("Close the current prompt before M-x")
    );
    // A modeline click without its pointer column changes nothing.
    assert_eq!(
        turn(locals.run(&mut runtime, Command::ModelineOpenPath, named())),
        Some("continue")
    );
    assert!(locals.pending_entries.is_none());
}

/// A logging editor stub records the arguments of each handoff.
fn logging_editor(dir: &std::path::Path) -> (crate::tui::external::editor::Controller, PathBuf) {
    use crate::tui::external::editor::{Completion, Controller, Provider, Settings, TerminalUse};
    let log = dir.join("editor.log");
    let script = dir.join("editor.sh");
    std::fs::write(
        &script,
        format!(
            "printf '%s\\n' \"$@\" > '{log}.pending' && mv '{log}.pending' '{log}'\n",
            log = log.display()
        ),
    )
    .unwrap();
    let provider = Provider::capture(
        |key| match key {
            "PERE_EDITOR" => Some(format!("sh '{}'", script.display())),
            "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE" => Some("emacs".into()),
            _ => None,
        },
        Settings {
            terminal: Some(TerminalUse::None),
            completion: Some(Completion::Detached),
            describe: false,
        },
    )
    .unwrap();
    (Controller::new(Ok(provider)), log)
}

fn editor_arguments(
    runtime: &mut SessionRuntime,
    locals: &mut Locals,
    log: &std::path::Path,
) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !log.is_file() {
        runtime.editor.poll(&mut locals.output).unwrap();
        assert!(
            std::time::Instant::now() < deadline,
            "editor stub never ran"
        );
        std::thread::yield_now();
    }
    std::fs::read_to_string(log).unwrap()
}

/// Whether `M-x open-in-editor` offers the command, as the palette that
/// `M-x` opens filters it.
fn palette_offers_editor(runtime: &mut SessionRuntime, locals: &mut Locals) -> bool {
    use crate::tui::overlay::Overlay;
    assert_eq!(
        turn(locals.run(runtime, Command::Execute, named())),
        Some("redraw")
    );
    let Overlay::CommandPalette(palette) = &mut runtime.frame.input.overlay else {
        panic!("M-x opens the palette");
    };
    palette.set_query("open-in-editor");
    palette.refresh();
    let offered = palette.selected_command() == Some(Command::EditInEditor);
    runtime.frame.input.overlay = Overlay::None;
    offered
}

#[test]
fn editor_handoff_names_the_selected_view_location() {
    let fixture = Fixture::new("executor-editor");

    // A document hands off point's physical origin; M-x offers it there,
    // with the tree focused as well.
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let (editor, log) = logging_editor(&fixture.path(""));
    runtime.editor = editor;
    assert!(palette_offers_editor(&mut runtime, &mut locals));
    runtime.navigation.app.enter_tree();
    assert!(palette_offers_editor(&mut runtime, &mut locals));
    runtime.navigation.app.cancel_tree();
    runtime
        .navigation
        .app
        .named_input_command(Command::LineDown);
    let (line, column) = runtime
        .navigation
        .app
        .editor_origin()
        .unwrap()
        .line_column();
    assert_eq!(
        turn(locals.run(&mut runtime, Command::EditInEditor, named())),
        Some("redraw")
    );
    assert_eq!(echo(&runtime).as_deref(), Some("Opening editor…"));
    assert_eq!(
        editor_arguments(&mut runtime, &mut locals, &log),
        format!("+{line}:{column}\n{}\n", fixture.path("a.org").display())
    );
    runtime.editor.cancel();

    // A source view hands off its line and character column.
    std::fs::remove_file(&log).unwrap();
    let mut source = rust_session(&fixture, 100);
    let mut locals = Locals::new(&source);
    let (editor, log) = logging_editor(&fixture.path(""));
    source.editor = editor;
    let path = source.navigation.current_path.clone();
    assert!(palette_offers_editor(&mut source, &mut locals));
    turn(locals.run(&mut source, Command::LineDown, named()));
    turn(locals.run(&mut source, Command::ForwardWord, named()));
    let view = source.navigation.source_view.as_ref().unwrap();
    let expected = format!(
        "+{}:{}\n{}\n",
        view.mark().source_line,
        view.editor_column(),
        path.display()
    );
    assert_eq!(
        turn(locals.run(&mut source, Command::EditInEditor, named())),
        Some("redraw")
    );
    assert_eq!(editor_arguments(&mut source, &mut locals, &log), expected);
    source.editor.cancel();

    // A generated buffer has no file position: M-x hides the command,
    // and run anyway nothing starts.
    let mut generated = session(&fixture, 100);
    let mut locals = Locals::new(&generated);
    turn(locals.run(&mut generated, Command::Help, named()));
    generated.navigation.finish_generated_for_test(100, 30);
    assert!(!palette_offers_editor(&mut generated, &mut locals));
    assert_eq!(
        turn(locals.run(&mut generated, Command::EditInEditor, named())),
        Some("redraw")
    );
    assert_eq!(
        echo(&generated).as_deref(),
        Some("Editor open failed: This row has no source file position")
    );
    assert!(!generated.editor.pending());
}

// Cursor commands also name visibility changes; the cursor arm must take
// them first, in ordinary windows and under a native search's input mode.
#[test]
fn cursor_commands_reach_the_cursor_owner_before_visibility() {
    let fixture = Fixture::new("executor-cursor-order");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    for search in [false, true] {
        if search {
            runtime.navigation.app.start_search(1);
            assert!(runtime.navigation.input_mode().is_some());
        }
        assert!(Command::ForwardChar.changes_visibility());
        runtime.frame.input.admit_controller();
        assert_eq!(
            turn(locals.run(&mut runtime, Command::ForwardChar, keyed(KeyCode::Right))),
            Some("redraw")
        );
        // Only the cursor owner takes the input's publication permit.
        assert!(
            runtime.frame.input.current_cursor_publication.is_none(),
            "search {search}"
        );
    }
}

// An open mark picker keeps its own PopMark: visibility must not run it.
#[test]
fn an_open_mark_picker_keeps_pop_mark() {
    let fixture = Fixture::new("executor-mark-picker");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    turn(locals.run(&mut runtime, Command::End, named()));
    assert_eq!(
        turn(locals.run(&mut runtime, Command::ShowFileMarks, named())),
        Some("redraw")
    );
    assert!(matches!(
        runtime.frame.input.overlay,
        crate::tui::overlay::Overlay::MarkPicker(_)
    ));
    let point = runtime.navigation.app.cursor;
    // The key continues to the picker; nothing here pops the mark.
    assert!(turn(locals.run(&mut runtime, Command::PopMark, keyed(KeyCode::Char('b')))).is_none());
    assert!(matches!(
        runtime.frame.input.overlay,
        crate::tui::overlay::Overlay::MarkPicker(_)
    ));
    assert_eq!(runtime.navigation.app.cursor, point);
}

// The zoxide jump opens its hosted menu; the host then takes the commands it
// offers before any route, so `Quit` cancels the menu instead of the session.
// The loop's gate refuses, before admission, what the menu does not offer.
#[test]
fn the_hosted_menu_runs_before_the_route() {
    use crate::tui::overlay::{Overlay, hosted_refuses};
    let fixture = Fixture::new("executor-hosted");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    assert_eq!(
        turn(locals.run(&mut runtime, Command::ZoxideJump, named())),
        Some("continue")
    );
    assert!(matches!(runtime.frame.input.overlay, Overlay::Zoxide(_)));
    assert!(hosted_refuses(&runtime, Command::EnlargeWindow));
    for offered in [
        Command::Execute,
        Command::ZoxideJump,
        Command::MenuCancel,
        Command::InputSelfInsert,
    ] {
        assert!(!hosted_refuses(&runtime, offered), "{offered:?}");
    }
    // A command the host passes reaches its route with the menu still open.
    assert_eq!(
        turn(locals.run(&mut runtime, Command::ToggleDamageOverlay, named())),
        Some("redraw")
    );
    assert!(matches!(runtime.frame.input.overlay, Overlay::Zoxide(_)));
    assert_eq!(
        turn(locals.run(&mut runtime, Command::Quit, named())),
        Some("redraw")
    );
    assert!(runtime.frame.input.overlay.is_none());
    assert!(locals.pending_entries.is_none());
    assert!(!hosted_refuses(&runtime, Command::EnlargeWindow));
}

fn install_registered(
    runtime: &mut SessionRuntime,
    spec: crate::tui::keymap::registry::CommandSpec<'_>,
) -> Command {
    let (keymap, command) = crate::tui::keymap::registry::registered_keymap(spec);
    runtime.registry = keymap.registry().clone();
    runtime.navigation.registry = runtime.registry.clone();
    runtime
        .navigation
        .app
        .configure_registry(runtime.registry.clone());
    runtime.frame.input.keymap = keymap;
    command
}

fn assert_command_refusal(
    runtime: &SessionRuntime,
    expected: crate::tui::interaction_diagnostics::CommandRefusal,
) {
    use crate::tui::{interaction_diagnostics::Reason, message_log::EntryKind};
    let report = runtime
        .messages
        .entries()
        .filter_map(|entry| match &entry.kind {
            EntryKind::InteractionRejected(report) => Some(report),
            _ => None,
        })
        .last()
        .expect("typed rejection evidence");
    assert_eq!(report.reason, Reason::Command(expected));
    assert!(report.command.starts_with("ext/"));
    assert!(!report.context["selected_window"].is_null());
    assert!(!report.context["view"].is_null());
    assert_eq!(report.file, runtime.navigation.current_path);
}

#[test]
fn registered_commands_share_native_routing_and_capability_refusal() {
    use crate::tui::keymap::registry::{Requirement, native_runs, spec};
    for source in [false, true] {
        let fixture = Fixture::new("registered-execution");
        let mut runtime = if source {
            rust_session(&fixture, 100)
        } else {
            session(&fixture, 100)
        };
        let mut needs_document = spec("document");
        needs_document
            .interactive
            .requires
            .push(Requirement::Document);
        let command = install_registered(&mut runtime, needs_document);
        let mut locals = Locals::new(&runtime);
        for invocation in [named(), keyed(KeyCode::Char('h'))] {
            let before = native_runs(&runtime);
            locals.run(&mut runtime, command, invocation).unwrap();
            assert_eq!(native_runs(&runtime), before + usize::from(!source));
            if source {
                assert_command_refusal(&runtime, crate::tui::interaction_diagnostics::CommandRefusal::UnmetInteractiveRequirement);
                assert_eq!(
                    runtime
                        .navigation
                        .source_view
                        .as_ref()
                        .unwrap()
                        .echo_message(),
                    Some("Command is unavailable here")
                );
            }
        }
        let (_, command) = crate::tui::keymap::registry::registered_keymap(spec("hello"));
        let before = native_runs(&runtime);
        locals.run(&mut runtime, command, named()).unwrap();
        assert_eq!(native_runs(&runtime), before); // A different session grants no authority.
        assert_command_refusal(
            &runtime,
            crate::tui::interaction_diagnostics::CommandRefusal::CrossSessionReference,
        );
    }
}

#[test]
#[cfg(not(feature = "ext"))]
fn guest_records_remain_explicitly_unsupported() {
    use crate::tui::keymap::registry::{CommandBody, GuestExport, native_runs, spec};
    let fixture = Fixture::new("guest-record");
    let mut runtime = session(&fixture, 100);
    let mut guest = spec("guest");
    guest.body = CommandBody::GuestExport(GuestExport {
        component: 7,
        function: 3,
    });
    guest.interactive.standalone_pick = true;
    let command = install_registered(&mut runtime, guest);
    assert!(command.standalone_pick_allowed());
    let mut locals = Locals::new(&runtime);
    assert_eq!(
        turn(locals.run(&mut runtime, command, named())),
        Some("redraw")
    );
    assert_eq!(native_runs(&runtime), 0);
    assert_command_refusal(
        &runtime,
        crate::tui::interaction_diagnostics::CommandRefusal::UnsupportedGuestBody,
    );
    assert!(
        echo(&runtime)
            .unwrap()
            .contains("Guest command unavailable")
    );
}

#[test]
fn registered_execution_has_no_warm_allocations() {
    use crate::tui::keymap::registry::{CommandBody, spec};
    fn no_op(_: &mut SessionRuntime, _: Command) -> Executed {
        Ok(Some(Turn::Continue))
    }
    let fixture = Fixture::new("registered-allocation");
    let mut runtime = session(&fixture, 100);
    let mut command = spec("no-op");
    command.body = CommandBody::Native(no_op);
    let command = install_registered(&mut runtime, command);
    let next = runtime
        .frame
        .input
        .keymap
        .registration_source()
        .prepare_registration("next", &[], Vec::new())
        .unwrap();
    runtime.publish_registration(next).unwrap();
    let mut locals = Locals::new(&runtime);
    assert_eq!(
        turn(locals.run(&mut runtime, command, named())),
        Some("continue")
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(
                turn(locals.run(&mut runtime, command, named())),
                Some("continue")
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[cfg(feature = "ext")]
fn guest_command(runtime: &mut SessionRuntime, name: &'static str) -> Command {
    use crate::tui::keymap::registry::{CommandBody, GuestExport, spec};
    let mut command = spec(name);
    command.body = CommandBody::GuestExport(GuestExport {
        component: 0,
        function: 0,
    });
    install_registered(runtime, command)
}

#[cfg(feature = "ext")]
#[test]
fn guest_complete_registered_admission_and_full_queue_allocate_nothing() {
    let fixture = Fixture::new("guest-admission");
    let mut runtime = session(&fixture, 100);
    let command = guest_command(&mut runtime, "next-word-line");
    let mut locals = Locals::new(&runtime);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..crate::tui::commands::guest::QUEUE_LIMIT + 2 {
            assert_eq!(
                turn(locals.run(&mut runtime, command, named())),
                Some("continue")
            );
            assert!(crate::tui::interaction_readiness::task_pending(&runtime));
            assert!(crate::tui::interaction_readiness::pending(&runtime));
            assert!(!crate::tui::interaction_readiness::frame_complete(
                &runtime, false
            ));
        }
    });
    assert_eq!(allocations, 0);
    let commands = runtime.extensions.as_ref().unwrap();
    assert_eq!(commands.refused, 2);
    assert_eq!(commands.submissions, 0);
}

#[cfg(feature = "ext")]
#[test]
fn unrelated_input_and_parked_idle_turns_never_submit_extension_work() {
    let fixture = Fixture::new("guest-idle");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let event =
                crossterm::event::Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            super::guest::intentional_input(&mut runtime, &event);
            super::guest::collect(&mut runtime);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(runtime.extensions.as_ref().unwrap().submissions, 0);
    let command = guest_command(&mut runtime, "next-word-line");
    locals.run(&mut runtime, command, named()).unwrap();
    super::guest::intentional_input(
        &mut runtime,
        &crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE)),
    );
    super::guest::collect(&mut runtime);
    assert_eq!(runtime.extensions.as_ref().unwrap().submissions, 0);
    assert!(!runtime.extensions.as_ref().unwrap().pending());
}

#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built command component"]
fn guest_commands_preserve_repeated_source_points_and_reject_published_stale_results() {
    use super::guest::{self, tests as guest_fixture};
    let fixture = Fixture::new("guest-repeats");
    let text = format!(
        "* Root\n{}\n",
        (0..30)
            .map(|line| format!("word row {line}\n"))
            .collect::<String>()
    );
    std::fs::write(fixture.path("a.org"), text).unwrap();
    let mut runtime = session(&fixture, 100);
    runtime.navigation.app.set_show_drawers(true);
    assert!(runtime.navigation.app.tree_cache.is_none());
    assert_ne!(runtime.navigation.app.outline_generation, 0);
    let commands = guest_fixture::install(&mut runtime);
    let mut locals = Locals::new(&runtime);
    for _ in 0..20 {
        locals.run(&mut runtime, commands[0], named()).unwrap();
    }
    guest_fixture::settle(&mut runtime);
    assert_eq!(runtime.extensions.as_ref().unwrap().adoptions, 20);
    assert_eq!(
        runtime.navigation.app.current_mark().unwrap().source_line,
        21
    );

    let before = runtime.navigation.app.current_mark();
    let folds = runtime.navigation.app.folded.clone();
    let marks = runtime.navigation.app.own_marks();
    locals.run(&mut runtime, commands[0], named()).unwrap();
    guest::collect(&mut runtime);
    runtime.extensions.as_mut().unwrap().wait_ready_for_test();
    guest::intentional_input(
        &mut runtime,
        &crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE)),
    );
    guest_fixture::settle(&mut runtime);
    assert_eq!(runtime.navigation.app.current_mark(), before);
    assert_eq!(runtime.navigation.app.folded, folds);
    assert_eq!(runtime.navigation.app.own_marks(), marks);

    locals.run(&mut runtime, commands[0], named()).unwrap();
    guest::collect(&mut runtime);
    runtime.extensions.as_mut().unwrap().wait_ready_for_test();
    runtime.navigation.app.outline_generation += 1;
    guest_fixture::settle(&mut runtime);
    assert_eq!(runtime.navigation.app.current_mark(), before);
    assert_eq!(runtime.navigation.app.own_marks(), marks);

    // A failure already published by the guest cannot overwrite a newer
    // native command's echo or state either.
    locals.run(&mut runtime, commands[2], named()).unwrap();
    guest::collect(&mut runtime);
    runtime.extensions.as_mut().unwrap().wait_ready_for_test();
    locals
        .run(&mut runtime, Command::LineDown, named())
        .unwrap();
    let point = runtime.navigation.app.current_mark();
    let message = echo(&runtime);
    guest_fixture::settle(&mut runtime);
    assert_eq!(runtime.navigation.app.current_mark(), point);
    assert_eq!(echo(&runtime), message);
    assert_eq!(runtime.navigation.app.own_marks(), marks);

    // Replacing the resource under the same window and buffer slot also
    // rejects a completed success, independently of input supersession.
    locals.run(&mut runtime, commands[0], named()).unwrap();
    guest::collect(&mut runtime);
    runtime.extensions.as_mut().unwrap().wait_ready_for_test();
    runtime.navigation = session(&fixture, 100).navigation;
    let point = runtime.navigation.app.current_mark();
    let message = echo(&runtime);
    guest_fixture::settle(&mut runtime);
    assert_eq!(runtime.navigation.app.current_mark(), point);
    assert_eq!(echo(&runtime), message);
    assert!(runtime.navigation.app.own_marks().is_empty());
}

#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built command component"]
fn guest_and_native_effects_share_point_marks_and_staged_fold_publication() {
    use super::guest::tests as guest_fixture;
    for source in [false, true] {
        let fixture = Fixture::new("guest-native-parity");
        let text = format!(
            "* Root\n** Child\n{}\n* End\nword\n",
            "word body\n".repeat(8000)
        );
        std::fs::write(fixture.path("a.org"), text).unwrap();
        let make = || {
            if source {
                let mut runtime = rust_session(&fixture, 100);
                let path = fixture.path("nested.rs");
                std::fs::write(
                    &path,
                    "mod outer {\n    fn child() {\n        let word = 1;\n    }\n}\n",
                )
                .unwrap();
                let link = crate::tui::FileLink {
                    path,
                    revision: None,
                    line: None,
                    search: None,
                    column: None,
                };
                let mut view = crate::tui::SourceView::open(&link, 100, 30).unwrap();
                view.wait_for_outline();
                view.wait_until(
                    "command parity viewport",
                    crate::tui::SourceView::first_viewport_ready,
                );
                runtime.navigation.install_initial_source(view);
                runtime
            } else {
                session(&fixture, 100)
            }
        };
        let mut guest = make();
        let mut native = make();
        let gc = guest_fixture::install(&mut guest);
        let nc = guest_fixture::install(&mut native);
        let mut gl = Locals::new(&guest);
        let mut nl = Locals::new(&native);
        for (g, n) in [(gc[0], nc[3]), (gc[1], nc[4])] {
            gl.run(&mut guest, g, named()).unwrap();
            nl.run(&mut native, n, named()).unwrap();
            guest_fixture::settle(&mut guest);
            guest_fixture::settle(&mut native);
            let gm = guest.navigation.selected_view().command_mark().unwrap();
            let nm = native.navigation.selected_view().command_mark().unwrap();
            assert_eq!(
                (gm.source_line, gm.source_column),
                (nm.source_line, nm.source_column)
            );
            let gh = guest.navigation.selected_view().underlying_point().unwrap();
            let nh = native
                .navigation
                .selected_view()
                .underlying_point()
                .unwrap();
            assert_eq!((gh.byte, gh.affinity), (nh.byte, nh.affinity));
            assert_eq!(
                guest
                    .navigation
                    .selected_view()
                    .own_marks()
                    .iter()
                    .map(|mark| (
                        mark.source_line,
                        mark.source_column,
                        mark.exact.as_ref().map(|position| match position {
                            crate::position::SnapshotPosition::Prepared(point) =>
                                (point.byte(), point.affinity()),
                            crate::position::SnapshotPosition::Literal(point) =>
                                (point.byte(), point.affinity()),
                        })
                    ))
                    .collect::<Vec<_>>(),
                native
                    .navigation
                    .selected_view()
                    .own_marks()
                    .iter()
                    .map(|mark| (
                        mark.source_line,
                        mark.source_column,
                        mark.exact.as_ref().map(|position| match position {
                            crate::position::SnapshotPosition::Prepared(point) =>
                                (point.byte(), point.affinity()),
                            crate::position::SnapshotPosition::Literal(point) =>
                                (point.byte(), point.affinity()),
                        })
                    ))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                guest.navigation.selected_view().command_fold_keys(),
                native.navigation.selected_view().command_fold_keys()
            );
            if !source {
                assert_eq!(guest.navigation.app.folded, native.navigation.app.folded);
            }
        }
        if source {
            // The worker's answer is complete, but has not reached collection.
            gl.run(&mut guest, gc[0], named()).unwrap();
            super::guest::collect(&mut guest);
            guest.extensions.as_mut().unwrap().wait_ready_for_test();
            let selected = guest.navigation.selected_view();
            let point = selected.underlying_point();
            let marks = selected.own_marks();
            let folds = selected.command_fold_keys();
            let message = echo(&guest);
            let adoptions = guest.extensions.as_ref().unwrap().adoptions;
            assert_eq!(adoptions, 2);
            let child = *folds.first().expect("parity folded the child");
            let mut peer = guest
                .navigation
                .source_view
                .as_ref()
                .unwrap()
                .attached_view(54, 30);
            peer.set_fold_for_test(child, false);
            let peer_folds = peer.command_fold_keys();
            assert!(!peer_folds.contains(&child));
            assert!(peer.shared_fresh());
            assert!(!guest.navigation.selected_view().shared_fresh());

            guest_fixture::settle(&mut guest);
            let selected = guest.navigation.selected_view();
            assert_eq!(selected.underlying_point(), point);
            assert_eq!(selected.own_marks(), marks);
            assert_eq!(selected.command_fold_keys(), folds);
            assert_eq!(echo(&guest), message);
            assert_eq!(guest.extensions.as_ref().unwrap().adoptions, adoptions);
            assert!(!guest.extensions.as_ref().unwrap().pending());
            // Cancellation must not refresh the stale view and apply its answer,
            // nor overwrite the peer's authoritative fold edit.
            assert!(!selected.shared_fresh());
            assert!(peer.shared_fresh());
            assert_eq!(peer.command_fold_keys(), peer_folds);
        }
    }
}

#[cfg(feature = "ext")]
#[test]
fn command_cancellation_exhaustion_retains_storage_without_admission_allocation() {
    let fixture = Fixture::new("guest-retirement");
    let mut runtime = session(&fixture, 100);
    let command = guest_command(&mut runtime, "next-word-line");
    let mut locals = Locals::new(&runtime);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..4 {
            for _ in 0..super::guest::QUEUE_LIMIT {
                locals.run(&mut runtime, command, named()).unwrap();
            }
            super::guest::intentional_input(
                &mut runtime,
                &crossterm::event::Event::Key(KeyEvent::new(
                    KeyCode::Char('!'),
                    KeyModifiers::NONE,
                )),
            );
        }
    });
    assert_eq!(allocations, 0);
    assert!(runtime.extensions.as_ref().unwrap().refused > 0);
    super::guest::collect(&mut runtime);
    assert!(!runtime.extensions.as_ref().unwrap().pending());
    assert_eq!(runtime.extensions.as_ref().unwrap().submissions, 0);
}

#[test]
fn paragraph_commands_move_point_in_documents_and_source() {
    let fixture = Fixture::new("paragraph-commands");

    // Feed the actual control-arrow bindings on a titled Org document.
    let titled_fixture = Fixture::new("paragraph-title");
    fs::write(
        titled_fixture.path("a.org"),
        "#+title: Document\nBody text\n",
    )
    .unwrap();
    let mut titled = session(&titled_fixture, 100);
    let mut locals = Locals::new(&titled);
    for (code, expected, row) in [
        (KeyCode::Up, Command::BackwardParagraph, 0),
        (KeyCode::Down, Command::ForwardParagraph, 1),
    ] {
        let key = KeyEvent::new(code, KeyModifiers::CONTROL);
        let resolved = titled.frame.input.resolve_key(key, false);
        assert_eq!(resolved, Resolution::Command(expected));
        turn(locals.run(
            &mut titled,
            expected,
            Invocation {
                key: Some(key),
                ..named()
            },
        ));
        assert_eq!(titled.navigation.app.cursor, row);
    }
    // An Org document: paragraphs end at the blank line after each section.
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let line = |runtime: &SessionRuntime| {
        runtime
            .navigation
            .app
            .editor_origin()
            .unwrap()
            .line_column()
            .0
    };
    let start = line(&runtime);
    for target in [4, 7, 10] {
        runtime.frame.input.admit_controller();
        turn(locals.run(&mut runtime, Command::ForwardParagraph, named()));
        assert_eq!(line(&runtime), target);
    }
    for target in [8, 5, 2, 1] {
        turn(locals.run(&mut runtime, Command::BackwardParagraph, named()));
        assert_eq!(line(&runtime), target);
    }
    turn(locals.run(&mut runtime, Command::BackwardParagraph, named()));
    assert_eq!(line(&runtime), start.min(1));

    // A source file: blank lines separate; the buffer's ends stop point.
    let mut source = rust_session(&fixture, 100);
    let mut locals = Locals::new(&source);
    let line = |runtime: &SessionRuntime| {
        runtime
            .navigation
            .source_view
            .as_ref()
            .unwrap()
            .mark()
            .source_line
    };
    assert_eq!(line(&source), 1);
    for target in [4, 8, 12] {
        turn(locals.run(&mut source, Command::ForwardParagraph, named()));
        assert_eq!(line(&source), target);
    }
    turn(locals.run(&mut source, Command::BackwardParagraph, named()));
    assert_eq!(line(&source), 8);
    for _ in 0..80 {
        turn(locals.run(&mut source, Command::ForwardParagraph, named()));
    }
    let last = line(&source);
    turn(locals.run(&mut source, Command::ForwardParagraph, named()));
    assert_eq!(line(&source), last);
    for _ in 0..80 {
        turn(locals.run(&mut source, Command::BackwardParagraph, named()));
    }
    assert_eq!(line(&source), 1);
}

/// A registered minor mode switched on in one window activates its map and
/// its commands there only: its key runs its command in that window, and
/// neither key nor command reaches the other window.
#[test]
fn registered_minor_mode_toggles_in_one_window_and_runs_its_key_there() {
    use crate::command_name::NameDisplay;
    use crate::tui::keymap::registry::{MinorModeSpec, native_runs, owner, spec};
    use crate::tui::keymap::{Keymap, Resolution};
    let fixture = Fixture::new("minor-mode-window");
    let mut runtime = session(&fixture, 100);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let namespace = keymap.claim_namespace("ext").unwrap();
    let (_, commands) = keymap
        .register_minor_mode(
            &namespace,
            MinorModeSpec {
                namespace: &["ext"],
                local: "demo-mode",
                doc: Some("Demonstrate a registered minor mode."),
                keys: &[("C-c d", "run")],
                commands: &[spec("run")],
            },
        )
        .unwrap();
    let run = commands[0];
    assert_eq!(
        run.identity().render(NameDisplay::Qualified),
        "ext/demo-run"
    );
    let toggle = keymap.registry().lookup("ext/demo-mode").unwrap();
    assert_eq!(
        owner(run, keymap.registry()).as_deref(),
        Some("ext/demo-mode")
    );
    runtime.registry = keymap.registry().clone();
    runtime.navigation.registry = runtime.registry.clone();
    runtime
        .navigation
        .app
        .configure_registry(runtime.registry.clone());
    runtime.frame.input.keymap = keymap;
    let mut locals = Locals::new(&runtime);
    locals
        .run(&mut runtime, Command::SplitWindowRight, named())
        .unwrap();
    assert_eq!(runtime.frame.selection.windows().len(), 2);
    let first = runtime.frame.selection.selected();
    let press = |runtime: &mut SessionRuntime| {
        let maps = &mut runtime.frame.input;
        activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
        let keymap = &mut runtime.frame.input.keymap;
        keymap.feed(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        keymap.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
    };
    let available = |runtime: &SessionRuntime| run.available(&crate::tui::command_context(runtime));
    assert_ne!(press(&mut runtime), Resolution::Command(run));
    assert!(!available(&runtime));

    locals.run(&mut runtime, toggle, named()).unwrap();
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("ext/demo-mode enabled in this window")
    );
    assert_eq!(press(&mut runtime), Resolution::Command(run));
    assert!(available(&runtime));
    locals
        .run(&mut runtime, run, keyed(KeyCode::Char('d')))
        .unwrap();
    assert_eq!(native_runs(&runtime), 1);

    locals
        .run(&mut runtime, Command::OtherWindow, named())
        .unwrap();
    assert_ne!(runtime.frame.selection.selected(), first);
    assert_ne!(press(&mut runtime), Resolution::Command(run));
    assert!(!available(&runtime));
    let before = native_runs(&runtime);
    locals.run(&mut runtime, run, named()).unwrap();
    assert_eq!(native_runs(&runtime), before, "the mode is off here");

    locals
        .run(&mut runtime, Command::OtherWindow, named())
        .unwrap();
    assert_eq!(runtime.frame.selection.selected(), first);
    assert_eq!(press(&mut runtime), Resolution::Command(run));
    locals.run(&mut runtime, toggle, named()).unwrap();
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("ext/demo-mode disabled in this window")
    );
    assert_ne!(press(&mut runtime), Resolution::Command(run));
}
