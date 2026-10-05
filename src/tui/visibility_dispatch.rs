//! Existing fold, cycle, visibility-wait and palette dispatch adapters.
//! Navigation retains stage state; the parent event loop retains phase order.

use super::*;

/// The point and fold state before an entry-fold command. Named dispatch and
/// legacy window input share the same fold-return bookkeeping.
pub(super) struct FoldCommandState {
    folds: Folds,
    mark: Option<Mark>,
    position: (Option<usize>, isize, bool),
    screen_offset: usize,
}

impl FoldCommandState {
    pub(super) fn capture(app: &App) -> Self {
        Self {
            folds: app.folded.clone(),
            mark: app.current_mark(),
            position: interaction_position(app),
            screen_offset: app.viewport_preview.as_ref().map_or_else(
                || app.cursor.saturating_sub(app.top),
                ViewportPreview::screen_offset,
            ),
        }
    }

    pub(super) fn finish(self, nav: &mut Navigation) {
        if let Some(offset) = nav.app.folded.newly_folded(&self.folds) {
            let heading_line = heading_source_line(&nav.app, offset);
            nav.fold_return = Some(FoldReturn {
                exact: self
                    .mark
                    .as_ref()
                    .and_then(|mark| mark.exact.as_ref())
                    .and_then(crate::position::SnapshotPosition::prepared)
                    .cloned(),
                heading_line,
                point_line: self.position.0.unwrap_or(heading_line),
                visual_row: self.mark.as_ref().map_or(0, |mark| mark.visual_row),
                screen_offset: self.screen_offset,
            });
        } else if let Some(offset) = nav.app.folded.newly_opened(&self.folds) {
            let heading_line = heading_source_line(&nav.app, offset);
            if let Some(saved) = nav
                .fold_return
                .take()
                .filter(|saved| saved.heading_line == heading_line)
            {
                restore_fold_point(&mut nav.app, &saved);
                // A quick preview retains only structural placement. Keep the
                // exact point until the complete opening projection lands.
                if nav.staging() {
                    nav.fold_return = Some(saved);
                }
            }
        } else if interaction_position(&nav.app) != self.position {
            nav.fold_return = None;
        }
    }
}

/// Complete an opening fold's saved-point restoration after stage adoption.
pub(super) fn settle_fold_return(nav: &mut Navigation) {
    if nav.staging() {
        return;
    }
    let Some(saved) = nav.fold_return.as_ref() else {
        return;
    };
    let Some(line) = saved.heading_line.checked_sub(nav.app.source_line_base) else {
        return;
    };
    let Some(offset) = nav
        .app
        .facts
        .source_line_offsets
        .get(line.saturating_sub(1))
        .and_then(|offset| offset.checked_add(nav.app.source_byte_base))
    else {
        return;
    };
    if !nav.app.shared.contains_fold(offset) {
        let saved = nav.fold_return.take().unwrap();
        restore_fold_point(&mut nav.app, &saved);
    }
}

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
        ViewCommand::ForwardWord | ViewCommand::BackwardWord => {
            let forward = command == ViewCommand::ForwardWord;
            if let Some(view) = nav.source_view.as_mut() {
                motion::CharacterMotion::move_word(view, forward);
            } else {
                motion::CharacterMotion::move_word(&mut nav.app, forward);
            }
        }
        ViewCommand::BeginningOfLine | ViewCommand::EndOfLine => {
            let end = command == ViewCommand::EndOfLine;
            if let Some(view) = nav.source_view.as_mut() {
                motion::CharacterMotion::move_line_boundary(view, end);
            } else {
                motion::CharacterMotion::move_line_boundary(&mut nav.app, end);
            }
        }
        ViewCommand::FoldLevel(_) | ViewCommand::FoldMoreLevels | ViewCommand::FoldFewerLevels => {
            run_fold_depth(nav, command);
        }
        ViewCommand::OrgCycle | ViewCommand::OrgShifttab => run_org_cycle(nav, command),
        ViewCommand::ToggleFold | ViewCommand::FoldEntry | ViewCommand::UnfoldEntry => {
            // Execute the resolved action directly. Its legacy event belongs
            // to the window adapter, not to the current keymap's bindings.
            let code = match command {
                ViewCommand::FoldEntry => KeyCode::Left,
                ViewCommand::UnfoldEntry => KeyCode::Right,
                _ => KeyCode::Enter,
            };
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            if let Some(view) = nav.source_view.as_mut() {
                view.handle_in(Event::Key(key), None);
            } else {
                let before = FoldCommandState::capture(&nav.app);
                if let Some(change) = nav.app.viewport_change(key) {
                    stage_view_change(nav, change);
                } else {
                    nav.app.key(key);
                }
                before.finish(nav);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_entry_folds_do_not_replay_rebound_arrows() {
        for width in [100, 54] {
            for (name, source) in [
                (
                    "named.org",
                    "* Heading\nBody with an exact point.\n* Later\nTail\n",
                ),
                (
                    "named.md",
                    "# Heading\nBody with an exact point.\n# Later\nTail\n",
                ),
            ] {
                let path = Path::new(name);
                let document = OutlineDocument::from_source(mode_for(path), source, path);
                let mut app = App::from_document(&document, path, width, 24);
                motion::CharacterMotion::put_character_point(
                    &mut app,
                    document.find("exact").unwrap(),
                );
                let before = app.current_mark().unwrap();
                let offset = app.outline[0].offset;
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                let screen = ScreenSize { width, height: 24 };
                for command in [ViewCommand::FoldEntry, ViewCommand::UnfoldEntry] {
                    assert!(ViewCommand::named().any(|named| named == command));
                    assert!(palette_event(command).is_none());
                }
                assert!(run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::FoldEntry,
                    screen
                )
                .is_none());
                assert!(nav.app.folded.contains(&offset));
                assert!(nav.fold_return.is_some());

                // A resize queues the resolved unfold; replay performs the
                // action itself and returns no newly interpreted arrow.
                nav.app.record_resize(width, 24);
                nav.stage_rx = Some(spawn_view_update(&nav.app));
                assert!(run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::PopMark,
                    screen
                )
                .is_none());
                assert_eq!(nav.stage_wait, Some(ViewCommand::UnfoldEntry));
                let stage = nav.stage_rx.take().unwrap().recv().unwrap();
                nav.app.adopt_stage(stage);
                assert_eq!(
                    run_waiting_command(&mut nav, &document, None, screen),
                    (true, None)
                );
                assert!(!nav.app.folded.contains(&offset));
                assert_eq!(nav.app.current_mark().unwrap().exact, before.exact);
                assert!(nav.app.buffer.marks.is_empty());
                assert!(nav.fold_return.is_none());
            }
        }
    }
}
