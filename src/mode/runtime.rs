//! Per-interpretation mode preparation and optional asynchronous content effects.
//! Providers receive immutable sources and worker permits, never window objects.
use crate::document::OrgCapabilities as _;
use crate::{
    document::{Escapes, Projection},
    resource::ResourceData,
    worker::WorkerPermit,
};
use pere_core::mode::MajorMode;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

/// Immutable messages with one disposition shared by a canonical preparation.
#[derive(Clone, Default)]
pub(crate) struct Diagnostics(Option<Arc<DiagnosticMessages>>);
struct DiagnosticMessages {
    messages: Vec<String>,
    reported: AtomicBool,
    #[cfg(test)]
    report_attempts: AtomicU64,
}
impl From<Vec<String>> for Diagnostics {
    fn from(messages: Vec<String>) -> Self {
        if messages.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(DiagnosticMessages {
            messages: messages
                .into_iter()
                .map(pere_text::sanitize_label_owned)
                .collect(),
            reported: AtomicBool::new(false),
            #[cfg(test)]
            report_attempts: AtomicU64::new(0),
        })))
    }
}
impl std::ops::Deref for Diagnostics {
    type Target = [String];
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().map_or(&[], |messages| &messages.messages)
    }
}
impl Diagnostics {
    /// These messages and `message` after them.
    pub(crate) fn with(self, message: String) -> Self {
        let mut messages = self.to_vec();
        messages.push(message);
        Self::from(messages)
    }

    pub(crate) fn claim(&self) -> Option<&[String]> {
        let messages = self.0.as_ref()?;
        if messages.reported.load(Ordering::Acquire) {
            return None;
        }
        #[cfg(test)]
        messages.report_attempts.fetch_add(1, Ordering::Relaxed);
        (!messages.reported.swap(true, Ordering::AcqRel)).then_some(&messages.messages)
    }
}

/// Initial and subsequent preparation use the same diagnostic handoff.
pub(crate) struct PreparedProjection<'a> {
    pub(crate) projection: Projection<'a>,
    pub(crate) diagnostics: Diagnostics,
}
impl<'a> From<Projection<'a>> for PreparedProjection<'a> {
    fn from(projection: Projection<'a>) -> Self {
        Self {
            projection,
            diagnostics: Diagnostics::default(),
        }
    }
}
impl<'a> std::ops::Deref for PreparedProjection<'a> {
    type Target = Projection<'a>;
    fn deref(&self) -> &Self::Target {
        &self.projection
    }
}

/// `dyn Preparation` is the capability key of how a mode prepares its buffers' text
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Preparation {
    type Value = Self;
}

