//! Named-command execution for the event loop.
//!
//! The loop resolves a key, M-x choice or internal request to a command and
//! admits it; [`execute`] then routes the command to its group's body. The
//! route keeps the precedence of the loop's former arms: classifier guards
//! are tried in their original order, so a command such as `ForwardChar`
//! that several classifiers name still reaches the first one.

use super::*;
use frame_state::SessionRuntime;
use frame_state::Turn::{self, Continue, Redraw};
pub(in crate::tui) mod effects;
#[cfg(feature = "ext")]
pub(in crate::tui) mod guest;

/// The loop facts one command needs, borrowed for its execution.
pub(super) struct Executor<'a> {
    pub runtime: &'a mut SessionRuntime,
    pub source: &'a OutlineDocument,
    pub target: Option<&'a InitialTarget>,
    pub output: &'a mut UiOutput,
    /// A file visit whose source is being prepared before installation.
    pub pending_visit: &'a mut Option<PendingVisit>,
    pub pending_entries: &'a mut Option<entry_view::Opening>,
    pub root_path: &'a Path,
    pub recent_files: &'a [PathBuf],
    /// Output: a find-file command left for the open file picker.
    pub picker_command: &'a mut Option<ViewCommand>,
    /// Output: a physical page key left for the scroll-burst path.
    pub admitted_scroll: &'a mut bool,
}

/// How the command was invoked.
#[derive(Clone, Copy)]
pub(super) struct Invocation<'a> {
    pub repeated: bool,
    pub shift_translated: bool,
    /// The physical key, absent for M-x and internal requests.
    pub key: Option<KeyEvent>,
    /// The pointer column of the mouse event that named the command.
    pub pointer_column: Option<usize>,
    /// A buffer step cancelled by this input; the next step continues from it.
    pub cancelled_step: Option<&'a navigation::BufferKey>,
    /// A mode toggle cancelled by this input, which the toggle must not redo.
    pub cancelled_mode_toggle: bool,
}

/// `Some` ends the turn; `None` falls through to the loop's later input
/// handling (physical paging, the wheel and the open picker).
pub(super) type Executed = io::Result<Option<Turn>>;

