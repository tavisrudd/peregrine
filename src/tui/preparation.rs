//! Document projection producers and the staged window preparation slot.
//! Immutable resource/prepared facts are shared; native transfer is prepared on a worker.

use super::*;

mod geometry;
pub(in crate::tui) mod retained;
pub(super) use geometry::{StagePoll, StageSlot};

pub(super) fn spawn_view_update(app: &App) -> StageSlot {
    let document = app
        .buffer
        .prepared_document()
        .section(app.source_byte_base..app.source_byte_base + app.source.len());
    let runtime = app.buffer.runtime().clone();
    let path = app.buffer.path().to_path_buf();
    let width = app.width;
    let height = app.height;
    let render_width = app.frame_layout().rects.body.width;
    let show_drawers = app.show_drawers;
    let tree_shown = app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown);
    let companion_preview = app.companion_preview;
    let folded = app.folded.clone();
    let source_byte_base = app.source_byte_base;
    let source_line_base = app.source_line_base;
    let total_source_lines = app.total_source_lines;
    let title = app.buffer.title().map(str::to_owned);
    let path_label = app.buffer.path_label().to_owned();
    // The worker renders with the buffer's fill column and title, into and
    // from the buffer's retained renders.
    let fit = document_view::RetainedFit {
        renders: app.buffer.renders.clone(),
        fill_column: app.buffer.shared_state().fill_column(),
        title,
    };
    let (tx, rx) = mpsc::channel();
    spawn_named("ov-view-update", move || {
        let mut prepared = App::with_retained_literals(
            document,
            runtime,
            &path,
            (render_width, height),
            (show_drawers, folded),
            fit,
        );
        prepared.width = width;
        prepared.companion_preview = companion_preview || tree_shown;
        // The section's canonical base already bound the render's positions.
        debug_assert_eq!(prepared.source_byte_base, source_byte_base);
        prepared.source_line_base = source_line_base;
        prepared.total_source_lines = total_source_lines;
        prepared.buffer.set_path_label(path_label);
        crate::worker::publish_result(&tx, prepared, crate::wake::result_ready);
    });
    rx.into()
}

/// Render the document on screen again when it was prepared at another
/// terminal size, as a resize does.
pub(super) fn fit_shown_document(nav: &mut Navigation, screen: ScreenSize) {
    if nav.source_view.is_some()
        || ((nav.app.width, nav.app.height) == (screen.width, screen.height)
            && nav.app.rendered_width == nav.app.layout_for_size(screen).rects.body.width)
    {
        return;
    }
    nav.app.record_resize(screen.width, screen.height);
    if nav.app.loading.is_none() && nav.stage_rx.is_none() && !nav.app.adopt_retained_render() {
        nav.stage_rx = Some(spawn_view_update(&nav.app));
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
    if preview.is_none() {
        if let Some(line) = anchor {
            nav.app.select_line_for_stage(line);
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
    let requested = app.layout_for_size(screen).rects.body.width;
    if (app.width, app.height) == (screen.width, screen.height) && app.rendered_width == requested {
        return restyled;
    }
    app.record_resize(screen.width, screen.height);
    // A geometry this buffer rendered before adopts its retained rows at
    // once; otherwise the worker renders, and retains, the new geometry.
    if app.loading.is_none() && stage_rx.is_none() && !app.adopt_retained_render() {
        *stage_rx = Some(spawn_view_update(app));
    }
    true
}
