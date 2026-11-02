//! Named-command execution for the event loop.
//!
//! The loop resolves a key, M-x choice or internal request to a command and
//! admits it; [`execute`] then routes the command to its group's body. The
//! route keeps the precedence of the loop's former arms: classifier guards
//! are tried in their original order, so a command such as `ForwardChar`
//! that several classifiers name still reaches the first one.

use super::*;
use frame_state::QuitOrigin::User;
use frame_state::SessionRuntime;
use frame_state::Turn::{self, Continue, Redraw};

/// The loop facts one command needs, borrowed for its execution.
pub(super) struct Executor<'a> {
    pub runtime: &'a mut SessionRuntime,
    pub source: &'a OutlineDocument,
    pub target: Option<&'a InitialTarget>,
    pub output: &'a mut UiOutput,
    /// A return by `q` or `b` to a source file that is being read again.
    pub pending_visit: &'a mut Option<PendingVisit>,
    /// Output: a physical page key left for the scroll-burst path.
    pub admitted_scroll: &'a mut bool,
}

/// How the command was invoked.
#[derive(Clone, Copy)]
pub(super) struct Invocation {
    /// The physical key, absent for M-x and internal requests.
    pub key: Option<KeyEvent>,
}

/// `Some` ends the turn; `None` falls through to the loop's later input
/// handling (physical paging, the wheel and the open picker).
pub(super) type Executed = io::Result<Option<Turn>>;

pub(super) fn execute(command: ViewCommand, inv: Invocation, ex: &mut Executor<'_>) -> Executed {
    use ViewCommand::*;
    let runtime = &mut *ex.runtime;
    match command {
        Quit => Ok(Some(runtime.request_quit(Instant::now(), User).user_turn())),
        command if command.is_window_command() => {
            windows::run(runtime, command, inv.key, ex.pending_visit.is_some())
        }
        ClosePreview => {
            runtime.frame.display.redraw |= runtime.navigation.app.close_explicit_preview();
            Ok(Some(Continue))
        }
        InspectAction => view::inspect_action(runtime),
        OrgLinkPreviewMode => {
            runtime.navigation.app.toggle_link_preview();
            Ok(Some(Redraw))
        }
        command if command.companion_action() => view::companion(command, inv, ex),
        // Cursor admission retains the original key for held input.
        ForwardChar | BackwardChar | BeginningOfLine | EndOfLine | ForwardWord | BackwardWord
        | LineDown | LineUp => {
            cursor_dispatch::run(runtime, command, inv.key);
            Ok(Some(Redraw))
        }
        command if view::visibility_admitted(command, runtime) => {
            view::visibility(command, inv, ex)
        }
        command if command.changes_heading_display() => {
            run_heading_display_command(&mut runtime.navigation, command);
            Ok(Some(Redraw))
        }
        command if command.changes_line_wrap() => {
            line_wrap::dispatch(&mut runtime.navigation, command);
            Ok(Some(Redraw))
        }
        command if command.changes_fill_column() => {
            fill_column::dispatch(
                &mut runtime.navigation,
                &mut runtime.frame.input.overlay,
                command,
            );
            Ok(Some(Redraw))
        }
        Suspend => windows::suspend(runtime, ex.output),
        Start | End => {
            runtime
                .navigation
                .selected_view_mut()
                .selected_named_command(command);
            Ok(Some(Redraw))
        }
        command => view::named(command, inv, ex),
    }
}

/// Frame, window and terminal lifetime.
mod windows {
    use super::*;

    pub(super) fn run(
        runtime: &mut SessionRuntime,
        command: ViewCommand,
        key: Option<KeyEvent>,
        visit_pending: bool,
    ) -> Executed {
        if runtime.navigation.pending_source_open.is_some() || visit_pending {
            // The open lands in the window that asked for it.
            runtime.frame.input.window_wait = Some(frame_state::WindowWait::Command(command, key));
        } else if runtime.navigation.staging() {
            // The window's stage lands first; later input waits.
            runtime.navigation.wait_for_stage(command, key);
        } else {
            let change = runtime.run_window_command(command);
            runtime.replay_window_change(change);
        }
        Ok(Some(Redraw))
    }

