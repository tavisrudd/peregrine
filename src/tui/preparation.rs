//! Document projection producers and the staged window preparation slot.
//! Immutable resource/prepared facts are shared; native transfer is prepared on a worker.

use super::*;

mod geometry;
pub(in crate::tui) mod retained;
pub(super) use geometry::{StagePoll, StageSlot};

/// What a worker needs to lay out a window's buffer as another window of it:
/// the window's section of the load's prepared document, its folds and
/// drawers, and the buffer's render settings and retained renders.
struct ShellInputs {
    document: OutlineDocument,
    runtime: crate::mode::runtime::Runtime,
    path: PathBuf,
    height: usize,
    show_drawers: bool,
    folded: Folds,
    fit: document_view::RetainedFit,
}
impl ShellInputs {
    fn capture(app: &App) -> Self {
        Self {
            document: app
                .buffer
                .prepared_document()
                .section(app.source_byte_base..app.source_byte_base + app.source.len()),
            runtime: app.buffer.runtime().clone(),
            path: app.buffer.path().to_path_buf(),
            height: app.height,
            show_drawers: app.show_drawers,
            folded: app.folded.clone(),
            // The worker renders with the buffer's fill column and title, into
            // and from the buffer's retained renders.
            fit: document_view::RetainedFit {
                renders: app.buffer.renders.clone(),
                fill_column: app.buffer.shared_state().fill_column(),
                title: app.buffer.title().map(str::to_owned),
            },
        }
    }
}

pub(super) fn spawn_view_update(app: &App) -> StageSlot {
    let inputs = ShellInputs::capture(app);
    let width = app.width;
    let render_width = app.frame_layout().rects.body.width;
    let tree_shown = app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown);
    let companion_preview = app.companion_preview;
    let source_byte_base = app.source_byte_base;
    let source_line_base = app.source_line_base;
    let total_source_lines = app.total_source_lines;
    let path_label = app.buffer.path_label().to_owned();
    let (tx, rx) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    spawn_named("ov-view-update", move || {
        let mut prepared = App::with_retained_literals(
            inputs.document,
            inputs.runtime,
            &inputs.path,
            (render_width, inputs.height),
            (inputs.show_drawers, inputs.folded),
            inputs.fit,
        );
        prepared.width = width;
        prepared.companion_preview = companion_preview || tree_shown;
        // The section's canonical base already bound the render's positions.
        debug_assert_eq!(prepared.source_byte_base, source_byte_base);
        prepared.source_line_base = source_line_base;
        prepared.total_source_lines = total_source_lines;
        prepared.buffer.set_path_label(path_label);
        let _ = tx.publish(prepared);
    });
    rx.into()
}

/// Render `app`'s rows at `body_width`, the contents width beside its
/// summoned tree, into the buffer's retained renders, where the geometry fit
/// that shows the tree adopts them ([`App::adopt_retained_render`]). One
/// quiet worker job at a lowered CPU priority; it renders from the load's
/// prepared document, never parsing the file again, and retains nothing once
/// cancelled.
pub(super) fn spawn_tree_width_render(
    app: &App,
    body_width: usize,
) -> crate::worker::WorkerJob<()> {
    let inputs = ShellInputs::capture(app);
    crate::worker::WorkerJob::spawn_low_priority("Tree width render", move |permit| {
        permit.check()?;
        let mut shell = App::retained_shell(
            inputs.document,
            inputs.runtime,
            &inputs.path,
            (body_width, inputs.height),
            (inputs.show_drawers, inputs.folded),
            inputs.fit,
        );
        shell.reflow(body_width, inputs.height);
        permit.check()?;
        shell.retain_render();
        // The shell, and the rows the cache now shares, drop here.
        Ok(())
    })
}

/// After a frame of the selected window was presented: let a settled
/// document window prepare its tree-width rows ([`App::prepare_tree_width`]).
/// A picker or other overlay over the window (and any preview it shows)
/// starts nothing, nor does a window whose stage is still in flight.
pub(super) fn prepare_tree_width(nav: &mut Navigation, overlay: bool) {
    if overlay || nav.source_view.is_some() || nav.stage_rx.is_some() {
        return;
    }
    nav.app.prepare_tree_width();
}