pub(crate) trait Preparation: Sync {
    fn create(&self, mode: &'static MajorMode, path: &Path, context: Context) -> Box<dyn Provider>;
}
pub(crate) trait Provider: Send + Sync {
    /// Adopt immutable host input once for this buffer authority. This must
    /// return immediately; dependency initialization belongs to owned workers.
    fn initialize(&self, _resource: Arc<ResourceData>) {}
    /// Optional pure, nonblocking preparation for inputs needing no worker.
    /// Returning None leaves preparation on the cancellable worker path.
    fn prepare_immediate<'a>(
        &self,
        _source: &'a str,
        _resource: &Arc<ResourceData>,
        _path: &Path,
        _escapes: Escapes,
        _ticket: Ticket,
    ) -> Option<Result<PreparedProjection<'a>, String>> {
        None
    }
    fn prepare<'a>(
        &self,
        source: &'a str,
        resource: &Arc<ResourceData>,
        path: &Path,
        escapes: Escapes,
        ticket: Ticket,
        permit: &WorkerPermit,
    ) -> Result<PreparedProjection<'a>, String>;
    /// Nonblocking delivery only. Blocking work belongs to a cancellable worker.
    fn poll(&self) -> Option<Effect> {
        None
    }
    /// Request derived content without replacing the loaded host. Implementations
    /// decide eligibility before minting their scheduling ticket.
    /// Pure eligibility query; never schedules work or polls a worker.
    fn supports_update(&self) -> bool {
        false
    }
    fn request_update(&self) -> RequestUpdate {
        RequestUpdate::Unsupported
    }
    /// Nonblocking notification after content installation or error reporting.
    fn acknowledge(&self, _ticket: Ticket) {}
    /// Invalidate scheduled work when activation changes. Parked state may survive.
    fn suspend(&self) {}
    /// Resume retained feature state with a fresh activation generation.
    fn resume(&self) {}
    /// A provider schedules its next nonblocking delivery check, or has no work.
    fn due(&self) -> Option<std::time::Instant> {
        None
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestUpdate {
    Queued,
    Unsupported,
    Inactive,
    Busy,
}
impl RequestUpdate {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Queued => "Mode update requested",
            Self::Unsupported => "This mode has no derived-content update",
            Self::Inactive => "No active derived content to update",
            Self::Busy => "Mode update is busy; try again",
        }
    }
}
/// Capture applicability before scheduling, rather than when dequeuing a result.
#[derive(Clone)]
pub(crate) struct Context(Arc<Applicability>);
struct Applicability {
    activation: AtomicU64,
    latest: AtomicU64,
    acknowledged: AtomicU64,
    /// The session catalog the runtime was created under; providers select
    /// other files' modes through it, and replacements inherit it.
    catalog: Arc<pere_core::mode::Catalog>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    activation: u64,
    request: u64,
}
impl Ticket {
    pub(crate) fn sequence(self) -> u64 {
        self.request
    }
}
impl Context {
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::for_test_with(crate::test_fixtures::catalog())
    }
    #[cfg(test)]
    pub(crate) fn for_test_with(catalog: Arc<pere_core::mode::Catalog>) -> Self {
        Self(Arc::new(Applicability {
            activation: AtomicU64::new(0),
            latest: AtomicU64::new(0),
            acknowledged: AtomicU64::new(0),
            catalog,
        }))
    }
    pub(crate) fn catalog(&self) -> &Arc<pere_core::mode::Catalog> {
        &self.0.catalog
    }
    pub(crate) fn request(&self) -> Ticket {
        Ticket {
            activation: self.0.activation.load(Ordering::Acquire),
            request: self.0.latest.fetch_add(1, Ordering::AcqRel) + 1,
        }
    }
    pub(crate) fn latest_sequence(&self) -> u64 {
        self.0.latest.load(Ordering::Acquire)
    }
    /// Parking may preserve the latest request across an activation boundary;
    /// publication still requires the full current ticket.
    pub(crate) fn latest_request(&self, ticket: Ticket) -> bool {
        self.0.latest.load(Ordering::Acquire) == ticket.request
    }
    pub(crate) fn current(&self, ticket: Ticket) -> bool {
        self.0.activation.load(Ordering::Acquire) == ticket.activation
            && self.0.latest.load(Ordering::Acquire) == ticket.request
    }
    pub(crate) fn wake(&self) {
        crate::wake::result_ready_for(crate::wake::MODE_RESULTS);
    }
}
pub(crate) struct Effect {
    pub(crate) generation: Ticket,
    pub(crate) result: Result<Arc<Content>, Arc<str>>,
}
#[derive(Clone)]
struct ReadyData {
    host_change: Option<u64>,
    generation: Ticket,
    result: Result<Arc<Content>, Arc<str>>,
    replacement: Option<Runtime>,
    context: Context,
}
struct BackendOwner {
    authority: Arc<dyn crate::resource::SnapshotAuthority>,
    context: Context,
    cancel_pending: AtomicBool,
    work: Mutex<Backend>,
}
type HostPreparation = (Arc<Content>, Runtime);
struct Backend {
    attempted: Option<u64>,
    job: Option<(Ticket, crate::worker::WorkerJob<HostPreparation>)>,
}
struct Owner {
    provider: Option<Box<dyn Provider>>,
    context: Context,
    active: AtomicBool,
    input: std::sync::OnceLock<()>,
    ready: Mutex<Option<ReadyData>>,
    backend: std::sync::OnceLock<BackendOwner>,
    mode: &'static MajorMode,
    path: PathBuf,
}
#[derive(Clone)]
pub(crate) struct Runtime(Arc<Owner>);
impl Runtime {
    pub(crate) fn new(
        mode: &'static MajorMode,
        path: &Path,
        capability: Option<&'static dyn Preparation>,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Self {
        let context = Context(Arc::new(Applicability {
            activation: AtomicU64::new(0),
            latest: AtomicU64::new(0),
            acknowledged: AtomicU64::new(0),
            catalog: catalog.clone(),
        }));
        let provider = capability.map(|factory| factory.create(mode, path, context.clone()));
        Self(Arc::new(Owner {
            provider,
            context,
            active: AtomicBool::new(true),
            input: std::sync::OnceLock::new(),
            ready: Mutex::new(None),
            backend: std::sync::OnceLock::new(),
            mode,
            path: path.to_owned(),
        }))
    }
    /// The session catalog this runtime was created under.
    pub(crate) fn catalog(&self) -> &Arc<pere_core::mode::Catalog> {
        self.0.context.catalog()
    }
    pub(crate) fn initialize(&self, resource: &Arc<ResourceData>) {
        if self.0.input.set(()).is_ok() {
            if let Some(authority) = &resource.authority {
                let _ = self.0.backend.set(BackendOwner {
                    authority: authority.clone(),
                    context: Context(Arc::new(Applicability {
                        activation: AtomicU64::new(0),
                        latest: AtomicU64::new(0),
                        acknowledged: AtomicU64::new(0),
                        catalog: self.0.context.catalog().clone(),
                    })),
                    cancel_pending: AtomicBool::new(false),
                    work: Mutex::new(Backend {
                        attempted: if authority.current() == Some(false) {
                            None
                        } else {
                            authority.change()
                        },
                        job: None,
                    }),
                });
            }
            if let Some(provider) = &self.0.provider {
                provider.initialize(resource.clone());
            }
        }
    }
    pub(crate) fn has_provider(&self) -> bool {
        self.0.provider.is_some()
    }
    pub(crate) fn prepare<'a>(
        &self,
        source: &'a str,
        resource: &Arc<ResourceData>,
        escapes: Escapes,
    ) -> Result<PreparedProjection<'a>, String> {
        self.initialize(resource);
        let Some(provider) = &self.0.provider else {
            return Ok(self
                .0
                .mode
                .prepare_with(source, Some(&self.0.path), escapes)
                .into());
        };
        let ticket = self.0.context.request();
        if let Some(projection) =
            provider.prepare_immediate(source, resource, &self.0.path, escapes, ticket)
        {
            if !self.0.context.current(ticket) {
                return Err("Mode preparation superseded".into());
            }
            return projection;
        }
        if let Some(permit) = WorkerPermit::current() {
            let projection =
                provider.prepare(source, resource, &self.0.path, escapes, ticket, &permit)?;
            if !self.0.context.current(ticket) {
                return Err("Mode preparation superseded".into());
            }
            return Ok(projection);
        }
        let runtime = self.clone();
        let resource = resource.clone();
        crate::worker::WorkerJob::spawn("Mode preparation", move |permit| {
            let projection = runtime.0.provider.as_ref().expect("provider").prepare(
                resource.text().map_err(|error| error.to_string())?,
                &resource,
                &runtime.0.path,
                escapes,
                ticket,
                permit,
            )?;
            if !runtime.0.context.current(ticket) {
                return Err("Mode preparation superseded".into());
            }
            runtime.0.context.wake();
            Ok(PreparedProjection {
                projection: Projection {
                    anchors: projection.projection.anchors,
                    appearance: projection.projection.appearance,
                    actions: projection.projection.actions,
                    text: std::borrow::Cow::Owned(projection.projection.text.into_owned()),
                    literals: projection.projection.literals,
                    source_spans: projection.projection.source_spans,
                    origins: projection.projection.origins,
                },
                diagnostics: projection.diagnostics,
            })
        })
        .wait_result()
    }
    /// Literal modes retain their input bytes; document capabilities own transforms.
    pub(crate) fn prepare_literal(
        &self,
        resource: &Arc<ResourceData>,
        escapes: Escapes,
    ) -> Result<Diagnostics, String> {
        if self.0.provider.is_none() {
            return Ok(Diagnostics::default());
        }
        let text = resource.text().map_err(|error| error.to_string())?;
        let projection = self.prepare(text, resource, escapes)?;
        if projection.text != text {
            return Err("Literal mode preparation changed its source bytes".into());
        }
        if let Some(origins) = &projection.origins {
            origins.validate(&projection.text)?;
        }
        Ok(projection.diagnostics)
    }
    fn host_current(&self, change: Option<u64>) -> bool {
        change.is_none_or(|change| {
            self.0
                .backend
                .get()
                .is_some_and(|owner| owner.authority.change() == Some(change))
        })
    }
    pub(crate) fn poll(&self) -> Option<Update> {
        if !self.0.active.load(Ordering::Acquire) {
            return None;
        }
        if self.0.provider.is_none() && self.0.backend.get().is_none() {
            return None;
        }
        let mut ready = self.0.ready.try_lock().ok()?;
        if ready.as_ref().is_some_and(|data| {
            !self.host_current(data.host_change)
                || !data.context.current(data.generation)
                || data.context.0.acknowledged.load(Ordering::Acquire) == data.generation.request
        }) {
            *ready = None;
        }
        if let Some(data) = ready.as_ref() {
            return Some(Update {
                host_change: data.host_change,
                content: data.result.clone(),
                generation: data.generation,
                runtime: self.clone(),
                replacement: data.replacement.clone(),
                context: data.context.clone(),
            });
        }
        if let Some(owner) = self.0.backend.get() {
            let mut backend = owner.work.try_lock().ok()?;
            if owner.cancel_pending.swap(false, Ordering::AcqRel) {
                backend.job = None;
                if owner.context.latest_sequence()
                    > owner.context.0.acknowledged.load(Ordering::Acquire)
                {
                    backend.attempted = None;
                }
            }
            if let Some((ticket, job)) = &backend.job {
                if !owner.context.current(*ticket) || owner.authority.change() != backend.attempted
                {
                    backend.job = None;
                } else if let Some(result) = job.poll() {
                    crate::event_trace::record_work(
                        crate::event_trace::WorkKind::Collected,
                        crate::wake::MODE_RESULTS,
                    );
                    let ticket = *ticket;
                    backend.job = None;
                    let (result, replacement) = match result {
                        Ok((content, runtime)) => (Ok(content), Some(runtime)),
                        Err(error) => (Err(Arc::from(error)), None),
                    };
                    let data = ReadyData {
                        host_change: backend.attempted,
                        generation: ticket,
                        result,
                        replacement,
                        context: owner.context.clone(),
                    };
                    let update = Update {
                        host_change: data.host_change,
                        content: data.result.clone(),
                        generation: ticket,
                        runtime: self.clone(),
                        replacement: data.replacement.clone(),
                        context: data.context.clone(),
                    };
                    *ready = Some(data);
                    return Some(update);
                }
            }
            if backend.job.is_none()
                && let Some(change) = owner
                    .authority
                    .change()
                    .filter(|change| Some(*change) != backend.attempted)
            {
                backend.attempted = Some(change);
                let authority = owner.authority.clone();
                let ticket = owner.context.request();
                let mode = self.0.mode;
                let path = self.0.path.clone();
                let catalog = owner.context.catalog().clone();
                backend.job = Some((
                    ticket,
                    crate::worker::WorkerJob::spawn_waking("Resource change", move |permit| {
                        let resource = authority
                            .read(permit, true)
                            .map_err(|error| error.to_string())?;
                        permit.check()?;
                        let runtime = mode.create_runtime(&path, &catalog);
                        let prepared = runtime.prepare(
                            resource.text().map_err(|error| error.to_string())?,
                            &resource,
                            Escapes::Dropped,
                        )?;
                        let PreparedProjection {
                            projection,
                            diagnostics,
                        } = prepared;
                        let projection = Projection {
                            anchors: projection.anchors,
                            appearance: projection.appearance,
                            actions: projection.actions,
                            text: std::borrow::Cow::Owned(projection.text.into_owned()),
                            literals: projection.literals,
                            source_spans: projection.source_spans,
                            origins: projection.origins,
                        };
                        let content = Content {
                            resource,
                            projection,
                            diagnostics,
                        };
                        permit.check()?;
                        Ok((Arc::new(content), runtime))
                    }),
                ));
            }
        }
        let provider = self.0.provider.as_ref()?;
        for _ in 0..8 {
            let effect = provider.poll()?;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                crate::wake::MODE_RESULTS,
            );
            if !self.0.context.current(effect.generation)
                || self.0.context.0.acknowledged.load(Ordering::Acquire)
                    == effect.generation.request
            {
                continue;
            }
            let data = ReadyData {
                host_change: None,
                generation: effect.generation,
                result: effect.result,
                replacement: None,
                context: self.0.context.clone(),
            };
            let update = Update {
                host_change: data.host_change,
                content: data.result.clone(),
                generation: data.generation,
                runtime: self.clone(),
                replacement: None,
                context: self.0.context.clone(),
            };
            *ready = Some(data);
            return Some(update);
        }
        self.0.context.wake();
        None
    }
    pub(crate) fn supports_update(&self) -> bool {
        self.0.active.load(Ordering::Acquire)
            && self
                .0
                .provider
                .as_ref()
                .is_some_and(|provider| provider.supports_update())
    }
    pub(crate) fn request_update(&self) -> RequestUpdate {
        if !self.0.active.load(Ordering::Acquire) {
            return RequestUpdate::Inactive;
        }
        self.0
            .provider
            .as_ref()
            .map_or(RequestUpdate::Unsupported, |provider| {
                provider.request_update()
            })
    }
    pub(crate) fn suspend(&self) {
        if self.0.active.swap(false, Ordering::AcqRel) {
            self.0.context.0.activation.fetch_add(1, Ordering::AcqRel);
            if let Some(backend) = self.0.backend.get() {
                backend.context.0.activation.fetch_add(1, Ordering::AcqRel);
                backend.cancel_pending.store(true, Ordering::Release);
                if let Ok(mut work) = backend.work.try_lock() {
                    work.job = None;
                }
            }
            if let Some(provider) = &self.0.provider {
                provider.suspend();
            }
        }
    }
    pub(crate) fn due(&self) -> Option<std::time::Instant> {
        self.0
            .active
            .load(Ordering::Acquire)
            .then(|| self.0.provider.as_ref().and_then(|provider| provider.due()))
            .flatten()
    }
    pub(crate) fn activate(&self) {
        if !self.0.active.swap(true, Ordering::AcqRel)
            && let Some(provider) = &self.0.provider
        {
            provider.resume();
        }
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
/// A derived projection can change without changing its host resource bytes.
#[derive(Clone)]
pub(crate) struct Content {
    pub(crate) resource: Arc<ResourceData>,
    pub(crate) projection: Projection<'static>,
    pub(crate) diagnostics: Diagnostics,
}
#[derive(Clone)]
pub(crate) struct Update {
    host_change: Option<u64>,
    pub(crate) content: Result<Arc<Content>, Arc<str>>,
    generation: Ticket,
    runtime: Runtime,
    replacement: Option<Runtime>,
    context: Context,
}
impl Update {
    pub(crate) fn replacement_runtime(&self) -> Option<Runtime> {
        self.replacement.clone()
    }
    pub(crate) fn replaces_host(&self) -> bool {
        self.replacement.is_some()
    }
    pub(crate) fn applicable(&self, runtime: &Runtime) -> bool {
        self.runtime.same(runtime) && self.current()
    }
    pub(crate) fn current(&self) -> bool {
        self.runtime.host_current(self.host_change) && self.context.current(self.generation)
    }
    /// Complete delivery only after all admitted windows have installed it.
    pub(crate) fn acknowledge(&self) {
        if self.applicable(&self.runtime) {
            let previous = self
                .context
                .0
                .acknowledged
                .fetch_max(self.generation.request, Ordering::AcqRel);
            if previous < self.generation.request
                && Arc::ptr_eq(&self.context.0, &self.runtime.0.context.0)
                && let Some(provider) = &self.runtime.0.provider
            {
                provider.acknowledge(self.generation);
            }
        }
    }
    pub(crate) fn prepare(
        &self,
        mode: &'static MajorMode,
        path: &Path,
        permit: &WorkerPermit,
    ) -> Result<crate::document::OutlineDocument, String> {
        permit.check()?;
        if !self.applicable(&self.runtime) {
            return Err("mode activation changed".into());
        }
        // A host fetch was prepared by its candidate runtime; derived effects
        // were prepared by the installed runtime. Preserve that origin policy.
        let document = crate::document::OutlineDocument::from_content(
            mode,
            self.content.as_ref().map_err(|error| error.to_string())?,
            path,
            self.replacement.as_ref().unwrap_or(&self.runtime),
        )?;
        permit.check()?;
        Ok(document)
    }
}

#[cfg(test)]
pub(crate) mod test_provider;

#[cfg(test)]
mod diagnostic_tests;

#[cfg(test)]
mod backend_tests;
