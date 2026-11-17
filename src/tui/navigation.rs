//! What the window shows, how it returns to what it showed before, and the
//! buffers it has left.
//!
//! Every route that changes the file on screen goes through
//! [`Navigation::switch_buffer`]: following a link or an xref result, `q`
//! through window buffer order, `b` and the mark picker, and the file picker.
//! The buffer being left is buried whole, with its folds, point, scroll
//! position, zoom, drawer visibility and search state, and
//! [`Navigation::reuse`] hands it back exactly as it was left. Only a file
//! that changed on disk after it was left is read again.
//!
//! The window also keeps the buffers it has shown, most recent first, for
//! `[` and `]` ([`Navigation::step_buffer`]). Stepping walks that order
//! without changing it; every other switch puts the buffer it shows first.

pub(in crate::tui) mod reload;
use crate::mode::ModeCapabilities as _;
use crate::target_selection::org_file_search_target;
pub(super) use reload::ReloadGuard;

use super::buffer_store::{
    BufferId, BufferStore, Provider, ProviderIdentity, Provisional, ResourceKey,
};
#[cfg(test)]
use super::file_link_bytes;
use super::keymap::Command;
use super::{
    App, FileLink, FileMark, FoldReturn, GlobalMarkRing, Mark, SourceMark, SourceView, ViewMode,
    async_open::{
        OpenJob, ResumeTarget, SourceJob, SourceReceipt, WorkerJob, WorkerPermit,
        resume_buried_source,
    },
    buffer::{PickerPanel, PreviewView},
    display_home_path, file_location,
    mark_picker::spawn_full_mark_view_with_runtime,
    motion::PointMotion,
    preview::{Landing, Request},
};
use crate::command_name::NameDisplay;
use crate::navigation_target::{InitialTarget, JumpTarget};
pub(in crate::tui) mod buffer_list;
mod kill;
mod readiness;
pub(super) use kill::{KillPrepared, KillVisit};
mod windows;
pub(super) use readiness::VisitUpdate;
#[cfg(test)]
use std::sync::mpsc;

use std::sync::Arc;
use windows::{AttachedWindow, WindowState};

use crate::document::OutlineDocument;
use crate::folds::Folds;
use crate::mode::SessionData;
#[cfg(test)]
use crate::mode::mode_for;
use crate::paths::{DuplicateId, Resolved, resolve_input_path};
use pere_core::mode::MajorMode;
#[cfg(test)]
use std::fs;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Scoped fixtures exercise attached views without cloning a provider lease or
/// introducing UI split commands. The physical provider cannot be moved/dropped
/// while these borrowed windows are alive.
#[cfg(test)]
struct BorrowedDocumentWindow<'a> {
    view: App,
    runtime: super::buffer_store::RuntimeId,
    _provider: std::marker::PhantomData<&'a Navigation>,
}
#[cfg(test)]
impl std::ops::Deref for BorrowedDocumentWindow<'_> {
    type Target = App;
    fn deref(&self) -> &App {
        &self.view
    }
}
#[cfg(test)]
impl std::ops::DerefMut for BorrowedDocumentWindow<'_> {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.view
    }
}

/// A file and revision; one buffer exists per key.
pub(super) type BufferKey = (PathBuf, Option<String>);

/// An Org or Markdown buffer and the state that travels with it.
pub(super) struct DocumentBuffer {
    pub(super) app: App,
    /// The whole document; `None` for the document the session started with.
    pub(super) source: Option<OutlineDocument>,
    /// The background render that completes `app`.
    pub(super) stage_rx: Option<super::preparation::StageSlot>,
    /// `app` holds only the section `--zoom` opened.
    pub(super) partial_zoom: bool,
    pub(super) fold_return: Option<FoldReturn>,
    /// The current theme generation already requested for this window's
    /// background projection. A failed request waits for another generation.
    pub(super) theme_stage_generation: Option<u64>,
}

/// Demand the owning window's full projection once, without changing geometry.
pub(super) fn demand_full_stage(
    app: &mut App,
    slot: &mut Option<super::preparation::StageSlot>,
) -> bool {
    if !app.partial_render || !app.full_stage_demand || slot.is_some() {
        return false;
    }
    *slot = Some(super::preparation::spawn_view_update(app));
    true
}

impl DocumentBuffer {
    pub(super) fn new(app: App, source: OutlineDocument) -> Self {
        Self {
            app,
            source: Some(source),
            stage_rx: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        }
    }

    /// Start the background stage for changed geometry or faces, unless one
    /// is already on its way. A failed theme request waits for a new theme.
    fn stage_reflow(&mut self) {
        let theme = crate::faces::generation();
        let theme_needed =
            self.app.theme_generation != theme && self.theme_stage_generation != Some(theme);
        if (self.app.reflow_pending() || theme_needed)
            && self.app.loading.is_none()
            && self.stage_rx.is_none()
        {
            self.stage_rx = Some(super::preparation::spawn_view_update(&self.app));
            if theme_needed {
                self.theme_stage_generation = Some(theme);
            }
        }
    }

    /// A buffer whose `app` may hold only part of `source`, such as a mark
    /// preview. The whole document renders in the background.
    fn completed_in_background(
        mut app: App,
        source: OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        let stage_rx = complete_partial(&mut app, &source, path, width, height);
        Self {
            app,
            source: Some(source),
            stage_rx,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        }
    }
}

fn holds_part(app: &App, source: &str) -> bool {
    app.partial_render || app.source_byte_base != 0 || app.source.len() != source.len()
}

fn complete_partial(
    app: &mut App,
    source: &OutlineDocument,
    path: &Path,
    width: usize,
    height: usize,
) -> Option<super::preparation::StageSlot> {
    holds_part(app, source).then(|| {
        let loaded = if app.source_byte_base == 0 && !app.partial_render {
            app.source.len()
        } else {
            0
        };
        app.loading = Some((loaded, source.len()));
        spawn_full_mark_view_with_runtime(
            source.clone(),
            path.to_owned(),
            width,
            height,
            app.buffer.runtime().clone(),
        )
    })
}

/// Both views are boxed: they are large and of different sizes, and a
/// buffer switch is a user action, so the indirection costs nothing per
/// frame.
pub(super) enum Buffer {
    Document(Box<DocumentBuffer>),
    Source(Box<SourceView>),
}

pub(super) type OwnedBuffer = Provider<Buffer>;

pub(super) trait IntoOwnedBuffer {
    fn into_owned(self, key: &BufferKey) -> OwnedBuffer;
}
impl IntoOwnedBuffer for Buffer {
    fn into_owned(self, key: &BufferKey) -> OwnedBuffer {
        Provider::provisional(key.clone().into(), self)
    }
}
impl IntoOwnedBuffer for OwnedBuffer {
    fn into_owned(self, _key: &BufferKey) -> OwnedBuffer {
        self
    }
}
impl Provider<Buffer> {
    pub(super) fn completed(self, path: &Path, width: usize, height: usize) -> Self {
        self.map(|buffer| buffer.completed(path, width, height))
    }
}

pub(super) struct Buried {
    key: BufferKey,
    pub(super) buffer: OwnedBuffer,
    /// When this buffer's content was last loaded or validated against disk.
    pub(super) content_validated_at: Option<std::time::Instant>,
}
impl Buried {
    pub(super) fn new(
        key: BufferKey,
        buffer: impl IntoOwnedBuffer,
        content_validated_at: Option<std::time::Instant>,
    ) -> Self {
        Self {
            buffer: buffer.into_owned(&key),
            key,
            content_validated_at,
        }
    }
}

/// Buffers the window has left, least recently left first. The most
/// recently left [`MAX_BURIED`] stay loaded, with source workers parked and
/// their syntax checkpoints retained, but without highlighted rows; an older one is dropped and its file read again when
/// the window returns to it.
#[derive(Default)]
pub(super) struct BufferList {
    buried: Vec<Buried>,
    recovering: Vec<Arc<SourceReceipt>>,
    returns_pending: Arc<std::sync::atomic::AtomicBool>,
}

/// How many left buffers stay loaded.
pub(super) const MAX_BURIED: usize = 16;

pub(in crate::tui) type WindowPreparation = Box<
    dyn FnOnce(
            usize,
            usize,
            super::window::WindowRef,
            FileMark,
            &WorkerPermit,
        ) -> Result<PreparedBuffer, String>
        + Send,
>;

/// A worker-built facade; authority changes publish only at UI installation.
type WindowPublication = Arc<dyn Fn(&mut Buffer) + Send + Sync>;
pub(in crate::tui) struct PreparedBuffer {
    pub(in crate::tui) view: Buffer,
    pub(in crate::tui) publish: Option<WindowPublication>,
}
impl PreparedBuffer {
    fn publish(mut self) -> Buffer {
        if let Some(publish) = self.publish.take() {
            publish(&mut self.view);
        }
        self.view
    }
}

impl Buffer {
    fn capture_return_window(&mut self) -> WindowPreparation {
        self.view_mut().capture_return_window()
    }
    fn cancel_for_retirement(&mut self) {
        self.mode_runtime_owner().retire_runtime();
        match self {
            Self::Document(document) => {
                if let Some(stage) = &document.stage_rx {
                    stage.cancel();
                }
                if let Some(search) = &mut document.app.search_work {
                    search.cancel();
                }
                if let super::document_view::TreeWidthRender::Settled { _job: Some(job) } =
                    &document.app.tree_width
                {
                    job.cancel();
                }
            }
            Self::Source(view) => view.cancel_for_retirement(),
        }
    }
    /// Identity of the resource actually loaded into this provider. A preview's
    /// provisional request/cache key cannot replace this physical identity.
    pub(super) fn resource_key(&self) -> BufferKey {
        match self {
            Self::Document(document) => (
                document.app.buffer.path().to_path_buf(),
                document.app.buffer.resource().revision.clone(),
            ),
            Self::Source(source) => source.mark_key(),
        }
    }

    pub(super) fn configure_registry(&mut self, registry: Arc<super::keymap::registry::Registry>) {
        if let Self::Document(document) = self {
            document.app.configure_registry(registry);
        }
    }

    pub(super) fn configure_source_layout(&mut self, defaults: super::line_wrap::Defaults) {
        match self {
            Self::Document(document) => document.app.configure_source_layout(defaults),
            Self::Source(view) => {
                super::line_wrap::LineWrapOwner::configure_line_wrap(&mut **view, defaults)
            }
        }
    }

    pub(super) fn position_witness(
        &self,
        buffer: super::buffer_store::BufferId,
        layout: super::window::FrameLayout,
    ) -> super::cell_map::Witness {
        match self {
            Self::Document(document) => document.app.position_witness(buffer, layout),
            Self::Source(view) => view.position_witness(buffer, layout),
        }
    }

    pub(super) fn presented_link(
        &self,
        mouse: crossterm::event::MouseEvent,
        layout: super::window::FrameLayout,
        target: super::window::MouseTarget,
    ) -> Option<super::buffer::SelectedLink> {
        self.selected_view().presented_link(mouse, layout, target)
    }
    pub(super) fn mode_runtime_owner(&self) -> &dyn super::buffer::ModeRuntimeOwner {
        match self {
            Self::Document(document) => &document.app.buffer,
            Self::Source(view) => &view.buffer,
        }
    }

    pub(super) fn major_mode(&self) -> &'static MajorMode {
        match self {
            Buffer::Document(document) => document.app.buffer.major_mode(),
            Buffer::Source(view) => view.major_mode(),
        }
    }

    /// Show this view's file under `visit` ([`Navigation::bind_window_visits`]).
    pub(super) fn visit_as(&mut self, visit: &Path) {
        match self {
            Buffer::Document(document) => document.app.visit_as(visit),
            Buffer::Source(view) => view.visit_as(visit),
        }
    }

    pub(super) fn resource_data(&self) -> std::sync::Arc<crate::resource::ResourceData> {
        match self {
            Self::Document(document) => document.app.buffer.resource().clone(),
            Self::Source(view) => view.buffer.resource().clone(),
        }
    }

    /// The view's own layout, as if it were alone in its allocated width.
    pub(super) fn frame_layout(&self) -> super::window::FrameLayout {
        self.view().frame_layout()
    }

    /// Paint the view in `layout`, a parked window's placed allocation.
    pub(super) fn draw_in(
        &mut self,
        canvas: &mut super::canvas::Canvas,
        layout: super::window::FrameLayout,
    ) -> io::Result<()> {
        match self {
            Buffer::Document(document) => document.app.draw_in(canvas, layout),
            Buffer::Source(view) => view.draw_in(canvas, layout, std::time::Instant::now()),
        }
    }

    /// Collect finished background styling for a parked window; true when
    /// its rows changed.
    pub(super) fn poll_background(&mut self, interval: std::time::Duration) -> bool {
        match self {
            Buffer::Document(document) => {
                let entries_changed = if document
                    .app
                    .entries
                    .as_ref()
                    .is_some_and(super::entry_view::EntryWindow::pending)
                {
                    let layout = document.app.frame_layout();
                    document
                        .app
                        .entries
                        .as_mut()
                        .expect("pending entry owner")
                        .poll_fitted(layout, interval)
                } else {
                    false
                };
                let companion_changed = document.app.poll_link_preview(false, interval);
                document.app.poll_code_highlighting() | entries_changed | companion_changed
            }
            Buffer::Source(view) => view.poll(),
        }
    }

    /// Fit a window other than the selected one to its allocation as the
    /// selected window's resize path does: a document keeps its rows until a
    /// background stage lays them out for the new size, and a source view
    /// projects its rows, in the background when the file is large.
    pub(super) fn fit_parked(&mut self, width: usize, height: usize) {
        use super::buffer::Fit;
        match self {
            Buffer::Document(document) => {
                if document.app.fitted() != (width, height) {
                    document.app.record_resize(width, height);
                }
                document.stage_reflow();
            }
            Buffer::Source(view) => {
                if view.fitted() != (width, height) {
                    view.fit(width, height);
                }
            }
        }
    }

    /// Whether the view waits for rows laid out for its allocation, so the
    /// frame keeps its previous screen whole meanwhile.
    pub(super) fn geometry_pending(&self) -> bool {
        match self {
            Buffer::Document(document) => {
                (document.stage_rx.is_some()
                    && (document.app.reflow_pending()
                        || document.app.theme_generation != crate::faces::generation()))
                    || document
                        .app
                        .entries
                        .as_ref()
                        .is_some_and(super::entry_view::EntryWindow::holding_preview_frame)
            }
            Buffer::Source(view) => super::buffer::StyledRows::geometry_pending(&**view),
        }
    }

    /// Collect a finished reflow for a window other than the selected one;
    /// true when its rows changed.
    pub(super) fn poll_geometry(&mut self, interval: std::time::Duration) -> bool {
        use super::preparation::{StageStep, advance_stage, release_failed_stage};
        match self {
            Buffer::Document(document) => {
                demand_full_stage(&mut document.app, &mut document.stage_rx);
                let theme = crate::faces::generation();
                if document.app.theme_generation != theme
                    && document.theme_stage_generation != Some(theme)
                {
                    document.stage_reflow();
                }
                // Auxiliary previews hold the frame while their visible rows
                // are readied. Advance that owner before the frame hold; the
                // ordinary background poll runs only after a frame is drawn.
                let companion_changed = document.app.poll_link_preview(false, interval);
                let preview_changed = document.app.entries.as_mut().is_some_and(|entries| {
                    entries.set_preview_frame_interval(interval);
                    entries.holding_preview_frame() && entries.poll()
                });
                let stage_changed = match advance_stage(&mut document.stage_rx, &mut document.app) {
                    StageStep::Installed { .. } => {
                        if document.app.theme_generation == crate::faces::generation() {
                            document.theme_stage_generation = None;
                        }
                        true
                    }
                    StageStep::Failed => {
                        release_failed_stage(&mut document.app);
                        true
                    }
                    StageStep::Superseded => {
                        document.theme_stage_generation = None;
                        document.stage_reflow();
                        false
                    }
                    StageStep::Pending => false,
                };
                stage_changed | preview_changed | companion_changed
            }
            Buffer::Source(view) => {
                let theme_changed = !view.styled_as_session();
                let restyled = view.restyle();
                theme_changed
                    | restyled
                    | (super::buffer::StyledRows::geometry_pending(&**view) && view.poll())
            }
        }
    }

    /// Whether background styling for the view is still on its way.
    pub(super) fn waiting_background(&self) -> bool {
        self.waiting_background_with_provisional(false)
    }

    /// A preview may retain fully covered provisional source rows.
    pub(super) fn waiting_background_with_provisional(&self, accept_provisional: bool) -> bool {
        match self {
            Buffer::Document(document) => {
                (document.app.partial_render && document.stage_rx.is_some())
                    || document.app.waiting_for_code_highlighting()
                    || document.app.link_preview_waiting()
                    || document
                        .app
                        .entries
                        .as_ref()
                        .is_some_and(super::entry_view::EntryWindow::waiting)
            }
            Buffer::Source(view) => {
                if accept_provisional {
                    view.waiting_with_provisional(true)
                } else {
                    view.waiting()
                }
            }
        }
    }

    /// The generated entry controller, when the loaded provider exposes one.
    pub(super) fn entry_window(&mut self) -> Option<&mut super::entry_view::EntryWindow> {
        match self {
            Buffer::Document(document) => document.app.entries.as_mut(),
            Buffer::Source(_) => None,
        }
    }

    /// The view with its outline companion, for wheel input.
    pub(super) fn companion_view(&mut self) -> &mut dyn super::window::CompanionView {
        self.selected_view_mut()
    }

    /// The view's link hover, for a window other than the selected one.
    pub(super) fn link_hover(&mut self) -> &mut dyn super::buffer::LinkHover {
        self.selected_view_mut()
    }

    /// The hovered link's echoed target, if the view hovers one.
    pub(super) fn link_hover_echo(&self) -> Option<&str> {
        self.selected_view().link_hover_echo()
    }

    fn selected_view(&self) -> &dyn super::buffer::SelectedView {
        match self {
            Self::Document(document) => &document.app,
            Self::Source(view) => &**view,
        }
    }
    /// The view the buffer shows, through the interfaces every view shares.
    fn selected_view_mut(&mut self) -> &mut dyn super::buffer::SelectedView {
        match self {
            Buffer::Document(document) => &mut document.app,
            Buffer::Source(view) => &mut **view,
        }
    }

    pub(super) fn view(&self) -> &dyn PreviewView {
        self.selected_view()
    }

    pub(super) fn view_mut(&mut self) -> &mut dyn PreviewView {
        self.selected_view_mut()
    }

    /// A buffer loaded for a preview, about to be kept: a document view that
    /// holds only part of its text renders the whole in the background.
    pub(super) fn completed(self, path: &Path, width: usize, height: usize) -> Self {
        match self {
            Buffer::Document(document)
                if !document.partial_zoom
                    && document.stage_rx.is_none()
                    && document
                        .source
                        .as_ref()
                        .is_some_and(|source| holds_part(&document.app, source)) =>
            {
                let DocumentBuffer { app, source, .. } = *document;
                Buffer::Document(Box::new(DocumentBuffer::completed_in_background(
                    app,
                    source.expect("checked above"),
                    path,
                    width,
                    height,
                )))
            }
            other => other,
        }
    }

    /// Session snapshots have no filesystem fallback, even without a generator.
    pub(super) fn is_memory_only(&self) -> bool {
        self.resource_data().backing_path.is_none()
            && (self.major_mode().is_special()
                || self.major_mode().generator().is_some()
                || self.major_mode().entries().is_some())
    }

    /// Whether the retained view can stand on its own if the working file is
    /// gone. A partial zoom or unfinished preview still needs its source file.
    fn can_restore_missing(&self, key: &BufferKey) -> bool {
        let resource = self.resource_data();
        let generated = self.is_memory_only();
        if resource.revision != key.1
            || (!generated && resource.backing_path.as_deref() != Some(&key.0))
        {
            return false;
        }
        match self {
            Self::Source(_) => true,
            Self::Document(document) => {
                !document.partial_zoom
                    && document.stage_rx.is_none()
                    && document
                        .source
                        .as_ref()
                        .is_none_or(|source| !holds_part(&document.app, source))
            }
        }
    }
}

impl BufferList {
    pub(super) fn bury(&mut self, key: BufferKey, buffer: impl IntoOwnedBuffer) {
        self.bury_retained(Buried::new(key, buffer, None));
    }

    pub(super) fn bury_retained(&mut self, mut retained: Buried) {
        let buffer = &mut retained.buffer;
        // A buried buffer keeps its view state and source syntax checkpoints.
        // Highlighting stops and rendered rows go; returning reuses the parse.
        if !matches!(buffer, Provider::Returned(_)) {
            buffer.view_mut().pause_highlighting();
        }
        self.buried.retain(|entry| entry.key != retained.key);
        let capacity = MAX_BURIED.saturating_sub(self.recovering.len());
        if capacity == 0 {
            return;
        }
        while self.buried.len() >= capacity {
            self.buried.remove(0);
        }
        self.buried.push(retained);
    }

    /// Extract retained state without probing the filesystem. The existing
    /// preparation worker validates its captured resource before publication.
    pub(super) fn take(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        self.take_retained(key).map(|retained| retained.buffer)
    }

    fn take_retained(&mut self, key: &BufferKey) -> Option<Buried> {
        let index = self.buried.iter().position(|entry| entry.key == *key)?;
        Some(self.buried.remove(index))
    }

