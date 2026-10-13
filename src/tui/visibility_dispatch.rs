//! Named fold, cycle and visibility-wait adapters.
//! Navigation retains stage state; the parent event loop retains phase order.

use super::*;
use crate::navigation_target::InitialTarget;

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
    if !nav.app.buffer.shared_state().contains_fold(offset) {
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
/// named action for a command delegated to the window owner, without
/// translating it back into a key binding.
pub(super) fn run_visibility_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
    original_key: Option<KeyEvent>,
) -> Option<ViewCommand> {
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
        nav.wait_for_stage(command, original_key);
        return None;
    }
    if let Some(view) = nav.source_view.as_mut() {
        cursor_dispatch::capture_projection(view);
    } else {
        cursor_dispatch::capture_projection(&mut nav.app);
    }
    nav.refresh_buffer_state();
    let companion = command.folds_contents() && companion_view(nav).tree_focused();
    if companion {
        companion_view(nav).set_tree_focus(false);
    }
    match command {
        ViewCommand::FoldLevel(_) | ViewCommand::FoldMoreLevels | ViewCommand::FoldFewerLevels => {
            run_fold_depth(nav, command);
        }
        ViewCommand::OrgCycle | ViewCommand::OrgShifttab => run_org_cycle(nav, command),
        ViewCommand::ToggleFold | ViewCommand::FoldEntry | ViewCommand::UnfoldEntry => {
            if let Some(view) = nav.source_view.as_mut() {
                view.named_input_command(command);
            } else {
                let before = FoldCommandState::capture(&nav.app);
                if let Some(change) = nav.app.viewport_command(command) {
                    stage_view_change(nav, change);
                } else {
                    nav.app.named_input_command(command);
                }
                before.finish(nav);
            }
        }
        ViewCommand::NarrowToSubtreeToggle | ViewCommand::NarrowToSubtree | ViewCommand::Widen => {
            run_narrowing(nav, startup, target, command, screen);
        }
        ViewCommand::ToggleDrawers | ViewCommand::FoldChildren | ViewCommand::UnfoldChildren => {
            if let Some(view) = nav.source_view.as_mut() {
                view.named_input_command(command);
            } else if let Some(change) = nav.app.viewport_command(command) {
                stage_view_change(nav, change);
            } else {
                nav.app.named_input_command(command);
            }
        }
        // Point and ordinary mark commands share the stage barrier but keep
        // their separate window/history owners after it. The fold-return
        // form of PopMark was resolved to UnfoldEntry above.
        _ => return Some(command),
    }
    if companion {
        let view = companion_view(nav);
        window::reflect_contents_point(view);
        view.set_tree_focus(true);
    }
    None
}

