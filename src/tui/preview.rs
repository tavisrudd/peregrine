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
//! The frame owns terminal publication and its pacing; adoption here has no
//! independent timer. Only the newest ready candidate is shown. A candidate
//! for a selection the picker moved past may still be shown while input
//! keeps arriving, when the next selection comes, so the preview follows a
//! held key; once input stops, only the landed selection is ever published.
//!
//! Nothing here depends on the buffer's mode: the views answer through the
//! small traits in `buffer.rs`, and only the loader in `navigation.rs`
//! picks a view for a file.

use super::buffer_store::Provider;
use super::entry_view::Retired;
use super::navigation::{IntoOwnedBuffer, OwnedBuffer};
use super::{
    async_open::{Latest, LatestWorker},
    buffer::{PickerRows, STYLE_HOLD_LIMIT},
    file_picker::PickerOrigin,
    navigation::{load_preview, BufferKey, Navigation, PreviewedBuffer},
    FileMark,
};
#[cfg(test)]
use crate::document::Projection;
use crate::position::SourceHint;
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
    /// Pickers may follow a ready superseded candidate during repeated input.
    /// Passive companions publish only their current selection.
    publish_superseded: bool,
    /// Wake an idle host when its auxiliary details finish loading.
    wake_on_ready: bool,
}

impl PreviewOptions {
    pub(super) const LINK_COMPANION: Self = Self {
        current_line: true,
        publish_superseded: false,
        wake_on_ready: true,
    };
    /// `x f` previews a file in general.
    pub(super) const FIND_FILE: Self = Self {
        current_line: false,
        publish_superseded: true,
        wake_on_ready: false,
    };
    /// `x b` previews a buffer at its point.
    pub(super) const BUFFERS: Self = Self {
        current_line: true,
        publish_superseded: true,
        wake_on_ready: false,
    };
    /// `r` previews a mark.
    pub(super) const MARKS: Self = Self {
        current_line: true,
        publish_superseded: true,
        wake_on_ready: false,
    };
    /// `g m` previews a mark in the buffer on screen.
    pub(super) const FILE_MARKS: Self = Self {
        current_line: true,
        publish_superseded: true,
        wake_on_ready: false,
    };
    /// `M-.` and `M-k` preview a definition or reference.
    pub(super) const XREF: Self = Self {
        current_line: true,
        publish_superseded: true,
        wake_on_ready: false,
    };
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
    /// A worker-produced byte hint, proved against the snapshot being loaded.
    Source(SourceHint),
}

impl SourceHint {
    fn resolve(
        &self,
        path: &std::path::Path,
        resource: &Arc<crate::resource::ResourceData>,
    ) -> Result<FileMark, String> {
        if resource.file_stamp.as_ref() != Some(&self.stamp) {
            return Err("File changed since search; refresh the search".to_owned());
        }
        let exact = crate::position::LiteralPosition::new(
            resource,
            self.byte,
            crate::document::Affinity::Before,
        )
        .ok_or_else(|| "Search position is outside the loaded text".to_owned())?;
        let (line, column) = resource
            .line_column(self.byte)
            .ok_or_else(|| "Search position has no physical coordinates".to_owned())?;
        Ok(FileMark::source(
            path,
            None,
            super::SourceMark {
                exact: Some(exact),
                line,
                column,
                screen_offset: 0,
            },
        ))
    }
}
impl Landing {
    pub(super) fn resolve(
        &self,
        path: &std::path::Path,
        resource: &Arc<crate::resource::ResourceData>,
    ) -> Result<Self, String> {
        match self {
            Self::Source(hint) => hint.resolve(path, resource).map(Self::Mark),
            other => Ok(other.clone()),
        }
    }
}

/// A content query whose matches a preview highlights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewSearchQuery {
    pub(super) query: crate::search_pattern::syntax::Query,
    pub(super) scope: crate::search_pattern::syntax::MatchScope,
}

/// Exact occurrences of one name in one file, such as xref results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewLocations {
    pub(super) name: String,
    /// Each occurrence's 1-based line and 1-based character column.
    pub(super) at: Vec<(usize, usize)>,
}

/// What a preview highlights with the isearch faces: `isearch` for the
/// current match, `lazy-highlight` for the others. Ordinary previews
/// highlight nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewSearch {
    /// Every match of a content query; those on the landing's line are current.
    Query(Arc<PreviewSearchQuery>),
    /// The listed occurrences; the one at the landing is current.
    Locations(Arc<PreviewLocations>),
}

/// What a picker previews: a buffer, where to land in it and, for a
/// generated buffer that is no file on disk (`*log*`), its text, already
/// its mode's projection. Content predicates are optional and immutable;
/// ordinary previews do not prepare them.
#[derive(Clone)]
pub(super) struct Target {
    pub(super) key: BufferKey,
    pub(super) landing: Landing,
    pub(super) text: Option<Arc<crate::mode::GeneratedContent>>,
    pub(super) preparation: Option<Arc<dyn TargetPreparation>>,
    pub(super) search: Option<PreviewSearch>,
}

impl Target {
    fn same(&self, other: &Target) -> bool {
        self.same_buffer(other) && self.landing == other.landing && self.search == other.search
    }

    fn same_buffer(&self, other: &Target) -> bool {
        self.key == other.key
            && match (&self.landing, &other.landing) {
                (Landing::Source(a), Landing::Source(b)) => a.stamp == b.stamp,
                (Landing::Source(_), _) | (_, Landing::Source(_)) => false,
                _ => true,
            }
            && self.preparation.as_ref().map(|value| value.identity())
                == other.preparation.as_ref().map(|value| value.identity())
    }
}

/// The text of the buffer the window shows.
fn displayed_resource(nav: &Navigation) -> Option<Arc<crate::resource::ResourceData>> {
    let runtime = nav.displayed_identity.as_ref()?.runtime()?;
    nav.store.resource_data(runtime.buffer)
}

#[cfg(test)]
pub(super) fn displayed_resource_for_test(
    nav: &Navigation,
) -> Option<Arc<crate::resource::ResourceData>> {
    displayed_resource(nav)
}

/// Resolve each retained landing against the provider's own immutable snapshot.
/// Cache identity permits different source bytes; it never proves a new byte.
fn land_retained(
    target: &Target,
    resource: &Arc<crate::resource::ResourceData>,
    view: &mut dyn super::buffer::PreviewView,
) -> Result<bool, String> {
    match target.landing.resolve(&target.key.0, resource)? {
        Landing::Mark(mark) => Ok(view.land_on_mark(&mark)),
        _ => Ok(true),
    }
}

/// An immutable producer request, independent of the window that displays it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreparationIdentity {
    pub(super) producer: crate::command_name::Name,
    pub(super) revision: u64,
    pub(super) options: u64,
}

/// A mode supplies a provider on the existing preview loading worker. Target
/// identity covers every preparation input that affects its reusable contents.
pub(super) trait TargetPreparation: Send + Sync {
    /// A producer may resolve to another resource on the worker. The loaded
    /// buffer owns its identity; a provisional request key is only for caching.
    fn loaded_key(&self, _request: &Request, buffer: &super::navigation::Buffer) -> BufferKey {
        buffer.resource_key()
    }
    fn identity(&self) -> PreparationIdentity;
    fn prepare(
        &self,
        permit: &crate::worker::WorkerPermit,
        request: &Request,
    ) -> Result<super::navigation::Buffer, String>;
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
    checked_at: Instant,
}

/// Where a candidate or a shown preview came from, which decides where it
/// goes when the preview moves on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kept {
    /// Buried: it goes back to the buffer list as it is.
    Buried(Option<Instant>),
    /// Loaded for the preview: kept a while in case the selection returns.
    Loaded(Option<Instant>),
}

/// The age follows the provider, never the selection or cache insertion.
impl Kept {
    fn checked_at(self) -> Option<Instant> {
        match self {
            Self::Buried(at) | Self::Loaded(at) => at,
        }
    }
    fn validated(self, at: Instant) -> Self {
        match self {
            Self::Buried(_) => Self::Buried(Some(at)),
            Self::Loaded(_) => Self::Loaded(Some(at)),
        }
    }
}

const RETAINED_PREVIEW_AGE: Duration = Duration::from_secs(5);

/// One clock shared by loads, validation and admission. Tests advance time
/// explicitly; production has no timer or freshness polling.
#[derive(Clone, Default)]
struct PreviewClock {
    #[cfg(test)]
    injected: Option<Arc<std::sync::Mutex<Instant>>>,
}
impl PreviewClock {
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = &self.injected {
            return *now.lock().unwrap();
        }
        Instant::now()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReadyKey {
    size: (usize, usize),
    picker: PickerRows,
    theme: u64,
}

/// A buffer being readied off screen. Its unique lease owns every mutation;
/// selection, fitting, scrolling and resume revoke the settled proof.
struct Validation {
    target: Target,
    retained: RetainedPreview,
    generation: u64,
    job: crate::worker::WorkerJob<Option<Instant>>,
}

/// Both ordinary loads and fully prepared neighbours share the same retention.
enum RetainedPreview {
    Loaded(Target, OwnedBuffer, Kept),
    Prepared(Box<Pending>, Option<PrefetchKey>),
}
impl RetainedPreview {
    /// The cache keeps the unique lease outside the retired payload. Dropping
    /// an entry revokes its runtime on UI before worker-side bulk destruction.
    fn retain(self) -> Provider<Retired<Self>> {
        let mut identity = None;
        let retained = self.map_buffer(|buffer| {
            let (lease, payload) = buffer.split();
            identity = Some(lease);
            OwnedBuffer::provisional(payload.resource_key().into(), payload)
        });
        Provider::join(
            identity.expect("one provider per retained preview"),
            Retired::new(retained),
        )
    }

    fn take(provider: Provider<Retired<Self>>) -> Self {
        let (identity, retained) = provider.split();
        retained.into_inner().map_buffer(|buffer| {
            let (_, payload) = buffer.split();
            OwnedBuffer::join(identity, payload)
        })
    }

    fn map_buffer(self, map: impl FnOnce(OwnedBuffer) -> OwnedBuffer) -> Self {
        match self {
            Self::Loaded(target, buffer, kept) => Self::Loaded(target, map(buffer), kept),
            Self::Prepared(mut candidate, key) => {
                candidate.buffer = map(candidate.buffer);
                Self::Prepared(candidate, key)
            }
        }
    }

    fn target(&self) -> &Target {
        match self {
            Self::Loaded(target, ..) => target,
            Self::Prepared(candidate, _) => &candidate.target,
        }
    }
    fn buffer(&self) -> &OwnedBuffer {
        match self {
            Self::Loaded(_, buffer, _) => buffer,
            Self::Prepared(candidate, _) => &candidate.buffer,
        }
    }
    fn kept(&self) -> Kept {
        match self {
            Self::Loaded(_, _, kept) => *kept,
            Self::Prepared(candidate, _) => candidate.kept,
        }
    }
    fn validate_at(&mut self, at: Instant) {
        match self {
            Self::Loaded(_, _, kept) => *kept = kept.validated(at),
            Self::Prepared(candidate, _) => candidate.kept = candidate.kept.validated(at),
        }
    }
    fn into_parts(self) -> (Target, OwnedBuffer, Kept) {
        match self {
            Self::Loaded(target, buffer, kept) => (target, buffer, kept),
            Self::Prepared(candidate, _) => (candidate.target, candidate.buffer, candidate.kept),
        }
    }
    fn suspend(&mut self) {
        match self {
            Self::Loaded(_, buffer, _) => buffer.view_mut().suspend_preview_work(),
            Self::Prepared(candidate, _) => candidate.suspend(),
        }
    }