    pub(super) fn contains(&self, key: &BufferKey) -> bool {
        self.buried.iter().any(|entry| entry.key == *key)
    }
}

/// How a route leaves the buffer on screen.
#[derive(Clone, Copy)]
pub(super) struct Leave {
    /// `q` returns to the location left.
    history: bool,
    /// The point joins the global mark ring after the buffer's own marks.
    point: bool,
    /// `[` and `]`: the window's buffer order stays as it is.
    step: bool,
    kill: bool,
}

impl Leave {
    /// Links, xref results and the file picker.
    pub(super) const FORWARD: Self = Self {
        history: true,
        point: true,
        step: false,
        kill: false,
    };
    /// Burying along the return history.
    pub(super) const BACK: Self = Self {
        history: false,
        point: false,
        step: false,
        kill: false,
    };
    /// Replace the inert startup shell without recording it in navigation.
    pub(super) const REPLACE: Self = Self {
        history: false,
        point: false,
        step: false,
        kill: true,
    };
    /// `b` and the mark picker: `q` comes back to the file left, but the
    /// point does not join the ring the mark came from.
    pub(super) const TO_MARK: Self = Self {
        history: true,
        point: false,
        step: false,
        kill: false,
    };
    /// `[` and `]`, which step through the window's buffers as Emacs's
    /// `previous-buffer` and `next-buffer` do: no `q` history, no mark.
    pub(super) const STEP: Self = Self {
        history: false,
        point: false,
        step: true,
        kill: false,
    };
}

/// Which way a return travels, and where a failed one puts its location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Return {
    /// Burying along history: the buffer comes back as it was left.
    History,
    /// Kill the buffer being left once its replacement is ready.
    Kill,
    /// `b`: point goes to the mark, which pulses.
    MarkRing,
    /// `[` and `]`: the buffer comes back as it was left.
    Step,
    /// `M-x MODE`: the buffer on screen shows again in another major mode,
    /// in the same place in the history and the buffer order.
    ModeSwitch,
    /// Exchange the standard and fundamental mode providers in place.
    ModeToggle,
    /// Replace the current disk snapshot without changing navigation history.
    Reload,
}

impl Return {
    /// How the return leaves the buffer on screen.
    fn leave(self) -> Leave {
        match self {
            Return::History => Leave::BACK,
            Return::Kill => Leave {
                kill: true,
                ..Leave::STEP
            },
            Return::MarkRing => Leave::TO_MARK,
            Return::Step | Return::ModeSwitch | Return::ModeToggle | Return::Reload => Leave::STEP,
        }
    }
}

pub(super) enum Visit {
    Shown,
    /// The source file is being prepared off the UI thread.
    Pending(PendingVisit),
    /// The location, for [`Navigation::return_failed`], and
    /// why it could not be shown.
    Failed(FileMark, String),
}

pub(super) struct PendingVisit {
    pub(super) origin: Option<Box<super::link_transaction::OriginGuard>>,
    pub(super) saved: FileMark,
    pub(super) route: Return,
    pub(super) job: SourceJob,
    pub(super) reload: Option<Box<ReloadGuard>>,
}

impl PendingVisit {
    /// What the echo area says when the return could not be shown.
    pub(super) fn failure_message(&self, error: &str) -> String {
        match self.route {
            Return::MarkRing if error == MARK_LOST => error.to_owned(),
            Return::MarkRing => format!("Could not reopen mark: {error}"),
            Return::Reload => self.reload.as_deref().map_or_else(
                || format!("Could not reload file: {error}"),
                |guard| guard.failure_message(error),
            ),
            _ => format!("Could not reopen file: {error}"),
        }
    }
}

/// The error of a pending return to a mark its file no longer holds.
const MARK_LOST: &str = "Could not restore mark in file";

pub(super) enum Follow {
    Shown,
    /// The file is opening, or a buried buffer of it is being made ready,
    /// off the UI thread; [`Navigation::finish_open`] shows it.
    Open(OpenJob),
}

/// Where a shared file-link classification should take the frame next.
pub(super) enum LinkDestination {
    PreparedHere {
        prepared: Box<super::link_activation::PreparedHere>,
        origin: BufferKey,
        window: super::window::WindowRef,
        other: bool,
    },
    File {
        link: FileLink,
        origin: BufferKey,
        window: super::window::WindowRef,
        other: bool,
    },
    Directory {
        path: PathBuf,
        origin: BufferKey,
        window: super::window::WindowRef,
    },
    HistoricalDirectory {
        path: PathBuf,
        revision: String,
        origin: BufferKey,
        window: super::window::WindowRef,
    },
}

pub(super) trait IntoSourceProvider {
    fn into_source_provider(self) -> Provider<Box<SourceView>>;
}
impl IntoSourceProvider for SourceView {
    fn into_source_provider(self) -> Provider<Box<SourceView>> {
        let key = self.mark_key();
        Provider::provisional(key.into(), Box::new(self))
    }
}
impl IntoSourceProvider for Provider<Box<SourceView>> {
    fn into_source_provider(self) -> Self {
        self
    }
}

/// What an [`OpenJob`] or a pending visit prepared off the UI thread.
pub(super) enum Opened {
    /// One reload transaction, including independently rebased peer windows.
    Reload(Box<reload::Reloaded>),
    Kill(Box<KillPrepared>),
    RetainedMode(Box<RetainedMode>),
    FreshSource(Box<super::async_open::FreshSource>),
    Resolved(Box<ResolvedResource>),
    /// A source view with highlighted rows and the request's landing-pulse intent.
    Source(Provider<Box<SourceView>>, bool),
    /// A document buffer that already lands on the link or mark, for `key`.
    Document(Box<OpenedDocument>),
    /// A link open that borrowed a retained document and can retry if it dies.
    RetainedDocumentOpen(Box<RetainedDocumentOpen>),
    Generated(Box<GeneratedPrepared>),
    /// The text of the file on screen, for a link that lands in it.
    Text(Box<LinkText>),
    /// The file an `id:` link names, found below the search root.
    Found(Box<FoundId>),
    /// The link could not be followed.
    Failed(Box<LinkFailure>),
    /// A file-link destination classified on a worker before mode dispatch.
    LinkDestination(Box<LinkDestination>),
    LinkResolved(Box<super::link_transaction::Completion>),
}

impl Opened {
    pub(super) fn resolved(link: FileLink, envelope: crate::loading::Envelope) -> Self {
        Self::Resolved(Box::new(ResolvedResource {
            link,
            envelope,
            pulse: true,
        }))
    }

    pub(super) fn source(view: SourceView, pulse: bool) -> Self {
        let key = view.mark_key();
        Self::Source(Provider::provisional(key.into(), Box::new(view)), pulse)
    }
    #[cfg(test)]
    pub(super) fn into_source(self) -> SourceView {
        match self {
            Opened::Source(view, _) => *view.split().1,
            Opened::Reload(reloaded) => reloaded.primary.into_source(),
            _ => panic!("the job opened no source view"),
        }
    }
}

pub(super) struct ResolvedResource {
    pub(super) link: FileLink,
    envelope: crate::loading::Envelope,
    pulse: bool,
}

pub(super) struct RetainedMode {
    runtime: super::buffer_store::RuntimeId,
    resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    usable: bool,
}

pub(super) struct OpenedDocument {
    key: BufferKey,
    buffer: Provider<DocumentBuffer>,
    /// The other files that hold the ID, for an `id:` link.
    duplicate: Option<DuplicateId>,
}

pub(super) struct RetainedDocumentOpen {
    opened: Box<OpenedDocument>,
    link: FileLink,
    id: Option<IdGoal>,
    pulse: bool,
}

enum GeneratedAction {
    Open {
        mark: Option<Mark>,
        leave: Leave,
        at_end: bool,
    },
    Refresh(Box<reload::ReloadGuard>),
}

pub(super) enum GeneratedPrepared {
    Open {
        source: OutlineDocument,
        app: Box<App>,
    },
    Refresh(reload::Reloaded),
}

struct GeneratedState {
    version: u64,
    input: Arc<super::entry_view::Retired<crate::mode::GeneratedRequest>>,
}

struct PendingGenerated {
    input: Arc<super::entry_view::Retired<crate::mode::GeneratedRequest>>,
    request: u64,
    path: PathBuf,
    origin: super::link_transaction::OriginGuard,
    action: GeneratedAction,
}

/// A followed link's file text and where the link lands in it.
pub(super) struct LinkText {
    expected: super::buffer_store::IdentityWitness,
    path: PathBuf,
    contents: OutlineDocument,
    target: Option<InitialTarget>,
    pulse: Option<String>,
}

pub(super) struct FoundId {
    resolved: Resolved,
    id: String,
}

/// A link that failed. The error keeps its type, so the failure is reported
/// like a synchronous one; a buried buffer taken for the job comes back.
pub(super) struct LinkFailure {
    error: io::Error,
    buried: Option<(BufferKey, Provider<Box<DocumentBuffer>>)>,
}

/// What finishing an open leads to.
pub(super) enum Finished {
    /// Shown; the warning of a duplicate Org ID, if any.
    Done(Option<DuplicateId>),
    /// The next stage of the open, which the caller keeps pending.
    Next(OpenJob),
}

/// The Org ID an `id:` link lands on, and the warning for a duplicate of it.
#[derive(Clone)]
struct IdGoal {
    id: String,
    duplicate: Option<DuplicateId>,
}

/// Where a followed document link finds its buffer.
enum DocumentFrom {
    Snapshot(std::sync::Arc<crate::resource::ResourceData>, InitialTarget),
    /// The file on screen: only its text is read.
    Shown(super::buffer_store::IdentityWitness),
    /// A buffer of the file left earlier, taken from the buried list.
    Buried(Provider<Box<DocumentBuffer>>),
    Disk,
    Loaded(crate::loading::Envelope),
}

/// The navigation state of the one window of the one frame.
pub(super) struct DisplayedParts {
    pub(super) identity: ProviderIdentity,
    pub(super) app: App,
    pub(super) source_view: Option<SourceView>,
    pub(super) stage_rx: Option<super::preparation::StageSlot>,
}

/// Detached payloads stay alive until the replacement frame has flushed.
#[derive(Default)]
struct DetachedBuffers {
    providers: Vec<super::entry_view::Retired<OwnedBuffer>>,
    views: Vec<Buffer>,
}
impl DetachedBuffers {
    fn retire_provider(&mut self, mut buffer: OwnedBuffer) {
        buffer.cancel_for_retirement();
        self.providers.push(super::entry_view::Retired::new(buffer));
    }
}
type DeferredDisposal = super::entry_view::Retirement<DetachedBuffers>;

pub(super) struct Navigation {
    pub(super) registry: Arc<super::keymap::registry::Registry>,
    /// Mutations awaiting the frame-owned ordered collectors.
    pub(super) optional_dirty: u32,
    pub(super) opening_witness: Option<super::file_monitor::Opening>,
    /// Provider deadline captured only after admitted collection.
    pub(super) mode_poll_due: Option<std::time::Instant>,
    /// Startup pane identity, used only for explicit client refresh.
    pub(super) tmux_pane: Option<std::ffi::OsString>,
    pub(super) tmux_refresh: super::presenter::TmuxRefresh,
    /// Explicit startup defaults for newly admitted source interpretations.
    pub(super) source_layout: super::line_wrap::Defaults,
    /// Launch-only source admission, before ordinary navigation is enabled.
    pub(super) pending_initial_source: Option<WorkerJob<SourceView>>,
    /// Extra CLI buffers admitted after the first successful presentation.
    pub(super) startup_buffers: Option<StartupBuffers>,
    /// The worker's last word on which unloaded files the buffer list
    /// names are gone.
    unloaded_files: buffer_list::UnloadedFiles,
    /// One opt-in provisional entry preparation; no live window is cached.
    pub(super) entry_prefetch: super::entry_view::speculative::SpeculativeOpen,
    #[cfg(test)]
    pub(super) entry_origin_checks: std::cell::Cell<usize>,
    /// The existing single latest-open slot; parked windows do not own jobs.
    pub(super) pending_source_open: Option<OpenJob>,
    pending_generated: Option<PendingGenerated>,
    next_generated_request: u64,
    pub(super) store: BufferStore,
    pub(super) primary: WindowState,
    /// The window whose state the live fields hold: the selected window.
    selected: super::window::WindowRef,
    // Internally allocated numeric identities; registry storage is unchanged.
    attached_windows: rustc_hash::FxHashMap<super::window::WindowRef, AttachedWindow>,
    pub(super) displayed_identity: Option<ProviderIdentity>,
    /// The document on screen, or an empty placeholder while a source file
    /// is on screen.
    pub(super) app: App,
    pub(super) source_view: Option<SourceView>,
    /// The whole document `app` shows; `None` for the startup document.
    pub(super) switched_source: Option<OutlineDocument>,
    pub(super) stage_rx: Option<super::preparation::StageSlot>,
    /// A command that changes folds, drawers or narrowing, given while the
    /// document was staging ([`Navigation::staging`]); it runs once the
    /// stage lands, and input given after it waits behind it.
    pub(super) stage_wait: Option<Command>,
    /// Original event for a keyed cursor or window command in the wait slot.
    stage_wait_key: Option<crossterm::event::KeyEvent>,
    pub(super) partial_zoom: bool,
    pub(super) fold_return: Option<FoldReturn>,
    pub(super) global_marks: GlobalMarkRing,
    pub(super) buffers: BufferList,
    disposal: DeferredDisposal,
    /// Alternate major-mode providers, with the same bounded worker lifecycle.
    mode_views: BufferList,
    /// The data version each generated buffer (shown or buried) was last
    /// generated at, by path (see [`Generator::version`]).
    generated_at: HashMap<PathBuf, GeneratedState>,
    /// The guarded file writer's state: the write in flight, its pending
    /// landing, a prompt's origin and the commands queued behind them.
    pub(super) survey: super::survey::SurveyState,
    /// The buffer-local minor modes switched by hand, by buffer.
    pub(super) buffer_modes: super::keymap::BufferModeToggles,
    launcher_accepted_root: Option<PathBuf>,
}

impl std::ops::Deref for Navigation {
    type Target = WindowState;
    fn deref(&self) -> &WindowState {
        &self.primary
    }
}
impl std::ops::DerefMut for Navigation {
    fn deref_mut(&mut self) -> &mut WindowState {
        &mut self.primary
    }
}

/// Extra CLI files resolve only after the first usable frame. One loader at a
/// time bounds background CPU and memory; reserved entries keep argument order.
pub(super) struct StartupBuffers {
    planning: Option<WorkerJob<Vec<Result<PathBuf, String>>>>,
    queue: VecDeque<Result<PathBuf, String>>,
    active: Option<(PathBuf, WorkerJob<Buffer>)>,
    opened: Vec<PathBuf>,
    reported_excess: bool,
}

pub(super) enum StartupUpdate {
    Reserved,
    Opened(PathBuf),
    Failed(String),
    Finished(Vec<PathBuf>),
}

impl StartupBuffers {
    pub(super) fn start(files: &[PathBuf], first: &Path) -> Self {
        let files = files.to_vec();
        let first = first.to_owned();
        let planning = WorkerJob::spawn("startup-paths", move |permit| {
            // The first file keeps its launch spelling; aliases of it are
            // still recognised here, off the UI thread.
            let mut seen = HashSet::from([first.canonicalize().unwrap_or(first)]);
            let mut paths = Vec::with_capacity(files.len());
            for file in files {
                permit.check()?;
                let resolved = file
                    .canonicalize()
                    .map_err(|error| {
                        format!(
                            "Could not open {} in background: {error}",
                            display_home_path(&file)
                        )
                    })
                    .and_then(|path| {
                        if path.is_file() {
                            Ok(path)
                        } else {
                            Err(format!(
                                "Could not open {} in background: expected a file",
                                display_home_path(&file)
                            ))
                        }
                    });
                match resolved {
                    Ok(path) if seen.insert(path.clone()) => paths.push(Ok(path)),
                    Ok(_) => {}
                    Err(error) => paths.push(Err(error)),
                }
            }
            Ok(paths)
        });
        Self {
            planning: Some(planning),
            queue: VecDeque::new(),
            active: None,
            opened: Vec::new(),
            reported_excess: false,
        }
    }

    /// Publish offscreen providers without changing focus, history or point.
    pub(super) fn poll(
        &mut self,
        nav: &mut Navigation,
        width: usize,
        height: usize,
    ) -> Option<StartupUpdate> {
        if let Some(planning) = &self.planning {
            let result = planning.poll()?;
            self.planning = None;
            match result {
                Ok(paths) => {
                    let mut rejected = 0;
                    for path in paths {
                        match path {
                            Ok(path) if !nav.reserve_background(&path) => rejected += 1,
                            other => self.queue.push_back(other),
                        }
                    }
                    return Some(if rejected == 0 {
                        StartupUpdate::Reserved
                    } else {
                        self.reported_excess = true;
                        StartupUpdate::Failed(format!(
                            "{rejected} extra file(s) skipped: window buffer limit reached"
                        ))
                    });
                }
                Err(error) => return Some(StartupUpdate::Failed(error)),
            }
        }
        if let Some((path, job)) = &self.active {
            let result = job.poll()?;
            let path = path.clone();
            self.active = None;
            return Some(match result {
                Ok(buffer) => {
                    nav.keep_background(&path, buffer);
                    self.opened.push(path.clone());
                    StartupUpdate::Opened(path)
                }
                Err(error) => {
                    let key = (path.clone(), None);
                    if !nav.buffers.contains(&key) {
                        nav.forget_window_buffer(&key);
                    }
                    StartupUpdate::Failed(format!(
                        "Could not open {} in background: {error}",
                        display_home_path(&path)
                    ))
                }
            });
        }
        while let Some(next) = self.queue.pop_front() {
            let path = match next {
                Ok(path) => path,
                Err(error) => return Some(StartupUpdate::Failed(error)),
            };
            let key = (path.clone(), None);
            // A picker or link may already have opened it, or a kill may
            // have removed its reservation while another file was loading.
            if !nav.window_buffers.contains(&key) {
                continue;
            }
            if nav.shows(&key) || nav.buffers.contains(&key) {
                self.opened.push(path.clone());
                return Some(StartupUpdate::Opened(path));
            }
            let target = super::preview::Target {
                key,
                landing: Landing::Start,
                text: None,
                preparation: None,
                search: None,
            };
            let context = nav.registry.clone();
            self.active = Some((
                path,
                WorkerJob::spawn("startup-buffer", move |permit| {
                    let mut buffer = context.load_buffer(
                        permit,
                        &target,
                        width,
                        height,
                        Some(super::buffer::PickerRows {
                            rows: 0,
                            contents_only: true,
                            current_line: true,
                        }),
                    )?;
                    // Suppress background syntax and outlines until this provider
                    // is actually selected, like any other buried buffer.
                    buffer.view_mut().pause_highlighting();
                    Ok(buffer)
                }),
            ));
            return None;
        }
        let opened = std::mem::take(&mut self.opened);
        // An empty completion suppresses the success echo, leaving the excess
        // notice visible; individual opened events have already been logged.
        Some(StartupUpdate::Finished(if self.reported_excess {
            Vec::new()
        } else {
            opened
        }))
    }
}

/// A width-aware startup message. Names are sanitized at this boundary and
/// counted in terminal cells; the shared echo renderer handles tiny widths.
pub(super) fn startup_notice(paths: &[PathBuf], width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut message = "other files opened in bg".to_owned();
    for path in paths {
        let name = pere_text::sanitize_label_owned(
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        let separator = if message == "other files opened in bg" {
            ": "
        } else {
            ", "
        };
        if message.width() + separator.width() + name.width() > width {
            break;
        }
        message.push_str(separator);
        message.push_str(&name);
    }
    message
}

/// How many buffers `[` and `]` step through; older ones drop out.
const MAX_WINDOW_BUFFERS: usize = 100;

/// A window's buffer order, most recent first, for `[` and `]`.
pub(super) type WindowBuffers = super::visit_ring::VisitRing<FileMark, MAX_WINDOW_BUFFERS>;

impl super::visit_ring::RingEntry for FileMark {
    type Key = BufferKey;
    fn key(&self) -> BufferKey {
        mark_key(self)
    }
    fn is(&self, key: &BufferKey) -> bool {
        marks_key(self, key)
    }
}

#[allow(clippy::too_many_arguments)] // Carries the shared document-open inputs to the worker.
fn prepare_generated_open(
    source: OutlineDocument,
    path: &Path,
    catalog: &Arc<pere_core::mode::Catalog>,
    width: usize,
    height: usize,
    mark: Option<Mark>,
    at_end: bool,
    permit: &WorkerPermit,
) -> Result<GeneratedPrepared, String> {
    permit.check()?;
    #[cfg(test)]
    assert!(crate::worker::WorkerPermit::current().is_some());
    let mut app = App::from_document_in(&source, path, width, height, catalog);
    if !mark.is_some_and(|mark| land_on_mark(&mut app, mark)) && at_end {
        app.set_point_row(app.content_range().1.saturating_sub(1));
        app.keep_point_visible();
    }
    permit.check()?;
    Ok(GeneratedPrepared::Open {
        source,
        app: Box::new(app),
    })
}

fn mark_key(mark: &FileMark) -> BufferKey {
    (mark.path.clone(), mark.revision.clone())
}

fn marks_key(mark: &FileMark, key: &BufferKey) -> bool {
    mark.path == key.0 && mark.revision == key.1
}

/// A worker a test can hold before it starts its work.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldWorker {
    /// The worker that checks a retained document before `q` returns to it.
    DocumentReturn,
    /// The worker that resolves a followed link.
    LinkResolution,
    /// The generated document preparation worker.
    Generated,
}