/// Whether the installed document projection exactly fits the requested window.
pub(super) fn document_fitted(app: &App, screen: ScreenSize) -> bool {
    (app.width, app.height) == (screen.width, screen.height)
        && app.rendered_width == app.layout_for_size(screen).rects.body.width
}

/// Fit document rows using the same geometry admission for returns and resizes.
/// Real changes record their geometry before retaining or preparing new rows.
pub(super) fn fit_document(
    app: &mut App,
    stage_rx: &mut Option<StageSlot>,
    screen: ScreenSize,
) -> bool {
    if document_fitted(app, screen) {
        return false;
    }
    app.record_resize(screen.width, screen.height);
    if app.loading.is_none() && stage_rx.is_none() && !app.adopt_retained_render() {
        *stage_rx = Some(spawn_view_update(app));
    }
    true
}

/// Render the document on screen again when it was prepared at another
/// terminal size, as a resize does.
pub(super) fn fit_shown_document(nav: &mut Navigation, screen: ScreenSize) {
    if nav.source_view.is_none() {
        fit_document(&mut nav.app, &mut nav.stage_rx, screen);
    }
}

/// Start the background update that shows a large buffer's staged fold
/// (or drawer) change.
pub(super) fn stage_view_change(nav: &mut Navigation, change: (bool, Folds, Option<usize>)) {
    let plan = nav.app.plan_stage(change, false);
    stage_planned_view_change(nav, plan);
}

pub(super) fn stage_planned_view_change(nav: &mut Navigation, plan: document_view::StagePlan) {
    let (show_drawers, folded) = nav.app.resolve_stage_plan(&plan);
    let anchor = plan.landing;
    // A search keeps its own keys: no quick preview takes them over.
    let searching = nav.app.search().is_some();
    let preview = if searching {
        None
    } else {
        nav.app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
    };
    nav.app.stage_landing = None;
    if preview.is_none() && !searching {
        if let Some(line) = anchor {
            nav.app.retain_stage_landing(line);
        }
    }
    nav.app.pending_view = Some((nav.app.show_drawers, nav.app.folded.clone()));
    nav.app.viewport_preview = preview;
    nav.app.stage_show_drawers(show_drawers);
    nav.app.folded = folded;
    nav.app.synchronize_buffer_state();
    nav.app.search_stage = searching.then_some(SearchStage { landing: anchor });
    nav.stage_rx = Some(spawn_view_update(&nav.app));
}

/// A failed projection does not revoke the buffer command already admitted
/// before rendering. Keep canonical state and peer edits; release only the
/// failed window projection and retain its last successful rendered rows.
pub(super) fn failed_view_stage(nav: &mut Navigation) {
    nav.stage_rx = None;
    release_failed_stage(&mut nav.app);
}

/// [`failed_view_stage`] for any window's view.
pub(super) fn release_failed_stage(app: &mut App) {
    app.pending_view = None;
    app.stage_landing = None;
    app.viewport_preview = None;
    app.synchronize_buffer_state();
    app.loading = None;
    app.echo_message = Some("Could not finish loading this file".to_owned().into());
}

/// What one poll of a window's stage did ([`advance_stage`]).
#[derive(Debug, Eq, PartialEq)]
pub(super) enum StageStep {
    Pending,
    /// A ready projection was installed; `done` when the stage ended.
    Installed {
        done: bool,
    },
    /// A newer change superseded the stage, which ended.
    Superseded,
    /// The projection failed and the stage ended.
    Failed,
}

/// Poll `slot` once: install a ready projection that is still current into
/// `app`, and prepare one that a later change made stale again for the
/// current geometry. The one stage poll of the selected window and of every
/// other visible window.
pub(super) fn advance_stage(slot: &mut Option<StageSlot>, app: &mut App) -> StageStep {
    let Some(stage) = slot.as_mut() else {
        return StageStep::Pending;
    };
    match stage.poll(app) {
        StagePoll::Ready(prepared) => match prepared.install(app) {
            Ok(done) => {
                if done {
                    *slot = None;
                }
                StageStep::Installed { done }
            }
            Err(prepared) => {
                stage.retry(prepared, app);
                StageStep::Pending
            }
        },
        StagePoll::Superseded => {
            *slot = None;
            StageStep::Superseded
        }
        StagePoll::Failed => {
            *slot = None;
            StageStep::Failed
        }
        StagePoll::Pending => StageStep::Pending,
    }
}