    fn prefetched(&self) -> Option<&PrefetchKey> {
        match self {
            Self::Prepared(_, key) => key.as_ref(),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct PrefetchKey {
    selected: Target,
    owner: Option<super::window::WindowRef>,
    generation: [u64; 3],
    ready: ReadyKey,
}
struct Prefetch {
    key: PrefetchKey,
    remaining: [Option<Target>; 2],
    loading_target: Option<Target>,
    job: Option<crate::worker::WorkerJob<Retired<Box<Pending>>>>,
    preparing: Option<Retired<Box<Pending>>>,
}
impl Prefetch {
    fn reserved(&self) -> usize {
        usize::from(self.job.is_some() || self.preparing.is_some())
    }
}

struct Pending {
    target: Target,
    buffer: OwnedBuffer,
    kept: Kept,
    since: Instant,
    search_job: Option<crate::worker::WorkerJob<Arc<super::search_ui::SourceHighlights>>>,
    highlights: Option<Arc<super::search_ui::SourceHighlights>>,
    search_error: Option<String>,
    configured: Option<ReadyKey>,
    ready_proof: Option<ReadyKey>,
    clock: PreviewClock,
    suspended: bool,
    #[cfg(test)]
    readiness_entries: usize,
}
impl Pending {
    fn invalidate_readiness(&mut self) {
        self.ready_proof = None;
    }

    fn suspend(&mut self) {
        self.suspended = true;
        self.invalidate_readiness();
        self.search_job = None;
        self.buffer.view_mut().suspend_preview_work();
    }

    fn resume(&mut self) {
        if !std::mem::take(&mut self.suspended) {
            return;
        }
        self.invalidate_readiness();
        self.configured = None;
        self.buffer.view_mut().resume_preview_work();
        self.search_job = prepare_search(&self.target, &self.buffer);
        self.since = self.clock.now();
    }
}

/// The same cancellable loader serves previews that replace the window and
/// auxiliary previews drawn beside a host that stays installed.
fn load_request(
    permit: &crate::worker::WorkerPermit,
    request: Request,
    clock: &PreviewClock,
) -> Result<Loaded, String> {
    let buffer = load_preview(permit, &request)?;
    let key = request.target.preparation.as_ref().map_or_else(
        || request.target.key.clone(),
        |producer| producer.loaded_key(&request, &buffer),
    );
    let buffer = buffer.into_owned(&key);
    Ok(Loaded {
        target: request.target,
        buffer,
        checked_at: clock.now(),
    })
}
#[cfg(test)]
type TestLoadGate = (
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
);

#[cfg(test)]
fn new_test_gate() -> TestLoadGate {
    (
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
}

#[cfg(test)]
fn wait_test_gate(
    gate: &Option<TestLoadGate>,
    permit: &crate::worker::WorkerPermit,
) -> Result<(), String> {
    if let Some((open, entered)) = gate {
        entered.store(true, std::sync::atomic::Ordering::Release);
        while !open.load(std::sync::atomic::Ordering::Acquire) {
            permit.check()?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
}

fn preview_worker(
    wake_on_ready: bool,
    clock: PreviewClock,
    #[cfg(test)] gate: Option<TestLoadGate>,
) -> LatestWorker<Request, Loaded> {
    let load = move |permit: &crate::worker::WorkerPermit, request| {
        #[cfg(test)]
        wait_test_gate(&gate, permit)?;
        load_request(permit, request, &clock)
    };
    if wake_on_ready {
        LatestWorker::spawn_waking("Preview", load)
    } else {
        LatestWorker::spawn("Preview", load)
    }
}

type SearchJob = crate::worker::WorkerJob<Arc<super::search_ui::SourceHighlights>>;

fn prepare_search(target: &Target, buffer: &OwnedBuffer) -> Option<SearchJob> {
    prepare_search_in(target, buffer.payload().resource_data())
}

/// Highlight `target`'s search in `resource`, the text the preview shows.
fn prepare_search_in(
    target: &Target,
    resource: Arc<crate::resource::ResourceData>,
) -> Option<SearchJob> {
    match target.search.as_ref()? {
        PreviewSearch::Query(query) => {
            let query = Arc::clone(query);
            let selected = match &target.landing {
                Landing::Source(hint) => Some(hint.byte),
                _ => None,
            };
            Some(crate::worker::WorkerJob::spawn(
                "Preview search",
                move |permit| {
                    super::search_ui::SourceHighlights::prepare(
                        resource,
                        &query.query,
                        query.scope,
                        selected,
                        permit,
                    )
                    .map(Arc::new)
                },
            ))
        }
        PreviewSearch::Locations(locations) => {
            let locations = Arc::clone(locations);
            let selected = match &target.landing {
                Landing::Source(hint) => resource.line_column(hint.byte),
                Landing::Mark(mark) => {
                    let mark = mark.source_mark();
                    Some((mark.line, mark.column))
                }
                Landing::Start | Landing::End => None,
            };
            Some(crate::worker::WorkerJob::spawn(
                "Preview search",
                move |permit| {
                    super::search_ui::SourceHighlights::locations(
                        resource,
                        &locations.name,
                        &locations.at,
                        selected,
                        permit,
                    )
                    .map(Arc::new)
                },
            ))
        }
    }
}

fn prepare_candidate(
    target: Target,
    buffer: impl IntoOwnedBuffer,
    kept: Kept,
    picker: PickerRows,
    layout: super::line_wrap::Defaults,
    clock: &PreviewClock,
) -> Box<Pending> {
    let mut buffer = buffer.into_owned(&target.key);
    buffer.payload_mut().configure_source_layout(layout);
    let search_job = prepare_search(&target, &buffer);
    let view = buffer.view_mut();
    view.set_picker(Some(picker));
    view.resume_preview_work();
    Box::new(Pending {
        target,
        buffer,
        kept,
        since: clock.now(),
        search_job,
        highlights: None,
        search_error: None,
        configured: None,
        ready_proof: None,
        clock: clock.clone(),
        suspended: false,
        #[cfg(test)]
        readiness_entries: 0,
    })
}

/// Advance one candidate against its host allocation without reloading it.
fn ready_candidate(
    pending: &mut Pending,
    size: (usize, usize),
    picker: PickerRows,
    interval: Duration,
) -> (bool, bool) {
    let key = ReadyKey {
        size,
        picker,
        theme: super::faces::generation(),
    };
    if pending.ready_proof == Some(key) {
        return (true, false);
    }
    #[cfg(test)]
    {
        pending.readiness_entries += 1;
    }
    if pending.configured != Some(key) {
        if pending.configured.is_some() {
            pending.since = pending.clock.now();
        }
        pending.buffer.view_mut().set_picker(Some(picker));
        if pending.buffer.view_mut().fitted() != size {
            pending.buffer.fit_parked(size.0, size.1);
        }
        pending.configured = Some(key);
    }
    let mut changed =
        pending.buffer.poll_geometry(interval) | pending.buffer.poll_background(interval);
    if let Some(result) = pending
        .search_job
        .as_ref()
        .and_then(crate::worker::WorkerJob::poll)
    {
        pending.search_job = None;
        match result {
            Ok(highlights) => pending.highlights = Some(highlights),
            Err(error) => pending.search_error = Some(error),
        }
        changed = true;
    }
    let ready = pending.search_job.is_none()
        && !pending.buffer.geometry_pending()
        && (pending.buffer.view_mut().visible_rows_styled()
            || pending.clock.now().saturating_duration_since(pending.since) >= STYLE_HOLD_LIMIT);
    if ready && !pending.buffer.waiting_background() {
        pending.ready_proof = Some(key);
    } else {
        pending.invalidate_readiness();
    }
    (ready, changed)
}

#[cfg(test)]
pub(super) fn candidate_for_test(request: Request) -> OwnedBuffer {
    let size = (request.width, request.height);
    let picker = request.picker;
    let loaded = load_request(
        &crate::worker::WorkerPermit::for_test(),
        request,
        &PreviewClock::default(),
    )
    .unwrap();
    let mut pending = prepare_candidate(
        loaded.target,
        loaded.buffer,
        Kept::Loaded(Some(loaded.checked_at)),
        picker,
        super::line_wrap::Defaults::default(),
        &PreviewClock::default(),
    );
    let _ = ready_candidate(&mut pending, size, picker, Duration::ZERO);
    pending.buffer
}

/// Collect completed preview work once more after frame pacing, before the
/// canvas is composed. Non-waking workers can finish during the FPS wait;
/// their already-ready result belongs to this frame rather than the next one.
/// Each owner is polled once, without waiting or draining until completion.
pub(super) fn poll_frame_boundary(runtime: &mut super::frame_state::SessionRuntime) -> bool {
    let interval = runtime.frame.display.frame_rate.interval();
    let layout = runtime.navigation.app.frame_layout();
    let mut changed = false;
    if let Some(entries) = &mut runtime.navigation.app.entries {
        entries.dirty |= super::entry_view::ENTRY_PREVIEW;
        entries.set_preview_frame_interval(interval);
        entries.fit(layout);
        changed |= entries.poll();
    }
    if let super::overlay::Overlay::Zoxide(menu) = &mut runtime.frame.input.overlay {
        menu.entries_mut().dirty |= super::entry_view::ENTRY_PREVIEW;
        menu.entries_mut().set_preview_frame_interval(interval);
        menu.fit(menu.layout(runtime.frame.display.surface));
        // Validation and acceptance remain with the menu owner. This boundary
        // only collects its entry rows and shared auxiliary preview.
        changed |= menu.entries_mut().poll();
    }
    if !runtime.frame.input.has_deferred_input() {
        if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
            preview.set_frame_interval(interval);
            if let Some(accept) = preview.poll(&mut runtime.navigation) {
                if accept {
                    runtime.frame.input.deferred_event =
                        Some(super::interaction_input::InputEvent::synthetic(
                            crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                                crossterm::event::KeyCode::Enter,
                                crossterm::event::KeyModifiers::NONE,
                            )),
                        ));
                }
                changed = true;
            }
        }
    }
    changed
}

/// The existing owners retain pending work across frame admissions. The
/// frame bit schedules the next collection; each preview keeps its own proof.
pub(super) fn frame_boundary_waiting(runtime: &mut super::frame_state::SessionRuntime) -> bool {
    runtime
        .navigation
        .app
        .entries
        .as_ref()
        .is_some_and(|entries| entries.waiting())
        || match &mut runtime.frame.input.overlay {
            super::overlay::Overlay::Zoxide(menu) => menu.entries_mut().waiting(),
            overlay => overlay
                .preview_mut()
                .is_some_and(|preview| preview.waiting()),
        }
}

/// Whether an auxiliary preview's loading belongs to its host's interaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewReadiness {
    /// The host's frame and interaction wait for the selected provider: the
    /// first candidate holds the last frame, and loading is foreground work.
    #[default]
    Synchronous,
    /// The host publishes without its provider. Before the host's first
    /// candidate is complete the pane stays empty; loading is follow-up work
    /// that owns no interaction barrier. Clearing restores that empty-pane
    /// policy. Refits of a shown provider hold, and replacement keeps the
    /// previous complete provider.
    Asynchronous,
}

/// How long an asynchronous host polls at the preview interval after a load
/// starts. A load that outlasts it (a slow or hung mount) is collected at the
/// host's ordinary work interval instead of waking the loop every millisecond.
pub(super) const ASYNCHRONOUS_POLL_GRACE: Duration = Duration::from_millis(50);

/// An auxiliary placement of the shared preview engine. The host remains the
/// selected provider; target loading, retention and publication belong to Preview.
pub(super) struct AuxiliaryPreview {
    engine: Box<Preview>,
    suspended: bool,
    readiness: PreviewReadiness,
    /// Asynchronous hosts only: no provider has been shown since the option
    /// was set or the pane cleared, so the empty pane may publish.
    first_fill: bool,
    /// Asynchronous hosts only: when the selected candidate's load started.
    load_started: Option<Instant>,
}

impl AuxiliaryPreview {
    pub(super) fn new(options: PreviewOptions) -> Self {
        let mut engine = Preview::new(options, (Default::default(), None));
        engine.placement = Placement::Auxiliary {
            size: (0, 0),
            shown: None,
            ready: false,
        };
        Self {
            engine: Box::new(engine),
            suspended: false,
            readiness: PreviewReadiness::default(),
            first_fill: false,
            load_started: None,
        }
    }

    pub(super) fn set_timing_owner(&mut self, owner: super::window::WindowRef) {
        if self.engine.timing_owner != Some(owner) {
            self.engine
                .finish_timing(crate::event_trace::Outcome::Cancelled);
            self.engine.timing_owner = Some(owner);
            self.engine.reconcile_prefetch();
        }
    }

    /// Choose the host's readiness policy; only hosts that opt in change it.
    pub(super) fn set_readiness(&mut self, readiness: PreviewReadiness) {
        self.readiness = readiness;
        self.first_fill =
            readiness == PreviewReadiness::Asynchronous && self.engine.auxiliary_shown().is_none();
        self.load_started = None;
    }

    /// An asynchronous load started within [`ASYNCHRONOUS_POLL_GRACE`] of `now`
    /// and is still pending.
    pub(super) fn in_asynchronous_poll_grace(&self, now: Instant) -> bool {
        self.engine.waiting()
            && self.load_started.is_some_and(|started| {
                now.saturating_duration_since(started) < ASYNCHRONOUS_POLL_GRACE
            })
    }

    #[cfg(test)]
    pub(super) fn load_started_for_test(&self) -> Option<Instant> {
        self.load_started
    }

    /// Asynchronous bookkeeping after selection or collection: a shown
    /// provider ends the first fill, and a settled load ends its grace.
    fn observe_asynchronous(&mut self, selection_changed: bool) {
        if self.readiness != PreviewReadiness::Asynchronous {
            return;
        }
        if self.engine.auxiliary_shown().is_some() {
            self.first_fill = false;
        }
        if !self.engine.waiting() {
            self.load_started = None;
        } else if selection_changed || self.load_started.is_none() {
            self.load_started = Some(Instant::now());
        }
    }

    pub(super) fn readiness(&self) -> PreviewReadiness {
        self.readiness
    }

    /// Loading or refitting that the host's interaction must wait for.
    /// An asynchronous preview's work is never an interaction barrier; a
    /// refit still holds the frame through [`Self::holding_frame`].
    pub(super) fn interaction_waiting(&self) -> bool {
        match self.readiness {
            PreviewReadiness::Synchronous => self.waiting(),
            PreviewReadiness::Asynchronous => false,
        }
    }

    #[cfg(test)]
    pub(super) fn settle_for_test(&mut self) {
        if let Some(worker) = &self.engine.worker {
            worker.wait_finished();
        }
        while self.waiting() {
            self.poll();
            std::thread::yield_now();
        }
    }

    #[cfg(test)]
    pub(super) fn settle_styling_for_test(&mut self) {
        self.settle_for_test();
        if let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut self.engine.placement
        {
            let super::navigation::Buffer::Source(view) = shown.buffer.payload_mut() else {
                panic!("source fixture expected");
            };
            view.settle_preview_styling_for_test();
        }
    }

    #[cfg(test)]
    pub(super) fn assert_source_syntax_bounds_for_test(&self, height: usize, fresh: bool) {
        let super::navigation::Buffer::Source(view) =
            self.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture expected");
        };
        view.assert_preview_syntax_bounds_for_test(height, fresh);
    }

    #[cfg(test)]
    pub(super) fn gate_requests_for_test(&mut self) -> TestLoadGate {
        self.engine.gate_requests_for_test()
    }
    #[cfg(test)]
    pub(super) fn gate_validation_for_test(&mut self) -> TestLoadGate {
        let gate = new_test_gate();
        self.engine.test_validation_gate = Some(gate.clone());
        gate
    }
    #[cfg(test)]
    pub(super) fn clock_for_test(&mut self) -> Arc<std::sync::Mutex<Instant>> {
        self.engine.inject_clock()
    }
    #[cfg(test)]
    pub(super) fn settle_prefetch_for_test(&mut self) {
        if let Some(job) = self
            .engine
            .prefetch
            .as_mut()
            .and_then(|work| work.job.as_mut())
        {
            job.wait_ready();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.engine.prefetch_pending() {
            self.poll();
            assert!(
                Instant::now() < deadline,
                "speculative readiness did not settle"
            );
            std::thread::yield_now();
        }
    }
    #[cfg(test)]
    pub(super) fn foreground_pending_for_test(&self) -> bool {
        self.engine.requested.is_some() || self.engine.validation.is_some()
    }

    #[cfg(test)]
    pub(super) fn timing_context_for_test(&self) -> Option<crate::event_trace::Context> {
        self.engine.timing_context_for_test()
    }

    /// The event the latest load request was made under.
    #[cfg(test)]
    pub(super) fn requested_context(&self) -> Option<crate::event_trace::Context> {
        self.engine
            .worker
            .as_ref()
            .and_then(LatestWorker::requested_context)
    }

    #[cfg(test)]
    pub(super) fn displayed_target(&self) -> Option<&Target> {
        self.engine.auxiliary_shown().map(|shown| &shown.target)
    }

    /// Hidden companions retain their intent and cached provider, while revoked
    /// selection prevents cancelled worker results from publishing off screen.
    pub(super) fn suspend(&mut self) {
        self.engine
            .finish_timing(crate::event_trace::Outcome::Cancelled);
        self.suspended = true;
        self.engine.stop_loading(None);
        self.engine.worker = None;
        self.engine.selected = None;
        for retained in &mut self.engine.kept {
            retained.payload_mut().suspend();
        }
        if let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut self.engine.placement
        {
            shown.suspend();
        }
    }

    pub(super) fn set_source_layout(&mut self, defaults: super::line_wrap::Defaults) {
        self.engine.source_layout = defaults;
    }

    pub(super) fn source_layout(&self) -> super::line_wrap::Defaults {
        self.engine.source_layout
    }

    pub(super) fn set_prefetch_generation(&mut self, generation: [u64; 3]) {
        self.engine.prefetch_generation = generation;
        self.engine.reconcile_prefetch();
    }
    pub(super) fn needs_prefetch(&self) -> bool {
        self.engine.needs_prefetch()
    }
    pub(super) fn prefetch_after_present(&mut self, neighbours: [Option<Target>; 2]) {
        self.engine.prefetch_after_present(neighbours);
    }
    pub(super) fn cancel_prefetch(&mut self) {
        self.engine.cancel_prefetch();
    }
    pub(super) fn prefetch_pending(&self) -> bool {
        self.engine.prefetch_pending()
    }

    pub(super) fn select_in(
        &mut self,
        target: Target,
        allocation: super::window::AuxiliaryAllocation,
    ) -> bool {
        let changed = !self.engine.is_selected(&target);
        self.select(target, allocation.fit().width, allocation.fit().height);
        changed
    }
    pub(super) fn resize_in(&mut self, allocation: super::window::AuxiliaryAllocation) {
        self.resize(allocation.fit().width, allocation.fit().height);
    }
    pub(super) fn draw_allocated(
        &mut self,
        canvas: &mut super::canvas::Canvas,
        owner: super::window::FrameLayout,
        allocation: super::window::AuxiliaryAllocation,
    ) -> std::io::Result<()> {
        let layout = allocation.layout(owner);
        if let Some(error) = self.error() {
            let mut body = canvas.region(layout.rects.body);
            body.text(0, 0, error, layout.rects.body.width);
        } else {
            self.draw_in(canvas, layout)?;
        }
        allocation.draw_border(canvas);
        Ok(())
    }
    pub(super) fn stage_allocated(
        &mut self,
        owner: super::buffer_store::BufferId,
        layout: super::window::FrameLayout,
        allocation: super::window::AuxiliaryAllocation,
    ) {
        let provider = allocation.layout(layout);
        self.engine.pending_paint = None;
        self.engine.staged_timing = None;
        if self.error().is_none() && provider.rects.body.width > 0 && provider.rects.body.height > 0
        {
            self.stage_paint(owner, provider);
        }
    }

    pub(super) fn select(&mut self, target: Target, width: usize, height: usize) {
        if std::mem::take(&mut self.suspended) {
            if let Placement::Auxiliary {
                shown: Some(shown),
                ready,
                ..
            } = &mut self.engine.placement
            {
                shown.resume();
                *ready = false;
            }
        }
        self.resize(width, height);
        let changed =
            self.readiness == PreviewReadiness::Asynchronous && !self.engine.is_selected(&target);
        self.engine.select_inner(target, None);
        self.observe_asynchronous(changed);
    }

    pub(super) fn resize(&mut self, width: usize, height: usize) {
        // Auxiliary hosts own their prompt. The parked provider uses the same
        // preview presentation with a reserved prompt row, so include that
        // hidden row in its fit budget to match the host's visible body.
        let height = height.saturating_add(1);
        let Placement::Auxiliary {
            size, shown, ready, ..
        } = &mut self.engine.placement
        else {
            unreachable!("auxiliary placement");
        };
        if *size != (width, height) {
            *size = (width, height);
            if let Some(shown) = shown {
                shown.invalidate_readiness();
                shown.configured = None;
                shown.since = shown.clock.now();
                shown.buffer.fit_parked(width, height);
                *ready = false;
            }
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let changed = self.engine.poll_inner(None).is_some();
        self.observe_asynchronous(false);
        changed
    }

    pub(super) fn ready_for(&self, target: &Target) -> bool {
        self.engine.is_selected(target)
            && self
                .engine
                .auxiliary_shown()
                .is_some_and(|shown| shown.target.same(target) && self.engine.auxiliary_ready())
    }

    pub(super) fn waiting(&self) -> bool {
        self.engine.waiting() || self.holding_frame()
    }

    /// Use the frame's already resolved timing policy, independently of pane size.
    pub(super) fn set_frame_interval(&mut self, resolved: Duration) {
        self.engine.set_frame_interval(resolved);
    }

    /// Keep the last complete terminal frame while a displayed provider refits
    /// or the first selected candidate is still being prepared. A new result
    /// must not publish a blank auxiliary pane before its provider exists,
    /// unless the host chose asynchronous readiness.
    pub(super) fn holding_frame(&self) -> bool {
        match self.engine.auxiliary_shown() {
            Some(_) => !self.engine.auxiliary_ready(),
            None => !self.first_fill && self.engine.selected.is_some() && self.engine.waiting(),
        }
    }

    pub(super) fn poll_interval(&self) -> Duration {
        self.engine.poll_interval()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.engine.error.as_deref()
    }

    pub(super) fn draw_in(
        &mut self,
        canvas: &mut super::canvas::Canvas,
        layout: super::window::FrameLayout,
    ) -> std::io::Result<()> {
        let layout = layout.with_preview_chrome(true);
        if let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut self.engine.placement
        {
            shown
                .buffer
                .view_mut()
                .bind_window(super::window::WindowRef {
                    frame: layout.frame,
                    window: layout.window,
                });
            let owner = canvas.positions.buffer;
            canvas.positions.buffer = None;
            let previous_search =
                std::mem::replace(&mut canvas.source_search, shown.highlights.clone());
            let drawn = shown.buffer.draw_in(canvas, layout);
            canvas.source_search = previous_search;
            canvas.positions.buffer = owner;
            drawn?;
        }
        Ok(())
    }

    pub(super) fn frame_layout(&self) -> Option<super::window::FrameLayout> {
        self.engine
            .auxiliary_shown()
            .map(|shown| shown.buffer.frame_layout())
    }

    /// Transfer only the selected, prepared provider to ordinary navigation.
    pub(super) fn accept(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<(BufferKey, OwnedBuffer)> {
        let target = self.engine.selected.as_ref()?;
        if !self.ready_for(target) {
            return None;
        }
        self.engine.reset_interaction(None);
        self.take_displayed(width, height)
    }
    fn take_displayed(&mut self, width: usize, height: usize) -> Option<(BufferKey, OwnedBuffer)> {
        let Placement::Auxiliary { shown, .. } = &mut self.engine.placement else {
            unreachable!("auxiliary placement");
        };
        let mut shown = shown.take()?;
        self.clear();
        let key = shown.buffer.payload().resource_key();
        shown.buffer.view_mut().set_picker(None);
        Some((key.clone(), shown.buffer.completed(&key.0, width, height)))
    }

    #[cfg(test)]
    pub(super) fn displayed_top_for_test(&self) -> isize {
        self.engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .window_rows()
            .top
    }
    pub(super) fn stage_paint(
        &mut self,
        owner: super::buffer_store::BufferId,
        layout: super::window::FrameLayout,
    ) {
        let layout = layout.with_preview_chrome(true);
        self.discard_staged_paint();
        if let Some(shown) = self.engine.auxiliary_shown() {
            let witness = shown.buffer.view().preview_witness(owner, layout);
            self.engine.stage_paint(witness, layout);
        }
    }
    pub(super) fn discard_staged_paint(&mut self) {
        self.engine.pending_paint = None;
        self.engine.staged_timing = None;
    }
    pub(super) fn commit_paint_at(&mut self, serial: Option<u64>, at: Option<Instant>) {
        self.engine.commit_paint_at(serial, at);
    }
    #[cfg(test)]
    pub(super) fn commit_paint(&mut self, serial: Option<u64>) {
        self.commit_paint_at(serial, None);
    }
    /// A successful image contains the currently selected candidate, rather
    /// than a retained previous preview while its replacement is preparing.
    pub(super) fn committed_selection(&self, serial: Option<u64>) -> bool {
        self.engine.painted.as_ref().is_some_and(|painted| {
            serial == Some(painted.serial)
                && self.engine.auxiliary_ready()
                && self.engine.selected.as_ref().is_some_and(|selected| {
                    self.engine
                        .auxiliary_shown()
                        .is_some_and(|shown| shown.target.same(selected))
                })
        })
    }
    /// Only the current ready selection can contribute an inspection overlay.
    pub(super) fn action_selection(
        &self,
    ) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        let shown = self.engine.auxiliary_shown()?;
        if !self.engine.auxiliary_ready()
            || !self
                .engine
                .selected
                .as_ref()
                .is_some_and(|selected| shown.target.same(selected))
        {
            return None;
        }
        shown.buffer.view().action_selection()
    }
    pub(super) fn painted_owner(&self) -> Option<super::buffer_store::BufferId> {
        self.engine
            .painted
            .as_ref()
            .map(|painted| painted.stamp.buffer)
    }
    pub(super) fn pointer(
        &mut self,
        nav: &mut Navigation,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
        size: (usize, usize),
    ) -> std::io::Result<Option<(BufferKey, OwnedBuffer)>> {
        let Some(mark) = self.pointer_mark(nav, command, row, column, serial)? else {
            return Ok(None);
        };
        self.engine.interaction = None;
        let Some((key, mut buffer)) = self.take_displayed(size.0, size.1) else {
            return Ok(None);
        };
        buffer.view_mut().land_on_mark(&mark);
        Ok(Some((key, buffer)))
    }
    /// Relative auxiliary scrolling uses the same presented witness and
    /// checkpoint as picker interaction without admitting a provisional provider.
    pub(super) fn scroll(
        &mut self,
        owner: super::buffer_store::BufferId,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<()> {
        if matches!(
            command,
            super::keymap::Command::PreviewScrollUp | super::keymap::Command::PreviewScrollDown
        ) {
            self.engine
                .pointer_inner(None, Some(owner), command, row, column, serial)?;
        }
        Ok(())
    }
    /// Admit the same proved preview click without transferring its provider.
    pub(super) fn pointer_mark(
        &mut self,
        nav: &mut Navigation,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<Option<FileMark>> {
        self.engine.pointer(nav, command, row, column, serial)
    }
    /// Hover shares the ordinary buffer capability and rejects a replaced,
    /// resized or unpublished provider before reading its cached row facts.
    pub(super) fn hover(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        serial: Option<u64>,
    ) -> bool {
        let Some(painted) = self.engine.painted.as_ref() else {
            return false;
        };
        if serial != Some(painted.serial) {
            return false;
        }
        let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut self.engine.placement
        else {
            return false;
        };
        if shown.buffer.geometry_pending() {
            return false;
        }
        let witness = shown
            .buffer
            .view()
            .preview_witness(painted.stamp.buffer, painted.layout);
        if painted.stamp != PaintStamp::of(&witness) {
            return false;
        }
        if let Some(routed) = painted.layout.route_mouse(mouse) {
            shown
                .buffer
                .view_mut()
                .preview_hover(routed.event, painted.layout)
        } else {
            shown.buffer.view_mut().clear_preview_hover()
        }
    }
    /// Lend only the hovered link from the same accepted auxiliary provider.
    pub(super) fn hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        let painted = self.engine.painted.as_ref()?;
        let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &self.engine.placement
        else {
            return None;
        };
        let source = shown.buffer.view().hover_title()?;
        if shown.buffer.geometry_pending() {
            return None;
        }
        let witness = shown
            .buffer
            .view()
            .preview_witness(painted.stamp.buffer, painted.layout);
        (painted.stamp == PaintStamp::of(&witness)).then_some(source)
    }

    /// Resolve only an accepted producer-proved auxiliary cell; the provider
    /// remains provisional and its action data stays in its frozen snapshot.
    pub(super) fn prepared_action_at(
        &mut self,
        nav: &mut Navigation,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<Option<super::prepared_action::Action>> {
        let Some(mark) = self.pointer_mark(
            nav,
            super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            serial,
        )?
        else {
            return Ok(None);
        };
        let Some(position) = mark
            .mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
        else {
            return Ok(None);
        };
        let Some(shown) = self.engine.auxiliary_shown() else {
            return Ok(None);
        };
        Ok(shown.buffer.view().prepared_action(position))
    }
    pub(super) fn clear(&mut self) {
        self.engine
            .finish_timing(crate::event_trace::Outcome::Cancelled);
        self.engine.reset_interaction(None);
        self.engine.painted = None;
        self.engine.stop_loading(None);
        self.engine.worker = None;
        self.engine.selected = None;
        self.engine.cancel_prefetch();
        self.engine.kept.clear();
        self.engine.error = None;
        self.engine.pending_accept = false;
        self.load_started = None;
        self.first_fill = self.readiness == PreviewReadiness::Asynchronous;
        if let Placement::Auxiliary { shown, .. } = &mut self.engine.placement {
            *shown = None;
        }
    }
}

/// Placement changes only the displayed provider and allocation. Both hosts
/// share selection, loading, readiness, bounded retention and publication.
enum Placement {
    Window,
    Auxiliary {
        size: (usize, usize),
        shown: Option<Box<Pending>>,
        ready: bool,
    },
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

/// The painted projection, independent of registry admission. Auxiliary
/// providers remain provisional until they are used or accepted.
#[derive(Clone, PartialEq, Eq)]
struct PaintStamp {
    window: super::window::WindowRef,
    buffer: super::buffer_store::BufferId,
    snapshot: super::cell_map::Snapshot,
    body: super::canvas::Rect,
    top: usize,
    layout: u64,
    folds: u64,
    scope: Option<usize>,
}
impl PaintStamp {
    fn of(witness: &super::cell_map::Witness) -> Self {
        Self {
            window: witness.window,
            buffer: witness.buffer,
            snapshot: witness.snapshot.clone(),
            body: witness.body,
            top: witness.top,
            layout: witness.layout,
            folds: witness.folds,
            scope: witness.scope,
        }
    }
    fn same_view(&self, witness: &super::cell_map::Witness) -> bool {
        let mut stamp = Self::of(witness);
        stamp.top = self.top;
        // Wheel input may address a parked host through its attached runtime.
        // Exact presses still compare the full stamp below, including owner.
        stamp.buffer = self.buffer;
        *self == stamp
    }
}
struct Painted {
    stamp: PaintStamp,
    layout: super::window::FrameLayout,
    serial: u64,
}
struct Interaction {
    key: BufferKey,
    origin: super::preview_point::PreviewCheckpoint,
    points: super::preview_point::PointProjection,
}

pub(super) struct Preview {
    source_layout: super::line_wrap::Defaults,
    clock: PreviewClock,
    frame_interval: Duration,
    placement: Placement,
    painted: Option<Painted>,
    pending_paint: Option<(PaintStamp, super::window::FrameLayout)>,
    interaction: Option<Box<Interaction>>,
    timing_owner: Option<super::window::WindowRef>,
    timing: Option<super::interaction_timing::PreviewEvent>,
    request_generation: u64,
    staged_timing: Option<u64>,
    #[cfg(test)]
    test_load_gate: Option<TestLoadGate>,
    #[cfg(test)]
    test_validation_gate: Option<TestLoadGate>,
    #[cfg(test)]
    test_prefetch_gate: Option<TestLoadGate>,
    #[cfg(test)]
    prefetch_collections: usize,
    options: PreviewOptions,
    /// The window's buffer when the picker opened.
    origin_key: BufferKey,
    /// What the window showed when the picker opened, while a preview is
    /// in the window instead.
    origin: Option<PickerOrigin>,
    /// Same-buffer mark previews move its existing view, retaining companion state.
    local_origin: Option<super::FileMark>,
    local_visibility: Option<super::buffer::MarkVisibility>,
    local_target: Option<Target>,
    /// Rows the picker takes below the window.
    rows: usize,
    shown: Option<Shown>,
    /// The selection's buffer, being readied off screen.
    pending: Option<Box<Pending>>,
    /// A buffer for a selection the picker moved past, still readying. It
    /// is shown only when the next selection comes, if it is ready by then.
    superseded: Option<Box<Pending>>,
    kept: Vec<Provider<Retired<RetainedPreview>>>,
    prefetch: Option<Prefetch>,
    prefetch_generation: [u64; 3],
    prefetch_enabled: bool,
    validation: Option<Validation>,
    worker: Option<LatestWorker<Request, Loaded>>,
    /// The latest load asked of the worker, until it lands.
    requested: Option<Target>,
    /// The latest target the picker selected.
    selected: Option<Target>,
    /// Enter was pressed while the selection's preview was being readied.
    pub(super) pending_accept: bool,
    /// Why the latest preview failed.
    pub(super) error: Option<String>,
    /// The search highlights of what the window shows, in the window
    /// placement; the auxiliary placement keeps them on its shown candidate.
    window_highlights: Option<Arc<super::search_ui::SourceHighlights>>,
    /// Highlights being prepared for a target the window already shows.
    window_search: Option<SearchJob>,
}

impl Preview {
    fn prefetch_key_matches(&self, key: &PrefetchKey) -> bool {
        self.is_selected(&key.selected)
            && self.timing_owner == key.owner
            && self.prefetch_generation == key.generation
            && self.size(None) == key.ready.size
            && self.picker() == key.ready.picker
            && super::faces::generation() == key.ready.theme
    }

    fn reconcile_prefetch(&mut self) {
        if self
            .prefetch
            .as_ref()
            .is_some_and(|work| !self.prefetch_key_matches(&work.key))
        {
            self.prefetch = None;
        }
        // Detach before retaining so the predicate borrows only the shared
        // admission inputs. Dropped wrappers retire their payloads off UI.
        let mut kept = std::mem::take(&mut self.kept);
        kept.retain(|retained| {
            retained
                .payload()
                .prefetched()
                .is_none_or(|key| self.prefetch_key_matches(key))
        });
        self.kept = kept;
    }

    fn cancel_prefetch(&mut self) {
        self.prefetch = None;
        self.kept
            .retain(|retained| retained.payload().prefetched().is_none());
    }

    fn needs_prefetch(&self) -> bool {
        self.selected.is_some()
            && self
                .prefetch
                .as_ref()
                .is_none_or(|work| !self.prefetch_key_matches(&work.key))
    }

    fn prefetch_after_present(&mut self, neighbours: [Option<Target>; 2]) {
        self.prefetch_enabled = true;
        self.reconcile_prefetch();
        if self.needs_prefetch() {
            self.prefetch = Some(Prefetch {
                key: PrefetchKey {
                    selected: self.selected.as_ref().unwrap().clone(),
                    owner: self.timing_owner,
                    generation: self.prefetch_generation,
                    ready: ReadyKey {
                        size: self.size(None),
                        picker: self.picker(),
                        theme: super::faces::generation(),
                    },
                },
                remaining: neighbours,
                loading_target: None,
                job: None,
                preparing: None,
            });
        }
        if self.waiting() {
            return;
        }
        let Some(work) = &mut self.prefetch else {
            return;
        };
        if work.reserved() != 0 {
            return;
        }
        // Each side is consumed once, including failures and already-kept
        // neighbours. The exhausted key stays installed until invalidation.
        let target = work
            .remaining
            .iter_mut()
            .filter_map(Option::take)
            .find(|target| {
                !target.same(&work.key.selected)
                    && !self
                        .kept
                        .iter()
                        .any(|old| old.payload().target().same(target))
            });
        let Some(target) = target else {
            return;
        };
        let size = work.key.ready.size;
        let picker = self.picker_for(Some(&target));
        self.make_room(1);
        let work = self.prefetch.as_mut().unwrap();
        work.loading_target = Some(target.clone());
        let defaults = self.source_layout;
        let interval = self.frame_interval;
        let clock = self.clock.clone();
        #[cfg(test)]
        let gate = self.test_prefetch_gate.clone();
        let _independent = crate::event_trace::without_context();
        work.job = Some(crate::worker::WorkerJob::spawn_low_priority(
            "Preview neighbour",
            move |permit| {
                #[cfg(test)]
                wait_test_gate(&gate, permit)?;
                let loaded = load_request(
                    permit,
                    Request {
                        target,
                        width: size.0,
                        height: size.1,
                        picker,
                    },
                    &clock,
                )?;
                let mut candidate = prepare_candidate(
                    loaded.target,
                    loaded.buffer,
                    Kept::Loaded(Some(loaded.checked_at)),
                    picker,
                    defaults,
                    &clock,
                );
                // Readiness is the ordinary one-pass primitive. Its background
                // publications continue through normal owner collection on UI.
                ready_candidate(&mut candidate, size, picker, interval);
                permit.check()?;
                Ok(Retired::new(candidate))
            },
        ));
    }

    fn prefetch_pending(&self) -> bool {
        self.prefetch
            .as_ref()
            .is_some_and(|work| work.reserved() != 0)
    }

    fn poll_prefetch(&mut self) -> bool {
        let Some(work) = &self.prefetch else {
            return false;
        };
        // A pending bit/result witness is the only warm-turn probe. Exhausted
        // speculation and an unready worker enter no channel or provider work.
        if work.preparing.is_none()
            && !work
                .job
                .as_ref()
                .is_some_and(crate::worker::WorkerJob::result_ready)
        {
            return false;
        }
        #[cfg(test)]
        {
            self.prefetch_collections += 1;
        }
        self.reconcile_prefetch();
        let Some(work) = &mut self.prefetch else {
            return false;
        };
        let mut changed = false;
        if work
            .job
            .as_ref()
            .is_some_and(crate::worker::WorkerJob::result_ready)
        {
            let job = work.job.take().unwrap();
            if let Some(Ok(candidate)) = job.poll() {
                work.preparing = Some(candidate);
            }
            changed = true;
        }
        let Some(candidate) = &mut work.preparing else {
            return changed;
        };
        let picker = candidate
            .configured
            .expect("worker configured neighbour")
            .picker;
        ready_candidate(candidate, work.key.ready.size, picker, self.frame_interval);
        if candidate.search_error.is_some()
            || (candidate.ready_proof.is_none()
                && candidate
                    .clock
                    .now()
                    .saturating_duration_since(candidate.since)
                    >= STYLE_HOLD_LIMIT)
        {
            work.preparing = None;
            work.loading_target = None;
            return true;
        }
        if candidate.ready_proof.is_some() {
            let candidate = work.preparing.take().unwrap().into_inner();
            let key = work.key.clone();
            work.loading_target = None;
            self.put_away_retained(None, RetainedPreview::Prepared(candidate, Some(key)));
            return true;
        }
        changed
    }

    #[cfg(test)]
    fn inject_clock(&mut self) -> Arc<std::sync::Mutex<Instant>> {
        let now = Arc::new(std::sync::Mutex::new(Instant::now()));
        self.clock.injected = Some(now.clone());
        now
    }

    /// Gate the ordinary loader, without replacing targets or host adapters.
    #[cfg(test)]
    pub(super) fn gate_requests_for_test(&mut self) -> TestLoadGate {
        let gate = new_test_gate();
        self.test_load_gate = Some(gate.clone());
        self.worker = None;
        gate
    }

    #[cfg(test)]
    pub(super) fn timing_context_for_test(&self) -> Option<crate::event_trace::Context> {
        self.timing.as_ref().map(|timing| timing.context)
    }
    pub(super) fn new(options: PreviewOptions, origin_key: BufferKey) -> Self {
        super::source_view::prefetch_syntax_theme();
        Self {
            source_layout: super::line_wrap::Defaults::default(),
            clock: PreviewClock::default(),
            frame_interval: super::frame_rate::FrameRate::Fps60.interval(),
            placement: Placement::Window,
            painted: None,
            pending_paint: None,
            interaction: None,
            timing_owner: None,
            timing: None,
            request_generation: 0,
            staged_timing: None,
            #[cfg(test)]
            test_load_gate: None,
            #[cfg(test)]
            test_validation_gate: None,
            #[cfg(test)]
            test_prefetch_gate: None,
            #[cfg(test)]
            prefetch_collections: 0,
            options,
            origin_key,
            origin: None,
            local_origin: None,
            local_visibility: None,
            local_target: None,
            rows: 0,
            shown: None,
            pending: None,
            superseded: None,
            kept: Vec::with_capacity(KEPT_LOADS),
            prefetch: None,
            prefetch_generation: [0; 3],
            prefetch_enabled: false,
            validation: None,
            worker: None,
            requested: None,
            selected: None,
            pending_accept: false,
            error: None,
            window_highlights: None,
            window_search: None,
        }
    }

    fn finish_timing(&mut self, outcome: crate::event_trace::Outcome) {
        if let Some(mut timing) = self.timing.take() {
            timing.finish(outcome, Instant::now());
        }
        self.staged_timing = None;
    }
    fn enter_timing(&self) -> Option<crate::event_trace::OwnerGuard> {
        self.timing
            .as_ref()
            .map(super::interaction_timing::PreviewEvent::enter)
    }
    fn stage_timing(&mut self, layout: super::window::FrameLayout) {
        self.staged_timing = None;
        let Some(timing) = &self.timing else {
            return;
        };
        if layout.frame != timing.owner.frame
            || layout.window != timing.owner.window
            || layout.rects.body.width == 0
            || layout.rects.body.height == 0
            || self.waiting()
        {
            return;
        }
        let Some(selected) = &self.selected else {
            return;
        };
        let selected_shown = match &self.placement {
            Placement::Auxiliary { shown, ready, .. } => {
                *ready
                    && shown.as_ref().is_some_and(|shown| {
                        !shown.buffer.geometry_pending() && shown.target.same(selected)
                    })
            }
            Placement::Window => {
                self.shows(selected)
                    || (self.shown.is_none()
                        && self.local_target.is_none()
                        && selected.key == self.origin_key)
            }
        };
        if selected_shown {
            self.staged_timing = Some(timing.generation);
        }
    }
    fn displayed_key(&self) -> Option<&BufferKey> {
        if let Some(shown) = self.auxiliary_shown() {
            return Some(&shown.target.key);
        }
        self.shown
            .as_ref()
            .map(|shown| &shown.target.key)
            .or(self.local_target.as_ref().map(|target| &target.key))
            .or_else(|| {
                self.selected
                    .as_ref()
                    .filter(|target| target.key == self.origin_key)
                    .map(|target| &target.key)
            })
    }
    fn reset_interaction(&mut self, nav: Option<&mut Navigation>) {
        let Some(interaction) = self.interaction.take() else {
            return;
        };
        match &mut self.placement {
            Placement::Window => {
                if let Some(nav) = nav {
                    nav.window_mut()
                        .restore_preview_checkpoint(&interaction.origin);
                }
            }
            Placement::Auxiliary {
                shown: Some(shown), ..
            } => {
                shown.invalidate_readiness();
                shown
                    .buffer
                    .view_mut()
                    .restore_preview_checkpoint(&interaction.origin);
            }
            Placement::Auxiliary { .. } => {}
        }
    }
    fn stage_paint(
        &mut self,
        witness: super::cell_map::Witness,
        layout: super::window::FrameLayout,
    ) {
        self.stage_timing(layout);
        self.pending_paint = self
            .displayed_key()
            .is_some()
            .then(|| (PaintStamp::of(&witness), layout));
    }
    pub(super) fn stage_window_paint(
        &mut self,
        nav: &Navigation,
        layout: super::window::FrameLayout,
    ) {
        self.pending_paint = None;
        self.staged_timing = None;
        if !nav.staging() && !nav.window().geometry_pending() {
            if let Some(witness) = nav.position_witness(layout) {
                self.stage_paint(witness, layout);
            }
        }
    }
    /// Pointer-only fixtures need no lifecycle completion clock.
    #[cfg(test)]
    pub(super) fn commit_paint(&mut self, serial: Option<u64>) {
        self.commit_paint_at(serial, None);
    }
    /// A failed/covered publication discards staged proof but keeps the request.
    pub(super) fn commit_paint_at(&mut self, serial: Option<u64>, at: Option<Instant>) {
        let generation = self.staged_timing.take();
        self.painted = self
            .pending_paint
            .take()
            .zip(serial)
            .map(|((stamp, layout), serial)| Painted {
                stamp,
                layout,
                serial,
            });
        if let (Some(at), Some(generation), Some(_)) = (at, generation, &self.painted) {
            if self
                .timing
                .as_ref()
                .is_some_and(|timing| timing.generation == generation)
            {
                if let Some(mut timing) = self.timing.take() {
                    timing.presented(serial.expect("painted preview has a serial"), at);
                }
            }
        }
    }
    /// Relative wheel movement may continue before another frame is painted;
    /// exact clicks require the complete same painted projection.
    pub(super) fn pointer(
        &mut self,
        nav: &mut Navigation,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<Option<FileMark>> {
        self.pointer_inner(Some(nav), None, command, row, column, serial)
    }
    fn pointer_inner(
        &mut self,
        nav: Option<&mut Navigation>,
        wheel_owner: Option<super::buffer_store::BufferId>,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<Option<FileMark>> {
        if !matches!(
            command,
            super::keymap::Command::PreviewScrollUp
                | super::keymap::Command::PreviewScrollDown
                | super::keymap::Command::PreviewOpenPoint
        ) {
            return Ok(None);
        }
        let Some(painted) = &self.painted else {
            return Ok(None);
        };

        if serial != Some(painted.serial)
            || column < painted.stamp.body.x
            || column
                >= painted
                    .stamp
                    .body
                    .x
                    .saturating_add(painted.stamp.body.width)
            || row < painted.stamp.body.y
            || row
                >= painted
                    .stamp
                    .body
                    .y
                    .saturating_add(painted.stamp.body.height)
        {
            return Ok(None);
        }
        let layout = painted.layout;
        let key = if self.interaction.is_none() {
            let Some(key) = self.displayed_key().cloned() else {
                return Ok(None);
            };
            Some(key)
        } else {
            None
        };
        let wheel = matches!(
            command,
            super::keymap::Command::PreviewScrollUp | super::keymap::Command::PreviewScrollDown
        );
        let buffer = if let Placement::Auxiliary { shown, .. } = &mut self.placement {
            let Some(current) = shown.take() else {
                return Ok(None);
            };
            // A document's staging job belongs to its owned provider, not
            // its view facade. Old painted geometry cannot authorize input
            // while that provider prepares the replacement allocation.
            if current.buffer.geometry_pending() {
                *shown = Some(current);
                return Ok(None);
            }
            let buffer = if wheel {
                wheel_owner.or_else(|| {
                    nav.as_ref().and_then(|nav| {
                        nav.displayed_identity
                            .as_ref()?
                            .runtime()
                            .map(|runtime| runtime.buffer)
                    })
                })
            } else {
                // Auxiliary paint uses its host's buffer identity. Prove the
                // exact displayed cell under that same witness, then admit
                // the transferred provider through normal navigation.
                Some(painted.stamp.buffer)
            };
            let Some(buffer) = buffer else {
                *shown = Some(current);
                return Ok(None);
            };
            *shown = Some(current);
            buffer
        } else {
            let Some(nav) = nav.as_deref() else {
                return Ok(None);
            };
            let Some(buffer) = nav
                .displayed_identity
                .as_ref()
                .and_then(|identity| identity.runtime())
                .map(|runtime| runtime.buffer)
            else {
                return Ok(None);
            };
            buffer
        };
        let view = match &mut self.placement {
            Placement::Window => nav.expect("window preview host").window_mut(),
            Placement::Auxiliary {
                shown: Some(shown), ..
            } => shown.buffer.view_mut(),
            Placement::Auxiliary { .. } => return Ok(None),
        };
        let witness = view.preview_witness(buffer, layout);

        if view.geometry_pending()
            || !painted.stamp.same_view(&witness)
            || (!wheel && painted.stamp != PaintStamp::of(&witness))
        {
            return Ok(None);
        }
        let interaction = self.interaction.get_or_insert_with(|| {
            Box::new(Interaction {
                origin: view.preview_checkpoint(key.as_ref().expect("first preview interaction")),
                key: key.expect("first preview interaction"),
                points: Default::default(),
            })
        });
        if wheel {
            view.scroll_preview(if command == super::keymap::Command::PreviewScrollUp {
                -1
            } else {
                1
            });
            if let Placement::Auxiliary { ready, shown, .. } = &mut self.placement {
                *ready = false;
                if let Some(shown) = shown {
                    shown.invalidate_readiness();
                    shown.since = shown.clock.now();
                }
            }
            return Ok(None);
        }
        interaction
            .points
            .click(view, &interaction.key, &witness, layout, row, column)
    }
    /// A click accepts the displayed provider even while another candidate loads.
    pub(super) fn accept_point(&mut self, nav: &mut Navigation, mark: &FileMark) {
        self.interaction = None;
        if let Some((key, buffer)) = self.accept(nav) {
            if nav.accept_picked(key, buffer) {
                nav.window_mut().land_on_mark(mark);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn options(&self) -> PreviewOptions {
        self.options
    }

    /// The picker panel below the window, with this picker's knobs.
    fn picker(&self) -> PickerRows {
        self.picker_for(self.selected.as_ref())
    }

    fn picker_for(&self, target: Option<&Target>) -> PickerRows {
        PickerRows {
            contents_only: true,
            rows: self.rows,
            current_line: self.options.current_line
                || target.is_some_and(|target| matches!(target.landing, Landing::Source(_))),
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
        self.pending.is_some()
            || self.validation.is_some()
            || self.worker.as_ref().is_some_and(LatestWorker::pending)
            || self.window_search.is_some()
    }

    /// Window-placement previews load independently of their picker's host.
    /// Explicit acceptance still owns the selected provider's completion.
    pub(super) fn interaction_waiting(&self) -> bool {
        self.pending_accept && self.waiting()
    }

    /// The search highlights of what the window shows, for the frame's
    /// window draw.
    pub(super) fn window_highlights(&self) -> Option<Arc<super::search_ui::SourceHighlights>> {
        self.window_highlights.clone()
    }

    /// Highlight `target`'s search in the buffer the window shows, which is
    /// now `target`'s. The previous highlights stay until these are ready.
    fn search_window(&mut self, target: &Target, nav: &Navigation) {
        self.window_search =
            displayed_resource(nav).and_then(|resource| prepare_search_in(target, resource));
        if self.window_search.is_none() {
            self.window_highlights = None;
        }
    }

    fn clear_window_search(&mut self) {
        self.window_search = None;
        self.window_highlights = None;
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
        self.source_layout = nav.source_layout;
        self.timing_owner = Some(nav.selected_window_ref());
        self.select_inner(target, Some(nav));
    }

    fn select_inner(&mut self, target: Target, mut nav: Option<&mut Navigation>) {
        self.error = None;
        if self.is_selected(&target) {
            return;
        }
        // A selection can consume its own completed neighbour. Other late
        // products wait for reconciliation and cannot mutate retention here.
        if self
            .prefetch
            .as_ref()
            .and_then(|work| work.loading_target.as_ref())
            .is_some_and(|loading| loading.same(&target))
        {
            self.poll_prefetch();
        }
        let returning = self
            .selected
            .as_ref()
            .is_some_and(|old| !old.same_buffer(&target));
        self.cancel_validation(nav.as_deref_mut());
        // Capture before entering the new root, including explicit unowned causes.
        let cause = crate::event_trace::DeferredOwner::current();
        self.finish_timing(crate::event_trace::Outcome::Coalesced);
        self.request_generation = self.request_generation.wrapping_add(1);
        self.timing = self.timing_owner.and_then(|owner| {
            super::interaction_timing::PreviewEvent::begin(owner, self.request_generation, cause)
        });
        if self.prefetch_enabled {
            if let Some(timing) = &mut self.timing {
                timing.set_prefetch_hit(false);
            }
        }
        let _timing = self.enter_timing();
        self.selected = Some(target.clone());
        if let Some(pending) = self.pending.take() {
            self.supersede(nav.as_deref_mut(), pending);
        }
        if returning {
            if matches!(self.placement, Placement::Window) {
                if self
                    .shown
                    .as_ref()
                    .is_some_and(|shown| shown.target.same_buffer(&target))
                {
                    self.show_origin(nav.as_deref_mut().expect("window preview host"));
                }
            } else if self
                .auxiliary_shown()
                .is_some_and(|shown| shown.target.same_buffer(&target))
            {
                if let Placement::Auxiliary { shown, ready, .. } = &mut self.placement {
                    let outgoing = shown.take().unwrap();
                    *ready = false;
                    self.put_away_candidate(None, outgoing);
                }
            }
        }
        if matches!(self.placement, Placement::Window) {
            let nav = nav.as_deref_mut().expect("window preview host");
            if target.key == self.origin_key {
                if let Landing::Mark(mark) = &target.landing {
                    self.stop_loading(Some(nav));
                    self.show_origin(nav);
                    if self.local_origin.is_none() {
                        self.local_origin = Some(nav.location());
                    }
                    nav.window_mut().set_picker(Some(PickerRows {
                        contents_only: false,
                        ..self.picker()
                    }));
                    let before = nav.window_mut().capture_mark_visibility();
                    let landed = nav.window_mut().preview_mark(mark);
                    if let Some(before) = before {
                        nav.window_mut()
                            .record_mark_visibility(before, &mut self.local_visibility);
                    }
                    if landed {
                        self.search_window(&target, nav);
                        self.local_target = Some(target);
                        return;
                    }
                }
            }
            self.restore_local(nav);
            if target.key == self.origin_key && !is_mark(&target) {
                self.show_window_buffer(nav);
                return;
            }
            if let Some(shown) = &self.shown {
                if shown.target.same_buffer(&target) {
                    self.reset_interaction(Some(nav));
                    let shown = self.shown.as_ref().expect("shown preview");
                    let landed = if is_mark(&target) {
                        match displayed_resource(nav) {
                            Some(resource) => land_retained(&target, &resource, nav.window_mut()),
                            None => Err("Preview snapshot is no longer available".to_owned()),
                        }
                    } else {
                        Ok(shown.target.landing == target.landing)
                    };
                    match landed {
                        Ok(true) => {
                            self.search_window(&target, nav);
                            self.shown.as_mut().unwrap().target = target;
                            self.stop_loading(Some(nav));
                            return;
                        }
                        Err(error) => {
                            self.fail_landing(error, Some(nav));
                            return;
                        }
                        Ok(false) => {}
                    }
                }
            }
        } else if self
            .auxiliary_shown()
            .is_some_and(|shown| shown.target.same(&target))
        {
            self.stop_loading(nav.as_deref_mut());
            return;
        }
        if self.auxiliary_shown().is_some_and(|shown| {
            shown.target.same_buffer(&target)
                && (shown.target.landing == target.landing || is_mark(&target))
        }) {
            self.reset_interaction(None);
            let landed = if let Placement::Auxiliary {
                shown: Some(shown),
                ready,
                ..
            } = &mut self.placement
            {
                let resource = shown.buffer.payload().resource_data();
                let landed = land_retained(&target, &resource, shown.buffer.view_mut());
                if matches!(landed, Ok(true)) {
                    shown.invalidate_readiness();
                    shown.search_job = prepare_search(&target, &shown.buffer);
                    shown.highlights = None;
                    shown.search_error = None;
                    shown.target = target.clone();
                    shown.since = shown.clock.now();
                    *ready = false;
                }
                landed
            } else {
                unreachable!("shown auxiliary preview")
            };
            match landed {
                Ok(true) => {
                    self.stop_loading(nav.as_deref_mut());
                    return;
                }
                Err(error) => {
                    self.fail_landing(error, nav.as_deref_mut());
                    return;
                }
                Ok(false) => {}
            }
        }
        if self
            .superseded
            .as_ref()
            .is_some_and(|old| old.target.same_buffer(&target))
        {
            let old = self.superseded.take().unwrap();
            self.put_away_candidate(nav.as_deref_mut(), old);
        }
        self.follow_run(nav.as_deref_mut());
        if let Some(index) = self
            .kept
            .iter()
            .position(|kept| kept.payload().target().same_buffer(&target))
        {
            let retained = RetainedPreview::take(self.kept.remove(index));
            self.admit_retained(target, retained, nav);
            return;
        }
        if let Some(nav) = nav.as_deref_mut() {
            if target.text.is_some() || target.preparation.is_some() {
                nav.buffers.take(&target.key);
            } else if target.landing == Landing::Start {
                // A buried buffer, or one another window shows, comes back
                // as it was left, through the guarded reuse every switch uses.
                if let Some(retained) = nav.reuse_retained(&target.key) {
                    self.admit_retained(
                        target.clone(),
                        RetainedPreview::Loaded(
                            target,
                            retained.buffer,
                            Kept::Buried(retained.content_validated_at),
                        ),
                        Some(nav),
                    );
                    return;
                }
            }
        }
        self.request_load(target, nav);
    }

    fn request_load(&mut self, target: Target, nav: Option<&mut Navigation>) {
        self.prefetch = None;
        let (width, height) = self.size(nav);
        let picker = self.picker();
        let wake_on_ready = self.options.wake_on_ready;
        let clock = self.clock.clone();
        #[cfg(test)]
        let gate = self.test_load_gate.clone();
        self.worker
            .get_or_insert_with(|| {
                #[cfg(test)]
                {
                    preview_worker(wake_on_ready, clock, gate)
                }
                #[cfg(not(test))]
                {
                    preview_worker(wake_on_ready, clock)
                }
            })
            .request(Request {
                target: target.clone(),
                width,
                height,
                picker,
            });
        self.requested = Some(target);
    }

    fn admit_retained(
        &mut self,
        target: Target,
        retained: RetainedPreview,
        nav: Option<&mut Navigation>,
    ) {
        self.cancel_worker();
        if retained.kept().checked_at().is_some_and(|at| {
            self.clock.now().saturating_duration_since(at) <= RETAINED_PREVIEW_AGE
        }) {
            self.finish_retained(target, retained, nav);
            return;
        }
        let resource = retained.buffer().payload().resource_data();
        let key = if target.preparation.is_some() {
            retained.buffer().payload().resource_key()
        } else {
            target.key.clone()
        };
        let generated = resource.authority.is_none()
            && (retained.buffer().payload().is_memory_only()
                || ((target.text.is_some() || target.preparation.is_some())
                    && resource.backing_path.is_none()));
        #[cfg(test)]
        let gate = self.test_validation_gate.clone();
        let clock = self.clock.clone();
        let job = crate::worker::WorkerJob::spawn_waking("Validate preview", move |permit| {
            #[cfg(test)]
            wait_test_gate(&gate, permit)?;
            Ok((generated
                || resource.retained_file_is_usable(&key.0, key.1.as_deref(), true, permit))
            .then(|| clock.now()))
        });
        self.validation = Some(Validation {
            target,
            retained,
            generation: self.request_generation,
            job,
        });
    }

    fn finish_retained(
        &mut self,
        target: Target,
        retained: RetainedPreview,
        mut nav: Option<&mut Navigation>,
    ) {
        if retained.target().same(&target) {
            if let RetainedPreview::Prepared(mut candidate, key) = retained {
                candidate.resume();
                if key.is_some() {
                    if let Some(timing) = &mut self.timing {
                        timing.set_prefetch_hit(true);
                    }
                }
                self.pending = Some(candidate);
                return;
            }
        }
        let (_, mut buffer, kept) = retained.into_parts();
        let resource = buffer.payload().resource_data();
        match land_retained(&target, &resource, buffer.view_mut()) {
            Ok(true) => self.set_pending(target, buffer, kept),
            Err(error) => {
                self.put_away(nav.as_deref_mut(), target, buffer, kept);
                self.fail_landing(error, nav);
            }
            Ok(false) => {
                self.put_away(nav.as_deref_mut(), target.clone(), buffer, kept);
                self.request_load(target, nav);
            }
        }
    }

    fn cancel_validation(&mut self, nav: Option<&mut Navigation>) {
        if let Some(validation) = self.validation.take() {
            self.put_away_retained(nav, validation.retained);
        }
    }

    fn fail_landing(&mut self, error: String, nav: Option<&mut Navigation>) {
        self.finish_timing(crate::event_trace::Outcome::Failed);
        self.stop_loading(nav);
        self.selected = None;
        self.pending_accept = false;
        self.error = Some(format!("Preview failed: {error}"));
    }

    fn auxiliary_shown(&self) -> Option<&Pending> {
        match &self.placement {
            Placement::Auxiliary { shown, .. } => shown.as_deref(),
            Placement::Window => None,
        }
    }

    fn auxiliary_ready(&self) -> bool {
        matches!(self.placement, Placement::Auxiliary { ready: true, .. })
    }

    fn size(&self, nav: Option<&mut Navigation>) -> (usize, usize) {
        match self.placement {
            Placement::Auxiliary { size, .. } => size,
            Placement::Window => nav.expect("window preview host").window_mut().fitted(),
        }
    }

    /// Stop every load and show the window's own buffer as it was, keeping
    /// room for the picker below it.
    fn show_window_buffer(&mut self, nav: &mut Navigation) {
        self.stop_loading(Some(nav));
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
        self.finish_timing(crate::event_trace::Outcome::Cancelled);
        self.error = None;
        self.selected = None;
        self.pending_accept = false;
        self.show_window_buffer(nav);
    }

    /// Take a loaded preview and ready the selection's candidate; publish it
    /// once its rows are styled. The frame owns terminal pacing. `Some(accept)`
    /// when the window changed, with `accept` when Enter waited for it.
    pub(super) fn poll(&mut self, nav: &mut Navigation) -> Option<bool> {
        self.poll_inner(Some(nav))
    }

    fn poll_inner(&mut self, mut nav: Option<&mut Navigation>) -> Option<bool> {
        let mut changed = self.poll_prefetch();
        let _timing = self.enter_timing();
        let mut failed = false;
        if let Some(result) = self
            .window_search
            .as_ref()
            .and_then(crate::worker::WorkerJob::poll)
        {
            self.window_search = None;
            match result {
                Ok(highlights) => self.window_highlights = Some(highlights),
                Err(error) => {
                    self.window_highlights = None;
                    if self
                        .selected
                        .as_ref()
                        .is_some_and(|target| self.shows(target))
                    {
                        self.finish_timing(crate::event_trace::Outcome::Failed);
                    }
                    self.error = Some(format!("Preview search failed: {error}"));
                }
            }
            changed = true;
        }
        if let Some(result) = self
            .validation
            .as_ref()
            .and_then(|validation| validation.job.poll())
        {
            let mut validation = self.validation.take().unwrap();
            let current = validation.generation == self.request_generation
                && self.is_selected(&validation.target);
            if !current {
                self.put_away_retained(nav.as_deref_mut(), validation.retained);
            } else if let Ok(Some(at)) = result {
                validation.retained.validate_at(at);
                self.finish_retained(validation.target, validation.retained, nav.as_deref_mut());
            } else {
                self.put_away_retained(nav.as_deref_mut(), validation.retained);
                self.request_load(validation.target, nav.as_deref_mut());
            }
        }

        let picker = self.picker();
        if let Placement::Auxiliary {
            shown: Some(shown),
            size,
            ready,
            ..
        } = &mut self.placement
        {
            let old_ready = *ready;
            if !old_ready {
                shown.invalidate_readiness();
            }
            let (next_ready, rows_changed) =
                ready_candidate(shown, *size, picker, self.frame_interval);
            *ready = next_ready;
            changed |= rows_changed || old_ready != *ready;
            if let Some(error) = shown.search_error.take() {
                self.error = Some(format!("Preview search failed: {error}"));
                failed = self
                    .selected
                    .as_ref()
                    .is_some_and(|target| shown.target.same(target));
                self.pending_accept = false;
                changed = true;
            }
        }
        if let Some(result) = self.worker.as_mut().and_then(LatestWorker::poll) {
            match result {
                Latest::Current(Ok(loaded)) => {
                    self.requested = None;
                    self.set_pending(
                        loaded.target,
                        loaded.buffer,
                        Kept::Loaded(Some(loaded.checked_at)),
                    );
                }
                Latest::Stale(loaded) => {
                    // Finished before its cancel landed: shown only if the
                    // selection moves again while it is ready.
                    let pending = self.pending_for(
                        loaded.target,
                        loaded.buffer,
                        Kept::Loaded(Some(loaded.checked_at)),
                    );
                    self.supersede(nav.as_deref_mut(), pending);
                }
                Latest::Current(Err(error)) => {
                    self.finish_timing(crate::event_trace::Outcome::Failed);
                    self.requested = None;
                    // Selecting it again tries again.
                    let failed = self.selected.take();
                    let what = failed.as_ref().map_or_else(
                        || "<unknown>".to_owned(),
                        |target| crate::paths::display_home_path(&target.key.0),
                    );
                    self.error = Some(format!("Preview failed: {error} ({what})"));
                    self.pending_accept = false;
                    changed = true;
                }
            }
        }
        if failed {
            self.finish_timing(crate::event_trace::Outcome::Failed);
        }
        let size = self.size(nav.as_deref_mut());
        let picker = self.picker();
        let Some(pending) = &mut self.pending else {
            return changed.then_some(false);
        };
        let (ready, _) = ready_candidate(pending, size, picker, self.frame_interval);
        if let Some(error) = pending.search_error.take() {
            self.error = Some(format!("Preview search failed: {error}"));
            if self
                .selected
                .as_ref()
                .is_some_and(|target| pending.target.same(target))
            {
                self.finish_timing(crate::event_trace::Outcome::Failed);
            }
        }
        if !ready {
            return changed.then_some(false);
        }
        let pending = self.pending.take().unwrap();
        // Nothing older is shown after the selection's own preview.
        if let Some(superseded) = self.superseded.take() {
            self.put_away_candidate(nav.as_deref_mut(), superseded);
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

    /// Lend the frame owner's interval to nested provider preparation. This
    /// does not impose a second timer on adoption or terminal publication.
    pub(super) fn set_frame_interval(&mut self, resolved: Duration) {
        self.frame_interval = resolved;
    }

    /// Adopt the superseded candidate if ready; called only when a new
    /// selection arrives. The frame still limits actual terminal publication.
    fn follow_run(&mut self, mut nav: Option<&mut Navigation>) {
        if !self.options.publish_superseded {
            return;
        }
        let size = self.size(nav.as_deref_mut());
        let picker = self.picker();
        let Some(superseded) = &mut self.superseded else {
            return;
        };
        let (ready, _) = ready_candidate(superseded, size, picker, self.frame_interval);
        if ready && superseded.buffer.view_mut().visible_rows_styled() {
            let superseded = self.superseded.take().unwrap();
            self.install(nav, superseded);
        } else if superseded
            .clock
            .now()
            .saturating_duration_since(superseded.since)
            >= STYLE_HOLD_LIMIT
        {
            let superseded = self.superseded.take().unwrap();
            self.put_away_candidate(nav, superseded);
        }
    }

    fn pending_for(
        &self,
        target: Target,
        buffer: impl IntoOwnedBuffer,
        kept: Kept,
    ) -> Box<Pending> {
        prepare_candidate(
            target,
            buffer,
            kept,
            self.picker(),
            self.source_layout,
            &self.clock,
        )
    }

    /// Ready `buffer` for the selection `target` off screen.
    fn set_pending(&mut self, target: Target, buffer: impl IntoOwnedBuffer, kept: Kept) {
        debug_assert!(self.pending.is_none(), "one candidate per selection");
        self.pending = Some(self.pending_for(target, buffer, kept));
    }

    /// Keep `pending`, whose selection the picker moved past, as the one
    /// superseded candidate.
    fn supersede(&mut self, nav: Option<&mut Navigation>, pending: Box<Pending>) {
        if let Some(older) = self.superseded.replace(pending) {
            self.put_away_candidate(nav, older);
        }
    }

    /// Where a buffer the preview moved past goes.
    fn put_away(
        &mut self,
        nav: Option<&mut Navigation>,
        target: Target,
        buffer: OwnedBuffer,
        kept: Kept,
    ) {
        self.put_away_retained(nav, RetainedPreview::Loaded(target, buffer, kept));
    }

    fn put_away_candidate(&mut self, nav: Option<&mut Navigation>, candidate: Box<Pending>) {
        self.put_away_retained(nav, RetainedPreview::Prepared(candidate, None));
    }

    fn make_room(&mut self, incoming: usize) {
        let reserved = self.prefetch.as_ref().map_or(0, Prefetch::reserved);
        let capacity = KEPT_LOADS.saturating_sub(reserved + incoming);
        drop(self.kept.drain(..self.kept.len().saturating_sub(capacity)));
    }

    fn put_away_retained(&mut self, nav: Option<&mut Navigation>, mut retained: RetainedPreview) {
        if !self.options.publish_superseded {
            retained.suspend();
        }
        match retained.kept() {
            Kept::Buried(_) => {
                let (target, buffer, kept) = retained.into_parts();
                nav.expect("buried preview host").buffers.bury_retained(
                    super::navigation::Buried::new(target.key, buffer, kept.checked_at()),
                );
            }
            Kept::Loaded(_) => {
                self.kept.retain(|old| {
                    if self.options.publish_superseded {
                        old.payload().target().key != retained.target().key
                    } else {
                        !old.payload().target().same_buffer(retained.target())
                    }
                });
                self.make_room(1);
                self.kept.push(retained.retain());
            }
        }
    }

    /// Show `pending` in the window. The window's own buffer moves to the
    /// origin the first time; a preview shown before is put away.
    fn install(&mut self, mut nav: Option<&mut Navigation>, pending: Box<Pending>) {
        self.reset_interaction(nav.as_deref_mut());
        self.painted = None;
        if let Placement::Auxiliary { shown, ready, .. } = &mut self.placement {
            *ready = true;
            let outgoing = shown.replace(pending);
            if let Some(outgoing) = outgoing {
                self.put_away_candidate(nav, outgoing);
            }
            return;
        }
        let nav = nav.expect("window preview host");
        self.window_search = None;
        self.window_highlights = pending.highlights;
        let provider = nav.admit_provider(pending.buffer);
        let (rest, parts) = PreviewedBuffer::split(pending.target.key.clone(), provider);
        let outgoing = nav.replace_display(parts);
        match self.shown.take() {
            None => self.origin = Some(outgoing),
            Some(shown) => match shown.rest.join(outgoing) {
                Ok((_, buffer)) => self.put_away(Some(nav), shown.target, buffer, shown.kept),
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
    }

    /// Restore the same-buffer preview's origin without changing its focus.
    fn restore_local(&mut self, nav: &mut Navigation) {
        if self.shown.is_none() {
            if let Some(origin) = self.local_origin.take() {
                let before = self
                    .local_visibility
                    .as_ref()
                    .and_then(|_| nav.window_mut().capture_mark_visibility());
                nav.window_mut().restore_on_mark(&origin);
                if let Some(before) = before {
                    nav.window_mut()
                        .record_mark_visibility(before, &mut self.local_visibility);
                }
                if let Some(undo) = self.local_visibility.take() {
                    nav.window_mut().undo_mark_visibility(undo);
                }
            }
        }
        if self.local_target.take().is_some() {
            self.clear_window_search();
        }
    }

    /// Put the window's own buffer back on screen; a preview there is put away.
    fn show_origin(&mut self, nav: &mut Navigation) {
        self.reset_interaction(Some(nav));
        self.painted = None;
        let Some(origin) = self.origin.take() else {
            return;
        };
        self.clear_window_search();
        let size = nav.window_mut().fitted();
        let outgoing = nav.replace_display(origin);
        if nav.window_mut().fitted() != size {
            nav.window_mut().fit(size.0, size.1);
        }
        if let Some(shown) = self.shown.take() {
            match shown.rest.join(outgoing) {
                Ok((_, buffer)) => self.put_away(Some(nav), shown.target, buffer, shown.kept),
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
    fn stop_loading(&mut self, mut nav: Option<&mut Navigation>) {
        self.prefetch = None;
        self.cancel_worker();
        self.cancel_validation(nav.as_deref_mut());
        for pending in [self.pending.take(), self.superseded.take()]
            .into_iter()
            .flatten()
        {
            self.put_away_candidate(nav.as_deref_mut(), pending);
        }
    }

    /// Close without keeping the preview: the window shows what it showed
    /// when the picker opened, and buried buffers go back to the list.
    pub(super) fn restore(&mut self, nav: &mut Navigation) {
        self.finish_timing(crate::event_trace::Outcome::Cancelled);
        self.stop_loading(Some(nav));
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
        self.finish_timing(crate::event_trace::Outcome::Cancelled);
        self.clear_window_search();
        self.reset_interaction(Some(nav));
        self.painted = None;
        self.stop_loading(Some(nav));
        if self.local_target.is_some() {
            self.local_visibility = None;
        }
        let same_buffer = self
            .selected
            .as_ref()
            .is_some_and(|target| target.key == self.origin_key);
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
                if same_buffer {
                    nav.record_opening_witness();
                }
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
        if matches!(shown.kept, Kept::Loaded(_)) {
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
        if self.interaction.is_none() {
            if let Some(Target {
                landing: Landing::Mark(mark),
                ..
            }) = visible_target
            {
                let before = self
                    .local_target
                    .as_ref()
                    .and_then(|_| nav.window_mut().capture_mark_visibility());
                nav.window_mut().land_on_mark(mark);
                if let Some(before) = before {
                    nav.window_mut()
                        .record_mark_visibility(before, &mut self.local_visibility);
                }
            }
        }
    }
}

fn is_mark(target: &Target) -> bool {
    matches!(target.landing, Landing::Mark(_) | Landing::Source(_))
}

#[cfg(test)]
pub(in crate::tui) fn profile_idle_pass(label: &str, mut pass: impl FnMut()) {
    for _ in 0..100 {
        pass();
    }
    for sample in 0..3 {
        let (_, small) = crate::directory::profile_harness::sample(|| {
            for _ in 0..10_000 {
                pass();
            }
        });
        let (_, large) = crate::directory::profile_harness::sample(|| {
            for _ in 0..20_000 {
                pass();
            }
        });
        println!("c905_idle_pass owner={label} sample={sample} instructions_per_pass={} allocations_per_pass={}",
            (large.instructions.unwrap() - small.instructions.unwrap()) as f64 / 10_000.0,
            large.allocations.saturating_sub(small.allocations) as f64 / 10_000.0);
    }
}

#[cfg(test)]
fn load_without_preparation(
    permit: &crate::worker::WorkerPermit,
    request: &Request,
) -> Result<super::navigation::Buffer, String> {
    let mut target = request.target.clone();
    target.preparation = None;
    load_preview(
        permit,
        &Request {
            target,
            width: request.width,
            height: request.height,
            picker: request.picker,
        },
    )
}

#[cfg(test)]
pub(super) fn gated_target_for_test(name: &str) -> (Target, Arc<std::sync::atomic::AtomicBool>) {
    struct Gate(Arc<std::sync::atomic::AtomicBool>);
    impl TargetPreparation for Gate {
        fn identity(&self) -> PreparationIdentity {
            PreparationIdentity {
                producer: crate::command_name::Name::core("gated-preview-test"),
                revision: 0,
                options: 0,
            }
        }
        fn prepare(
            &self,
            permit: &crate::worker::WorkerPermit,
            request: &Request,
        ) -> Result<super::navigation::Buffer, String> {
            while !self.0.load(std::sync::atomic::Ordering::Acquire) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
            load_without_preparation(permit, request)
        }
    }
    let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let target = Target {
        key: (format!("{name}.org").into(), None),
        landing: Landing::Start,
        text: Some(Arc::new(
            Projection::plain(format!("* {name}\nComplete preview\n").into()).into(),
        )),
        preparation: Some(Arc::new(Gate(gate.clone()))),
        search: None,
    };
    (target, gate)
}

#[cfg(test)]
mod auxiliary_tests {
    use super::*;
    use std::borrow::Cow;

    fn target(name: &str) -> Target {
        Target {
            key: (format!("{name}.org").into(), None),
            landing: Landing::Start,
            text: Some(Arc::new(
                Projection {
                    appearance: Vec::new(),
                    actions: Default::default(),
                    origins: None,
                    text: Cow::Owned(format!("* {name}\nPreview body\n")),
                    literals: Default::default(),
                }
                .into(),
            )),
            preparation: None,
            search: None,
        }
    }

    fn local_mark_fixture(width: usize) -> (Navigation, Target, Target, usize, usize) {
        let source = "* Home\nhome body\n* Hidden\n:PROPERTIES:\n:NOTE: hidden drawer\n:END:\n** Child\nsecret body\n* Other\nother body\n* Peer\npeer body\n";
        let path = std::path::Path::new("local-mark-visibility.org");
        let mut app = super::super::App::new(source, path, width, 30);
        let hidden = app
            .outline
            .iter()
            .find(|h| h.path == "Hidden")
            .unwrap()
            .offset;
        let peer = app
            .outline
            .iter()
            .find(|h| h.path == "Peer")
            .unwrap()
            .offset;
        let make_target = |line| Target {
            key: (path.to_owned(), None),
            landing: Landing::Mark(FileMark {
                target: super::super::mark_ring::ReturnTarget::Resource,
                path: path.to_owned(),
                revision: None,
                mark: app.mark_for_line(line, 0, 0).unwrap(),
            }),
            text: None,
            preparation: None,
            search: None,
        };
        let drawer = make_target(5);
        let other = make_target(10);
        app.folded.insert(hidden);
        app.reflow(width, 30);
        app.zoom_content().unwrap();
        (
            Navigation::new(app, None, false, path.to_owned()),
            drawer,
            other,
            hidden,
            peer,
        )
    }

    #[test]
    fn local_mark_preview_cancel_restores_folds_drawers_narrowing_and_viewport() {
        for width in [100, 54] {
            for switch in [false, true] {
                let (mut nav, drawer, other, _, _) = local_mark_fixture(width);
                let folded = nav.app.folded.clone();
                let narrowing = nav.app.narrowed_to;
                let origin = nav.app.current_mark().unwrap();
                let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
                preview.select(drawer, &mut nav);
                assert!(nav.app.show_drawers);
                assert!(nav.app.narrowed_to.is_none());
                assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
                if switch {
                    preview.select(other, &mut nav);
                    assert_eq!(nav.app.current_mark().unwrap().source_line, 10);
                }
                preview.restore(&mut nav);
                assert!(
                    nav.app.folded == folded,
                    "cancel restores only preview folds"
                );
                assert!(!nav.app.show_drawers);
                assert_eq!(nav.app.narrowed_to, narrowing);
                assert_eq!(
                    nav.app.current_mark().unwrap().source_line,
                    origin.source_line
                );
                assert_eq!(
                    nav.app.current_mark().unwrap().screen_offset,
                    origin.screen_offset
                );
                let (_, canonical, drawers, _) = nav.app.buffer.shared_state().search_snapshot();
                assert!(canonical == folded);
                assert!(!drawers);
            }
        }
    }

    #[test]
    fn local_mark_preview_cancel_preserves_peer_edits_including_conflicting_folds() {
        let (mut nav, drawer, _, hidden, peer_heading) = local_mark_fixture(100);
        let mut peer = nav.app.attached_view(100, 30, None);
        let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
        preview.select(drawer, &mut nav);
        peer.refresh_buffer_state();
        peer.folded.insert(peer_heading);
        let drawer_offset = peer.source.find(":PROPERTIES:").unwrap();
        peer.folded
            .set(drawer_offset, Some(crate::folds::Fold::Drawer));
        peer.folded.set(hidden, Some(crate::folds::Fold::Body));
        peer.reflow(100, 30);
        preview.restore(&mut nav);
        peer.refresh_buffer_state();
        assert_eq!(
            peer.folded.get(peer_heading),
            Some(crate::folds::Fold::Subtree)
        );
        assert_eq!(peer.folded.get(hidden), Some(crate::folds::Fold::Body));
        assert_eq!(
            peer.folded.get(drawer_offset),
            Some(crate::folds::Fold::Drawer)
        );
        assert!(!peer.show_drawers);
        assert!(nav.app.folded == peer.folded);
    }

    #[test]
    fn local_mark_preview_accept_keeps_reveal_and_departure_undoes_it() {
        use super::super::buffer::LandOnMark;
        for accept in [true, false] {
            let (mut nav, drawer, _, hidden, _) = local_mark_fixture(54);
            let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
            preview.select(drawer.clone(), &mut nav);
            if accept {
                assert!(preview.accept(&mut nav).is_none());
                assert!(
                    !nav.app.folded.contains(&hidden),
                    "acceptance keeps the reveal"
                );
                assert!(nav.app.show_drawers);
                assert!(nav.app.narrowed_to.is_none());
                let Landing::Mark(mark) = drawer.landing else {
                    unreachable!()
                };
                assert!(nav.app.land_on_mark(&mark));
                assert!(!nav.app.folded.contains(&hidden));
                assert!(nav.app.show_drawers);
                assert!(nav.app.narrowed_to.is_none());
                assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
            } else {
                preview.select(target("different-buffer"), &mut nav);
                // Undo happens at departure, before the other buffer publishes.
                assert!(nav.app.folded.contains(&hidden));
                assert!(!nav.app.show_drawers);
                assert!(nav.app.narrowed_to.is_some());
                preview.restore(&mut nav);
            }
        }
    }

    fn pointer_host() -> Navigation {
        let path = std::path::Path::new("preview-pointer-origin.org");
        Navigation::new(
            super::super::App::new("* Origin\n", path, 80, 20),
            None,
            false,
            path.to_owned(),
        )
    }

    #[test]
    fn changed_request_captures_its_own_preview_lifecycle_and_cause() {
        use crate::event_trace::{self as trace, Context, Origin, Record};
        if !crate::test_fixtures::run_isolated(
            "tui::preview::auxiliary_tests::changed_request_captures_its_own_preview_lifecycle_and_cause", |_| {}) {
            return;
        }
        let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
        let mut nav = pointer_host();
        let selected = target("lifecycle-selected");
        let initiating = Context::root(trace::new_event_id());
        let identity = trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "menu-next",
        };
        {
            let _context = trace::context_guard(initiating);
            let _command = trace::command_guard(Some(identity));
            let mut preview = Preview::new(
                PreviewOptions::FIND_FILE,
                (nav.location().path, nav.location().revision),
            );
            preview.select(selected.clone(), &mut nav);
            assert_eq!(
                preview.worker.as_ref().unwrap().requested_context(),
                Some(preview.timing.as_ref().unwrap().context)
            );
            preview.select(selected, &mut nav);
        }
        trace::flush();
        let mut records = Vec::new();
        while let Ok(batch) = reader.try_recv() {
            records.extend(batch.records[..batch.len].iter().flatten().copied());
        }
        let starts: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::EventStarted {
                    id,
                    origin: Origin::AsyncPreview,
                    ..
                } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(
            starts.len(),
            1,
            "changed request starts once; repeated selection does not"
        );
        assert_ne!(starts[0], initiating.event_id);
        assert!(records.iter().any(|record| matches!(record,
            Record::PreviewCause { id, initiating: cause, command: Some(command) }
            if *id == starts[0] && *cause == initiating && *command == identity)));
        assert!(
            records.iter().any(|record| matches!(record,
            Record::EventEnded { id, outcome: trace::Outcome::Cancelled, .. } if *id == starts[0]))
        );
    }

    #[test]
    fn preview_timing_requires_exact_paint_and_flush_and_preserves_missing_cause() {
        use crate::event_trace::{self as trace, Context, Origin, Record};
        if !crate::test_fixtures::run_isolated(
            "tui::preview::auxiliary_tests::preview_timing_requires_exact_paint_and_flush_and_preserves_missing_cause", |_| {}) { return; }
        let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
        let nav = pointer_host();
        let layout = nav.window().frame_layout();
        let host = super::super::window::WindowRef {
            frame: layout.frame,
            window: layout.window,
        };
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.set_timing_owner(host);
        let first = target("timed-first");
        let second = target("timed-second");
        let unrelated = Context::root(trace::new_event_id());
        let _unrelated = trace::context_guard(unrelated);
        let _command = trace::command_guard(Some(trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "unrelated-command",
        }));
        {
            let _missing_owner = trace::DeferredOwner::default().enter();
            preview.select_in(first.clone(), allocation);
        }
        let first_id = preview.engine.timing.as_ref().unwrap().context.event_id;
        preview.settle_for_test();
        // Worker readiness and serial-only pointer publication cannot finish timing.
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(Some(1));
        assert!(preview.engine.timing.is_some());
        preview.stage_allocated(owner, layout, allocation);
        preview.engine.commit_paint_at(None, Some(Instant::now()));
        assert!(preview.engine.timing.is_some());
        // A covered frame stages nothing, and a wrong host supplies no authority.
        preview
            .engine
            .commit_paint_at(Some(2), Some(Instant::now()));
        assert!(preview.engine.timing.is_some());
        let mut wrong = layout;
        wrong.window = super::super::window::WindowId::at(9);
        preview.stage_allocated(owner, wrong, allocation);
        preview
            .engine
            .commit_paint_at(Some(3), Some(Instant::now()));
        assert!(preview.engine.timing.is_some());
        let flushed_at = Instant::now();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            preview.stage_allocated(owner, layout, allocation);
            preview.engine.commit_paint_at(Some(4), Some(flushed_at));
        });
        assert_eq!(allocations, 0);
        assert!(preview.engine.timing.is_none());
        preview
            .engine
            .commit_paint_at(Some(4), Some(Instant::now()));
        // Old retained content and a cancelled/superseded stage cannot finish a new request.
        let (gated, gate) = gated_target_for_test("timed-gated");
        preview.select_in(gated, allocation);
        if let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut preview.engine.placement
        {
            shown.search_error = Some("old displayed search failed".to_owned());
        }
        preview.poll();
        assert!(
            preview.engine.timing.is_some(),
            "old provider failure cannot fail the new request"
        );
        preview.stage_allocated(owner, layout, allocation);
        preview
            .engine
            .commit_paint_at(Some(5), Some(Instant::now()));
        assert!(preview.engine.timing.is_some());
        preview.select_in(second, allocation);
        gate.store(true, std::sync::atomic::Ordering::Release);
        preview.settle_for_test();
        preview.stage_allocated(owner, layout, allocation);
        preview
            .engine
            .commit_paint_at(Some(6), Some(Instant::now()));
        preview.select_in(first, allocation); // Cached revisit still requires its own proof.
        assert!(preview.engine.timing.is_some());
        preview.settle_for_test();
        preview.stage_allocated(owner, layout, allocation);
        preview
            .engine
            .commit_paint_at(Some(7), Some(Instant::now()));
        assert!(preview.engine.timing.is_none());
        let mut missing = target("timing-failure");
        missing.key = (Default::default(), None);
        missing.text = None;
        preview.select_in(missing, allocation);
        let failed_id = preview.engine.timing.as_ref().unwrap().context.event_id;
        preview.settle_for_test();
        assert!(preview.error().is_some());
        assert!(preview.engine.timing.is_none());
        preview.select_in(target("timing-suspended"), allocation);
        preview.suspend();
        assert!(preview.engine.timing.is_none());
        preview.clear();
        drop(preview);
        // Window-placement landings share the same proof, even without a load.
        for (width, options) in [
            (100, PreviewOptions::MARKS),
            (54, PreviewOptions::MARKS),
            (100, PreviewOptions::XREF),
            (54, PreviewOptions::XREF),
        ] {
            let (mut nav, first, second, _, _) = local_mark_fixture(width);
            let mut local = Preview::new(options, first.key.clone());
            local.select(first, &mut nav);
            local.settle(&mut nav);
            assert!(local.worker.is_none(), "same-buffer landing uses no loader");
            assert!(local.timing.is_some());
            let layout = nav.window().frame_layout();
            local.stage_window_paint(&nav, layout);
            local.commit_paint_at(Some(8), Some(Instant::now()));
            assert!(local.timing.is_none());
            local.select(second, &mut nav);
            local.settle(&mut nav);
            local.commit_paint_at(Some(9), Some(Instant::now()));
            assert!(
                local.timing.is_some(),
                "old landing paint cannot complete a new mark"
            );
            local.stage_window_paint(&nav, layout);
            local.commit_paint_at(Some(10), Some(Instant::now()));
            assert!(local.timing.is_none());
        }
        trace::flush();
        let mut records = Vec::new();
        while let Ok(batch) = reader.try_recv() {
            records.extend(batch.records[..batch.len].iter().flatten().copied());
        }
        assert!(records.iter().any(|record| matches!(record,
            Record::EventEnded { id, outcome: trace::Outcome::Failed, .. } if *id == failed_id)));
        assert!(
            !records.iter().any(|record| matches!(record,
            Record::PreviewCause { id, .. } if *id == first_id)),
            "unowned request must not borrow ambient input"
        );
        assert!(records.iter().any(|record| matches!(record,
            Record::EventEnded { id, origin: Origin::AsyncPreview, outcome: trace::Outcome::Presented, ended, .. }
            if *id == first_id && *ended == flushed_at)));
        assert!(records.iter().any(|record| matches!(record,
            Record::ResultPublication { context, serial: 4, at, .. }
            if context.event_id == first_id && *at == flushed_at)));
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record,
            Record::EventEnded { id, .. } if *id == first_id))
                .count(),
            1
        );
        assert!(records.iter().any(|record| matches!(
            record,
            Record::EventEnded {
                origin: Origin::AsyncPreview,
                outcome: trace::Outcome::Coalesced,
                ..
            }
        )));
    }

    #[test]
    fn publication_requires_the_committed_current_selection_and_reports_real_changes() {
        let nav = pointer_host();
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let layout = nav.app.frame_layout();
        let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let first = target("publication-first");
        assert!(preview.select_in(first.clone(), allocation));
        assert!(!preview.select_in(first, allocation));
        assert!(!preview.committed_selection(Some(1)));
        preview.settle_for_test();
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(Some(1));
        assert!(preview.committed_selection(Some(1)));
        assert!(!preview.committed_selection(Some(2)));
        assert!(preview.select_in(target("publication-second"), allocation));
        assert!(
            !preview.committed_selection(Some(1)),
            "retained old preview is not the selected result"
        );
        preview.settle_for_test();
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(None);
        assert!(!preview.committed_selection(Some(2)));
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(Some(2));
        assert!(preview.committed_selection(Some(2)));
    }

    #[test]
    fn allocated_error_and_empty_body_revoke_provider_pointer_authority() {
        let mut nav = pointer_host();
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let layout = nav.app.frame_layout();
        let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select_in(long_target("inset-error"), allocation);
        preview.settle_for_test();
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(Some(1));
        assert_eq!(preview.painted_owner(), Some(owner));
        let mut missing = target("missing");
        missing.key.0 = "/missing-c475-error-preview.org".into();
        missing.text = None;
        preview.select_in(missing, allocation);
        preview.settle_for_test();
        assert!(preview.error().is_some());
        assert!(
            preview.frame_layout().is_some(),
            "old provider remains cached"
        );
        let mut canvas = super::super::canvas::Canvas::new(80, 20);
        preview
            .draw_allocated(&mut canvas, layout, allocation)
            .unwrap();
        let body = allocation.layout(layout).rects.body;
        assert!(canvas.row_text(body.y).contains("Preview failed"));
        preview.stage_allocated(owner, layout, allocation);
        preview.commit_paint(Some(2));
        assert!(preview.painted_owner().is_none());
        let point = preview.displayed_top_for_test();
        preview
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                body.y,
                body.x,
                Some(2),
            )
            .unwrap();
        assert_eq!(preview.displayed_top_for_test(), point);
        assert!(preview
            .pointer_mark(
                &mut nav,
                super::super::keymap::Command::PreviewOpenPoint,
                body.y,
                body.x,
                Some(2)
            )
            .unwrap()
            .is_none());
        preview.select_in(long_target("inset-error"), allocation);
        preview.settle_for_test();
        let empty = super::super::window::AuxiliaryAllocation::inset(super::super::canvas::Rect {
            width: 2,
            height: 4,
            ..layout.rects.body
        });
        preview.stage_allocated(owner, layout, empty);
        preview.commit_paint(Some(3));
        assert!(preview.painted_owner().is_none());
    }

    fn long_target(name: &str) -> Target {
        let mut target = target(name);
        let text = (0..80)
            .map(|row| format!("* line {row} α界 body\n"))
            .collect::<String>();
        target.text = Some(Arc::new(
            Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: Cow::Owned(text),
                literals: Default::default(),
                origins: None,
            }
            .into(),
        ));
        target
    }

    fn paint_auxiliary(
        preview: &mut AuxiliaryPreview,
        nav: &Navigation,
        serial: u64,
    ) -> super::super::window::FrameLayout {
        let layout = preview.frame_layout().unwrap();
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let mut canvas = super::super::canvas::Canvas::new(80, 20);
        preview.draw_in(&mut canvas, layout).unwrap();
        preview.stage_paint(owner, layout);
        preview.commit_paint(Some(serial));
        layout
    }

    #[test]
    fn auxiliary_wheel_requires_committed_geometry_and_keeps_provider_provisional() {
        let nav = pointer_host();
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
        preview.select(long_target("passive-scroll"), 80, 20);
        settle(&mut preview);
        let layout = preview.frame_layout().unwrap();
        let point = preview.displayed_top_for_test();
        preview.stage_paint(owner, layout);
        preview
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap();
        assert_eq!(
            preview.displayed_top_for_test(),
            point,
            "uncommitted drawing grants no wheel authority"
        );
        preview.commit_paint(Some(1));
        preview
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(2),
            )
            .unwrap();
        assert_eq!(
            preview.displayed_top_for_test(),
            point,
            "stale serial grants no wheel authority"
        );
        for _ in 0..4 {
            preview
                .scroll(
                    owner,
                    super::super::keymap::Command::PreviewScrollDown,
                    layout.rects.body.y,
                    layout.rects.body.x,
                    Some(1),
                )
                .unwrap();
        }
        assert!(preview.displayed_top_for_test() > point);
        assert!(
            preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .runtime()
                .is_none(),
            "relative scrolling does not register a passive provider"
        );
        assert!(
            preview.engine.interaction.is_some(),
            "shared checkpoint owns manual scroll"
        );
        settle(&mut preview);
        preview.resize(54, 14);
        let top = preview.displayed_top_for_test();
        preview
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap();
        assert_eq!(
            preview.displayed_top_for_test(),
            top,
            "old allocation cannot scroll a refitted provider"
        );
    }

    #[test]
    fn unrelated_rebound_command_does_not_admit_or_open_preview() {
        let mut nav = pointer_host();
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(long_target("rebound-preview"), 80, 20);
        settle(&mut preview);
        let layout = paint_auxiliary(&mut preview, &nav, 1);
        assert!(preview
            .pointer(
                &mut nav,
                super::super::keymap::Command::InputStart,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
                (80, 20)
            )
            .unwrap()
            .is_none());
        assert!(preview.engine.interaction.is_none());
        assert!(preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .runtime()
            .is_none());
    }

    #[test]
    fn unused_preview_presentation_bookkeeping_does_not_allocate() {
        let nav = pointer_host();
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(long_target("unused-pointer-preview"), 80, 20);
        settle(&mut preview);
        let layout = paint_auxiliary(&mut preview, &nav, 1);
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for serial in 2..34 {
                preview.stage_paint(owner, layout);
                preview.commit_paint(Some(serial));
                preview.poll();
            }
        });
        assert_eq!(allocations, 0);
        assert!(preview.engine.interaction.is_none());
    }

    #[test]
    fn auxiliary_wheel_resets_before_acceptance_and_cached_revisit() {
        use super::super::keymap::Command;
        let mut nav = pointer_host();
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let first = long_target("wheel-first");
        let second = long_target("wheel-second");
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        let layout = paint_auxiliary(&mut preview, &nav, 1);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .window_rows();
        for _ in 0..5 {
            assert!(preview
                .pointer(
                    &mut nav,
                    Command::PreviewScrollDown,
                    layout.rects.body.y,
                    layout.rects.body.x,
                    Some(1),
                    (80, 20)
                )
                .unwrap()
                .is_none());
        }
        let scrolled = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .window_rows();
        assert!(scrolled.top > original.top);
        settle(&mut preview);
        preview.select(second, 80, 20);
        settle(&mut preview);
        preview.select(first, 80, 20);
        settle(&mut preview);
        assert!(preview.engine.interaction.is_none());
        assert_eq!(
            preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .view()
                .window_rows()
                .top,
            original.top
        );
        let layout = paint_auxiliary(&mut preview, &nav, 2);
        preview
            .pointer(
                &mut nav,
                Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(2),
                (80, 20),
            )
            .unwrap();
        settle(&mut preview);
        let (_, buffer) = preview.accept(80, 20).unwrap();
        assert_eq!(buffer.view().window_rows().top, original.top);
    }

    #[test]
    fn ordinary_click_accepts_displayed_file_while_new_selection_is_pending() {
        use super::super::keymap::Command;
        let mut nav = pointer_host();
        let origin = (nav.current_path.clone(), None);
        let mut preview = Preview::new(PreviewOptions::FIND_FILE, origin);
        let first = long_target("click-displayed");
        preview.select(first.clone(), &mut nav);
        preview.settle(&mut nav);
        let layout = nav.app.frame_layout();
        preview.stage_window_paint(&nav, layout);
        preview.commit_paint(Some(1));
        preview.select(long_target("click-new-selection"), &mut nav);
        let mark = preview
            .pointer(
                &mut nav,
                Command::PreviewOpenPoint,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap()
            .unwrap();
        assert_eq!(mark.path, first.key.0);
        preview.accept_point(&mut nav, &mark);
        assert_eq!(nav.current_path, first.key.0);
        assert!(preview.interaction.is_none());
        assert!(!preview.waiting());
    }

    #[test]
    fn ordinary_wheel_cancel_restores_invoking_window() {
        use super::super::keymap::Command;
        let mut nav = pointer_host();
        let origin = nav.current_path.clone();
        let before = nav.location();
        let mut preview = Preview::new(PreviewOptions::FIND_FILE, (origin.clone(), None));
        preview.select(long_target("cancel-wheel"), &mut nav);
        preview.settle(&mut nav);
        let layout = nav.app.frame_layout();
        preview.stage_window_paint(&nav, layout);
        preview.commit_paint(Some(1));
        preview
            .pointer(
                &mut nav,
                Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap();
        preview.restore(&mut nav);
        assert_eq!(nav.current_path, origin);
        assert_eq!(nav.location(), before);
        assert!(preview.interaction.is_none());
    }

    #[test]
    fn ordinary_keyboard_acceptance_restores_original_mark_landing() {
        use super::super::keymap::Command;
        let mut nav = pointer_host();
        let mut preview = Preview::new(PreviewOptions::FIND_FILE, (nav.current_path.clone(), None));
        let mut selected = long_target("keyboard-original-landing");
        selected.landing = Landing::Mark(FileMark::source(
            &selected.key.0,
            None,
            super::super::SourceMark {
                exact: None,
                line: 8,
                column: 1,
                screen_offset: 0,
            },
        ));
        preview.select(selected.clone(), &mut nav);
        preview.settle(&mut nav);
        let before = nav.window_mut().preview_location(&selected.key);
        let layout = nav.app.frame_layout();
        preview.stage_window_paint(&nav, layout);
        preview.commit_paint(Some(1));
        for _ in 0..12 {
            preview
                .pointer(
                    &mut nav,
                    Command::PreviewScrollDown,
                    layout.rects.body.y,
                    layout.rects.body.x,
                    Some(1),
                )
                .unwrap();
        }
        let (key, buffer) = preview.accept(&mut nav).unwrap();
        nav.accept_picked(key, buffer);
        assert_eq!(nav.window_mut().preview_location(&selected.key), before);
    }

    fn fitted(preview: &mut AuxiliaryPreview) -> (usize, usize) {
        match &mut preview.engine.placement {
            Placement::Auxiliary {
                shown: Some(shown), ..
            } => shown.buffer.view_mut().fitted(),
            _ => panic!("no auxiliary preview"),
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
    fn source_preview_receives_session_defaults_before_first_publication() {
        use super::super::line_wrap::{Defaults, Style};
        let scratch = crate::test_fixtures::FixtureDir::new(&[(
            "wide.rs",
            b"fn source_preview() { let answer = 42; }\n",
        )]);
        let selected = Target {
            key: (scratch.path().join("wide.rs"), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        };
        for style in [Style::Off, Style::Character, Style::Indented] {
            let defaults = Defaults { style };
            let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
            preview.set_source_layout(defaults);
            preview.select(selected.clone(), 30, 10);
            settle(&mut preview);
            assert!(preview.ready_for(&selected));
            let super::super::navigation::Buffer::Source(view) =
                preview.engine.auxiliary_shown().unwrap().buffer.payload()
            else {
                panic!("source fixture");
            };
            assert_eq!(view.buffer.line_wrap.style(), style);
            assert_eq!(view.buffer.line_wrap.local(), None);
        }
    }

    #[test]
    fn suspended_source_preview_resumes_same_snapshot_and_syntax_without_rereading() {
        use crate::mode::runtime::RequestUpdate;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let scratch = crate::test_fixtures::FixtureDir::new(&[(
            "resume.rs",
            b"fn colored_preview() { let answer = 42; }\n",
        )]);
        for prepared in [false, true] {
            let path = scratch
                .path()
                .join(if prepared { "prepared.rs" } else { "resume.rs" });
            std::fs::write(&path, "fn colored_preview() { let answer = 42; }\n").unwrap();
            let loads = Arc::new(AtomicUsize::new(0));
            let selected = Target {
                key: (path.clone(), None),
                landing: Landing::Start,
                text: None,
                preparation: prepared.then(|| {
                    Arc::new(PreparedFixture {
                        identity: PreparationIdentity {
                            producer: crate::command_name::Name::core("resume-source-fixture"),
                            revision: 1,
                            options: 0,
                        },
                        loads: loads.clone(),
                    }) as Arc<dyn TargetPreparation>
                }),
                search: None,
            };
            let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
            let clock = preview.engine.inject_clock();
            preview.select(selected.clone(), 80, 20);
            settle(&mut preview);
            let original = preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .payload()
                .resource_data();
            let runtime = preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .view()
                .preview_runtime()
                .clone();
            let super::super::navigation::Buffer::Source(view) =
                preview.engine.auxiliary_shown().unwrap().buffer.payload()
            else {
                panic!("source fixture");
            };
            assert!(view.first_viewport_ready());
            assert!(view.first_viewport_has_syntax_color());
            assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
            preview.suspend();
            assert_eq!(runtime.request_update(), RequestUpdate::Inactive);
            let super::super::navigation::Buffer::Source(view) =
                preview.engine.auxiliary_shown().unwrap().buffer.payload()
            else {
                panic!("source fixture");
            };
            assert!(
                !view.first_viewport_has_syntax_color(),
                "hidden syntax rows are released"
            );
            assert!(
                !view.first_viewport_ready(),
                "hidden demand cannot retain styled rows"
            );
            assert!(preview.engine.worker.is_none());
            assert!(!preview.ready_for(&selected));
            std::fs::remove_file(&path).unwrap();
            preview.select(selected.clone(), 80, 20);
            assert!(
                preview.engine.requested.is_none(),
                "resume uses the retained provider"
            );
            settle(&mut preview);
            assert!(preview.ready_for(&selected));
            assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
            let shown = preview.engine.auxiliary_shown().unwrap();
            assert!(Arc::ptr_eq(
                &original,
                &shown.buffer.payload().resource_data()
            ));
            let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
                panic!("source fixture");
            };
            assert!(view.first_viewport_ready());
            assert!(
                view.first_viewport_has_syntax_color(),
                "resumed first frame has syntax"
            );
            let syntax_gate = view.gate_syntax_publication_for_test();
            let away = target("source-resume-away");
            preview.select(away.clone(), 80, 20);
            settle(&mut preview);
            assert_eq!(runtime.request_update(), RequestUpdate::Inactive);
            let retained = preview
                .engine
                .kept
                .iter_mut()
                .find(|old| old.payload().target().same(&selected))
                .unwrap();
            let RetainedPreview::Prepared(candidate, _) = &mut **retained.payload_mut() else {
                panic!("retained source candidate");
            };
            candidate.since = candidate.clock.now() - STYLE_HOLD_LIMIT - Duration::from_secs(1);
            let super::super::navigation::Buffer::Source(view) = candidate.buffer.payload() else {
                panic!("source fixture");
            };
            assert!(!view.first_viewport_ready());
            assert!(!view.first_viewport_has_syntax_color());
            preview.select(selected.clone(), 80, 20);
            assert_ne!(
                runtime.request_update(),
                RequestUpdate::Inactive,
                "the retained A/B/A provider must reactivate before readiness"
            );
            assert!(preview.engine.requested.is_none());
            let renewed = preview.engine.pending.as_ref().unwrap().since;
            assert_eq!(renewed, *clock.lock().unwrap());
            *clock.lock().unwrap() += Duration::from_millis(100);
            for _ in 0..3 {
                preview.poll();
                assert!(!preview.ready_for(&selected));
                assert!(preview.displayed_target().unwrap().same(&away));
                assert_eq!(preview.engine.pending.as_ref().unwrap().since, renewed);
            }
            drop(syntax_gate);
            settle(&mut preview);
            assert!(preview.ready_for(&selected));
            assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
            let shown = preview.engine.auxiliary_shown().unwrap();
            assert!(Arc::ptr_eq(
                &original,
                &shown.buffer.payload().resource_data()
            ));
            let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
                panic!("source fixture");
            };
            assert!(view.first_viewport_ready());
            assert!(
                view.first_viewport_has_syntax_color(),
                "retained A/B/A first frame has syntax"
            );
            assert_eq!(loads.load(Ordering::Relaxed), usize::from(prepared));
        }
    }

    #[test]
    fn suspended_preview_revokes_and_restores_mode_provider_lifecycle() {
        use std::sync::atomic::Ordering;
        let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
        let selected = target("mode-provider-resume");
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        let runtime = crate::mode::runtime::test_provider::MODE.create_runtime(&selected.key.0);
        let fixture = crate::mode::runtime::test_provider::fixture(&selected.key.0);
        let Placement::Auxiliary {
            shown: Some(shown), ..
        } = &mut preview.engine.placement
        else {
            panic!("shown auxiliary");
        };
        let super::super::navigation::Buffer::Document(document) = shown.buffer.payload_mut()
        else {
            panic!("document fixture");
        };
        runtime.initialize(document.app.buffer.prepared_document().resource());
        document.app.buffer.replace_runtime_for_test(runtime);
        preview.suspend();
        preview.suspend();
        assert_eq!(fixture.suspended.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.resumed.load(Ordering::Relaxed), 0);
        assert!(!fixture.dropped.load(Ordering::Acquire));
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
        preview.select(target("mode-provider-away"), 80, 20);
        settle(&mut preview);
        assert_eq!(fixture.suspended.load(Ordering::Relaxed), 2);
        assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
        assert!(!fixture.dropped.load(Ordering::Acquire));
        preview.select(selected.clone(), 80, 20);
        assert_eq!(
            fixture.resumed.load(Ordering::Relaxed),
            2,
            "A/B/A must reactivate the retained provider before restoring it"
        );
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        preview.select(selected, 80, 20);
        settle(&mut preview);
        assert_eq!(fixture.resumed.load(Ordering::Relaxed), 2);
        assert!(!fixture.dropped.load(Ordering::Acquire));
    }

    #[test]
    fn passive_companion_rejects_ready_superseded_publication_while_picker_follows() {
        for (options, follows) in [
            (PreviewOptions::LINK_COMPANION, false),
            (PreviewOptions::FIND_FILE, true),
        ] {
            let mut preview = AuxiliaryPreview::new(options);
            let old = target("superseded-ready");
            let current = target("current-intent");
            preview.select(old.clone(), 80, 20);
            settle(&mut preview);
            let Placement::Auxiliary { shown, ready, .. } = &mut preview.engine.placement else {
                panic!("auxiliary placement");
            };
            let superseded = shown.take().unwrap();
            *ready = false;
            preview.engine.superseded = Some(superseded);
            preview.engine.selected = Some(current);
            preview.engine.follow_run(None);
            assert_eq!(preview.engine.auxiliary_shown().is_some(), follows);
            assert_eq!(preview.engine.superseded.is_none(), follows);
            if follows {
                assert!(preview.displayed_target().unwrap().same(&old));
            }
        }
    }

    #[test]
    fn a_finished_old_selection_cannot_publish_or_be_accepted() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let old = target("old-selection");
        let current = target("current-selection");
        preview.select(old.clone(), 80, 20);
        preview.engine.worker.as_ref().unwrap().wait_finished();
        preview.select(current.clone(), 80, 20);
        assert!(preview.accept(80, 20).is_none());
        settle(&mut preview);
        assert!(!preview.ready_for(&old));
        assert!(preview.ready_for(&current));
        let (key, _provider) = preview.accept(80, 20).unwrap();
        assert_eq!(key, current.key);
        assert!(preview.engine.selected.is_none());
        assert!(preview.engine.auxiliary_shown().is_none());
        assert!(preview.engine.worker.is_none());
    }

    #[test]
    fn resize_invalidates_ready_and_inflight_geometry() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("resized-preview");
        preview.select(selected.clone(), 80, 20);
        preview.engine.worker.as_ref().unwrap().wait_finished();
        preview.resize(32, 10);
        assert!(preview.accept(32, 10).is_none());
        settle(&mut preview);
        assert_eq!(fitted(&mut preview), (32, 11));
        preview.resize(100, 24);
        assert!(!preview.ready_for(&selected));
        assert!(preview.frame_layout().is_some());
        settle(&mut preview);
        assert_eq!(fitted(&mut preview), (100, 25));
    }

    #[test]
    fn cancelling_releases_ready_and_completed_worker_candidates() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("cancelled-preview");
        preview.select(selected.clone(), 80, 20);
        preview.engine.worker.as_ref().unwrap().wait_finished();
        preview.clear();
        assert!(!preview.poll());
        assert!(!preview.waiting());
        assert!(preview.engine.worker.is_none());
        assert!(preview.accept(80, 20).is_none());
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        preview.clear();
        assert!(preview.frame_layout().is_none());
        assert!(preview.accept(80, 20).is_none());
    }

    #[test]
    fn prefetch_uses_shared_admission_and_preserves_prepared_rows() {
        use crate::event_trace::{self as trace, Origin, Record};
        if !crate::test_fixtures::run_isolated(
            "tui::preview::auxiliary_tests::prefetch_uses_shared_admission_and_preserves_prepared_rows", |_| {}) { return; }
        let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
        let nav = pointer_host();
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.set_timing_owner(nav.selected_window_ref());
        preview.clock_for_test();
        preview.select(target("prefetch-origin"), 80, 20);
        settle(&mut preview);
        assert!(!preview.engine.picker().current_line);
        let file =
            crate::test_fixtures::FixtureDir::new(&[("neighbour.py", b"def neighbour(): pass\n")]);
        let path = file.path().join("neighbour.py");
        let resource =
            crate::loading::read_file_snapshot(&path, &crate::worker::WorkerPermit::for_test())
                .unwrap();
        let mut neighbour = target("prefetch-next");
        neighbour.key = (path, None);
        neighbour.text = None;
        neighbour.landing = Landing::Source(SourceHint {
            stamp: resource.file_stamp.clone().unwrap(),
            byte: 0,
        });
        preview.prefetch_after_present([None, Some(neighbour.clone())]);
        preview.settle_prefetch_for_test();
        assert_eq!(preview.engine.kept.len(), 1);
        let preparation_entries = match &**preview.engine.kept[0].payload() {
            RetainedPreview::Prepared(candidate, _) => {
                assert!(candidate.configured.unwrap().picker.current_line);
                assert!(
                    candidate.configured.unwrap().picker
                        == preview.engine.picker_for(Some(&neighbour))
                );
                candidate.readiness_entries
            }
            _ => panic!("a speculative result keeps its prepared candidate"),
        };
        let load = preview.gate_requests_for_test();
        let validation = preview.gate_validation_for_test();
        preview.select(neighbour.clone(), 80, 20);
        preview.poll();
        assert!(preview.ready_for(&neighbour));
        assert!(!preview.foreground_pending_for_test());
        assert!(!load.1.load(std::sync::atomic::Ordering::Acquire));
        assert!(!validation.1.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            preview.engine.auxiliary_shown().unwrap().readiness_entries,
            preparation_entries
        );
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let layout = paint_auxiliary(&mut preview, &nav, 1);
        preview.stage_paint(owner, layout);
        preview
            .engine
            .commit_paint_at(Some(1), Some(Instant::now()));
        preview.prefetch_after_present([None, None]);
        preview.select(target("prefetch-miss"), 80, 20);
        load.0.store(true, std::sync::atomic::Ordering::Release);
        settle(&mut preview);
        let layout = paint_auxiliary(&mut preview, &nav, 2);
        preview.stage_paint(owner, layout);
        preview
            .engine
            .commit_paint_at(Some(2), Some(Instant::now()));
        trace::flush();
        let mut records = Vec::new();
        while let Ok(batch) = reader.try_recv() {
            records.extend(batch.records[..batch.len].iter().flatten().copied());
        }
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(
                    record,
                    Record::EventStarted {
                        origin: Origin::AsyncPreview,
                        ..
                    }
                ))
                .count(),
            3,
            "only the three selections create samples; idle work creates none"
        );
        let hits: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Attribute {
                    key: "ov.preview.prefetch_hit",
                    value: trace::AttributeValue::Bool(hit),
                    ..
                } => Some(*hit),
                _ => None,
            })
            .collect();
        assert_eq!(hits, [true, false]);
    }

    #[test]
    fn speculative_slots_share_eviction_and_idle_attempts_are_finite() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        for index in 0..6 {
            preview.select(target(&format!("kept-{index}")), 80, 20);
            settle(&mut preview);
        }
        assert_eq!(preview.engine.kept.len(), KEPT_LOADS);
        let neighbours = [Some(target("left")), Some(target("right"))];
        preview.prefetch_after_present(neighbours);
        assert_eq!(
            preview.engine.kept.len() + preview.engine.prefetch.as_ref().unwrap().reserved(),
            KEPT_LOADS
        );
        preview.settle_prefetch_for_test();
        preview.prefetch_after_present([None, None]);
        preview.settle_prefetch_for_test();
        assert!(preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("left"))));
        assert!(preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("right"))));
        assert!(!preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("kept-0"))));
        assert_eq!(preview.engine.kept.len(), KEPT_LOADS);
        assert!(preview
            .engine
            .prefetch
            .as_ref()
            .unwrap()
            .remaining
            .iter()
            .all(Option::is_none));
        let collections = preview.engine.prefetch_collections;
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                preview.set_prefetch_generation([0; 3]);
                assert!(!preview.needs_prefetch());
                preview.prefetch_after_present([None, None]);
                assert!(!preview.poll());
            }
        });
        assert_eq!(allocations, 0);
        assert!(!preview.prefetch_pending());
        assert_eq!(
            preview.engine.prefetch_collections, collections,
            "exhausted idle work does not re-enter collection"
        );
    }

    #[test]
    fn revoked_speculation_cannot_adopt_or_evict_current_providers() {
        use std::sync::atomic::Ordering;
        for invalidation in [
            "revision",
            "query",
            "folds",
            "resize",
            "faces",
            "owner",
            "selection",
        ] {
            let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
            preview.select(target("current"), 80, 20);
            settle(&mut preview);
            let neighbour = target("obsolete");
            preview.prefetch_after_present([None, Some(neighbour)]);
            preview
                .engine
                .prefetch
                .as_mut()
                .unwrap()
                .job
                .as_mut()
                .unwrap()
                .wait_ready();
            match invalidation {
                "revision" | "query" | "folds" => {
                    let index = match invalidation {
                        "revision" => 0,
                        "query" => 1,
                        _ => 2,
                    };
                    let mut generation = [0; 3];
                    generation[index] = 1;
                    preview.set_prefetch_generation(generation);
                }
                "resize" => preview.resize(54, 20),
                // Change the captured face generation, without mutating the
                // process-wide face table used by parallel tests.
                "faces" => preview.engine.prefetch.as_mut().unwrap().key.ready.theme = u64::MAX,
                "owner" => {
                    let nav = pointer_host();
                    preview.set_timing_owner(nav.selected_window_ref());
                }
                "selection" => preview.select(target("different"), 80, 20),
                _ => unreachable!(),
            }
            // The adapter reconciles on the next presentation, even when
            // foreground loading already dropped the speculative job.
            preview.engine.reconcile_prefetch();
            preview.poll();
            assert!(preview.engine.prefetch.is_none(), "{invalidation}");
            assert!(
                !preview
                    .engine
                    .kept
                    .iter()
                    .any(|old| old.payload().target().same(&target("obsolete"))),
                "{invalidation}"
            );
        }
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(target("cancel-origin"), 80, 20);
        settle(&mut preview);
        let gate = new_test_gate();
        preview.engine.test_prefetch_gate = Some(gate.clone());
        let next = target("foreground");
        preview.prefetch_after_present([None, Some(next.clone())]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.1.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let collections = preview.engine.prefetch_collections;
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!preview.poll());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            preview.engine.prefetch_collections, collections,
            "unrelated turns cannot enter an unready speculative job"
        );
        preview.select(next.clone(), 80, 20);
        assert!(
            preview.engine.prefetch.is_none(),
            "foreground load retires the gated job without joining"
        );
        settle(&mut preview);
        assert!(preview.ready_for(&next));
        gate.0.store(true, Ordering::Release);
        preview.poll();
        assert!(!preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&next)));
    }

    #[test]
    fn changed_kept_preview_reloads_from_disk() {
        let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
        let mut first = target("file");
        first.key = (scratch.path().join("a.org"), None);
        first.text = None;
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let clock = preview.engine.inject_clock();
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        preview.select(target("away"), 80, 20);
        settle(&mut preview);
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        assert!(Arc::ptr_eq(
            &original,
            &preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .payload()
                .resource_data()
        ));
        let loaded_at = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .kept
            .checked_at()
            .unwrap();
        preview.select(target("away"), 80, 20);
        settle(&mut preview);
        std::fs::write(&first.key.0, "* A\nchanged body\n").unwrap();
        *clock.lock().unwrap() = loaded_at + RETAINED_PREVIEW_AGE;
        preview.select(first.clone(), 80, 20);
        assert!(
            preview.engine.validation.is_none(),
            "the inclusive five-second boundary is young"
        );
        assert!(preview.engine.requested.is_none());
        settle(&mut preview);
        let shown = preview.engine.auxiliary_shown().unwrap();
        assert_eq!(shown.kept.checked_at(), Some(loaded_at));
        assert!(shown
            .buffer
            .payload()
            .resource_data()
            .text()
            .unwrap()
            .contains("original"));
        preview.select(target("away"), 80, 20);
        settle(&mut preview);
        *clock.lock().unwrap() += Duration::from_nanos(1);
        let gate = preview.engine.gate_requests_for_test();
        preview.select(first.clone(), 80, 20);
        assert!(
            preview.engine.validation.is_some(),
            "reuse did not extend the window"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.1.load(std::sync::atomic::Ordering::Acquire) {
            preview.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!preview.ready_for(&first));
        gate.0.store(true, std::sync::atomic::Ordering::Release);
        settle(&mut preview);
        let resource = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        assert!(resource.text().unwrap().contains("changed body"));
        assert!(
            preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .kept
                .checked_at()
                .unwrap()
                > loaded_at
        );
    }

    #[test]
    fn cancelled_validation_cannot_publish_old_selection() {
        use std::sync::atomic::Ordering;
        let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
        let mut first = target("file");
        first.key = (scratch.path().join("a.org"), None);
        first.text = None;
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let clock = preview.engine.inject_clock();
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        preview.select(target("away"), 80, 20);
        settle(&mut preview);
        let gate = preview.gate_validation_for_test();
        *clock.lock().unwrap() += Duration::from_secs(6);
        preview.select(first.clone(), 80, 20);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.1.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!preview.ready_for(&first));
        let next = target("next");
        preview.select(next.clone(), 80, 20);
        gate.0.store(true, Ordering::Release);
        settle(&mut preview);
        assert!(preview.ready_for(&next));
        assert!(!preview.ready_for(&first));
    }

    fn buried_fixture(target: &Target) -> OwnedBuffer {
        let request = Request {
            target: target.clone(),
            width: 80,
            height: 20,
            picker: PickerRows {
                rows: 0,
                contents_only: false,
                current_line: true,
            },
        };
        load_request(
            &crate::worker::WorkerPermit::for_test(),
            request,
            &PreviewClock::default(),
        )
        .unwrap()
        .buffer
    }

    #[test]
    fn buried_generated_preview_keeps_its_session_provider() {
        let mut generated = target("generated");
        generated.key = (crate::mode::LOG_PATH.into(), None);
        let mut nav = pointer_host();
        let buffer = buried_fixture(&generated);
        assert!(buffer.payload().is_memory_only());
        let original = buffer.payload().resource_data();
        nav.buffers.bury(generated.key.clone(), buffer);
        generated.text = None;
        let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
        preview.select(generated, &mut nav);
        preview.settle(&mut nav);
        assert!(Arc::ptr_eq(&original, &displayed_resource(&nav).unwrap()));
    }

    #[test]
    fn changed_buried_preview_reloads_from_disk() {
        let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
        let mut first = target("file");
        first.key = (scratch.path().join("a.org"), None);
        first.text = None;
        let mut nav = pointer_host();
        let buffer = buried_fixture(&first);
        nav.buffers.bury(first.key.clone(), buffer);
        let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
        let clock = preview.inject_clock();
        preview.select(first.clone(), &mut nav);
        assert!(
            preview.validation.is_some(),
            "unknown-age buried content validates first"
        );
        preview.settle(&mut nav);
        let validated_at = preview.shown.as_ref().unwrap().kept.checked_at().unwrap();
        let original = displayed_resource(&nav).unwrap();
        preview.select(target("away"), &mut nav);
        preview.settle(&mut nav);
        *clock.lock().unwrap() = validated_at + RETAINED_PREVIEW_AGE;
        let validation_gate = new_test_gate();
        preview.test_validation_gate = Some(validation_gate.clone());
        preview.select(first.clone(), &mut nav);
        assert!(
            preview.validation.is_none(),
            "a returned provider keeps its validation age"
        );
        assert!(preview.requested.is_none());
        preview.settle(&mut nav);
        assert_eq!(
            preview.shown.as_ref().unwrap().kept.checked_at(),
            Some(validated_at)
        );
        assert!(!validation_gate.1.load(std::sync::atomic::Ordering::Acquire));
        validation_gate
            .0
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(Arc::ptr_eq(&original, &displayed_resource(&nav).unwrap()));
        preview.select(target("away"), &mut nav);
        preview.settle(&mut nav);
        std::fs::write(&first.key.0, "* A\nchanged body\n").unwrap();
        *clock.lock().unwrap() += Duration::from_nanos(1);
        let gate = preview.gate_requests_for_test();
        preview.select(first, &mut nav);
        assert!(
            preview.validation.is_some(),
            "a round trip must not renew the age"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.1.load(std::sync::atomic::Ordering::Acquire) {
            preview.poll(&mut nav);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        gate.0.store(true, std::sync::atomic::Ordering::Release);
        preview.settle(&mut nav);
        assert!(displayed_resource(&nav)
            .unwrap()
            .text()
            .unwrap()
            .contains("changed body"));
    }

    #[test]
    fn changing_selection_retains_the_displayed_provider_and_reuses_its_load() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let first = target("retained-first");
        let second = target("retained-second");
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        preview.select(second.clone(), 80, 20);
        assert!(preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .target
            .same(&first));
        assert!(preview.frame_layout().is_some());
        assert!(!preview.ready_for(&first));
        assert!(!preview.ready_for(&second));
        assert!(preview.accept(80, 20).is_none());
        settle(&mut preview);
        assert_eq!(preview.engine.kept.len(), 1);
        preview.select(first.clone(), 80, 20);
        assert!(preview.engine.requested.is_none());
        assert!(!preview.engine.worker.as_ref().unwrap().pending());
        settle(&mut preview);
        assert!(preview.ready_for(&first));
        assert_eq!(preview.engine.kept.len(), 1);
    }

    #[test]
    fn resizing_refits_the_same_provider_without_reloading() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("retained-resize");
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        let address = |preview: &AuxiliaryPreview| match preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
        {
            super::super::navigation::Buffer::Document(document) => {
                (&**document as *const super::super::navigation::DocumentBuffer) as usize
            }
            super::super::navigation::Buffer::Source(source) => {
                (&**source as *const super::super::SourceView) as usize
            }
        };
        let before = address(&preview);
        preview.resize(32, 10);
        assert!(preview.holding_frame());
        assert!(!preview.ready_for(&selected));
        assert!(preview.accept(32, 10).is_none());
        assert!(preview.engine.requested.is_none());
        assert!(!preview.engine.worker.as_ref().unwrap().pending());
        settle(&mut preview);
        assert!(!preview.holding_frame());
        assert_eq!(address(&preview), before);
        assert!(preview.ready_for(&selected));
        assert_eq!(fitted(&mut preview), (32, 11));
    }

    #[test]
    fn first_selected_candidate_holds_an_empty_pane_until_it_is_complete() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        assert!(!preview.holding_frame());
        let selected = target("first-complete-candidate");
        preview.select(selected.clone(), 54, 14);
        assert!(preview.holding_frame());
        assert!(preview.engine.auxiliary_shown().is_none());
        preview.engine.worker.as_ref().unwrap().wait_finished();
        assert!(preview.holding_frame());
        assert!(preview.poll());
        assert!(!preview.holding_frame());
        assert!(preview.ready_for(&selected));
        preview.clear();
        assert!(!preview.holding_frame());
    }

    #[test]
    fn asynchronous_readiness_releases_loads_and_retains_visible_refit_holds() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        assert_eq!(preview.readiness(), PreviewReadiness::Synchronous);
        preview.set_readiness(PreviewReadiness::Asynchronous);
        let first = target("asynchronous-first");
        preview.select(first.clone(), 54, 14);
        // The host publishes an empty pane and its interaction is not held.
        assert!(preview.waiting());
        assert!(!preview.holding_frame());
        assert!(!preview.interaction_waiting());
        assert!(preview.engine.auxiliary_shown().is_none());
        settle(&mut preview);
        assert!(preview.ready_for(&first));
        // Replacement keeps the complete previous provider without a hold.
        let second = target("asynchronous-second");
        preview.select(second.clone(), 54, 14);
        assert!(!preview.holding_frame());
        assert!(!preview.interaction_waiting());
        assert!(preview.displayed_target().unwrap().same(&first));
        settle(&mut preview);
        assert!(preview.ready_for(&second));
        // A refit of the shown provider still holds the last complete frame.
        preview.resize(40, 12);
        assert!(preview.holding_frame());
        assert!(!preview.interaction_waiting());
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!preview.interaction_waiting());
                assert!(preview.holding_frame());
            }
        });
        assert_eq!(allocations, 0);
        settle(&mut preview);
        assert!(!preview.holding_frame());
    }

    #[test]
    fn asynchronous_clear_releases_the_next_candidate_without_a_provider() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.set_readiness(PreviewReadiness::Asynchronous);
        let first = target("asynchronous-clear-first");
        preview.select(first.clone(), 54, 14);
        assert!(
            !preview.holding_frame(),
            "the host's first pane may be empty"
        );
        let started = preview
            .load_started
            .expect("a pending load starts its grace");
        assert!(preview.in_asynchronous_poll_grace(started));
        assert!(!preview.in_asynchronous_poll_grace(started + ASYNCHRONOUS_POLL_GRACE));
        settle(&mut preview);
        assert!(preview.ready_for(&first));
        assert!(preview.load_started.is_none());
        assert!(!preview.in_asynchronous_poll_grace(started));
        // An error or retry clears the pane; reselecting stays asynchronous
        // even though an earlier provider had completed.
        preview.clear();
        let second = target("asynchronous-clear-second");
        preview.select(second.clone(), 54, 14);
        assert!(!preview.holding_frame());
        assert!(!preview.interaction_waiting());
        settle(&mut preview);
        assert!(!preview.holding_frame());
        assert!(preview.ready_for(&second));
        // A synchronous preview never starts the asynchronous grace.
        let mut synchronous = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        synchronous.select(target("synchronous-no-grace"), 54, 14);
        assert!(synchronous.load_started.is_none());
        assert!(synchronous.holding_frame());
        settle(&mut synchronous);
    }

    #[test]
    fn a_completed_non_waking_load_is_adopted_without_another_frame_interval() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.set_frame_interval(Duration::from_secs(10));
        let first = target("paced-first");
        let second = target("paced-second");
        preview.select(first, 40, 20);
        settle(&mut preview);
        preview.select(second.clone(), 40, 20);
        preview.engine.worker.as_ref().unwrap().wait_finished();
        assert!(preview.poll());
        assert!(preview.engine.pending.is_none());
        // A frame owner can draw this loaded candidate immediately after its
        // own wait, even though the lent interval has not elapsed since first.
        assert!(preview.ready_for(&second));
    }

    #[test]
    #[ignore = "pinned per-thread instruction comparison; run retained native tests"]
    fn c905_preview_idle_pass_profile() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(target("idle-preview"), 170, 48);
        settle(&mut preview);
        profile_idle_pass("auxiliary", || {
            for _ in 0..3 {
                std::hint::black_box(preview.poll());
            }
        });
    }

    #[test]
    fn settled_auxiliary_skips_readiness_work_until_resize() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let selected = target("settled-proof");
        preview.select(selected.clone(), 100, 30);
        settle(&mut preview);
        preview.poll();
        let before = preview.engine.auxiliary_shown().unwrap().readiness_entries;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!preview.poll());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            preview.engine.auxiliary_shown().unwrap().readiness_entries,
            before
        );
        preview.resize(54, 30);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        assert!(preview.engine.auxiliary_shown().unwrap().readiness_entries > before);
    }

    #[test]
    fn auxiliary_warm_idle_poll_does_not_allocate() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(target("allocation-preview"), 80, 20);
        settle(&mut preview);
        for _ in 0..8 {
            preview.poll();
        }
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!preview.poll());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn staged_document_rows_prevent_publication_even_after_the_style_bound() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(target("pending-document-geometry"), 80, 20);
        settle(&mut preview);
        let Placement::Auxiliary { shown, .. } = &mut preview.engine.placement else {
            unreachable!();
        };
        let mut pending = shown.take().unwrap();
        let super::super::navigation::Buffer::Document(document) = pending.buffer.payload_mut()
        else {
            panic!("document fixture");
        };
        document.app.record_resize(32, 10);
        let (_sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        document.stage_rx = Some(receiver.into());
        pending.since = Instant::now() - STYLE_HOLD_LIMIT - Duration::from_secs(1);
        assert!(pending.buffer.geometry_pending());
        assert!(!pending.buffer.view_mut().geometry_pending());
        let (ready, _) = ready_candidate(
            &mut pending,
            (32, 10),
            preview.engine.picker(),
            Duration::ZERO,
        );
        assert!(!ready, "the old document rows must not be published");
        assert!(pending.buffer.geometry_pending());
    }

    #[test]
    fn source_resize_waits_for_expanded_syntax_before_readiness() {
        // Syntect previews colour exact visible rows; a tree-sitter mode's
        // preview colours whole chunks, so the larger viewport is ready.
        let text: String = (0..400).map(|i| format!("def item{i}(): pass\n")).collect();
        let file = crate::test_fixtures::FixtureDir::new(&[("source.py", text.as_bytes())]);
        let selected = Target {
            key: (file.path().join("source.py"), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        };
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let clock = preview.engine.inject_clock();
        preview.select(selected.clone(), 80, 10);
        settle(&mut preview);
        preview.resize(100, 35);
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert!(!view.first_viewport_ready());
        assert!(preview.holding_frame());
        assert!(!preview.ready_for(&selected));
        assert!(preview.accept(100, 35).is_none());
        settle(&mut preview);
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert!(view.first_viewport_ready());
        assert!(preview.ready_for(&selected));
        assert!(!preview.holding_frame());

        let away = target("source-resize-away");
        preview.select(away.clone(), 100, 35);
        settle(&mut preview);
        preview.resize(100, 70);
        settle(&mut preview);
        let retained = preview
            .engine
            .kept
            .iter_mut()
            .find(|old| old.payload().target().same(&selected))
            .unwrap();
        let RetainedPreview::Prepared(candidate, _) = &mut **retained.payload_mut() else {
            panic!("retained source candidate");
        };
        candidate.since = candidate.clock.now() - STYLE_HOLD_LIMIT - Duration::from_millis(100);
        assert!(
            candidate
                .clock
                .now()
                .saturating_duration_since(candidate.since)
                > STYLE_HOLD_LIMIT
        );
        let super::super::navigation::Buffer::Source(view) = candidate.buffer.payload_mut() else {
            panic!("source fixture");
        };
        let syntax_gate = view.gate_syntax_publication_for_test();
        view.suspend_highlighting();
        view.resume_highlighting();
        preview.select(selected.clone(), 100, 70);
        assert!(preview.engine.validation.is_none());
        assert!(preview.engine.requested.is_none());
        preview.poll();
        assert!(preview.displayed_target().unwrap().same(&away));
        assert!(!preview.ready_for(&selected));
        let renewed = preview.engine.pending.as_ref().unwrap().since;
        assert_eq!(renewed, *clock.lock().unwrap());
        *clock.lock().unwrap() += Duration::from_millis(100);
        for _ in 0..3 {
            preview.poll();
            assert_eq!(
                preview.engine.pending.as_ref().unwrap().since,
                renewed,
                "the changed readiness key starts one hold, not one per poll"
            );
            assert!(!preview.ready_for(&selected));
            assert!(preview.displayed_target().unwrap().same(&away));
        }
        drop(syntax_gate);
        settle(&mut preview);
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert!(view.first_viewport_ready());
        assert!(preview.ready_for(&selected));
        assert!(!preview.holding_frame());
    }

    struct PreparedFixture {
        identity: PreparationIdentity,
        loads: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TargetPreparation for PreparedFixture {
        fn identity(&self) -> PreparationIdentity {
            self.identity
        }
        fn prepare(
            &self,
            permit: &crate::worker::WorkerPermit,
            request: &Request,
        ) -> Result<super::super::navigation::Buffer, String> {
            self.loads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            load_without_preparation(permit, request)
        }
    }

    #[test]
    fn prepared_target_cache_requires_matching_producer_revision_and_options() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let loads = Arc::new(AtomicUsize::new(0));
        let identity = PreparationIdentity {
            producer: crate::command_name::Name::core("preview-fixture"),
            revision: 1,
            options: 0,
        };
        let make = |identity| {
            let mut target = target("prepared-identity");
            target.preparation = Some(Arc::new(PreparedFixture {
                identity,
                loads: loads.clone(),
            }));
            target
        };
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        let first = make(identity);
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        assert_eq!(loads.load(Ordering::Relaxed), 1);
        preview.select(target("other-cache-entry"), 80, 20);
        settle(&mut preview);
        preview.select(make(identity), 80, 20);
        settle(&mut preview);
        assert_eq!(
            loads.load(Ordering::Relaxed),
            1,
            "the equivalent immutable request reuses its provider"
        );
        for changed in [
            PreparationIdentity {
                revision: 2,
                ..identity
            },
            PreparationIdentity {
                options: 1,
                ..identity
            },
            PreparationIdentity {
                producer: crate::command_name::Name::core("other-fixture"),
                ..identity
            },
        ] {
            let selected = make(changed);
            preview.select(selected.clone(), 80, 20);
            assert!(!preview.ready_for(&selected));
            assert!(preview.accept(80, 20).is_none());
            settle(&mut preview);
            assert!(preview.ready_for(&selected));
        }
        assert_eq!(loads.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn ordinary_same_buffer_cache_identity_keeps_different_mark_landings() {
        let first = target("ordinary-mark-cache");
        let mut second = first.clone();
        second.landing = Landing::Mark(FileMark::source(
            &first.key.0,
            None,
            super::super::SourceMark {
                exact: None,
                line: 2,
                column: 1,
                screen_offset: 0,
            },
        ));
        assert!(first.same_buffer(&second));
        assert!(!first.same(&second));
    }

    #[test]
    fn source_hint_validates_generation_and_utf8_before_making_a_mark() {
        let scratch = crate::test_fixtures::FixtureDir::new(&[("hint.rs", b"intro\n")]);
        let path = scratch.path().join("hint.rs");
        std::fs::write(&path, "intro\n界needle\n").unwrap();
        let permit = crate::worker::WorkerPermit::for_test();
        let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let hint = SourceHint {
            stamp: resource.file_stamp.clone().unwrap(),
            byte: 9,
        };
        let mark = hint.resolve(&path, &resource).unwrap();
        let source = mark.source_mark();
        assert_eq!((source.line, source.column), (2, 2));
        assert!(source.exact.as_ref().unwrap().belongs_to(&resource));
        let invalid = SourceHint {
            byte: 7,
            ..hint.clone()
        };
        assert!(invalid.resolve(&path, &resource).is_err());
        std::fs::write(&path, "changed text\n").unwrap();
        let changed = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        assert!(hint
            .resolve(&path, &changed)
            .unwrap_err()
            .contains("changed"));
        let first = Target {
            key: (path.clone(), None),
            landing: Landing::Source(hint),
            text: None,
            preparation: None,
            search: None,
        };
        let mut other = first.clone();
        other.landing = Landing::Source(invalid);
        assert!(first.same_buffer(&other));
        assert!(!first.same(&other));
        assert_ne!(first.landing, other.landing);
        other.landing = Landing::Start;
        assert!(!first.same_buffer(&other));
        let later = SourceHint {
            stamp: changed.file_stamp.clone().unwrap(),
            byte: 0,
        };
        other.landing = Landing::Source(later);
        assert!(!first.same_buffer(&other));
    }
    fn source_target(
        path: &std::path::Path,
        resource: &Arc<crate::resource::ResourceData>,
        byte: usize,
    ) -> Target {
        Target {
            key: (path.to_owned(), None),
            landing: Landing::Source(SourceHint {
                stamp: resource.file_stamp.clone().unwrap(),
                byte,
            }),
            text: None,
            preparation: None,
            search: None,
        }
    }

    #[test]
    fn cached_occurrences_reuse_resource_and_preparation_then_land_exactly() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let scratch = crate::test_fixtures::FixtureDir::new(&[
            ("cached.org", b"* Heading\nalpha first\nsecond beta\n"),
            ("cached.rs", b"// Heading\n// alpha first\n// second beta\n"),
        ]);
        let permit = crate::worker::WorkerPermit::for_test();
        for name in ["cached.org", "cached.rs"] {
            let path = scratch.path().join(name);
            let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
            let loads = Arc::new(AtomicUsize::new(0));
            let mut first = source_target(
                &path,
                &resource,
                resource.text().unwrap().find("first").unwrap(),
            );
            first.preparation = Some(Arc::new(PreparedFixture {
                identity: PreparationIdentity {
                    producer: crate::command_name::Name::core("source-preview-fixture"),
                    revision: 1,
                    options: 0,
                },
                loads: loads.clone(),
            }));
            let mut later = first.clone();
            let byte = resource.text().unwrap().find("beta").unwrap();
            later.landing = Landing::Source(SourceHint {
                stamp: resource.file_stamp.clone().unwrap(),
                byte,
            });
            let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
            preview.select(first.clone(), 80, 20);
            settle(&mut preview);
            let original = preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .payload()
                .resource_data();
            preview.select(target("other-cached-file"), 80, 20);
            settle(&mut preview);
            preview.select(later.clone(), 80, 20);
            assert!(preview.engine.requested.is_none());
            assert!(!preview.engine.worker.as_ref().unwrap().pending());
            settle(&mut preview);
            assert_eq!(
                loads.load(Ordering::Relaxed),
                1,
                "{name} preparation is retained"
            );
            assert!(!preview.ready_for(&first));
            assert!(preview.ready_for(&later));
            let shown = preview.engine.auxiliary_shown().unwrap();
            assert!(Arc::ptr_eq(
                &original,
                &shown.buffer.payload().resource_data()
            ));
            let mark = shown.buffer.view().preview_location(&later.key);
            let point = mark.source_mark();
            assert_eq!(
                (point.line, point.column),
                resource.line_column(byte).unwrap()
            );
            assert_eq!(point.exact.as_ref().unwrap().byte(), byte);
        }
    }

    #[test]
    fn shown_window_occurrences_reuse_snapshot_and_keep_exact_selection() {
        let scratch = crate::test_fixtures::FixtureDir::new(&[
            ("window.org", b"* Heading\nalpha first\nsecond beta\n"),
            ("window.rs", b"// Heading\n// alpha first\n// second beta\n"),
        ]);
        let permit = crate::worker::WorkerPermit::for_test();
        for name in ["window.org", "window.rs"] {
            let path = scratch.path().join(name);
            let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
            let first = source_target(
                &path,
                &resource,
                resource.text().unwrap().find("first").unwrap(),
            );
            let byte = resource.text().unwrap().find("beta").unwrap();
            let later = source_target(&path, &resource, byte);
            let mut nav = pointer_host();
            let mut preview = Preview::new(PreviewOptions::FIND_FILE, nav.key());
            preview.select(first.clone(), &mut nav);
            preview.settle(&mut nav);
            let buffer = nav
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap()
                .buffer;
            let original = nav.store.resource_data(buffer).unwrap();
            preview.select(later.clone(), &mut nav);
            assert!(preview.requested.is_none());
            assert!(!preview.worker.as_ref().unwrap().pending());
            assert!(preview.shown.as_ref().unwrap().target.same(&later));
            assert!(!preview.is_selected(&first));
            assert!(preview.is_selected(&later));
            assert!(Arc::ptr_eq(
                &original,
                &nav.store.resource_data(buffer).unwrap()
            ));
            let mark = nav.window_mut().preview_location(&later.key);
            let point = mark.source_mark();
            assert_eq!(
                (point.line, point.column),
                resource.line_column(byte).unwrap()
            );
            assert_eq!(point.exact.as_ref().unwrap().byte(), byte);
        }
    }

    #[test]
    fn retained_invalid_occurrence_fails_and_changed_stamp_reloads() {
        let scratch = crate::test_fixtures::FixtureDir::new(&[(
            "invalid.org",
            "* Heading\n界first\n".as_bytes(),
        )]);
        let path = scratch.path().join("invalid.org");
        let permit = crate::worker::WorkerPermit::for_test();
        let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let first = source_target(
            &path,
            &resource,
            resource.text().unwrap().find("first").unwrap(),
        );
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        let before = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .preview_location(&first.key);
        let invalid = source_target(
            &path,
            &resource,
            resource.text().unwrap().find('界').unwrap() + 1,
        );
        preview.select(invalid.clone(), 80, 20);
        assert!(preview.error().unwrap().contains("outside the loaded text"));
        assert!(!preview.ready_for(&invalid));
        assert!(preview.accept(80, 20).is_none());
        assert!(preview.engine.requested.is_none());
        assert!(preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .target
            .same(&first));
        assert_eq!(
            preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .view()
                .preview_location(&first.key),
            before
        );
        preview.select(target("invalid-cache-away"), 80, 20);
        settle(&mut preview);
        preview.select(invalid.clone(), 80, 20);
        let deadline = Instant::now() + Duration::from_secs(10);
        while preview.waiting() {
            preview.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(preview.error().unwrap().contains("outside the loaded text"));
        assert!(preview.accept(80, 20).is_none());
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        std::fs::write(&path, "* Changed\nnew beta target\n").unwrap();
        let changed = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let byte = changed.text().unwrap().find("beta").unwrap();
        let later = source_target(&path, &changed, byte);
        preview.select(later.clone(), 80, 20);
        assert!(preview.engine.requested.is_some());
        settle(&mut preview);
        let shown = preview.engine.auxiliary_shown().unwrap();
        assert!(!Arc::ptr_eq(
            &original,
            &shown.buffer.payload().resource_data()
        ));
        assert!(preview.ready_for(&later));
        let mark = shown.buffer.view().preview_location(&later.key);
        assert_eq!(mark.source_mark().exact.as_ref().unwrap().byte(), byte);
        // A stamped target cannot fall back to an unrelated snapshot's coordinates.
        std::fs::write(&path, "* Changed again\nthird body\n").unwrap();
        let stale = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let stale_target = source_target(&path, &stale, 0);
        std::fs::write(&path, "* Changed once more\nfourth body\n").unwrap();
        preview.select(stale_target, 80, 20);
        let deadline = Instant::now() + Duration::from_secs(10);
        while preview.waiting() {
            preview.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(preview.error().unwrap().contains("changed since search"));
        assert!(!preview.ready_for(&later));
    }

    #[test]
    fn location_preview_spans_cover_only_the_listed_names() {
        let permit = crate::worker::WorkerPermit::for_test();
        // Columns count characters, so the wide prefix moves the bytes.
        let resource = crate::resource::ResourceData::new(
            "é item(item_x);\nitem\nother\n".as_bytes().to_vec(),
            None,
        );
        let spans = |at: &[(usize, usize)], selected| {
            super::super::search_ui::SourceHighlights::locations(
                resource.clone(),
                "item",
                at,
                selected,
                &permit,
            )
            .unwrap()
            .spans
        };
        // `item_x` holds the name but is not listed; a location whose text
        // is no longer the name, or past the text, is left out.
        assert_eq!(
            spans(&[(2, 1), (1, 3), (3, 1), (9, 1), (1, 40)], Some((2, 1))),
            vec![(3, 7, false), (17, 21, true)]
        );
        // A location listed twice stays one span, current if either is.
        assert_eq!(spans(&[(1, 3), (1, 3)], Some((1, 3))), vec![(3, 7, true)]);
    }

    #[test]
    fn content_preview_spans_obey_scope_smartcase_negation_and_current_row() {
        use crate::search_pattern::syntax::{MatchScope, Query};
        let permit = crate::worker::WorkerPermit::for_test();
        let resource = crate::resource::ResourceData::new(
            b"Foo bar\nfoo bar\nFoo bad bar\nFoo\nbar\n".to_vec(),
            None,
        );
        let query = Query::parse("Foo bar !bad");
        let line = super::super::search_ui::SourceHighlights::prepare(
            resource.clone(),
            &query,
            MatchScope::Line,
            Some(0),
            &permit,
        )
        .unwrap();
        assert_eq!(line.spans, vec![(0, 3, true), (4, 7, true)]);
        let file = super::super::search_ui::SourceHighlights::prepare(
            resource.clone(),
            &query,
            MatchScope::File,
            Some(0),
            &permit,
        )
        .unwrap();
        assert!(
            file.spans.is_empty(),
            "file-wide negation excludes the whole candidate"
        );
        let separate = crate::resource::ResourceData::new(b"Foo\nbar\n".to_vec(), None);
        let query = Query::parse("Foo bar");
        assert!(super::super::search_ui::SourceHighlights::prepare(
            separate.clone(),
            &query,
            MatchScope::Line,
            None,
            &permit
        )
        .unwrap()
        .spans
        .is_empty());
        assert_eq!(
            super::super::search_ui::SourceHighlights::prepare(
                separate,
                &query,
                MatchScope::File,
                None,
                &permit
            )
            .unwrap()
            .spans,
            vec![(0, 3, false), (4, 7, false)]
        );
    }

    #[test]
    fn content_query_changes_target_identity_without_invalidating_buffer_cache() {
        use crate::search_pattern::syntax::{MatchScope, Query};
        let first = target("content-cache");
        let mut other = first.clone();
        other.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
            query: Query::parse("Preview"),
            scope: MatchScope::Line,
        })));
        assert!(!first.same(&other));
        assert!(first.same_buffer(&other));
    }
    #[test]
    fn loaded_document_content_previews_paint_first_frame_and_reuse_provider_for_new_query() {
        use crate::search_pattern::syntax::{MatchScope, Query};
        let scratch = crate::test_fixtures::FixtureDir::new(&[
            (
                "hit.org",
                b"* Heading\nalpha needle omega\nsecond beta line\n",
            ),
            (
                "hit.md",
                b"# Heading\nalpha needle omega\nsecond beta line\n",
            ),
            (
                "hit.rs",
                b"// Heading\n// alpha needle omega\n// second beta line\n",
            ),
        ]);
        let permit = crate::worker::WorkerPermit::for_test();
        for name in ["hit.org", "hit.md", "hit.rs"] {
            let path = scratch.path().join(name);
            let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
            let byte = resource.text().unwrap().find("needle").unwrap();
            let mut selected = Target {
                key: (path, None),
                landing: Landing::Source(SourceHint {
                    stamp: resource.file_stamp.clone().unwrap(),
                    byte,
                }),
                text: None,
                preparation: None,
                search: Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
                    query: Query::parse("needle"),
                    scope: MatchScope::Line,
                }))),
            };
            let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
            preview.select(selected.clone(), 80, 20);
            settle(&mut preview);
            let original = preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .payload()
                .resource_data();
            for (width, height) in [(80, 20), (36, 14)] {
                preview.resize(width, height);
                settle(&mut preview);
                let layout = preview.frame_layout().unwrap();
                let mut canvas = super::super::canvas::Canvas::new(width, height);
                preview.draw_in(&mut canvas, layout).unwrap();
                let mut found = false;
                for row in layout.rects.body.y..layout.rects.body.y + layout.rects.body.height {
                    let text = canvas.row_text(row);
                    if let Some(column) = text.find("needle") {
                        let column = text[..column].chars().count();
                        assert_eq!(
                            canvas.palette.rgb_of(canvas.row(row)[column].bg),
                            super::super::faces::SEARCH_CURRENT_MATCH.bg,
                            "{name} width {width}"
                        );
                        found = true;
                    }
                }
                assert!(found, "{name} must display the selected matching line");
                assert!(
                    canvas.source_search.is_none(),
                    "search effect is scoped to this preview draw"
                );
            }
            selected.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
                query: Query::parse("omega"),
                scope: MatchScope::Line,
            })));
            preview.select(selected.clone(), 36, 14);
            assert!(!preview.ready_for(&selected));
            settle(&mut preview);
            assert!(
                Arc::ptr_eq(
                    &original,
                    &preview
                        .engine
                        .auxiliary_shown()
                        .unwrap()
                        .buffer
                        .payload()
                        .resource_data()
                ),
                "query-only updates retain the loaded provider"
            );
            let layout = preview.frame_layout().unwrap();
            let mut updated = super::super::canvas::Canvas::new(36, 14);
            preview.draw_in(&mut updated, layout).unwrap();
            let mut checked_update = false;
            for row in layout.rects.body.y..layout.rects.body.y + layout.rects.body.height {
                let text = updated.row_text(row);
                if let (Some(needle), Some(omega)) = (text.find("needle"), text.find("omega")) {
                    let old_bg = updated
                        .palette
                        .rgb_of(updated.row(row)[text[..needle].chars().count()].bg);
                    assert_ne!(
                        old_bg,
                        super::super::faces::SEARCH_CURRENT_MATCH.bg,
                        "old query face cleared"
                    );
                    assert_ne!(
                        old_bg,
                        super::super::faces::SEARCH_MATCH.bg,
                        "old query face cleared"
                    );
                    assert_eq!(
                        updated
                            .palette
                            .rgb_of(updated.row(row)[text[..omega].chars().count()].bg),
                        super::super::faces::SEARCH_CURRENT_MATCH.bg,
                        "new query painted on reused provider"
                    );
                    checked_update = true;
                }
            }
            assert!(checked_update);
            let previous = selected.clone();
            let new_byte = resource.text().unwrap().find("beta").unwrap();
            selected.landing = Landing::Source(SourceHint {
                stamp: resource.file_stamp.clone().unwrap(),
                byte: new_byte,
            });
            selected.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
                query: Query::parse("beta"),
                scope: MatchScope::Line,
            })));
            preview.select(selected.clone(), 36, 14);
            assert!(!preview.ready_for(&previous));
            assert!(!preview.ready_for(&selected));
            assert!(preview.holding_frame());
            assert!(preview.engine.requested.is_none());
            assert!(!preview.engine.worker.as_ref().unwrap().pending());
            assert!(Arc::ptr_eq(
                &original,
                &preview
                    .engine
                    .auxiliary_shown()
                    .unwrap()
                    .buffer
                    .payload()
                    .resource_data()
            ));
            settle(&mut preview);
            assert!(preview.ready_for(&selected));
            use super::super::buffer::StorePoint;
            let shown = preview.engine.auxiliary_shown().unwrap().buffer.payload();
            let place = match shown {
                super::super::navigation::Buffer::Document(document) => {
                    document.app.point_place().unwrap()
                }
                super::super::navigation::Buffer::Source(view) => view.point_place().unwrap(),
            };
            assert_eq!(
                place.line, 3,
                "a changed first-hit source hint relocates point"
            );
            let layout = preview.frame_layout().unwrap();
            let mut canvas = super::super::canvas::Canvas::new(36, 14);
            preview.draw_in(&mut canvas, layout).unwrap();
            assert!(
                (layout.rects.body.y..layout.rects.body.y + layout.rects.body.height).any(|row| {
                    let text = canvas.row_text(row);
                    text.find("beta").is_some_and(|column| {
                        canvas
                            .palette
                            .rgb_of(canvas.row(row)[text[..column].chars().count()].bg)
                            == super::super::faces::SEARCH_CURRENT_MATCH.bg
                    })
                })
            );
        }
    }
    #[test]
    fn displayed_query_preparation_failure_reports_once_without_reloading_provider() {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
        preview.select(target("query-failure"), 80, 20);
        settle(&mut preview);
        let Placement::Auxiliary {
            shown: Some(shown),
            ready,
            ..
        } = &mut preview.engine.placement
        else {
            panic!("shown auxiliary")
        };
        let (job, send) = crate::worker::WorkerJob::expired_for_test();
        send.send(Err("injected query failure".to_owned())).unwrap();
        shown.search_job = Some(job);
        *ready = false;
        assert!(preview.poll());
        assert_eq!(
            preview.error(),
            Some("Preview search failed: injected query failure")
        );
        assert!(preview.engine.auxiliary_ready());
        assert!(!preview.poll(), "failure is consumed once");
    }
}