#[cfg(test)]
thread_local! {
    static HELD_WORKERS: std::cell::RefCell<Vec<(HeldWorker, mpsc::Receiver<()>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Hold the next `worker` spawned on this thread until the returned sender
/// sends or drops, so a test can act while the work waits.
#[cfg(test)]
pub(super) fn hold_next_worker(worker: HeldWorker) -> mpsc::Sender<()> {
    let (release, gate) = mpsc::channel();
    HELD_WORKERS.with_borrow_mut(|held| held.push((worker, gate)));
    release
}

/// The hold armed for a `worker` about to spawn on this thread; the worker
/// waits on it before its work.
#[cfg(test)]
pub(super) fn take_worker_hold(worker: HeldWorker) -> Option<mpsc::Receiver<()>> {
    HELD_WORKERS.with_borrow_mut(|held| {
        let index = held.iter().position(|(kind, _)| *kind == worker)?;
        Some(held.remove(index).1)
    })
}

/// How many locations `q` returns through; older ones drop out.
const MAX_FILE_HISTORY: usize = MAX_WINDOW_BUFFERS;

impl WindowState {
    /// Record `location` as the newest place `q` returns to. Like an Emacs
    /// buffer list, a buffer has one entry, the place it was last left at, so
    /// revisiting a buffer moves its entry to the end; past
    /// [`MAX_FILE_HISTORY`] the oldest entries drop out.
    pub(super) fn remember(&mut self, location: FileMark) {
        let key = mark_key(&location);
        self.file_history.retain(|entry| !marks_key(entry, &key));
        self.file_history.push(location);
        let excess = self.file_history.len().saturating_sub(MAX_FILE_HISTORY);
        self.file_history.drain(..excess);
    }
}

impl Navigation {
    /// The buffer-local minor modes on in the selected window's buffer. A
    /// source view's buffer offers none. Read for every key: no allocation.
    pub(super) fn buffer_minor_modes(&self) -> super::keymap::EnabledModes {
        if self.source_view.is_some() {
            return Default::default();
        }
        self.buffer_modes
            .active(self.selected_id, self.app.buffer.buffer_mode_defaults())
    }

    /// Whether the selected window's buffer offers buffer-local minor mode
    /// `mode`.
    pub(super) fn offers_buffer_mode(&self, mode: super::keymap::Mode) -> bool {
        self.source_view.is_none()
            && self
                .app
                .buffer
                .buffer_mode_defaults()
                .offered
                .contains(mode)
    }

    /// Switch buffer-local minor mode `mode` in the selected window's
    /// buffer: whether it is on now, or `None` when the buffer does not
    /// offer it.
    pub(super) fn toggle_buffer_mode(&mut self, mode: super::keymap::Mode) -> Option<bool> {
        if !self.offers_buffer_mode(mode) {
            return None;
        }
        let on = !self.buffer_minor_modes().contains(mode);
        if let Some(id) = self.selected_id {
            self.buffer_modes.set(id, mode, on);
        }
        Some(on)
    }

    pub(super) fn toggle_selection(&mut self) {
        if self.app.entries.is_none() || self.source_view.is_some() {
            return;
        }
        self.primary.selection_session = if self.primary.selection_session.is_some() {
            None
        } else {
            Some(super::selection::SelectionSession::new(self.selected))
        };
        if let Some(entries) = self.app.entries.as_mut() {
            entries.poll_selection(self.primary.selection_session.as_mut());
        }
    }
    pub(super) fn input_mode(&self) -> Option<super::keymap::Mode> {
        self.selected_view().selected_input_mode()
    }
    #[cfg(test)]
    pub(super) fn new(
        app: App,
        stage_rx: Option<super::preparation::StageSlot>,
        partial_zoom: bool,
        current_path: PathBuf,
    ) -> Self {
        Self::new_initial(
            Arc::new(super::keymap::registry::Registry::default()),
            app,
            stage_rx,
            partial_zoom,
            current_path,
            false,
        )
    }

    pub(super) fn new_initial(
        registry: Arc<super::keymap::registry::Registry>,
        app: App,
        stage_rx: Option<super::preparation::StageSlot>,
        partial_zoom: bool,
        current_path: PathBuf,
        source_pending: bool,
    ) -> Self {
        Self::new_resource(
            registry,
            app,
            stage_rx,
            partial_zoom,
            (current_path, None),
            source_pending,
        )
    }

    pub(super) fn new_resource(
        registry: Arc<super::keymap::registry::Registry>,
        app: App,
        stage_rx: Option<super::preparation::StageSlot>,
        partial_zoom: bool,
        key: BufferKey,
        source_pending: bool,
    ) -> Self {
        let (current_path, current_revision) = key;
        let mut store = BufferStore::default();
        let (selected_id, displayed_identity) = if source_pending {
            (
                None,
                ProviderIdentity::provisional(ResourceKey(
                    current_path.clone(),
                    current_revision.clone(),
                )),
            )
        } else {
            let initial = store
                .register(
                    Provisional {
                        key: ResourceKey(current_path.clone(), current_revision.clone()),
                        payload: (),
                    },
                    app.buffer.major_mode(),
                )
                .expect("empty registry has identity capacity");
            store
                .admit_resource(initial.lease.runtime(), app.buffer.resource().clone())
                .expect("initial resource admission");
            store
                .activate(initial.lease.runtime())
                .expect("initial active interpretation");
            let id = initial.lease.runtime().buffer;
            store
                .set_canonical(id)
                .expect("initial registration is live");
            (Some(id), ProviderIdentity::Registered(initial.lease))
        };
        let mut app = app;
        app.configure_registry(registry.clone());
        let mut nav = Self {
            registry: registry.clone(),
            optional_dirty: super::frame_state::MODE_UPDATE_DIRTY
                | super::frame_state::FILE_SUBSCRIPTION_DIRTY
                | super::frame_state::DISK_CONTEXT_DIRTY,
            opening_witness: None,
            mode_poll_due: None,
            tmux_pane: None,
            tmux_refresh: super::presenter::TmuxRefresh::default(),
            source_layout: super::line_wrap::Defaults::default(),
            pending_initial_source: None,
            startup_buffers: None,
            unloaded_files: Default::default(),
            entry_prefetch: super::entry_view::speculative::SpeculativeOpen::new(false),
            #[cfg(test)]
            entry_origin_checks: std::cell::Cell::new(0),
            pending_source_open: None,
            pending_generated: None,
            next_generated_request: 0,
            store,
            primary: WindowState {
                selected_id,
                current_path,
                current_revision,
                ..WindowState::default()
            },
            selected: super::window::WindowRef::PRIMARY,
            attached_windows: rustc_hash::FxHashMap::default(),
            displayed_identity: Some(displayed_identity),
            app,
            source_view: None,
            switched_source: None,
            stage_rx,
            stage_wait: None,
            stage_wait_key: None,
            partial_zoom,
            fold_return: None,
            global_marks: GlobalMarkRing::default(),
            buffers: BufferList::default(),
            disposal: DeferredDisposal::default(),
            mode_views: BufferList::default(),
            generated_at: HashMap::new(),
            survey: Default::default(),
            buffer_modes: Default::default(),
            launcher_accepted_root: None,
        };
        if nav.selected_id.is_some() {
            nav.attach_window(
                super::window::WindowRef::PRIMARY,
                nav.app.width,
                nav.app.height,
            )
            .expect("initial primary window witness");
        }
        if !nav.shows_transient() && !nav.major_mode().closes_on_departure() {
            let shown = nav.location();
            nav.window_buffers.push_oldest(shown);
        }
        nav
    }

    pub(super) fn install_initial_source(&mut self, view: SourceView) {
        let key = view.mark_key();
        let provider = self.admit_provider(Buffer::Source(Box::new(view)).into_owned(&key));
        self.show(key, provider);
    }

    fn reserve_background(&mut self, path: &Path) -> bool {
        let key = (path.to_owned(), None);
        if self.window_buffers.contains(&key) {
            true
        } else {
            self.window_buffers.push_oldest(FileMark::source(
                path,
                None,
                SourceMark {
                    exact: None,
                    line: 1,
                    column: 1,
                    screen_offset: 0,
                },
            ))
        }
    }

    fn keep_background(&mut self, path: &Path, buffer: Buffer) {
        let key = (path.to_owned(), None);
        if self.window_buffers.contains(&key) && !self.shows(&key) && !self.buffers.contains(&key) {
            let provider = self.admit_provider(buffer.into_owned(&key));
            self.store
                .set_canonical(provider.runtime().unwrap().buffer)
                .expect("background provider is live");
            self.buffers.bury(key, provider);
        }
    }

    /// Whether the document on screen is still being rendered in the
    /// background: its first load, a resize, or a staged fold or drawer
    /// change, whose viewport preview shows meanwhile. Each stage ends,
    /// landing or failing, so a command waiting for it always runs. A
    /// source view does not stage.
    pub(super) fn staging(&self) -> bool {
        self.source_view.is_none() && self.stage_rx.is_some()
    }

    pub(super) fn wait_for_stage(
        &mut self,
        command: Command,
        key: Option<crossterm::event::KeyEvent>,
    ) {
        super::interaction_context::disposition(
            crate::event_trace::InputDispositionKind::Deferred,
            Some("document-stage"),
        );
        debug_assert!(self.stage_wait.is_none());
        self.stage_wait = Some(command);
        self.stage_wait_key = key;
    }

    pub(super) fn take_stage_wait(
        &mut self,
    ) -> Option<(Command, Option<crossterm::event::KeyEvent>)> {
        let key = self.stage_wait_key.take();
        self.stage_wait.take().map(|command| (command, key))
    }

    /// The header line of the view on screen.
    pub(super) fn header(&self) -> &super::header_line::HeaderLine {
        self.source_view
            .as_ref()
            .map_or(&self.app.header, |view| &view.header)
    }

    pub(super) fn header_mut(&mut self) -> &mut super::header_line::HeaderLine {
        match &mut self.source_view {
            Some(view) => &mut view.header,
            None => &mut self.app.header,
        }
    }

    /// Whether this slot still owns the shown generated buffer's refresh.
    pub(super) fn generated_refresh_pending(&self) -> bool {
        self.pending_generated.as_ref().is_some_and(|pending| {
            matches!(pending.action, GeneratedAction::Refresh(_))
                && self.pending_source_open.as_ref().is_some_and(|job| {
                    job.request() == super::async_open::OpenRequest::Generated(pending.request)
                })
        })
    }

    pub(super) fn generated_open_pending(&self, path: &Path) -> bool {
        self.pending_generated.as_ref().is_some_and(|pending| {
            pending.path == path
                && matches!(pending.action, GeneratedAction::Open { .. })
                && self.pending_source_open.as_ref().is_some_and(|job| {
                    job.request() == super::async_open::OpenRequest::Generated(pending.request)
                })
        })
    }

    #[allow(clippy::too_many_arguments)] // Opening and refreshing share the same open job.
    fn start_generated(
        &mut self,
        path: &Path,
        mode: &'static MajorMode,
        input: Arc<super::entry_view::Retired<crate::mode::GeneratedRequest>>,
        action: GeneratedAction,
        refresh: Option<reload::GeneratedRefreshWork>,
        width: usize,
        height: usize,
    ) {
        self.next_generated_request = self.next_generated_request.wrapping_add(1);
        let request = self.next_generated_request;
        let origin = super::link_transaction::OriginGuard::capture(self);
        let path_owned = path.to_owned();
        let catalog = self.registry.modes.clone();
        let landing = match &action {
            GeneratedAction::Open { mark, at_end, .. } => Some((mark.clone(), *at_end)),
            GeneratedAction::Refresh(_) => None,
        };
        #[cfg(test)]
        let gate = take_worker_hold(HeldWorker::Generated);
        let worker_input = input.clone();
        let job = OpenJob::spawn(
            path.display().to_string(),
            "Generated document",
            move |permit| {
                #[cfg(test)]
                {
                    assert!(crate::worker::WorkerPermit::current().is_some());
                    if let Some(gate) = gate {
                        let _ = gate.recv();
                    }
                }
                permit.check()?;
                let source = OutlineDocument::from_generated(mode, worker_input.prepare(permit)?)?;
                permit.check()?;
                let prepared = if let Some(work) = refresh {
                    GeneratedPrepared::Refresh(work.prepare(source, permit)?)
                } else {
                    let (mark, at_end) = landing.expect("open has landing");
                    prepare_generated_open(
                        source,
                        &path_owned,
                        &catalog,
                        width,
                        height,
                        mark,
                        at_end,
                        permit,
                    )?
                };
                Ok(Opened::Generated(Box::new(prepared)))
            },
        )
        .with_request(super::async_open::OpenRequest::Generated(request));
        self.pending_source_open = Some(job);
        self.pending_generated = Some(PendingGenerated {
            input,
            request,
            path: path.to_owned(),
            origin,
            action,
        });
    }

    pub(super) fn generated_recapture_needed(&self) -> bool {
        self.pending_generated.as_ref().is_some_and(|pending| {
            !pending.input.current()
                && self.pending_source_open.as_ref().is_some_and(|job| {
                    job.request() == super::async_open::OpenRequest::Generated(pending.request)
                })
        })
    }

    /// Retry a stale input at collection, retaining the invocation context and frame.
    pub(super) fn recapture_generated(&mut self, session: &SessionData) -> bool {
        if !self.generated_recapture_needed() {
            return false;
        }
        let pending = self.pending_generated.take().unwrap();
        self.pending_source_open = None;
        if !pending.origin.admits(self) {
            return true;
        }
        let mode = self.registry.modes.mode_for(&pending.path);
        let generator = mode.generator().expect("pending generated mode");
        let Some(input) = pending.input.recapture(generator, session) else {
            return true;
        };
        let input = Arc::new(super::entry_view::Retired::new(input));
        if let Some(state) = self.generated_at.get_mut(&pending.path) {
            state.input = input.clone();
        }
        let (action, work) = match pending.action {
            action @ GeneratedAction::Open { .. } => (action, None),
            GeneratedAction::Refresh(_) => {
                let Some((guard, work)) = self.capture_generated_refresh() else {
                    return true;
                };
                (GeneratedAction::Refresh(Box::new(guard)), Some(work))
            }
        };
        self.start_generated(
            &pending.path,
            mode,
            input,
            action,
            work,
            self.app.width,
            self.app.height,
        );
        true
    }

    /// Schedule a changed generated buffer, retaining the complete shown view.
    pub(super) fn refresh_generated(&mut self, session: &SessionData) -> bool {
        if self.source_view.is_some()
            || self.app.buffer.path() != self.current_path
            || !matches!(self.app.mode, ViewMode::Contents)
            || self.app.narrowed_to.is_some()
        {
            return false;
        }
        let Some(generator) = self.major_mode().generator() else {
            return false;
        };
        let version = generator.version(session);
        if self
            .generated_at
            .get(&self.current_path)
            .map(|state| state.version)
            == Some(version)
        {
            if self.generated_refresh_pending() {
                self.pending_source_open = None;
                self.pending_generated = None;
            }
            return false;
        }
        if self.pending_source_open.is_some() {
            return self.generated_refresh_pending() && self.recapture_generated(session);
        }
        let input = match self.generated_at.get(&self.current_path) {
            Some(state) => {
                let Some(input) = state.input.recapture(generator, session) else {
                    return false;
                };
                input
            }
            None => generator.request(session),
        };
        let input = Arc::new(super::entry_view::Retired::new(input));
        let path = self.current_path.clone();
        if let Some(state) = self.generated_at.get_mut(&path) {
            state.input = input.clone();
        }
        let Some((guard, work)) = self.capture_generated_refresh() else {
            return false;
        };
        self.start_generated(
            &path,
            self.major_mode(),
            input,
            GeneratedAction::Refresh(Box::new(guard)),
            Some(work),
            self.app.width,
            self.app.height,
        );
        true
    }

    fn finish_generated(
        &mut self,
        prepared: GeneratedPrepared,
        width: usize,
        height: usize,
    ) -> Option<OpenJob> {
        let pending = self.pending_generated.take()?;
        if !pending.origin.admits(self) || !pending.input.current() {
            drop(super::entry_view::Retired::new(prepared));
            return None;
        }
        match (pending.action, prepared) {
            (
                GeneratedAction::Open {
                    mark,
                    leave,
                    at_end,
                },
                GeneratedPrepared::Open { source, app },
            ) => {
                if (app.width, app.height) != (width, height) {
                    let path = pending.path.clone();
                    let catalog = self.registry.modes.clone();
                    let retry_mark = mark.clone();
                    let job = OpenJob::spawn(
                        path.display().to_string(),
                        "Generated document",
                        move |permit| {
                            Ok(Opened::Generated(Box::new(prepare_generated_open(
                                source, &path, &catalog, width, height, retry_mark, at_end, permit,
                            )?)))
                        },
                    )
                    .with_request(super::async_open::OpenRequest::Generated(pending.request));
                    self.pending_generated = Some(PendingGenerated {
                        action: GeneratedAction::Open {
                            mark,
                            leave,
                            at_end,
                        },
                        ..pending
                    });
                    return Some(job);
                }
                drop(self.buffers.take(&(pending.path.clone(), None)));
                self.note_generated(&pending.path, (**pending.input).clone());
                self.switch_buffer(
                    (pending.path, None),
                    Buffer::Document(Box::new(DocumentBuffer::new(*app, source))),
                    leave,
                );
            }
            (GeneratedAction::Refresh(guard), GeneratedPrepared::Refresh(reloaded)) => {
                if self.finish_generated_refresh(*guard, reloaded) {
                    self.note_generated(&pending.path, (**pending.input).clone());
                }
            }
            _ => {}
        }
        None
    }

    /// Record that the generated buffer at `path` was just made from data
    /// at `version`, so a refresh once it is shown makes it again only when
    /// its data changed after that.
    pub(super) fn note_generated(&mut self, path: &Path, input: crate::mode::GeneratedRequest) {
        self.generated_at.insert(
            path.to_owned(),
            GeneratedState {
                version: input.content_version(),
                input: Arc::new(super::entry_view::Retired::new(input.fresh_budget())),
            },
        );
    }

    /// Whether the buffer on screen is a generated one, such as `*log*`.
    pub(super) fn shows_generated(&self) -> bool {
        self.major_mode().is_generated()
    }

    pub(super) fn card_metadata(&self) -> Option<crate::document::structure::CardMetadata<'_>> {
        self.major_mode()
            .document()?
            .card_metadata(self.app.buffer.prepared_document())
    }

    /// The major mode of the buffer on screen.
    pub(super) fn major_mode(&self) -> &'static MajorMode {
        self.source_view
            .as_ref()
            .map_or(self.app.buffer.major_mode(), |view| view.major_mode())
    }

    /// The selected window's visit: the spelling its buffer is shown by.
    pub(super) fn key(&self) -> BufferKey {
        (self.current_path.clone(), self.current_revision.clone())
    }

    pub(super) fn selected_window_ref(&self) -> super::window::WindowRef {
        self.selected
    }

    pub(super) fn refresh_buffer_state(&mut self) {
        if let Some(view) = self.source_view.as_mut() {
            view.refresh_buffer_state();
        } else {
            self.app.refresh_buffer_state();
        }
    }

    /// The selected provider, without refreshing its buffer state.
    pub(super) fn selected_view(&self) -> &dyn super::buffer::SelectedView {
        match &self.source_view {
            Some(view) => view,
            None => &self.app,
        }
    }

    pub(super) fn selected_view_mut(&mut self) -> &mut dyn super::buffer::SelectedView {
        match &mut self.source_view {
            Some(view) => view,
            None => &mut self.app,
        }
    }

    pub(super) fn window(&self) -> &dyn PreviewView {
        self.selected_view()
    }

    pub(super) fn window_mut(&mut self) -> &mut dyn PreviewView {
        self.refresh_buffer_state();
        self.selected_view_mut()
    }

    /// Put another view on screen for a preview, leaving the file on screen
    /// as it is, and return the view it replaces.
    pub(super) fn replace_display(&mut self, parts: DisplayedParts) -> DisplayedParts {
        self.optional_dirty |= super::frame_state::MODE_UPDATE_DIRTY
            | super::frame_state::FILE_SUBSCRIPTION_DIRTY
            | super::frame_state::DISK_CONTEXT_DIRTY;
        self.mode_poll_due = None;
        let replaced = DisplayedParts {
            identity: self
                .displayed_identity
                .replace(parts.identity)
                .unwrap_or_else(|| ProviderIdentity::provisional(self.key().into())),
            app: std::mem::replace(&mut self.app, parts.app),
            source_view: std::mem::replace(&mut self.source_view, parts.source_view),
            stage_rx: std::mem::replace(&mut self.stage_rx, parts.stage_rx),
        };
        self.name_selected_window();
        replaced
    }

    /// The one writer of each view's spelling: every window's view shows its
    /// file under that window's raw visit (=WindowState::current_path=), the
    /// one owner of the spelling (window plan,
    /// =decision-resource-alias-identity=). The view keeps its per-window path
    /// and label in step; navigation calls this after installing a view, and
    /// the frame calls it before polling previews and painting, so a view
    /// rebuilt from another window's (a reload, an attachment rebind, a view
    /// installed in place) can never paint or preview another spelling.
    /// A view on screen that is not the selected buffer's, such as a picker
    /// preview placed in the window, keeps its own path.
    pub(super) fn bind_window_visits(&mut self) {
        let primary = &self.primary;
        let own = primary.selected_id.is_some()
            && self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                .map(|runtime| runtime.buffer)
                == primary.selected_id;
        if own && primary.current_revision.is_none() {
            match &mut self.source_view {
                Some(view) => view.visit_as(&primary.current_path),
                None => self.app.visit_as(&primary.current_path),
            }
        }
        for window in self.attached_windows.values_mut() {
            window.bind_visit();
        }
    }

    /// A view put on screen in the selected window takes that window's
    /// identity, whatever window it was built or last shown in: the frame
    /// places and routes the selected window by the identity its view names
    /// (C675).
    fn name_selected_window(&mut self) {
        self.app.frame_id = self.selected.frame;
        self.app.window_id = self.selected.window;
        if let Some(view) = &mut self.source_view {
            view.frame_id = self.selected.frame;
            view.window_id = self.selected.window;
        }
    }

    #[cfg(test)]
    pub(super) fn replace_window(
        &mut self,
        app: App,
        source_view: Option<SourceView>,
        stage_rx: Option<super::preparation::StageSlot>,
    ) -> (
        App,
        Option<SourceView>,
        Option<super::preparation::StageSlot>,
    ) {
        let parts = self.replace_display(DisplayedParts {
            identity: ProviderIdentity::provisional(self.key().into()),
            app,
            source_view,
            stage_rx,
        });
        (parts.app, parts.source_view, parts.stage_rx)
    }

    /// Whether the selected window shows `key`: its own visit, or the
    /// spelling its buffer was registered by.
    pub(super) fn shows(&self, key: &BufferKey) -> bool {
        (self.current_path == key.0 && self.current_revision == key.1)
            || self
                .selected_id
                .and_then(|id| self.store.resource_snapshot(id))
                .is_some_and(|selected| selected.0 == key.0 && selected.1 == key.1)
    }

    /// The canonical live buffer `key` names: its registered spelling, or a
    /// window's or buried buffer's visit of an aliased buffer. Borrowed, no I/O.
    pub(super) fn visited_buffer(&mut self, key: &BufferKey) -> Option<BufferId> {
        if let Some(id) = self
            .store
            .canonical(&ResourceKey(key.0.clone(), key.1.clone()))
        {
            return Some(id);
        }
        let id = self.visit_owner(&key.0, key.1.as_deref())?;
        self.store.resource(id).ok()?;
        self.store.is_canonical(id).then_some(id)
    }

    /// [`Self::visited_buffer`] borrowed, without reconciling the registry.
    pub(super) fn visit_owner(&self, path: &Path, revision: Option<&str>) -> Option<BufferId> {
        if let Some(id) = self.store.canonical_snapshot(path, revision) {
            return Some(id);
        }
        let visits = |state: &WindowState| {
            (state.current_path == path && state.current_revision.as_deref() == revision)
                .then_some(state.selected_id)
                .flatten()
        };
        let id = visits(&self.primary)
            .or_else(|| {
                self.buffers
                    .buried
                    .iter()
                    .find(|entry| entry.key.0 == path && entry.key.1.as_deref() == revision)
                    .and_then(|entry| entry.buffer.runtime())
                    .map(|runtime| runtime.buffer)
            })
            .or_else(|| {
                self.attached_windows
                    .values()
                    .find_map(|window| visits(&window.state))
            })?;
        self.store.is_canonical(id).then_some(id)
    }

    /// Whether the selected window shows the buffer `key` names under any
    /// spelling: its own visit, or a spelling another window or buried
    /// entry visits the same buffer by. Borrowed, no I/O.
    pub(super) fn shows_resource(&self, key: &BufferKey) -> bool {
        self.shows(key)
            || self.selected_id.is_some()
                && self.visit_owner(&key.0, key.1.as_deref()) == self.selected_id
    }

    /// The file, revision and point on screen.
    /// Borrow the displayed resource's actual directory or buffer path.
    pub(super) fn telemetry_path(&self) -> &Path {
        self.app
            .entries
            .as_ref()
            .map_or(self.current_path.as_path(), |entries| entries.root())
    }

    pub(super) fn location(&self) -> FileMark {
        let mut saved = file_location(
            &self.app,
            self.source_view.as_ref(),
            &self.current_path,
            self.current_revision.as_deref(),
        );
        if saved.path == self.current_path {
            saved.target = self.location_target();
        }
        saved
    }

    pub(super) fn location_target(&self) -> super::mark_ring::ReturnTarget {
        if self.is_virtual()
            && self.major_mode().generator().is_none()
            && let Some(runtime) = self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
        {
            return super::mark_ring::ReturnTarget::Retained(runtime.buffer);
        }
        super::mark_ring::ReturnTarget::Resource
    }

    pub(super) fn entry_origin_key(
        &self,
        size: super::ScreenSize,
        provider: &'static pere_core::mode::MajorMode,
    ) -> Option<super::entry_view::speculative::Key> {
        #[cfg(test)]
        self.entry_origin_checks
            .set(self.entry_origin_checks.get() + 1);
        if self.pending_initial_source.is_some() {
            return None;
        }
        let runtime = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)?;
        if self.selected_id != Some(runtime.buffer) || !self.store.is_active(runtime) {
            return None;
        }
        Some(super::entry_view::speculative::Key {
            runtime,
            provider,
            window: self.selected_window_ref(),
            size,
            theme: crate::faces::generation(),
        })
    }

    pub(super) fn entry_prefetch_key(
        &self,
        size: super::ScreenSize,
    ) -> Option<super::entry_view::speculative::Key> {
        if self.app.entries.is_some() {
            return None;
        }
        self.entry_origin_key(size, self.registry.modes.launcher())
    }

    pub(super) fn directory_prefetch_key(
        &self,
        size: super::ScreenSize,
    ) -> Option<super::entry_view::speculative::DirectoryRef<'_>> {
        let entries = self.app.entries.as_ref()?;
        let key = self.entry_origin_key(size, self.major_mode())?;
        entries.directory_speculation(key)
    }

    /// Preparation starts only after successful presentation, with one job.
    #[cfg(test)]
    pub(super) fn after_entry_present(&mut self, size: super::ScreenSize) {
        let origin = self
            .app
            .entries
            .as_ref()
            .and_then(|_| self.entry_origin_key(size, self.major_mode()));
        self.after_entry_present_host(size, None, true, origin);
    }

    pub(super) fn after_entry_present_host(
        &mut self,
        size: super::ScreenSize,
        overlay_entries: Option<&mut super::entry_view::EntryWindow>,
        navigation_visible: bool,
        origin: Option<super::entry_view::speculative::Key>,
    ) {
        self.disposal.after_present();
        let directory = if let Some(entries) = overlay_entries.as_deref() {
            origin.and_then(|key| entries.directory_speculation(key))
        } else if navigation_visible {
            self.app
                .entries
                .as_ref()
                .and_then(|entries| origin.and_then(|key| entries.directory_speculation(key)))
        } else {
            None
        };
        let matches = directory
            .as_ref()
            .is_some_and(|key| self.entry_prefetch.directory_matches(key));
        let directory = if matches {
            None
        } else {
            directory.map(|key| key.owned())
        };
        let has_entries =
            overlay_entries.is_some() || (navigation_visible && self.app.entries.is_some());
        let entries = overlay_entries.or({
            if navigation_visible {
                self.app.entries.as_mut()
            } else {
                None
            }
        });
        if let Some(entries) = entries
            && entries.prefetch_preview_after_present()
        {
            self.optional_dirty |= super::frame_state::PREVIEW_READY_DIRTY;
        }
        if has_entries {
            if matches {
                return;
            }
            let Some(key) = directory else {
                self.entry_prefetch.reconcile(None);
                return;
            };
            let work_key = key.clone();
            let registry = self.registry.clone();
            self.entry_prefetch.prepare_directories(key, move |permit| {
                super::entry_view::prepare_speculative_directories(registry, work_key, permit)
            });
            return;
        }
        if !navigation_visible {
            self.entry_prefetch.reconcile(None);
            return;
        }
        if !self.entry_prefetch.enabled() {
            self.entry_prefetch.reconcile(None);
            return;
        }
        let key = self.entry_prefetch_key(size);
        self.entry_prefetch.reconcile(key);
        let Some(key) = key else { return };
        if !self.entry_prefetch.should_prepare(key) {
            return;
        }
        let file_location = self.location().path;
        let navigation = self.filesystem_navigation_context();
        let registry = self.registry.clone();
        self.entry_prefetch.prepare(key, move |permit| {
            super::entry_view::prepare_speculative_project(
                registry,
                &file_location,
                navigation.as_deref(),
                size,
                permit,
            )
        });
    }

    /// The whole text of the document on screen.
    pub(super) fn document<'a>(&'a self, startup: &'a OutlineDocument) -> &'a OutlineDocument {
        self.switched_source.as_ref().unwrap_or(startup)
    }

    /// Generated and transient buffers, such as `*log*` and the directory
    /// launcher, have no file.
    pub(super) fn is_virtual(&self) -> bool {
        self.shows_generated()
            || self.major_mode().is_special()
            || self.shows_transient()
            || self.major_mode().entries().is_some()
    }

    /// Whether the buffer on screen is a transient one, such as the
    /// directory launcher, which `[` and `]` skip: it cannot be made again.
    /// It is dropped when left and never returned to; a generated buffer
    /// such as `*log*` is buried and kept in the history like a file, so
    /// `q` from a file opened by its link goes back to it.
    pub(super) fn shows_transient(&self) -> bool {
        // Reuse the installed interpretation when the origin is displayed.
        // A picker preview keeps the selected window's origin runtime parked.
        if self.runtime.is_some_and(|runtime| {
            self.displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                == Some(runtime)
        }) {
            self.major_mode().is_transient()
        } else {
            self.registry
                .modes
                .mode_for(&self.current_path)
                .is_transient()
        }
    }

    pub(super) fn permits_split(&self) -> bool {
        !self.shows_transient()
            && !self
                .app
                .entries
                .as_ref()
                .is_some_and(super::entry_view::EntryWindow::launcher_invocation)
    }

    /// Move the marks of the buffer on screen to the global ring, and with
    /// `point` its point too, unless a mark is already there.
    pub(super) fn has_attached_current(&self) -> bool {
        self.attached_windows
            .values()
            .any(|window| window.state.selected_id == self.selected_id)
    }

    fn leave_marks(&mut self, point: bool) {
        if self.is_virtual() {
            return;
        }
        let preserve = self.has_attached_current();
        if let Some(view) = &mut self.source_view {
            let point = point && !view.has_mark_at_point();
            self.global_marks.leave_source_with(view, point, preserve);
        } else {
            let marks = self.app.buffer.marks();
            let current = self
                .app
                .current_mark()
                .filter(|current| point && !marks.any(|mark| mark.same_location(current)));
            self.global_marks.leave_file(
                &self.primary.current_path,
                self.primary.current_revision.as_deref(),
                if preserve {
                    self.app.buffer.marks().snapshot()
                } else {
                    self.app.buffer.marks().take()
                },
                current,
            );
        }
    }

    /// Take the buffer on screen out of the window, leaving an empty
    /// placeholder document. A transient buffer is dropped.
    ///
    /// The buried buffer carries its narrowing, `--zoom` section and source
    /// zoom, although the user decision puts zoom with the window. With one
    /// window the two are the same; when windows land, zoom moves to each
    /// window's history of the buffers it showed (see the migration
    /// sequence in the window and position plan).
    fn take_shown(&mut self) -> Option<(BufferKey, OwnedBuffer)> {
        self.take_shown_with_runtime(false)
    }
    fn take_shown_with_runtime(
        &mut self,
        preserve_runtime: bool,
    ) -> Option<(BufferKey, OwnedBuffer)> {
        let key = self.key();
        let has_peers = self
            .attached_windows
            .values()
            .any(|window| window.state.selected_id == self.selected_id);
        if !preserve_runtime && !has_peers {
            self.mode_runtime_owner().suspend_runtime();
        }
        let transient = self.shows_transient();
        let placeholder = App::placeholder(
            &self.current_path,
            self.app.width,
            self.app.height,
            &self.registry.modes,
        );
        let mut app = std::mem::replace(&mut self.app, placeholder);
        let source = self.switched_source.take();
        let stage_rx = self.stage_rx.take();
        let partial_zoom = std::mem::take(&mut self.partial_zoom);
        let fold_return = self.fold_return.take();
        // A buried buffer keeps no message: it reported an action on the
        // screen being left, so it must not greet the next visit.
        let buffer = if let Some(mut view) = self.source_view.take() {
            view.set_external_picker_rows(None);
            view.clear_echo_message();
            Buffer::Source(Box::new(view))
        } else {
            app.picker_rows = None;
            app.echo_message = None;
            Buffer::Document(Box::new(DocumentBuffer {
                theme_stage_generation: (stage_rx.is_some()
                    && app.theme_generation != crate::faces::generation())
                .then_some(crate::faces::generation()),
                app,
                source,
                stage_rx,
                partial_zoom,
                fold_return,
            }))
        };
        let identity = self
            .displayed_identity
            .take()
            .unwrap_or_else(|| ProviderIdentity::provisional(key.clone().into()));
        let buffer = Provider::join(identity, buffer);
        (!transient).then_some((key, buffer))
    }

    pub(super) fn admit_provider(&mut self, provider: OwnedBuffer) -> OwnedBuffer {
        let admitted = match provider {
            Provider::Returned(_) => panic!("worker results require installation before return"),
            Provider::Provisional(mut provisional) => {
                provisional
                    .payload
                    .configure_registry(self.registry.clone());
                provisional
                    .payload
                    .configure_source_layout(self.source_layout);
                let mode = provisional.payload.major_mode();
                Provider::Registered(
                    self.store
                        .register(provisional, mode)
                        .expect("buffer identity capacity"),
                )
            }
            Provider::Registered(provider) => {
                let mode = self
                    .store
                    .with_registered(&provider, Buffer::major_mode)
                    .expect("only UI providers may be admitted");
                assert_eq!(
                    self.store.interpretation(provider.lease.runtime()),
                    Ok(mode),
                    "registered interpretation matches its payload"
                );
                Provider::Registered(provider)
            }
        };
        let runtime = admitted.runtime().expect("admitted runtime");
        self.store
            .admit_resource(runtime, admitted.resource_data())
            .expect("UI resource admission");
        admitted
    }

    /// Put `buffer` on screen as the file `key`.
    fn show(&mut self, key: BufferKey, buffer: impl IntoOwnedBuffer) {
        let buffer = buffer.into_owned(&key);
        let buffer = match buffer {
            Provider::Returned(returned) => {
                self.store
                    .validate_return(&returned)
                    .expect("returned runtime remains live");
                Provider::Returned(returned)
            }
            other => self.admit_provider(other),
        };
        let (identity, payload) = buffer.split();
        if payload.major_mode().entries().is_none() {
            self.primary.selection_session = None;
        }
        let id = identity.runtime().map(|runtime| runtime.buffer);
        if let Some(id) = id {
            let registered = self
                .store
                .resource(id)
                .map(|registered| registered.0 == key.0 && registered.1 == key.1)
                == Ok(true);
            assert!(
                registered
                    || self
                        .store
                        .has_identity(id, payload.resource_data().identity.as_ref()),
                "installed resource matches its registered identity or spelling"
            );
        }
        let placeholder = matches!(payload, Buffer::Source(_)).then(|| {
            App::placeholder(
                &key.0,
                self.app.width,
                self.app.height,
                &self.registry.modes,
            )
        });
        match payload {
            Buffer::Document(document) => {
                self.app = document.app;
                self.switched_source = document.source;
                self.stage_rx = document.stage_rx;
                self.partial_zoom = document.partial_zoom;
                self.fold_return = document.fold_return;
                self.source_view = None;
            }
            Buffer::Source(view) => {
                self.app = placeholder.expect("source placeholder prepared before installation");
                self.switched_source = None;
                self.stage_rx = None;
                self.partial_zoom = false;
                self.fold_return = None;
                self.source_view = Some(*view);
            }
        }
        (self.current_path, self.current_revision) = key;
        self.name_selected_window();
        self.mode_runtime_owner().resume_runtime();
        self.displayed_identity = Some(identity);
        self.optional_dirty |= super::frame_state::MODE_UPDATE_DIRTY
            | super::frame_state::FILE_SUBSCRIPTION_DIRTY
            | super::frame_state::DISK_CONTEXT_DIRTY;
        self.mode_poll_due = None;
        if let Some(ProviderIdentity::Returned(_)) = &self.displayed_identity {
            let ProviderIdentity::Returned(lease) = self.displayed_identity.take().unwrap() else {
                unreachable!()
            };
            self.store
                .commit_return(&lease)
                .expect("installed runtime remains checked out");
            self.displayed_identity = Some(ProviderIdentity::Registered(lease));
        }
        if let Some(runtime) = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
        {
            let resource = self.source_view.as_ref().map_or_else(
                || self.app.buffer.resource().clone(),
                |view| view.buffer.resource().clone(),
            );
            self.store
                .admit_resource(runtime, resource)
                .expect("installed UI resource admission");
            self.store
                .activate(runtime)
                .expect("installed active interpretation");
        }
        self.selected_id = id;
        super::interaction_context::destination(
            crate::event_trace::current(),
            self.telemetry_path(),
        );
        if let Some(id) = id {
            self.store
                .set_canonical(id)
                .expect("installed provider is live");
        }
        if let Some(view) = &mut self.source_view {
            view.set_external_picker_rows(None);
        } else {
            self.app
                .set_revision(self.primary.current_revision.as_deref());
            self.app.picker_rows = None;
        }
        if let Some(view) = &mut self.source_view {
            view.commit_worker_view();
            view.resume_highlighting();
        } else if !self.partial_zoom
            && self.stage_rx.is_none()
            && let Some(source) = self.switched_source.as_ref()
        {
            let (width, height) = (self.app.width, self.app.height);
            self.stage_rx = complete_partial(
                &mut self.app,
                source,
                &self.primary.current_path,
                width,
                height,
            );
            if self.stage_rx.is_some() {
                self.fold_return = None;
            }
        }
        self.rebind_attached_windows();
        self.bind_window_visits();
    }

    /// `M-x MODE`: show the buffer on screen again in `mode`, as Emacs's
    /// mode commands do, keeping point on its source line. A mode with a
    /// document shows the file's text as that document at once; any other
    /// shows it in the source view once its rows are highlighted, as a
    /// pending visit. The buffer's marks move to the global ring. A special
    /// buffer, whose text the session makes, keeps its mode.
    pub(super) fn set_major_mode(
        &mut self,
        mode: &'static MajorMode,
        width: usize,
        height: usize,
    ) -> Visit {
        let key = self.key();
        self.mode_views.buried.retain(|entry| entry.key != key);
        self.prepare_major_mode(mode, width, height, Return::ModeSwitch)
    }

    /// Toggle the current buffer between fundamental and its loader-selected mode.
    pub(super) fn toggle_fundamental_mode(&mut self, width: usize, height: usize) -> Visit {
        let resource = self.resource_snapshot().map(|(resource, _)| resource);
        let mode = match crate::mode::toggled_mode_for_resource(
            &self.registry.modes,
            self.major_mode(),
            &self.current_path,
            resource.as_deref(),
        ) {
            Ok(mode) => mode,
            Err(error) => {
                self.echo(format!("Could not restore the buffer mode: {error}"));
                return Visit::Shown;
            }
        };
        if self.major_mode() == mode {
            return Visit::Shown;
        }
        let key = self.key();
        if let Some(mut next) = self.mode_views.take(&key)
            && next.major_mode() == mode
            && next.runtime().is_some_and(|runtime| {
                self.store.validate(runtime) == Ok(super::buffer_store::Availability::Ui)
                    && self.store.resource_applicable(runtime)
            })
        {
            let saved = self.location();
            let resource = next.payload().resource_data();
            if resource.authority.is_none()
                && resource.backing_path.is_some()
                && resource.revision.is_none()
            {
                let runtime = next.runtime().unwrap();
                let allow_missing = next.payload().can_restore_missing(&key);
                let origin = super::link_transaction::OriginGuard::capture(self);
                self.mode_views.bury(key.clone(), next);
                let job = WorkerJob::spawn_waking("Validate retained mode", move |permit| {
                    let usable = resource.retained_file_is_usable(
                        &key.0,
                        key.1.as_deref(),
                        allow_missing,
                        permit,
                    );
                    permit.check()?;
                    Ok(Opened::RetainedMode(Box::new(RetainedMode {
                        runtime,
                        resource,
                        mode,
                        usable,
                    })))
                });
                return Visit::Pending(PendingVisit {
                    origin: Some(Box::new(origin)),
                    saved,
                    route: Return::ModeToggle,
                    reload: None,
                    job: job.into(),
                });
            }
            let view = next.view_mut();
            view.fit(width, height);
            view.restore_on_mark(&saved);
            self.exchange_mode(next);
            return Visit::Shown;
        }
        self.prepare_major_mode(mode, width, height, Return::ModeToggle)
    }

    pub(super) fn finish_retained_mode(
        &mut self,
        checked: RetainedMode,
        saved: FileMark,
        width: usize,
        height: usize,
    ) -> Visit {
        let key = self.key();
        let same = self.mode_views.buried.iter().any(|entry| {
            entry.key == key
                && entry.buffer.runtime() == Some(checked.runtime)
                && Arc::ptr_eq(&entry.buffer.payload().resource_data(), &checked.resource)
        });
        if checked.usable
            && same
            && self.store.validate(checked.runtime) == Ok(super::buffer_store::Availability::Ui)
            && self.store.resource_applicable(checked.runtime)
        {
            let mut next = self
                .mode_views
                .take(&key)
                .expect("validated retained mode remains owned");
            next.view_mut().fit(width, height);
            next.view_mut().restore_on_mark(&saved);
            self.exchange_mode(next);
            return Visit::Shown;
        }
        self.prepare_major_mode(checked.mode, width, height, Return::ModeToggle)
    }

    fn mode_provider(&mut self, next: OwnedBuffer) -> OwnedBuffer {
        let admitted = match next {
            Provider::Provisional(provisional) => {
                let mode = provisional.payload.major_mode();
                match self.selected_id {
                    Some(id) => Provider::Registered(
                        self.store
                            .add_interpretation(id, provisional.payload, mode)
                            .expect("selected runtime remains live during mode admission"),
                    ),
                    None => self.admit_provider(Provider::Provisional(provisional)),
                }
            }
            other => other,
        };
        let runtime = admitted.runtime().expect("mode runtime");
        self.store
            .admit_resource(runtime, admitted.resource_data())
            .expect("mode resource admission");
        admitted
    }

    fn exchange_mode(&mut self, next: impl IntoOwnedBuffer) {
        self.mode_runtime_owner().retire_runtime();
        let key = self.key();
        let next = self.mode_provider(next.into_owned(&key));
        if let Some((old_key, previous)) = self.take_shown() {
            self.mode_views.bury(old_key, previous);
        }
        self.show(key, next);
    }

    /// A copied immutable resource snapshot; the loader validates it on its worker.
    #[cfg(test)]
    fn document_window(
        &self,
        window: super::window::WindowId,
        width: usize,
        height: usize,
        range: Option<std::ops::Range<usize>>,
    ) -> Result<BorrowedDocumentWindow<'_>, super::buffer_store::IdentityError> {
        let runtime = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            .ok_or(super::buffer_store::IdentityError::InvalidRuntime)?;
        if self.source_view.is_some() || !self.store.is_active(runtime) {
            return Err(super::buffer_store::IdentityError::Unavailable);
        }
        let mut view = self.app.attached_view(width, height, range);
        view.window_id = window;
        view.reflow(width, height);
        Ok(BorrowedDocumentWindow {
            view,
            runtime,
            _provider: std::marker::PhantomData,
        })
    }

    /// The provider actually painted by the window, including picker previews.
    /// A preview can differ from selected_id while its origin is retained.
    pub(super) fn visible_file_resource(
        &self,
    ) -> Option<std::sync::Arc<crate::resource::ResourceData>> {
        let resource = self.source_view.as_ref().map_or_else(
            || self.app.buffer.prepared_document().resource().clone(),
            |view| view.resource().clone(),
        );
        file_resource_for_mode(resource, self.major_mode())
    }

    /// The file resource actually displayed by a parked frame window.
    pub(super) fn visible_parked_file_resource(
        &self,
        reference: super::window::WindowRef,
    ) -> Option<std::sync::Arc<crate::resource::ResourceData>> {
        let view = self.parked_view(reference)?;
        file_resource_for_mode(view.resource_data(), view.major_mode())
    }

    /// Borrow navigation policy from the accepted selected resource, never a
    /// candidate preview. Resolution performs no filesystem or provider reads.
    pub(super) fn filesystem_navigation_context(
        &self,
    ) -> Option<Arc<crate::resource::NavigationContext>> {
        self.resource_snapshot()?.0.navigation.clone()
    }

    pub(super) fn resource_snapshot(
        &self,
    ) -> Option<(
        std::sync::Arc<crate::resource::ResourceData>,
        Option<SystemTime>,
    )> {
        let displayed = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)?;
        if Some(displayed.buffer) != self.selected_id || !self.store.is_active(displayed) {
            return None;
        }
        let resource = self.store.resource_data(displayed.buffer)?;
        let modified = resource.modified;
        Some((resource, modified))
    }

    pub(super) fn checked_fresh_source(
        &self,
        prepared: super::async_open::FreshSource,
    ) -> Result<Provider<Box<SourceView>>, String> {
        if !self.resume_runtime_applicable(prepared.runtime, prepared.active)
            || !prepared
                .runtime
                .and_then(|runtime| self.store.resource_data(runtime.buffer))
                .is_some_and(|resource| Arc::ptr_eq(&resource, &prepared.resource))
        {
            return Err("Retained source changed while preparing its replacement".to_owned());
        }
        let view = prepared.view.into_inner();
        Ok(Provider::provisional(view.mark_key().into(), view))
    }

    fn prepare_major_mode(
        &mut self,
        mode: &'static MajorMode,
        width: usize,
        height: usize,
        route: Return,
    ) -> Visit {
        let mut saved = self.location();
        // A mode replacement interprets the host resource, not an included
        // member or an unmapped generated row. Preserve only a physical host
        // anchor; otherwise start conservatively at the beginning of the host.
        if self.source_view.is_none()
            && self
                .app
                .source_origin(self.app.cursor)
                .is_none_or(|origin| origin.source.path != self.current_path)
        {
            saved.path = self.current_path.clone();
            saved.revision = self.current_revision.clone();
            saved.mark = Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: 1,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            };
        }
        if self.major_mode().is_special() {
            let name = self.major_mode().name.render(NameDisplay::Qualified);
            return Visit::Failed(saved, format!("A {name} buffer keeps its mode"));
        }
        let link = FileLink {
            path: saved.path.clone(),
            revision: saved.revision.clone(),
            line: None,
            search: None,
            column: None,
        };
        let origin = Some(Box::new(super::link_transaction::OriginGuard::capture(
            self,
        )));
        if mode.document().is_none() {
            let resource = self.resource_snapshot();
            let job = self.registry.prepared_source(
                link,
                mode,
                saved.source_mark(),
                width,
                height,
                None,
                resource,
            );
            return Visit::Pending(PendingVisit {
                origin,
                saved,
                route,
                job: job.into(),
                reload: None,
            });
        }
        let captured = self.resource_snapshot();
        let key = self.key();
        let landing = saved.clone();
        let context = self.registry.clone();
        let job = WorkerJob::spawn_waking("Prepare major mode", move |permit| {
            permit.check()?;
            let resource = context.resource_for_mode_worker(permit, &link, captured)?;
            let prepared = OutlineDocument::prepare_resource(
                mode,
                resource,
                &link.path,
                crate::document::Escapes::Dropped,
                &context.modes,
            )?;
            permit.check()?;
            let mut app = App::from_prepared(&prepared, &link.path, width, height);
            let contents = prepared.document;
            // The saved position belongs to the other mode's snapshot.
            let landing = FileMark {
                target: crate::tui::mark_ring::ReturnTarget::Resource,
                mark: super::document_view::reload::rebase_saved_mark(
                    landing.mark.clone(),
                    &landing.path,
                    &contents,
                    permit,
                )?,
                ..landing
            };
            if route == Return::ModeToggle {
                super::buffer::LandOnMark::restore_on_mark(&mut app, &landing);
            } else {
                super::buffer::LandOnMark::land_on_mark(&mut app, &landing);
            }
            Ok(Opened::Document(Box::new(OpenedDocument {
                key: key.clone(),
                buffer: Provider::provisional(key.into(), DocumentBuffer::new(app, contents)),
                duplicate: None,
            })))
        });
        Visit::Pending(PendingVisit {
            origin,
            saved,
            route,
            job: job.into(),
            reload: None,
        })
    }

    /// Put `next` on screen in place of the buffer shown, as the same file:
    /// the buffer shown is dropped, not buried, and the history and buffer
    /// order stay as they are. Its marks move to the global ring.
    fn replace_shown(&mut self, next: impl IntoOwnedBuffer) {
        self.mode_runtime_owner().retire_runtime();
        let key = self.key();
        let next = self.mode_provider(next.into_owned(&key));
        self.leave_marks(false);
        drop(self.take_shown());
        self.show(key, next);
    }

    fn bury_returned(&mut self, key: BufferKey, provider: OwnedBuffer, publish: bool) {
        if !self.installable(&provider) {
            return;
        }
        let returned = matches!(provider, Provider::Returned(_));
        let runtime = provider.runtime();
        self.buffers.bury(key, provider);
        if returned
            && let Some(entry) = self
                .buffers
                .buried
                .iter_mut()
                .find(|entry| entry.buffer.runtime() == runtime)
        {
            if let Provider::Returned(returned) = &entry.buffer {
                self.store
                    .commit_return(returned.lease())
                    .expect("retained runtime remains checked out");
            }
            let index = self
                .buffers
                .buried
                .iter()
                .position(|entry| entry.buffer.runtime() == runtime)
                .unwrap();
            let mut entry = self.buffers.buried.remove(index);
            entry.buffer = entry.buffer.returned_to_ui();
            if let Buffer::Source(view) = &mut *entry.buffer
                && publish
            {
                view.commit_worker_view();
            }
            entry.buffer.view_mut().pause_highlighting();
            self.buffers.buried.insert(index, entry);
        }
    }

    fn installable<T>(&mut self, provider: &Provider<T>) -> bool {
        match provider {
            Provider::Returned(p) => self.store.validate_return(p).is_ok(),
            Provider::Registered(p) => {
                self.store.validate(p.lease.runtime()) == Ok(super::buffer_store::Availability::Ui)
            }
            Provider::Provisional(_) => true,
        }
    }

    /// Cancel rejected work now; release its document on the disposal worker.
    fn retire_rejected_document(&mut self, buffer: Provider<DocumentBuffer>) {
        self.disposal
            .pending()
            .retire_provider(buffer.map(|document| Buffer::Document(Box::new(document))));
    }

    /// The one way the window changes buffer: record the location left as
    /// `leave` says, retain it according to its mode lifetime, and show `next`
    /// as `key`. Temporary views close only after the replacement is ready.
    pub(super) fn switch_buffer(
        &mut self,
        key: BufferKey,
        next: impl IntoOwnedBuffer,
        leave: Leave,
    ) -> bool {
        // The frontend bootstrap has no user content or navigation history.
        // Its first installed resource replaces it rather than burying it.
        let leave = if self.current_path == Path::new("*frontend*") {
            Leave {
                kill: true,
                ..Leave::BACK
            }
        } else {
            leave
        };
        let next = next.into_owned(&key);
        if !self.installable(&next) {
            self.echo("Prepared buffer is no longer live".to_owned());
            return false;
        }
        let next = match self.reuse_alias(&key, next, leave) {
            Some(next) => next,
            None => return true,
        };
        let ephemeral = self.major_mode().closes_on_departure();
        let left = (!leave.kill && !self.shows_transient() && !ephemeral).then(|| self.location());
        if leave.history
            && let Some(location) = &left
        {
            self.remember(location.clone());
        }
        self.leave_marks(leave.point);
        let killed = leave.kill.then(|| self.key());
        if let Some((key, buffer)) = self.take_shown() {
            if leave.kill {
                self.disposal.pending().retire_provider(buffer);
            } else {
                if ephemeral {
                    self.close_departed(key, buffer);
                } else {
                    self.buffers.bury(key, buffer);
                }
            }
        }
        if let Some(killed) = killed {
            self.forget_killed_buffer(&killed);
        }
        self.show(key, next);
        self.record_shown(left, leave.step);
        self.release_unloaded_marks();
        true
    }

    /// A fresh disk open of another spelling of a file a live buffer holds
    /// shows that buffer instead, with its folds, marks and interpretation,
    /// at the point the open prepared (window plan,
    /// =decision-resource-alias-identity=). The window's visit becomes the
    /// new spelling. Returns the provider to show, or `None` when the
    /// selected window already showed the buffer and only its visit changed.
    /// A changed file keeps the live buffer, which the file monitor marks
    /// stale; the candidate never bypasses that reload policy.
    fn reuse_alias(
        &mut self,
        key: &BufferKey,
        next: OwnedBuffer,
        leave: Leave,
    ) -> Option<OwnedBuffer> {
        let Provider::Provisional(candidate) = &next else {
            return Some(next);
        };
        let resource = candidate.payload.resource_data();
        let Some(id) = resource
            .identity
            .as_ref()
            .filter(|_| key.1.is_none() && resource.authority.is_none())
            .and_then(|identity| self.store.aliased(identity))
        else {
            return Some(next);
        };
        let landing = windows::AttachedWindow::view_location(&candidate.payload);
        if self.selected_id == Some(id) {
            let left = (leave.history && !self.shows_transient()).then(|| self.location());
            let landed = match &mut self.source_view {
                Some(view) => {
                    view.restore_external_mark(landing.source_mark());
                    true
                }
                None => land_on_mark(&mut self.app, landing.mark.clone()),
            };
            if landed {
                if let Some(location) = &left {
                    self.remember(location.clone());
                }
                (self.primary.current_path, self.primary.current_revision) = key.clone();
                self.bind_window_visits();
                self.optional_dirty |= super::frame_state::FILE_SUBSCRIPTION_DIRTY
                    | super::frame_state::DISK_CONTEXT_DIRTY;
                self.record_shown(left, leave.step);
                return None;
            }
            return self.alias_interpretation(id, next);
        }
        let buried = self
            .buffers
            .buried
            .iter()
            .position(|entry| entry.buffer.runtime().is_some_and(|r| r.buffer == id))
            .filter(|&index| matches!(*self.buffers.buried[index].buffer, Buffer::Document(_)));
        let live = match buried {
            Some(index) => {
                let entry = self.buffers.buried.remove(index);
                if entry
                    .buffer
                    .runtime()
                    .is_some_and(|runtime| self.store.resource_applicable(runtime))
                {
                    Some((Some(entry.key), self.admit_provider(entry.buffer)))
                } else {
                    // A stale entry stays where it was; the buffer's other
                    // owners decide its lifetime.
                    self.buffers.bury_retained(entry);
                    None
                }
            }
            None => self
                .attached_windows
                .iter()
                .find(|(_, window)| {
                    window.state.selected_id == Some(id)
                        && self.store.window_applicable(&window.attachment)
                })
                .map(|(reference, _)| *reference)
                .and_then(|reference| self.reuse_attached_view(reference, id, None))
                .map(|live| (None, live)),
        };
        if let Some((buried_key, mut live)) = live {
            let landed = match live.payload_mut() {
                Buffer::Document(document) => land_on_mark(&mut document.app, landing.mark.clone()),
                Buffer::Source(view) => {
                    view.restore_external_mark(landing.source_mark());
                    true
                }
            };
            if landed {
                return Some(live);
            }
            if let Some(buried_key) = buried_key {
                self.buffers.bury(buried_key, live);
            }
        }
        self.alias_interpretation(id, next)
    }

    /// No live view of buffer `id` can show at once (a buried source view
    /// still needs its highlighting resumed, a partial document lacks the
    /// target, or the view is stale): the prepared candidate becomes the
    /// buffer's newest interpretation. A buffer that died meanwhile leaves the
    /// candidate a fresh open of its own.
    fn alias_interpretation(&mut self, id: BufferId, next: OwnedBuffer) -> Option<OwnedBuffer> {
        if self.store.resource(id).is_err() {
            return Some(next);
        }
        let Provider::Provisional(candidate) = next else {
            return Some(next);
        };
        let mode = candidate.payload.major_mode();
        Some(Provider::Registered(
            self.store
                .add_interpretation(id, candidate.payload, mode)
                .expect("buffer identity capacity"),
        ))
    }

    /// Link spelling rule (supervisor's call): a link that names another
    /// spelling of the file the selected window shows makes that spelling the
    /// window's visit, as =reuse_alias= does for a fresh open; the views
    /// follow at once, before a landing mark records the location. A
    /// followed link (`remember`) leaves the old spelling's location in the
    /// `q` history, so `q` restores that spelling.
    fn revisit_in_place(&mut self, key: &BufferKey, remember: bool) {
        if key.1.is_some()
            || self.primary.current_revision.is_some()
            || self.primary.current_path.as_os_str() == key.0.as_os_str()
        {
            return;
        }
        let disk = self.source_view.as_ref().map_or_else(
            || self.app.buffer.resource().identity.is_some(),
            |view| view.buffer.resource().identity.is_some(),
        );
        if !disk {
            return;
        }
        if remember && !self.shows_transient() {
            let left = self.location();
            self.remember(left);
        }
        self.primary.current_path.clone_from(&key.0);
        self.optional_dirty |=
            super::frame_state::FILE_SUBSCRIPTION_DIRTY | super::frame_state::DISK_CONTEXT_DIRTY;
        self.bind_window_visits();
    }

    /// Keep the window's buffer order after a switch: the buffer left keeps
    /// the location it was left at. A step keeps the order; any other
    /// switch puts the buffer shown first and the buffer left after it.
    fn record_shown(&mut self, left: Option<FileMark>, step: bool) {
        let shown = self.key();
        let listed = (!self.shows_transient() && !self.major_mode().closes_on_departure())
            .then(|| self.location());
        self.window_buffers.record(&shown, listed, left, step);
    }

    /// `[` (`back`) and `]`: show the buffer before or after the one on
    /// screen in the window's buffer order, most recent first, wrapping at
    /// either end. The order stays as it is while stepping, so `[` `[` `]`
    /// walks back two buffers and forward one. Neither the `q` history nor
    /// the mark ring changes. A step whose source view was still being
    /// prepared when the key arrived continues from that buffer (`from`).
    /// Every kind of buffer takes part: files come back from the buried
    /// list or are read again, and a generated buffer such as `*log*` gets
    /// its text from its mode's generator, which reads `session`. `None`
    /// when there is no other buffer, which the echo area says.
    pub(super) fn step_buffer(
        &mut self,
        back: bool,
        from: Option<&BufferKey>,
        session: &SessionData,
        width: usize,
        height: usize,
    ) -> Option<Visit> {
        self.step_buffer_return(back, from, session, width, height, Return::Step)
    }

    fn step_buffer_return(
        &mut self,
        back: bool,
        from: Option<&BufferKey>,
        session: &SessionData,
        width: usize,
        height: usize,
        route: Return,
    ) -> Option<Visit> {
        let here = self.key();
        let saved = loop {
            let Some(index) = self.window_buffers.neighbour(back, from) else {
                self.echo("No other buffer".to_owned());
                return None;
            };
            let saved = self.window_buffers.get(index)?.clone();
            if self.return_target_live(&saved) {
                break saved;
            }
            self.window_buffers.forget(&mark_key(&saved));
        };
        if marks_key(&saved, &here) {
            self.window_buffers.step_to(&here);
            return Some(Visit::Shown);
        }
        // A buried generated buffer comes back like a file, and
        // `refresh_generated` rebuilds it only if its data changed.
        if self
            .registry
            .modes
            .mode_for(&saved.path)
            .generator()
            .is_some()
            && !self.buffers.contains(&mark_key(&saved))
        {
            self.show_generated(
                &saved.path,
                Some(saved.mark),
                route.leave(),
                session,
                width,
                height,
            );
            return Some(Visit::Shown);
        }
        Some(self.visit(saved, route, width, height))
    }

    /// Show the generated buffer at `path` (`*log*`, `*help*`), which its
    /// mode's generator makes from `session` now, replacing any buried copy:
    /// point on `mark` if it lands, else at the end for a buffer that opens
    /// there. The current view remains until preparation finishes. Already on
    /// it, the window stays, as Emacs's `view-echo-area-messages` does.
    pub(super) fn open_generated(
        &mut self,
        path: &Path,
        session: &SessionData,
        width: usize,
        height: usize,
    ) {
        if self.current_path == path {
            if let Some(state) = self.generated_at.get_mut(path) {
                state.input = Arc::new(super::entry_view::Retired::new(state.input.fresh_budget()));
            }
            if self.generated_refresh_pending() {
                self.pending_source_open = None;
                self.pending_generated = None;
            }
            self.refresh_generated(session);
            return;
        }
        self.show_generated(path, None, Leave::FORWARD, session, width, height);
    }

    /// The one place a generated buffer is made and shown: `open_generated`
    /// and `step_buffer` both switch through it.
    fn show_generated(
        &mut self,
        path: &Path,
        mark: Option<Mark>,
        leave: Leave,
        session: &SessionData,
        _width: usize,
        _height: usize,
    ) {
        super::interaction_context::requested_destination(path);
        let mode = self.registry.modes.mode_for(path);
        let Some(generator) = mode.generator() else {
            return;
        };
        self.start_generated(
            path,
            mode,
            Arc::new(super::entry_view::Retired::new(generator.request(session))),
            GeneratedAction::Open {
                mark,
                leave,
                at_end: generator.opens_at_end(),
            },
            None,
            _width,
            _height,
        );
    }

    /// Drop a buffer that could not be shown again from the window's order.
    fn forget_window_buffer(&mut self, key: &BufferKey) {
        if self.shows(key) {
            return;
        }
        self.window_buffers.forget(key);
        let here = self.key();
        self.window_buffers.step_to(&here);
    }

    /// One armed bit makes unrelated idle turns independent of receipt count.
    pub(super) fn poll_source_returns(&mut self) {
        use std::sync::atomic::Ordering;
        if !self.buffers.returns_pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let mut index = 0;
        while index < self.buffers.recovering.len() {
            let receipt = &self.buffers.recovering[index];
            if receipt.consumed() {
                self.buffers.recovering.remove(index);
            } else if let Some(view) = receipt.recover() {
                let receipt = self.buffers.recovering.remove(index);
                if self.applicable_source_receipt(&receipt) {
                    self.bury_returned(receipt.key.clone(), view.map(Buffer::Source), false);
                }
            } else {
                index += 1;
            }
        }
    }

    fn applicable_source_receipt(&self, receipt: &SourceReceipt) -> bool {
        self.resume_runtime_applicable(receipt.runtime, receipt.active)
    }

    fn resume_runtime_applicable(
        &self,
        runtime: Option<super::buffer_store::RuntimeId>,
        active: Option<super::buffer_store::RuntimeId>,
    ) -> bool {
        runtime.is_some_and(|runtime| {
            self.store.is_canonical(runtime.buffer)
                && self.store.resource_applicable(runtime)
                && self.store.active_runtime(runtime.buffer) == active
        })
    }

    fn outstanding_source(&self, key: &BufferKey) -> Option<Arc<SourceReceipt>> {
        self.buffers
            .recovering
            .iter()
            .find(|receipt| {
                receipt.key == *key
                    && !receipt.consumed()
                    && self.applicable_source_receipt(receipt)
            })
            .cloned()
    }

    fn resume_source(
        &mut self,
        view: Provider<Box<SourceView>>,
        target: ResumeTarget,
    ) -> Option<SourceJob> {
        self.poll_source_returns();
        if self.buffers.recovering.len() >= MAX_BURIED {
            return None;
        }
        let view = view
            .begin_work()
            .unwrap_or_else(|_| panic!("buried runtime is UI-owned"));
        let active = view.resume_origin.as_ref().map_or_else(
            || {
                view.runtime()
                    .and_then(|runtime| self.store.active_runtime(runtime.buffer))
            },
            |origin| origin.active,
        );
        let receipt = SourceReceipt::new(
            self.registry.clone(),
            view,
            self.buffers.returns_pending.clone(),
            active,
        );
        self.buffers.recovering.push(receipt.clone());
        while self.buffers.buried.len() + self.buffers.recovering.len() > MAX_BURIED {
            self.buffers.buried.remove(0);
        }
        Some(resume_buried_source(receipt, target))
    }

    /// The buffer buried for `key`, exactly as it was left.
    pub(super) fn reuse(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        self.reuse_retained(key).map(|retained| retained.buffer)
    }

    pub(super) fn reuse_retained(&mut self, key: &BufferKey) -> Option<Buried> {
        let attached = |buffer| Buried::new(key.clone(), buffer, None);
        let Some(mut retained) = self.buffers.take_retained(key) else {
            return self.reuse_attached_buffer(key).map(attached);
        };
        if retained
            .buffer
            .runtime()
            .is_some_and(|runtime| !self.store.resource_applicable(runtime))
        {
            drop(retained);
            return self.reuse_attached_buffer(key).map(attached);
        }
        retained.buffer = self.admit_provider(retained.buffer);
        let runtime = retained.buffer.runtime().unwrap();
        let id = runtime.buffer;
        if self
            .attached_windows
            .values()
            .any(|window| window.state.selected_id == Some(id))
            && self.store.active_runtime(id) != Some(runtime)
        {
            drop(retained);
            return self.reuse_attached_buffer(key).map(attached);
        }
        match self.store.canonical(&key.clone().into()) {
            Some(canonical) if canonical != id => {
                self.buffers.bury_retained(retained);
                None
            }
            None => {
                self.store
                    .set_canonical(id)
                    .expect("retained admission is live");
                Some(retained)
            }
            Some(_) => Some(retained),
        }
    }

    /// Return to `saved` from the history (`q`) or the mark ring (`b`). A
    /// buried buffer comes back as it was left; `b` then puts point on the
    /// mark. A file without a buried buffer is read again, off the UI thread.
    pub(super) fn visit(
        &mut self,
        saved: FileMark,
        route: Return,
        width: usize,
        height: usize,
    ) -> Visit {
        self.visit_with(saved, route, None, width, height)
    }

    /// [`Self::visit`], with `fresh` shown when no buffer for the file is
    /// open: a mark preview already prepared at the mark.
    pub(super) fn visit_with(
        &mut self,
        saved: FileMark,
        route: Return,
        fresh: Option<OwnedBuffer>,
        width: usize,
        height: usize,
    ) -> Visit {
        // A display name is not authority to resurrect a session snapshot.
        // Validate before even the same-key or fresh-provider shortcuts.
        if !self.return_target_live(&saved) {
            return Visit::Shown;
        }
        super::interaction_context::requested_destination(&saved.path);
        let key = (saved.path.clone(), saved.revision.clone());
        let to_mark = route == Return::MarkRing;
        let same_owner = match saved.target {
            super::mark_ring::ReturnTarget::Resource => true,
            super::mark_ring::ReturnTarget::Retained(id) => self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                .is_some_and(|runtime| runtime.buffer == id),
        };
        if same_owner && self.shows(&key) {
            self.revisit_in_place(&key, false);
            if let Some(view) = &mut self.source_view {
                view.restore_external_mark(saved.source_mark());
                view.pulse_current_line();
                return Visit::Shown;
            }
            return if land_on_mark(&mut self.app, saved.mark.clone()) {
                self.app.pulse_current_line();
                Visit::Shown
            } else {
                Visit::Failed(saved, "Could not restore mark in file".to_owned())
            };
        }
        if let Some(receipt) = self.outstanding_source(&key) {
            let target = if to_mark {
                ResumeTarget::Mark(saved.source_mark())
            } else {
                ResumeTarget::Keep
            };
            let job = resume_buried_source(receipt, target);
            return Visit::Pending(PendingVisit {
                origin: Some(Box::new(super::link_transaction::OriginGuard::capture(
                    self,
                ))),
                saved,
                route,
                job,
                reload: None,
            });
        }
        let mut rebuild_identity = None;
        if let Some(provider) = self.reuse(&key) {
            let allow_missing = provider.payload().can_restore_missing(&key);
            let (identity, payload) = provider.split();
            match payload {
                Buffer::Source(view) => {
                    // Shown by `finish_visit` once its rows are highlighted, so
                    // the first frame is never plain text.
                    let target = if to_mark {
                        ResumeTarget::Mark(saved.source_mark())
                    } else {
                        ResumeTarget::Keep
                    };
                    if let Some(job) = self.resume_source(Provider::join(identity, view), target) {
                        return Visit::Pending(PendingVisit {
                            origin: Some(Box::new(super::link_transaction::OriginGuard::capture(
                                self,
                            ))),
                            saved,
                            route,
                            job,
                            reload: None,
                        });
                    }
                }
                Buffer::Document(mut document) => {
                    let resource = document.app.buffer.resource().clone();
                    if resource.authority.is_none()
                        && resource.backing_path.is_some()
                        && resource.revision.is_none()
                    {
                        let origin = super::link_transaction::OriginGuard::capture(self);
                        let mut provider = Provider::join(identity, document)
                            .begin_work()
                            .unwrap_or_else(|_| panic!("retained document is UI owned"));
                        let mark = saved.clone();
                        #[cfg(test)]
                        let gate = take_worker_hold(HeldWorker::DocumentReturn);
                        let context = self.registry.clone();
                        let job = WorkerJob::spawn_waking("Document return", move |permit| {
                            #[cfg(test)]
                            if let Some(gate) = gate {
                                let _ = gate.recv();
                            }
                            if resource.retained_file_is_usable(
                                &mark.path,
                                mark.revision.as_deref(),
                                allow_missing,
                                permit,
                            ) {
                                if !to_mark || land_on_mark(&mut provider.app, mark.mark.clone()) {
                                    if to_mark {
                                        provider.app.pulse_current_line();
                                    }
                                    return Ok(Opened::Document(Box::new(OpenedDocument {
                                        key: (mark.path, mark.revision),
                                        buffer: provider.map(|document| *document),
                                        duplicate: None,
                                    })));
                                }
                                let (identity, _) = provider.split();
                                return open_return_document(
                                    &context,
                                    mark,
                                    Some(identity),
                                    width,
                                    height,
                                    to_mark,
                                    permit,
                                );
                            }
                            // Keep the old envelope until fresh preparation succeeds or fails.
                            let result = open_return_document(
                                &context, mark, None, width, height, to_mark, permit,
                            );
                            drop(provider);
                            result
                        });
                        return Visit::Pending(PendingVisit {
                            origin: Some(Box::new(origin)),
                            saved,
                            route,
                            reload: None,
                            job: job.into(),
                        });
                    }
                    if !to_mark || land_on_mark(&mut document.app, saved.mark.clone()) {
                        if to_mark {
                            document.app.pulse_current_line();
                        }
                        self.switch_buffer(
                            key,
                            Provider::join(identity, Buffer::Document(document)),
                            route.leave(),
                        );
                        return Visit::Shown;
                    }
                    // The mark lies outside the part of the file this buffer
                    // holds; read the whole file below.
                    rebuild_identity = Some(identity);
                }
            }
        }
        if matches!(saved.target, super::mark_ring::ReturnTarget::Retained(_)) {
            self.forget_window_buffer(&key);
            return Visit::Shown;
        }
        if let Some(fresh) = fresh {
            self.switch_buffer(key, fresh, route.leave());
            return Visit::Shown;
        }
        if self
            .registry
            .modes
            .mode_for(&saved.path)
            .document()
            .is_none()
        {
            let link = FileLink {
                path: saved.path.clone(),
                revision: saved.revision.clone(),
                line: None,
                search: None,
                column: None,
            };
            let mode = self.registry.modes.mode_for(&link.path);
            let job = self.registry.prepared_source(
                link,
                mode,
                saved.source_mark(),
                width,
                height,
                None,
                None,
            );
            return Visit::Pending(PendingVisit {
                origin: None,
                saved,
                route,
                job: job.into(),
                reload: None,
            });
        }
        // Read, parsed and rendered off the UI thread; `finish_visit_document`
        // shows it.
        let mark = saved.clone();
        let rebuild_identity = rebuild_identity.map(|identity| {
            Provider::join(identity, ())
                .begin_work()
                .unwrap_or_else(|_| panic!("partial document is UI owned"))
                .split()
                .0
        });
        let context = self.registry.clone();
        let job = WorkerJob::spawn_waking("Document open", move |permit| {
            open_return_document(
                &context,
                mark,
                rebuild_identity,
                width,
                height,
                to_mark,
                permit,
            )
        });
        Visit::Pending(PendingVisit {
            origin: None,
            saved,
            route,
            job: job.into(),
            reload: None,
        })
    }

    fn return_target_live(&self, saved: &FileMark) -> bool {
        match saved.target {
            super::mark_ring::ReturnTarget::Resource => true,
            super::mark_ring::ReturnTarget::Retained(id) => {
                self.store.is_canonical(id)
                    && self
                        .store
                        .resource_snapshot(id)
                        .is_some_and(|key| key.0 == saved.path && key.1 == saved.revision)
                    && (self
                        .displayed_identity
                        .as_ref()
                        .and_then(ProviderIdentity::runtime)
                        .is_some_and(|runtime| {
                            runtime.buffer == id && self.store.resource_applicable(runtime)
                        })
                        || self.buffers.buried.iter().any(|entry| {
                            entry.buffer.runtime().is_some_and(|runtime| {
                                runtime.buffer == id && self.store.resource_applicable(runtime)
                            })
                        })
                        || self.attached_windows.values().any(|window| {
                            window.state.selected_id == Some(id)
                                && self.store.window_applicable(&window.attachment)
                        }))
            }
        }
    }

    /// Bury the current buffer by returning along the location history.
    /// None means there is no history; the command can try the window order.
    pub(super) fn bury_buffer(&mut self, width: usize, height: usize) -> Option<Visit> {
        while let Some(saved) = self.file_history.pop() {
            if self.return_target_live(&saved) {
                return Some(self.visit(saved, Return::History, width, height));
            }
        }
        None
    }

    /// The selected window's own buffer order as paths, most recent first.
    /// `x b` lists the session-wide [`Self::buffer_list`] instead.
    #[cfg(test)]
    pub(super) fn buffer_paths(&self) -> Vec<PathBuf> {
        self.window_buffers
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn forget_killed_buffer(&mut self, key: &BufferKey) {
        if let Some(id) = self.visited_buffer(key) {
            for window in self
                .attached_windows
                .values()
                .filter(|window| window.state.selected_id == Some(id))
            {
                window.view.mode_runtime_owner().retire_runtime();
            }
            // Windows that showed it stay; the next buffer shown adopts them.
            let _ = self.store.kill(id);
            self.buffer_modes.forget_buffer(id);
        }
        for list in [&mut self.buffers, &mut self.mode_views] {
            if let Some(index) = list.buried.iter().position(|entry| &entry.key == key) {
                let buffer = list.buried.remove(index).buffer;
                self.disposal.pending().retire_provider(buffer);
            }
        }
        self.file_history.retain(|entry| !marks_key(entry, key));
        self.forget_in_every_window(key);
        self.generated_at.remove(&key.0);
    }

    /// A saved location keeps its document's snapshot only while a buffer
    /// for it is loaded: shown in a window, buried, or held by a live
    /// registry entry. Once the buffer is killed or evicted, every saved
    /// location naming it (window history, window buffer order and the
    /// global mark ring, which `r` still lists) drops its exact position
    /// and keeps the physical line and column, heading anchor and screen
    /// offset it was saved with, so the snapshot is freed and a later return
    /// reopens the file at those coordinates. The same loaded set tells the
    /// language server which documents to close. Runs after every buffer
    /// switch, which is where buffers are buried, evicted and killed.
    pub(super) fn release_unloaded_marks(&mut self) {
        let mut loaded: Vec<BufferKey> = vec![self.key()];
        loaded.extend(
            self.buffers
                .buried
                .iter()
                .chain(&self.mode_views.buried)
                .map(|entry| entry.key.clone()),
        );
        loaded.extend(
            self.store
                .live_buffers()
                .map(|buffer| (buffer.key.0.clone(), buffer.key.1.clone())),
        );
        loaded.extend(
            self.attached_windows
                .values()
                .filter_map(|window| self.parked_key(window)),
        );
        // The language server keeps no document open for an unloaded buffer.
        crate::xref::lsp::close_documents_except(loaded.iter().map(|key| key.0.clone()).collect());
        let release = |entry: &mut FileMark| {
            if entry.mark.exact.is_some() && !loaded.iter().any(|key| marks_key(entry, key)) {
                entry.mark.exact = None;
            }
        };
        let windows = std::iter::once(&mut self.primary).chain(
            self.attached_windows
                .values_mut()
                .map(|window| &mut window.state),
        );
        for state in windows {
            state.file_history.iter_mut().for_each(&release);
            state.window_buffers.iter_mut().for_each(&release);
        }
        self.global_marks
            .earlier_files
            .iter_mut()
            .for_each(&release);
    }

    /// Kill the current buffer after a previous buffer is ready to replace
    /// it. With no replacement, release it and let the viewer exit.
    pub(super) fn kill_buffer(
        &mut self,
        session: &SessionData,
        width: usize,
        height: usize,
    ) -> Option<Visit> {
        if !self.has_kill_replacement() {
            // The caller restores the terminal and exits. Keep all payloads
            // unreachable without running their destructors on the exit path.
            let placeholder =
                App::placeholder(&self.current_path, width, height, &self.registry.modes);
            let mut empty = Self::new_initial(
                self.registry.clone(),
                placeholder,
                None,
                false,
                self.current_path.clone(),
                false,
            );
            empty.window_buffers = Default::default();
            std::mem::forget(std::mem::replace(self, empty));
            return None;
        }
        if self
            .attached_windows
            .values()
            .any(|window| window.state.selected_id == self.selected_id)
        {
            return Some(self.prepare_window_kill(width, height));
        }
        self.step_buffer_return(true, None, session, width, height, Return::Kill)
    }

    /// Show the document a pending visit prepared.
    pub(super) fn finish_visit_document(&mut self, route: Return, opened: OpenedDocument) {
        let OpenedDocument { key, buffer, .. } = opened;
        let provider = buffer.map(|doc| Buffer::Document(Box::new(doc)));
        if route == Return::ModeToggle {
            self.exchange_mode(provider);
            return;
        }
        if route == Return::ModeSwitch {
            self.replace_shown(provider);
            return;
        }
        self.switch_buffer(key, provider, route.leave());
    }

    /// Show the source view a pending visit prepared.
    pub(super) fn finish_visit(&mut self, route: Return, view: impl IntoSourceProvider) {
        let view = view.into_source_provider();
        if let Some(origin) = &view.resume_origin
            && !self.resume_runtime_applicable(view.runtime(), origin.active)
        {
            return;
        }
        let mut provider = view.map(Buffer::Source);
        if !self.installable(&provider) {
            self.echo("Prepared buffer is no longer live".to_owned());
            return;
        }
        if route == Return::ModeToggle {
            self.exchange_mode(provider);
            return;
        }
        if route == Return::ModeSwitch {
            self.replace_shown(provider);
            return;
        }
        if route == Return::MarkRing
            && let Buffer::Source(view) = provider.payload_mut()
        {
            view.pulse_current_line();
        }
        let key = match provider.payload() {
            Buffer::Source(view) => view.mark_key(),
            _ => unreachable!(),
        };
        self.switch_buffer(key, provider, route.leave());
    }

    /// Act on the outcome of [`Self::visit`]: keep a pending job, or settle
    /// a failed return with [`Self::return_failed`] and say why in the echo
    /// area.
    pub(super) fn settle(
        &mut self,
        visit: Visit,
        route: Return,
        pending: &mut Option<PendingVisit>,
    ) {
        match visit {
            Visit::Shown => {}
            Visit::Pending(job) => *pending = Some(job),
            Visit::Failed(saved, message) => {
                self.return_failed(saved, route);
                self.echo(message);
            }
        }
    }

    /// Show `message` in the echo area of the buffer on screen.
    pub(super) fn echo(&mut self, message: String) {
        if let Some(view) = &mut self.source_view {
            view.set_echo_message(message);
        } else {
            self.app.echo_message = Some(message.into());
        }
    }

    /// Clear the message in the echo area of the buffer on screen.
    pub(super) fn clear_echo(&mut self) {
        if let Some(view) = &mut self.source_view {
            view.clear_echo_message();
        } else {
            self.app.echo_message = None;
        }
    }

    /// A return to `saved` failed. A history location is dropped, so the
    /// next `q` goes further back and `q` still quits once the history is
    /// empty; a mark goes back to the ring; a buffer `[` or `]` could not
    /// show again drops out of the window's buffer order.
    pub(super) fn return_failed(&mut self, saved: FileMark, route: Return) {
        match route {
            Return::History | Return::Kill => {}
            Return::MarkRing => self.global_marks.push(saved),
            Return::Step => self.forget_window_buffer(&mark_key(&saved)),
            Return::ModeSwitch | Return::ModeToggle | Return::Reload => {}
        }
    }

    /// Put a location whose return was cancelled back where it came from.
    pub(super) fn restore_return(&mut self, saved: FileMark, route: Return) {
        match route {
            Return::History | Return::Kill => self.remember(saved),
            Return::MarkRing => self.global_marks.push(saved),
            // A step is not queued anywhere; the next `[` or `]` continues
            // from it (see `step_buffer`). A cancelled mode switch leaves
            // the buffer as it was.
            Return::Step | Return::ModeSwitch | Return::ModeToggle | Return::Reload => {}
        }
    }

    /// Follow a link to an Org or Markdown file. The file's buried buffer
    /// comes back with its folds and view, and point goes to the target.
    /// Reading, parsing and rendering run in a job off the UI thread, and a
    /// buried buffer is taken before any read; [`Self::finish_open`] shows
    /// what the job prepared.
    pub(super) fn follow_document_link(
        &mut self,
        link: &FileLink,
        width: usize,
        height: usize,
    ) -> Follow {
        let key = (link.path.clone(), link.revision.clone());
        if link.search.is_none() && self.source_view.is_none() && self.shows(&key) {
            // The file on screen and no target to find: nothing to read.
            let before = self.app.current_mark();
            self.revisit_in_place(&key, true);
            self.app.pulse_link_target("");
            self.app.record_link_jump(before);
            return Follow::Shown;
        }
        Follow::Open(self.document_job(link.clone(), None, width, height))
    }

    pub(super) fn resolve_resource(
        &self,
        uri: String,
        target: Option<crate::file_link::LinkTarget>,
        revision: Option<String>,
        search: Option<String>,
        line: Option<usize>,
        width: usize,
    ) -> OpenJob {
        let context = self.registry.clone();
        OpenJob::spawn(uri.clone(), "Resource resolution", move |permit| {
            let client = crate::frontend::active().ok_or("controller disconnected")?;
            let followed_link = target.is_some();
            let target = target
                .as_ref()
                .map(|target| target.wire_text(permit))
                .transpose()?;
            let link = resolve_resource_link(
                permit,
                &client,
                &uri,
                target.as_deref().unwrap_or(&uri),
                revision,
                search,
                line,
            )?;
            let envelope = context
                .load_resource_envelope(&link, None, width)
                .map_err(|error| error.to_string())?;
            let link = FileLink {
                path: envelope.path.clone(),
                ..link
            };
            let pulse = followed_link || link.line.is_some() || link.search.is_some();
            Ok(Opened::Resolved(Box::new(ResolvedResource {
                link,
                envelope,
                pulse,
            })))
        })
    }

    /// Follow an `id:` link to the Org file `file`, which holds `id`.
    pub(super) fn follow_id_link(
        &mut self,
        id: &str,
        file: PathBuf,
        duplicate: Option<DuplicateId>,
        width: usize,
        height: usize,
    ) -> OpenJob {
        let link = FileLink {
            path: file,
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        self.document_job(
            link,
            Some(IdGoal {
                id: id.to_owned(),
                duplicate,
            }),
            width,
            height,
        )
    }

    /// The job that prepares the buffer of a followed document link: from
    /// the buried buffer when there is one, else from the file.
    pub(super) fn follow_snapshot_link(
        &mut self,
        snapshot: std::sync::Arc<crate::document::origins::Snapshot>,
        target: InitialTarget,
        pulse: String,
        width: usize,
        height: usize,
    ) -> OpenJob {
        let link = FileLink {
            path: snapshot.path.clone(),
            revision: snapshot.resource.revision.clone(),
            line: None,
            search: Some(pulse),
            column: None,
        };
        let context = self.registry.clone();
        OpenJob::spawn_file(link, "Document snapshot open", move |permit, link| {
            prepare_document(
                permit,
                &context,
                link,
                None,
                DocumentFrom::Snapshot(snapshot.resource.clone(), target),
                (width, height),
                true,
            )
        })
    }

    fn document_job(
        &mut self,
        link: FileLink,
        id: Option<IdGoal>,
        width: usize,
        height: usize,
    ) -> OpenJob {
        self.document_job_loaded(link, id, width, height, None)
    }

    fn document_job_loaded(
        &mut self,
        link: FileLink,
        id: Option<IdGoal>,
        width: usize,
        height: usize,
        envelope: Option<(crate::loading::Envelope, bool)>,
    ) -> OpenJob {
        let key = (link.path.clone(), link.revision.clone());
        let from = if self.source_view.is_none() && self.shows(&key) {
            DocumentFrom::Shown(
                self.displayed_identity
                    .as_ref()
                    .expect("displayed provider exists")
                    .witness(),
            )
        } else {
            match self.reuse(&key) {
                Some(provider) => {
                    let (identity, payload) = provider.split();
                    match payload {
                        Buffer::Document(document) => DocumentFrom::Buried(
                            Provider::join(identity, document)
                                .begin_work()
                                .unwrap_or_else(|_| panic!("buried document is UI owned")),
                        ),
                        other => {
                            self.buffers.bury(key, Provider::join(identity, other));
                            DocumentFrom::Disk
                        }
                    }
                }
                None => DocumentFrom::Disk,
            }
        };
        let (envelope, pulse) =
            envelope.map_or((None, true), |(envelope, pulse)| (Some(envelope), pulse));
        let from = match (from, envelope) {
            (DocumentFrom::Disk, Some(envelope)) => DocumentFrom::Loaded(envelope),
            (from, _) => from,
        };
        let context = self.registry.clone();
        OpenJob::spawn_file(link, "Document open", move |permit, link| {
            let retry =
                matches!(&from, DocumentFrom::Buried(_)).then(|| (link.clone(), id.clone()));
            let opened =
                prepare_document(permit, &context, link, id, from, (width, height), pulse)?;
            Ok(match (opened, retry) {
                (Opened::Document(opened), Some((link, id)))
                    if matches!(&opened.buffer, Provider::Returned(_)) =>
                {
                    Opened::RetainedDocumentOpen(Box::new(RetainedDocumentOpen {
                        opened,
                        link,
                        id,
                        pulse,
                    }))
                }
                (opened, _) => opened,
            })
        })
    }

    /// Show what an open job prepared. A failed link gives its error back
    /// for the caller to report.
    pub(super) fn finish_open(
        &mut self,
        opened: Opened,
        width: usize,
        height: usize,
    ) -> io::Result<Finished> {
        match opened {
            Opened::RetainedDocumentOpen(retained) => {
                let RetainedDocumentOpen {
                    opened,
                    link,
                    id,
                    pulse,
                } = *retained;
                if self.installable(&opened.buffer) {
                    return self.finish_open(Opened::Document(opened), width, height);
                }
                self.retire_rejected_document(opened.buffer);
                let context = self.registry.clone();
                Ok(Finished::Next(OpenJob::spawn_file(
                    link,
                    "Document open",
                    move |permit, link| {
                        prepare_document(
                            permit,
                            &context,
                            link,
                            id,
                            DocumentFrom::Disk,
                            (width, height),
                            pulse,
                        )
                    },
                )))
            }
            Opened::Generated(prepared) => {
                Ok(match self.finish_generated(*prepared, width, height) {
                    Some(job) => Finished::Next(job),
                    None => Finished::Done(None),
                })
            }
            Opened::Resolved(resolved) => {
                let ResolvedResource {
                    link,
                    envelope,
                    pulse,
                } = *resolved;
                if envelope.mode.document().is_some() {
                    Ok(Finished::Next(self.document_job_loaded(
                        link,
                        None,
                        width,
                        height,
                        Some((envelope, pulse)),
                    )))
                } else {
                    let context = self.registry.clone();
                    Ok(Finished::Next(OpenJob::spawn_file(
                        link,
                        "Resource source",
                        move |permit, link| {
                            let mut view = SourceView::from_resource_in(
                                &link,
                                envelope.mode,
                                (width, height),
                                None,
                                envelope.resource,
                                &context.modes,
                            )
                            .map_err(|error| error.to_string())?;
                            view.wait_for_first_viewport(permit)?;
                            Ok(Opened::source(view, pulse))
                        },
                    )))
                }
            }
            Opened::Reload(_) | Opened::RetainedMode(_) => {
                Err(io::Error::other("Reload result cannot follow a link"))
            }
            Opened::FreshSource(prepared) => {
                let source = self
                    .checked_fresh_source(*prepared)
                    .map_err(io::Error::other)?;
                self.finish_source_open_at(source, width, height, true)?;
                Ok(Finished::Done(None))
            }
            Opened::Source(view, pulse) => {
                self.finish_source_open_at(view, width, height, pulse)?;
                Ok(Finished::Done(None))
            }
            Opened::Document(opened) => {
                let OpenedDocument {
                    key,
                    buffer,
                    duplicate,
                } = *opened;
                if !self.installable(&buffer) {
                    self.retire_rejected_document(buffer);
                    return Err(io::Error::other("Prepared buffer is no longer live"));
                }
                let mut buffer = buffer.map(|doc| Buffer::Document(Box::new(doc)));
                if let Buffer::Document(doc) = buffer.payload_mut() {
                    doc.app.record_link_landing();
                }
                self.switch_buffer(key, buffer, Leave::FORWARD);
                Ok(Finished::Done(duplicate))
            }
            Opened::Text(text) => {
                self.land_in_shown(*text, width, height)?;
                Ok(Finished::Done(None))
            }
            Opened::Found(found) => {
                let FoundId { resolved, id } = *found;
                let job =
                    self.follow_id_link(&id, resolved.path, resolved.duplicate, width, height);
                Ok(Finished::Next(job))
            }
            Opened::Failed(failure) => {
                let LinkFailure { error, buried } = *failure;
                if let Some((key, buffer)) = buried {
                    self.bury_returned(key, buffer.map(Buffer::Document), true);
                }
                Err(error)
            }
            Opened::Kill(_) | Opened::LinkDestination(_) | Opened::LinkResolved(_) => Err(
                io::Error::other("Link destination classification must be handled by the frame"),
            ),
        }
    }

    /// Land a link in the document on screen, from the file's text a job
    /// read. When the document holds only part of the file and the target
    /// lies outside it, the whole file shows instead.
    fn land_in_shown(&mut self, text: LinkText, width: usize, height: usize) -> io::Result<()> {
        let LinkText {
            expected,
            path,
            contents,
            target,
            pulse,
        } = text;
        let valid = self
            .displayed_identity
            .as_ref()
            .is_some_and(|identity| expected.matches(identity));
        let ui = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            .is_none_or(|runtime| {
                self.store.validate(runtime) == Ok(super::buffer_store::Availability::Ui)
            });
        if !valid || !ui {
            return Err(io::Error::other(
                "Prepared document belongs to an earlier displayed runtime",
            ));
        }
        let before = self.app.current_mark();
        self.revisit_in_place(&(path.clone(), None), true);
        let whole = !holds_part(&self.app, &contents);
        if land_on_link(
            &mut self.app,
            target.as_ref().map(|t| (t, whole)),
            pulse.as_deref(),
        )? {
            self.app.record_link_jump(before);
            return Ok(());
        }
        let mut next = App::from_document_with_runtime(
            &contents,
            &path,
            width,
            height,
            self.app.buffer.runtime().clone(),
        );
        land_on_link(
            &mut next,
            target.as_ref().map(|t| (t, true)),
            pulse.as_deref(),
        )?;
        next.buffer.transfer_marks_from(&mut self.app.buffer);
        next.record_link_jump(before);
        self.app.carry_window_state(&mut next);
        self.app = next;
        self.switched_source = Some(contents);
        self.stage_rx = None;
        self.partial_zoom = false;
        self.fold_return = None;
        Ok(())
    }

    /// Follow a link or xref result into a source file. The file on screen
    /// and a buried one land on the target in place; any other file opens
    /// off the UI thread.
    pub(super) fn follow_source_link(
        &mut self,
        link: FileLink,
        width: usize,
        height: usize,
    ) -> io::Result<Follow> {
        let key = (link.path.clone(), link.revision.clone());
        let has_target = link.line.is_some() || link.search.is_some();
        let preserve = self.has_attached_current();
        if self.shows(&key) {
            if let Some(view) = &mut self.source_view {
                if !has_target {
                    view.pulse_current_line();
                    return Ok(Follow::Shown);
                }
                if let Some(line) = view.link_line(&link) {
                    let line = line?;
                    self.global_marks.leave_source_with(view, true, preserve);
                    view.land_on_link(line, link.search.as_deref(), link.column);
                    self.revisit_in_place(&key, true);
                    if let Some(view) = &mut self.source_view {
                        self.global_marks.source_landing(view);
                    }
                    return Ok(Follow::Shown);
                }
            }
        } else if let Some(receipt) = self.outstanding_source(&key) {
            let job = resume_buried_source(receipt, ResumeTarget::FileLink(link.clone()));
            return Ok(Follow::Open(OpenJob::resume(&link, job)));
        } else if let Some(buffer) = self.reuse(&key) {
            let (identity, payload) = buffer.split();
            let Buffer::Source(view) = payload else {
                self.buffers.bury(key, Provider::join(identity, payload));
                return Ok(Follow::Open(OpenJob::start(
                    link,
                    width,
                    height,
                    self.registry.clone(),
                )));
            };
            if let Some(job) = self.resume_source(
                Provider::join(identity, view),
                ResumeTarget::FileLink(link.clone()),
            ) {
                return Ok(Follow::Open(OpenJob::resume(&link, job)));
            }
        }
        Ok(Follow::Open(OpenJob::start(
            link,
            width,
            height,
            self.registry.clone(),
        )))
    }

    /// Show a source file an [`OpenJob`] opened for a followed link.
    /// Integration tests drive the real visit owner at their terminal geometry.
    #[cfg(test)]
    pub(super) fn finish_visit_for_test(&mut self, visit: Visit, width: usize, height: usize) {
        let mut slot = match visit {
            Visit::Shown => {
                if self.pending_source_open.as_ref().is_some_and(|job| {
                    matches!(job.request(), super::async_open::OpenRequest::Generated(_))
                }) {
                    self.finish_generated_for_test(width, height);
                }
                return;
            }
            Visit::Pending(pending) => Some(pending),
            Visit::Failed(_, error) => panic!("{error}"),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while slot.is_some() {
            if let Some(update) = self.poll_visit(&mut slot, super::ScreenSize { width, height }) {
                match update {
                    VisitUpdate::Returned { .. }
                    | VisitUpdate::Reloaded { installed: true }
                    | VisitUpdate::Retrying { .. }
                    | VisitUpdate::Killed { empty: false, .. } => {}
                    VisitUpdate::ReturnFailed(error) => panic!("{error}"),
                    _ => panic!("visit did not publish"),
                }
            }
            assert!(std::time::Instant::now() < deadline, "visit did not finish");
            std::thread::yield_now();
        }
    }

    /// Submit test-generated content through the same refresh transaction.
    #[cfg(test)]
    pub(super) fn refresh_generated_content_for_test(
        &mut self,
        content: crate::mode::GeneratedContent,
    ) {
        let (guard, work) = self.capture_generated_refresh().expect("shown document");
        let path = self.current_path.clone();
        self.start_generated(
            &path,
            self.major_mode(),
            Arc::new(super::entry_view::Retired::new(content.into())),
            GeneratedAction::Refresh(Box::new(guard)),
            Some(work),
            self.app.width,
            self.app.height,
        );
        self.finish_generated_for_test(self.app.width, self.app.height);
    }

    #[cfg(test)]
    pub(super) fn finish_generated_for_test(&mut self, width: usize, height: usize) {
        let ready = crate::test_fixtures::poll_until(|| self.poll_open_job(), "generated open");
        let opened = ready.result.expect("generated preparation");
        let (rendered, peers) = match &opened {
            Opened::Generated(prepared) => match &**prepared {
                GeneratedPrepared::Open { app, .. } => (app.view.clone(), Vec::new()),
                GeneratedPrepared::Refresh(reloaded) => {
                    let rendered = match &reloaded.primary {
                        Opened::Document(document) => document.buffer.payload().app.view.clone(),
                        _ => panic!("generated refresh prepared no document"),
                    };
                    let peers = reloaded
                        .peers
                        .iter()
                        .map(|peer| {
                            let Buffer::Document(document) = &peer.view else {
                                panic!("document peer");
                            };
                            (peer.reference, document.app.view.clone())
                        })
                        .collect::<Vec<_>>();
                    (rendered, peers)
                }
            },
            _ => panic!("generated preparation returned another open"),
        };
        assert!(matches!(
            self.finish_open(opened, width, height),
            Ok(Finished::Done(_))
        ));
        assert!(
            Arc::ptr_eq(&rendered, &self.app.view),
            "adoption must install the worker's rendered rows"
        );
        for (reference, rendered) in peers {
            let Buffer::Document(document) = &self.attached_window_mut(reference).unwrap().view
            else {
                panic!("document peer");
            };
            assert!(
                Arc::ptr_eq(&rendered, &document.app.view),
                "peer adoption must install the worker's rendered rows"
            );
        }
    }

    #[cfg(test)]
    pub(super) fn finish_source_open(&mut self, next: impl IntoSourceProvider) {
        let next = next.into_source_provider();
        let (width, height, _, _) = next.panel_geometry();
        if let Err(error) = self.finish_source_open_at(next, width, height, true) {
            self.echo(error.to_string());
        }
    }

    fn finish_source_open_at(
        &mut self,
        next: Provider<Box<SourceView>>,
        width: usize,
        height: usize,
        pulse: bool,
    ) -> io::Result<()> {
        let key = next.mark_key();
        if let Some(origin) = &next.resume_origin
            && !self.resume_runtime_applicable(next.runtime(), origin.active)
        {
            return Err(io::Error::other("Prepared buffer is no longer live"));
        }
        let next = next.map(Buffer::Source);
        if !self.installable(&next) {
            return Err(io::Error::other("Prepared buffer is no longer live"));
        }
        if self.source_view.is_some() && self.shows(&key) {
            self.leave_marks(true);
            match next {
                Provider::Provisional(p) => {
                    let Buffer::Source(view) = p.payload else {
                        unreachable!()
                    };
                    if self.major_mode() == view.major_mode()
                        && std::sync::Arc::ptr_eq(
                            self.source_view.as_ref().unwrap().buffer.resource(),
                            view.buffer.resource(),
                        )
                    {
                        self.source_view = Some(*view);
                        self.revisit_in_place(&key, true);
                    } else {
                        let next = self.mode_provider(Buffer::Source(view).into_owned(&key));
                        self.show(key, next);
                    }
                }
                other => self.show(key, other),
            }
        } else {
            self.switch_buffer(key, next, Leave::FORWARD);
        }
        if let Some(view) = &mut self.source_view {
            view.resize(width, height);
            if pulse {
                view.record_link_landing();
            } else {
                view.record_landing_mark();
            }
            self.global_marks.source_landing(view);
        }
        Ok(())
    }
}

fn file_resource_for_mode(
    resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
) -> Option<Arc<crate::resource::ResourceData>> {
    (resource.backing_path.is_some() && resource.revision.is_none() && !mode.is_special())
        .then_some(resource)
}

/// The parts of a buried document buffer that stay with the file picker
/// while it previews that buffer: the window holds the rest.
pub(super) struct PreviewedBuffer {
    pub(super) key: BufferKey,
    pub(super) source: Option<OutlineDocument>,
    pub(super) partial_zoom: bool,
    pub(super) fold_return: Option<FoldReturn>,
    theme_stage_generation: Option<u64>,
    expected_identity: super::buffer_store::IdentityWitness,
}

pub(super) struct JoinError {
    pub(super) rest: PreviewedBuffer,
    pub(super) parts: DisplayedParts,
}

impl PreviewedBuffer {
    pub(super) fn split(key: BufferKey, buffer: OwnedBuffer) -> (Self, DisplayedParts) {
        let (identity, buffer) = buffer.split();
        let mut rest = Self {
            key,
            source: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
            expected_identity: identity.witness(),
        };
        let parts = match buffer {
            Buffer::Document(document) => {
                rest.source = document.source;
                rest.partial_zoom = document.partial_zoom;
                rest.fold_return = document.fold_return;
                rest.theme_stage_generation = document.theme_stage_generation;
                DisplayedParts {
                    identity,
                    app: document.app,
                    source_view: None,
                    stage_rx: document.stage_rx,
                }
            }
            Buffer::Source(view) => {
                let app = App::placeholder(
                    &rest.key.0,
                    view.panel_geometry().0,
                    view.height,
                    // The source buffer's own session catalog.
                    view.buffer.runtime.catalog(),
                );
                DisplayedParts {
                    identity,
                    app,
                    source_view: Some(*view),
                    stage_rx: None,
                }
            }
        };
        (rest, parts)
    }

    pub(super) fn join(
        self,
        parts: DisplayedParts,
    ) -> Result<(BufferKey, OwnedBuffer), Box<JoinError>> {
        if !self.expected_identity.matches(&parts.identity) {
            return Err(Box::new(JoinError { rest: self, parts }));
        }
        let buffer = if let Some(view) = parts.source_view {
            Buffer::Source(Box::new(view))
        } else {
            Buffer::Document(Box::new(DocumentBuffer {
                app: parts.app,
                source: self.source,
                stage_rx: parts.stage_rx,
                partial_zoom: self.partial_zoom,
                fold_return: self.fold_return,
                theme_stage_generation: self.theme_stage_generation,
            }))
        };
        Ok((self.key, Provider::join(parts.identity, buffer)))
    }
}

impl Navigation {
    /// Accept a mark from the mark picker. The picker has put back what
    /// the window showed when it opened; `ring` is the global ring without
    /// the accepted mark, and `fresh` the mark's preview, if it showed the
    /// marked file.
    pub(super) fn accept_mark(
        &mut self,
        selected: FileMark,
        mut ring: Vec<FileMark>,
        fresh: Option<OwnedBuffer>,
        width: usize,
        height: usize,
    ) -> Visit {
        // The picker listed the origin's own marks; the ring now holds them.
        if matches!(
            self.location_target(),
            super::mark_ring::ReturnTarget::Resource
        ) {
            self.window_mut().clear_marks();
        }
        // Generated marks stay buffer-local, including frozen inspections.
        ring.retain(|saved| matches!(saved.target, super::mark_ring::ReturnTarget::Resource));
        self.global_marks.earlier_files = ring;
        let fresh = fresh.map(|mut buffer| {
            // Centre the mark in the view the picker panel no longer shares.
            buffer.view_mut().land_on_mark(&selected);
            buffer
        });
        self.visit_with(selected, Return::MarkRing, fresh, width, height)
    }

    /// Accept a buffer from the file picker, which has put back what the
    /// window showed when it opened: show `next` as `key`.
    pub(super) fn accept_picked(&mut self, key: BufferKey, next: impl IntoOwnedBuffer) -> bool {
        let launcher = self
            .app
            .entries
            .as_ref()
            .is_some_and(super::entry_view::EntryWindow::launcher_invocation);
        let landing = !self.is_virtual() && !self.registry.modes.mode_for(&key.0).is_generated();
        if !self.switch_buffer(key, next, Leave::FORWARD) {
            return false;
        }
        self.record_opening_witness();
        if launcher {
            self.launcher_accepted_root = Some(self.current_path.clone());
        }
        if landing {
            if let Some(view) = &mut self.source_view {
                view.record_landing_mark();
            } else {
                self.app.record_link_landing();
            }
        }
        true
    }

    pub(super) fn record_opening_witness(&mut self) {
        let Some(runtime) = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
        else {
            return;
        };
        let Some(resource) = self.visible_file_resource() else {
            return;
        };
        self.opening_witness = Some(super::file_monitor::Opening {
            window: self.selected_window_ref(),
            runtime,
            resource,
        });
    }

    pub(super) fn take_launcher_accepted_root(&mut self) -> Option<PathBuf> {
        self.launcher_accepted_root.take()
    }
}

/// How much of an Org or Markdown file a preview from its start renders;
/// the whole file is still read, since keeping the preview keeps it.
const PREVIEW_BYTES: usize = 64 * 1024;

/// Load the buffer a picker previews, at its landing, off the UI thread.
/// The one place a preview picks a view for a file: a source view, whose
/// rows are styled by the generic preview controller, or a document view.
pub(super) fn load_preview(permit: &WorkerPermit, request: &Request) -> Result<Buffer, String> {
    let mut buffer = if let Some(preparation) = &request.target.preparation {
        preparation.prepare(permit, request)
    } else {
        request.registry.load_buffer(
            permit,
            &request.target,
            request.width,
            request.height,
            Some(request.picker),
        )
    }?;
    buffer.configure_registry(request.registry.clone());
    Ok(buffer)
}

/// The shared loader for picker previews and offscreen startup buffers.
impl super::keymap::registry::Registry {
    pub(super) fn load_buffer(
        self: &Arc<Self>,
        permit: &WorkerPermit,
        target: &super::preview::Target,
        width: usize,
        height: usize,
        picker: Option<super::buffer::PickerRows>,
    ) -> Result<Buffer, String> {
        if target.text.is_none()
            && matches!(
                &target.landing,
                Landing::Mark(FileMark {
                    target: super::mark_ring::ReturnTarget::Retained(_),
                    ..
                })
            )
        {
            return Err("Retained buffer is no longer available".to_owned());
        }
        let path = &target.key.0;
        let link = FileLink {
            path: path.clone(),
            revision: target.key.1.clone(),
            line: None,
            search: None,
            column: None,
        };
        let envelope = if target.text.is_none() {
            Some(
                self.load_resource_envelope(&link, None, width)
                    .map_err(|error| error.to_string())?,
            )
        } else {
            None
        };
        self.load_buffer_from_input(
            permit,
            target,
            width,
            height,
            picker,
            PreviewInput {
                link,
                envelope,
                initial: None,
            },
        )
    }
}

struct PreviewInput {
    link: FileLink,
    envelope: Option<crate::loading::Envelope>,
    initial: Option<InitialTarget>,
}

/// Link companions use the ordinary preview loader with immutable snapshot
/// input and a link landing, without borrowing a displayed provider or folds.
pub(super) fn load_link_preview(
    permit: &WorkerPermit,
    request: &Request,
    link: FileLink,
    snapshot: Option<(Arc<crate::resource::ResourceData>, &'static MajorMode)>,
    initial: Option<InitialTarget>,
) -> Result<Buffer, String> {
    permit.check()?;
    let envelope = match snapshot {
        Some((resource, mode)) => crate::loading::Envelope {
            resource,
            mode,
            path: link.path.clone(),
            styled: None,
        },
        None => request
            .registry
            .load_resource_envelope(&link, None, request.width)
            .map_err(|error| error.to_string())?,
    };
    let target = super::preview::Target {
        key: (link.path.clone(), link.revision.clone()),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    request.registry.load_buffer_from_input(
        permit,
        &target,
        request.width,
        request.height,
        Some(request.picker),
        PreviewInput {
            link,
            envelope: Some(envelope),
            initial,
        },
    )
}

impl super::keymap::registry::Registry {
    fn load_buffer_from_input(
        self: &Arc<Self>,
        permit: &WorkerPermit,
        target: &super::preview::Target,
        width: usize,
        height: usize,
        picker: Option<super::buffer::PickerRows>,
        input: PreviewInput,
    ) -> Result<Buffer, String> {
        let path = &target.key.0;
        let PreviewInput {
            link,
            mut envelope,
            initial,
        } = input;
        let mode = envelope
            .as_ref()
            .map_or_else(|| self.modes.mode_for(path), |envelope| envelope.mode);
        let landing = if let Some(loaded) = &envelope {
            target.landing.resolve(path, &loaded.resource)?
        } else {
            target.landing.clone()
        };
        if target.text.is_none() && mode.document().is_none() {
            let mut link = link;
            if let Some(initial) = &initial {
                match initial {
                    InitialTarget::Jump(JumpTarget::Line(line)) => link.line = Some(*line),
                    InitialTarget::Jump(JumpTarget::Heading(heading)) => {
                        link.search = Some(format!("*{heading}"));
                    }
                    InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
                        link.search = Some(format!("#{anchor}"));
                    }
                    InitialTarget::Search(search) => link.search = Some(search.clone()),
                    InitialTarget::Source { .. } => {
                        return Err("source positions require startup resource proof".to_owned());
                    }
                    InitialTarget::Jump(JumpTarget::Id(_)) => {
                        return Err("Org ID landing requires a document mode".to_owned());
                    }
                }
            }
            let loaded = envelope.take().expect("loaded source envelope");
            let mut view = SourceView::from_resource_in(
                &link,
                mode,
                (width, height),
                picker,
                loaded.resource,
                &self.modes,
            )
            .map_err(|error| error.to_string())?;
            if let Landing::Mark(mark) = &landing {
                super::buffer::LandOnMark::land_on_mark(&mut view, mark);
            }
            permit.check()?;
            return Ok(Buffer::Source(Box::new(view)));
        }
        // A newer selection cancels this request; stop between stages.
        let contents = match &target.text {
            // A generated buffer's text is already its mode's projection.
            Some(text) => crate::document::Prepared {
                runtime: mode.create_runtime(path, &self.modes),
                document: OutlineDocument::from_generated(mode, (**text).clone())?,
            },
            None => {
                let loaded = envelope.take().expect("loaded document envelope");
                permit.check()?;
                OutlineDocument::prepare_resource(
                    mode,
                    loaded.resource,
                    path,
                    crate::document::Escapes::Dropped,
                    &self.modes,
                )
                .map_err(|error| error.to_string())?
            }
        };
        permit.check()?;
        let initial = match initial {
            Some(initial) => Some(initial),
            None if link.search.is_some() => link_target(
                &link,
                contents
                    .document
                    .resource()
                    .text()
                    .map_err(|error| error.to_string())?,
                &contents,
            )
            .map_err(|error| error.to_string())?,
            None => None,
        };
        let mut app = if let Some(initial) = initial {
            let mut app = App::from_prepared(&contents, path, width, height);
            land_on_link(&mut app, Some((&initial, true)), Some(""))
                .map_err(|error| error.to_string())?;
            app
        } else {
            match &landing {
                Landing::Mark(mark) => {
                    let mut mark = mark.clone();
                    if target.text.is_none() {
                        mark.mark = super::document_view::reload::rebase_saved_mark(
                            mark.mark,
                            &mark.path,
                            &contents.document,
                            permit,
                        )?;
                    }
                    super::mark_picker::preview_mark_with_runtime(
                        &mark,
                        &contents,
                        width,
                        height,
                        picker.map_or_default(|picker| picker.rows),
                        contents.runtime.clone(),
                    )
                }
                Landing::Start => {
                    if let Some(picker) = picker {
                        App::from_document_with_preview(
                            &contents.document,
                            path,
                            width,
                            height,
                            contents.runtime.clone(),
                            Some(picker),
                        )
                    } else {
                        let end = preview_end(&contents);
                        App::from_document_with_runtime(
                            &contents.section(0..end),
                            path,
                            width,
                            height,
                            contents.runtime.clone(),
                        )
                    }
                }
                Landing::End => {
                    let mut app = App::from_prepared(&contents, path, width, height);
                    app.set_picker(picker);
                    app.set_point_row(app.content_range().1.saturating_sub(1));
                    app.top = app
                        .cursor
                        .saturating_sub(app.viewport_height().saturating_sub(1));
                    app
                }
                Landing::Source(_) => {
                    return Err("Source landing requires a loaded resource".to_owned());
                }
            }
        };
        app.set_picker(picker);
        Ok(Buffer::Document(Box::new(DocumentBuffer {
            app,
            source: Some(contents.document),
            stage_rx: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        })))
    }
}

fn preview_end(contents: &str) -> usize {
    if contents.len() <= PREVIEW_BYTES {
        return contents.len();
    }
    let mut end = PREVIEW_BYTES;
    while !contents.is_char_boundary(end) {
        end -= 1;
    }
    contents[..end].rfind('\n').map_or(end, |index| index + 1)
}

/// Put point on a mark in a document buffer.
fn land_on_mark(app: &mut App, mark: Mark) -> bool {
    app.buffer.marks().push(mark);
    app.pop_mark()
}

/// Put point on a followed link's target in `app`, revealing it, and pulse
/// `pulse`. `target` is the target and whether `app` holds the whole file;
/// `Ok(false)` means `app` holds only part of it and the target lies outside
/// that part.
fn land_on_link(
    app: &mut App,
    target: Option<(&InitialTarget, bool)>,
    pulse: Option<&str>,
) -> io::Result<bool> {
    if let Some((target, whole)) = target {
        app.reveal_link_target(target);
        match app.apply_initial_target(target) {
            Ok(()) => app.widen_to_cursor(),
            Err(_) if !whole => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    if let Some(pulse) = pulse {
        app.pulse_link_target(pulse);
    }
    Ok(true)
}

/// The work of a followed document link, on a worker: everything that reads
/// the file, parses it, resolves the target or renders the buffer. A buried
/// buffer lands on the target without reading the file, unless a search
/// target needs its text.
fn open_return_document(
    context: &Arc<super::keymap::registry::Registry>,
    mark: FileMark,
    rebuild_identity: Option<ProviderIdentity>,
    width: usize,
    height: usize,
    to_mark: bool,
    permit: &WorkerPermit,
) -> Result<Opened, String> {
    let contents = context
        .file_mark_source(&mark)
        .map_err(|error| error.to_string())?;
    permit.check()?;
    // The buffer the mark was saved in is gone: carry it to this read.
    let landing = super::document_view::reload::rebase_saved_mark(
        mark.mark.clone(),
        &mark.path,
        &contents.document,
        permit,
    )?;
    let mut app = App::from_prepared(&contents, &mark.path, width, height);
    let contents = contents.document;
    permit.check()?;
    if !land_on_mark(&mut app, landing) && to_mark {
        return Err(MARK_LOST.to_owned());
    }
    if to_mark {
        app.pulse_current_line();
    }
    Ok(Opened::Document(Box::new(OpenedDocument {
        key: (mark.path.clone(), mark.revision.clone()),
        buffer: match rebuild_identity {
            Some(identity) => Provider::join(identity, DocumentBuffer::new(app, contents)),
            None => Provider::provisional(
                (mark.path, mark.revision).into(),
                DocumentBuffer::new(app, contents),
            ),
        },
        duplicate: None,
    })))
}

fn prepare_document(
    permit: &WorkerPermit,
    context: &Arc<super::keymap::registry::Registry>,
    link: FileLink,
    id: Option<IdGoal>,
    from: DocumentFrom,
    (width, height): (usize, usize),
    should_pulse: bool,
) -> Result<Opened, String> {
    let key = (link.path.clone(), link.revision.clone());
    let failed = |error: io::Error, buried: Option<Provider<Box<DocumentBuffer>>>| {
        Opened::Failed(Box::new(LinkFailure {
            error,
            buried: buried.map(|document| (key.clone(), document)),
        }))
    };
    let pulse = should_pulse.then(|| match &id {
        Some(goal) => format!("id:{}", goal.id),
        None => link.search.clone().unwrap_or_default(),
    });
    let wanted = id.as_ref().map(|goal| goal.id.as_str());
    let duplicate = id.as_ref().and_then(|goal| goal.duplicate.clone());
    let mut snapshot = None;
    let mut loaded = None;
    let buried = match from {
        DocumentFrom::Snapshot(resource, target) => {
            snapshot = Some((resource, target));
            None
        }
        DocumentFrom::Shown(expected) => {
            let loaded = context.load_document_goal(&link, wanted);
            permit.check()?;
            return Ok(match loaded {
                Ok((contents, target)) => Opened::Text(Box::new(LinkText {
                    expected,
                    path: link.path,
                    contents: contents.document,
                    target,
                    pulse,
                })),
                Err(error) => failed(error, None),
            });
        }
        DocumentFrom::Buried(document) => Some(document),
        DocumentFrom::Disk => None,
        DocumentFrom::Loaded(envelope) => {
            loaded = Some(envelope);
            None
        }
    };
    let mut rebuild_identity = None;
    if let Some(mut document) = buried {
        let reusable = document.app.buffer.resource().retained_file_is_usable(
            &link.path,
            link.revision.as_deref(),
            !document.partial_zoom
                && document.stage_rx.is_none()
                && document
                    .source
                    .as_ref()
                    .is_none_or(|source| !holds_part(&document.app, source)),
            permit,
        ) || (document.app.buffer.resource().backing_path.is_none()
            && document.app.buffer.major_mode().is_special());
        if !reusable {
            return prepare_document(
                permit,
                context,
                link,
                id,
                DocumentFrom::Disk,
                (width, height),
                should_pulse,
            );
        }
        match land_buried(
            &mut document,
            &link,
            wanted,
            pulse.as_deref(),
            &context.modes,
        ) {
            Ok(true) => {
                return Ok(Opened::Document(Box::new(OpenedDocument {
                    key,
                    buffer: document.map(|document| *document),
                    duplicate,
                })));
            }
            // The buffer holds only part of the file and the target lies
            // outside it: read the whole file below.
            Ok(false) => {}
            Err(error) => return Ok(failed(error, Some(document))),
        }
        permit.check()?;
        rebuild_identity = Some(document.split().0);
    }
    let (contents, target) = match snapshot {
        Some((resource, target)) => (
            OutlineDocument::prepare_resource(
                crate::mode::mode_for_resource_in(&context.modes, &link.path, &resource)
                    .map_err(|error| error.to_string())?,
                resource,
                &link.path,
                crate::document::Escapes::Dropped,
                &context.modes,
            )?,
            Some(target),
        ),
        None => match loaded.map_or_else(
            || context.load_document_goal(&link, wanted),
            |envelope| document_goal_from_envelope(&link, wanted, envelope, &context.modes),
        ) {
            Ok(loaded) => loaded,
            Err(error) => return Ok(failed(error, None)),
        },
    };
    permit.check()?;
    let mut app = App::from_prepared(&contents, &link.path, width, height);
    let contents = contents.document;
    permit.check()?;
    if let Err(error) = land_on_link(
        &mut app,
        target.as_ref().map(|t| (t, true)),
        pulse.as_deref(),
    ) {
        return Ok(failed(error, None));
    }
    Ok(Opened::Document(Box::new(OpenedDocument {
        buffer: match rebuild_identity {
            Some(identity) => Provider::join(identity, DocumentBuffer::new(app, contents)),
            None => Provider::provisional(key.clone().into(), DocumentBuffer::new(app, contents)),
        },
        key,
        duplicate,
    })))
}

/// Land a link in a buried document buffer. The file is read only for a
/// search target, whose Markdown anchors are found in the raw text.
fn land_buried(
    document: &mut DocumentBuffer,
    link: &FileLink,
    id: Option<&str>,
    pulse: Option<&str>,
    catalog: &Arc<pere_core::mode::Catalog>,
) -> io::Result<bool> {
    let DocumentBuffer {
        app,
        source,
        partial_zoom,
        ..
    } = document;
    // The startup document keeps no source; it holds the whole file unless
    // `--zoom` cut it down.
    let whole = source
        .as_ref()
        .map_or(!*partial_zoom, |source| !holds_part(app, source));
    let target = match (id, &link.search) {
        (Some(id), _) => Some(InitialTarget::Jump(JumpTarget::Id(id.to_owned()))),
        (None, _) if link.line.is_some() || link.search.is_some() => {
            let raw = app
                .buffer
                .resource()
                .text()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            match source {
                Some(source) => link_target(link, raw, source)?,
                None => {
                    let source = OutlineDocument::from_resource_with(
                        app.buffer.major_mode(),
                        crate::resource::ResourceData::from_file(
                            raw.as_bytes().to_vec(),
                            None,
                            &link.path,
                        ),
                        &link.path,
                        crate::document::Escapes::Dropped,
                        catalog,
                    )
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    link_target(link, raw, &source)?
                }
            }
        }
        (None, _) => None,
    };
    land_on_link(app, target.as_ref().map(|t| (t, whole)), pulse)
}

/// The Org or Markdown file a link names, as its mode's document, and where
/// the link lands in it: the Org ID `id`, else the link's line or search target.
impl super::keymap::registry::Registry {
    pub(super) fn load_document_goal(
        self: &Arc<Self>,
        link: &FileLink,
        id: Option<&str>,
    ) -> io::Result<(crate::document::Prepared, Option<InitialTarget>)> {
        document_goal_from_envelope(
            link,
            id,
            self.load_resource_envelope(link, None, 120)?,
            &self.modes,
        )
    }
}
#[cfg(test)]
pub(super) fn load_document_goal(
    link: &FileLink,
    id: Option<&str>,
) -> io::Result<(crate::document::Prepared, Option<InitialTarget>)> {
    Arc::new(super::keymap::registry::Registry::default()).load_document_goal(link, id)
}

fn document_goal_from_envelope(
    link: &FileLink,
    id: Option<&str>,
    envelope: crate::loading::Envelope,
    catalog: &Arc<pere_core::mode::Catalog>,
) -> io::Result<(crate::document::Prepared, Option<InitialTarget>)> {
    let resource = envelope.resource;
    let source = OutlineDocument::prepare_resource(
        envelope.mode,
        resource.clone(),
        &link.path,
        crate::document::Escapes::Dropped,
        catalog,
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let raw = resource
        .text()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let target = match id {
        Some(id) => Some(InitialTarget::Jump(JumpTarget::Id(id.to_owned()))),
        None => link_target(link, raw, &source)?,
    };
    Ok((source, target))
}

/// Resolve a link's search target in the file `raw` whose document is
/// `source`. The mode's own anchors (Markdown heading slugs) come first,
/// then the Org search in the projected text.
fn link_target(
    link: &FileLink,
    raw: &str,
    source: &OutlineDocument,
) -> io::Result<Option<InitialTarget>> {
    if let Some(line) = link.line {
        return Ok(Some(InitialTarget::Jump(JumpTarget::Line(line))));
    }
    let Some(search) = &link.search else {
        return Ok(None);
    };
    let anchor = source
        .mode()
        .document()
        .and_then(|document| document.anchor_line(raw, search));
    Ok(Some(anchor.map_or_else(
        || org_file_search_target(source, &link.path, search),
        |line| Ok(InitialTarget::Jump(JumpTarget::Line(line))),
    )?))
}

/// Resolve provider destinations and selectors without adopting their buffers.
pub(super) fn resolve_resource_link(
    permit: &WorkerPermit,
    client: &crate::frontend::Client,
    uri: &str,
    target: &str,
    revision: Option<String>,
    search: Option<String>,
    line: Option<usize>,
) -> Result<FileLink, String> {
    let answer = client
        .resolve(permit, uri, target)
        .map_err(|error| error.to_string())?;
    let canonical = answer["uri"].as_str().ok_or("resolve omitted URI")?;
    let path = if let Some(path) = canonical.strip_prefix("file:") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("resolved file path is not absolute".into());
        }
        path
    } else {
        crate::frontend::virtual_path(canonical).map_err(|error| error.to_string())?
    };
    let selected = &answer["target"];
    let search = search
        .or_else(|| selected["id"].as_str().map(|id| format!("id:{id}")))
        .or_else(|| {
            selected["heading"]
                .as_str()
                .map(|heading| format!("*{heading}"))
        })
        .or_else(|| selected["anchor"].as_str().map(str::to_owned));
    Ok(FileLink {
        path,
        revision: revision.or_else(|| answer["revision"].as_str().map(str::to_owned)),
        line: line.or_else(|| {
            selected["line"]
                .as_u64()
                .and_then(|line| usize::try_from(line).ok())
        }),
        search,
        column: None,
    })
}

/// Find the file below `root` that holds the Org ID `id`, for the `id:`
/// link being followed; the search runs under the job's deadline.
pub(super) fn lookup_id(
    permit: &WorkerPermit,
    root: &Path,
    id: &str,
    catalog: &pere_core::mode::Catalog,
) -> Result<Opened, String> {
    let target = InitialTarget::Jump(JumpTarget::Id(id.to_owned()));
    let found = resolve_input_path(root, Some(&target), catalog);
    permit.check()?;
    Ok(match found {
        Ok(resolved) => Opened::Found(Box::new(FoundId {
            resolved,
            id: id.to_owned(),
        })),
        Err(error) => Opened::Failed(Box::new(LinkFailure {
            error,
            buried: None,
        })),
    })
}

#[cfg(test)]
mod tests;

impl super::keymap::registry::Registry {
    /// Resource validation happens on the mode preparation worker.
    fn resource_for_mode_worker(
        self: &Arc<Self>,
        permit: &WorkerPermit,
        link: &FileLink,
        captured: Option<(
            Arc<crate::resource::ResourceData>,
            Option<std::time::SystemTime>,
        )>,
    ) -> Result<Arc<crate::resource::ResourceData>, String> {
        if let Some((resource, _)) = captured
            && super::async_open::captured_resource_is_usable(link, &resource, permit)
        {
            return Ok(resource);
        }
        self.load_buffer_resource(link, self.modes.mode_for(&link.path), 120)
            .map(|(resource, _)| resource)
            .map_err(|error| error.to_string())
    }
}
