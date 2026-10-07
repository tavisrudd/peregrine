//! The one preview pipeline behind every picker that previews a buffer in
//! the window: `x f` (project files), `x b` (marked buffers), the `*log*`,
//! `r` (the global mark ring) and `g m` (the marks of the buffer on screen).
//!
//! A picker names a [`Target`] for its selection and sets its behaviour
//! once with [`PreviewOptions`]. The pipeline finds the buffer: the window's
//! own when the target is the buffer on screen, one this preview kept after
//! moving past it, a buried buffer as it was left, or else a load on the
//! one latest-wins worker ([`LatestWorker`]), which cancels a load the
//! selection moved past at its next check. The candidate is readied off
//! screen and published only once its rows on screen are styled
//! (`buffer::StyledRows`), so the previous preview stays whole until then
//! (performance.org, frame invariant 2), bounded by `STYLE_HOLD_LIMIT`. A
//! target in the buffer already previewed moves point in place, and the
//! event loop holds that frame the same way.
//!
//! Publishing is paced to the terminal frame interval (60 a second, 30 at
//! phone width), and only the newest ready candidate is shown. A candidate
//! for a selection the picker moved past may still be shown while input
//! keeps arriving, when the next selection comes, so the preview follows a
//! held key; once input stops, only the landed selection is ever published.
//!
//! Nothing here depends on the buffer's mode: the views answer through the
//! small traits in `buffer.rs`, and only the loader in `navigation.rs`
//! picks a view for a file.

use super::navigation::{IntoOwnedBuffer, OwnedBuffer};
use super::{
    async_open::{Latest, LatestWorker},
    buffer::{PickerRows, STYLE_HOLD_LIMIT},
    file_picker::PickerOrigin,
    navigation::{load_preview, BufferKey, Navigation, PreviewedBuffer},
    FileMark,
};
use crate::document::Projection;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// A picker's preview behaviour, set once per picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreviewOptions {
    /// Draw the current-line highlight on the previewed line: on for
    /// pickers that preview a location in a file, off for one that
    /// previews a file in general.
    pub(super) current_line: bool,
}

impl PreviewOptions {
    /// `x f` previews a file in general.
    pub(super) const FIND_FILE: Self = Self {
        current_line: false,
    };
    /// `x b` previews a buffer at its point.
    pub(super) const BUFFERS: Self = Self { current_line: true };
    /// `r` previews a mark.
    pub(super) const MARKS: Self = Self { current_line: true };
    /// `g m` previews a mark in the buffer on screen.
    pub(super) const FILE_MARKS: Self = Self { current_line: true };
}

/// Where a preview puts point in a buffer it loads.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Landing {
    /// The start of the file; a buried buffer shows as it was left.
    Start,
    /// The end, for a generated buffer that grows at the bottom (`*log*`).
    End,
    /// A saved mark.
    Mark(FileMark),
}

/// What a picker previews: a buffer, where to land in it and, for a
/// generated buffer that is no file on disk (`*log*`), its text, already
/// its mode's projection.
#[derive(Clone)]
pub(super) struct Target {
    pub(super) key: BufferKey,
    pub(super) landing: Landing,
    pub(super) text: Option<Arc<Projection<'static>>>,
}

impl Target {
    fn same(&self, other: &Target) -> bool {
        self.key == other.key && self.landing == other.landing
    }
}

/// A load for the worker.
pub(super) struct Request {
    pub(super) target: Target,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) picker: PickerRows,
}

/// A buffer the worker loaded for `target`.
pub(super) struct Loaded {
    target: Target,
    buffer: OwnedBuffer,
}

/// Where a candidate or a shown preview came from, which decides where it
/// goes when the preview moves on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kept {
    /// Buried: it goes back to the buffer list as it is.
    Buried,
    /// Loaded for the preview: kept a while in case the selection returns.
    Loaded,
}

/// A buffer being readied off screen.
struct Pending {
    target: Target,
    buffer: OwnedBuffer,
    kept: Kept,
    since: Instant,
}

