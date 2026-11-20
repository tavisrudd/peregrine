//! Named fold, cycle and visibility-wait adapters.
//! Navigation retains stage state; the parent event loop retains phase order.

use super::*;
use crate::navigation_target::InitialTarget;

/// The point and fold state before an entry-fold command, for its fold-return
/// bookkeeping. Keys reach it through their resolved visibility command.
struct FoldCommandState {
    folds: Folds,
    mark: Option<Mark>,
    position: (Option<usize>, isize, bool),
    screen_offset: usize,
}

impl FoldCommandState {
    fn capture(app: &App) -> Self {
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

    fn finish(self, nav: &mut Navigation) {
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
                visual_row: self.mark.as_ref().map_or_default(|mark| mark.visual_row),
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

type FoldDepthResult = Result<Option<(bool, Folds, Option<usize>)>, &'static str>;

/// Fold-depth publication supplied by a buffer's view.
pub(super) trait FoldDepth {
    fn change_fold_depth(&mut self, command: ViewCommand) -> FoldDepthResult;
}

impl FoldDepth for App {
    fn change_fold_depth(&mut self, command: ViewCommand) -> FoldDepthResult {
        let folded = self.depth_folds(command)?;
        if let Some(change) = self.staged_fold_change(folded.clone(), FoldLanding::Heading) {
            Ok(Some(change))
        } else {
            self.apply_folds(folded, FoldLanding::Heading);
            Ok(None)
        }
    }
}

impl FoldDepth for SourceView {
    fn change_fold_depth(&mut self, command: ViewCommand) -> FoldDepthResult {
        self.fold_depth(command);
        Ok(None)
    }
}

/// `f <digit>` and `f <arrow>` apply the shared fold-depth plan.
pub(super) fn run_fold_depth(nav: &mut Navigation, command: ViewCommand) {
    nav.refresh_buffer_state();
    match nav.selected_view_mut().change_fold_depth(command) {
        Ok(Some(change)) => stage_view_change(nav, change),
        Ok(None) => {}
        Err(message) => nav.echo(message.to_owned()),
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
    let companion = command.folds_contents() && nav.selected_view_mut().tree_focused();
    if companion {
        nav.selected_view_mut().set_tree_focus(false);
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
        let view = nav.selected_view_mut();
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
            window::companion_command(nav.selected_view_mut(), command);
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
mod tests;
