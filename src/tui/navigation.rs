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
use crate::target_selection::org_file_search_target;
pub(super) use reload::ReloadGuard;

use super::buffer_store::{
    BufferId, BufferStore, Provider, ProviderIdentity, Provisional, ResourceKey,
};
#[cfg(test)]
use super::file_link_bytes;
use super::keymap::Command;
use super::{
    async_open::{
        prepared_source, resume_buried_source, OpenJob, ResumeTarget, SourceJob, SourceReceipt,
        WorkerJob, WorkerPermit,
    },
    buffer::{PickerPanel, PreviewView},
    display_home_path, file_location,
    mark_picker::{file_mark_source, spawn_full_mark_view_with_runtime},
    motion::PointMotion,
    preview::{Landing, Request},
    App, FileLink, FileMark, FoldReturn, GlobalMarkRing, Mark, SourceMark, SourceView, ViewMode,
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
use crate::mode::{mode_for, MajorMode, SessionData};
use crate::paths::{resolve_input_path, DuplicateId, Resolved};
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
        let theme = super::faces::generation();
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
        let stage_rx = holds_part(&app, &source).then(|| {
            let loaded = if app.source_byte_base == 0 {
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
        });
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
    app.source_byte_base != 0 || app.source.len() != source.len()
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

struct Buried {
    key: BufferKey,
    buffer: OwnedBuffer,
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
        use super::buffer::PresentedLinks;
        match self {
            Self::Document(document) => document.app.presented_link(mouse, layout, target),
            Self::Source(view) => view.presented_link(mouse, layout, target),
        }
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
            Buffer::Source(view) => view.major_mode,
        }
    }

    pub(super) fn resource_data(&self) -> std::sync::Arc<crate::resource::ResourceData> {
        match self {
            Self::Document(document) => document.app.buffer.resource().clone(),
            Self::Source(view) => view.buffer.resource.clone(),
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
                let layout = document.app.frame_layout();
                let entries_changed = document.app.entries.as_mut().is_some_and(|entries| {
                    entries.set_preview_frame_interval(interval);
                    entries.fit(layout);
                    entries.poll()
                });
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
                        || document.app.theme_generation != super::faces::generation()))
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
        use super::preparation::{advance_stage, release_failed_stage, StageStep};
        match self {
            Buffer::Document(document) => {
                let theme = super::faces::generation();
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
                        if document.app.theme_generation == super::faces::generation() {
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
        match self {
            Buffer::Document(document) => {
                document.app.waiting_for_code_highlighting()
                    || document.app.link_preview_waiting()
                    || document
                        .app
                        .entries
                        .as_ref()
                        .is_some_and(super::entry_view::EntryWindow::waiting)
            }
            Buffer::Source(view) => view.waiting(),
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
        match self {
            Buffer::Document(document) => &mut document.app,
            Buffer::Source(view) => &mut **view,
        }
    }

    /// The view's link hover, for a window other than the selected one.
    pub(super) fn link_hover(&mut self) -> &mut dyn super::buffer::LinkHover {
        match self {
            Buffer::Document(document) => &mut document.app,
            Buffer::Source(view) => &mut **view,
        }
    }

    /// The hovered link's echoed target, if the view hovers one.
    pub(super) fn link_hover_echo(&self) -> Option<&str> {
        use super::buffer::LinkHover;
        match self {
            Buffer::Document(document) => document.app.link_hover_echo(),
            Buffer::Source(view) => view.link_hover_echo(),
        }
    }

    pub(super) fn view(&self) -> &dyn PreviewView {
        match self {
            Self::Document(document) => &document.app,
            Self::Source(view) => &**view,
        }
    }
    /// The view the buffer shows, through the interfaces every view shares.
    pub(super) fn view_mut(&mut self) -> &mut dyn PreviewView {
        match self {
            Buffer::Document(document) => &mut document.app,
            Buffer::Source(view) => &mut **view,
        }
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
    fn is_memory_only(&self) -> bool {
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
        let mut buffer = buffer.into_owned(&key);
        // A buried buffer keeps its view state and source syntax checkpoints.
        // Highlighting stops and rendered rows go; returning reuses the parse.
        if !matches!(buffer, Provider::Returned(_)) {
            buffer.view_mut().pause_highlighting();
        }
        self.buried.retain(|entry| entry.key != key);
        let capacity = MAX_BURIED.saturating_sub(self.recovering.len());
        if capacity == 0 {
            return;
        }
        while self.buried.len() >= capacity {
            self.buried.remove(0);
        }
        self.buried.push(Buried { key, buffer });
    }

    /// Extract retained state without probing the filesystem. The existing
    /// preparation worker validates its captured resource before publication.
    pub(super) fn take(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        let index = self.buried.iter().position(|entry| entry.key == *key)?;
        Some(self.buried.remove(index).buffer)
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
    /// A source view with the rows on screen highlighted.
    Source(Provider<Box<SourceView>>),
    /// A document buffer that already lands on the link or mark, for `key`.
    Document(Box<OpenedDocument>),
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
        Self::Resolved(Box::new(ResolvedResource { link, envelope }))
    }

    pub(super) fn source(view: SourceView) -> Self {
        let key = view.mark_key();
        Self::Source(Provider::provisional(key.into(), Box::new(view)))
    }
    #[cfg(test)]
    pub(super) fn into_source(self) -> SourceView {
        match self {
            Opened::Source(view) => *view.split().1,
            Opened::Reload(reloaded) => reloaded.primary.into_source(),
            _ => panic!("the job opened no source view"),
        }
    }
}

pub(super) struct ResolvedResource {
    pub(super) link: FileLink,
    envelope: crate::loading::Envelope,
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

/// A followed link's file text and where the link lands in it.
pub(super) struct LinkText {
    expected: super::buffer_store::IdentityWitness,
    path: PathBuf,
    contents: OutlineDocument,
    target: Option<InitialTarget>,
    pulse: String,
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
    providers: Vec<OwnedBuffer>,
    views: Vec<Buffer>,
}
type DeferredDisposal = super::entry_view::Retirement<DetachedBuffers>;

pub(super) struct Navigation {
    /// Mutations awaiting the frame-owned ordered collectors.
    pub(super) optional_dirty: u32,
    /// Provider deadline captured only after admitted collection.
    pub(super) mode_poll_due: Option<std::time::Instant>,
    /// Startup pane identity, used only for explicit client refresh.
    pub(super) tmux_pane: Option<std::ffi::OsString>,
    /// Explicit startup defaults for newly admitted source interpretations.
    pub(super) source_layout: super::line_wrap::Defaults,
    /// Launch-only source admission, before ordinary navigation is enabled.
    pub(super) pending_initial_source: Option<WorkerJob<SourceView>>,
    /// Extra CLI buffers admitted after the first successful presentation.
    pub(super) startup_buffers: Option<StartupBuffers>,
    /// One opt-in provisional entry preparation; no live window is cached.
    pub(super) entry_prefetch: super::entry_view::speculative::SpeculativeOpen,
    /// The existing single latest-open slot; parked windows do not own jobs.
    pub(super) pending_source_open: Option<OpenJob>,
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
    /// The file on screen: the source file when `source_view` is shown.
    pub(super) current_path: PathBuf,
    pub(super) current_revision: Option<String>,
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
    generated_at: HashMap<PathBuf, u64>,
    /// `core/survey-mode` toggles by buffer and a write's pending landing.
    pub(super) survey: super::survey::SurveyState,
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
            let mut seen = HashSet::from([first]);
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
                    for path in paths.iter().filter_map(|path| path.as_ref().ok()) {
                        nav.reserve_background(path);
                    }
                    self.queue = paths.into();
                    return Some(StartupUpdate::Reserved);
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
            self.active = Some((
                path,
                WorkerJob::spawn("startup-buffer", move |permit| {
                    let mut buffer = load_buffer(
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
        Some(StartupUpdate::Finished(std::mem::take(&mut self.opened)))
    }
}

/// A width-aware startup message. Names are sanitized at this boundary and
/// counted in terminal cells; the shared echo renderer handles tiny widths.
pub(super) fn startup_notice(paths: &[PathBuf], width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut message = "other files opened in bg".to_owned();
    for path in paths {
        let name = ov_text::sanitize_label_owned(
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

/// Special buffers whose text the session generates, such as `*log*`.
/// They are dropped when left and generated again when shown.
fn is_generated(path: &Path) -> bool {
    mode_for(path).is_generated()
}

/// Rebuilds a shown generated buffer from the text `generate` makes. Point
/// at the last line follows the new tail, as in Emacs's `*Messages*`;
/// elsewhere it keeps its row. Folds are kept while the old text is still a
/// prefix of the new (nothing was dropped from its start). A search, the
/// tree, help or narrowing is left alone, and the refresh waits for it to
/// end, without generating: returns whether the buffer was rebuilt.
pub(super) fn refresh_generated_view(
    app: &mut App,
    generate: impl FnOnce() -> crate::mode::GeneratedContent,
) -> bool {
    if !matches!(app.mode, ViewMode::Contents) || app.narrowed_to.is_some() {
        return false;
    }
    let source = match OutlineDocument::from_generated(app.buffer.major_mode(), generate()) {
        Ok(source) => source,
        Err(error) => {
            app.echo_message = Some(error.into());
            return false;
        }
    };
    let folded = if source.starts_with(&*app.source) {
        std::mem::take(&mut app.folded)
    } else {
        Folds::new()
    };
    let at_tail = app.cursor + 1 >= app.content_range().1;
    let (cursor, top) = (app.cursor, app.top);
    let mut next = App::with_literals(
        source.clone(),
        app.buffer.runtime().clone(),
        app.buffer.path(),
        app.width,
        app.height,
        app.show_drawers,
        folded,
    );
    if at_tail {
        next.show_tail();
    } else {
        let last = next.content_range().1.saturating_sub(1);
        next.set_point_row(cursor.min(last));
        next.top = next.clamp_top(top);
    }
    // The same buffer stays in the window, so its message stays too: a
    // prompt raised in `*log*` adds an entry, and the refresh that shows it
    // must not wipe the prompt off the echo area.
    next.echo_message = app.echo_message.take();
    app.carry_current_line(&mut next);
    app.carry_window_state(&mut next);
    // An explicit inspection belongs to the replaced snapshot; its companion
    // is not carried, so the space it reserved closes with it.
    if app.explicit_preview() {
        next.link_preview_space = super::window::LinkPreviewSpace::Disabled;
    }
    *app = next;
    true
}

fn mark_key(mark: &FileMark) -> BufferKey {
    (mark.path.clone(), mark.revision.clone())
}

fn marks_key(mark: &FileMark, key: &BufferKey) -> bool {
    mark.path == key.0 && mark.revision == key.1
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
        self.source_view.as_ref().map_or_else(
            || {
                (self.app.search().is_some() || self.app.tree_search().is_some())
                    .then_some(super::keymap::Mode::Minibuffer)
            },
            |view| view.input_mode(),
        )
    }
    #[cfg(test)]
    pub(super) fn new(
        app: App,
        stage_rx: Option<super::preparation::StageSlot>,
        partial_zoom: bool,
        current_path: PathBuf,
    ) -> Self {
        Self::new_initial(app, stage_rx, partial_zoom, current_path, false)
    }

    pub(super) fn new_initial(
        app: App,
        stage_rx: Option<super::preparation::StageSlot>,
        partial_zoom: bool,
        current_path: PathBuf,
        source_pending: bool,
    ) -> Self {
        Self::new_resource(
            app,
            stage_rx,
            partial_zoom,
            (current_path, None),
            source_pending,
        )
    }

    pub(super) fn new_resource(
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
        let mut nav = Self {
            optional_dirty: super::frame_state::MODE_UPDATE_DIRTY
                | super::frame_state::FILE_SUBSCRIPTION_DIRTY
                | super::frame_state::DISK_CONTEXT_DIRTY,
            mode_poll_due: None,
            tmux_pane: None,
            source_layout: super::line_wrap::Defaults::default(),
            pending_initial_source: None,
            startup_buffers: None,
            entry_prefetch: super::entry_view::speculative::SpeculativeOpen::new(false),
            pending_source_open: None,
            store,
            primary: WindowState {
                selected_id,
                ..WindowState::default()
            },
            selected: super::window::WindowRef::PRIMARY,
            attached_windows: rustc_hash::FxHashMap::default(),
            displayed_identity: Some(displayed_identity),
            app,
            source_view: None,
            current_path,
            current_revision,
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

    fn reserve_background(&mut self, path: &Path) {
        let key = (path.to_owned(), None);
        if !self.window_buffers.contains(&key) {
            self.window_buffers.push_oldest(FileMark::source(
                path,
                None,
                SourceMark {
                    exact: None,
                    line: 1,
                    column: 1,
                    screen_offset: 0,
                },
            ));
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

    /// A generated buffer on screen follows its data: its mode's generator
    /// makes its text again when the session data it reads changed since
    /// the text was made. A picker's preview of one in the window is left
    /// alone: it is not the window's buffer, and the picker made its text.
    /// Returns whether the screen changed.
    pub(super) fn refresh_generated(&mut self, session: &SessionData) -> bool {
        if self.source_view.is_some() || self.app.buffer.path() != self.current_path {
            return false;
        }
        let Some(generator) = self.major_mode().generator() else {
            return false;
        };
        let version = generator.version(session);
        if self.generated_at.get(&self.current_path) == Some(&version)
            || !refresh_generated_view(&mut self.app, || generator.content(session))
        {
            return false;
        }
        // The refreshed view and its retained whole source must name one
        // immutable revision. Otherwise bury/return mistakes the new view for
        // a partial projection of the previous generated snapshot.
        let source = self.app.buffer.prepared_document().clone();
        if let Some(runtime) = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
        {
            self.store
                .admit_resource(runtime, source.resource().clone())
                .expect("shown generated runtime remains available");
        }
        self.stage_rx = None;
        self.partial_zoom = false;
        self.fold_return = None;
        self.switched_source = Some(source);
        self.rebind_attached_windows();
        self.generated_at.insert(self.current_path.clone(), version);
        true
    }

    /// Record that the generated buffer at `path` was just made from data
    /// at `version`, so a refresh once it is shown makes it again only when
    /// its data changed after that.
    pub(super) fn note_generated(&mut self, path: &Path, version: u64) {
        self.generated_at.insert(path.to_owned(), version);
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
            .map_or(self.app.buffer.major_mode(), |view| view.major_mode)
    }

    pub(super) fn key(&self) -> BufferKey {
        match self
            .selected_id
            .and_then(|id| self.store.resource_snapshot(id))
        {
            Some(key) => (key.0.clone(), key.1.clone()),
            None => (self.current_path.clone(), self.current_revision.clone()),
        }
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

    /// The view on screen: the source view, or else the document.
    pub(super) fn window(&self) -> &dyn PreviewView {
        match &self.source_view {
            Some(view) => view,
            None => &self.app,
        }
    }

    /// The view on screen, to change it.
    pub(super) fn window_mut(&mut self) -> &mut dyn PreviewView {
        self.refresh_buffer_state();
        match &mut self.source_view {
            Some(view) => view,
            None => &mut self.app,
        }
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

    pub(super) fn shows(&self, key: &BufferKey) -> bool {
        match self
            .selected_id
            .and_then(|id| self.store.resource_snapshot(id))
        {
            Some(selected) => selected.0 == key.0 && selected.1 == key.1,
            None => self.current_path == key.0 && self.current_revision == key.1,
        }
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
        if self.is_virtual() && self.major_mode().generator().is_none() {
            if let Some(runtime) = self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
            {
                return super::mark_ring::ReturnTarget::Retained(runtime.buffer);
            }
        }
        super::mark_ring::ReturnTarget::Resource
    }

    pub(super) fn entry_prefetch_key(
        &self,
        size: super::ScreenSize,
    ) -> Option<super::entry_view::speculative::Key> {
        if self.pending_initial_source.is_some() || self.app.entries.is_some() {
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
            provider: crate::mode::launcher_mode(),
            window: self.selected_window_ref(),
            size,
            theme: super::faces::generation(),
        })
    }

    /// Successful presentation is the only speculative startup admission point.
    /// Repeated frames compare copy-only owner keys before capturing inputs.
    pub(super) fn after_entry_present(&mut self, size: super::ScreenSize) {
        self.disposal.after_present();
        if !self.entry_prefetch.enabled() {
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
        self.entry_prefetch.prepare(key, move |permit| {
            super::entry_view::prepare_speculative_project(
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
        // The buffer's mode, not the window's: a picker preview may be on
        // screen in its place.
        mode_for(&self.current_path).is_transient()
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
                &self.current_path,
                self.current_revision.as_deref(),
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
        let placeholder = App::placeholder(&self.current_path, self.app.width, self.app.height);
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
                    && app.theme_generation != super::faces::generation())
                .then_some(super::faces::generation()),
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
            assert_eq!(
                self.store.resource(id),
                Ok(&ResourceKey(key.0.clone(), key.1.clone())),
                "installed resource matches its registered identity"
            );
        }
        let placeholder = matches!(payload, Buffer::Source(_))
            .then(|| App::placeholder(&key.0, self.app.width, self.app.height));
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
                |view| view.buffer.resource.clone(),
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
            self.app.set_revision(self.current_revision.as_deref());
            self.app.picker_rows = None;
        }
        if let Some(view) = &mut self.source_view {
            view.commit_worker_view();
            view.resume_highlighting();
        } else if !self.partial_zoom && self.stage_rx.is_none() {
            if let Some(source) = self
                .switched_source
                .as_ref()
                .filter(|source| holds_part(&self.app, source))
            {
                let loaded = if self.app.source_byte_base == 0 {
                    self.app.source.len()
                } else {
                    0
                };
                self.app.loading = Some((loaded, source.len()));
                self.stage_rx = Some(spawn_full_mark_view_with_runtime(
                    source.clone(),
                    self.current_path.clone(),
                    self.app.width,
                    self.app.height,
                    self.app.buffer.runtime().clone(),
                ));
                self.fold_return = None;
            }
        }
        self.rebind_attached_windows();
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
        if let Some(mut next) = self.mode_views.take(&key) {
            if next.major_mode() == mode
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
            |view| view.resource.clone(),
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

    /// Resource validation happens on the mode preparation worker.
    fn resource_for_mode_worker(
        permit: &WorkerPermit,
        link: &FileLink,
        captured: Option<(
            Arc<crate::resource::ResourceData>,
            Option<std::time::SystemTime>,
        )>,
    ) -> Result<Arc<crate::resource::ResourceData>, String> {
        if let Some((resource, _)) = captured {
            if super::async_open::captured_resource_is_usable(link, &resource, permit) {
                return Ok(resource);
            }
        }
        super::load_buffer_resource(link, mode_for(&link.path), 120)
            .map(|(resource, _)| resource)
            .map_err(|error| error.to_string())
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
            let job = prepared_source(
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
        let job = WorkerJob::spawn_waking("Prepare major mode", move |permit| {
            permit.check()?;
            let resource = Self::resource_for_mode_worker(permit, &link, captured)?;
            let prepared = OutlineDocument::prepare_resource(
                mode,
                resource,
                &link.path,
                crate::document::Escapes::Dropped,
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
        if returned {
            if let Some(entry) = self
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
                if let Buffer::Source(view) = &mut *entry.buffer {
                    if publish {
                        view.commit_worker_view();
                    }
                }
                entry.buffer.view_mut().pause_highlighting();
                self.buffers.buried.insert(index, entry);
            }
        }
    }

    fn installable(&mut self, provider: &OwnedBuffer) -> bool {
        match provider {
            Provider::Returned(p) => self.store.validate_return(p).is_ok(),
            Provider::Registered(p) => {
                self.store.validate(p.lease.runtime()) == Ok(super::buffer_store::Availability::Ui)
            }
            Provider::Provisional(_) => true,
        }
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
        let ephemeral = self.major_mode().closes_on_departure();
        let left = (!leave.kill && !self.shows_transient() && !ephemeral).then(|| self.location());
        if leave.history {
            if let Some(location) = &left {
                self.remember(location.clone());
            }
        }
        self.leave_marks(leave.point);
        let killed = leave.kill.then(|| self.key());
        if let Some((key, mut buffer)) = self.take_shown() {
            if leave.kill {
                buffer.cancel_for_retirement();
                self.disposal.pending().providers.push(buffer);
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
        if mode_for(&saved.path).generator().is_some() && !self.buffers.contains(&mark_key(&saved))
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
    /// there. The text is in memory, so the window switches at once, with no
    /// pending visit and no intermediate frame. Already on it, the window
    /// stays, as Emacs's `view-echo-area-messages` does.
    pub(super) fn open_generated(
        &mut self,
        path: &Path,
        session: &SessionData,
        width: usize,
        height: usize,
    ) {
        if self.current_path == path {
            return;
        }
        drop(self.buffers.take(&(path.to_owned(), None)));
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
        width: usize,
        height: usize,
    ) {
        super::interaction_context::requested_destination(path);
        let mode = mode_for(path);
        let Some(generator) = mode.generator() else {
            return;
        };
        let version = generator.version(session);
        let contents = match OutlineDocument::from_generated(mode, generator.content(session)) {
            Ok(contents) => contents,
            Err(error) => {
                self.echo(error);
                return;
            }
        };
        self.generated_at.insert(path.to_owned(), version);
        let mut app = App::from_document(&contents, path, width, height);
        if !mark.is_some_and(|mark| land_on_mark(&mut app, mark)) && generator.opens_at_end() {
            app.set_point_row(app.content_range().1.saturating_sub(1));
            app.keep_point_visible();
        }
        self.switch_buffer(
            (path.to_owned(), None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, contents))),
            leave,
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
        let receipt = SourceReceipt::new(view, self.buffers.returns_pending.clone(), active);
        self.buffers.recovering.push(receipt.clone());
        while self.buffers.buried.len() + self.buffers.recovering.len() > MAX_BURIED {
            self.buffers.buried.remove(0);
        }
        Some(resume_buried_source(receipt, target))
    }

    /// The buffer buried for `key`, exactly as it was left.
    pub(super) fn reuse(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        let Some(provider) = self.buffers.take(key) else {
            return self.reuse_attached_buffer(key);
        };
        if provider
            .runtime()
            .is_some_and(|runtime| !self.store.resource_applicable(runtime))
        {
            drop(provider);
            return self.reuse_attached_buffer(key);
        }
        let provider = self.admit_provider(provider);
        let runtime = provider.runtime().unwrap();
        let id = runtime.buffer;
        if self
            .attached_windows
            .values()
            .any(|window| window.state.selected_id == Some(id))
            && self.store.active_runtime(id) != Some(runtime)
        {
            drop(provider);
            return self.reuse_attached_buffer(key);
        }
        match self.store.canonical(&key.clone().into()) {
            Some(canonical) if canonical != id => {
                self.buffers.bury(key.clone(), provider);
                None
            }
            None => {
                self.store
                    .set_canonical(id)
                    .expect("retained admission is live");
                Some(provider)
            }
            Some(_) => Some(provider),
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
                        let job = WorkerJob::spawn_waking("Document return", move |permit| {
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
                                    mark,
                                    Some(identity),
                                    width,
                                    height,
                                    to_mark,
                                    permit,
                                );
                            }
                            // Keep the old envelope until fresh preparation succeeds or fails.
                            let result =
                                open_return_document(mark, None, width, height, to_mark, permit);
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
        if mode_for(&saved.path).document().is_none() {
            let link = FileLink {
                path: saved.path.clone(),
                revision: saved.revision.clone(),
                line: None,
                search: None,
                column: None,
            };
            let mode = mode_for(&link.path);
            let job = prepared_source(link, mode, saved.source_mark(), width, height, None, None);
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
        let job = WorkerJob::spawn_waking("Document open", move |permit| {
            open_return_document(mark, rebuild_identity, width, height, to_mark, permit)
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
        if let Some(id) = self.store.canonical(&key.clone().into()) {
            for window in self
                .attached_windows
                .values()
                .filter(|window| window.state.selected_id == Some(id))
            {
                window.view.mode_runtime_owner().retire_runtime();
            }
            // Windows that showed it stay; the next buffer shown adopts them.
            let _ = self.store.kill(id);
            self.survey.forget_buffer(id);
        }
        for list in [&mut self.buffers, &mut self.mode_views] {
            if let Some(index) = list.buried.iter().position(|entry| &entry.key == key) {
                let mut buffer = list.buried.remove(index).buffer;
                buffer.cancel_for_retirement();
                self.disposal.pending().providers.push(buffer);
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
            let placeholder = App::placeholder(&self.current_path, width, height);
            let mut empty =
                Self::new_initial(placeholder, None, false, self.current_path.clone(), false);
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
        if let Some(origin) = &view.resume_origin {
            if !self.resume_runtime_applicable(view.runtime(), origin.active) {
                return;
            }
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
        if route == Return::MarkRing {
            if let Buffer::Source(view) = provider.payload_mut() {
                view.pulse_current_line();
            }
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
        OpenJob::spawn(uri.clone(), "Resource resolution", move |permit| {
            let client = crate::frontend::active().ok_or("controller disconnected")?;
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
            let envelope = super::load_resource_envelope(&link, None, width)
                .map_err(|error| error.to_string())?;
            let link = FileLink {
                path: envelope.path.clone(),
                ..link
            };
            Ok(Opened::Resolved(Box::new(ResolvedResource {
                link,
                envelope,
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
        OpenJob::spawn(
            display_home_path(&link.path),
            "Document snapshot open",
            move |permit| {
                prepare_document(
                    permit,
                    link,
                    None,
                    DocumentFrom::Snapshot(snapshot.resource.clone(), target),
                    width,
                    height,
                )
            },
        )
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
        envelope: Option<crate::loading::Envelope>,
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
        let from = match (from, envelope) {
            (DocumentFrom::Disk, Some(envelope)) => DocumentFrom::Loaded(envelope),
            (from, _) => from,
        };
        OpenJob::spawn(
            display_home_path(&link.path),
            "Document open",
            move |permit| prepare_document(permit, link, id, from, width, height),
        )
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
            Opened::Resolved(resolved) => {
                let ResolvedResource { link, envelope } = *resolved;
                if envelope.mode.document().is_some() {
                    Ok(Finished::Next(self.document_job_loaded(
                        link,
                        None,
                        width,
                        height,
                        Some(envelope),
                    )))
                } else {
                    Ok(Finished::Next(OpenJob::spawn(
                        display_home_path(&link.path),
                        "Resource source",
                        move |permit| {
                            let mut view = SourceView::from_resource(
                                &link,
                                envelope.mode,
                                width,
                                height,
                                None,
                                envelope.resource,
                            )
                            .map_err(|error| error.to_string())?;
                            view.wait_for_first_viewport(permit)?;
                            Ok(Opened::source(view))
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
                self.finish_source_open_at(source, width, height)?;
                Ok(Finished::Done(None))
            }
            Opened::Source(view) => {
                self.finish_source_open_at(view, width, height)?;
                Ok(Finished::Done(None))
            }
            Opened::Document(opened) => {
                let OpenedDocument {
                    key,
                    buffer,
                    duplicate,
                } = *opened;
                let mut buffer = buffer.map(|doc| Buffer::Document(Box::new(doc)));
                if !self.installable(&buffer) {
                    return Err(io::Error::other("Prepared buffer is no longer live"));
                }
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
        let whole = !holds_part(&self.app, &contents);
        if land_on_link(&mut self.app, target.as_ref().map(|t| (t, whole)), &pulse)? {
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
        land_on_link(&mut next, target.as_ref().map(|t| (t, true)), &pulse)?;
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
                    self.global_marks.source_landing(view);
                    return Ok(Follow::Shown);
                }
            }
        } else if let Some(receipt) = self.outstanding_source(&key) {
            let target = display_home_path(&link.path);
            let job = resume_buried_source(receipt, ResumeTarget::FileLink(link));
            return Ok(Follow::Open(OpenJob::resume(target, job)));
        } else if let Some(buffer) = self.reuse(&key) {
            let (identity, payload) = buffer.split();
            let Buffer::Source(view) = payload else {
                self.buffers.bury(key, Provider::join(identity, payload));
                return Ok(Follow::Open(OpenJob::start(link, width, height)));
            };
            let target = display_home_path(&link.path);
            if let Some(job) = self.resume_source(
                Provider::join(identity, view),
                ResumeTarget::FileLink(link.clone()),
            ) {
                return Ok(Follow::Open(OpenJob::resume(target, job)));
            }
        }
        Ok(Follow::Open(OpenJob::start(link, width, height)))
    }

    /// Show a source file an [`OpenJob`] opened for a followed link.
    /// Integration tests drive the real visit owner at their terminal geometry.
    #[cfg(test)]
    pub(super) fn finish_visit_for_test(&mut self, visit: Visit, width: usize, height: usize) {
        let mut slot = match visit {
            Visit::Shown => return,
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

    #[cfg(test)]
    pub(super) fn finish_source_open(&mut self, next: impl IntoSourceProvider) {
        let next = next.into_source_provider();
        let (width, height, _, _) = next.panel_geometry();
        if let Err(error) = self.finish_source_open_at(next, width, height) {
            self.echo(error.to_string());
        }
    }

    fn finish_source_open_at(
        &mut self,
        next: Provider<Box<SourceView>>,
        width: usize,
        height: usize,
    ) -> io::Result<()> {
        let key = next.mark_key();
        if let Some(origin) = &next.resume_origin {
            if !self.resume_runtime_applicable(next.runtime(), origin.active) {
                return Err(io::Error::other("Prepared buffer is no longer live"));
            }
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
                    if self.major_mode() == view.major_mode
                        && std::sync::Arc::ptr_eq(
                            &self.source_view.as_ref().unwrap().buffer.resource,
                            &view.buffer.resource,
                        )
                    {
                        self.source_view = Some(*view);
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
            view.record_link_landing();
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
                let app = App::placeholder(&rest.key.0, view.panel_geometry().0, view.height);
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
        let landing = !self.is_virtual() && !is_generated(&key.0);
        if !self.switch_buffer(key, next, Leave::FORWARD) {
            return false;
        }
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
    if let Some(preparation) = &request.target.preparation {
        return preparation.prepare(permit, request);
    }
    load_buffer(
        permit,
        &request.target,
        request.width,
        request.height,
        Some(request.picker),
    )
}

/// The shared loader for picker previews and offscreen startup buffers.
fn load_buffer(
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
        Some(super::load_resource_envelope(&link, None, width).map_err(|error| error.to_string())?)
    } else {
        None
    };
    load_buffer_from_input(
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
        None => super::load_resource_envelope(&link, None, request.width)
            .map_err(|error| error.to_string())?,
    };
    let target = super::preview::Target {
        key: (link.path.clone(), link.revision.clone()),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    load_buffer_from_input(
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

fn load_buffer_from_input(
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
        .map_or_else(|| mode_for(path), |envelope| envelope.mode);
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
        let mut view =
            SourceView::from_resource(&link, mode, width, height, picker, loaded.resource)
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
            runtime: mode_for(path).create_runtime(path),
            document: OutlineDocument::from_generated(mode_for(path), (**text).clone())?,
        },
        None => {
            let loaded = envelope.take().expect("loaded document envelope");
            permit.check()?;
            OutlineDocument::prepare_resource(
                mode,
                loaded.resource,
                path,
                crate::document::Escapes::Dropped,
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
        land_on_link(&mut app, Some((&initial, true)), "").map_err(|error| error.to_string())?;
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
                    picker.map_or(0, |picker| picker.rows),
                    contents.runtime.clone(),
                )
            }
            Landing::Start => {
                let end = preview_end(&contents);
                App::from_document_with_runtime(
                    &contents.section(0..end),
                    path,
                    width,
                    height,
                    contents.runtime.clone(),
                )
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
                return Err("Source landing requires a loaded resource".to_owned())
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
    pulse: &str,
) -> io::Result<bool> {
    if let Some((target, whole)) = target {
        app.reveal_link_target(target);
        match app.apply_initial_target(target) {
            Ok(()) => app.widen_to_cursor(),
            Err(_) if !whole => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    app.pulse_link_target(pulse);
    Ok(true)
}

/// The work of a followed document link, on a worker: everything that reads
/// the file, parses it, resolves the target or renders the buffer. A buried
/// buffer lands on the target without reading the file, unless a search
/// target needs its text.
fn open_return_document(
    mark: FileMark,
    rebuild_identity: Option<ProviderIdentity>,
    width: usize,
    height: usize,
    to_mark: bool,
    permit: &WorkerPermit,
) -> Result<Opened, String> {
    let contents = file_mark_source(&mark).map_err(|error| error.to_string())?;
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
    link: FileLink,
    id: Option<IdGoal>,
    from: DocumentFrom,
    width: usize,
    height: usize,
) -> Result<Opened, String> {
    let key = (link.path.clone(), link.revision.clone());
    let failed = |error: io::Error, buried: Option<Provider<Box<DocumentBuffer>>>| {
        Opened::Failed(Box::new(LinkFailure {
            error,
            buried: buried.map(|document| (key.clone(), document)),
        }))
    };
    let pulse = match &id {
        Some(goal) => format!("id:{}", goal.id),
        None => link.search.clone().unwrap_or_default(),
    };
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
            let loaded = load_document_goal(&link, wanted);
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
            return prepare_document(permit, link, id, DocumentFrom::Disk, width, height);
        }
        match land_buried(&mut document, &link, wanted, &pulse) {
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
                mode_for(&link.path),
                resource,
                &link.path,
                crate::document::Escapes::Dropped,
            )?,
            Some(target),
        ),
        None => match loaded.map_or_else(
            || load_document_goal(&link, wanted),
            |envelope| document_goal_from_envelope(&link, wanted, envelope),
        ) {
            Ok(loaded) => loaded,
            Err(error) => return Ok(failed(error, None)),
        },
    };
    permit.check()?;
    let mut app = App::from_prepared(&contents, &link.path, width, height);
    let contents = contents.document;
    permit.check()?;
    if let Err(error) = land_on_link(&mut app, target.as_ref().map(|t| (t, true)), &pulse) {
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
    pulse: &str,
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
        (None, Some(_)) => {
            let raw = app
                .buffer
                .resource()
                .text()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            match source {
                Some(source) => link_target(link, raw, source)?,
                None => {
                    let source =
                        OutlineDocument::from_source(mode_for(&link.path), raw, &link.path);
                    link_target(link, raw, &source)?
                }
            }
        }
        (None, None) => None,
    };
    land_on_link(app, target.as_ref().map(|t| (t, whole)), pulse)
}

/// The Org or Markdown file a link names, as its mode's document, and where
/// the link lands in it: the Org ID `id`, else the link's search target.
pub(super) fn load_document_goal(
    link: &FileLink,
    id: Option<&str>,
) -> io::Result<(crate::document::Prepared, Option<InitialTarget>)> {
    document_goal_from_envelope(link, id, super::load_resource_envelope(link, None, 120)?)
}

fn document_goal_from_envelope(
    link: &FileLink,
    id: Option<&str>,
    envelope: crate::loading::Envelope,
) -> io::Result<(crate::document::Prepared, Option<InitialTarget>)> {
    let resource = envelope.resource;
    let source = OutlineDocument::prepare_resource(
        envelope.mode,
        resource.clone(),
        &link.path,
        crate::document::Escapes::Dropped,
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
fn link_target(link: &FileLink, raw: &str, source: &str) -> io::Result<Option<InitialTarget>> {
    let Some(search) = &link.search else {
        return Ok(None);
    };
    let anchor = mode_for(&link.path)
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
pub(super) fn lookup_id(permit: &WorkerPermit, root: &Path, id: &str) -> Result<Opened, String> {
    let target = InitialTarget::Jump(JumpTarget::Id(id.to_owned()));
    let found = resolve_input_path(root, Some(&target));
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
mod tests {
    use super::super::mark_picker::spawn_full_mark_view;
    fn test_panel_layout(screen: crate::tui::ScreenSize) -> crate::tui::window::FrameLayout {
        use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};

        FrameLayout::single(
            screen,
            PanelRequest {
                active: true,
                rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::HalfFrame),
            },
            1,
        )
    }

    use super::*;
    use crate::tui::preview::PreviewOptions;
    use crate::tui::search_ui::SearchSelection;
    use crate::tui::{
        file_link_target,
        file_picker::FilePicker,
        mark_picker::{open_mark_picker, preview_mark, Action as MarkPickerAction},
        message_log::{self, EchoKind, MessageLog},
    };
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    const WIDTH: usize = 80;
    const HEIGHT: usize = 24;

    /// A directory with two Org files that link to each other and a Rust
    /// file, removed when dropped.
    struct Files {
        root: PathBuf,
        a: PathBuf,
        b: PathBuf,
        rust: PathBuf,
    }

    impl Files {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("ov-nav-{name}-{}", std::process::id()))
                .canonicalize()
                .unwrap_or_else(|_| {
                    let root =
                        std::env::temp_dir().join(format!("ov-nav-{name}-{}", std::process::id()));
                    fs::create_dir_all(&root).unwrap();
                    root.canonicalize().unwrap()
                });
            let mut a = String::from(
                "* Alpha\n:PROPERTIES:\n:ID: alpha-id\n:END:\nalpha body\n** Alpha child\nchild body\n* Beta\n",
            );
            for line in 0..60 {
                a.push_str(&format!("beta paragraph {line}\n\n"));
            }
            a.push_str("* Gamma\n[[file:b.org][to b]]\ngamma body\n");
            fs::write(root.join("a.org"), a).unwrap();
            fs::write(
                root.join("b.org"),
                "* B1\n[[file:a.org::*Gamma][back to gamma]]\nb body\n* B2\nmore\n",
            )
            .unwrap();
            let mut rust = String::from("fn first() {\n");
            for line in 0..80 {
                rust.push_str(&format!("    let item_{line} = {line};\n"));
            }
            rust.push_str("}\nfn second() {}\n");
            fs::write(root.join("code.rs"), rust).unwrap();
            Self {
                a: root.join("a.org"),
                b: root.join("b.org"),
                rust: root.join("code.rs"),
                root,
            }
        }

        fn link(&self, path: &Path, search: Option<&str>) -> FileLink {
            FileLink {
                path: path.to_owned(),
                revision: None,
                line: None,
                search: search.map(str::to_owned),
                column: None,
            }
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn open_document(path: &Path) -> DocumentBuffer {
        let raw = fs::read_to_string(path).unwrap();
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, path);
        let app = App::from_document(&document, path, WIDTH, HEIGHT);
        DocumentBuffer::new(app, document)
    }

    #[test]
    fn retained_document_requests_one_theme_stage_and_holds_its_old_rows() {
        use crate::tui::faces::{self, FaceAttributes, Theme};

        let path = Path::new("retained-theme.org");
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Heading\n", path);
        let app = App::from_document(&document, path, WIDTH, HEIGHT);
        let old_generation = app.theme_generation;
        let theme = Theme {
            name: "retained-theme".to_owned(),
            faces: vec![(
                faces::ORG_LEVEL_1,
                FaceAttributes {
                    fg: Some(Some([3, 4, 5])),
                    ..FaceAttributes::default()
                },
            )],
            ..Theme::default()
        };
        let generation = faces::activate(&[&theme]);
        assert_ne!(old_generation, generation);
        let mut buffer = Buffer::Document(Box::new(DocumentBuffer::new(app, document)));
        assert!(!buffer.geometry_pending());
        buffer.poll_geometry(std::time::Duration::ZERO);
        assert!(
            buffer.geometry_pending(),
            "old rows wait for the themed stage"
        );
        let Buffer::Document(document) = &buffer else {
            unreachable!()
        };
        assert_eq!(document.theme_stage_generation, Some(generation));
        assert_eq!(document.app.theme_generation, old_generation);
        faces::activate(&[]);
    }

    #[test]
    fn failed_retained_theme_stage_is_not_restarted_at_the_same_generation() {
        use crate::tui::faces::{self, FaceAttributes, Theme};

        let path = Path::new("failed-retained-theme.org");
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Heading\n", path);
        let app = App::from_document(&document, path, WIDTH, HEIGHT);
        let theme = Theme {
            name: "failed-retained-theme".to_owned(),
            faces: vec![(
                faces::ORG_LEVEL_1,
                FaceAttributes {
                    fg: Some(Some([6, 7, 8])),
                    ..FaceAttributes::default()
                },
            )],
            ..Theme::default()
        };
        let generation = faces::activate(&[&theme]);
        let (sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        drop(sender);
        let mut document = DocumentBuffer::new(app, document);
        document.stage_rx = Some(receiver.into());
        document.theme_stage_generation = Some(generation);
        let mut buffer = Buffer::Document(Box::new(document));
        assert!(buffer.geometry_pending());
        assert!(
            buffer.poll_geometry(std::time::Duration::ZERO),
            "failed stage reports its existing notice"
        );
        assert!(!buffer.geometry_pending());
        assert!(!buffer.poll_geometry(std::time::Duration::ZERO));
        let Buffer::Document(document) = &buffer else {
            unreachable!()
        };
        assert!(document.stage_rx.is_none());
        assert_eq!(document.theme_stage_generation, Some(generation));
        faces::activate(&[]);
    }

    fn navigation_at(path: &Path) -> Navigation {
        let document = open_document(path);
        let mut nav = Navigation::new(document.app, None, false, path.to_owned());
        nav.switched_source = document.source;
        nav
    }

    #[test]
    fn parked_file_resource_comes_from_the_requested_displayed_window() {
        use super::super::window::{FrameId, WindowId, WindowRef};

        let files = Files::new("parked-monitor-resource");
        let mut nav = navigation_at(&files.a);
        let parked = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(parked, 54, 12).unwrap();
        let displayed = nav.parked_view(parked).unwrap().resource_data();

        let watched = nav
            .visible_parked_file_resource(parked)
            .expect("a parked file-backed view is watched");
        assert!(Arc::ptr_eq(&displayed, &watched));
        assert!(nav
            .visible_parked_file_resource(WindowRef {
                frame: FrameId(1),
                window: parked.window,
            })
            .is_none());
        assert!(nav
            .visible_parked_file_resource(WindowRef {
                frame: parked.frame,
                window: WindowId::at(3),
            })
            .is_none());
    }

    #[test]
    fn file_monitor_resource_filter_excludes_memory_and_generated_modes() {
        let files = Files::new("monitor-resource-filter");
        let memory = crate::resource::ResourceData::new(b"* Memory\n".to_vec(), None);
        let generated_mode_resource =
            crate::resource::ResourceData::from_file(fs::read(&files.a).unwrap(), None, &files.a);

        assert!(file_resource_for_mode(memory, &crate::mode::ORG_MODE).is_none());
        assert!(
            file_resource_for_mode(generated_mode_resource, &crate::mode::SPECIAL_MODE,).is_none()
        );
    }

    #[cfg(not(target_os = "wasi"))]
    #[test]
    fn retained_buffers_do_not_participate_in_idle_readiness() {
        const CASE: &str = "OV_TEST_RETAINED_WAIT_COVERAGE";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tui::navigation::tests::retained_buffers_do_not_participate_in_idle_readiness",
                    "--nocapture",
                ])
                .env(CASE, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let files = Files::new("wait-coverage");
        let mut nav = navigation_at(&files.a);
        let document = open_document(&files.b);
        nav.buffers.bury(
            (files.b.clone(), None),
            Buffer::Document(Box::new(document)),
        );
        crate::tui::key_input::assert_rearmed_wait_for_test();
        nav.mode_views = std::mem::take(&mut nav.buffers);
        crate::tui::key_input::assert_rearmed_wait_for_test();
        nav.mode_views = BufferList::default();
        let log = message_log::MessageLog::default();
        let snapshot = crate::document::Projection::plain("* Statistics\nFrozen result\n".into());
        let mut session = SessionData::with_log(&log);
        session.interaction_statistics = Some((1, &snapshot));
        nav.open_generated(
            Path::new(crate::mode::INTERACTION_STATS_PATH),
            &session,
            WIDTH,
            HEIGHT,
        );
        crate::tui::key_input::assert_rearmed_wait_for_test();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).expect("return to document");
        finish_pending_visit(&mut nav, visit);
        crate::tui::key_input::assert_rearmed_wait_for_test();
        let visit = nav
            .step_buffer(true, None, &session, WIDTH, HEIGHT)
            .expect("retained statistics");
        finish_pending_visit(&mut nav, visit);
        assert_eq!(
            nav.current_path,
            Path::new(crate::mode::INTERACTION_STATS_PATH)
        );
        let visit = nav
            .kill_buffer(&session, WIDTH, HEIGHT)
            .expect("return after closing statistics");
        finish_pending_visit(&mut nav, visit);
        crate::tui::key_input::assert_rearmed_wait_for_test();
    }

    #[test]
    fn attached_document_windows_share_canonical_folds_but_keep_projection_and_search() {
        use crate::tui::window::WindowId;
        let files = Files::new("attached-folds");
        let nav = navigation_at(&files.a);
        let mut wide = nav.document_window(WindowId::at(2), 100, 30, None).unwrap();
        let mut phone = nav.document_window(WindowId::at(3), 54, 12, None).unwrap();
        assert_eq!(wide.runtime, phone.runtime);
        assert_eq!(wide.frame_layout().window, WindowId::at(2));
        assert_eq!(phone.frame_layout().window, WindowId::at(3));
        let beta = nav.app.source.find("* Beta").unwrap();
        wide.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Beta".into())))
            .unwrap();
        wide.key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Left,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(wide.folded.contains(&beta));
        phone.reflow(54, 12);
        assert!(phone.folded.contains(&beta));
        let phone_point = phone.current_mark().unwrap();
        wide.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Alpha".into())))
            .unwrap();
        wide.zoom_content().unwrap();
        assert!(wide.narrow_range.is_some());
        assert!(phone.narrow_range.is_none());
        phone.start_search(1);
        phone.edit_search(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('g'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(wide.search().is_none());
        assert_eq!(phone.search().unwrap().query, "g");
        phone.cancel_search();
        assert!(wide.narrow_range.is_some());
        assert!(phone.narrow_range.is_none());
        assert_eq!(
            phone.current_mark().unwrap().source_line,
            phone_point.source_line
        );
        assert_ne!(wide.width, phone.width);
        // The real asynchronous view-update/adoption retains the same authority.
        let next = super::super::spawn_view_update(&wide)
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        wide.adopt_stage(next);
        phone.reflow(54, 12);
        assert!(wide.folded.contains(&beta));
        assert!(phone.folded.contains(&beta));
        assert!(wide.narrow_range.is_some());
        assert!(phone.narrow_range.is_none());
        assert!(std::sync::Arc::ptr_eq(
            wide.buffer.resource(),
            phone.buffer.resource()
        ));
    }

    #[test]
    fn mark_handle_transfer_preserves_attached_peer_and_fresh_reload_separates_it() {
        let path = Path::new("shared-marks.org");
        let mut original = App::new("* Alpha\nBody\n", path, 80, 24);
        let mark = original.current_mark().unwrap();
        let peer = original.attached_view(54, 12, None);
        original.buffer.marks().push(mark.clone());
        assert!(peer.buffer.marks().shares_storage(original.buffer.marks()));
        assert!(peer.buffer.marks().matches(std::slice::from_ref(&mark)));

        let mut replacement = App::new("* Alpha\nBody\n", path, 80, 24);
        replacement.buffer.transfer_marks_from(&mut original.buffer);
        assert!(replacement
            .buffer
            .marks()
            .shares_storage(peer.buffer.marks()));
        assert!(!original.buffer.marks().shares_storage(peer.buffer.marks()));
        assert!(original.buffer.marks().is_empty());
        assert!(replacement
            .buffer
            .marks()
            .matches(std::slice::from_ref(&mark)));

        replacement.buffer.install_fresh_marks(vec![mark.clone()]);
        assert!(!replacement
            .buffer
            .marks()
            .shares_storage(peer.buffer.marks()));
        replacement.buffer.marks().clear();
        assert!(peer.buffer.marks().matches(&[mark]));
    }

    #[test]
    fn stale_attached_window_merges_only_its_own_fold_and_drawer_edits() {
        let files = Files::new("attached-stale-edits");
        let nav = navigation_at(&files.a);
        let mut first = nav
            .document_window(super::super::window::WindowId::at(2), 100, 30, None)
            .unwrap();
        let mut stale = nav
            .document_window(super::super::window::WindowId::at(3), 54, 12, None)
            .unwrap();
        let beta = nav.app.source.find("* Beta").unwrap();
        first.folded.insert(0);
        first.show_drawers = !first.show_drawers;
        first.reflow(100, 30);
        stale.folded.insert(beta);
        stale.reflow(54, 12);
        first.reflow(100, 30);
        assert!(first.folded.contains(&0));
        assert!(first.folded.contains(&beta));
        assert!(stale.folded.contains(&0));
        assert!(stale.folded.contains(&beta));
        assert_eq!(first.show_drawers, stale.show_drawers);
        assert_ne!(first.show_drawers, nav.app.show_drawers);
    }

    #[test]
    fn attached_partial_stage_keeps_other_windows_canonical_fold_offsets() {
        let files = Files::new("attached-partial");
        let nav = navigation_at(&files.a);
        let beta = nav.app.source.find("* Beta").unwrap();
        let mut whole = nav
            .document_window(super::super::window::WindowId::at(2), 100, 30, None)
            .unwrap();
        let mut partial = nav
            .document_window(
                super::super::window::WindowId::at(3),
                54,
                12,
                Some(beta..nav.app.source.len()),
            )
            .unwrap();
        whole.folded.insert(0);
        whole.reflow(100, 30);
        partial.folded.insert(0);
        partial.reflow(54, 12);
        whole.reflow(100, 30);
        assert!(whole.folded.contains(&0));
        assert!(whole.folded.contains(&beta));
        assert_eq!(partial.source_byte_base, beta);
        let next = spawn_full_mark_view(
            nav.app.buffer.prepared_document().clone(),
            files.a.clone(),
            54,
            12,
        )
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
        partial.adopt_stage(next);
        assert_eq!(partial.source_byte_base, 0);
        assert!(partial.folded.contains(&0));
        assert!(partial.folded.contains(&beta));
        assert!(!partial
            .view
            .view
            .plain_rows()
            .any(|row| row.contains("alpha body")));
        whole.reflow(100, 30);
        assert!(whole.folded.contains(&0));
        assert!(whole.folded.contains(&beta));
    }

    #[test]
    fn partial_stage_does_not_restore_another_windows_opened_startup_fold() {
        let files = Files::new("attached-startup-open");
        fs::write(
            &files.a,
            "#+STARTUP: overview\n* Alpha\nalpha body\n* Beta\nbeta body\n",
        )
        .unwrap();
        let nav = navigation_at(&files.a);
        let beta = nav.app.source.find("* Beta").unwrap();
        let mut whole = nav
            .document_window(super::super::window::WindowId::at(2), 100, 30, None)
            .unwrap();
        let mut partial = nav
            .document_window(super::super::window::WindowId::at(3), 54, 12, Some(0..beta))
            .unwrap();
        assert!(whole.folded.contains(&beta));
        whole.folded.remove(&beta);
        whole.reflow(100, 30);
        assert!(!whole.folded.contains(&beta));
        let next = spawn_full_mark_view(
            nav.app.buffer.prepared_document().clone(),
            files.a.clone(),
            54,
            12,
        )
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
        assert!(next.folded.contains(&beta));
        partial.adopt_stage(next);
        assert!(!partial.folded.contains(&beta));
        assert!(partial
            .view
            .view
            .plain_rows()
            .any(|row| row.contains("beta body")));
        whole.reflow(100, 30);
        assert!(!whole.folded.contains(&beta));
    }

    #[test]
    fn managed_view_survives_provider_eviction_and_returns_under_same_buffer() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-retention");
        let mut nav = navigation_at(&files.a);
        let independent = App::from_document(nav.app.buffer.prepared_document(), &files.a, 54, 12);
        assert!(!nav.app.buffer.shares_authorities(&independent.buffer));
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(document) = &mut peer.view else {
            panic!("document peer");
        };
        arrange_a(&mut document.app);
        document.app.tree_cache = Some(document.app.build_tree());
        document.app.tree_cache.as_mut().unwrap().state.shown = true;
        document.app.start_search(1);
        document.app.search_mut().unwrap().query = "beta paragraph 30".to_owned();
        document.app.refresh_search();
        let peer_state = document_state(&document.app);
        let peer_mark = document.app.current_mark();
        let peer_tree = document.app.tree_cache.as_ref().map(|tree| {
            (
                tree.cursor,
                tree.top,
                tree.state.shown,
                tree.state.origin.clone(),
            )
        });
        let id = nav.selected_id.unwrap();
        let old_runtime = nav.primary.runtime.unwrap();
        nav.app.push_mark(nav.app.current_mark().unwrap());
        let link = FileLink {
            path: files.b.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        nav.follow_now(&link).unwrap();
        let key = (files.a.clone(), None);
        drop(nav.buffers.take(&key));
        assert!(nav.store.validate(old_runtime).is_err());
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut window.view else {
            panic!("document")
        };
        assert_eq!(
            doc.app.buffer.marks().len(),
            1,
            "leaving one window retains local marks"
        );

        nav.follow_now(&FileLink {
            path: files.a.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        })
        .unwrap();
        assert_eq!(nav.selected_id, Some(id));
        assert_ne!(
            nav.primary.runtime.unwrap(),
            old_runtime,
            "never revive a disposed lease"
        );
        assert!(nav.store.validate(old_runtime).is_err());
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(document) = &peer.view else {
            panic!("surviving document peer");
        };
        assert_eq!(document_state(&document.app), peer_state);
        assert_eq!(document.app.current_mark(), peer_mark);
        assert_eq!(
            document.app.tree_cache.as_ref().map(|tree| (
                tree.cursor,
                tree.top,
                tree.state.shown,
                tree.state.origin.clone()
            )),
            peer_tree
        );
        assert!(nav.app.folded.contains(&0));
        assert_eq!(nav.app.buffer.marks().len(), 1);
        nav.store.kill(id).unwrap();
        assert!(nav.attached_window_mut(reference).is_err());
    }

    #[test]
    fn managed_document_search_cancel_preserves_other_window_edits() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-search-cancel");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.app.folded.insert(0);
        nav.app.reflow(100, 30);
        nav.attach_window(reference, 54, 12).unwrap();
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "alpha body".to_owned();
        nav.app.refresh_search();
        nav.app.wait_for_search_work();
        assert!(!nav.app.folded.contains(&0));
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut window.view else {
            panic!("document")
        };
        let beta = doc.app.source.find("* Beta").unwrap();
        doc.app.folded.insert(beta);
        doc.app.reflow(54, 12);
        nav.app.cancel_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert!(nav.app.folded.contains(&0), "search reveal is undone");
        assert!(nav.app.folded.contains(&beta), "other window edit survives");
    }

    #[test]
    fn managed_pending_search_cancel_preserves_peer_fold_and_drawers() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-staged-search-cancel");
        let text = format!(
            "* Alpha\n{}* Beta\nbeta body\n",
            "alpha body\n".repeat(7000)
        );
        fs::write(&files.a, text).unwrap();
        let mut nav = navigation_at(&files.a);
        nav.app.folded.insert(0);
        nav.app.reflow(100, 30);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "alpha body".to_owned();
        nav.app.refresh_search();
        assert!(nav.app.search_work_pending());
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut window.view else {
            panic!("document")
        };
        let beta = doc.app.source.find("* Beta").unwrap();
        doc.app.folded.insert(beta);
        doc.app.set_show_drawers(true);
        nav.app.cancel_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert!(nav.app.folded.contains(&0));
        assert!(nav.app.folded.contains(&beta));
        assert!(nav.app.show_drawers);
        assert!(nav.app.search_stage.is_none());
        assert!(!super::super::preparation::run_search_stage(
            &mut nav, false
        ));
        assert!(nav.stage_rx.is_none());
    }

    #[test]
    fn managed_queued_search_preserves_peer_changes_and_generic_stage_intent() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-queued-stage-intent");
        fs::write(
            &files.a,
            format!(
                "* Alpha\n{}* Beta\nbeta body\n",
                "alpha body\n".repeat(7000)
            ),
        )
        .unwrap();
        let mut nav = navigation_at(&files.a);
        nav.app.folded.insert(0);
        nav.app.reflow(100, 30);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "alpha body".to_owned();
        nav.app.refresh_search();
        assert!(nav.app.search_work_pending());
        let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("document")
        };
        let beta = peer.app.source.find("* Beta").unwrap();
        peer.app.folded.insert(beta);
        peer.app.set_show_drawers(true);
        nav.app.wait_for_search_work();
        assert!(!nav.app.folded.contains(&0));
        assert!(nav.app.folded.contains(&beta));
        assert!(
            nav.app.show_drawers,
            "queued query does not restore its stale drawer snapshot"
        );
        nav.stage_rx.take();
        // An explicit visibility change is not replaced with the search's
        // reveal ledger merely because native search remains active.
        let mut changed = nav.app.folded.clone();
        changed.insert(0);
        super::super::preparation::stage_view_change(&mut nav, (false, changed, None));
        assert!(nav.app.folded.contains(&0));
        assert!(nav.app.folded.contains(&beta));
        assert!(!nav.app.show_drawers);
        assert!(nav.app.search().is_some());
    }

    #[test]
    fn managed_queued_tree_preview_uses_resolved_peer_state() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-queued-tree-preview");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let mut planned = nav.app.folded.clone();
        planned.insert(0);
        let plan = nav
            .app
            .plan_stage((nav.app.show_drawers, planned, None), false);
        let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("document")
        };
        let beta = peer.app.source.find("* Beta").unwrap();
        peer.app.folded.insert(beta);
        peer.app.set_show_drawers(true);
        super::super::preparation::stage_planned_view_change(&mut nav, plan);
        let preview = nav.app.viewport_preview.as_ref().expect("bounded preview");
        assert!(
            !preview.lines.iter().any(|line| line.contains("beta body")),
            "preview retains peer fold"
        );
        let (drawers, shown) = nav.app.pending_view.as_ref().unwrap();
        assert!(*drawers);
        assert!(
            shown.contains(&beta),
            "pending baseline is refreshed pre-change state"
        );
        assert!(nav.app.folded.contains(&0));
        assert!(nav.app.folded.contains(&beta));
        assert!(nav.app.show_drawers);
    }

    #[test]
    fn managed_failed_stage_does_not_revoke_admitted_or_peer_edits() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-stage-failure");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let mut folded = nav.app.folded.clone();
        folded.insert(0);
        super::super::preparation::stage_view_change(&mut nav, (false, folded, None));
        // Finish the actual preparation without installing it, then exercise
        // the real disconnected-result recovery route deterministically.
        drop(nav.stage_rx.take().unwrap().recv().unwrap());
        let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("document")
        };
        let beta = peer.app.source.find("* Beta").unwrap();
        peer.app.folded.insert(beta);
        peer.app.set_show_drawers(true);
        let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        nav.stage_rx = Some(receive.into());
        drop(send);
        assert!(matches!(
            nav.stage_rx.as_ref().unwrap().try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        super::super::preparation::failed_view_stage(&mut nav);
        assert!(nav.stage_rx.is_none());
        assert!(nav.app.pending_view.is_none());
        assert!(nav.app.viewport_preview.is_none());
        assert!(nav.app.folded.contains(&0), "command was already admitted");
        assert!(
            nav.app.folded.contains(&beta),
            "peer edit survives failed rendering"
        );
        assert!(nav.app.show_drawers);
        let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("document")
        };
        peer.app.refresh_buffer_state();
        assert!(peer.app.folded.contains(&0));
        assert!(peer.app.folded.contains(&beta));
        assert!(peer.app.show_drawers);
    }

    #[test]
    fn managed_visibility_plans_after_refreshing_another_windows_folds() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-fold-planning");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut window.view else {
            panic!("document window")
        };
        doc.app.folded.insert(0);
        doc.app.reflow(54, 12);
        assert!(nav.app.folded.is_empty(), "primary has not refreshed yet");
        super::super::visibility_dispatch::run_fold_depth(
            &mut nav,
            super::super::ViewCommand::FoldLevel(0),
        );
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &window.view else {
            panic!("document window")
        };
        assert!(doc.app.folded.is_empty());
        assert!(doc
            .app
            .view
            .plain_rows()
            .any(|row| row.contains("alpha body")));
    }

    #[test]
    fn managed_window_rebinds_active_mode_and_keeps_independent_history() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-window-mode");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let buffer = nav.selected_id;
        let original = nav.primary.runtime.unwrap();
        nav.attached_window_mut(reference)
            .unwrap()
            .state
            .selection_session = Some(super::super::selection::SelectionSession::new(reference));
        let independent_mark = nav.location();
        nav.attached_window_mut(reference)
            .unwrap()
            .state
            .file_history
            .push(independent_mark);
        assert!(nav.file_history.is_empty());
        let pending = nav.set_major_mode(&crate::mode::FUNDAMENTAL_MODE, WIDTH, HEIGHT);
        assert!(matches!(pending, Visit::Pending(_)));
        // Cancellation has not admitted another interpretation.
        drop(pending);
        assert_eq!(
            nav.attached_window_mut(reference).unwrap().state.runtime,
            Some(original)
        );
        let visit = nav.set_major_mode(&crate::mode::FUNDAMENTAL_MODE, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let active = nav.primary.runtime.unwrap();
        assert_ne!(active, original);
        assert_eq!(active.buffer, original.buffer);
        let window = nav.attached_window_mut(reference).unwrap();
        assert_eq!(window.state.selected_id, buffer);
        assert!(window.state.selection_session.is_none());
        assert_eq!(window.state.runtime, Some(active));
        assert_eq!(window.state.file_history.len(), 1);
        let Buffer::Source(view) = &window.view else {
            panic!("mode rebind must change the actual view")
        };
        assert_eq!(view.buffer.major_mode, &crate::mode::FUNDAMENTAL_MODE);
        assert_eq!(view.frame_layout().window, WindowId::at(2));
        assert_eq!(view.panel_geometry().0, 54);
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let window = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &window.view else {
            panic!("return to the buffer's active Org mode")
        };
        assert_eq!(doc.app.buffer.major_mode(), &crate::mode::ORG_MODE);
        assert_eq!(doc.app.frame_layout().window, WindowId::at(2));
        assert_eq!(window.state.file_history.len(), 1);
    }

    #[test]
    fn resource_mode_worker_reloads_changed_bytes_and_keeps_original_stamp() {
        let files = Files::new("resource-mode-reload");
        let mut nav = navigation_at(&files.a);
        let reference = super::super::window::WindowRef {
            frame: super::super::window::FrameId(0),
            window: super::super::window::WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let old_view = Buffer::Document(Box::new(DocumentBuffer::new(
            nav.app.attached_view(WIDTH, HEIGHT, None),
            nav.app.buffer.prepared_document().clone(),
        )));
        let stale = nav
            .store
            .add_interpretation(nav.selected_id.unwrap(), old_view, &crate::mode::ORG_MODE)
            .unwrap();
        let stale = nav.admit_provider(Provider::Registered(stale));
        let original = nav.app.buffer.resource().clone();
        let original_runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
        let replacement = "* Changed\nnew raw bytes\n";
        fs::write(&files.a, replacement).unwrap();
        let changed = original.modified.unwrap() + Duration::from_secs(2);
        fs::OpenOptions::new()
            .write(true)
            .open(&files.a)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(changed))
            .unwrap();
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        assert!(
            matches!(visit, Visit::Pending(_)),
            "source loading still returns a worker job"
        );
        finish_pending_visit(&mut nav, visit);
        let fresh = &nav.source_view.as_ref().unwrap().buffer.resource;
        assert!(!std::sync::Arc::ptr_eq(fresh, &original));
        assert_eq!(fresh.text().unwrap(), replacement);
        assert_eq!(fresh.modified, Some(changed));
        assert_ne!(original.modified, fresh.modified);
        assert!(original.text().unwrap().contains("Alpha"));
        assert_eq!(
            nav.store.availability(original_runtime),
            Ok(super::super::buffer_store::Availability::Ui)
        );
        assert!(!nav.store.resource_applicable(original_runtime));
        assert!(!nav.store.is_active(original_runtime));
        let canonical = nav.store.resource_data(nav.selected_id.unwrap()).unwrap();
        assert!(std::sync::Arc::ptr_eq(&canonical, fresh));
        let key = (files.a.clone(), None);
        nav.buffers.bury(key.clone(), stale);
        let reused = nav
            .reuse(&key)
            .expect("current attached interpretation remains reusable");
        assert_eq!(reused.runtime().unwrap().buffer, original_runtime.buffer);
        assert_eq!(reused.major_mode(), &crate::mode::FUNDAMENTAL_MODE);
        assert!(Arc::ptr_eq(&reused.resource_data(), &canonical));
        drop(reused);
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(&**nav.app.buffer.prepared_document(), replacement);
        assert!(std::sync::Arc::ptr_eq(
            nav.app.buffer.resource(),
            &canonical
        ));
        assert!(!std::sync::Arc::ptr_eq(
            nav.app.buffer.resource(),
            &original
        ));
    }

    #[test]
    fn resource_indirect_interpretations_share_facts_without_window_or_fold_state() {
        let files = Files::new("resource-indirect");
        let document = file_mark_source(&FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: files.a.clone(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: 1,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        })
        .unwrap();
        let untouched_clone = document.clone();
        let first = App::from_document(&document, &files.a, WIDTH, HEIGHT);
        let mut second = App::from_document(&untouched_clone, &files.a, 54, 12);
        assert!(std::sync::Arc::ptr_eq(
            first.buffer.resource(),
            second.buffer.resource()
        ));
        assert!(first.source.shares_backing(&second.source));
        assert!(std::sync::Arc::ptr_eq(&first.facts, &second.facts));
        let original = (first.cursor, first.top, first.narrowed_to);
        second.cursor = heading_row(&second, "Beta");
        second.top = second.cursor.saturating_sub(3);
        second.narrowed_to = Some(second.outline[1].offset);
        second.folded.insert(second.outline[0].offset);
        second.start_search(1);
        assert_eq!((first.cursor, first.top, first.narrowed_to), original);
        assert!(first.search().is_none());
        assert_ne!(first.folded, second.folded);
        let key = ResourceKey(files.a.clone(), None);
        let mut store = BufferStore::default();
        let ordinary = store
            .register(
                Provisional {
                    key: key.clone(),
                    payload: Buffer::Document(Box::new(DocumentBuffer::new(
                        first,
                        document.clone(),
                    ))),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        store
            .set_canonical(ordinary.lease.runtime().buffer)
            .unwrap();
        let indirect = store
            .register(
                Provisional {
                    key: key.clone(),
                    payload: Buffer::Document(Box::new(DocumentBuffer::new(
                        second,
                        document.document,
                    ))),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        assert_ne!(
            ordinary.lease.runtime().buffer,
            indirect.lease.runtime().buffer
        );
        assert_eq!(store.canonical(&key), Some(ordinary.lease.runtime().buffer));
        assert_eq!(store.resource(indirect.lease.runtime().buffer), Ok(&key));
    }

    #[test]
    fn startup_buffers_keep_argument_order_focus_and_existing_state() {
        let files = Files::new("startup-order");
        let markdown = files.root.join("note.md");
        fs::write(&markdown, "# Markdown\nOther content.\n").unwrap();
        let alias = files.root.join("first-alias.org");
        std::os::unix::fs::symlink(&files.a, &alias).unwrap();
        let inputs = [
            alias,
            files.b.clone(),
            files.rust.clone(),
            markdown.clone(),
            files.b.clone(),
            files.a.clone(),
        ];
        let mut nav = navigation_at(&files.a);
        let origin = nav.location();
        let mut picker = FilePicker::marked_buffers(&files.a, &nav.buffer_paths(), nav.key());
        assert_eq!(picker.match_count(), 1);
        let mut startup = StartupBuffers::start(&inputs, &files.a);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "startup did not finish");
            if let Some(update) = startup.poll(&mut nav, WIDTH, HEIGHT) {
                match update {
                    StartupUpdate::Failed(error) => panic!("{error}"),
                    StartupUpdate::Finished(paths) => {
                        assert_eq!(
                            paths,
                            [files.b.clone(), files.rust.clone(), markdown.clone()]
                        );
                        break;
                    }
                    StartupUpdate::Reserved => {
                        assert!(picker.refresh_buffers(&nav.buffer_paths()));
                        assert_eq!(picker.match_count(), 4);
                        assert_eq!(picker.selected_path(), Some(files.a.as_path()));
                    }
                    StartupUpdate::Opened(_) => {}
                }
            }
            assert_eq!(nav.location(), origin);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            nav.buffer_paths(),
            [
                files.a.clone(),
                files.b.clone(),
                files.rust.clone(),
                markdown.clone()
            ]
        );
        assert_eq!(nav.location(), origin);
        assert!(nav.file_history.is_empty());
        for path in [files.b.clone(), files.rust.clone(), markdown] {
            assert!(nav.buffers.contains(&(path, None)));
        }
        assert!(!picker.refresh_buffers(&nav.buffer_paths()));
        assert_eq!(picker.selected_path(), Some(files.a.as_path()));
        let messages = MessageLog::default();
        picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            super::super::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
            test_panel_layout(super::super::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            }),
        );
        assert_eq!(picker.selected_path(), Some(files.b.as_path()));
    }

    #[test]
    fn readiness_owner_idle_polls_allocate_nothing() {
        let files = Files::new("readiness-idle-poll");
        let mut nav = navigation_at(&files.a);
        let mut visit = None;
        let size = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                assert!(!nav.poll_initial_source(size).unwrap());
                assert!(nav.poll_startup_buffers(size).is_none());
                assert!(nav.poll_open_job().is_none());
                assert!(nav.poll_visit(&mut visit, size).is_none());
            }
        });
        assert_eq!(allocations, 0, "idle navigation readiness polls");
    }

    #[test]
    fn readiness_consumes_initial_source_and_empty_startup_once() {
        let files = Files::new("readiness-empty-completion");
        let size = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        let mut initial = Navigation::new_initial(
            App::new("", &files.rust, WIDTH, HEIGHT),
            None,
            false,
            files.rust.clone(),
            true,
        );
        let (job, sender) = crate::worker::WorkerJob::expired_for_test();
        sender.send(Ok(open_source(&files.rust))).unwrap();
        initial.pending_initial_source = Some(job);
        assert!(initial.poll_initial_source(size).unwrap());
        assert!(initial.source_view.is_some());
        assert!(!initial.poll_initial_source(size).unwrap());

        let mut startup = navigation_at(&files.a);
        startup.startup_buffers = Some(StartupBuffers::start(&[], &files.a));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(StartupUpdate::Finished(paths)) = startup.poll_startup_buffers(size) {
                assert!(paths.is_empty(), "empty argument list has no successes");
                break;
            }
            assert!(Instant::now() < deadline, "empty startup did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(startup.startup_buffers.is_none());
        assert!(startup.poll_startup_buffers(size).is_none());
    }

    #[test]
    fn replacing_latest_open_cancels_the_old_worker_and_returns_only_current_result() {
        let files = Files::new("readiness-open-supersession");
        let mut nav = navigation_at(&files.a);
        let origin = nav.location();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        nav.pending_source_open = Some(super::super::async_open::OpenJob::spawn(
            "older".to_owned(),
            "test-old-open",
            move |permit| {
                started_tx.send(()).unwrap();
                while !permit.cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                cancelled_tx.send(()).unwrap();
                Err("superseded worker completed late".to_owned())
            },
        ));
        started_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("older worker started");
        nav.pending_source_open = Some(super::super::async_open::OpenJob::spawn(
            "current".to_owned(),
            "test-current-open",
            |_| Err("current failure".to_owned()),
        ));

        let deadline = Instant::now() + Duration::from_secs(3);
        let ready = loop {
            if let Some(ready) = nav.poll_open_job() {
                break ready;
            }
            assert!(Instant::now() < deadline, "current open did not complete");
            std::thread::sleep(Duration::from_millis(1));
        };
        let error = ready.result.err().unwrap();
        assert!(error.contains("current failure"));
        assert!(nav.pending_source_open.is_none());
        assert_eq!(nav.location(), origin, "polling does not install or focus");
        cancelled_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("replacing the slot cancels the older worker");
        assert!(nav.poll_open_job().is_none());
    }

    #[test]
    fn failed_pending_visit_is_published_once_without_changing_origin() {
        let files = Files::new("readiness-visit-failure");
        let mut nav = navigation_at(&files.a);
        let origin = nav.location();
        let (job, sender) = crate::worker::WorkerJob::expired_for_test();
        sender
            .send(Err("fixture visit failure".to_owned()))
            .unwrap();
        let mut pending = Some(PendingVisit {
            origin: None,
            saved: origin.clone(),
            route: Return::History,
            job: job.into(),
            reload: None,
        });
        let size = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };

        let update = nav.poll_visit(&mut pending, size).unwrap();
        match update {
            VisitUpdate::ReturnFailed(message) => {
                assert!(message.contains("fixture visit failure"));
            }
            _ => panic!("failed visit should report a return failure"),
        }
        assert!(pending.is_none());
        assert_eq!(nav.location(), origin);
        assert!(nav.poll_visit(&mut pending, size).is_none());
    }

    #[test]
    fn startup_reserved_order_survives_out_of_order_results_and_kills() {
        let files = Files::new("startup-completion");
        let mut nav = navigation_at(&files.a);
        nav.reserve_background(&files.b);
        nav.reserve_background(&files.rust);
        let origin = nav.location();
        let source = SourceView::open(&files.link(&files.rust, None), WIDTH, HEIGHT).unwrap();
        nav.keep_background(&files.rust, Buffer::Source(Box::new(source)));
        nav.keep_background(
            &files.b,
            Buffer::Document(Box::new(open_document(&files.b))),
        );
        assert_eq!(
            nav.buffer_paths(),
            [files.a.clone(), files.b.clone(), files.rust.clone()]
        );
        assert_eq!(nav.location(), origin);
        // Killing a reserved buffer must not resurrect it on completion.
        let key = (files.b.clone(), None);
        nav.forget_killed_buffer(&key);
        nav.keep_background(
            &files.b,
            Buffer::Document(Box::new(open_document(&files.b))),
        );
        assert!(!nav.buffers.contains(&key));
        assert_eq!(nav.buffer_paths(), [files.a.clone(), files.rust.clone()]);
    }

    #[test]
    fn startup_failures_do_not_hide_successes_or_claim_failed_files_opened() {
        let files = Files::new("startup-errors");
        let missing = files.root.join("missing.org");
        let inputs = [missing, files.root.clone(), files.b.clone()];
        let mut nav = navigation_at(&files.a);
        let mut startup = StartupBuffers::start(&inputs, &files.a);
        let mut errors = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(update) = startup.poll(&mut nav, WIDTH, HEIGHT) {
                match update {
                    StartupUpdate::Failed(error) => errors.push(error),
                    StartupUpdate::Finished(paths) => {
                        assert_eq!(paths.as_slice(), std::slice::from_ref(&files.b));
                        break;
                    }
                    StartupUpdate::Reserved | StartupUpdate::Opened(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains("missing.org"));
        assert!(errors[1].contains("expected a file"));
        assert_eq!(nav.buffer_paths(), [files.a.clone(), files.b.clone()]);
    }

    #[test]
    fn startup_completion_preserves_full_buffers_and_explicit_zoom() {
        let files = Files::new("startup-completion-state");
        for zoom in [false, true] {
            let mut document = open_document(&files.a);
            document.partial_zoom = zoom;
            document.fold_return = Some(FoldReturn {
                exact: None,
                heading_line: 1,
                point_line: 2,
                visual_row: 1,
                screen_offset: 0,
            });
            if zoom {
                document.app.source = "* Zoomed section\n".into();
            }
            let buffer = Buffer::Document(Box::new(document)).completed(&files.a, WIDTH, HEIGHT);
            let Buffer::Document(document) = buffer else {
                panic!("expected document");
            };
            assert_eq!(document.partial_zoom, zoom);
            assert_eq!(document.fold_return.unwrap().point_line, 2);
            assert!(document.stage_rx.is_none());
        }
    }

    #[test]
    fn startup_partial_document_finishes_rendering_only_when_selected() {
        let files = Files::new("startup-partial");
        fs::write(&files.b, "* Background section\nBody text.\n".repeat(4000)).unwrap();
        let mut nav = navigation_at(&files.a);
        nav.reserve_background(&files.b);
        let target = super::super::preview::Target {
            key: (files.b.clone(), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        };
        let buffer = load_buffer(&WorkerPermit::for_test(), &target, WIDTH, HEIGHT, None).unwrap();
        let Buffer::Document(document) = &buffer else {
            panic!("expected document");
        };
        assert!(document.stage_rx.is_none());
        assert!(document.app.source.len() < document.source.as_ref().unwrap().len());
        nav.keep_background(&files.b, buffer);
        let saved = nav.window_buffers.get(1).unwrap().clone();
        let visit = nav.visit(saved, Return::Step, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.stage_rx.is_some());
    }

    #[test]
    fn startup_notice_fits_unicode_names_and_sanitizes_controls() {
        let names = [PathBuf::from("目录.org"), PathBuf::from("two.md")];
        assert_eq!(
            startup_notice(&names, 54),
            "other files opened in bg: 目录.org, two.md"
        );
        assert_eq!(
            startup_notice(&names, 34),
            "other files opened in bg: 目录.org"
        );
        assert_eq!(startup_notice(&names, 33), "other files opened in bg");
        assert_eq!(startup_notice(&names, 0), "other files opened in bg");
        let notice = startup_notice(&[PathBuf::from("bad\x1b.org")], 54);
        assert!(!notice.contains('\x1b'));
    }

    #[test]
    fn startup_pending_poll_has_no_allocations() {
        let files = Files::new("startup-idle");
        let mut nav = navigation_at(&files.a);
        let (send, recv) = std::sync::mpsc::channel();
        let mut startup = StartupBuffers {
            planning: Some(WorkerJob::spawn("test-startup-pending", move |_| {
                recv.recv().map_err(|error| error.to_string())
            })),
            queue: VecDeque::new(),
            active: None,
            opened: Vec::new(),
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(startup.poll(&mut nav, WIDTH, HEIGHT).is_none());
            }
        });
        assert_eq!(allocations, 0);
        send.send(Vec::new()).unwrap();
    }

    type DocumentState = (
        Vec<usize>,
        usize,
        usize,
        bool,
        Option<usize>,
        Option<String>,
    );

    fn document_state(app: &App) -> DocumentState {
        let mut folded: Vec<_> = app.folded.iter().map(|(offset, _)| offset).collect();
        folded.sort_unstable();
        (
            folded,
            app.cursor,
            app.top,
            app.show_drawers,
            app.narrowed_to,
            app.search().map(|search| search.query.clone()),
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Fold Alpha, show drawers, narrow to Beta and scroll inside it.
    fn arrange_a(app: &mut App) {
        app.set_fold(Some(true));
        app.key(key(KeyCode::Char('d')));
        let beta = app
            .outline
            .iter()
            .find(|item| item.path == "Beta")
            .unwrap()
            .offset;
        app.select_heading(beta);
        app.zoom_content().unwrap();
        app.move_point(30);
        app.top = app.cursor - 5;
    }

    fn heading_row(app: &App, title: &str) -> usize {
        let offset = app
            .outline
            .iter()
            .find(|item| item.path == title)
            .unwrap()
            .offset;
        app.view
            .headings
            .iter()
            .find(|heading| heading.offset == offset)
            .unwrap()
            .row
    }

    fn open_source(path: &Path) -> SourceView {
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, WIDTH, HEIGHT).unwrap();
        view.wait_for_outline();
        view
    }

    impl Navigation {
        /// Follow a document link and finish the job that opens it.
        fn follow_now(&mut self, link: &FileLink) -> io::Result<()> {
            let Follow::Open(mut job) = self.follow_document_link(link, WIDTH, HEIGHT) else {
                return Ok(());
            };
            loop {
                let opened = wait_for_opened(&job);
                match self.finish_open(opened, WIDTH, HEIGHT)? {
                    Finished::Next(next) => job = next,
                    Finished::Done(_) => return Ok(()),
                }
            }
        }
    }

    fn wait_for_opened(job: &OpenJob) -> Opened {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(result) = job.poll() {
                return result.unwrap();
            }
            assert!(Instant::now() < deadline, "open job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_source(job: &SourceJob) -> Provider<Box<SourceView>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(result) = job.poll() {
                let Opened::Source(view) = result.unwrap() else {
                    panic!("source view");
                };
                return view;
            }
            assert!(Instant::now() < deadline, "source job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_open(job: &OpenJob) -> Provider<Box<SourceView>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(result) = job.poll() {
                let Opened::Source(view) = result.unwrap() else {
                    panic!("source view");
                };
                return view;
            }
            assert!(Instant::now() < deadline, "source job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Show a visit that went off the UI thread.
    fn finish_pending_visit(nav: &mut Navigation, visit: Visit) {
        match visit {
            Visit::Pending(pending) => {
                let deadline = Instant::now() + Duration::from_secs(10);
                let opened = loop {
                    if let Some(result) = pending.job.poll() {
                        break result.unwrap();
                    }
                    assert!(Instant::now() < deadline, "visit job did not finish");
                    std::thread::sleep(Duration::from_millis(1));
                };
                match opened {
                    Opened::FreshSource(prepared) => {
                        let view = nav.checked_fresh_source(*prepared).unwrap();
                        nav.finish_visit(pending.route, view);
                    }
                    Opened::Source(view) => nav.finish_visit(pending.route, view),
                    Opened::Document(document) => {
                        nav.finish_visit_document(pending.route, *document)
                    }
                    Opened::RetainedMode(checked) => {
                        let next = nav.finish_retained_mode(*checked, pending.saved, WIDTH, HEIGHT);
                        finish_pending_visit(nav, next);
                    }
                    _ => panic!("a visit opens a source view or a document"),
                }
            }
            Visit::Shown => {}
            Visit::Failed(_, error) => panic!("{error}"),
        }
    }

    /// A visit whose file cannot be read again: the job fails and the
    /// return is settled as the event loop settles it.
    fn fail_pending_visit(nav: &mut Navigation, visit: Visit) {
        let Visit::Pending(pending) = visit else {
            panic!("the file is read off the UI thread");
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = loop {
            if let Some(result) = pending.job.poll() {
                break result.err().expect("the file is gone");
            }
            assert!(Instant::now() < deadline, "visit job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        };
        let message = pending.failure_message(&error);
        nav.return_failed(pending.saved, pending.route);
        nav.echo(message);
    }

    #[test]
    fn leaving_a_buffer_keeps_distinct_marks_on_one_displayed_row() {
        let (app, first, second) = crate::tui::mark_ring::test_support::same_row_marks("leave.org");
        app.buffer.marks().push(first.clone());
        let mut nav = Navigation::new(app, None, false, PathBuf::from("leave.org"));
        nav.leave_marks(true);
        let kept: Vec<_> = nav
            .global_marks
            .earlier_files
            .iter()
            .map(|saved| saved.mark.clone())
            .collect();
        assert_eq!(kept, vec![first, second]);
    }

    #[test]
    fn a_global_mark_reopens_on_its_line_after_the_file_changed() {
        let files = Files::new("global-rebase");
        let mut nav = navigation_at(&files.a);
        let row = nav.app.view.row_for_line(69).unwrap();
        nav.app.set_point_row(row);
        let saved = nav.location();
        assert_eq!(saved.mark.source_line, 69);
        assert_eq!(nav.app.source.lines().nth(68), Some("beta paragraph 30"));
        // The buffer is gone: another window shows another file and the
        // text on disk gained lines above the mark.
        let mut text = fs::read_to_string(&files.a).unwrap();
        text.insert_str(0, "inserted one\ninserted two\ninserted three\n");
        fs::write(&files.a, text).unwrap();
        let mut nav = navigation_at(&files.b);
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let mark = nav.app.current_mark().unwrap();
        assert_eq!(mark.source_line, 72);
        assert_eq!(nav.app.source.lines().nth(71), Some("beta paragraph 30"));
        assert!(mark.exact.is_some());
    }

    #[test]
    fn a_global_mark_on_a_removed_line_lands_on_its_clamped_line() {
        let files = Files::new("global-removed");
        let mut nav = navigation_at(&files.a);
        let row = nav.app.view.row_for_line(69).unwrap();
        nav.app.set_point_row(row);
        let saved = nav.location();
        let text = fs::read_to_string(&files.a)
            .unwrap()
            .replace("beta paragraph 30\n", "beta paragraph thirty\n");
        fs::write(&files.a, text).unwrap();
        let mut nav = navigation_at(&files.b);
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let mark = nav.app.current_mark().unwrap();
        // The anchor is gone: no byte is guessed, the saved line is clamped.
        assert_eq!(mark.source_line, 69);
        assert_eq!(mark.source_column, 1);
    }

    #[test]
    fn deleted_complete_org_and_markdown_buffers_return_from_memory() {
        for open_first in [false, true] {
            let files = Files::new(if open_first {
                "deleted-markdown"
            } else {
                "deleted-org"
            });
            let markdown = files.root.join("notes.md");
            let mut markdown_text = String::from("# Notes\nA retained Markdown paragraph.\n");
            for line in 0..40 {
                markdown_text.push_str(&format!("Paragraph {line}.\n"));
            }
            fs::write(&markdown, markdown_text).unwrap();
            let path = if open_first { &markdown } else { &files.a };
            let mut nav = navigation_at(&files.a);
            if open_first {
                nav.follow_now(&files.link(&markdown, None)).unwrap();
                nav.app
                    .set_point_row(nav.app.content_range().1.saturating_sub(2));
                nav.app.keep_point_visible();
                nav.app.top = nav.app.cursor.saturating_sub(4);
            } else {
                arrange_a(&mut nav.app);
            }
            let state = document_state(&nav.app);
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            fs::remove_file(path).unwrap();

            let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
            finish_pending_visit(&mut nav, visit);
            assert_eq!(nav.current_path, *path);
            assert_eq!(document_state(&nav.app), state);
            if open_first {
                assert!(nav.app.source.contains("retained Markdown paragraph"));
            } else {
                assert!(nav.app.source.contains("Alpha"));
            }
        }
    }

    fn wait_receipt(receipt: &SourceReceipt) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !receipt.ready_for_test() {
            assert!(
                Instant::now() < deadline,
                "resume relinquishes its provider"
            );
            std::thread::yield_now();
        }
    }

    fn source_recovery_fixture(tag: &str, width: usize) -> (Files, Navigation) {
        let files = Files::new(tag);
        let mut nav = navigation_at(&files.a);
        let mut view = open_source(&files.rust);
        view.resize(width, HEIGHT);
        view.set_fold_for_test(0, true);
        view.go_to(83);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(view)),
            Leave::FORWARD,
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        (files, nav)
    }

    fn checked_out_receipt(nav: &mut Navigation, key: &BufferKey) -> Arc<SourceReceipt> {
        let provider = nav
            .reuse(key)
            .unwrap()
            .map(|buffer| match buffer {
                Buffer::Source(view) => view,
                _ => panic!("source provider"),
            })
            .begin_work()
            .unwrap_or_else(|_| panic!("UI provider"));
        let active = provider
            .runtime()
            .and_then(|runtime| nav.store.active_runtime(runtime.buffer));
        let receipt = SourceReceipt::new(provider, nav.buffers.returns_pending.clone(), active);
        nav.buffers.recovering.push(receipt.clone());
        receipt
    }

    #[test]
    fn cancelled_source_resume_retains_identity_bytes_and_window_before_and_after_readiness() {
        use super::super::async_open::resume_source_with;
        for width in [100, 54] {
            for completed in [false, true] {
                let (files, mut nav) = source_recovery_fixture("cancel-resume", width);
                let key = (files.rust.clone(), None);
                let original = match nav
                    .buffers
                    .buried
                    .iter_mut()
                    .find(|entry| entry.key == key)
                    .unwrap()
                    .buffer
                    .payload_mut()
                {
                    Buffer::Source(view) => {
                        if completed {
                            view.zoom_to_target(
                                &JumpTarget::Heading("second".into()),
                                &WorkerPermit::for_test(),
                            )
                            .unwrap();
                            view.named_input_command(Command::ToggleTree);
                        }
                        let capture = super::super::source_view::reload::State::capture(view);
                        (
                            view.view_state(),
                            view.mark(),
                            view.buffer.resource.clone(),
                            capture,
                        )
                    }
                    _ => panic!("source"),
                };
                let receipt = checked_out_receipt(&mut nav, &key);
                let (entered, ready) = mpsc::channel();
                let (release, held) = mpsc::channel();
                let job = resume_source_with(
                    receipt.clone(),
                    ResumeTarget::Mark(SourceMark {
                        exact: None,
                        line: 40,
                        column: 2,
                        screen_offset: 3,
                    }),
                    move |_, permit| {
                        entered.send(()).unwrap();
                        held.recv().unwrap();
                        permit.check()
                    },
                );
                ready.recv_timeout(Duration::from_secs(10)).unwrap();
                let runtime = receipt.runtime.unwrap();
                if completed {
                    release.send(()).unwrap();
                    wait_receipt(&receipt);
                }
                drop(job); // Never poll the result channel.
                if !completed {
                    release.send(()).unwrap();
                }
                wait_receipt(&receipt);
                nav.poll_source_returns();
                assert!(nav.buffers.recovering.is_empty());
                assert_eq!(
                    nav.store.validate(runtime),
                    Ok(super::super::buffer_store::Availability::Ui)
                );
                let view = nav
                    .buffers
                    .buried
                    .iter()
                    .find(|entry| entry.key == key)
                    .unwrap();
                let resource = view.buffer.resource_data();
                // Even disk deletion cannot turn recovery into reopening.
                fs::remove_file(&files.rust).unwrap();
                let saved = nav
                    .file_history
                    .iter()
                    .rev()
                    .find(|mark| mark.path == files.rust)
                    .unwrap()
                    .clone();
                let visit = nav.visit(saved, Return::History, width, HEIGHT);
                finish_pending_visit(&mut nav, visit);
                assert_eq!(shown_runtime(&nav), runtime);
                let view = nav.source_view.as_mut().unwrap();
                assert!(Arc::ptr_eq(&view.buffer.resource, &resource));
                assert_eq!(view.mark(), original.1);
                assert_eq!(view.view_state(), original.0);
                assert!(Arc::ptr_eq(&view.buffer.resource, &original.2));
                assert!(
                    original.3.still_current(view, true),
                    "retained window layout and companion"
                );
                assert_eq!(nav.current_path, files.rust);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn changed_source_preparation_keeps_the_original_receipt_on_cancel_and_failure() {
        for failure in [false, true] {
            let (files, mut nav) = source_recovery_fixture("changed-source-receipt", WIDTH);
            let key = (files.rust.clone(), None);
            let saved = nav
                .file_history
                .iter()
                .rev()
                .find(|mark| mark.path == files.rust)
                .unwrap()
                .clone();
            let receipt = checked_out_receipt(&mut nav, &key);
            let runtime = receipt.runtime.unwrap();
            let origin = nav.resource_snapshot().unwrap().0;
            // The old descriptor is already captured; mutate the path synchronously.
            let old_text = fs::read_to_string(&files.rust).unwrap();
            if failure {
                fs::remove_file(&files.rust).unwrap();
                fs::create_dir(&files.rust).unwrap();
            } else {
                let replacement = files.root.join("replacement.rs");
                fs::write(&replacement, old_text.replace("first", "fresh")).unwrap();
                let old_modified = fs::metadata(&files.rust).unwrap().modified().unwrap();
                fs::File::open(&replacement)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(old_modified))
                    .unwrap();
                fs::rename(replacement, &files.rust).unwrap();
            }
            let mut job =
                resume_buried_source(receipt.clone(), ResumeTarget::Mark(saved.source_mark()));
            job.wait_ready();
            if failure {
                assert!(job.poll().unwrap().is_err());
            }
            // A completed fresh result has not consumed the original lease either.
            drop(job);
            wait_receipt(&receipt);
            nav.poll_source_returns();
            assert_eq!(
                nav.store.validate(runtime),
                Ok(super::super::buffer_store::Availability::Ui)
            );
            assert!(nav
                .buffers
                .buried
                .iter()
                .any(|entry| entry.buffer.runtime() == Some(runtime)));
            assert!(Arc::ptr_eq(&origin, &nav.resource_snapshot().unwrap().0));
            if failure {
                fs::remove_dir(&files.rust).unwrap();
                fs::write(&files.rust, old_text.replace("first", "fresh")).unwrap();
            }
            let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
            finish_pending_visit(&mut nav, visit);
            assert!(nav
                .source_view
                .as_ref()
                .unwrap()
                .resource
                .text()
                .unwrap()
                .contains("fn fresh"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_source_result_cannot_revive_a_killed_retained_runtime() {
        let (files, mut nav) = source_recovery_fixture("fresh-source-killed", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let old = fs::read_to_string(&files.rust).unwrap();
        let replacement = files.root.join("replacement.rs");
        fs::write(&replacement, old.replace("first", "fresh")).unwrap();
        fs::rename(replacement, &files.rust).unwrap();
        let mut job = resume_buried_source(receipt, ResumeTarget::Keep);
        job.wait_ready();
        nav.store.kill(runtime.buffer).unwrap();
        let Opened::FreshSource(prepared) = job.wait_result().unwrap() else {
            panic!("fresh source candidate")
        };
        assert!(nav.checked_fresh_source(*prepared).is_err());
        assert_eq!(nav.current_path, files.b);
    }

    #[cfg(unix)]
    #[test]
    fn fresh_source_resize_retains_origin_and_target_publication_guards() {
        for superseded in [false, true] {
            let (files, mut nav) = source_recovery_fixture("fresh-source-resize-guards", WIDTH);
            let key = (files.rust.clone(), None);
            let saved = nav
                .file_history
                .iter()
                .rev()
                .find(|mark| mark.path == files.rust)
                .unwrap()
                .clone();
            let receipt = checked_out_receipt(&mut nav, &key);
            let runtime = receipt.runtime.unwrap();
            let replacement = files.root.join("replacement.rs");
            let text = fs::read_to_string(&files.rust)
                .unwrap()
                .replace("first", "fresh");
            fs::write(&replacement, text).unwrap();
            fs::rename(replacement, &files.rust).unwrap();
            let Visit::Pending(mut pending) = nav.visit(saved, Return::History, WIDTH, HEIGHT)
            else {
                panic!("source return")
            };
            pending.job.wait_ready();
            let size = super::super::ScreenSize {
                width: 54,
                height: 20,
            };
            let mut slot = Some(pending);
            assert!(matches!(
                nav.poll_visit(&mut slot, size),
                Some(VisitUpdate::Retrying { .. })
            ));
            slot.as_mut().unwrap().job.wait_ready();
            let selected = if superseded {
                let path = files.root.join("selected.org");
                fs::write(&path, "* Selected\n").unwrap();
                nav.follow_now(&files.link(&path, None)).unwrap();
                path
            } else {
                nav.store.kill(runtime.buffer).unwrap();
                files.b.clone()
            };
            assert!(matches!(
                nav.poll_visit(&mut slot, size),
                Some(VisitUpdate::ReturnFailed(_))
            ));
            assert_eq!(nav.current_path, selected);
        }
    }

    #[test]
    fn source_resume_launch_failure_and_unwind_return_the_lease() {
        use super::super::async_open::resume_source_with;
        for launch in [false, true] {
            let (files, mut nav) = source_recovery_fixture("resume-failure", WIDTH);
            let key = (files.rust.clone(), None);
            let receipt = checked_out_receipt(&mut nav, &key);
            let runtime = receipt.runtime.unwrap();
            if launch {
                WorkerJob::<()>::fail_next_start_for_test();
            }
            let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| {
                panic!("scripted resume unwind")
            });
            assert!(job.wait_result().is_err());
            drop(job);
            wait_receipt(&receipt);
            nav.poll_source_returns();
            assert!(nav.buffers.contains(&key));
            assert_eq!(
                nav.store.validate(runtime),
                Ok(super::super::buffer_store::Availability::Ui)
            );
        }
    }

    #[test]
    fn source_resume_keeps_readiness_until_the_receipt_can_be_taken() {
        use super::super::async_open::resume_source_with;
        let (files, mut nav) = source_recovery_fixture("resume-signal-race", WIDTH);
        let receipt = checked_out_receipt(&mut nav, &(files.rust.clone(), None));
        let runtime = receipt.runtime.unwrap();
        let mut job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
        job.wait_ready();
        // A cancelled older waiter can briefly take the envelope after its
        // last cancellation check. Readiness must survive that short race.
        let older_waiter = receipt.hold_for_test();
        assert!(job.poll().is_none());
        drop(older_waiter);
        let Opened::Source(view) = job.poll().unwrap().unwrap() else {
            panic!("source");
        };
        nav.finish_visit(Return::History, view);
        assert_eq!(shown_runtime(&nav), runtime);
    }

    #[test]
    fn source_resume_deadline_keeps_a_still_running_return_charged() {
        let (files, mut nav) = source_recovery_fixture("resume-deadline", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let running = receipt.hold_for_test();
        let (job, _send) = receipt.expired_job_for_test();
        assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
        drop(job);
        nav.poll_source_returns();
        assert_eq!(nav.buffers.recovering.len(), 1);
        assert_eq!(
            nav.store.validate(runtime),
            Ok(super::super::buffer_store::Availability::CheckedOut)
        );
        drop(running);
        nav.poll_source_returns();
        assert!(nav.buffers.recovering.is_empty());
        assert!(nav.buffers.contains(&key));
        assert_eq!(
            nav.store.validate(runtime),
            Ok(super::super::buffer_store::Availability::Ui)
        );
    }

    #[test]
    fn cancelled_source_resume_keeps_managed_peer_folds_unpublished() {
        use super::super::async_open::resume_source_with;
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("resume-peer");
        let text = fs::read_to_string(&files.rust).unwrap().replace(
            "fn second() {}",
            "fn second() {\n    let peer = 1;\n    let more = peer;\n}",
        );
        fs::write(&files.rust, text).unwrap();
        let mut nav = navigation_at(&files.a);
        let mut view = open_source(&files.rust);
        view.set_fold_for_test(0, true);
        view.go_to(83);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(view)),
            Leave::FORWARD,
        );
        let peer_ref = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(peer_ref, 54, 12).unwrap();
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let (entered, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let job = resume_source_with(
            receipt.clone(),
            ResumeTarget::Mark(SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 2,
            }),
            move |_, _| {
                entered.send(()).unwrap();
                held.recv().unwrap();
                Ok(())
            },
        );
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        let Buffer::Source(peer) = &mut nav.attached_window_mut(peer_ref).unwrap().view else {
            panic!("peer source");
        };
        peer.refresh_buffer_state();
        assert!(peer.folded.contains(&0), "attempted landing stays local");
        peer.set_fold_for_test(1, true);
        drop(job);
        release.send(()).unwrap();
        wait_receipt(&receipt);
        nav.poll_source_returns();
        assert_eq!(nav.current_path, files.b);
        let Buffer::Source(peer) = &mut nav.attached_window_mut(peer_ref).unwrap().view else {
            panic!("peer source");
        };
        peer.refresh_buffer_state();
        assert!(peer.folded.contains(&0));
        assert!(peer.folded.contains(&1));
        let saved = nav
            .file_history
            .iter()
            .rev()
            .find(|mark| mark.path == files.rust)
            .unwrap()
            .clone();
        let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(shown_runtime(&nav), runtime);
        let view = nav.source_view.as_ref().unwrap();
        assert!(view.folded.contains(&0));
        assert!(view.folded.contains(&1));
    }

    #[test]
    fn repeated_cancelled_source_visits_wait_for_one_receipt() {
        use super::super::async_open::resume_source_with;
        let (files, mut nav) = source_recovery_fixture("resume-repeat", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let (entered, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, move |_, _| {
            entered.send(()).unwrap();
            held.recv().unwrap();
            Ok(())
        });
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(job);
        let saved = nav
            .file_history
            .iter()
            .rev()
            .find(|mark| mark.path == files.rust)
            .unwrap()
            .clone();
        for _ in 0..8 {
            let Visit::Pending(pending) = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT)
            else {
                panic!("waiting for the same receipt");
            };
            assert_eq!(nav.buffers.recovering.len(), 1);
            assert!(!nav.buffers.contains(&key));
            drop(pending);
        }
        let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
        release.send(()).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(shown_runtime(&nav), runtime);
        nav.poll_source_returns();
        assert!(nav.buffers.recovering.is_empty());
    }

    #[test]
    fn source_receipt_returns_never_revive_a_killed_runtime() {
        use super::super::async_open::resume_source_with;
        let (files, mut nav) = source_recovery_fixture("resume-killed", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
        wait_receipt(&receipt);
        nav.store.kill(runtime.buffer).unwrap();
        drop(job);
        nav.poll_source_returns();
        assert!(!nav.buffers.contains(&key));
        assert!(nav.buffers.recovering.is_empty());
        assert!(nav.store.validate(runtime).is_err());
    }

    #[test]
    fn source_receipt_rejects_a_replaced_resource_without_a_late_landing() {
        use super::super::async_open::resume_source_with;
        for cancelled in [false, true] {
            let (files, mut nav) = source_recovery_fixture("resume-replaced", WIDTH);
            let key = (files.rust.clone(), None);
            let receipt = checked_out_receipt(&mut nav, &key);
            let old = receipt.runtime.unwrap();
            let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
            wait_receipt(&receipt);
            fs::write(&files.rust, "fn replacement() {}\n").unwrap();
            nav.finish_source_open(open_source(&files.rust));
            let replacement = shown_runtime(&nav);
            let mark = nav.location();
            assert_ne!(old, replacement);
            if !cancelled {
                let Opened::Source(view) = job.wait_result().unwrap() else {
                    panic!("source");
                };
                nav.finish_visit(Return::History, view);
            }
            drop(job);
            nav.poll_source_returns();
            assert!(nav.store.validate(old).is_err());
            assert_eq!(shown_runtime(&nav), replacement);
            assert_eq!(nav.location().mark, mark.mark);
            assert!(!nav.buffers.contains(&key));
            assert!(nav.buffers.recovering.is_empty());
        }
    }

    #[test]
    fn source_receipt_rejects_a_changed_active_nonce_even_with_the_same_bytes() {
        use super::super::async_open::resume_source_with;
        for dispose in [false, true] {
            let (files, mut nav) = source_recovery_fixture("resume-nonce-replaced", WIDTH);
            let key = (files.rust.clone(), None);
            let resource = nav
                .buffers
                .buried
                .iter()
                .find(|entry| entry.key == key)
                .unwrap()
                .buffer
                .resource_data();
            let receipt = checked_out_receipt(&mut nav, &key);
            let old = receipt.runtime.unwrap();
            let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
            wait_receipt(&receipt);
            let replacement = nav
                .store
                .add_interpretation(old.buffer, (), &crate::mode::RUST_MODE)
                .unwrap();
            let replacement_runtime = replacement.lease.runtime();
            nav.store
                .admit_resource(replacement_runtime, resource)
                .unwrap();
            nav.store.activate(replacement_runtime).unwrap();
            if dispose {
                drop(replacement);
            }
            drop(job);
            nav.poll_source_returns();
            assert!(!nav.buffers.contains(&key));
            assert!(nav.buffers.recovering.is_empty());
            assert!(nav.store.validate(old).is_err());
            assert_eq!(nav.current_path, files.b);
        }
    }

    #[test]
    fn source_receipt_capacity_falls_back_to_a_fresh_open_without_an_error() {
        let files = Files::new("resume-capacity");
        let mut nav = navigation_at(&files.a);
        let mut guards = Vec::new();
        for index in 0..MAX_BURIED {
            let path = files.root.join(format!("held-{index}.rs"));
            fs::write(&path, "fn held() {}\n").unwrap();
            let provider = nav.admit_provider(Provider::provisional(
                (path.clone(), None).into(),
                Buffer::Source(Box::new(open_source(&path))),
            ));
            nav.buffers.bury((path.clone(), None), provider);
            let receipt = checked_out_receipt(&mut nav, &(path, None));
            guards.push(receipt.hold_for_test());
        }
        assert_eq!(nav.buffers.recovering.len(), MAX_BURIED);
        nav.buffers.bury(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
        );
        assert!(nav.buffers.buried.is_empty());
        let mut saved = nav.location();
        saved.path = files.rust.clone();
        saved.mark.exact = None;
        saved.mark.source_line = 40;
        saved.mark.source_column = 1;
        let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(nav.source_view.as_ref().unwrap().mark().line, 40);
        assert!(nav.source_view.as_ref().unwrap().resume_origin.is_none());
        drop(guards);
        nav.poll_source_returns();
        assert!(nav.buffers.recovering.is_empty());
        assert!(nav.buffers.buried.len() <= MAX_BURIED);
    }

    #[test]
    fn idle_source_receipt_collection_does_not_scan_or_allocate() {
        let (files, mut nav) = source_recovery_fixture("resume-idle", WIDTH);
        let receipt = checked_out_receipt(&mut nav, &(files.rust.clone(), None));
        // Deliberately hold the slot: idle collection must not enter its mutex.
        let (_, allocations) = receipt.with_locked_slot_for_test(|| {
            crate::alloc_count::count_allocations(|| {
                for _ in 0..1000 {
                    nav.poll_source_returns();
                }
            })
        });
        assert_eq!(allocations, 0);
        assert_eq!(receipt.recover_probes_for_test(), 0);
        assert_eq!(nav.buffers.recovering.len(), 1);
        drop(receipt);
    }

    #[test]
    fn a_deleted_source_buffer_restarts_its_worker_from_retained_bytes() {
        let files = Files::new("deleted-source");
        let mut nav = navigation_at(&files.a);
        let mut source = open_source(&files.rust);
        source.restore_external_mark(crate::tui::SourceMark {
            exact: None,
            line: 40,
            column: 1,
            screen_offset: 3,
        });
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(source)),
            Leave::FORWARD,
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        fs::remove_file(&files.rust).unwrap();

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        let Visit::Pending(pending) = visit else {
            panic!("a buried source is prepared from its retained bytes");
        };
        let opened = pending.job.wait_result().unwrap();
        let Opened::Source(view) = opened else {
            panic!("the retained source worker returns a source view");
        };
        nav.finish_visit(pending.route, view);
        let restored = nav.source_view.as_mut().unwrap();
        assert_eq!(restored.mark().line, 40);
        assert!(restored
            .buffer
            .resource
            .text()
            .unwrap()
            .contains("fn first"));
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn incomplete_deleted_buffer_fails_without_replacing_the_current_view() {
        let files = Files::new("deleted-incomplete");
        let mut nav = navigation_at(&files.a);
        nav.partial_zoom = true;
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        fs::remove_file(&files.a).unwrap();

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        fail_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.app.source.contains("B1"));
        assert!(nav
            .app
            .echo_message
            .as_deref()
            .is_some_and(
                |message| message.contains("Could not reopen file") && message.contains("a.org")
            ));
    }

    #[test]
    fn an_evicted_deleted_buffer_fails_then_older_history_still_opens() {
        let files = Files::new("deleted-evicted");
        let markdown = files.root.join("older.md");
        fs::write(
            &markdown,
            "# Older\nThis history entry remains available.\n",
        )
        .unwrap();
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&markdown, None)).unwrap();
        nav.follow_now(&files.link(&files.a, None)).unwrap();
        nav.follow_now(&files.link(&files.b, None)).unwrap();

        for index in 0..MAX_BURIED {
            let path = files.root.join(format!("filler-{index}.org"));
            fs::write(&path, "* Filler\n").unwrap();
            nav.buffers.bury(
                (path.clone(), None),
                Buffer::Document(Box::new(open_document(&path))),
            );
        }
        assert!(!nav.buffers.contains(&(files.a.clone(), None)));
        fs::remove_file(&files.a).unwrap();

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        fail_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        let next = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, next);
        assert_eq!(nav.current_path, markdown);
        assert!(nav.app.source.contains("history entry remains available"));
    }

    #[cfg(unix)]
    #[test]
    fn cached_mode_return_rejects_equal_mtime_replacement() {
        let files = Files::new("mode-return-stamp");
        let mut nav = navigation_at(&files.a);
        let old = nav.resource_snapshot().unwrap().0;
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let text = old.text().unwrap().replace("Alpha", "Other");
        let replacement = files.root.join("replacement");
        fs::write(&replacement, text.as_bytes()).unwrap();
        fs::File::open(&replacement)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old.modified.unwrap()))
            .unwrap();
        fs::rename(replacement, &files.a).unwrap();
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        assert!(matches!(visit, Visit::Pending(_)));
        assert_eq!(nav.major_mode(), &crate::mode::FUNDAMENTAL_MODE);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.major_mode(), &crate::mode::ORG_MODE);
        assert_eq!(nav.resource_snapshot().unwrap().0.text().unwrap(), text);
        assert!(!Arc::ptr_eq(&old, &nav.resource_snapshot().unwrap().0));
    }

    #[test]
    fn retained_document_return_rejects_a_superseded_origin() {
        let files = Files::new("retained-origin");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        let Visit::Pending(mut pending) = visit else {
            panic!("disk freshness runs on the worker")
        };
        pending.job.wait_ready();
        let replacement = files.root.join("selected.org");
        fs::write(&replacement, "* Selected\n").unwrap();
        nav.follow_now(&files.link(&replacement, None)).unwrap();
        let before = nav.resource_snapshot().unwrap().0;
        let mut slot = Some(pending);
        let update = nav.poll_visit(
            &mut slot,
            crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
        );
        assert!(matches!(update, Some(super::VisitUpdate::ReturnFailed(_))));
        assert_eq!(nav.current_path, replacement);
        assert!(Arc::ptr_eq(&before, &nav.resource_snapshot().unwrap().0));
    }

    #[cfg(unix)]
    #[test]
    fn retained_returns_reject_equal_mtime_replacement_in_every_mode() {
        for name in ["a.org", "previous.md", "code.rs"] {
            let files = Files::new(&format!("stamp-return-{name}"));
            let path = files.root.join(name);
            if name.ends_with(".md") {
                fs::write(&path, "# Before\nbody\n").unwrap();
            }
            let mut nav = navigation_at(&files.b);
            nav.follow_now(&files.link(&path, None)).unwrap();
            let resource = nav.resource_snapshot().unwrap().0;
            let text = resource.text().unwrap().to_owned();
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            let replacement = files.root.join("replacement");
            let changed = text
                .replace("Alpha", "Other")
                .replace("Before", "After!")
                .replace("first", "fresh");
            assert_ne!(changed, text);
            assert_eq!(changed.len(), text.len());
            fs::write(&replacement, changed.as_bytes()).unwrap();
            fs::File::open(&replacement)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(resource.modified.unwrap()))
                .unwrap();
            fs::rename(&replacement, &path).unwrap();
            let metadata = fs::metadata(&path).unwrap();
            assert_eq!(metadata.modified().unwrap(), resource.modified.unwrap());
            assert_eq!(metadata.len(), resource.bytes.len() as u64);
            assert_ne!(
                Some(crate::resource::FileStamp::from_metadata(&metadata)),
                resource.file_stamp
            );
            assert!(!resource.retained_file_is_usable(
                &path,
                None,
                true,
                &WorkerPermit::for_test()
            ));
            let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
            assert_eq!(nav.current_path, files.b, "validation is asynchronous");
            finish_pending_visit(&mut nav, visit);
            assert_eq!(nav.current_path, path);
            let accepted = nav.resource_snapshot().unwrap().0;
            assert_eq!(accepted.text().unwrap(), changed);
            assert!(!Arc::ptr_eq(&accepted, &resource));
        }
    }

    #[test]
    fn non_missing_metadata_errors_do_not_reuse_buried_memory() {
        let files = Files::new("metadata-error");
        let key = (files.rust.clone(), None);
        let mut buffers = BufferList::default();
        buffers.bury(
            key.clone(),
            Buffer::Source(Box::new(open_source(&files.rust))),
        );
        let moved_root = files.root.with_extension("moved");
        fs::rename(&files.root, &moved_root).unwrap();
        fs::write(&files.root, "not a directory").unwrap();

        let retained = buffers
            .take(&key)
            .expect("extraction performs no filesystem probe");
        let resource = retained.payload().resource_data();
        assert!(!resource.retained_file_is_usable(&key.0, None, true, &WorkerPermit::for_test()));
        fs::remove_file(&files.root).unwrap();
        fs::rename(moved_root, &files.root).unwrap();
    }

    #[test]
    fn a_document_link_leaves_the_window_alone_until_its_job_lands() {
        let files = Files::new("follow-off-thread");
        let mut nav = navigation_at(&files.a);
        let Follow::Open(job) =
            nav.follow_document_link(&files.link(&files.b, None), WIDTH, HEIGHT)
        else {
            panic!("a file that is not on screen opens in a job");
        };
        // Nothing was read or shown on the calling thread: the window, the
        // history and the buffer list are as they were.
        assert_eq!(nav.current_path, files.a);
        assert!(nav.file_history.is_empty());
        assert!(!nav.buffers.contains(&(files.a.clone(), None)));
        // A superseded or cancelled job changes nothing either.
        drop(job);
        assert_eq!(nav.current_path, files.a);
        assert!(nav.file_history.is_empty());
        // Finishing the job switches exactly as the synchronous follow did.
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(nav.current_path, files.b);
        assert_eq!(nav.file_history.len(), 1);
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
    }

    #[test]
    fn changed_permissions_do_not_publish_an_unvalidated_retained_document() {
        use std::os::unix::fs::PermissionsExt;
        let files = Files::new("follow-buried-no-read");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.app.move_point(3);
        let point = nav.app.cursor;
        // a.org is buried; make it unreadable without changing its mtime.
        fs::set_permissions(&files.a, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&files.a).is_ok() {
            // Permissions do not bind this user (root).
            return;
        }
        let accepted = nav.resource_snapshot().unwrap().0;
        let error = nav.follow_now(&files.link(&files.a, None)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(nav.current_path, files.b);
        assert!(Arc::ptr_eq(&accepted, &nav.resource_snapshot().unwrap().0));
        fs::set_permissions(&files.a, fs::Permissions::from_mode(0o644)).unwrap();
        nav.follow_now(&files.link(&files.a, None)).unwrap();
        assert_eq!(nav.current_path, files.a);
        // b.org left its own buffer behind, point and all.
        assert!(nav.buffers.contains(&(files.b.clone(), None)));
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(nav.app.cursor, point);
    }

    #[test]
    fn a_failed_link_gives_the_buried_buffer_back() {
        let files = Files::new("follow-failed-buried");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let error = nav
            .follow_now(&files.link(&files.a, Some("*No such heading")))
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(nav.current_path, files.b);
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
    }

    #[test]
    fn an_org_id_lookup_runs_in_a_job_and_reports_a_missing_id() {
        let files = Files::new("follow-id-lookup");
        let root = files.root.clone();
        let job = OpenJob::spawn(
            "id:org:nowhere".to_owned(),
            "Org ID lookup",
            move |permit| lookup_id(permit, &root, "org:nowhere"),
        );
        let mut nav = navigation_at(&files.a);
        let opened = wait_for_opened(&job);
        let error = nav
            .finish_open(opened, WIDTH, HEIGHT)
            .err()
            .expect("the ID is nowhere");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn mode_commands_show_the_buffer_again_in_place_keeping_point() {
        let files = Files::new("mode-switch");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.app.move_point(12);
        let line = nav.location().mark.source_line;
        assert!(line > 1);
        let order = window_order(&nav);
        // Org to text-mode: the raw text in the source view.
        let visit = nav.set_major_mode(&crate::mode::TEXT_MODE, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert!(nav.source_view.is_some(), "text-mode shows the raw text");
        assert_eq!(nav.major_mode(), &crate::mode::TEXT_MODE);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(nav.location().mark.source_line, line);
        assert_eq!(window_order(&nav), order);
        assert!(!nav.buffers.contains(&(files.b.clone(), None)));
        // And back: org-mode shows the document again.
        let visit = nav.set_major_mode(&crate::mode::ORG_MODE, WIDTH, HEIGHT);
        assert!(matches!(visit, Visit::Pending(_)));
        finish_pending_visit(&mut nav, visit);
        assert!(nav.source_view.is_none());
        assert_eq!(nav.major_mode(), &crate::mode::ORG_MODE);
        assert_eq!(nav.location().mark.source_line, line);
        assert_eq!(window_order(&nav), order);
        assert!(!nav.buffers.contains(&(files.b.clone(), None)));
        // `q` still goes back to the file before.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn managed_document_peer_restores_its_independent_mode_view() {
        use crate::tui::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("managed-document-mode-state");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut peer.view else {
            panic!("document peer");
        };
        arrange_a(&mut doc.app);
        doc.app.start_search(1);
        doc.app.search_mut().unwrap().query = "body".to_owned();
        doc.app.refresh_search();
        let state = document_state(&doc.app);
        let mark = doc.app.current_mark();
        let primary_narrowing = nav.app.narrowed_to;
        for _ in 0..2 {
            let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
            finish_pending_visit(&mut nav, visit);
        }
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut peer.view else {
            panic!("restored document peer");
        };
        assert_eq!(document_state(&doc.app), state);
        assert_eq!(doc.app.current_mark(), mark);
        assert_eq!((doc.app.width, doc.app.height), (54, 12));
        assert_eq!(nav.app.narrowed_to, primary_narrowing);
    }

    #[test]
    fn fundamental_toggle_retains_document_state_and_buffer_identity() {
        let files = Files::new("fundamental-document");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        nav.app.tree_visible = true;
        let before = document_state(&nav.app);
        let mark = nav.location();
        let order = window_order(&nav);
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.major_mode(), &crate::mode::FUNDAMENTAL_MODE);
        let literal = nav.location().source_mark();
        let expected = mark.source_mark();
        assert_eq!(
            (literal.line, literal.column, literal.screen_offset),
            (expected.line, expected.column, expected.screen_offset)
        );
        assert!(
            literal.exact.is_some(),
            "literal interpretation owns its raw snapshot point"
        );
        assert_eq!(
            expected.exact, literal.exact,
            "a prepared position converts through its copied origin"
        );
        assert_eq!(window_order(&nav), order);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.major_mode(), &crate::mode::ORG_MODE);
        assert_eq!(document_state(&nav.app), before);
        assert!(nav.app.tree_visible);
        assert_eq!(nav.location().source_mark(), mark.source_mark());
        assert!(!nav.buffers.contains(&(files.a.clone(), None)));
        assert_eq!(nav.mode_views.buried.len(), 1);
    }

    #[test]
    fn fundamental_toggle_restores_content_selected_source_and_document_modes() {
        let files = Files::new("fundamental-detected-modes");
        for (name, text, expected) in [
            (
                "misleading.rs",
                "# -*- python -*-\ndef answer():\n    return True\n",
                &crate::mode::PYTHON_MODE,
            ),
            (
                "notes",
                "# -*- org -*-\n* Detected\nbody\n",
                &crate::mode::ORG_MODE,
            ),
        ] {
            let path = files.root.join(name);
            fs::write(&path, text).unwrap();
            let mut nav = navigation_at(&files.a);
            let next = if expected.document().is_some() {
                Buffer::Document(Box::new(open_document(&path)))
            } else {
                Buffer::Source(Box::new(open_source(&path)))
            };
            nav.switch_buffer((path, None), next, Leave::FORWARD);
            let resource = nav.resource_snapshot().unwrap().0;
            for mode in [&crate::mode::FUNDAMENTAL_MODE, expected] {
                let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
                finish_pending_visit(&mut nav, visit);
                assert_eq!(nav.major_mode(), mode);
                assert!(Arc::ptr_eq(&nav.resource_snapshot().unwrap().0, &resource));
            }
        }
    }

    #[test]
    fn fundamental_toggle_restores_rust_and_releases_both_providers_on_kill() {
        let files = Files::new("fundamental-rust");
        let path = files.root.join("sample.rs");
        fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (path.clone(), None),
            Buffer::Source(Box::new(open_source(&path))),
            Leave::FORWARD,
        );
        use super::super::window::CompanionView;
        let view = nav.source_view.as_mut().unwrap();
        view.restore_external_mark(crate::tui::SourceMark {
            exact: None,
            line: 2,
            column: 4,
            screen_offset: 1,
        });
        view.set_tree_focus(true);
        view.companion_mut().unwrap().shown = true;
        let mark = nav.location();
        let order = window_order(&nav);
        for mode in [&crate::mode::FUNDAMENTAL_MODE, &crate::mode::RUST_MODE] {
            let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
            finish_pending_visit(&mut nav, visit);
            assert_eq!(nav.major_mode(), mode);
            assert_eq!(nav.location().source_mark(), mark.source_mark());
            assert_eq!(window_order(&nav), order);
            let label = super::super::modeline(nav.source_view.as_ref().unwrap(), WIDTH);
            let plain = ov_text::strip_ansi(&label);
            assert!(plain.contains(mode.label));
        }
        let view = nav.source_view.as_ref().unwrap();
        assert!(view.tree_focused() && view.companion().unwrap().shown);
        assert_eq!(nav.mode_views.buried.len(), 1);
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert!(!nav.mode_views.contains(&(path.clone(), None)));
        assert!(!nav.buffers.contains(&(path, None)));
    }

    #[test]
    fn a_special_buffer_keeps_its_mode() {
        let files = Files::new("mode-special");
        let mut nav = navigation_at(&files.a);
        let log_path = PathBuf::from(message_log::LOG_PATH);
        let app = App::new("* INFO one\n", &log_path, WIDTH, HEIGHT);
        nav.switch_buffer(
            (log_path.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
            Leave::FORWARD,
        );
        let visit = nav.set_major_mode(&crate::mode::TEXT_MODE, WIDTH, HEIGHT);
        assert!(matches!(visit, Visit::Failed(..)));
        assert_eq!(nav.major_mode(), &crate::mode::LOG_MODE);
    }

    #[test]
    fn history_returns_to_a_buried_document_exactly_as_left() {
        let files = Files::new("history");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        // Leave with an isearch open, as a click on a link does.
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "beta".to_owned();
        nav.app.refresh_search();
        nav.app.wait_for_search_work();
        let left = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(nav.current_path, files.b);
        assert!(nav.buffers.contains(&(files.a.clone(), None)));

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(document_state(&nav.app), left);
        assert!(nav.buffers.contains(&(files.b.clone(), None)));
    }

    #[test]
    fn a_directory_link_leaves_the_view_and_names_the_directory() {
        let files = Files::new("directory-link");
        let mut nav = navigation_at(&files.a);
        let link = FileLink {
            path: files.root.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
            panic!("a directory opened without worker validation");
        };
        let error = loop {
            if let Some(result) = job.poll() {
                break result.err().expect("a directory is not a source buffer");
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert!(error.contains("target is a directory: "), "{error}");
        assert_eq!(nav.current_path, files.a);
        assert!(nav.source_view.is_none());
        let read = super::file_link_bytes(&FileLink {
            path: files.root.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        })
        .unwrap_err();
        assert!(error.ends_with(&read.to_string()));
    }

    #[test]
    fn following_a_link_back_keeps_the_buried_folds_and_drawers() {
        let files = Files::new("link");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        let (folded, _, _, drawers, _, _) = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        assert_eq!(nav.current_path, files.a);
        let (now_folded, cursor, _, now_drawers, narrowed, _) = document_state(&nav.app);
        assert_eq!(now_folded, folded);
        assert_eq!(now_drawers, drawers);
        // Gamma lies outside the narrowed Beta subtree, so the link widens.
        assert_eq!(narrowed, None);
        assert_eq!(cursor, heading_row(&nav.app, "Gamma"));
        // The history holds both files; `q` goes back to b, then a.
        assert_eq!(nav.file_history.len(), 2);
    }

    #[test]
    fn bury_at_the_starting_file_goes_back_while_there_is_history() {
        let files = Files::new("root-quit");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        assert_eq!(nav.current_path, files.a);
        // Back at the starting file by a link, `q` goes back to b.org.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        // With no history left, `q` quits.
        assert!(nav.bury_buffer(WIDTH, HEIGHT).is_none());
    }

    #[test]
    fn history_keeps_one_entry_per_buffer_where_it_was_last_left() {
        let files = Files::new("history-dedup");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        let gamma = nav.location();
        nav.follow_now(&files.link(&files.rust, None)).unwrap();
        // a was left twice; only the later departure, at Gamma, is kept.
        let history: Vec<_> = nav.file_history.iter().map(|e| e.path.clone()).collect();
        assert_eq!(history, [files.b.clone(), files.a.clone()]);
        assert_eq!(nav.file_history[1].mark, gamma.mark);
        // `q` goes back through each buffer once, newest first.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.bury_buffer(WIDTH, HEIGHT).is_none());
    }

    #[test]
    fn history_drops_its_oldest_entries_past_the_cap() {
        let files = Files::new("history-cap");
        let mut nav = navigation_at(&files.a);
        let location = nav.location();
        for index in 0..MAX_FILE_HISTORY + 5 {
            nav.remember(FileMark {
                path: files.root.join(format!("f{index}.org")),
                ..location.clone()
            });
        }
        assert_eq!(nav.file_history.len(), MAX_FILE_HISTORY);
        assert_eq!(nav.file_history[0].path, files.root.join("f5.org"));
        let newest = files.root.join(format!("f{}.org", MAX_FILE_HISTORY + 4));
        assert_eq!(nav.file_history.last().unwrap().path, newest);
    }

    #[test]
    fn history_of_an_evicted_buffer_keeps_its_line_but_not_its_snapshot() {
        let files = Files::new("history-evicted");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        let gamma = nav.location();
        assert!(
            gamma.mark.exact.is_some(),
            "a loaded buffer keeps its exact point"
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let filler: Vec<_> = (0..MAX_BURIED)
            .map(|index| {
                let path = files.root.join(format!("filler-{index}.org"));
                fs::write(&path, "* Filler\n").unwrap();
                path
            })
            .collect();
        for path in &filler[..MAX_BURIED - 2] {
            nav.follow_now(&files.link(path, None)).unwrap();
        }
        // Still buried: the entry keeps its exact position.
        let saved = |nav: &Navigation| {
            nav.file_history
                .iter()
                .chain(nav.window_buffers.iter())
                .filter(|entry| entry.path == files.a)
                .map(|entry| entry.mark.clone())
                .collect::<Vec<_>>()
        };
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
        assert!(saved(&nav).iter().all(|mark| mark.exact.is_some()));
        for path in &filler[MAX_BURIED - 2..] {
            nav.follow_now(&files.link(path, None)).unwrap();
        }
        // Evicted: every saved location of a holds coordinates alone.
        assert!(!nav.buffers.contains(&(files.a.clone(), None)));
        let marks = saved(&nav);
        assert_eq!(marks.len(), 2);
        for mark in marks {
            assert!(mark.exact.is_none());
            assert_eq!(
                (mark.source_line, mark.source_column),
                (gamma.mark.source_line, gamma.mark.source_column)
            );
        }
        // `q` back through the history reopens a at the line it was left on.
        while nav.current_path != files.a {
            let visit = nav.bury_buffer(WIDTH, HEIGHT).expect("history reaches a");
            finish_pending_visit(&mut nav, visit);
        }
        assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
    }

    #[test]
    fn bury_restores_a_deleted_history_file_from_its_retained_copy() {
        let files = Files::new("history-gone");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        fs::remove_file(&files.b).unwrap();

        // `q` returns to b.org from its retained document, even after deletion.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.app.source.contains("B1"));

        // The next `q` goes further back, and the one after quits.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert!(nav.bury_buffer(WIDTH, HEIGHT).is_none());
    }

    #[test]
    fn killing_releases_a_source_buffer_but_burying_retains_it() {
        let files = Files::new("kill-versus-bury");
        let path = files.root.join("source.rs");
        fs::write(&path, "fn a() {}\nfn b() {}\n").unwrap();
        let key = (path.clone(), None);
        let mut nav = navigation_at(&files.a);
        let view = open_source(&path);
        let parked = view.highlight_worker_token();
        nav.switch_buffer(key.clone(), Buffer::Source(Box::new(view)), Leave::FORWARD);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert!(nav.buffers.contains(&key));
        assert_eq!(parked.strong_count(), 2);
        let buffer = nav.reuse(&key).unwrap();
        nav.switch_buffer(key.clone(), buffer, Leave::FORWARD);
        nav.global_marks.push(nav.location());
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert!(!nav.buffers.contains(&key));
        assert!(!nav.buffer_paths().contains(&path));
        assert!(!nav.file_history.iter().any(|mark| marks_key(mark, &key)));
        assert!(nav
            .global_marks
            .earlier_files
            .iter()
            .any(|mark| marks_key(mark, &key)));
        nav.after_entry_present(super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while parked.strong_count() != 0 {
            assert!(
                Instant::now() < deadline,
                "killing must release the parked worker"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn kill_uses_previous_buffer_order_instead_of_file_history() {
        let files = Files::new("kill-previous-order");
        let third = files.root.join("third.org");
        fs::write(&third, "* Third\nthird body\n").unwrap();
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let setup = || {
            let mut nav = navigation_at(&files.a);
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            nav.follow_now(&FileLink {
                path: third.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            })
            .unwrap();
            let visit = nav
                .step_buffer(false, None, &session, WIDTH, HEIGHT)
                .unwrap();
            finish_pending_visit(&mut nav, visit);
            assert_eq!(nav.current_path, files.a);
            nav
        };
        let mut previous = setup();
        let visit = previous
            .step_buffer(true, None, &session, WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut previous, visit);
        let mut killed = setup();
        assert_eq!(killed.file_history.last().unwrap().path, files.b);
        let visit = killed.kill_buffer(&session, WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut killed, visit);
        assert_eq!(killed.current_path, previous.current_path);
        assert_eq!(killed.current_path, third);
    }

    #[test]
    fn kill_cancels_document_jobs_before_the_replacement_frame() {
        let files = Files::new("kill-cancel-document-jobs");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "body".to_owned();
        nav.app.refresh_search();
        assert!(nav.app.search_work_pending());
        let runtime = nav.mode_runtime().clone();
        let (entered, started) = mpsc::channel();
        let (cancelled, stopped) = mpsc::channel();
        let job = WorkerJob::spawn("Killed tree render", move |permit| {
            entered.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !permit.cancelled() {
                assert!(Instant::now() < deadline, "kill did not cancel tree work");
                std::thread::yield_now();
            }
            cancelled.send(()).unwrap();
            Ok(())
        });
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        nav.app.tree_width =
            super::super::document_view::TreeWidthRender::Settled { _job: Some(job) };
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        stopped.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            runtime.request_update(),
            crate::mode::runtime::RequestUpdate::Inactive
        ));
        let provider = &nav.disposal.pending().providers[0];
        let Buffer::Document(document) = &**provider else {
            panic!("killed document")
        };
        assert!(!document.app.search_work_pending());
        assert!(document.app.search_work.is_some(), "retain queued results");
        assert!(matches!(
            document.app.tree_width,
            super::super::document_view::TreeWidthRender::Settled { _job: Some(_) }
        ));
        nav.after_entry_present(super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        });
    }

    #[test]
    fn kill_presents_previous_before_worker_disposal_finishes() {
        let files = Files::new("kill-frame-before-drop");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let killed = nav.selected_id.unwrap();
        let resource = Arc::downgrade(nav.app.buffer.resource());
        let (entered, entry) = mpsc::channel();
        let (release, held) = mpsc::channel();
        nav.disposal.gate = Some(Box::new(move || {
            assert!(WorkerPermit::current().is_some());
            entered.send(std::thread::current().id()).unwrap();
            held.recv_timeout(Duration::from_secs(10)).unwrap();
        }));
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let visit = nav.kill_buffer(&session, WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert!(nav.store.resource_data(killed).is_none());
        assert!(!nav.buffers.contains(&(files.b.clone(), None)));
        assert!(
            entry.try_recv().is_err(),
            "disposal cannot start before presentation"
        );
        let mut canvas = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        nav.app.draw(&mut canvas).unwrap();
        let mut presenter = crate::tui::presenter::ScreenPresenter::new(false);
        let mut output = Vec::new();
        presenter.present(&mut output, &mut canvas).unwrap();
        assert!(ov_text::strip_ansi(&canvas.ansi()).contains("Alpha"));
        assert!(
            !output.is_empty(),
            "the replacement frame reached its writer"
        );
        nav.after_entry_present(super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        });
        let drop_thread = entry.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(drop_thread, std::thread::current().id());
        assert!(
            resource.upgrade().is_some(),
            "the worker is still holding killed state"
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                nav.disposal.after_present();
            }
        });
        assert_eq!(
            allocations, 0,
            "polling pending retirement allocates nothing"
        );
        assert!(
            nav.kill_buffer(&session, WIDTH, HEIGHT).is_none(),
            "last-buffer exit cannot wait for the blocked retirement job"
        );
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while resource.upgrade().is_some() {
            assert!(
                Instant::now() < deadline,
                "disposal releases the actual killed resource"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn killing_does_not_reopen_a_killed_buffer_from_older_history() {
        let files = Files::new("kill-history");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, None)).unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(nav.buffer_paths(), vec![files.b.clone()]);
        assert!(nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT
            )
            .is_none());
        assert!(nav.buffer_paths().is_empty());
        assert!(nav.buffers.buried.is_empty());
    }

    #[test]
    fn marks_of_a_killed_buffer_release_its_document_and_still_reopen_it() {
        let files = Files::new("kill-marks");
        let mut nav = navigation_at(&files.a);
        let row = nav.app.view.row_for_line(69).unwrap();
        nav.app.set_point_row(row);
        let document = Arc::downgrade(nav.app.buffer.prepared_document().resource());
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, None)).unwrap();
        let on_a = |nav: &Navigation| {
            nav.global_marks
                .earlier_files
                .iter()
                .filter(|saved| saved.path == files.a)
                .cloned()
                .collect::<Vec<_>>()
        };
        assert!(on_a(&nav).iter().any(|saved| saved.mark.exact.is_some()));
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        // The ring still lists a's marks, as coordinates that hold no snapshot.
        let marks = on_a(&nav);
        assert!(marks.iter().any(|saved| saved.mark.source_line == 69));
        assert!(marks.iter().all(|saved| saved.mark.exact.is_none()));
        nav.after_entry_present(super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        });
        // Background work started for the buffer may still be finishing.
        let deadline = Instant::now() + Duration::from_secs(10);
        while document.upgrade().is_some() {
            assert!(Instant::now() < deadline, "the killed document is freed");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Jumping to the mark reads a again and lands on its line.
        let saved = marks
            .into_iter()
            .find(|saved| saved.mark.source_line == 69)
            .unwrap();
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(nav.app.current_mark().unwrap().source_line, 69);
    }

    #[test]
    fn mark_ring_return_keeps_folds_and_lands_on_the_mark() {
        let files = Files::new("mark");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        let (folded, cursor, top, drawers, narrowed, _) = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let saved = nav.global_marks.take().unwrap();
        assert_eq!(saved.path, files.a);
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(
            document_state(&nav.app),
            (folded, cursor, top, drawers, narrowed, None)
        );
    }

    #[test]
    fn named_mark_pop_returns_across_files_then_uses_local_marks() {
        let files = Files::new("named-mark-pop");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(nav.current_path, files.b);
        let mut pending_visit = None;
        let screen = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        crate::tui::run_pop_mark(&mut nav, &mut pending_visit, screen);
        assert!(nav.pending_source_open.is_none());
        if let Some(pending) = pending_visit.take() {
            finish_pending_visit(&mut nav, Visit::Pending(pending));
        }
        assert!(pending_visit.is_none());
        assert_eq!(nav.current_path, files.a);

        let before = nav.app.current_mark().unwrap();
        nav.app
            .key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_ne!(nav.app.current_mark(), Some(before.clone()));
        let global_count = nav.global_marks.earlier_files.len();
        crate::tui::run_pop_mark(&mut nav, &mut pending_visit, screen);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(nav.app.current_mark(), Some(before));
        assert_eq!(nav.global_marks.earlier_files.len(), global_count);
    }

    #[test]
    fn mark_picker_accept_reuses_the_buried_buffer() {
        let files = Files::new("picker-mark");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        let (folded, cursor, _, drawers, _, _) = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let mut ring = nav.global_marks.earlier_files.clone();
        let selected = ring.pop().unwrap();
        assert_eq!(selected.path, files.a);
        // The picker previewed the mark and put the origin back.
        let preview_document = open_document(&files.a);
        let preview = preview_mark(
            &selected,
            preview_document.source.as_ref().unwrap(),
            WIDTH,
            HEIGHT,
            6,
        );
        let fresh = Buffer::Document(Box::new(DocumentBuffer::new(
            preview,
            preview_document.source.unwrap(),
        )));
        let fresh = fresh.into_owned(&(selected.path.clone(), selected.revision.clone()));
        let visit = nav.accept_mark(selected, ring, Some(fresh), WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        let (now_folded, now_cursor, _, now_drawers, _, _) = document_state(&nav.app);
        assert_eq!(
            (now_folded, now_cursor, now_drawers),
            (folded, cursor, drawers)
        );
        assert_eq!(nav.app.picker_rows, None);
        assert!(nav.buffers.contains(&(files.b.clone(), None)));
    }

    #[test]
    fn q_returns_from_a_file_reached_by_the_mark_picker_or_b() {
        let files = Files::new("picker-quit");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert!(nav.file_history.is_empty());

        // `r` and Enter on the b.org mark.
        let mut ring = nav.global_marks.earlier_files.clone();
        let index = ring.iter().rposition(|mark| mark.path == files.b).unwrap();
        let selected = ring.remove(index);
        let to_b = selected.clone();
        let preview_document = open_document(&files.b);
        let preview = preview_mark(
            &selected,
            preview_document.source.as_ref().unwrap(),
            WIDTH,
            HEIGHT,
            6,
        );
        let fresh = Buffer::Document(Box::new(DocumentBuffer::new(
            preview,
            preview_document.source.unwrap(),
        )));
        let fresh = fresh.into_owned(&(selected.path.clone(), selected.revision.clone()));
        let visit = nav.accept_mark(selected, ring, Some(fresh), WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);

        // `q` goes back to a.org instead of quitting.
        let visit = nav.bury_buffer(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit.unwrap());
        assert_eq!(nav.current_path, files.a);

        // `b` to the b.org mark records a.org the same way.
        let visit = nav.visit(to_b, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        let visit = nav.bury_buffer(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit.unwrap());
        assert_eq!(nav.current_path, files.a);
        assert!(nav.file_history.is_empty());
    }

    #[test]
    fn the_mark_picker_lists_a_line_recorded_twice_once() {
        let files = Files::new("picker-repeat");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.follow_now(&files.link(&files.a, Some("*Gamma")))
            .unwrap();
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        // b.org:1 is both in the ring and the buffer's own landing mark.
        let line_of = |saved: &FileMark| (saved.path.clone(), saved.mark.source_line);
        let mut recorded: Vec<_> = nav.global_marks.earlier_files.iter().map(line_of).collect();
        recorded.extend(
            nav.app
                .buffer
                .marks()
                .iter()
                .map(|mark| (files.b.clone(), mark.source_line)),
        );
        let mut unique = recorded.clone();
        unique.sort();
        unique.dedup();
        assert!(unique.len() < recorded.len(), "{recorded:?}");

        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        let picker = open_mark_picker(
            &mut nav,
            &startup,
            HEIGHT,
            crate::tui::mark_picker::Ring::Global,
        )
        .unwrap();
        let listed: Vec<_> = picker.candidates.iter().map(line_of).collect();
        let mut unique = listed.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), listed.len(), "{listed:?}");
        // The most recent record of b.org:1 is the newest row.
        assert_eq!(listed.last(), Some(&(files.b.clone(), 1)));
    }

    #[test]
    fn a_mark_preview_in_a_short_subtree_shows_the_text_after_it() {
        let files = Files::new("picker-short");
        let document = open_document(&files.a);
        let source = document.source.unwrap();
        // "child body" on line 7 is the only body line of Alpha child.
        let mut app = App::from_document(&source, &files.a, WIDTH, HEIGHT);
        app.set_point_row(
            app.rows()
                .iter()
                .position(|line| ov_text::strip_ansi(line).contains("child body"))
                .unwrap(),
        );
        let saved = FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: files.a.clone(),
            revision: None,
            mark: app.current_mark().unwrap(),
        };
        assert_eq!(saved.mark.source_line, 7);
        let preview = preview_mark(&saved, &source, WIDTH, HEIGHT, 6);
        let rows: Vec<String> = preview
            .rows()
            .iter()
            .map(|line| ov_text::strip_ansi(line))
            .collect();
        assert!(rows[preview.cursor].contains("child body"), "{rows:?}");
        // The rows below the subtree hold Beta, not blanks, down to the
        // bottom of the window.
        let below = &rows[preview.cursor + 1..];
        assert!(below.iter().any(|row| row.contains("Beta")), "{rows:?}");
        assert!(below.len() >= HEIGHT, "{rows:?}");
        // The preview still holds only part of the file.
        assert!(preview.source.len() < source.len());
    }

    fn show_inspection(nav: &mut Navigation, label: &str, text: &str) {
        let document = crate::mode::inspection_document(crate::document::Projection::plain(
            std::borrow::Cow::Owned(text.to_owned()),
        ))
        .unwrap();
        let path = PathBuf::from(label);
        let app = App::from_document(&document, &path, WIDTH, HEIGHT);
        nav.switch_buffer(
            (path, None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
            Leave::FORWARD,
        );
    }

    #[test]
    fn q_restores_a_frozen_inspection_without_reopening_its_label() {
        let files = Files::new("frozen-inspection-return");
        let mut nav = navigation_at(&files.a);
        show_inspection(
            &mut nav,
            "*interaction-contributors*",
            "* Contributors\nretained detail\n",
        );
        let saved = nav.location();
        assert!(matches!(
            saved.target,
            super::super::mark_ring::ReturnTarget::Retained(_)
        ));
        assert!(nav.is_virtual());
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(nav.return_target_live(&saved));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(nav.return_target_live(&saved));
            }
        });
        assert_eq!(allocations, 0);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, saved.path);
        assert_eq!(nav.major_mode(), &crate::mode::INSPECTION_MODE);
        assert!(!nav
            .global_marks
            .earlier_files
            .iter()
            .any(|mark| mark.path == saved.path));
        assert_eq!(nav.location().target, saved.target);
    }

    #[test]
    fn evicted_inspection_history_never_starts_a_file_open() {
        let files = Files::new("evicted-inspection-return");
        let mut nav = navigation_at(&files.a);
        let original = nav.location();
        show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
        let expired = nav.location();
        for index in 0..=MAX_BURIED {
            show_inspection(&mut nav, &format!("*inspection-{index}*"), "* New\n");
        }
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(!nav.return_target_live(&expired));
        let visit = nav.visit(expired.clone(), Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        nav.file_history = vec![original, expired];
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn replaced_inspection_labels_do_not_alias_saved_destinations() {
        let files = Files::new("replaced-inspection-return");
        let mut nav = navigation_at(&files.a);
        show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
        let old = nav.location();
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        show_inspection(&mut nav, "*interaction-contributors*", "* Replacement\n");
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(!nav.return_target_live(&old));
        let visit = nav.visit(old, Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
    }

    #[test]
    fn inspection_returns_reuse_a_live_peer_after_provider_eviction() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("peer-inspection-return");
        let mut nav = navigation_at(&files.a);
        show_inspection(
            &mut nav,
            "*interaction-contributors*",
            "* Retained by peer\n",
        );
        let saved = nav.location();
        let peer = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(99),
        };
        assert!(nav.split_window(peer, WIDTH, HEIGHT));
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.buffers.buried.clear();
        assert!(nav.return_target_live(&saved));
        let visit = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, saved.path);
        assert_eq!(nav.location().target, saved.target);
        assert_eq!(nav.major_mode(), &crate::mode::INSPECTION_MODE);
    }

    #[test]
    fn retained_return_does_not_land_in_an_older_same_label_window() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let files = Files::new("same-label-window-return");
        let mut nav = navigation_at(&files.a);
        show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
        let key = nav.key();
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let old = nav.buffers.take(&key).unwrap();
        show_inspection(&mut nav, "*interaction-contributors*", "* New\n");
        let saved = nav.location();
        let peer = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(99),
        };
        assert!(nav.split_window(peer, WIDTH, HEIGHT));
        assert!(nav.switch_buffer(key, old, Leave::STEP));
        assert_ne!(nav.location().target, saved.target);
        let super::super::mark_ring::ReturnTarget::Retained(id) = saved.target else {
            panic!("retained destination")
        };
        // A peer's accepted provider can be canonical while the selected
        // window still holds its earlier same-label interpretation.
        nav.store.set_canonical(id).unwrap();
        assert!(nav.return_target_live(&saved));
        let visit = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.location().target, saved.target);
    }

    #[test]
    fn inspection_marks_keep_retained_identity_and_stay_buffer_local() {
        let files = Files::new("inspection-own-marks");
        let mut nav = navigation_at(&files.a);
        show_inspection(&mut nav, "*interaction-contributors*", "* Retained\nbody\n");
        let saved = nav.location();
        nav.app.push_mark(saved.mark.clone());
        let document = nav.app.buffer.prepared_document().clone();
        let picker = crate::tui::mark_picker::MarkPicker::new(
            &nav,
            &document,
            crate::tui::mark_picker::Ring::Buffer,
        );
        assert!(picker
            .candidates
            .iter()
            .any(|candidate| candidate.target == saved.target));
        let before = nav.window().own_marks();
        assert!(matches!(
            nav.accept_mark(saved.clone(), vec![saved], None, WIDTH, HEIGHT),
            Visit::Shown
        ));
        assert!(nav.global_marks.earlier_files.is_empty());
        assert_eq!(nav.window().own_marks(), before);
    }

    #[test]
    fn retained_mark_preview_cannot_fall_back_to_a_readable_file() {
        let files = Files::new("inspection-preview-fallback");
        let mut nav = navigation_at(&files.a);
        show_inspection(&mut nav, "*interaction-contributors*", "* Retained\n");
        let mut saved = nav.location();
        saved.path = files.b.clone();
        let request = Request {
            target: super::super::preview::Target {
                key: (files.b.clone(), None),
                landing: Landing::Mark(saved),
                text: None,
                preparation: None,
                search: None,
            },
            width: WIDTH,
            height: HEIGHT,
            picker: super::super::buffer::PickerRows {
                rows: 4,
                contents_only: true,
                current_line: false,
            },
        };
        let result = load_preview(&WorkerPermit::for_test(), &request);
        assert!(matches!(result, Err(error) if error == "Retained buffer is no longer available"));
    }

    #[test]
    fn killed_inspection_returns_are_inert() {
        let files = Files::new("killed-inspection-return");
        let mut nav = navigation_at(&files.a);
        show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
        let old = nav.location();
        let key = nav.key();
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.forget_killed_buffer(&key);
        assert!(!nav.return_target_live(&old));
        let visit = nav.visit(old, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
    }

    #[test]
    fn q_from_a_file_opened_from_the_log_returns_to_the_log() {
        let files = Files::new("log-return");
        let mut nav = navigation_at(&files.a);
        let mut log = crate::tui::message_log::MessageLog::default();
        log.push_opened(&files.b);
        let log_path = PathBuf::from(message_log::LOG_PATH);
        let document =
            OutlineDocument::from_projection(mode_for(&log_path), log.org_source()).unwrap();
        let app = App::from_document(&document, &log_path, WIDTH, HEIGHT);
        let link = app.link_hits()[0].target.clone();
        assert!(link.starts_with("file:/"), "{link}");
        nav.switch_buffer(
            (log_path.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
            Leave::FORWARD,
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(nav.current_path, files.b);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, log_path);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn file_picker_previews_and_accepts_the_buried_buffer_as_left() {
        let files = Files::new("picker-file");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        let left = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let history_before_preview = nav.file_history.clone();
        let marks_before_preview = nav.global_marks.earlier_files.clone();
        let mut picker = FilePicker::new(&files.b, std::slice::from_ref(&files.a), nav.key());
        picker.query = "a.org".to_owned();
        picker.refresh();
        assert_eq!(picker.selected_path(), Some(files.a.as_path()));
        let messages = MessageLog::default();
        picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        // The preview is the buried buffer itself, shown once its rows on
        // screen are styled.
        assert!(!nav.buffers.contains(&(files.a.clone(), None)));
        picker.preview.settle(&mut nav);
        assert!(picker.preview.ready_for(&(files.a.clone(), None)));
        let (folded, cursor, top, drawers, narrowed, search) = left.clone();
        let (now_folded, now_cursor, now_top, now_drawers, now_narrowed, now_search) =
            document_state(&nav.app);
        assert_eq!(
            (
                now_folded,
                now_cursor,
                now_drawers,
                now_narrowed,
                now_search
            ),
            (folded, cursor, drawers, narrowed, search)
        );
        assert!(now_top <= top);

        // Cancelling puts the previewed buffer back where it was buried.
        picker.preview.restore(&mut nav);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(nav.app.buffer.path(), files.b);
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
        assert_eq!(nav.file_history, history_before_preview);
        assert_eq!(nav.global_marks.earlier_files, marks_before_preview);

        picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        picker.preview.settle(&mut nav);
        let (key, buffer) = picker.preview.accept(&mut nav).unwrap();
        nav.accept_picked(key, buffer);
        assert_eq!(nav.current_path, files.a);
        let (now_folded, now_cursor, now_top, now_drawers, now_narrowed, _) =
            document_state(&nav.app);
        assert_eq!(
            (now_folded, now_cursor, now_top, now_drawers, now_narrowed),
            (left.0, left.1, left.2, left.3, left.4)
        );
        assert!(nav.buffers.contains(&(files.b.clone(), None)));
        assert_eq!(nav.file_history.last().unwrap().path, files.b);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(
            nav.current_path, files.b,
            "back returns to the pre-picker buffer"
        );
    }

    #[test]
    fn xref_and_source_links_keep_source_folds() {
        use crate::tui::window::{self, CompanionView};
        let files = Files::new("xref");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let view = nav.source_view.as_mut().unwrap();
        window::focus_companion(view, true, false);
        window::focus_companion(view, false, true);
        view.set_fold_for_test(0, true);
        let (_, _, folded, _) = view.view_state();
        assert_eq!(folded, vec![0]);

        // An xref result in the same file lands in place.
        let origin = nav.current_path.clone();
        let result = format!("file:{}::{}", files.rust.display(), 83);
        let link = file_link_target(&origin, &result).unwrap();
        assert!(matches!(
            nav.follow_source_link(link, WIDTH, HEIGHT).unwrap(),
            Follow::Shown
        ));
        let (point, _, now_folded, _) = nav.source_view.as_ref().unwrap().view_state();
        assert_eq!((point, now_folded), (83, vec![0]));
        assert!(nav.source_view.as_ref().unwrap().companion().unwrap().shown);

        // Leave for an Org file, then follow an xref result back.
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(nav.source_view.is_none());
        let link = file_link_target(&files.b, &result).unwrap();
        let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
            panic!("a buried source view is shown once highlighted");
        };
        nav.finish_source_open(wait_for_open(&job));
        assert_eq!(nav.current_path, files.rust);
        // `x i` and new marks name the file on screen.
        assert_eq!(nav.location().path, files.rust);
        let (point, _, now_folded, _) = nav.source_view.as_ref().unwrap().view_state();
        assert_eq!((point, now_folded), (83, vec![0]));
        assert!(nav.source_view.as_ref().unwrap().companion().unwrap().shown);
    }

    #[test]
    fn summoned_companions_survive_history_links_pickers_marks_and_xref() {
        use crate::tui::window::{self, CompanionView};
        for width in [100, 54] {
            let files = Files::new(&format!("companion-routes-{width}"));
            let mut nav = navigation_at(&files.a);
            window::focus_companion(&mut nav.app, true, false);
            window::focus_companion(&mut nav.app, false, true);
            nav.app.reflow(width, HEIGHT);
            let saved = nav.location();
            let check = |nav: &mut Navigation| {
                nav.app.reflow(width, HEIGHT);
                let tree = nav.app.companion().unwrap();
                assert!(tree.shown);
                assert_eq!((tree.cursor, tree.top), (0, 0));
                assert_eq!(
                    nav.app.frame_layout().companion.is_some(),
                    width == 100 && nav.app.picker_rows.is_none()
                );
            };
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            let visit = nav.bury_buffer(width, HEIGHT).unwrap();
            finish_pending_visit(&mut nav, visit);
            check(&mut nav);
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            nav.follow_now(&files.link(&files.a, None)).unwrap();
            check(&mut nav);
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            let mut picker = FilePicker::new(&files.b, std::slice::from_ref(&files.a), nav.key());
            picker.query = "a.org".to_owned();
            picker.refresh();
            let messages = MessageLog::default();
            picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
            picker.preview.settle(&mut nav);
            check(&mut nav);
            picker.preview.restore(&mut nav);
            assert_eq!(nav.current_path, files.b);
            let visit = nav.visit(saved, Return::MarkRing, width, HEIGHT);
            finish_pending_visit(&mut nav, visit);
            check(&mut nav);
            let mut view = open_source(&files.rust);
            view.resize(width, HEIGHT);
            window::focus_companion(&mut view, true, false);
            window::focus_companion(&mut view, false, true);
            nav.switch_buffer(
                (files.rust.clone(), None),
                Buffer::Source(Box::new(view)),
                Leave::FORWARD,
            );
            nav.follow_now(&files.link(&files.b, None)).unwrap();
            let link = files.link(&files.rust, None);
            let Follow::Open(job) = nav.follow_source_link(link, width, HEIGHT).unwrap() else {
                panic!("buried source resumes highlighting");
            };
            nav.finish_source_open(wait_for_open(&job));
            let view = nav.source_view.as_mut().unwrap();
            view.resize(width, HEIGHT);
            assert!(view.companion().unwrap().shown);
            assert_eq!(
                (
                    view.companion().unwrap().cursor,
                    view.companion().unwrap().top
                ),
                (0, 0)
            );
            assert_eq!(view.frame_layout().companion.is_some(), width == 100);
        }
    }

    #[test]
    fn a_new_link_never_shows_an_earlier_links_message() {
        let files = Files::new("stale-echo");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        nav.echo("source symbol \"no/such\" not found".to_owned());
        // Back to the Org file (`q`): the source buffer is buried.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.app.echo_message, None);
        nav.app.echo_message = Some("Link failed: missing.org".to_owned().into());

        // A later link into the buried source view shows no old message.
        let line = format!("file:{}::line:5", files.rust.display());
        let link = file_link_target(&files.a, &line).unwrap();
        let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
            panic!("a buried source view is shown once highlighted");
        };
        nav.finish_source_open(wait_for_open(&job));
        assert_eq!(nav.source_view.as_ref().unwrap().echo_message(), None);

        // Nor does the Org file the next `q` goes back to.
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.app.echo_message, None);
    }

    #[test]
    fn a_source_line_past_the_end_is_outside_the_file() {
        let files = Files::new("source-line-range");
        let mut nav = navigation_at(&files.a);
        let past = format!("file:{}::line:99999", files.rust.display());
        // A fresh open fails as an Org file's line past the end does.
        let link = file_link_target(&files.a, &past).unwrap();
        let error = SourceView::open(&link, WIDTH, HEIGHT).err().unwrap();
        assert_eq!(error.to_string(), "line 99999 is outside the file");
        // So do the shown view and a buried one; both stay where they were.
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let link = file_link_target(&files.rust, &past).unwrap();
        let error = nav.follow_source_link(link, WIDTH, HEIGHT).err().unwrap();
        assert_eq!(error.to_string(), "line 99999 is outside the file");
        assert_eq!(nav.source_view.as_ref().unwrap().mark().line, 1);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        let link = file_link_target(&files.a, &past).unwrap();
        let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
            panic!("retained validation runs on the source worker")
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = loop {
            if let Some(result) = job.poll() {
                break result.err().expect("invalid source line fails");
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert!(error.ends_with("line 99999 is outside the file"), "{error}");
        drop(job);
        assert_eq!(nav.current_path, files.a);
        // The last line is still a target.
        let last = format!("file:{}::line:83", files.rust.display());
        let link = file_link_target(&files.a, &last).unwrap();
        assert!(nav.follow_source_link(link, WIDTH, HEIGHT).is_ok());
    }

    #[test]
    fn xref_results_follow_without_a_synthetic_terminal_event() {
        let files = Files::new("xref-follow");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let screen = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        let mut log = crate::tui::message_log::MessageLog::default();
        let same_file = crate::xref::Location {
            path: files.rust.clone(),
            line: 83,
            column: Some(4),
            snippet: String::new(),
        };
        let job = crate::tui::follow_xref(&mut nav, &mut log, &same_file, "second", screen)
            .expect("the shared classifier runs before same-file reuse");
        let crate::tui::navigation::Opened::LinkDestination(destination) = wait_for_opened(&job)
        else {
            panic!("the xref first returns its classified file destination");
        };
        let mut overlay = crate::tui::overlay::Overlay::None;
        assert!(crate::tui::finish_link_destination(
            &mut nav,
            &mut log,
            &mut overlay,
            &mut None,
            *destination,
            screen,
            None,
        )
        .is_none());
        let view = nav.source_view.as_ref().unwrap();
        assert_eq!(view.mark().line, 83);
        // Point lands on the result's column.
        assert_eq!(view.xref_context().column, Some(4));
        // A result in an Org file opens it as a document.
        let org = crate::xref::Location {
            path: files.a.clone(),
            line: 129,
            column: None,
            snippet: String::new(),
        };
        let mut overlay = crate::tui::overlay::Overlay::None;
        let job = crate::tui::follow_xref(&mut nav, &mut log, &org, "Gamma", screen).unwrap();
        let crate::tui::navigation::Opened::LinkDestination(destination) = wait_for_opened(&job)
        else {
            panic!("the xref first returns its classified file destination");
        };
        let continuation = crate::tui::finish_link_destination(
            &mut nav,
            &mut log,
            &mut overlay,
            &mut None,
            *destination,
            screen,
            None,
        )
        .expect("the document target continues through its open job");
        let opened = wait_for_opened(&continuation);
        assert!(nav.finish_open(opened, WIDTH, HEIGHT).is_ok());
        assert_eq!(nav.current_path, files.a);
        assert!(nav.source_view.is_none());
        assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
    }

    #[test]
    fn shifted_arrows_are_not_plain_arrows_in_the_source_view() {
        let files = Files::new("shift");
        let mut view = open_source(&files.rust);
        let before = view.view_state();
        for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::Enter] {
            view.handle(Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT)));
        }
        assert_eq!(view.view_state(), before);
        view.handle(Event::Key(key(KeyCode::Down)));
        assert_ne!(view.view_state(), before);
        // Shift still types a character: `G` goes to the end.
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('G'),
            KeyModifiers::SHIFT,
        )));
        assert_eq!(view.mark().line, 83);
    }

    #[test]
    fn history_and_marks_return_to_a_buried_source_view_as_left() {
        let files = Files::new("source-return");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let view = nav.source_view.as_mut().unwrap();
        view.set_fold_for_test(0, true);
        view.go_to(83);
        let left = view.view_state();
        nav.follow_now(&files.link(&files.b, None)).unwrap();

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(nav.source_view.as_ref().unwrap().view_state(), left);
        assert!(nav.app.source.is_empty());

        // `b` from b.org lands on the source mark in the same buried view.
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let saved = loop {
            let saved = nav.global_marks.take().unwrap();
            if saved.path == files.rust {
                break saved;
            }
        };
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let (point, _, folded, _) = nav.source_view.as_ref().unwrap().view_state();
        assert_eq!((point, folded), (83, vec![0]));
    }

    /// Whether every row of code in the view's first frame, drawn before
    /// any further poll of its worker, carries a syntax colour.
    fn first_frame_is_highlighted(view: &mut SourceView) -> bool {
        let mut frame = crate::tui::canvas::Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let code_rows: Vec<String> = (0..frame.height())
            .filter(|&row| {
                let text = frame.row_text(row);
                text.contains("let item_") || text.contains("fn ")
            })
            .map(|row| frame.row_ansi(row))
            .collect();
        !code_rows.is_empty() && code_rows.iter().all(|row| row.contains("\x1b[38;2;"))
    }

    #[test]
    fn a_buried_source_view_is_shown_only_once_its_rows_are_highlighted() {
        let files = Files::new("resume-first-frame");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();

        // A link into the buried file keeps b.org on screen while the
        // worker highlights the landing rows, then shows them coloured.
        let link = files.link(&files.rust, Some("fn second"));
        let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
            panic!("a buried source view must be highlighted off the UI thread");
        };
        assert_eq!(nav.current_path, files.b);
        assert!(nav.source_view.is_none());
        nav.finish_source_open(wait_for_open(&job));
        assert_eq!(nav.current_path, files.rust);
        let view = nav.source_view.as_mut().unwrap();
        assert_eq!(view.mark().line, 83);
        assert!(view.link_flash_deadline().is_some(), "the landing pulses");
        assert!(first_frame_is_highlighted(view));

        // `q` back to the buried file is the same: b.org stays until the
        // rows are coloured.
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let Visit::Pending(pending) = nav.bury_buffer(WIDTH, HEIGHT).unwrap() else {
            panic!("a buried source view must be highlighted off the UI thread");
        };
        assert_eq!(nav.current_path, files.b);
        let view = wait_for_source(&pending.job);
        nav.finish_visit(pending.route, view);
        assert_eq!(nav.current_path, files.rust);
        assert!(first_frame_is_highlighted(
            nav.source_view.as_mut().unwrap()
        ));
    }

    #[test]
    fn the_buffer_list_shows_a_buried_source_view_once_its_rows_are_highlighted() {
        // `x b` onto a buried Rust buffer used to paint it plain first.
        let files = Files::new("buffers-buried-source");
        let mut nav = navigation_at(&files.a);
        let mut view = open_source(&files.rust);
        view.restore_external_mark(crate::tui::SourceMark {
            exact: None,
            line: 40,
            column: 1,
            screen_offset: 3,
        });
        let rust = (files.rust.clone(), None);
        nav.switch_buffer(rust.clone(), Buffer::Source(Box::new(view)), Leave::FORWARD);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(nav.buffers.contains(&rust));
        let mut picker =
            FilePicker::marked_buffers(&files.b, std::slice::from_ref(&files.rust), nav.key());
        picker.show_selection(&mut nav, &no_session(), HEIGHT);
        // Taken from the list, but b.org stays whole until the rows are
        // coloured.
        assert!(!nav.buffers.contains(&rust));
        assert!(nav.source_view.is_none());
        assert_eq!(nav.app.buffer.path(), files.b);
        picker.preview.settle(&mut nav);
        let view = nav.source_view.as_mut().unwrap();
        assert_eq!(view.mark().line, 40, "shown as it was left");
        assert!(first_frame_is_highlighted(view));
        // Its line is highlighted: `x b` previews a location.
        let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains(crate::tui::faces::SELECTED_LINE.ansi));
        // Cancelling puts it back in the list, as it was left.
        picker.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        assert!(nav.source_view.is_none());
        let Some(Buffer::Source(view)) = nav.buffers.take(&rust).map(|p| p.split().1) else {
            panic!("the previewed buffer goes back to the list");
        };
        assert_eq!(view.mark().line, 40);
    }

    #[test]
    fn the_picker_panel_stays_put_over_a_source_view_left_at_another_size() {
        // The window shows a source file whose placeholder document still
        // has the size the frame had before a resize; the panel is placed
        // from the frame alone, so moving between the origin and a
        // document preview keeps it where it is.
        let files = Files::new("panel-rows");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        nav.app = App::new("", &files.rust, WIDTH, 40);
        let messages = MessageLog::default();
        let mut picker = FilePicker::new(&files.rust, std::slice::from_ref(&files.b), nav.key());
        picker.adjust_viewport(&mut nav, HEIGHT);
        let layout = test_panel_layout(crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        });
        let panel = layout.frame_panel();
        let modeline = |nav: &Navigation| match &nav.source_view {
            Some(view) => view.frame_layout().rects.modeline.y,
            None => nav.app.frame_layout().rects.modeline.y,
        };
        assert_eq!(modeline(&nav), panel.modeline.y, "the source origin");
        picker.query = "b.org".to_owned();
        picker.refresh();
        picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        picker.preview.settle(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        assert_eq!(modeline(&nav), panel.modeline.y, "a document preview");
        picker.query.clear();
        picker.refresh();
        picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        assert!(nav.source_view.is_some());
        assert_eq!(
            modeline(&nav),
            panel.modeline.y,
            "back on the source origin"
        );
        // The mouse hit test reads the same rows as the drawing.
        let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        picker
            .draw(
                &mut frame,
                crate::tui::ScreenSize {
                    width: WIDTH,
                    height: HEIGHT,
                },
                layout,
            )
            .unwrap();
        assert!(frame.row_text(panel.prompt.y).contains("Find file"));
    }

    #[test]
    fn each_picker_sets_its_preview_knobs() {
        use crate::tui::preview::PreviewOptions;
        let files = Files::new("preview-knobs");
        let nav = navigation_at(&files.a);
        let find = FilePicker::new(&files.a, &[], nav.key());
        assert_eq!(find.preview.options(), PreviewOptions::FIND_FILE);
        const { assert!(!PreviewOptions::FIND_FILE.current_line) };
        let buffers = FilePicker::marked_buffers(&files.a, &[], nav.key());
        assert_eq!(buffers.preview.options(), PreviewOptions::BUFFERS);
        const { assert!(PreviewOptions::BUFFERS.current_line) };
        let marks = crate::tui::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(""),
            crate::tui::mark_picker::Ring::Global,
        );
        assert_eq!(marks.preview.options(), PreviewOptions::MARKS);
        const { assert!(PreviewOptions::MARKS.current_line) };
        const { assert!(PreviewOptions::FILE_MARKS.current_line) };
    }

    #[test]
    fn find_file_previews_a_file_without_the_current_line_and_buffers_with_it() {
        let files = Files::new("preview-line");
        let selected_line = |nav: &mut Navigation| {
            let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
            nav.app.draw(&mut frame).unwrap();
            frame.ansi().contains(crate::tui::faces::SELECTED_LINE.ansi)
        };
        let mut nav = navigation_at(&files.a);
        let messages = MessageLog::default();
        let mut find = FilePicker::new(&files.a, std::slice::from_ref(&files.b), nav.key());
        find.query = "b.org".to_owned();
        find.refresh();
        find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        find.preview.settle(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        assert!(!selected_line(&mut nav), "x f previews a file in general");
        find.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.a);

        let mut buffers =
            FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
        buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        buffers.preview.settle(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        assert!(selected_line(&mut nav), "x b previews a location");
        buffers.preview.restore(&mut nav);
        assert!(!selected_line(&mut nav), "the origin draws as it did");
    }

    #[test]
    fn a_query_with_no_match_shows_the_windows_own_buffer() {
        let files = Files::new("preview-no-match");
        let mut nav = navigation_at(&files.a);
        let messages = MessageLog::default();
        let mut find = FilePicker::new(&files.a, std::slice::from_ref(&files.b), nav.key());
        find.query = "b.org".to_owned();
        find.refresh();
        find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        find.preview.settle(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        find.query = "no-such-candidate".to_owned();
        find.refresh();
        find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        assert_eq!(
            nav.app.buffer.path(),
            files.a,
            "the stale preview is dropped"
        );
        assert!(!find.preview.waiting());
        let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        find.draw(
            &mut frame,
            crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
            test_panel_layout(crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            }),
        )
        .unwrap();
        assert!(ov_text::strip_ansi(&frame.ansi()).contains("No match"));
        find.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.a);

        let mut buffers =
            FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
        buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        buffers.preview.settle(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.b);
        buffers.query = "no-such-candidate".to_owned();
        buffers.refresh();
        buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        assert_eq!(nav.app.buffer.path(), files.a);
        buffers.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), files.a);
    }

    #[test]
    fn a_source_file_without_a_buried_view_opens_off_the_ui_thread() {
        let files = Files::new("source-open");
        let mut nav = navigation_at(&files.a);
        let saved = FileMark::source(
            &files.rust,
            None,
            crate::tui::SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 3,
            },
        );
        let Visit::Pending(pending) = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT) else {
            panic!("a source mark must open off the UI thread");
        };
        assert_eq!(nav.current_path, files.a);
        let view = wait_for_source(&pending.job);
        nav.finish_visit(pending.route, view);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(nav.source_view.as_ref().unwrap().mark().line, 40);
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
    }

    #[test]
    fn a_document_of_an_old_revision_is_labelled_with_it() {
        let files = Files::new("revision-label");
        let mut nav = navigation_at(&files.a);
        let key = (files.b.clone(), Some("0123abcd".to_owned()));
        let app = App::from_document(
            &OutlineDocument::from_source(mode_for(&files.b), "* B\n", &files.b),
            &files.b,
            WIDTH,
            HEIGHT,
        );
        nav.show(
            key,
            Buffer::Document(Box::new(DocumentBuffer::new(
                app,
                OutlineDocument::from_source(mode_for(&files.b), "* B\n", &files.b),
            ))),
        );
        assert!(
            super::super::ModelineData::modeline_path(&nav.app).ends_with("@0123abcd"),
            "{}",
            super::super::ModelineData::modeline_path(&nav.app)
        );
        let rebuilt = super::super::spawn_view_update(&nav.app).recv().unwrap();
        assert!(
            super::super::ModelineData::modeline_path(&rebuilt).ends_with("@0123abcd"),
            "a re-render keeps the revision label"
        );
        let plain = super::super::buffer_label(mode_for(&files.b), &files.b, None);
        assert!(!plain.contains('@'));
    }

    #[test]
    fn returns_keep_the_revision_of_a_historical_file() {
        let files = Files::new("revision");
        let resource = crate::resource::ResourceData::from_file(
            fs::read(&files.a).unwrap(),
            Some("0123abcd".to_owned()),
            &files.a,
        );
        let prepared = OutlineDocument::prepare_resource(
            &crate::mode::ORG_MODE,
            resource,
            &files.a,
            crate::document::Escapes::Dropped,
        )
        .unwrap();
        let document = DocumentBuffer::new(
            App::from_prepared(&prepared, &files.a, WIDTH, HEIGHT),
            prepared.document,
        );
        // A file-rev view of a file that also exists in the working tree.
        let mut nav = Navigation::new_resource(
            document.app,
            None,
            false,
            (files.a.clone(), Some("0123abcd".to_owned())),
            false,
        );
        nav.switched_source = document.source;
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(nav
            .buffers
            .contains(&(files.a.clone(), Some("0123abcd".to_owned()))));
        let saved = nav.global_marks.take().unwrap();
        assert_eq!(saved.revision.as_deref(), Some("0123abcd"));
        let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.key(), (files.a.clone(), Some("0123abcd".to_owned())));
        assert_eq!(nav.location().revision.as_deref(), Some("0123abcd"));
    }

    #[test]
    fn cancelling_the_mark_picker_restores_the_origin_window() {
        let files = Files::new("picker-cancel");
        let mut nav = navigation_at(&files.a);
        nav.global_marks.push(FileMark::source(
            &files.rust,
            None,
            crate::tui::SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 4,
            },
        ));
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        let mut picker = open_mark_picker(
            &mut nav,
            &startup,
            HEIGHT,
            crate::tui::mark_picker::Ring::Global,
        )
        .unwrap();
        picker.wait_for_labels();
        picker.show_selection(&mut nav, HEIGHT);
        // The document stays on screen while the source preview loads.
        assert!(picker.preview.waiting());
        assert!(!nav.app.source.is_empty());
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let screen = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        assert!(matches!(
            Box::new(picker).handle(esc, &mut nav, screen, test_panel_layout(screen),),
            MarkPickerAction::Closed
        ));
        assert_eq!(nav.app.buffer.path(), files.a);
        assert!(!nav.app.source.is_empty());
        assert_eq!(nav.app.picker_rows, None);
    }

    fn mark_screen() -> crate::tui::ScreenSize {
        crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        }
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    /// The mark on the heading `title` of the document on screen.
    fn heading_mark(nav: &mut Navigation, title: &str) -> Mark {
        nav.app.set_point_row(heading_row(&nav.app, title));
        nav.app.current_mark().unwrap()
    }

    /// The rows of the picker's list, as drawn.
    fn picker_rows(picker: &mut crate::tui::mark_picker::MarkPicker) -> Vec<String> {
        let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        let layout = test_panel_layout(mark_screen());
        picker.draw(&mut frame, mark_screen(), layout).unwrap();
        let panel = layout.frame_panel();
        (panel.prompt.y..HEIGHT)
            .map(|row| frame.row_text(row).trim_end().to_owned())
            .collect()
    }

    #[test]
    fn g_m_lists_the_marks_of_the_buffer_on_screen_from_every_visit() {
        use crate::tui::mark_picker::Ring;
        let files = Files::new("buffer-ring");
        let mut nav = navigation_at(&files.a);
        // A mark this buffer left in the global ring on an earlier visit,
        // then one in another file, then one set on this visit.
        let gamma = heading_mark(&mut nav, "Gamma");
        nav.global_marks.push(FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: files.a.clone(),
            revision: None,
            mark: gamma.clone(),
        });
        nav.global_marks.push(FileMark::source(
            &files.rust,
            None,
            crate::tui::SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 4,
            },
        ));
        let beta = heading_mark(&mut nav, "Beta");
        nav.app.buffer.marks().push(beta);
        nav.app.set_point_row(0);
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);

        // `r` lists every mark; `g m` only this buffer's, newest first.
        let mut global = crate::tui::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(""),
            Ring::Global,
        );
        global.wait_for_labels();
        assert_eq!(global.matches.len(), 3);
        let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        picker.wait_for_labels();
        picker.show_selection(&mut nav, HEIGHT);
        assert_eq!(picker.preview.options(), PreviewOptions::FILE_MARKS);
        assert!(picker.label_job.is_none(), "retained Org labels are ready");
        let rows = picker_rows(&mut picker);
        assert!(
            rows[0].contains("1/2") && rows[0].contains("Marks:"),
            "{rows:?}"
        );
        assert!(rows[1].contains("Beta"), "{rows:?}");
        assert!(rows[2].contains("Gamma"), "{rows:?}");
        assert!(!rows.iter().any(|row| row.contains("item_")), "{rows:?}");

        // The line is the text; the location and context are annotations,
        // matched only by `&`.
        let matched = |picker: &mut crate::tui::mark_picker::MarkPicker, query: &str| {
            picker.query = query.to_owned();
            picker.refresh();
            picker.matches.len()
        };
        assert_eq!(matched(&mut picker, "gamma"), 1);
        assert_eq!(matched(&mut picker, "a.org"), 0);
        assert_eq!(matched(&mut picker, "&a.org"), 2);
        assert_eq!(matched(&mut picker, "gamma &a.org"), 1);
        assert_eq!(matched(&mut picker, "!gamma"), 1);
        assert_eq!(matched(&mut picker, "&zzz"), 0);
        picker.query.clear();
        picker.refresh();

        // Enter moves point to the mark in place; the rest stay listed.
        picker.preview.settle(&mut nav);
        let MarkPickerAction::Accepted(visit) = Box::new(picker).handle(
            press(KeyCode::Enter, KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen()),
        ) else {
            panic!("Enter on a previewed mark accepts it");
        };
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(nav.app.cursor, heading_row(&nav.app, "Beta"));
        assert!(
            nav.app.buffer.marks().is_empty(),
            "the global ring holds them now"
        );
        let mut again = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        again.wait_for_labels();
        let lines: Vec<_> = again
            .matches
            .iter()
            .map(|index| again.candidates[*index].mark.source_line)
            .collect();
        assert_eq!(lines, vec![gamma.source_line]);
    }

    #[test]
    fn g_m_without_marks_in_the_buffer_says_so() {
        use crate::tui::mark_picker::Ring;
        let files = Files::new("buffer-ring-empty");
        let mut nav = navigation_at(&files.a);
        nav.global_marks.push(FileMark::source(
            &files.rust,
            None,
            crate::tui::SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 4,
            },
        ));
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        let Err(message) = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer) else {
            panic!("no marks in this buffer");
        };
        assert_eq!(message, "No marks in this buffer");
        assert_eq!(nav.app.picker_rows, None);
        // `r` still lists the other file's mark.
        assert!(open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Global).is_ok());
    }

    #[test]
    fn same_buffer_mark_preview_retains_companion_and_cancel_restores_position() {
        use crate::tui::{
            companion_view,
            preview::{Landing, Preview, Target},
            window,
        };
        let files = Files::new("local-companion-preview");
        for source in [false, true] {
            for width in [100, 54] {
                let mut nav = navigation_at(&files.a);
                if source {
                    nav.switch_buffer(
                        (files.rust.clone(), None),
                        Buffer::Source(Box::new(open_source(&files.rust))),
                        Leave::FORWARD,
                    );
                }
                nav.window_mut().fit(width, 30);
                window::focus_companion(companion_view(&mut nav), true, false);
                window::focus_companion(companion_view(&mut nav), false, false);
                let origin = nav.location();
                let identity = companion_view(&mut nav).companion().unwrap() as *const _ as usize;
                let mut selected = origin.clone();
                selected.mark.source_line = if source { 40 } else { 3 };
                selected.mark.heading_offset = None;
                let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
                preview.set_picker_rows(&mut nav, 8);
                let target = Target {
                    key: nav.key(),
                    landing: Landing::Mark(selected),
                    text: None,
                    preparation: None,
                    search: None,
                };
                preview.select(target.clone(), &mut nav);
                assert!(preview.shows(&target));
                assert!(
                    !preview.waiting(),
                    "same-buffer marks do not load a replacement"
                );
                let companion = companion_view(&mut nav).companion().unwrap();
                assert!(companion.shown);
                assert_eq!(companion as *const _ as usize, identity);
                let layout = nav
                    .source_view
                    .as_ref()
                    .map_or_else(|| nav.app.frame_layout(), |view| view.frame_layout());
                assert_eq!(layout.companion.is_some(), width == 100);
                preview.restore(&mut nav);
                assert_eq!(nav.location(), origin);
                assert_eq!(
                    companion_view(&mut nav).companion().unwrap() as *const _ as usize,
                    identity
                );
            }
        }
    }

    #[test]
    fn xref_previews_highlight_the_listed_locations_with_the_isearch_faces() {
        use crate::tui::{
            canvas::Canvas,
            faces,
            preview::{Landing, Preview, PreviewLocations, PreviewSearch, Target},
            source_view::SourceMark,
            FileMark,
        };
        let files = Files::new("xref-preview-highlights");
        let other = files.root.join("other.rs");
        fs::write(&other, "fn other() {\n    let a = 1;\n    let b = 2;\n}\n").unwrap();
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        nav.window_mut().fit(100, 30);
        let origin = nav.key();
        let target = |key: &BufferKey, line, at: Vec<(usize, usize)>| Target {
            key: key.clone(),
            landing: Landing::Mark(FileMark::source(
                &key.0,
                None,
                SourceMark {
                    exact: None,
                    line,
                    column: 5,
                    screen_offset: 0,
                },
            )),
            text: None,
            preparation: None,
            search: Some(PreviewSearch::Locations(Arc::new(PreviewLocations {
                name: "let".to_owned(),
                at,
            }))),
        };
        // Spans in (line, current) form, from the displayed text.
        let spans = |preview: &Preview, nav: &Navigation| {
            let highlights = preview.window_highlights().expect("preview highlights");
            let resource = crate::tui::preview::displayed_resource_for_test(nav).unwrap();
            assert!(Arc::ptr_eq(&highlights.resource, &resource));
            highlights
                .spans
                .iter()
                .map(|&(start, end, current)| {
                    assert_eq!(&resource.text().unwrap()[start..end], "let");
                    (resource.line_column(start).unwrap().0, current)
                })
                .collect::<Vec<_>>()
        };
        let mut preview = Preview::new(PreviewOptions::XREF, origin.clone());
        preview.set_picker_rows(&mut nav, 8);

        // A result in the window's own buffer moves its view in place.
        let listed = vec![(2, 5), (3, 5), (4, 5)];
        preview.select(target(&origin, 3, listed.clone()), &mut nav);
        preview.settle(&mut nav);
        assert_eq!(spans(&preview, &nav), [(2, false), (3, true), (4, false)]);
        let mut canvas = Canvas::new(100, 30);
        canvas.source_search = preview.window_highlights();
        nav.source_view.as_mut().unwrap().draw(&mut canvas).unwrap();
        let face_of_let = |canvas: &Canvas, text: &str| {
            let row = (0..30)
                .find(|row| canvas.row_text(*row).contains(text))
                .unwrap_or_else(|| panic!("{text} is not drawn"));
            let column = canvas.row_text(row).find(text).unwrap();
            canvas.palette.rgb_of(canvas.row(row)[column].bg)
        };
        assert_eq!(
            face_of_let(&canvas, "let item_1 "),
            faces::SEARCH_CURRENT_MATCH.bg
        );
        assert_eq!(face_of_let(&canvas, "let item_0 "), faces::SEARCH_MATCH.bg);
        assert_eq!(face_of_let(&canvas, "let item_5 "), None);

        // Moving within the file moves the current highlight.
        preview.select(target(&origin, 4, listed), &mut nav);
        preview.settle(&mut nav);
        assert_eq!(spans(&preview, &nav), [(2, false), (3, false), (4, true)]);

        // A result in another file loads it, with that file's results.
        let other_key = (other.clone(), None);
        preview.select(target(&other_key, 2, vec![(2, 5), (3, 5)]), &mut nav);
        preview.settle(&mut nav);
        let shown = crate::tui::preview::displayed_resource_for_test(&nav).unwrap();
        assert!(shown.text().unwrap().starts_with("fn other()"));
        assert_eq!(spans(&preview, &nav), [(2, true), (3, false)]);

        // Closing the picker puts the buffer back with nothing highlighted.
        preview.restore(&mut nav);
        assert_eq!(nav.key(), origin);
        assert!(preview.window_highlights().is_none());
    }

    #[test]
    fn g_m_in_a_source_view_previews_restores_and_accepts_its_marks() {
        use crate::tui::{buffer::BufferMarks, mark_picker::Ring};
        let files = Files::new("buffer-ring-source");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        // `G` leaves a mark at line 1, `g` one at the last line.
        let view = nav.source_view.as_mut().unwrap();
        view.handle(press(KeyCode::Char('G'), KeyModifiers::NONE));
        let last = view.mark().line;
        view.handle(press(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(view.own_marks().len(), 2);
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        for cancel in [
            press(KeyCode::Esc, KeyModifiers::NONE),
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ] {
            let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
            picker.wait_for_labels();
            let rows = picker_rows(&mut picker);
            assert!(rows[1].contains("fn second"), "newest first: {rows:?}");
            assert!(rows[2].contains("fn first"), "{rows:?}");
            picker.preview.settle(&mut nav);
            assert_eq!(nav.source_view.as_ref().unwrap().mark().line, last);
            // Esc and C-g put the view back as it was, marks and all.
            assert!(matches!(
                Box::new(picker).handle(
                    cancel,
                    &mut nav,
                    mark_screen(),
                    test_panel_layout(mark_screen()),
                ),
                MarkPickerAction::Closed
            ));
            let view = nav.source_view.as_ref().unwrap();
            assert_eq!(view.mark().line, 1);
            assert_eq!(view.own_marks().len(), 2);
            assert!(!view.previewing());
        }
        let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        picker.preview.settle(&mut nav);
        let MarkPickerAction::Accepted(visit) = Box::new(picker).handle(
            press(KeyCode::Enter, KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen()),
        ) else {
            panic!("Enter on a previewed mark accepts it");
        };
        finish_pending_visit(&mut nav, visit);
        let view = nav.source_view.as_ref().unwrap();
        assert_eq!(view.mark().line, last);
        assert!(
            view.own_marks().is_empty(),
            "the global ring holds them now"
        );
        let again = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        assert_eq!(again.matches.len(), 1);
    }

    #[test]
    fn g_m_previews_the_marks_of_a_generated_buffer_from_its_text() {
        use crate::tui::mark_picker::Ring;
        let files = Files::new("buffer-ring-log");
        let mut nav = navigation_at(&files.a);
        let mut log = crate::tui::message_log::MessageLog::default();
        for _ in 0..40 {
            log.push_opened(&files.b);
        }
        let log_path = PathBuf::from(message_log::LOG_PATH);
        let document =
            OutlineDocument::from_source(&crate::mode::LOG_MODE, &log.org_source(), &log_path);
        let mut app = App::from_document(&document, &log_path, WIDTH, HEIGHT);
        app.set_point_row(app.content_range().1 - 1);
        let mark = app.current_mark().unwrap();
        app.buffer.marks().push(mark.clone());
        app.set_point_row(0);
        nav.switch_buffer(
            (log_path.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: Some(document),
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
            Leave::FORWARD,
        );
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        picker.wait_for_labels();
        picker.show_selection(&mut nav, HEIGHT);
        assert!(
            picker.label_job.is_none(),
            "retained *log* labels are ready"
        );
        picker.preview.settle(&mut nav);
        assert_eq!(picker.preview.error, None);
        assert_eq!(nav.app.buffer.path(), log_path);
        assert_eq!(
            nav.app.current_mark().map(|shown| shown.source_line),
            Some(mark.source_line)
        );
        picker.preview.restore(&mut nav);
        assert_eq!(nav.app.cursor, 0);
    }

    #[test]
    fn g_m_typing_and_moving_keep_the_selection_on_a_large_listing() {
        use crate::tui::mark_picker::Ring;
        let root = std::env::temp_dir().join(format!("ov-nav-many-marks-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("many.org");
        let title = |index: usize| {
            let word = if index.is_multiple_of(7) {
                "alpha"
            } else {
                "beta"
            };
            format!("Heading {index} {word}")
        };
        let text: String = (0..400)
            .map(|index| format!("* {}\nbody {index}\n", title(index)))
            .collect();
        fs::write(&path, text).unwrap();
        let mut nav = navigation_at(&path);
        // A full ring from earlier visits and a full list of this visit's.
        for index in 0..64 {
            let mark = heading_mark(&mut nav, &title(index));
            nav.global_marks.push(FileMark {
                target: crate::tui::mark_ring::ReturnTarget::Resource,
                path: path.clone(),
                revision: None,
                mark,
            });
        }
        for index in 200..264 {
            let mark = heading_mark(&mut nav, &title(index));
            nav.app.push_mark(mark);
        }
        nav.app.set_point_row(0);
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &path);
        let mut picker =
            Box::new(open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap());
        picker.wait_for_labels();
        picker.show_selection(&mut nav, HEIGHT);
        assert_eq!(picker.matches.len(), 128);
        let selected_label = |picker: &crate::tui::mark_picker::MarkPicker| {
            picker.labels[picker.matches[picker.selected]].line.clone()
        };
        assert_eq!(selected_label(&picker), "* Heading 263 beta");
        for _ in 0..5 {
            picker = match picker.handle(
                press(KeyCode::Down, KeyModifiers::NONE),
                &mut nav,
                mark_screen(),
                test_panel_layout(mark_screen()),
            ) {
                MarkPickerAction::Keep(picker) => picker,
                _ => panic!("Down keeps the picker open"),
            };
        }
        assert_eq!(selected_label(&picker), "* Heading 258 beta");
        // Typing narrows the list from its newest match; nothing blanks.
        for ch in "alpha".chars() {
            picker = match picker.handle(
                press(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut nav,
                mark_screen(),
                test_panel_layout(mark_screen()),
            ) {
                MarkPickerAction::Keep(picker) => picker,
                _ => panic!("typing keeps the picker open"),
            };
            assert!(!picker.matches.is_empty(), "after {ch:?}");
            assert_eq!(picker.selected, 0);
        }
        let listed: Vec<_> = picker
            .matches
            .iter()
            .map(|index| picker.labels[*index].line.clone())
            .collect();
        assert!(
            listed.iter().all(|line| line.contains("alpha")),
            "{listed:?}"
        );
        assert_eq!(listed.len(), 19, "every seventh heading: {listed:?}");
        assert_eq!(listed[0], "* Heading 259 alpha");
        let rows = picker_rows(&mut picker);
        assert!(rows[0].contains("1/19"), "{rows:?}");
        // Backspace brings the whole list back, and the list stays drawn.
        for _ in 0.."alpha".len() {
            picker = match picker.handle(
                press(KeyCode::Backspace, KeyModifiers::NONE),
                &mut nav,
                mark_screen(),
                test_panel_layout(mark_screen()),
            ) {
                MarkPickerAction::Keep(picker) => picker,
                _ => panic!("Backspace keeps the picker open"),
            };
        }
        assert_eq!(picker.matches.len(), 128);
        assert_eq!(selected_label(&picker), "* Heading 263 beta");
        picker.preview.settle(&mut nav);
        let rows = picker_rows(&mut picker);
        assert!(
            rows[1..=picker.rows(HEIGHT)]
                .iter()
                .all(|row| row.contains("Heading")),
            "{rows:?}"
        );
        assert!(matches!(
            picker.handle(
                press(KeyCode::Esc, KeyModifiers::NONE),
                &mut nav,
                mark_screen(),
                test_panel_layout(mark_screen())
            ),
            MarkPickerAction::Closed
        ));
        assert_eq!(nav.app.cursor, 0);
        assert_eq!(nav.app.picker_rows, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_source_mark_in_the_document_mark_picker_previews_and_opens_as_source() {
        let files = Files::new("picker-source");
        let mut nav = navigation_at(&files.a);
        nav.global_marks.push(FileMark::source(
            &files.rust,
            None,
            crate::tui::SourceMark {
                exact: None,
                line: 40,
                column: 1,
                screen_offset: 4,
            },
        ));
        let startup = OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &files.a);
        let mut picker = open_mark_picker(
            &mut nav,
            &startup,
            HEIGHT,
            crate::tui::mark_picker::Ring::Global,
        )
        .unwrap();
        picker.wait_for_labels();
        picker.show_selection(&mut nav, HEIGHT);
        // The Org renderer never sees the Rust file: the document stays on
        // screen while the source preview is prepared.
        assert!(picker.preview.waiting());
        assert!(nav.source_view.is_none());
        assert_eq!(nav.app.buffer.path(), files.a);
        picker.preview.settle(&mut nav);
        let view = nav
            .source_view
            .as_ref()
            .expect("a source mark previews as source");
        assert_eq!(view.mark().line, 40);
        assert!(view.first_viewport_ready());

        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        };
        let MarkPickerAction::Accepted(visit) =
            Box::new(picker).handle(enter, &mut nav, screen, test_panel_layout(screen))
        else {
            panic!("Enter on a previewed mark accepts it");
        };
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(nav.source_view.as_ref().unwrap().mark().line, 40);
        assert!(nav.app.source.is_empty());
        assert!(nav.buffers.contains(&(files.a.clone(), None)));
    }

    #[test]
    fn an_edit_saved_while_the_file_is_on_screen_is_read_again() {
        let files = Files::new("edited-on-screen");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let original = nav.resource_snapshot().unwrap().0;
        // M-RET, edit and save in the editor while the files are on screen.
        for path in [&files.rust, &files.b] {
            let file = fs::File::options().append(true).open(path).unwrap();
            file.set_modified(SystemTime::now() + Duration::from_secs(60))
                .unwrap();
        }
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert!(!Arc::ptr_eq(&original, &nav.resource_snapshot().unwrap().0));
        // A document read after the save comes back as buried.
        nav.follow_now(&files.link(&files.a, None)).unwrap();
        assert!(nav.reuse(&(files.b.clone(), None)).is_some());
    }

    #[test]
    fn buried_source_views_park_workers_and_eviction_releases_them() {
        let files = Files::new("threads");
        let count = MAX_BURIED + 14;
        let mut buffers = BufferList::default();
        let mut tokens = Vec::new();
        for index in 0..count {
            let path = files.root.join(format!("f{index}.rs"));
            fs::write(&path, "fn a() {}\nfn b() {}\n".repeat(200)).unwrap();
            let view = open_source(&path);
            tokens.push(view.highlight_worker_token());
            buffers.bury((path, None), Buffer::Source(Box::new(view)));
        }
        // Each retained buffer owns one parked worker; evicted buffers release both.
        let workers = |tokens: &[std::sync::Weak<()>]| {
            tokens
                .iter()
                .map(|token| token.strong_count())
                .collect::<Vec<_>>()
        };
        let settled = |holders: &[usize]| {
            holders[..count - MAX_BURIED]
                .iter()
                .all(|holders| *holders == 0)
                && holders[count - MAX_BURIED..]
                    .iter()
                    .all(|holders| *holders == 2)
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !settled(&workers(&tokens)) {
            assert!(
                Instant::now() < deadline,
                "workers still running: {:?}",
                workers(&tokens)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let holders = workers(&tokens);
        // The oldest buffers were dropped; the most recent retain idle workers.
        assert_eq!(
            holders.iter().filter(|holders| **holders == 2).count(),
            MAX_BURIED
        );
        assert!(holders[..count - MAX_BURIED]
            .iter()
            .all(|holders| *holders == 0));
        assert_eq!(buffers.buried.len(), MAX_BURIED);

        // Showing a buried view wakes the same worker and colors its rows.
        let key = (files.root.join(format!("f{}.rs", count - 1)), None);
        let Some(Buffer::Source(view)) = buffers.take(&key).map(|p| p.split().1) else {
            panic!("the newest buffer stays buried");
        };
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(key, Buffer::Source(view), Leave::FORWARD);
        assert_eq!(tokens[count - 1].strong_count(), 2);
        let view = nav.source_view.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while view.waiting() {
            assert!(Instant::now() < deadline, "rows did not come back");
            view.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut frame = crate::tui::canvas::Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("\x1b[38;"));
    }

    #[test]
    fn a_file_changed_on_disk_is_read_again() {
        let files = Files::new("changed");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let file = fs::File::options().append(true).open(&files.a).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        let original = nav
            .buffers
            .buried
            .iter()
            .find(|entry| entry.key.0 == files.a)
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert!(!Arc::ptr_eq(&original, &nav.resource_snapshot().unwrap().0));
    }

    /// Session data with an empty log, for tests that reach no generated
    /// buffer.
    fn no_session() -> SessionData<'static> {
        SessionData::with_log(Box::leak(Box::default()))
    }

    fn window_order(nav: &Navigation) -> Vec<PathBuf> {
        nav.window_buffers
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn step(nav: &mut Navigation, back: bool) {
        let visit = nav
            .step_buffer(back, None, &no_session(), WIDTH, HEIGHT)
            .expect("another buffer");
        finish_pending_visit(nav, visit);
    }

    #[test]
    fn brackets_walk_the_window_buffers_without_reordering_them() {
        let files = Files::new("step");
        let mut nav = navigation_at(&files.a);
        arrange_a(&mut nav.app);
        let left_a = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.app.set_fold(Some(true));
        let left_b = document_state(&nav.app);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let view = nav.source_view.as_mut().unwrap();
        view.set_fold_for_test(0, true);
        view.go_to(40);
        let left_rust = view.view_state();
        let order = vec![files.rust.clone(), files.b.clone(), files.a.clone()];
        assert_eq!(window_order(&nav), order);
        let history = nav.file_history.len();

        // `[` `[` walks back two, `]` `]` forward again, each as left.
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(document_state(&nav.app), left_b);
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(document_state(&nav.app), left_a);
        step(&mut nav, false);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(document_state(&nav.app), left_b);
        step(&mut nav, false);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(nav.source_view.as_ref().unwrap().view_state(), left_rust);
        assert_eq!(window_order(&nav), order);
        // Stepping records no `q` history.
        assert_eq!(nav.file_history.len(), history);

        // Both ends wrap.
        step(&mut nav, false);
        assert_eq!(nav.current_path, files.a);
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(window_order(&nav), order);
    }

    #[test]
    fn another_switch_after_stepping_puts_its_buffer_first() {
        let files = Files::new("step-switch");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        step(&mut nav, true);
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.a);
        // A link from the stepped-to buffer: the link's buffer first, then
        // the one it left, then the rest in their old order.
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(
            window_order(&nav),
            vec![files.b.clone(), files.a.clone(), files.rust.clone()]
        );
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.a);
        // `q` still walks the link history, which the steps left alone:
        // b.org was left by a link last, from a.org.
        step(&mut nav, false);
        assert_eq!(nav.current_path, files.b);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(
            window_order(&nav),
            vec![files.a.clone(), files.b.clone(), files.rust.clone()]
        );
    }

    #[test]
    fn the_log_takes_part_and_is_rebuilt_only_when_it_changed() {
        let files = Files::new("step-log");
        let mut nav = navigation_at(&files.a);
        let log_path = PathBuf::from(message_log::LOG_PATH);
        let mut log = message_log::MessageLog::default();
        log.push("first".to_owned());
        let contents =
            OutlineDocument::from_source(mode_for(&log_path), &log.org_source(), &log_path);
        let app = App::from_document(&contents, &log_path, WIDTH, HEIGHT);
        nav.switch_buffer(
            (log_path.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, contents))),
            Leave::FORWARD,
        );
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(
            window_order(&nav),
            vec![files.b.clone(), log_path.clone(), files.a.clone()]
        );
        // Unchanged, the buried log comes back as it was left.
        let visit = nav
            .step_buffer(true, None, &SessionData::with_log(&log), WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, log_path);
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
        // A new entry rebuilds it once.
        log.push("second".to_owned());
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        assert!(nav.app.source.contains("second"));
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
        step(&mut nav, true);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn refreshing_a_generated_buffer_closes_its_explicit_inspection_with_its_space() {
        use crate::document::actions::{ActionDocument, ActionId, ActionProvider};
        struct Detail;
        impl ActionProvider for Detail {
            fn prepare(
                &self,
                _: ActionId,
                _: &crate::worker::WorkerPermit,
            ) -> Result<ActionDocument, String> {
                Ok(ActionDocument {
                    label: "*detail*".into(),
                    projection: crate::document::Projection::plain("Details".into()),
                })
            }
        }
        let files = Files::new("generated-refresh-inspection");
        let mut nav = navigation_at(&files.a);
        let path = Path::new(crate::mode::LOG_PATH);
        let mut log = MessageLog::default();
        log.push("first".to_owned());
        nav.open_generated(path, &SessionData::with_log(&log), WIDTH, HEIGHT);
        nav.app
            .show_prepared_action(crate::tui::prepared_action::Action {
                provider: std::sync::Arc::new(Detail),
                id: ActionId(0),
            });
        assert!(nav.app.explicit_preview());
        assert!(nav.app.frame_layout().link_preview.is_some());
        log.push("second".to_owned());
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        // The pane's content and its reserved space leave together.
        assert!(!nav.app.explicit_preview());
        assert!(nav.app.link_preview.is_none());
        assert_eq!(
            nav.app.link_preview_space,
            crate::tui::window::LinkPreviewSpace::Disabled
        );
        assert!(nav.app.frame_layout().link_preview.is_none());
    }

    #[test]
    fn refreshed_generated_snapshot_returns_without_reopening_a_file() {
        let files = Files::new("generated-refresh-return");
        let mut nav = navigation_at(&files.a);
        let path = Path::new(crate::mode::LOG_PATH);
        let mut log = MessageLog::default();
        log.push("first".to_owned());
        nav.open_generated(path, &SessionData::with_log(&log), WIDTH, HEIGHT);
        let original = nav.app.buffer.prepared_document().revision();
        log.push("a second entry changes the generated snapshot length".to_owned());
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        let refreshed = nav.app.buffer.prepared_document().clone();
        assert_ne!(original, refreshed.revision());
        assert_eq!(
            nav.switched_source.as_ref().unwrap().revision(),
            refreshed.revision()
        );
        assert!(Arc::ptr_eq(
            &nav.resource_snapshot().unwrap().0,
            refreshed.resource()
        ));
        let state = document_state(&nav.app);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, path);
        assert_eq!(
            nav.app.buffer.prepared_document().revision(),
            refreshed.revision()
        );
        assert_eq!(document_state(&nav.app), state);
        assert!(Arc::ptr_eq(
            &nav.resource_snapshot().unwrap().0,
            refreshed.resource()
        ));
    }

    #[test]
    fn generated_refresh_retains_launch_directory_and_ordinary_buffer_defaults() {
        let files = Files::new("generated-directory");
        let mut nav = navigation_at(&files.a);
        let defaults = Arc::new(crate::resource::NavigationContext {
            directory: files.root.join("launch"),
            project_root: None,
        });
        let path = Path::new(crate::mode::LOG_PATH);
        let mut log = message_log::MessageLog::default();
        log.push("before".to_owned());
        let mut session = SessionData::with_log(&log);
        session.navigation = Some(&defaults);
        nav.open_generated(path, &session, WIDTH, HEIGHT);
        let id = nav.selected_id;
        let old = nav.app.buffer.prepared_document().revision();
        assert!(Arc::ptr_eq(
            &nav.filesystem_navigation_context().unwrap(),
            &defaults
        ));
        log.push("after".to_owned());
        let mut session = SessionData::with_log(&log);
        session.navigation = Some(&defaults);
        assert!(nav.refresh_generated(&session));
        assert_ne!(nav.app.buffer.prepared_document().revision(), old);
        assert_eq!(nav.selected_id, id);
        assert!(Arc::ptr_eq(
            nav.app
                .buffer
                .prepared_document()
                .resource()
                .navigation
                .as_ref()
                .unwrap(),
            &defaults
        ));
        let picker = super::super::file_picker::FilePicker::with_navigation(
            path,
            &[],
            nav.key(),
            nav.filesystem_navigation_context().as_deref(),
        );
        assert_eq!(picker.root(), defaults.directory);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        assert!(nav.filesystem_navigation_context().is_none());
    }

    /// A second generated buffer takes the same generic paths as `*log*`:
    /// `refresh_generated` follows the data its mode's generator reads, and
    /// `[` `]` generate it again once it is no longer buried.
    #[test]
    fn a_second_generated_buffer_is_refreshed_and_stepped_to_through_its_mode() {
        let files = Files::new("step-tally");
        let mut nav = navigation_at(&files.a);
        let tally = PathBuf::from(crate::mode::TALLY_PATH);
        let mut log = MessageLog::default();
        log.push("first".to_owned());
        let app = App::new("", &tally, WIDTH, HEIGHT);
        nav.switch_buffer(
            (tally.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
            Leave::FORWARD,
        );
        assert!(nav.shows_generated());
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        assert!(nav.app.source.contains("1 messages"), "{}", nav.app.source);
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert_eq!(
            window_order(&nav),
            vec![files.b.clone(), tally.clone(), files.a.clone()]
        );
        // No longer buried, it is generated again from the current data.
        assert!(nav.buffers.take(&(tally.clone(), None)).is_some());
        log.push("second".to_owned());
        let visit = nav
            .step_buffer(true, None, &SessionData::with_log(&log), WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, tally);
        assert!(nav.app.source.contains("2 messages"), "{}", nav.app.source);
        // Generated at the data's version, it waits for the next change.
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
        log.push("third".to_owned());
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        assert!(nav.app.source.contains("3 messages"), "{}", nav.app.source);
    }

    /// A message raised in a shown `*log*` (a click on a link there) adds an
    /// entry; the refresh that shows the entry keeps the message on screen.
    #[test]
    fn a_generated_buffer_refresh_keeps_its_echo_message() {
        let files = Files::new("refresh-echo");
        let mut nav = navigation_at(&files.a);
        let log_path = PathBuf::from(message_log::LOG_PATH);
        let mut log = MessageLog::default();
        log.push("first".to_owned());
        let app = App::new("", &log_path, WIDTH, HEIGHT);
        nav.switch_buffer(
            (log_path, None),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
            Leave::FORWARD,
        );
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        nav.app.echo_message = Some("Open link in browser? y/N".to_owned().into());
        log.note_echo("Open link in browser? y/N", EchoKind::Logged);
        assert!(nav.refresh_generated(&SessionData::with_log(&log)));
        assert!(nav.app.source.contains("Open link"), "{}", nav.app.source);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("Open link in browser? y/N")
        );
    }

    /// A picker previews a generated buffer in the window while the window
    /// still holds another buffer: the refresh leaves the preview's text,
    /// made for the buffer the picker opened from, as it is.
    #[test]
    fn a_previewed_generated_buffer_is_not_regenerated() {
        let files = Files::new("preview-generated");
        let mut nav = navigation_at(&files.a);
        let tally = PathBuf::from(crate::mode::TALLY_PATH);
        let mut log = MessageLog::default();
        log.push("first".to_owned());
        let preview = App::new("* Preview\n", &tally, WIDTH, HEIGHT);
        let (origin, _, _) = nav.replace_window(preview, None, None);
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
        assert!(nav.app.source.contains("Preview"), "{}", nav.app.source);
        nav.replace_window(origin, None, None);
        assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    }

    #[test]
    fn a_step_continues_from_a_cancelled_one_and_one_buffer_has_no_other() {
        let files = Files::new("step-cancel");
        let mut nav = navigation_at(&files.a);
        assert!(nav
            .step_buffer(true, None, &no_session(), WIDTH, HEIGHT)
            .is_none());
        assert_eq!(nav.app.echo_message.as_deref(), Some("No other buffer"));
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        // A `[` whose target (b.org) never showed: the next `[` goes on.
        let visit = nav
            .step_buffer(
                true,
                Some(&(files.b.clone(), None)),
                &no_session(),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }

    #[test]
    fn a_deleted_buffer_can_be_stepped_to_from_its_retained_copy() {
        let files = Files::new("step-gone");
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        step(&mut nav, true);
        fs::remove_file(&files.b).unwrap();
        let visit = nav
            .step_buffer(false, None, &no_session(), WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.b);
        assert_eq!(window_order(&nav), vec![files.b.clone(), files.a.clone()]);
        let visit = nav
            .step_buffer(true, None, &no_session(), WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
    }
    fn shown_runtime(nav: &Navigation) -> super::super::buffer_store::RuntimeId {
        nav.displayed_identity.as_ref().unwrap().runtime().unwrap()
    }

    #[test]
    fn checked_out_source_resize_publishes_fold_edits_only_after_ui_return() {
        use super::super::buffer_store::Availability;
        use super::super::window::{FrameId, WindowId, WindowRef};
        for install in [false, true] {
            let files = Files::new(if install {
                "resize-fold-return"
            } else {
                "resize-fold-cancel"
            });
            let mut nav = navigation_at(&files.a);
            nav.switch_buffer(
                (files.rust.clone(), None),
                Buffer::Source(Box::new(open_source(&files.rust))),
                Leave::FORWARD,
            );
            let runtime = shown_runtime(&nav);
            let source = nav.source_view.as_mut().unwrap();
            source.handle(press(KeyCode::Left, KeyModifiers::NONE));
            assert!(source.folded.contains(&0));
            let reference = WindowRef {
                frame: FrameId(0),
                window: WindowId::at(2),
            };
            nav.attach_window(reference, 54, 12).unwrap();
            let (key, provider) = nav.take_shown().unwrap();
            let provider = provider
                .map(|buffer| match buffer {
                    Buffer::Source(view) => view,
                    _ => panic!("source"),
                })
                .begin_work()
                .unwrap_or_else(|_| panic!("UI provider"));
            let job = super::super::async_open::prepare_resized_visit(
                provider,
                crate::tui::SourceMark {
                    exact: None,
                    line: 40,
                    column: 1,
                    screen_offset: 2,
                },
                54,
                12,
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            let result = loop {
                if let Some(result) = job.poll() {
                    break result.unwrap();
                }
                assert!(Instant::now() < deadline, "resize worker completed");
                std::thread::yield_now();
            };
            assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
            let Buffer::Source(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
                panic!("source peer")
            };
            peer.refresh_buffer_state();
            assert!(
                peer.folded.contains(&0),
                "prepared reveal is not buffer authority"
            );
            if install {
                let Opened::Source(provider) = result else {
                    panic!("source result")
                };
                assert!(
                    !provider.folded.contains(&0),
                    "local mark preparation revealed its target"
                );
                nav.show(key, provider.map(Buffer::Source));
                assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
            } else {
                drop(result);
            }
            drop(job);
            let Buffer::Source(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
                panic!("source peer")
            };
            peer.refresh_buffer_state();
            assert_eq!(peer.folded.contains(&0), !install);
        }
    }

    #[test]
    fn identity_borrowed_source_open_returns_same_runtime_only_after_install() {
        use super::super::buffer_store::Availability;
        let files = Files::new("identity-source-return");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let runtime = shown_runtime(&nav);
        nav.switch_buffer(
            (files.b.clone(), None),
            Buffer::Document(Box::new(open_document(&files.b))),
            Leave::FORWARD,
        );
        let Follow::Open(job) = nav
            .follow_source_link(files.link(&files.rust, None), WIDTH, HEIGHT)
            .unwrap()
        else {
            panic!("buried source must prepare on worker")
        };
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        let result = wait_for_opened(&job);
        assert_eq!(
            nav.store.validate(runtime),
            Ok(Availability::CheckedOut),
            "polling is not installation"
        );
        nav.finish_open(result, WIDTH, HEIGHT).unwrap();
        assert_eq!(shown_runtime(&nav), runtime);
        assert_eq!(nav.selected_id, Some(runtime.buffer));
        assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
        assert!(nav.source_view.is_some());
    }

    #[test]
    fn pending_source_return_keeps_owner_until_ready_geometry_is_adopted() {
        use super::super::buffer_store::Availability;
        use super::readiness::VisitUpdate;
        let files = Files::new("pending-source-return-geometry");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let runtime = shown_runtime(&nav);
        let saved = nav.location();
        nav.switch_buffer(
            (files.b.clone(), None),
            Buffer::Document(Box::new(open_document(&files.b))),
            Leave::FORWARD,
        );
        let Visit::Pending(pending) = nav.visit(saved, Return::Step, WIDTH, HEIGHT) else {
            panic!("buried source must return through its UI-owned pending visit")
        };
        let mut slot = Some(pending);
        slot.as_mut().unwrap().job.wait_ready();
        assert_eq!(nav.current_path, files.b);
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        let size = super::super::ScreenSize {
            width: 54,
            height: 20,
        };
        assert!(matches!(
            nav.poll_visit(&mut slot, size),
            Some(VisitUpdate::Retrying { redraw: true })
        ));
        assert_eq!(
            nav.current_path, files.b,
            "completion cannot bypass resize readiness"
        );
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        slot.as_mut().unwrap().job.wait_ready();
        assert!(matches!(
            nav.poll_visit(&mut slot, size),
            Some(VisitUpdate::Returned { document: false })
        ));
        assert!(slot.is_none());
        assert_eq!(nav.current_path, files.rust);
        assert_eq!(shown_runtime(&nav), runtime);
        assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
        let view = nav.source_view.as_ref().unwrap();
        let (width, height, _, _) = view.panel_geometry();
        assert_eq!((width, height), (54, 20));
        assert!(view.first_viewport_ready());
    }

    #[test]
    fn identity_revoked_source_return_preserves_current_owner_and_launch_slots() {
        let files = Files::new("identity-source-revoked");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let old = shown_runtime(&nav);
        nav.switch_buffer(
            (files.b.clone(), None),
            Buffer::Document(Box::new(open_document(&files.b))),
            Leave::FORWARD,
        );
        let current = shown_runtime(&nav);
        let Follow::Open(job) = nav
            .follow_source_link(files.link(&files.rust, None), WIDTH, HEIGHT)
            .unwrap()
        else {
            panic!("worker expected")
        };
        let result = wait_for_opened(&job);
        nav.store.kill(old.buffer).unwrap();
        let reopened = nav.admit_provider(
            Buffer::Source(Box::new(open_source(&files.rust)))
                .into_owned(&(files.rust.clone(), None)),
        );
        assert_ne!(reopened.runtime().unwrap().buffer, old.buffer);
        assert!(nav.finish_open(result, WIDTH, HEIGHT).is_err());
        assert_eq!(shown_runtime(&nav), current);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.source_view.is_none());
        assert!(nav.stage_rx.is_none());
        assert!(nav.store.validate(old).is_err());
        drop(reopened);
    }

    #[test]
    fn identity_partial_document_worker_rebuild_retains_nonce() {
        use super::super::buffer_store::Availability;
        let files = Files::new("identity-partial-rebuild");
        let mut nav = navigation_at(&files.a);
        let runtime = shown_runtime(&nav);
        let (key, provider) = nav.take_shown().unwrap();
        let provider = provider.map(|buffer| {
            let Buffer::Document(mut document) = buffer else {
                unreachable!()
            };
            document.app = App::new("* Alpha\nalpha body\n", &files.a, WIDTH, HEIGHT);
            document.partial_zoom = true;
            Buffer::Document(document)
        });
        nav.buffers.bury(key, provider);
        nav.show(
            (files.b.clone(), None),
            Buffer::Document(Box::new(open_document(&files.b))),
        );
        let job = nav.document_job(files.link(&files.a, Some("*Gamma")), None, WIDTH, HEIGHT);
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        let result = wait_for_opened(&job);
        let Opened::Document(doc) = &result else {
            panic!("document result expected")
        };
        assert_eq!(doc.buffer.runtime(), Some(runtime));
        assert!(doc.buffer.app.source.contains("Gamma"));
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        nav.finish_open(result, WIDTH, HEIGHT).unwrap();
        assert_eq!(shown_runtime(&nav), runtime);
        assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
    }

    #[test]
    fn identity_preview_selection_display_and_canonical_are_distinct() {
        let files = Files::new("identity-preview-origin");
        let mut nav = navigation_at(&files.a);
        let origin = shown_runtime(&nav);
        let mut picker =
            FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
        picker.show_selection(&mut nav, &no_session(), HEIGHT);
        picker.preview.settle(&mut nav);
        let preview = shown_runtime(&nav);
        assert_ne!(preview.buffer, origin.buffer);
        assert_eq!(nav.selected_id, Some(origin.buffer));
        assert_eq!(nav.current_path, files.a);
        assert_eq!(
            nav.store.resource(preview.buffer).unwrap(),
            &ResourceKey(files.b.clone(), None)
        );
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.b.clone(), None)),
            None,
            "first visible preview is an association, not ordinary canonical selection"
        );
        picker.preview.restore(&mut nav);
        assert_eq!(shown_runtime(&nav), origin);
        assert!(
            nav.store.resource(preview.buffer).is_err(),
            "closing the fresh preview disposes its sole runtime"
        );
        picker.show_selection(&mut nav, &no_session(), HEIGHT);
        picker.preview.settle(&mut nav);
        let accepted = shown_runtime(&nav);
        let (key, provider) = picker.preview.accept(&mut nav).unwrap();
        assert_eq!(
            shown_runtime(&nav),
            origin,
            "accept first restores the real origin"
        );
        nav.accept_picked(key, provider);
        assert_eq!(shown_runtime(&nav), accepted);
        assert_eq!(nav.selected_id, Some(accepted.buffer));
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.b.clone(), None)),
            Some(accepted.buffer)
        );
    }

    #[test]
    fn identity_split_join_rejects_distinct_provisional_parts_without_losing_them() {
        let files = Files::new("identity-provisional-join");
        let key = (files.a.clone(), None);
        let (first, first_parts) = PreviewedBuffer::split(
            key.clone(),
            Buffer::Document(Box::new(open_document(&files.a))).into_owned(&key),
        );
        let (second, second_parts) = PreviewedBuffer::split(
            key.clone(),
            Buffer::Document(Box::new(open_document(&files.a))).into_owned(&key),
        );
        let error = match first.join(second_parts) {
            Err(error) => error,
            Ok(_) => panic!("distinct provisional payloads must not join"),
        };
        assert!(error.rest.join(first_parts).is_ok());
        assert!(second.join(error.parts).is_ok());
    }

    #[test]
    fn identity_mode_replacement_keeps_buffer_and_admits_nonce_before_old_disposal() {
        let files = Files::new("identity-mode-membership");
        let mut nav = navigation_at(&files.a);
        let initial = shown_runtime(&nav);
        let raw_resource = nav.app.buffer.resource().clone();
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let alternate = shown_runtime(&nav);
        assert!(std::sync::Arc::ptr_eq(
            &nav.source_view.as_ref().unwrap().buffer.resource,
            &raw_resource
        ));
        assert_eq!(alternate.buffer, initial.buffer);
        assert_ne!(alternate, initial);
        assert!(nav.store.validate(initial).is_ok());
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(shown_runtime(&nav), initial);
        assert!(std::sync::Arc::ptr_eq(
            nav.app.buffer.resource(),
            &raw_resource
        ));
        let visit = nav.set_major_mode(&crate::mode::TEXT_MODE, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let replaced = shown_runtime(&nav);
        assert_eq!(replaced.buffer, initial.buffer);
        assert_ne!(replaced, initial);
        assert!(nav.store.validate(initial).is_err());
        assert!(nav.store.validate(alternate).is_err());
        assert!(nav.store.validate(replaced).is_ok());
    }

    #[test]
    fn identity_same_resource_source_mode_change_admits_new_interpretation() {
        let files = Files::new("identity-source-mode-change");
        let mut nav = navigation_at(&files.a);
        let source = SourceView::open_in_mode(
            &files.link(&files.rust, None),
            &crate::mode::FUNDAMENTAL_MODE,
            WIDTH,
            HEIGHT,
        )
        .unwrap();
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(source)),
            Leave::FORWARD,
        );
        let previous = shown_runtime(&nav);
        nav.finish_source_open(open_source(&files.rust));
        let next = shown_runtime(&nav);
        assert_eq!(previous.buffer, next.buffer);
        assert_ne!(previous, next);
        assert!(nav.store.validate(previous).is_err());
        assert_eq!(nav.store.interpretation(next), Ok(nav.major_mode()));
    }
    #[test]
    fn identity_retention_eviction_releases_runtime_not_surviving_alternate_buffer() {
        let files = Files::new("identity-retention");
        let mut nav = navigation_at(&files.a);
        let original = shown_runtime(&nav);
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        let ordinary = shown_runtime(&nav);
        for index in 0..=MAX_BURIED {
            let key = (files.root.join(format!("retained-{index}.org")), None);
            let app = App::new("* Retained\n", &key.0, WIDTH, HEIGHT);
            nav.switch_buffer(
                key,
                Buffer::Document(Box::new(DocumentBuffer {
                    app,
                    source: None,
                    stage_rx: None,
                    partial_zoom: false,
                    fold_return: None,
                    theme_stage_generation: None,
                })),
                Leave::FORWARD,
            );
        }
        assert_eq!(nav.buffers.buried.len(), MAX_BURIED);
        assert!(nav.store.validate(ordinary).is_err());
        assert!(nav.store.validate(original).is_ok());
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.a.clone(), None)),
            Some(original.buffer)
        );
        nav.forget_killed_buffer(&(files.a.clone(), None));
        assert!(nav.store.validate(original).is_err());
        let provider = nav.admit_provider(
            Buffer::Document(Box::new(open_document(&files.a)))
                .into_owned(&(files.a.clone(), None)),
        );
        assert_ne!(provider.runtime().unwrap().buffer, original.buffer);
    }

    #[test]
    fn killing_a_buffer_drops_its_survey_toggle() {
        let files = Files::new("survey-toggle-kill");
        let mut nav = navigation_at(&files.a);
        let id = nav.selected_id.unwrap();
        nav.survey.toggle_for_test(id, true);
        assert_eq!(nav.survey.toggled_for_test(), [id]);
        nav.forget_killed_buffer(&(files.a.clone(), None));
        assert!(nav.survey.toggled_for_test().is_empty());
    }

    #[test]
    fn identity_initial_source_placeholder_is_not_a_registered_buffer() {
        let files = Files::new("identity-source-placeholder");
        let mut nav = Navigation::new_initial(
            App::new("", &files.rust, WIDTH, HEIGHT),
            None,
            false,
            files.rust.clone(),
            true,
        );
        assert_eq!(nav.selected_id, None);
        assert_eq!(nav.displayed_identity.as_ref().unwrap().runtime(), None);
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
            None
        );
        nav.install_initial_source(open_source(&files.rust));
        let runtime = shown_runtime(&nav);
        assert_eq!(nav.selected_id, Some(runtime.buffer));
        assert_eq!(nav.store.interpretation(runtime), Ok(nav.major_mode()));
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
            Some(runtime.buffer)
        );
    }
    #[test]
    fn identity_actual_borrowed_open_cancel_without_poll_retains_association() {
        let files = Files::new("identity-open-disposal");
        let mut nav = navigation_at(&files.a);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&files.rust))),
            Leave::FORWARD,
        );
        let borrowed = shown_runtime(&nav);
        nav.switch_buffer(
            (files.b.clone(), None),
            Buffer::Document(Box::new(open_document(&files.b))),
            Leave::FORWARD,
        );
        let origin = shown_runtime(&nav);
        let Follow::Open(job) = nav
            .follow_source_link(files.link(&files.rust, None), WIDTH, HEIGHT)
            .unwrap()
        else {
            panic!("actual borrowed OpenJob expected")
        };
        assert_eq!(
            nav.store.validate(borrowed),
            Ok(super::super::buffer_store::Availability::CheckedOut)
        );
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !nav.buffers.contains(&(files.rust.clone(), None)) {
            nav.poll_source_returns();
            assert!(
                Instant::now() < deadline,
                "cancelled OpenJob returns its provider"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            nav.store.validate(borrowed),
            Ok(super::super::buffer_store::Availability::Ui)
        );
        assert_eq!(
            nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
            Some(borrowed.buffer)
        );
        assert_eq!(shown_runtime(&nav), origin);
        assert_eq!(nav.current_path, files.b);
        assert!(nav.source_view.is_none());
    }
    #[test]
    fn identity_shown_link_derivative_rejects_same_resource_changed_runtime() {
        let files = Files::new("identity-shown-derivative");
        let mut nav = navigation_at(&files.a);
        let original = shown_runtime(&nav);
        let job = nav.document_job(files.link(&files.a, Some("*Gamma")), None, WIDTH, HEIGHT);
        let result = wait_for_opened(&job);
        assert!(matches!(result, Opened::Text(_)));
        let visit = nav.set_major_mode(&crate::mode::MARKDOWN_MODE, WIDTH, HEIGHT);
        assert!(matches!(visit, Visit::Pending(_)));
        finish_pending_visit(&mut nav, visit);
        let current = shown_runtime(&nav);
        assert_eq!(current.buffer, original.buffer);
        assert_ne!(current, original);
        let before = nav.location();
        let text = nav.app.source.to_string();
        assert!(nav.finish_open(result, WIDTH, HEIGHT).is_err());
        assert_eq!(shown_runtime(&nav), current);
        assert_eq!(nav.location(), before);
        assert_eq!(nav.app.source.as_ref(), text);
        assert!(nav.stage_rx.is_none());
    }
    #[test]
    fn provider_history_returns_to_resource_authority_instead_of_physical_origin() {
        use crate::resource::{OriginDescriptor, ResourceData, SnapshotAuthority};
        struct Authority(PathBuf);
        impl SnapshotAuthority for Authority {
            fn path(&self) -> &Path {
                &self.0
            }
            fn matches(&self, path: &Path, pin: Option<&str>) -> bool {
                path == self.0 && pin.is_none()
            }
            fn current(&self) -> Option<bool> {
                Some(true)
            }
            fn read(&self, _: &WorkerPermit, _: bool) -> io::Result<Arc<ResourceData>> {
                Err(io::Error::other("retained history must not reread"))
            }
        }
        let files = Files::new("provider-origin-history");
        let address = crate::frontend::virtual_path("cards:C1/index.org").unwrap();
        let mut resource = ResourceData::from_backend(
            b"* Provider card\nBody\n".to_vec(),
            None,
            "version-one".into(),
        );
        let data = Arc::get_mut(&mut resource).unwrap();
        data.authority = Some(Arc::new(Authority(address.clone())));
        data.navigation = Some(Arc::new(crate::resource::NavigationContext {
            directory: files.root.clone(),
            project_root: Some(files.root.clone()),
        }));
        data.origin = Some(Arc::new(OriginDescriptor {
            path: files.a.clone(),
            cwd: files.root.clone(),
            repository: None,
            link_repository: Some(files.root.clone()),
        }));
        let prepared = OutlineDocument::prepare_resource(
            &crate::mode::ORG_MODE,
            resource.clone(),
            &address,
            crate::document::Escapes::Dropped,
        )
        .unwrap();
        let app = App::from_prepared(&prepared, &address, WIDTH, HEIGHT);
        let mut nav = Navigation::new(app, None, false, address.clone());
        let id = nav.selected_id;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                let context = nav.filesystem_navigation_context().unwrap();
                assert_eq!(context.search_root(), files.root);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(nav.location().path, address);
        assert_eq!(
            nav.app.source_origin(nav.app.cursor).unwrap().source.path,
            files.a
        );
        nav.follow_now(&files.link(&files.b, None)).unwrap();
        assert!(nav.filesystem_navigation_context().is_none());
        assert_eq!(nav.file_history.last().unwrap().path, address);
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, address);
        assert_eq!(nav.selected_id, id);
        assert_eq!(
            nav.filesystem_navigation_context().unwrap().search_root(),
            files.root
        );
        assert!(Arc::ptr_eq(
            nav.app.buffer.prepared_document().resource(),
            &resource
        ));
        assert_eq!(
            nav.app.source_origin(nav.app.cursor).unwrap().source.path,
            files.a
        );
    }
}
