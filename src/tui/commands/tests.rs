//! The executor's route, fall-through and loop effects, through the same
//! `execute` call the event loop makes.

use super::{execute, Executed, Executor, Invocation};
use crate::tui::frame_state::{rust_session, session, show, Fixture, SessionRuntime, Turn};
use crate::tui::keymap::Command;
use crate::tui::navigation::PendingVisit;
use crate::tui::tests::support::TestOutput;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

/// The loop locals an `Executor` borrows, owned for one test.
struct Locals {
    source: crate::document::OutlineDocument,
    output: crate::tui::presenter::UiOutput,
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
            &crate::mode::ORG_MODE,
            &std::fs::read_to_string(&path).unwrap_or_default(),
            &path,
        );
        Self {
            source,
            output: crate::tui::presenter::UiOutput::memory(Rc::new(RefCell::new(
                TestOutput::new(),
            ))),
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
        runtime.navigation.take_stage_wait(),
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
    assert!(matches!(
        runtime.frame.input.window_wait,
        Some(crate::tui::frame_state::WindowWait::Command(
            Command::SplitWindowRight,
            None
        ))
    ));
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
    palette.query = "open-in-editor".to_owned();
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
        view.mark().line,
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
    use crate::tui::overlay::{hosted_refuses, Overlay};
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
    use crate::tui::keymap::registry::{native_runs, spec, Requirement};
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
fn guest_records_remain_explicitly_unsupported() {
    use crate::tui::keymap::registry::{native_runs, spec, CommandBody, GuestExport};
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
    assert!(echo(&runtime)
        .unwrap()
        .contains("Guest command unavailable"));
}

#[test]
fn registered_execution_has_no_warm_allocations() {
    use crate::tui::keymap::registry::{spec, CommandBody};
    fn no_op(_: &mut SessionRuntime, _: Command) -> Executed {
        Ok(Some(Turn::Continue))
    }
    let fixture = Fixture::new("registered-allocation");
    let mut runtime = session(&fixture, 100);
    let mut command = spec("no-op");
    command.body = CommandBody::Native(no_op);
    let command = install_registered(&mut runtime, command);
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