/// The command waiting for the stage ([`run_visibility_command`]), run
/// once the stage has landed. Returns whether one ran, and a delegated
/// named command with its original key, if any.
pub(super) fn run_waiting_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    screen: ScreenSize,
) -> (bool, Option<(ViewCommand, Option<KeyEvent>)>) {
    if nav.staging() {
        return (false, None);
    }
    match nav.take_stage_wait() {
        Some((command, _)) if command.companion_action() => {
            window::companion_command(companion_view(nav), command);
            (true, None)
        }
        // An ordinary pop was already resolved as a mark action before the
        // wait. Do not reinterpret it against the adopted view.
        Some((ViewCommand::PopMark, key)) => (true, Some((ViewCommand::PopMark, key))),
        Some((command, key)) => (
            true,
            run_visibility_command(nav, startup, target, command, screen, key)
                .map(|command| (command, key)),
        ),
        None => (false, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_drawer_command_uses_its_name_with_a_key_or_palette_origin() {
        let path = Path::new("stage.org");
        let document =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Heading\nBody\n", path);
        let app = App::from_document(&document, path, 100, 30);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let screen = ScreenSize {
            width: 100,
            height: 30,
        };
        // A rebound key is opaque input provenance. The named drawer action
        // must not be reconstructed from its default physical binding.
        let rebound = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
        for original in [Some(rebound), None] {
            let before = nav.app.show_drawers;
            nav.stage_rx = Some(spawn_view_update(&nav.app));
            assert_eq!(
                run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::ToggleDrawers,
                    screen,
                    original,
                ),
                None,
            );
            let stage = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(stage);
            assert_eq!(
                run_waiting_command(&mut nav, &document, None, screen),
                (true, None)
            );
            assert_ne!(nav.app.show_drawers, before);
            assert_eq!(nav.take_stage_wait(), None);
        }
    }

    #[test]
    fn large_named_drawer_and_child_fold_commands_stage_before_reflow() {
        let path = Path::new("large-stage.org");
        let source = format!("* Root\n** Child\n{}", "body line\n".repeat(8_000));
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        for command in [
            ViewCommand::ToggleDrawers,
            ViewCommand::FoldChildren,
            ViewCommand::UnfoldChildren,
        ] {
            let mut nav = Navigation::new(
                App::from_document(&document, path, screen.width, screen.height),
                None,
                false,
                path.to_owned(),
            );
            if command == ViewCommand::UnfoldChildren {
                nav.app.folded.insert(nav.app.outline[1].offset);
                nav.app.reflow(screen.width, screen.height);
            }
            let before_drawers = nav.app.show_drawers;
            let before_folds = nav.app.folded.clone();
            let before_reflows = nav.app.reflows;
            assert_eq!(
                run_visibility_command(&mut nav, &document, None, command, screen, None),
                None
            );
            assert!(nav.stage_rx.is_some(), "{command:?} must stage");
            assert_eq!(nav.app.reflows, before_reflows);
            assert!(nav.app.pending_view.is_some());
            // Staging publishes canonical intent and a bounded preview. It
            // leaves whole-document rendering to the worker, as the key path did.
            let stage = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(stage);
            if command == ViewCommand::ToggleDrawers {
                assert_ne!(nav.app.show_drawers, before_drawers);
            } else {
                assert_ne!(nav.app.folded, before_folds);
            }
        }
    }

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
                motion::CursorWindow::put_character_point(
                    &mut app,
                    document.find("exact").unwrap(),
                );
                let before = app.current_mark().unwrap();
                let offset = app.outline[0].offset;
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                let screen = ScreenSize { width, height: 24 };
                for command in [ViewCommand::FoldEntry, ViewCommand::UnfoldEntry] {
                    assert!(ViewCommand::named().any(|named| named == command));
                }
                assert!(run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::FoldEntry,
                    screen,
                    None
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
                    screen,
                    None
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
                assert!(nav.app.buffer.marks().is_empty());
                assert!(nav.fold_return.is_none());
            }
        }
    }

    #[test]
    fn staged_mark_pop_stays_a_mark_after_a_later_fold() {
        let path = Path::new("staged-mark.org");
        let document = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* First\nBody\n* Second\nMore body\n",
            path,
        );
        let mut app = App::from_document(&document, path, 80, 24);
        let first = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        assert_eq!(
            run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::PopMark,
                screen,
                None
            ),
            None
        );
        assert_eq!(nav.stage_wait, Some(ViewCommand::PopMark));
        let stage = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(stage);
        assert_eq!(
            run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::FoldEntry,
                screen,
                None
            ),
            None
        );
        let folded = nav.app.folded.clone();
        assert!(nav.fold_return.is_some());
        assert_eq!(
            run_waiting_command(&mut nav, &document, None, screen),
            (true, Some((ViewCommand::PopMark, None)))
        );
        let mut pending_source_open = None;
        let mut pending_visit = None;
        crate::tui::run_pop_mark(
            &mut nav,
            &mut pending_source_open,
            &mut pending_visit,
            screen,
        );
        assert_eq!(nav.app.current_mark(), Some(first));
        assert_eq!(nav.app.folded, folded, "late fold was not reinterpreted");
    }
}
