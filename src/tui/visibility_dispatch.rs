//! Existing fold, cycle, visibility-wait and palette dispatch adapters.
//! Navigation retains stage state; the parent event loop retains phase order.

use super::*;

/// `f <digit>` and `f <arrow>`, and their `M-x` names: set the shown
/// buffer's fold depth (see [`App::depth_folds`]). A large buffer stages
/// the change like the other fold commands. Source symbol nesting supplies
/// levels to the shared plan; boundary symbols fold their whole contents.
pub(super) fn run_fold_depth(nav: &mut Navigation, command: ViewCommand) {
    nav.refresh_buffer_state();
    if let Some(view) = nav.source_view.as_mut() {
        view.fold_depth(command);
    } else {
        match nav.app.depth_folds(command) {
            Ok(folded) => match nav
                .app
                .staged_fold_change(folded.clone(), FoldLanding::Heading)
            {
                Some(change) => stage_view_change(nav, change),
                None => nav.app.apply_folds(folded, FoldLanding::Heading),
            },
            Err(message) => nav.echo(message.to_owned()),
        }
    }
}

/// `TAB` (`org-cycle`) and `S-TAB` (`org-shifttab`), and their `M-x`
/// names: cycle the element at point ([`App::cycle_at_point`]) or the
/// whole buffer ([`App::global_cycle_folds`]). A large buffer stages the
/// fold change like the other fold commands, and the echo area names the
/// state reached, as Org's does.
pub(super) fn run_org_cycle(nav: &mut Navigation, command: ViewCommand) {
    nav.refresh_buffer_state();
    if nav.source_view.is_some() {
        nav.echo("Cycling needs an Org or Markdown outline".to_owned());
        return;
    }
    let at = if command == ViewCommand::OrgShifttab {
        match nav.app.global_cycle_folds() {
            Ok((folded, view)) => CycleAt::Folds(folded, FoldLanding::Heading, view.message()),
            Err(message) => CycleAt::Message(message),
        }
    } else {
        nav.app.cycle_at_point()
    };
    match at {
        CycleAt::Folds(folded, landing, state) => {
            match nav.app.staged_fold_change(folded.clone(), landing) {
                Some(change) => stage_view_change(nav, change),
                None => nav.app.apply_folds(folded, landing),
            }
            nav.echo(state.to_owned());
        }
        CycleAt::Heading(offset) => nav.app.select_heading(offset),
        CycleAt::Message(message) => nav.echo(message.to_owned()),
    }
}