    pub(super) fn suspend(runtime: &mut SessionRuntime, output: &mut UiOutput) -> Executed {
        let stopped = external::with_terminal_released(output, external::stop_self)
            .and_then(|stopped| stopped);
        resume_screen(
            &mut runtime.frame.display.presenter,
            runtime.frame.display.surface,
            &mut runtime.frame.input.deferred_event,
            output,
        );
        if let Err(error) = stopped {
            runtime.navigation.echo(format!("Suspend failed: {error}"));
        }
        Ok(Some(Redraw))
    }
}

/// The selected view's own commands: visibility, the companion tree,
/// prepared actions and the mode fall-through.
mod view {
    use super::*;

    pub(super) fn inspect_action(runtime: &mut SessionRuntime) -> Executed {
        if let Some(command) = runtime.navigation.app.prepared_button_at_point() {
            runtime.frame.input.deferred_command = Some(command);
            runtime.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
                KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
            )));
            return Ok(Some(Continue));
        }
        runtime.frame.display.redraw |= runtime.navigation.app.inspect_action_at_point();
        Ok(Some(Continue))
    }

    pub(super) fn companion(
        command: ViewCommand,
        inv: Invocation,
        ex: &mut Executor<'_>,
    ) -> Executed {
        let runtime = &mut *ex.runtime;
        if !run_companion_command(
            &mut runtime.navigation,
            ex.source,
            ex.target,
            command,
            runtime.frame.display.requested,
            inv.key,
        )? && inv.key.is_none()
        {
            runtime
                .navigation
                .echo("This command works only in core/tree-mode".to_owned());
        }
        Ok(Some(Redraw))
    }

    /// Visibility commands run with no overlay, outside an input mode other
    /// than the tree's; `PopMark` leaves an open mark picker its own.
    pub(super) fn visibility_admitted(command: ViewCommand, runtime: &SessionRuntime) -> bool {
        command.changes_visibility()
            && (command != ViewCommand::PopMark
                || !matches!(runtime.frame.input.overlay, Overlay::MarkPicker(_)))
            && runtime.frame.input.overlay.is_none()
            && runtime
                .navigation
                .input_mode()
                .is_none_or(|mode| mode == KeyMode::Tree)
    }

    pub(super) fn visibility(
        command: ViewCommand,
        inv: Invocation,
        ex: &mut Executor<'_>,
    ) -> Executed {
        let runtime = &mut *ex.runtime;
        let remainder = run_visibility_command(
            &mut runtime.navigation,
            ex.source,
            ex.target,
            command,
            runtime.frame.display.requested,
            inv.key,
        );
        if remainder == Some(ViewCommand::PopMark) {
            run_pop_mark(
                &mut runtime.navigation,
                ex.pending_visit,
                runtime.frame.display.requested,
            );
        }
        Ok(Some(Redraw))
    }

    /// Any other command goes to the selected view's named input. A physical
    /// page key falls through to the scroll-burst path instead, and a named
    /// mode command reports the mode it needs.
    pub(super) fn named(command: ViewCommand, inv: Invocation, ex: &mut Executor<'_>) -> Executed {
        let runtime = &mut *ex.runtime;
        let no_overlay = runtime.frame.input.overlay.is_none();
        let owner_input = no_overlay
            && runtime
                .navigation
                .input_mode()
                .is_none_or(|mode| mode == KeyMode::Tree)
            || no_overlay && command == ViewCommand::SearchHeadings;
        if owner_input
            && command == ViewCommand::UpHeading
            && widen_partial_zoom_command(
                &mut runtime.navigation,
                ex.source,
                ex.target,
                command,
                runtime.frame.display.requested.width,
                runtime.frame.display.requested.height,
            )?
        {
            return Ok(Some(Redraw));
        }
        let physical_page = inv.key.is_some_and(|key| {
            runtime.frame.input.keymap.scroll_burst_command(key) == Some(command)
        }) && runtime.navigation.input_mode().is_none();
        if physical_page {
            *ex.admitted_scroll = true;
        }
        if owner_input
            && !physical_page
            && runtime
                .navigation
                .selected_view_mut()
                .selected_named_command(command)
        {
            return Ok(Some(Redraw));
        }
        if inv.key.is_some() {
            return Ok(None);
        }
        if let Some(mode) = command.identity().mode {
            let name = command.identity().render(NameDisplay::Qualified);
            let mode = mode.name().render(NameDisplay::Qualified);
            runtime
                .navigation
                .echo(format!("{name} works only in {mode}"));
        }
        Ok(Some(Redraw))
    }
}