/// Start the stage a search key asked for, or drop the one it superseded
/// ([`App::refresh_search`]). A key still waiting for input is handled
/// first: a burst of keys starts one stage, for the last.
pub(super) fn run_search_stage(nav: &mut Navigation, input_waiting: bool) -> bool {
    if std::mem::take(&mut nav.app.stage_drop) {
        nav.stage_rx = None;
    }
    if input_waiting {
        return false;
    }
    match nav.app.stage_start.take() {
        Some(change) => {
            stage_planned_view_change(nav, change);
            true
        }
        None => false,
    }
}

/// Resize whichever view is on screen to `screen` if it was laid out for
/// another size: a view kept in the history, on a stack, or behind a source
/// view misses the resize events that arrive while it is hidden. Returns
/// whether anything changed.
pub(super) fn fit_active_view(
    screen: ScreenSize,
    app: &mut App,
    source_view: Option<&mut SourceView>,
    stage_rx: &mut Option<StageSlot>,
) -> bool {
    if let Some(view) = source_view {
        // After a change of syntax theme the rows are highlighted again.
        window::CompanionView::pointer_window(view, None);
        window::synchronize_companion(view);
        let restyled = view.restyle();
        let (width, height, _, _) = view.panel_geometry();
        if (width, height) == (screen.width, screen.height) {
            return restyled;
        }
        view.resize(screen.width, screen.height);
        return true;
    }
    app.refresh_buffer_state();
    // After a theme swap the shown document renders again in the new
    // theme; other buffers do when they are fitted to a window.
    window::CompanionView::pointer_window(app, None);
    window::synchronize_companion(app);
    let restyled = app.restyle();
    fit_document(app, stage_rx, screen) || restyled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_preview_retains_old_point_until_staged_landing() {
        for width in [100, 54] {
            let source = format!(
                "* Big\n{}* After\nTail\n",
                "Body line with enough padding to stage.\n".repeat(2200)
            );
            let path = Path::new("no-preview.org");
            let mut app = App::new(&source, path, width, 30);
            let row = app.view.row_for_line(300).unwrap();
            app.set_point_row(row);
            app.top = row - 5;
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let old = (nav.app.cursor, nav.app.top, nav.app.source_point().cloned());
            let mut folded = nav.app.folded.clone();
            folded.insert(0);
            stage_view_change(&mut nav, (false, folded, Some(1)));
            assert!(nav.app.viewport_preview.is_none());
            assert_eq!(
                (nav.app.cursor, nav.app.top, nav.app.source_point().cloned()),
                old
            );
            let next = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(next);
            assert_eq!(nav.app.view.source_lines[nav.app.cursor], Some(1));
            assert!(nav.app.view.row_for_line(300).is_none());
        }
    }

    #[test]
    fn document_fit_checks_body_width_even_at_the_same_terminal_size() {
        let path = Path::new("fit-body.org");
        let mut app = App::new("* Heading\nbody\n", path, 124, 40);
        let screen = ScreenSize {
            width: 124,
            height: 40,
        };
        assert!(document_fitted(&app, screen));
        // Summoning the tree changes the body allocation at this same size.
        window::CompanionView::ensure_companion(&mut app);
        window::CompanionView::companion_mut(&mut app)
            .unwrap()
            .shown = true;
        assert!(!document_fitted(&app, screen));
        let mut stage = None;
        assert!(fit_document(&mut app, &mut stage, screen));
        assert!(stage.is_some());
    }

    #[test]
    fn an_overlay_or_a_stage_in_flight_starts_no_tree_width_render() {
        let path = Path::new("overlay-tree.org");
        let app = App::new("* Heading\nbody\n", path, 160, 40);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        // A picker over the window, and the previews it shows, start nothing.
        prepare_tree_width(&mut nav, true);
        assert!(matches!(
            nav.app.tree_width,
            document_view::TreeWidthRender::Waiting
        ));
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        prepare_tree_width(&mut nav, false);
        assert!(matches!(
            nav.app.tree_width,
            document_view::TreeWidthRender::Waiting
        ));
        nav.stage_rx = None;
        prepare_tree_width(&mut nav, false);
        assert!(matches!(
            nav.app.tree_width,
            document_view::TreeWidthRender::Settled { _job: Some(_) }
        ));
    }
}