pub(super) fn execute(
    command: ViewCommand,
    inv: Invocation<'_>,
    ex: &mut Executor<'_>,
) -> Executed {
    if mark_state::handle_shift_selection(ex.runtime, command, &inv) {
        return Ok(Some(Continue));
    }
    #[cfg(feature = "ext")]
    guest::admitted(ex.runtime, command);
    use ViewCommand::*;
    if let Some(turn) = overlays::hosted(command, inv.key, ex) {
        return Ok(Some(turn));
    }
    if let Some(turn) = view::viewport_preview(command, inv, ex.runtime) {
        return Ok(Some(turn));
    }
    if let Some(route) = keymap::registry::route(command) {
        return route(ex.runtime, command);
    }
    let runtime = &mut *ex.runtime;
    match command {
        MouseSetPoint | MouseDragRegion | MouseExtendRegion => {
            runtime.mouse_point_command(command);
            Ok(Some(Redraw))
        }
        SetMark | ExchangePointAndMark | MarkWholeBuffer | DeactivateMark => {
            mark_state::run(
                runtime.navigation.selected_view_mut(),
                command,
                inv.repeated,
            );
            Ok(Some(Redraw))
        }
        PopGlobalMark => {
            let size = runtime.frame.display.requested;
            let nav = &mut runtime.navigation;
            if let Some(saved) = nav.global_marks.rotate() {
                let visit = nav.visit(saved, Return::GlobalMark, size.width, size.height);
                nav.settle(visit, Return::GlobalMark, ex.pending_visit);
            } else {
                nav.echo("No global mark set".to_owned());
            }
            Ok(Some(Redraw))
        }
        Quit => Ok(Some(
            runtime.request_user_quit(ExitIntent::Quit, Instant::now()),
        )),
        QuitQuietly => Ok(Some(
            runtime.request_user_quit(ExitIntent::Cancel, Instant::now()),
        )),
        SessionExitCd => Ok(Some(
            runtime.request_user_quit(ExitIntent::Cd, Instant::now()),
        )),
        PickerBrowse => {
            if runtime.pick_exit.is_some() {
                pick_invocation::resume(&mut runtime.navigation, &mut runtime.pick_exit);
            } else {
                runtime.pick_exit = pick_invocation::browse(&mut runtime.navigation);
            }
            Ok(Some(Turn::Redraw))
        }
        SelectionDwim => Ok(Some(selectable::run(runtime))),
        ZoxideJump => {
            let choice = runtime.navigation.primary.pick_invocation.as_ref().map_or(
                ZoxideChoice::Accept,
                pick_invocation::Invocation::zoxide_choice,
            );
            open_zoxide_menu(runtime, String::new(), false, choice);
            Ok(Some(Continue))
        }
        command if command.is_window_command() => {
            windows::run(runtime, command, inv.key, ex.pending_visit.is_some())
        }
        OpenProjectFile | OpenMarkedBuffer | FileInfo | LoadTheme | EnableTheme | DisableTheme
        | SetFrameRate => overlays::open(command, ex),
        ModelineOpenPath => buffers::modeline_open_path(inv, ex),
        ModelineHoverPath => Ok(Some(Continue)),
        SetMajorMode(mode) => buffers::set_major_mode(mode, ex),
        ToggleMinorMode(record) => toggle_minor_mode(runtime, record),
        ToggleFundamentalMode => buffers::toggle_fundamental_mode(inv, ex),
        Execute => overlays::execute_extended_command(runtime),
        OrgEnter => links::follow_link(runtime, ex.source, false),
        OpenLinkOtherWindow => links::follow_link(runtime, ex.source, true),
        command if command.companion_action() => view::companion(command, inv, ex),
        // Cursor admission retains the original key for held input.
        ForwardChar | BackwardChar | BeginningOfLine | EndOfLine | ForwardWord | BackwardWord
        | LineDown | LineUp => {
            cursor_dispatch::run(runtime, command, inv.key);
            Ok(Some(Redraw))
        }
        ForwardParagraph | BackwardParagraph => {
            motion::move_paragraph(runtime, command == ForwardParagraph);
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
        ShowFileMarks => overlays::marks(runtime, ex.source, MarkRing::Buffer),
        ShowMarks => overlays::marks(runtime, ex.source, MarkRing::Global),
        FindDefinition | FindReferences => {
            start_xref_search(runtime, command);
            Ok(Some(Redraw))
        }
        FindFileParentDirectory
        | FindFileChildDirectory(_)
        | FindFileAnchorDirectory
        | FindFileToggleRoot
        | FindFileToggleHidden
        | FindFilePreviousRoot
        | FindFileNextRoot => {
            *ex.picker_command = Some(command);
            Ok(None)
        }
        EditInEditor => links::edit_in_editor(runtime),
        Suspend => windows::suspend(runtime, ex.output),
        StoreLink => links::store_link(runtime, ex.output),
        KillRingSave | CopyRegionVisible => {
            kill::region::run(runtime, ex.output, command == CopyRegionVisible);
            Ok(Some(Redraw))
        }
        UpdateModeContent => {
            let result = runtime.navigation.request_mode_update();
            runtime.navigation.echo(result.message().to_owned());
            Ok(Some(Redraw))
        }
        RecenterOrReload | ReloadBuffer => buffers::reload(command, ex),
        ToggleDamageOverlay => {
            let message = runtime.frame.display.presenter.cycle_damage();
            runtime.navigation.echo(message.to_owned());
            Ok(Some(Redraw))
        }
        StartMemorySampling | StopMemorySampling => diagnostics::memory_sampling(command, runtime),
        DumpInteractionStats => diagnostics::dump_interaction_stats(runtime),
        ShowLog | Help | InteractionStats | ShowSelections => {
            buffers::generated(command, inv, runtime)
        }
        SelectionsVisit => selections::visit(ex),
        SelectionsRemove => selections::remove(runtime),
        SelectionsCopy => selections::copy(runtime, ex.output, false),
        SelectionsCopyAll => selections::copy(runtime, ex.output, true),
        SelectionsMoveUp => selections::move_row(runtime, true),
        SelectionsMoveDown => selections::move_row(runtime, false),
        KillBuffer | BuryBuffer => buffers::kill_or_bury(command, ex),
        PreviousBuffer | NextBuffer => buffers::step(command, inv, ex),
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

/// Switch a minor mode on or off in the selected window only, as the
/// mode's own command does, and say which.
fn toggle_minor_mode(
    runtime: &mut SessionRuntime,
    record: &'static pere_core::mode::MinorMode,
) -> Executed {
    let name = record
        .name
        .render(crate::command_name::NameDisplay::Qualified);
    if record.buffer_local {
        let message = match runtime
            .navigation
            .toggle_buffer_mode(keymap::Mode::of(record))
        {
            Some(true) => match record.hint {
                Some(hint) => format!("{name} on: {hint}"),
                None => format!("{name} on"),
            },
            Some(false) => format!("{name} off"),
            None => format!("{name} is not offered in this buffer"),
        };
        runtime.navigation.echo(message);
        return Ok(Some(Redraw));
    }
    let message = match runtime
        .frame
        .input
        .keymap
        .toggle_minor_mode(keymap::Mode::of(record))
    {
        Ok(true) => format!("{name} enabled in this window"),
        Ok(false) => format!("{name} disabled in this window"),
        Err(refusal) => refusal,
    };
    runtime.navigation.echo(message);
    Ok(Some(Redraw))
}

/// The registered record uses the same route signature and admission owner.
pub(in crate::tui) fn registered(runtime: &mut SessionRuntime, command: ViewCommand) -> Executed {
    let ViewCommand::Registered(descriptor) = command else {
        unreachable!("registered route requires a descriptor");
    };
    use interaction_diagnostics::CommandRefusal;
    let refusal = if !runtime.registry.owns(descriptor) {
        Some(CommandRefusal::CrossSessionReference)
    } else if !command.available(&command_context(runtime)) {
        Some(CommandRefusal::UnmetInteractiveRequirement)
    } else {
        None
    };
    if let Some(reason) = refusal {
        interaction_diagnostics::reject(
            runtime,
            command,
            interaction_diagnostics::Reason::Command(reason),
            "Command is unavailable here",
            None,
        );
        return Ok(Some(Redraw));
    }
    match descriptor.body {
        keymap::registry::CommandBody::Native(run) => run(runtime, command),
        keymap::registry::CommandBody::Effects(native) => {
            if native.waits_for_edits && !survey::admit(&mut runtime.navigation, command) {
                return Ok(Some(Redraw));
            }
            effects::run_native(runtime, command, native)
        }
        keymap::registry::CommandBody::GuestExport(export) => {
            #[cfg(feature = "ext")]
            if export.component == 0 && export.function == 0 {
                return guest::enqueue(runtime, command, export);
            }
            {
                interaction_diagnostics::reject(
                    runtime,
                    command,
                    interaction_diagnostics::Reason::Command(
                        interaction_diagnostics::CommandRefusal::UnsupportedGuestBody,
                    ),
                    "Guest command unavailable",
                    Some(
                        serde_json::json!({"component": export.component, "function": export.function}),
                    ),
                );
                Ok(Some(Redraw))
            }
        }
    }
}

/// Commands of an entry window with no overlay over it, before the search
/// hold and [`execute`]: the launcher's quit, an abandoned opening, a pick
/// invocation's acceptance, selection mode, then the window's own commands.
/// `None` passes the command on.
pub(super) fn entry_window(
    command: ViewCommand,
    inv: Invocation<'_>,
    runtime: &mut SessionRuntime,
    pending_entries: &mut Option<entry_view::Opening>,
) -> Option<Turn> {
    use ViewCommand::*;
    let entries = runtime.navigation.app.entries.as_ref();
    // Without an entry window only these commands have entry effects.
    if !runtime.frame.input.overlay.is_none()
        || entries.is_none()
            && !matches!(
                command,
                MenuCancel | BuryBuffer | KillBuffer | PickerAccept | PickerMode
            )
    {
        return None;
    }
    if entries.is_some_and(entry_view::EntryWindow::launcher_invocation)
        && matches!(command, BuryBuffer | KillBuffer | Quit)
    {
        // Leaving the launcher (Esc, C-g) cancels; `core/exit` quits.
        let intent = if command == Quit {
            ExitIntent::Quit
        } else {
            ExitIntent::Cancel
        };
        return Some(runtime.request_user_quit(intent, Instant::now()));
    }
    if matches!(command, MenuCancel | BuryBuffer | KillBuffer) {
        *pending_entries = None;
    }
    if entries.is_some() && matches!(command, BuryBuffer | KillBuffer) {
        runtime.frame.input.cancel_deferred(MenuAccept);
    }
    if let Some(turn) = pick_invocation::command(&mut runtime.navigation, command) {
        // A finished pick exits through the quit wait, keeping its outcome.
        return Some(match turn {
            Turn::Exit(outcome) => runtime.request_exit(outcome, ExitIntent::Quit, Instant::now()),
            turn => turn,
        });
    }
    if command == PickerMode {
        if let Some(entries) = runtime.navigation.app.entries.as_mut() {
            entries.dirty |= entry_view::ENTRY_COLLECTION;
            runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
        }
        runtime.navigation.toggle_picker_mode();
        let off = runtime.navigation.primary.picker_mode_off;
        runtime.navigation.echo(
            if off {
                "picker-mode off: TAB no longer selects in this listing"
            } else {
                "picker-mode on: TAB selects in this listing"
            }
            .to_owned(),
        );
        return Some(Redraw);
    }
    let nav = &mut runtime.navigation;
    let entries = nav.app.entries.as_mut()?;
    let action = entries.window_command(
        command,
        inv.key,
        inv.pointer_column,
        nav.primary.selections(&mut nav.selections),
    );
    runtime.frame.optional_dirty |= entries.frame_work();
    let enter_directory = matches!(action, entry_view::Action::EnterDirectory(_));
    match action {
        entry_view::Action::Pass => return None,
        entry_view::Action::Handled => {}
        entry_view::Action::NoMatch => search_ui::report_no_match(&mut runtime.navigation),
        entry_view::Action::Root(root) | entry_view::Action::EnterDirectory(root) => {
            *pending_entries = start_entry_directory(runtime, root, enter_directory);
        }
        entry_view::Action::RetryLauncher(launch, policy) => {
            runtime.cancel_entry_acceptance();
            *pending_entries = launch.retry(
                &mut runtime.navigation,
                policy,
                runtime.frame.display.requested,
            );
        }
        entry_view::Action::FollowLink(path) => {
            runtime.cancel_entry_acceptance();
            *pending_entries = entry_view::Opening::follow_link(
                &mut runtime.navigation,
                entry_view::Follow {
                    link: path,
                    from_end: 0,
                },
                runtime.frame.display.requested,
            );
        }
        entry_view::Action::ToggleRoot => {
            runtime.cancel_entry_acceptance();
            match entry_view::Opening::toggle_root(
                &mut runtime.navigation,
                pending_entries.as_ref(),
                runtime.frame.display.requested,
            ) {
                Ok(Some(opening)) => *pending_entries = Some(opening),
                Ok(None) => {}
                Err(message) => runtime.navigation.echo(message.to_owned()),
            }
        }
        entry_view::Action::History(direction) => {
            runtime.cancel_entry_acceptance();
            if let Err(message) = entry_view::Opening::travel(
                &mut runtime.navigation,
                pending_entries,
                direction,
                runtime.frame.display.requested,
            ) {
                runtime.navigation.echo(message.to_owned());
            }
        }
    }
    Some(Redraw)
}

/// Routes ([`keymap::registry::Route`]) whose bodies live in other modules.
pub(super) use overlays::anchor_backlinks;
pub(super) use view::inspect_action;

/// Route: close the explicit companion preview.
pub(super) fn close_preview(runtime: &mut SessionRuntime, _: ViewCommand) -> Executed {
    runtime.frame.display.redraw |= runtime.navigation.app.close_explicit_preview();
    Ok(Some(Continue))
}

/// Route: toggle the companion preview of the current link.
pub(super) fn link_preview_mode(runtime: &mut SessionRuntime, _: ViewCommand) -> Executed {
    runtime.navigation.app.toggle_link_preview();
    Ok(Some(Redraw))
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

/// Buffer lifetime, modes, reloads and generated buffers.
mod buffers {
    use super::*;

    pub(super) fn modeline_open_path(inv: Invocation<'_>, ex: &mut Executor<'_>) -> Executed {
        let Some(column) = inv.pointer_column else {
            return Ok(Some(Continue));
        };
        let runtime = &mut *ex.runtime;
        let root = runtime
            .navigation
            .window_mut()
            .modeline_cache()
            .and_then(|cache| cache.target(column))
            .map(|target| target.directory.clone());
        if let Some(root) = root {
            runtime.cancel_entry_acceptance();
            *ex.pending_entries = segment_targets::open(
                &mut runtime.navigation,
                root,
                runtime.frame.display.requested,
            );
        } else {
            let launcher = runtime.navigation.registry.modes.launcher();
            run_major_mode_command(
                &mut runtime.navigation,
                launcher,
                runtime.frame.display.requested,
                ex.pending_entries,
                ex.pending_visit,
            );
        }
        runtime.frame.display.redraw.request();
        Ok(Some(Continue))
    }

    pub(super) fn set_major_mode(mode: &'static MajorMode, ex: &mut Executor<'_>) -> Executed {
        if !ex.runtime.registry.modes.contains(mode) {
            interaction_diagnostics::reject(
                ex.runtime,
                ViewCommand::SetMajorMode(mode),
                interaction_diagnostics::Reason::Command(
                    interaction_diagnostics::CommandRefusal::CrossSessionReference,
                ),
                "Command is unavailable here",
                None,
            );
            return Ok(Some(Redraw));
        }
        if mode.entries().is_some() {
            ex.runtime.cancel_entry_acceptance();
        }
        run_major_mode_command(
            &mut ex.runtime.navigation,
            mode,
            ex.runtime.frame.display.requested,
            ex.pending_entries,
            ex.pending_visit,
        );
        Ok(Some(Redraw))
    }

    pub(super) fn toggle_fundamental_mode(inv: Invocation<'_>, ex: &mut Executor<'_>) -> Executed {
        if !inv.cancelled_mode_toggle {
            let size = ex.runtime.frame.display.requested;
            let navigation = &mut ex.runtime.navigation;
            let visit = navigation.toggle_fundamental_mode(size.width, size.height);
            navigation.settle(visit, Return::ModeToggle, ex.pending_visit);
        }
        Ok(Some(Redraw))
    }

    pub(super) fn reload(command: ViewCommand, ex: &mut Executor<'_>) -> Executed {
        let size = ex.runtime.frame.display.requested;
        let navigation = &mut ex.runtime.navigation;
        let visit = if command == ViewCommand::RecenterOrReload {
            navigation.recenter_or_reload(size.width, size.height)
        } else {
            let visit = navigation.reload(size.width, size.height);
            if visit.is_none() {
                navigation.recenter_current();
            }
            visit
        };
        if let Some(visit) = visit {
            navigation.settle(visit, Return::Reload, ex.pending_visit);
        }
        Ok(Some(Redraw))
    }

    /// `*log*`, `*help*` and `*interaction-stats*`; the statistics buffer
    /// first captures a snapshot and is shown when its reply continues it.
    pub(super) fn generated(
        command: ViewCommand,
        inv: Invocation<'_>,
        runtime: &mut SessionRuntime,
    ) -> Executed {
        if command == ViewCommand::InteractionStats
            && !std::mem::take(&mut runtime.frame.input.interaction_timing.snapshot_ready)
        {
            if let Some(target) = runtime
                .navigation
                .window_showing_resource(Path::new(crate::mode::INTERACTION_STATS_PATH), None)
            {
                if target != runtime.navigation.selected_window_ref() {
                    if runtime.navigation.staging() {
                        runtime.navigation.wait_for_stage(command, inv.key);
                        return Ok(Some(Continue));
                    }
                    if !runtime.select_window(target.window) {
                        return Ok(Some(Continue));
                    }
                }
                // Reuse the same refresh barrier as C-l so input queued after
                // focus sees the requested snapshot.
                runtime.frame.input.snapshot_refresh_pending = true;
            }
            let accepted = runtime.frame.input.interaction_timing.capture(
                runtime.frame.display.requested.width,
                runtime.registry.modes.clone(),
            );
            runtime.frame.input.snapshot_refresh_pending &= accepted;
            return Ok(Some(Continue));
        }
        runtime.frame.input.snapshot_refresh_pending = false;
        if command == ViewCommand::Help {
            suspend_hosted_menu(runtime, true);
        }
        let (session, navigation, _, display) = runtime.session_data();
        navigation.open_generated(
            Path::new(generated_path(command)),
            &session,
            display.requested.width,
            display.requested.height,
        );
        Ok(Some(Redraw))
    }

    pub(super) fn kill_or_bury(command: ViewCommand, ex: &mut Executor<'_>) -> Executed {
        if ex.pending_visit.is_some() {
            return Ok(Some(Continue));
        }
        let runtime = &mut *ex.runtime;
        // In a split, `q` on a window's last buffer deletes the window, as
        // `quit-window` does.
        if command == ViewCommand::KillBuffer
            && runtime.frame.selection.windows().len() > 1
            && !runtime.navigation.has_kill_replacement()
        {
            let change = runtime.quit_window();
            runtime.replay_window_change(change);
            return Ok(Some(Continue));
        }
        let visit = if command == ViewCommand::KillBuffer {
            let (session, navigation, _, display) = runtime.session_data();
            navigation
                .kill_buffer(&session, display.requested.width, display.requested.height)
                .map(|visit| (visit, Return::Kill))
        } else {
            let size = runtime.frame.display.requested;
            runtime
                .navigation
                .bury_buffer(size.width, size.height)
                .map(|visit| (visit, Return::History))
                .or_else(|| {
                    let (session, navigation, _, display) = runtime.session_data();
                    navigation
                        .step_buffer(
                            true,
                            None,
                            &session,
                            display.requested.width,
                            display.requested.height,
                        )
                        .map(|visit| (visit, Return::Step))
                })
        };
        let Some((visit, route)) = visit else {
            if command == ViewCommand::KillBuffer {
                return Ok(Some(
                    runtime.request_user_quit(ExitIntent::Quit, Instant::now()),
                ));
            }
            return Ok(Some(Redraw));
        };
        runtime.navigation.pending_source_open = None;
        runtime.navigation.settle(visit, route, ex.pending_visit);
        Ok(Some(Redraw))
    }

    pub(super) fn step(
        command: ViewCommand,
        inv: Invocation<'_>,
        ex: &mut Executor<'_>,
    ) -> Executed {
        let (session, navigation, _, display) = ex.runtime.session_data();
        if let Some(visit) = navigation.step_buffer(
            command == ViewCommand::PreviousBuffer,
            inv.cancelled_step,
            &session,
            display.requested.width,
            display.requested.height,
        ) {
            // A return supersedes a link still opening.
            ex.runtime.navigation.pending_source_open = None;
            ex.runtime
                .navigation
                .settle(visit, Return::Step, ex.pending_visit);
        }
        Ok(Some(Redraw))
    }
}

/// The `*selections*` buffer's commands, on the row point is on.
mod selections {
    use super::*;
    use crate::pick::{Format, PickResult, encode};
    use crate::selection::Target;
    use selection::review::{Row, Rows};

    /// The selection on point's line, from the rows the shown text was made
    /// from.
    fn row_at_point(nav: &Navigation) -> Option<Row> {
        if nav.source_view.is_some() {
            return None;
        }
        let (span, provider) = nav.app.action_on_point_line()?;
        provider
            .as_any()?
            .downcast_ref::<Rows>()?
            .get(span.id)
            .cloned()
    }

    /// `core/selections-visit`: open the selection's file, its directory
    /// listing, or its file at its line and column.
    pub(super) fn visit(ex: &mut Executor<'_>) -> Executed {
        let runtime = &mut *ex.runtime;
        let Some(row) = row_at_point(&runtime.navigation) else {
            runtime
                .navigation
                .echo("No selection on this line".to_owned());
            return Ok(Some(Redraw));
        };
        let screen = runtime.frame.display.requested;
        let (path, line_column) = match row.target {
            Target::Directory(path) => {
                runtime.cancel_entry_acceptance();
                let launcher = runtime.navigation.registry.modes.launcher();
                *ex.pending_entries = entry_view::Opening::reroot(
                    &mut runtime.navigation,
                    launcher,
                    path,
                    None,
                    screen,
                );
                return Ok(Some(Redraw));
            }
            Target::File(path) => (path, None),
            Target::Location { path, .. } => (path, row.line_column),
        };
        let link = FileLink {
            path,
            revision: None,
            line: line_column.map(|(line, _)| line),
            search: None,
            column: line_column.map(|(_, column)| column),
        };
        let note = row
            .stale
            .then(|| "The file changed since this was selected".to_owned());
        if let Some(job) = open_classified_file_link(
            &mut runtime.navigation,
            &mut runtime.messages,
            link,
            screen,
            note,
        ) {
            runtime.frame.echo.clear_notice();
            runtime.navigation.pending_source_open = Some(job);
        }
        Ok(Some(Redraw))
    }

    /// Copy one row or the current collection using the pick text format.
    pub(super) fn copy(runtime: &mut SessionRuntime, output: &mut UiOutput, all: bool) -> Executed {
        let nav = &runtime.navigation;
        let entries: Vec<_> = if all {
            nav.selections
                .members()
                .iter()
                .zip(nav.selections.details())
                .map(|(member, details)| (member.target.clone(), details.captured.line_column))
                .collect()
        } else {
            row_at_point(nav)
                .map(|row| vec![(row.target, row.line_column)])
                .unwrap_or_default()
        };
        if entries.is_empty() {
            runtime.navigation.echo(
                if all {
                    "No selections"
                } else {
                    "No selection on this line"
                }
                .to_owned(),
            );
            return Ok(Some(Redraw));
        }
        let results: Option<Vec<_>> = entries
            .into_iter()
            .map(|(target, position)| {
                Some(match target {
                    Target::File(path) => PickResult::File { path },
                    Target::Directory(path) => PickResult::Directory { path },
                    Target::Location { path, hint } => {
                        let (line, column) = position?;
                        PickResult::Location {
                            path,
                            byte: hint.byte,
                            line,
                            column,
                        }
                    }
                })
            })
            .collect();
        let encoded = results
            .ok_or_else(|| "Selection has no line and column".to_owned())
            .and_then(|results| {
                encode(
                    &results,
                    Format::Text,
                    &runtime.navigation_defaults.directory,
                )
            });
        match encoded {
            Ok(mut bytes) => {
                bytes.pop(); // The clipboard separates records without a trailing newline.
                let text = String::from_utf8(bytes).expect("text format is UTF-8");
                let context = kill::CopyContext {
                    kind: kill::CopyKind::Selections,
                    path: None,
                    revision: None,
                    buffer_name: Some("*selections*".to_owned()),
                    mode: runtime.navigation.major_mode(),
                    line: None,
                    heading: None,
                };
                kill::kill_new(
                    &mut runtime.navigation,
                    &mut runtime.frame.display.presenter,
                    output,
                    &text,
                    &context,
                );
            }
            Err(reason) => runtime.navigation.echo(format!("Not copied: {reason}")),
        }
        Ok(Some(Redraw))
    }

    /// `core/selections-remove`: unselect the selection on point's line.
    pub(super) fn remove(runtime: &mut SessionRuntime) -> Executed {
        let nav = &mut runtime.navigation;
        let message = match row_at_point(nav) {
            Some(row) if nav.selections.remove_id(&row.id) => {
                let position = row
                    .line_column
                    .map(|(line, column)| format!(":{line}:{column}"))
                    .unwrap_or_default();
                format!(
                    "Unselected {}{position} ({} selected)",
                    display_home_path(row.target.path()),
                    nav.selections.len()
                )
            }
            Some(_) => "Already unselected".to_owned(),
            None => "No selection on this line".to_owned(),
        };
        nav.echo(message);
        Ok(Some(Redraw))
    }

    /// `core/selections-move-up` (`up`) and `core/selections-move-down`:
    /// move the selection on point's line one place in the selection order.
    /// Point lands on it when the buffer's text is made again.
    pub(super) fn move_row(runtime: &mut SessionRuntime, up: bool) -> Executed {
        let nav = &mut runtime.navigation;
        let Some(row) = row_at_point(nav) else {
            nav.echo("No selection on this line".to_owned());
            return Ok(Some(Redraw));
        };
        match nav.selections.move_id(&row.id, up) {
            selection::Moved::To(index) => {
                nav.app.generated_point = u32::try_from(index)
                    .ok()
                    .map(crate::document::actions::ActionId);
            }
            selection::Moved::AtEnd => nav.echo(
                if up {
                    "Already the first selection"
                } else {
                    "Already the last selection"
                }
                .to_owned(),
            ),
            selection::Moved::Missing => nav.echo("Already unselected".to_owned()),
        }
        Ok(Some(Redraw))
    }
}

/// Links, point handoffs and the external editor.
mod links {
    use super::*;

    pub(super) fn follow_link(
        runtime: &mut SessionRuntime,
        source: &OutlineDocument,
        other_window: bool,
    ) -> Executed {
        let job = if other_window {
            run_org_enter_other(runtime, source)
        } else {
            run_org_enter(
                &mut runtime.navigation,
                source,
                &mut runtime.messages,
                &mut runtime.frame.input.overlay,
                runtime.frame.display.requested,
            )
        };
        if let Some(job) = job {
            runtime.frame.echo.clear_notice();
            runtime.navigation.pending_source_open = Some(job);
        }
        Ok(Some(Redraw))
    }

    pub(super) fn edit_in_editor(runtime: &mut SessionRuntime) -> Executed {
        let request = match runtime.navigation.selected_view().editor_location() {
            None => Err("This row has no source file position".to_owned()),
            Some(request) if crate::paths::is_stdin_buffer(&request.path) => {
                Err("standard input has no file to edit".to_owned())
            }
            Some(request) => runtime.editor.start(request),
        };
        runtime.navigation.echo(match request {
            Ok(()) => "Opening editor…".to_owned(),
            Err(error) => format!("Editor open failed: {error}"),
        });
        Ok(Some(Redraw))
    }

    pub(super) fn store_link(runtime: &mut SessionRuntime, output: &mut UiOutput) -> Executed {
        let nav = &runtime.navigation;
        match store_link::store_link(nav.major_mode(), nav.selected_view().point_place()) {
            Ok((link, context)) => {
                kill::kill_new(
                    &mut runtime.navigation,
                    &mut runtime.frame.display.presenter,
                    output,
                    &link,
                    &context,
                );
            }
            Err(reason) => interaction_diagnostics::reject(
                runtime,
                ViewCommand::StoreLink,
                interaction_diagnostics::Reason::StoreLink(reason),
                reason,
                None,
            ),
        }
        Ok(Some(Redraw))
    }
}

/// Commands that open a menu or picker overlay.
mod overlays {
    use super::*;

    /// A menu hosted over the window, such as the zoxide jump, runs the
    /// commands its entry host takes; a cancel or accept completes it here.
    /// Its listing changes the session's selections (`core/selection-dwim`)
    /// as the selected window's listing does.
    pub(super) fn hosted(
        command: ViewCommand,
        key: Option<KeyEvent>,
        ex: &mut Executor<'_>,
    ) -> Option<Turn> {
        let runtime = &mut *ex.runtime;
        let host = runtime.frame.input.overlay.entry_host_mut()?;
        let navigation = &mut runtime.navigation;
        let selections = navigation.primary.selections(&mut navigation.selections);
        if !host.entries_mut().selection_command(command, selections)
            && matches!(host.command(command, key), entry_view::Action::Pass)
        {
            return None;
        }
        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
        Some(finish_overlay_work(runtime, ex.pending_entries).unwrap_or(Redraw))
    }

    pub(super) fn open(command: ViewCommand, ex: &mut Executor<'_>) -> Executed {
        let runtime = &mut *ex.runtime;
        let window_order: Vec<_> = runtime.frame.window_order().collect();
        if let Some(opened) = command_overlay(
            command,
            &mut runtime.navigation,
            ex.root_path,
            ex.recent_files,
            &window_order,
            runtime.frame.display.requested.height,
            runtime.frame.display.frame_rate,
        ) {
            runtime.frame.input.overlay = opened;
        }
        Ok(Some(Redraw))
    }

    /// M-x: suspends a hosted menu, which the palette restores on its exit.
    pub(super) fn execute_extended_command(runtime: &mut SessionRuntime) -> Executed {
        let context = command_context(runtime);
        let suspended_host = suspend_hosted_menu(runtime, false);
        if !runtime.frame.input.overlay.is_none() {
            runtime
                .navigation
                .echo("Close the current prompt before M-x".to_owned());
            return Ok(Some(Redraw));
        }
        let mut palette = CommandPalette::for_context(
            &runtime.frame.input.keymap,
            &context,
            runtime.frame.command_history.names(),
        );
        palette.suspended_host = suspended_host;
        palette.adjust_viewport(
            &mut runtime.navigation.app,
            &mut runtime.navigation.source_view,
            runtime.frame.display.requested.height,
        );
        runtime.frame.input.overlay = Overlay::CommandPalette(palette);
        Ok(Some(Redraw))
    }

    pub(super) fn marks(
        runtime: &mut SessionRuntime,
        source: &OutlineDocument,
        ring: MarkRing,
    ) -> Executed {
        show_mark_picker(runtime, source, ring);
        Ok(Some(Redraw))
    }

    pub(in crate::tui) fn anchor_backlinks(
        runtime: &mut SessionRuntime,
        _: ViewCommand,
    ) -> Executed {
        let app = &runtime.navigation.app;
        let link = app.anchor_link_span().map(|span| {
            let hit = app.link_hit(span);
            buffer::SelectedLink {
                anchor: hit.anchor,
                target: hit.target,
                prepared_offset: hit.prepared_offset,
            }
        });
        if let Some(link) = link {
            start_anchor_backlinks(runtime, link);
        }
        Ok(Some(Redraw))
    }
}

/// Interaction statistics and drawing diagnostics.
mod diagnostics {
    use super::*;

    pub(super) fn memory_sampling(command: ViewCommand, runtime: &mut SessionRuntime) -> Executed {
        let on = command == ViewCommand::StartMemorySampling;
        let collector = &mut runtime.frame.input.interaction_timing.collector;
        let message = match collector.set_memory_sampling(on) {
            None => "Interaction statistics are not collected",
            Some(true) if on => "Memory sampling is already on",
            Some(false) if !on => "Memory sampling is already off",
            Some(_) if on => "Memory sampling started: about every 500 ms while idle",
            Some(_) => "Memory sampling stopped",
        };
        runtime.navigation.echo(message.to_owned());
        // Refresh a selected statistics window so its button follows.
        if runtime
            .navigation
            .window_showing_resource(Path::new(crate::mode::INTERACTION_STATS_PATH), None)
            == Some(runtime.navigation.selected_window_ref())
        {
            runtime.frame.input.deferred_command = Some(ViewCommand::InteractionStats.into());
            runtime.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
                KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
            )));
        }
        Ok(Some(Redraw))
    }

    pub(super) fn dump_interaction_stats(runtime: &mut SessionRuntime) -> Executed {
        crate::event_trace::flush();
        if let Some(sender) = runtime
            .frame
            .input
            .interaction_timing
            .collector
            .dump_sender(runtime.registry.modes.clone())
        {
            if let Err(error) = runtime.frame.interaction_dump.request(sender) {
                runtime.navigation.echo(error);
            }
        } else {
            runtime
                .navigation
                .echo("Interaction statistics request is already pending".to_owned());
        }
        Ok(Some(Redraw))
    }
}

/// The selected view's own commands: visibility, the companion tree,
/// prepared actions and the mode fall-through.
mod view {
    use super::*;

    /// A bounded viewport preview takes its menu and motion commands first.
    pub(super) fn viewport_preview(
        command: ViewCommand,
        inv: Invocation<'_>,
        runtime: &mut SessionRuntime,
    ) -> Option<Turn> {
        if !runtime.frame.input.overlay.is_none()
            || runtime.navigation.source_view.is_some()
            || runtime.navigation.app.viewport_preview.is_none()
        {
            return None;
        }
        if command == ViewCommand::MenuCancel {
            runtime.navigation.app.viewport_preview = None;
            return Some(Redraw);
        }
        if runtime.navigation.app.preview_command(command) {
            return Some(Redraw);
        }
        if matches!(command, ViewCommand::NextItem | ViewCommand::PreviousItem) {
            runtime.navigation.wait_for_stage(command, inv.key);
            return Some(Continue);
        }
        None
    }

    pub(in crate::tui) fn inspect_action(runtime: &mut SessionRuntime, _: ViewCommand) -> Executed {
        if let Some(command) = runtime
            .navigation
            .app
            .prepared_button_at_point(&runtime.registry)
        {
            runtime.frame.input.deferred_command = Some(command.into());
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
        inv: Invocation<'_>,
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
        inv: Invocation<'_>,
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
            mark_state::pop(runtime.navigation.selected_view_mut());
        }
        Ok(Some(Redraw))
    }

    /// Any other command goes to the selected view's named input. A physical
    /// page key falls through to the scroll-burst path instead, and a named
    /// mode command reports the mode it needs.
    pub(super) fn named(
        command: ViewCommand,
        inv: Invocation<'_>,
        ex: &mut Executor<'_>,
    ) -> Executed {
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
        if let Some(owner) = keymap::registry::owner(command, &runtime.registry) {
            let name = command.identity().render(NameDisplay::Qualified);
            runtime
                .navigation
                .echo(format!("{name} works only in {owner}"));
        }
        Ok(Some(Redraw))
    }
}

#[cfg(test)]
mod tests;