/// The same cancellable loader serves previews that replace the window and
/// auxiliary previews drawn beside a host that stays installed.
fn preview_worker() -> LatestWorker<Request, Loaded> {
    LatestWorker::spawn("Preview", |permit, request: Request| {
        let buffer = load_preview(permit, &request)?.into_owned(&request.target.key);
        Ok(Loaded {
            target: request.target,
            buffer,
        })
    })
}

fn prepare_candidate(
    target: Target,
    buffer: impl IntoOwnedBuffer,
    kept: Kept,
    picker: PickerRows,
) -> Pending {
    let mut buffer = buffer.into_owned(&target.key);
    let view = buffer.view_mut();
    view.set_picker(Some(picker));
    view.restart_highlighting();
    Pending {
        target,
        buffer,
        kept,
        since: Instant::now(),
    }
}

/// A preview allocation whose host remains the selected window provider.
/// Selection and geometry are one request identity: neither an older target
/// nor a result prepared for an old allocation may become visible or accepted.
pub(super) struct AuxiliaryPreview {
    options: PreviewOptions,
    selected: Option<Target>,
    size: (usize, usize),
    worker: Option<LatestWorker<Request, Loaded>>,
    pending: Option<Pending>,
    ready: Option<Pending>,
    error: Option<String>,
}

impl AuxiliaryPreview {
    pub(super) fn new(options: PreviewOptions) -> Self {
        Self {
            options,
            selected: None,
            size: (0, 0),
            worker: None,
            pending: None,
            ready: None,
            error: None,
        }
    }

    fn picker(&self) -> PickerRows {
        PickerRows {
            contents_only: true,
            rows: 0,
            current_line: self.options.current_line,
        }
    }

    pub(super) fn select(&mut self, target: Target, width: usize, height: usize) {
        if self.size == (width, height)
            && self.selected.as_ref().is_some_and(|old| old.same(&target))
            && self.error.is_none()
        {
            return;
        }
        if let Some(worker) = &mut self.worker {
            worker.cancel();
        }
        self.pending = None;
        self.ready = None;
        self.error = None;
        self.size = (width, height);
        self.selected = Some(target.clone());
        let picker = self.picker();
        self.worker
            .get_or_insert_with(preview_worker)
            .request(Request {
                target,
                width,
                height,
                picker,
            });
    }

    pub(super) fn resize(&mut self, width: usize, height: usize) {
        if self.size != (width, height) {
            if let Some(target) = self.selected.clone() {
                self.select(target, width, height);
            } else {
                self.size = (width, height);
            }
        }
    }