/// Run a command that changes what the window shows of its buffer, its
/// folds, drawers or narrowing ([`ViewCommand::changes_visibility`]), from
/// a key, `M-x` or the wait below. While the document is still staging
/// ([`Navigation::staging`]: its first load, a resize, another fold
/// change) the command waits in [`Navigation::stage_wait`] instead of
/// acting on the view the stage replaces; the event loop runs it here once
/// the stage lands, and holds the input given after it until then, so
/// every command runs, in the order given, on the whole buffer. Returns the
/// key to handle for a command the window's key handler carries out
/// ([`palette_event`]: `RET`, `d`, `M-<right>` and the like).
pub(super) fn run_visibility_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
) -> Option<Event> {
    // Resolve `b`'s fold-return action before a stage can hold the command.
    // The queued command then remains an ordinary named unfold action when
    // replayed against the adopted view.
    let command = if command == ViewCommand::PopMark
        && pop_mark_unfolds_fold(&nav.app, nav.fold_return.as_ref())
    {
        ViewCommand::UnfoldEntry
    } else {
        command
    };
    if nav.staging() {
        // Input is held while a command waits, so none waits already.
        debug_assert!(nav.stage_wait.is_none());
        nav.stage_wait = Some(command);
        return None;
    }
    nav.refresh_buffer_state();
    let companion = command.folds_contents() && companion_view(nav).tree_focused();
    if companion {
        companion_view(nav).set_tree_focus(false);
    }
    match command {
        ViewCommand::ForwardChar | ViewCommand::BackwardChar => {
            let forward = command == ViewCommand::ForwardChar;
            if let Some(view) = nav.source_view.as_mut() {
                motion::CharacterMotion::move_character(view, forward);
            } else {
                motion::CharacterMotion::move_character(&mut nav.app, forward);
            }
        }
        ViewCommand::FoldLevel(_) | ViewCommand::FoldMoreLevels | ViewCommand::FoldFewerLevels => {
            run_fold_depth(nav, command);
        }
        ViewCommand::OrgCycle | ViewCommand::OrgShifttab => run_org_cycle(nav, command),
        ViewCommand::ToggleFold => {
            // Execute the named action directly: RET now names org-enter.
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            if let Some(view) = nav.source_view.as_mut() {
                view.handle_in(Event::Key(key), None);
            } else if let Some(change) = nav.app.viewport_change(key) {
                stage_view_change(nav, change);
            } else {
                nav.app.key(key);
            }
        }
        ViewCommand::NarrowToSubtreeToggle | ViewCommand::NarrowToSubtree | ViewCommand::Widen => {
            run_narrowing(nav, startup, target, command, screen);
        }
        _ => {
            let event = palette_event(command);
            if !companion {
                return event;
            }
            if let Some(event) = event {
                if let Some(view) = nav.source_view.as_mut() {
                    view.handle_in(event, None);
                } else if let Event::Key(key) = event {
                    if let Some(change) = nav.app.viewport_change(key) {
                        stage_view_change(nav, change);
                    } else {
                        nav.app.key(key);
                    }
                }
            }
        }
    }
    if companion {
        let view = companion_view(nav);
        window::reflect_contents_point(view);
        view.set_tree_focus(true);
    }
    None
}

/// The command waiting for the stage ([`run_visibility_command`]), run
/// once the stage has landed. Returns whether one ran, and the key to
/// handle for it, if any.
pub(super) fn run_waiting_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    screen: ScreenSize,
) -> (bool, Option<Event>) {
    if nav.staging() {
        return (false, None);
    }
    match nav.stage_wait.take() {
        Some(command) if command.companion_action() => {
            window::companion_command(companion_view(nav), command);
            (true, None)
        }
        // An ordinary pop was already resolved as a mark action before the
        // wait. Do not reinterpret it against the adopted view.
        Some(ViewCommand::PopMark) => (true, palette_event(ViewCommand::PopMark)),
        Some(command) => (
            true,
            run_visibility_command(nav, startup, target, command, screen),
        ),
        None => (false, None),
    }
}