    /// Return true when visible content or the current failure changes.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(result) = self.worker.as_mut().and_then(LatestWorker::poll) {
            match result {
                Latest::Current(Ok(loaded))
                    if self
                        .selected
                        .as_ref()
                        .is_some_and(|target| target.same(&loaded.target)) =>
                {
                    self.pending = Some(prepare_candidate(
                        loaded.target,
                        loaded.buffer,
                        Kept::Loaded,
                        self.picker(),
                    ));
                }
                Latest::Current(Err(error)) => {
                    self.error = Some(error);
                    return true;
                }
                Latest::Stale(_) | Latest::Current(Ok(_)) => {}
            }
        }
        if let Some(pending) = &mut self.pending {
            pending.buffer.poll_geometry();
            pending.buffer.poll_background();
            let view = pending.buffer.view_mut();
            if !view.geometry_pending()
                && (view.visible_rows_styled() || pending.since.elapsed() >= STYLE_HOLD_LIMIT)
            {
                self.ready = self.pending.take();
                return true;
            }
        }
        self.ready
            .as_mut()
            .is_some_and(|ready| ready.buffer.poll_geometry() | ready.buffer.poll_background())
    }

    pub(super) fn ready_for(&self, target: &Target) -> bool {
        self.ready
            .as_ref()
            .is_some_and(|ready| ready.target.same(target))
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some() || self.worker.as_ref().is_some_and(LatestWorker::pending)
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn draw_in(
        &mut self,
        canvas: &mut super::canvas::Canvas,
        layout: super::window::FrameLayout,
    ) -> std::io::Result<()> {
        if let Some(ready) = &mut self.ready {
            ready.buffer.draw_in(canvas, layout)?;
        }
        Ok(())
    }

    pub(super) fn frame_layout(&self) -> Option<super::window::FrameLayout> {
        self.ready.as_ref().map(|ready| ready.buffer.frame_layout())
    }

    /// Transfer the sole provider to ordinary navigation, with full-document
    /// completion and companion preparation left to its ordinary install path.
    pub(super) fn accept(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<(BufferKey, OwnedBuffer)> {
        let mut ready = self.ready.take()?;
        self.clear();
        let key = ready.target.key;
        ready.buffer.view_mut().set_picker(None);
        Some((key.clone(), ready.buffer.completed(&key.0, width, height)))
    }

    pub(super) fn clear(&mut self) {
        self.worker = None;
        self.pending = None;
        self.ready = None;
        self.selected = None;
        self.error = None;
    }
}

/// The preview in the window, and the parts of its buffer the window does
/// not hold.
struct Shown {
    target: Target,
    rest: PreviewedBuffer,
    kept: Kept,
}

/// Loaded previews kept after the selection moved on, so returning to one
/// is instant and keeps its highlighting.
const KEPT_LOADS: usize = 4;

pub(super) struct Preview {
    options: PreviewOptions,
    /// The window's buffer when the picker opened.
    origin_key: BufferKey,
    /// What the window showed when the picker opened, while a preview is
    /// in the window instead.
    origin: Option<PickerOrigin>,
    /// Same-buffer mark previews move its existing view, retaining companion state.
    local_origin: Option<super::FileMark>,
    local_target: Option<Target>,
    /// Rows the picker takes below the window.
    rows: usize,
    shown: Option<Shown>,
    /// The selection's buffer, being readied off screen.
    pending: Option<Pending>,
    /// A buffer for a selection the picker moved past, still readying. It
    /// is shown only when the next selection comes, if it is ready by then.
    superseded: Option<Pending>,
    kept: Vec<(Target, OwnedBuffer)>,
    worker: Option<LatestWorker<Request, Loaded>>,
    /// The latest load asked of the worker, until it lands.
    requested: Option<Target>,
    /// The latest target the picker selected.
    selected: Option<Target>,
    /// When a candidate was last published, for the frame pacing.
    published: Option<Instant>,
    /// Enter was pressed while the selection's preview was being readied.
    pub(super) pending_accept: bool,
    /// Why the latest preview failed.
    pub(super) error: Option<String>,
}

impl Preview {
    pub(super) fn new(options: PreviewOptions, origin_key: BufferKey) -> Self {
        Self {
            options,
            origin_key,
            origin: None,
            local_origin: None,
            local_target: None,
            rows: 0,
            shown: None,
            pending: None,
            superseded: None,
            kept: Vec::new(),
            worker: None,
            requested: None,
            selected: None,
            published: None,
            pending_accept: false,
            error: None,
        }
    }

    #[cfg(test)]
    pub(super) fn options(&self) -> PreviewOptions {
        self.options
    }

    /// The picker panel below the window, with this picker's knobs.
    fn picker(&self) -> PickerRows {
        PickerRows {
            contents_only: true,
            rows: self.rows,
            current_line: self.options.current_line,
        }
    }

    /// Leave room below the window for `rows` picker rows.
    pub(super) fn set_picker_rows(&mut self, nav: &mut Navigation, rows: usize) {
        self.rows = rows;
        nav.window_mut().set_picker(Some(PickerRows {
            contents_only: self.shown.is_some(),
            ..self.picker()
        }));
    }

    /// Something is being loaded or readied for the selection.
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some() || self.worker.as_ref().is_some_and(LatestWorker::pending)
    }

    /// The window shows `key`'s preview, or `key` is the window's own
    /// buffer shown as it was.
    pub(super) fn ready_for(&self, key: &BufferKey) -> bool {
        match &self.shown {
            Some(shown) => shown.target.key == *key,
            None => *key == self.origin_key,
        }
    }

    /// The window shows the preview of `target`.
    pub(super) fn shows(&self, target: &Target) -> bool {
        self.local_target
            .as_ref()
            .is_some_and(|shown| shown.same(target))
            || self
                .shown
                .as_ref()
                .is_some_and(|shown| shown.target.same(target))
    }

    fn is_selected(&self, target: &Target) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.same(target))
    }

    /// Preview `target`, the picker's new selection.
    pub(super) fn select(&mut self, target: Target, nav: &mut Navigation) {
        self.error = None;
        if self.is_selected(&target) {
            return;
        }
        self.selected = Some(target.clone());
        if let Some(pending) = self.pending.take() {
            self.supersede(nav, pending);
        }
        if target.key == self.origin_key {
            if let Landing::Mark(mark) = &target.landing {
                self.stop_loading(nav);
                self.show_origin(nav);
                if self.local_origin.is_none() {
                    self.local_origin = Some(nav.location());
                }
                nav.window_mut().set_picker(Some(PickerRows {
                    contents_only: false,
                    ..self.picker()
                }));
                if nav.window_mut().preview_mark(mark) {
                    self.local_target = Some(target);
                    return;
                }
            }
        }
        self.restore_local(nav);
        let picker = self.picker();
        if target.key == self.origin_key && !is_mark(&target) {
            // The window's own buffer, shown as it was.
            self.show_window_buffer(nav);
            return;
        }
        if let Some(shown) = &self.shown {
            if shown.target.key == target.key {
                let landed = match &target.landing {
                    Landing::Mark(mark) => nav.window_mut().land_on_mark(mark),
                    _ => shown.target.landing == target.landing,
                };
                if landed {
                    // In place; the event loop holds the frame until the
                    // rows are styled.
                    self.shown.as_mut().unwrap().target = target;
                    self.stop_loading(nav);
                    return;
                }
            }
        }
        // Input is still arriving: the selection moved past a candidate,
        // which is shown now if it is ready, so the preview follows the run.
        self.follow_run(nav);
        if let Some(index) = self
            .kept
            .iter()
            .position(|(kept, _)| kept.key == target.key)
        {
            let (_, mut buffer) = self.kept.remove(index);
            let landed = match &target.landing {
                Landing::Mark(mark) => buffer.view_mut().land_on_mark(mark),
                _ => true,
            };
            if landed {
                self.cancel_worker();
                self.set_pending(target, buffer, Kept::Loaded);
                return;
            }
        }
        // A generated buffer's fresh text replaces its buried copy, which
        // was made from older data or for another buffer.
        if target.text.is_some() {
            nav.buffers.take(&target.key);
        } else if target.landing == Landing::Start {
            if let Some(buffer) = nav.buffers.take(&target.key) {
                self.cancel_worker();
                self.set_pending(target, buffer, Kept::Buried);
                return;
            }
        }
        let (width, height) = nav.window_mut().fitted();
        self.worker
            .get_or_insert_with(preview_worker)
            .request(Request {
                target: target.clone(),
                width,
                height,
                picker,
            });
        self.requested = Some(target);
    }

    /// Stop every load and show the window's own buffer as it was, keeping
    /// room for the picker below it.
    fn show_window_buffer(&mut self, nav: &mut Navigation) {
        self.stop_loading(nav);
        self.show_origin(nav);
        self.restore_local(nav);
        nav.window_mut().set_picker(Some(PickerRows {
            contents_only: self.shown.is_some(),
            ..self.picker()
        }));
    }

    /// The picker selects nothing (no candidate matches its query): drop
    /// the preview of the last selection and show the window's own buffer,
    /// which is what `restore` puts back.
    pub(super) fn clear(&mut self, nav: &mut Navigation) {
        self.error = None;
        self.selected = None;
        self.pending_accept = false;
        self.show_window_buffer(nav);
    }

    /// Take a loaded preview and ready the selection's candidate; publish it
    /// once its rows are styled and the frame pacing allows. `Some(accept)`
    /// when the window changed, with `accept` when Enter waited for it.
    pub(super) fn poll(&mut self, nav: &mut Navigation) -> Option<bool> {
        let mut changed = false;
        if let Some(result) = self.worker.as_mut().and_then(LatestWorker::poll) {
            match result {
                Latest::Current(Ok(loaded)) => {
                    self.requested = None;
                    self.set_pending(loaded.target, loaded.buffer, Kept::Loaded);
                }
                Latest::Stale(loaded) => {
                    // Finished before its cancel landed: shown only if the
                    // selection moves again while it is ready.
                    let pending = self.pending_for(loaded.target, loaded.buffer, Kept::Loaded);
                    self.supersede(nav, pending);
                }
                Latest::Current(Err(error)) => {
                    self.requested = None;
                    // Selecting it again tries again.
                    let failed = self.selected.take();
                    let what = failed.as_ref().map_or_else(
                        || "<unknown>".to_owned(),
                        |target| crate::paths::display_home_path(&target.key.0),
                    );
                    self.error = Some(format!("Preview failed for {what}: {error}"));
                    self.pending_accept = false;
                    changed = true;
                }
            }
        }
        let size = nav.window_mut().fitted();
        let picker = self.picker();
        let Some(pending) = &mut self.pending else {
            return changed.then_some(false);
        };
        let view = pending.buffer.view_mut();
        if view.fitted() != size {
            view.fit(size.0, size.1);
        }
        view.set_picker(Some(picker));
        let ready = view.visible_rows_styled() || pending.since.elapsed() >= STYLE_HOLD_LIMIT;
        if !ready || !self.frame_allows(nav, size.0) {
            return changed.then_some(false);
        }
        let pending = self.pending.take().unwrap();
        // Nothing older is shown after the selection's own preview.
        if let Some(superseded) = self.superseded.take() {
            self.put_away(nav, superseded.target, superseded.buffer, superseded.kept);
        }
        self.install(nav, pending);
        Some(std::mem::take(&mut self.pending_accept))
    }

    /// How long to wait for input before polling again while waiting: a
    /// load or a candidate being styled is taken within a millisecond of
    /// being ready, so the landed selection is not held back to the next
    /// 16 ms tick after a run stops.
    pub(super) fn poll_interval(&self) -> Duration {
        Duration::from_millis(1)
    }

    /// Whether a candidate may be published now: at most one per frame
    /// interval (`paced_frame_interval`: 30 a second during a fast run), so
    /// a burst of ready results shows only the newest.
    fn frame_allows(&self, nav: &Navigation, width: usize) -> bool {
        self.published.is_none_or(|published| {
            let now = Instant::now();
            now.saturating_duration_since(published)
                >= super::paced_frame_interval(width, &nav.pace, true, now)
        })
    }

    /// Show the superseded candidate if it is ready and the frame pacing
    /// allows; called only when a new selection arrives.
    fn follow_run(&mut self, nav: &mut Navigation) {
        let size = nav.window_mut().fitted();
        if !self.frame_allows(nav, size.0) {
            return;
        }
        let picker = self.picker();
        let Some(superseded) = &mut self.superseded else {
            return;
        };
        let view = superseded.buffer.view_mut();
        if view.fitted() != size {
            view.fit(size.0, size.1);
        }
        view.set_picker(Some(picker));
        if view.visible_rows_styled() {
            let superseded = self.superseded.take().unwrap();
            self.install(nav, superseded);
        } else if superseded.since.elapsed() >= STYLE_HOLD_LIMIT {
            let superseded = self.superseded.take().unwrap();
            self.put_away(nav, superseded.target, superseded.buffer, superseded.kept);
        }
    }

    fn pending_for(&self, target: Target, buffer: impl IntoOwnedBuffer, kept: Kept) -> Pending {
        prepare_candidate(target, buffer, kept, self.picker())
    }

    /// Ready `buffer` for the selection `target` off screen.
    fn set_pending(&mut self, target: Target, buffer: impl IntoOwnedBuffer, kept: Kept) {
        debug_assert!(self.pending.is_none(), "one candidate per selection");
        self.pending = Some(self.pending_for(target, buffer, kept));
    }

    /// Keep `pending`, whose selection the picker moved past, as the one
    /// superseded candidate.
    fn supersede(&mut self, nav: &mut Navigation, pending: Pending) {
        if let Some(older) = self.superseded.replace(pending) {
            self.put_away(nav, older.target, older.buffer, older.kept);
        }
    }

    /// Where a buffer the preview moved past goes.
    fn put_away(&mut self, nav: &mut Navigation, target: Target, buffer: OwnedBuffer, kept: Kept) {
        match kept {
            Kept::Buried => nav.buffers.bury(target.key, buffer),
            Kept::Loaded => {
                self.kept.retain(|(old, _)| old.key != target.key);
                if self.kept.len() == KEPT_LOADS {
                    self.kept.remove(0);
                }
                self.kept.push((target, buffer));
            }
        }
    }

    /// Show `pending` in the window. The window's own buffer moves to the
    /// origin the first time; a preview shown before is put away.
    fn install(&mut self, nav: &mut Navigation, pending: Pending) {
        let provider = nav.admit_provider(pending.buffer);
        let (rest, parts) = PreviewedBuffer::split(pending.target.key.clone(), provider);
        let outgoing = nav.replace_display(parts);
        match self.shown.take() {
            None => self.origin = Some(outgoing),
            Some(shown) => match shown.rest.join(outgoing) {
                Ok((_, buffer)) => self.put_away(nav, shown.target, buffer, shown.kept),
                Err(error) => {
                    drop(error.rest);
                    drop(error.parts);
                    nav.echo("Preview provider mismatch".to_owned());
                }
            },
        }
        self.shown = Some(Shown {
            target: pending.target,
            rest,
            kept: pending.kept,
        });
        self.published = Some(Instant::now());
    }

    /// Restore the same-buffer preview's origin without changing its focus.
    fn restore_local(&mut self, nav: &mut Navigation) {
        if self.shown.is_none() {
            if let Some(origin) = &self.local_origin {
                nav.window_mut().restore_on_mark(origin);
            }
        }
        self.local_target = None;
    }

    /// Put the window's own buffer back on screen; a preview there is put away.
    fn show_origin(&mut self, nav: &mut Navigation) {
        let Some(origin) = self.origin.take() else {
            return;
        };
        let size = nav.window_mut().fitted();
        let outgoing = nav.replace_display(origin);
        if nav.window_mut().fitted() != size {
            nav.window_mut().fit(size.0, size.1);
        }
        if let Some(shown) = self.shown.take() {
            match shown.rest.join(outgoing) {
                Ok((_, buffer)) => self.put_away(nav, shown.target, buffer, shown.kept),
                Err(error) => {
                    drop(error.rest);
                    drop(error.parts);
                    nav.echo("Preview provider mismatch".to_owned());
                }
            }
        }
    }

    fn cancel_worker(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.cancel();
        }
        self.requested = None;
    }

    /// Stop every load and put the candidates being readied away.
    fn stop_loading(&mut self, nav: &mut Navigation) {
        self.cancel_worker();
        for pending in [self.pending.take(), self.superseded.take()]
            .into_iter()
            .flatten()
        {
            self.put_away(nav, pending.target, pending.buffer, pending.kept);
        }
    }

    /// Close without keeping the preview: the window shows what it showed
    /// when the picker opened, and buried buffers go back to the list.
    pub(super) fn restore(&mut self, nav: &mut Navigation) {
        self.stop_loading(nav);
        self.show_origin(nav);
        self.kept.clear();
        self.selected = None;
        self.pending_accept = false;
        nav.window_mut().set_picker(None);
        self.restore_local(nav);
        self.local_origin = None;
    }

    /// Close keeping the preview: the window shows what it showed when the
    /// picker opened, and the previewed buffer comes back for the picker to
    /// show as its choice, with its key. A buffer loaded for the preview
    /// holds only part of a document; its whole text renders in the
    /// background. `None` when the window's own buffer was on screen.
    pub(super) fn accept(&mut self, nav: &mut Navigation) -> Option<(BufferKey, OwnedBuffer)> {
        self.stop_loading(nav);
        let shown = self.shown.take();
        let origin = self.origin.take();
        self.kept.clear();
        self.selected = None;
        self.pending_accept = false;
        let (shown, origin) = match (shown, origin) {
            (Some(shown), Some(origin)) => (shown, origin),
            (_, origin) => {
                if let Some(origin) = origin {
                    nav.replace_display(origin);
                }
                nav.window_mut().set_picker(None);
                self.restore_local(nav);
                self.local_origin = None;
                return None;
            }
        };
        let (width, height) = nav.window_mut().fitted();
        let outgoing = nav.replace_display(origin);
        nav.window_mut().set_picker(None);
        self.restore_local(nav);
        self.local_origin = None;
        let (key, mut buffer) = shown.rest.join(outgoing).ok()?;
        buffer.view_mut().set_picker(None);
        if shown.kept == Kept::Loaded {
            buffer = buffer.completed(&key.0, width, height);
        }
        Some((key, buffer))
    }

    /// Wait, without polling, until the worker has sent the latest load's
    /// result.
    #[cfg(test)]
    pub(super) fn wait_loaded(&self) {
        if let Some(worker) = &self.worker {
            worker.wait_finished();
        }
    }

    /// Poll until nothing is loading or being readied.
    #[cfg(test)]
    pub(super) fn settle(&mut self, nav: &mut Navigation) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.waiting() {
            self.poll(nav);
            assert!(Instant::now() < deadline, "the preview did not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The window resized to `width` by `height`.
    pub(super) fn resize(
        &mut self,
        nav: &mut Navigation,
        width: usize,
        height: usize,
        rows: usize,
    ) {
        self.set_picker_rows(nav, rows);
        nav.window_mut().fit(width, height);
        let visible_target = self
            .shown
            .as_ref()
            .map(|shown| &shown.target)
            .or(self.local_target.as_ref());
        if let Some(Target {
            landing: Landing::Mark(mark),
            ..
        }) = visible_target
        {
            nav.window_mut().land_on_mark(mark);
        }
    }
}

fn is_mark(target: &Target) -> bool {
    matches!(target.landing, Landing::Mark(_))
}

#[cfg(test)]
mod auxiliary_tests {
    use super::*;
    use std::borrow::Cow;

    fn target(name: &str) -> Target {
        Target {
            key: (format!("{name}.org").into(), None),
            landing: Landing::Start,
            text: Some(Arc::new(Projection {
                origins: None,
                text: Cow::Owned(format!("* {name}\nPreview body\n")),
                literals: Default::default(),
            })),
        }
    }

    fn settle(preview: &mut AuxiliaryPreview) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while preview.waiting() {
            preview.poll();
            assert!(
                Instant::now() < deadline,
                "auxiliary preview did not settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(preview.error(), None);
    }

    #[test]
    fn a_finished_old_selection_cannot_publish_or_be_accepted() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let old = target("old-selection");
        let current = target("current-selection");
        preview.select(old.clone(), 80, 20);
        preview.worker.as_ref().unwrap().wait_finished();
        preview.select(current.clone(), 80, 20);
        assert!(preview.accept(80, 20).is_none());
        settle(&mut preview);
        assert!(!preview.ready_for(&old));
        assert!(preview.ready_for(&current));
        let (key, _provider) = preview.accept(80, 20).unwrap();
        assert_eq!(key, current.key);
        assert!(preview.selected.is_none());
        assert!(preview.ready.is_none());
        assert!(preview.worker.is_none());
    }

    #[test]
    fn resize_invalidates_ready_and_inflight_geometry() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("resized-preview");
        preview.select(selected.clone(), 80, 20);
        preview.worker.as_ref().unwrap().wait_finished();
        preview.resize(32, 10);
        assert!(preview.accept(32, 10).is_none());
        settle(&mut preview);
        assert_eq!(
            preview.ready.as_mut().unwrap().buffer.view_mut().fitted(),
            (32, 10)
        );
        preview.resize(100, 24);
        assert!(!preview.ready_for(&selected));
        assert!(preview.frame_layout().is_none());
        settle(&mut preview);
        assert_eq!(
            preview.ready.as_mut().unwrap().buffer.view_mut().fitted(),
            (100, 24)
        );
    }

    #[test]
    fn cancelling_releases_ready_and_completed_worker_candidates() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("cancelled-preview");
        preview.select(selected.clone(), 80, 20);
        preview.worker.as_ref().unwrap().wait_finished();
        preview.clear();
        assert!(!preview.poll());
        assert!(!preview.waiting());
        assert!(preview.worker.is_none());
        assert!(preview.accept(80, 20).is_none());
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        preview.clear();
        assert!(preview.frame_layout().is_none());
        assert!(preview.accept(80, 20).is_none());
    }
}