pub(super) fn palette_event(command: ViewCommand) -> Option<Event> {
    let (code, modifiers) = match command {
        ViewCommand::SearchHeadings => (KeyCode::Char('t'), KeyModifiers::ALT),
        ViewCommand::IsearchForward => (KeyCode::Char('s'), KeyModifiers::CONTROL),
        ViewCommand::IsearchReverse => (KeyCode::Char('r'), KeyModifiers::CONTROL),
        ViewCommand::ToggleTree => (KeyCode::Char('t'), KeyModifiers::NONE),
        ViewCommand::AcceptTree => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::CancelTree => (KeyCode::Esc, KeyModifiers::NONE),
        ViewCommand::ShowMarks => (KeyCode::Char('r'), KeyModifiers::NONE),
        ViewCommand::ToggleDrawers => (KeyCode::Char('d'), KeyModifiers::NONE),
        ViewCommand::FoldChildren => (KeyCode::Right, KeyModifiers::ALT),
        ViewCommand::UnfoldChildren => (KeyCode::Left, KeyModifiers::ALT),
        ViewCommand::ToggleFold => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::FoldEntry => (KeyCode::Left, KeyModifiers::NONE),
        ViewCommand::UnfoldEntry => (KeyCode::Right, KeyModifiers::NONE),
        ViewCommand::Recenter => (KeyCode::Char('l'), KeyModifiers::CONTROL),
        ViewCommand::PreviousBuffer => (KeyCode::Char('['), KeyModifiers::NONE),
        ViewCommand::NextBuffer => (KeyCode::Char(']'), KeyModifiers::NONE),
        ViewCommand::FindDefinition => (KeyCode::Char('.'), KeyModifiers::ALT),
        ViewCommand::Suspend => (KeyCode::Char('z'), KeyModifiers::CONTROL),
        ViewCommand::MenuNext => (KeyCode::Down, KeyModifiers::NONE),
        ViewCommand::MenuPrevious => (KeyCode::Up, KeyModifiers::NONE),
        ViewCommand::MenuNextWrap => (KeyCode::Down, KeyModifiers::ALT),
        ViewCommand::MenuPreviousWrap => (KeyCode::Up, KeyModifiers::ALT),
        ViewCommand::MenuAccept => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::MenuCancel => (KeyCode::Esc, KeyModifiers::NONE),
        ViewCommand::InputStart => (KeyCode::Char('a'), KeyModifiers::CONTROL),
        ViewCommand::InputEnd => (KeyCode::Char('e'), KeyModifiers::CONTROL),
        ViewCommand::SelectionStart => (KeyCode::Home, KeyModifiers::NONE),
        ViewCommand::SelectionEnd => (KeyCode::End, KeyModifiers::NONE),
        ViewCommand::InputBackwardChar => (KeyCode::Char('b'), KeyModifiers::CONTROL),
        ViewCommand::InputForwardChar => (KeyCode::Char('f'), KeyModifiers::CONTROL),
        ViewCommand::InputBackwardWord => (KeyCode::Char('b'), KeyModifiers::ALT),
        ViewCommand::InputForwardWord => (KeyCode::Char('f'), KeyModifiers::ALT),
        ViewCommand::InputDeleteWord => (KeyCode::Char('d'), KeyModifiers::ALT),
        ViewCommand::InputCapitalizeWord => (KeyCode::Char('c'), KeyModifiers::ALT),
        ViewCommand::InputLowercaseWord => (KeyCode::Char('l'), KeyModifiers::ALT),
        ViewCommand::InputUppercaseWord => (KeyCode::Char('u'), KeyModifiers::ALT),
        ViewCommand::InputKillLine => (KeyCode::Char('k'), KeyModifiers::CONTROL),
        ViewCommand::InputKillAll => (KeyCode::Char('u'), KeyModifiers::CONTROL),
        ViewCommand::InputKillBackwardWord => (KeyCode::Char('w'), KeyModifiers::CONTROL),
        ViewCommand::InputDeleteBackward => (KeyCode::Backspace, KeyModifiers::NONE),
        ViewCommand::InputDeleteForward => (KeyCode::Delete, KeyModifiers::NONE),
        // The window's own keys, the same in every major mode.
        ViewCommand::LineDown => (KeyCode::Down, KeyModifiers::NONE),
        ViewCommand::LineUp => (KeyCode::Up, KeyModifiers::NONE),
        ViewCommand::PageDown => (KeyCode::Char(' '), KeyModifiers::NONE),
        ViewCommand::HalfPageDown => (KeyCode::PageDown, KeyModifiers::NONE),
        ViewCommand::HalfPageUp => (KeyCode::PageUp, KeyModifiers::NONE),
        ViewCommand::NextSibling => (KeyCode::Char('n'), KeyModifiers::NONE),
        ViewCommand::PreviousSibling => (KeyCode::Char('p'), KeyModifiers::NONE),
        ViewCommand::UpHeading => (KeyCode::Char('u'), KeyModifiers::NONE),
        ViewCommand::PopMark => (KeyCode::Char('b'), KeyModifiers::NONE),
        _ => return None,
    };
    Some(Event::Key(KeyEvent::new(code, modifiers)))
}
