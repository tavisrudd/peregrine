//! Per-interpretation mode preparation and optional asynchronous content effects.
//! Providers receive immutable sources and worker permits, never window objects.
use super::MajorMode;
use crate::{
    document::{Escapes, Projection},
    resource::ResourceData,
    worker::WorkerPermit,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

/// Immutable messages with one disposition shared by a canonical preparation.
#[derive(Clone, Default)]
pub(crate) struct Diagnostics(Option<Arc<DiagnosticMessages>>);
struct DiagnosticMessages {
    messages: Vec<String>,
    reported: AtomicBool,
}
impl From<Vec<String>> for Diagnostics {
    fn from(messages: Vec<String>) -> Self {
        if messages.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(DiagnosticMessages {
            messages: messages
                .into_iter()
                .map(crate::input_safety::sanitize_label_owned)
                .collect(),
            reported: AtomicBool::new(false),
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
    pub(crate) fn claim(&self) -> Option<&[String]> {
        let messages = self.0.as_ref()?;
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
        Self(Arc::new(Applicability {
            activation: AtomicU64::new(0),
            latest: AtomicU64::new(0),
        }))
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
        crate::wake::request();
    }
}
pub(crate) struct Effect {
    pub(crate) generation: Ticket,
    pub(crate) result: Result<Arc<Content>, Arc<str>>,
}
#[derive(Clone)]
struct ReadyData {
    generation: Ticket,
    result: Result<Arc<Content>, Arc<str>>,
}
struct Owner {
    provider: Option<Box<dyn Provider>>,
    context: Context,
    active: AtomicBool,
    input: std::sync::OnceLock<()>,
    ready: Mutex<Option<ReadyData>>,
    acknowledged: AtomicU64,
    mode: &'static MajorMode,
    path: PathBuf,
}
#[derive(Clone)]
pub(crate) struct Runtime(Arc<Owner>);
impl Runtime {
    pub(super) fn new(
        mode: &'static MajorMode,
        path: &Path,
        capability: Option<&'static dyn Preparation>,
    ) -> Self {
        let context = Context(Arc::new(Applicability {
            activation: AtomicU64::new(0),
            latest: AtomicU64::new(0),
        }));
        let provider = capability.map(|factory| factory.create(mode, path, context.clone()));
        Self(Arc::new(Owner {
            provider,
            context,
            active: AtomicBool::new(true),
            input: std::sync::OnceLock::new(),
            ready: Mutex::new(None),
            acknowledged: AtomicU64::new(0),
            mode,
            path: path.to_owned(),
        }))
    }
    pub(crate) fn initialize(&self, resource: &Arc<ResourceData>) {
        if self.0.input.set(()).is_ok() {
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
                    text: std::borrow::Cow::Owned(projection.projection.text.into_owned()),
                    literals: projection.projection.literals,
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
    pub(crate) fn poll(&self) -> Option<Update> {
        if !self.0.active.load(Ordering::Acquire) {
            return None;
        }
        let provider = self.0.provider.as_ref()?;
        let mut ready = self.0.ready.try_lock().ok()?;
        if ready.as_ref().is_some_and(|data| {
            !self.0.context.current(data.generation)
                || self.0.acknowledged.load(Ordering::Acquire) == data.generation.request
        }) {
            *ready = None;
        }
        if let Some(data) = ready.as_ref() {
            return Some(Update {
                content: data.result.clone(),
                generation: data.generation,
                runtime: self.clone(),
            });
        }
        for _ in 0..8 {
            let effect = provider.poll()?;
            if !self.0.context.current(effect.generation)
                || self.0.acknowledged.load(Ordering::Acquire) == effect.generation.request
            {
                continue;
            }
            let data = ReadyData {
                generation: effect.generation,
                result: effect.result,
            };
            let update = Update {
                content: data.result.clone(),
                generation: data.generation,
                runtime: self.clone(),
            };
            *ready = Some(data);
            return Some(update);
        }
        self.0.context.wake();
        None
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
        if !self.0.active.swap(true, Ordering::AcqRel) {
            if let Some(provider) = &self.0.provider {
                provider.resume();
            }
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
    pub(crate) content: Result<Arc<Content>, Arc<str>>,
    generation: Ticket,
    runtime: Runtime,
}
impl Update {
    pub(crate) fn applicable(&self, runtime: &Runtime) -> bool {
        self.runtime.same(runtime) && runtime.0.context.current(self.generation)
    }
    pub(crate) fn current(&self) -> bool {
        self.runtime.0.context.current(self.generation)
    }
    /// Complete delivery only after all admitted windows have installed it.
    pub(crate) fn acknowledge(&self) {
        if self.applicable(&self.runtime) {
            let previous = self
                .runtime
                .0
                .acknowledged
                .fetch_max(self.generation.request, Ordering::AcqRel);
            if previous < self.generation.request {
                if let Some(provider) = &self.runtime.0.provider {
                    provider.acknowledge(self.generation);
                }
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
        let document = crate::document::OutlineDocument::from_content(
            mode,
            self.content.as_ref().map_err(|error| error.to_string())?,
            path,
        )?;
        permit.check()?;
        Ok(document)
    }
}

#[cfg(test)]
pub(crate) mod test_provider {
    use super::*;
    use std::{
        collections::{HashMap, VecDeque},
        sync::{Mutex, OnceLock},
    };
    pub(crate) struct Fixture {
        context: Context,
        effects: Mutex<VecDeque<Effect>>,
        scheduled: Mutex<Option<(std::time::Instant, Effect)>>,
        pub(crate) input: std::sync::OnceLock<Arc<ResourceData>>,
        pub(crate) suspended: AtomicU64,
        pub(crate) resumed: AtomicU64,
        pub(crate) dropped: AtomicBool,
    }
    static FIXTURES: OnceLock<Mutex<HashMap<PathBuf, Arc<Fixture>>>> = OnceLock::new();
    static CREATED: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    pub(crate) fn created(path: &Path) -> usize {
        *CREATED.get().unwrap().lock().unwrap().get(path).unwrap()
    }
    pub(crate) fn fixture(path: &Path) -> Arc<Fixture> {
        FIXTURES.get().unwrap().lock().unwrap()[path].clone()
    }
    impl Fixture {
        pub(crate) fn schedule(&self, after: std::time::Duration, content: Content) {
            let generation = self.context.request();
            *self.scheduled.lock().unwrap() = Some((
                std::time::Instant::now() + after,
                Effect {
                    generation,
                    result: Ok(Arc::new(content)),
                },
            ));
        }
        pub(crate) fn generation(&self) -> Ticket {
            self.context.request()
        }
        pub(crate) fn send(&self, generation: Ticket, result: Result<Content, String>) {
            self.effects.lock().unwrap().push_back(Effect {
                generation,
                result: result.map(Arc::new).map_err(Arc::from),
            });
            self.context.wake();
        }
    }
    struct Factory;
    struct TestProvider(Arc<Fixture>);
    impl Preparation for Factory {
        fn create(
            &self,
            _: &'static MajorMode,
            path: &Path,
            context: Context,
        ) -> Box<dyn Provider> {
            *CREATED
                .get_or_init(Mutex::default)
                .lock()
                .unwrap()
                .entry(path.to_owned())
                .or_default() += 1;
            let fixture = Arc::new(Fixture {
                context,
                effects: Mutex::default(),
                scheduled: Mutex::default(),
                input: std::sync::OnceLock::new(),
                suspended: AtomicU64::new(0),
                resumed: AtomicU64::new(0),
                dropped: AtomicBool::new(false),
            });
            FIXTURES
                .get_or_init(Mutex::default)
                .lock()
                .unwrap()
                .insert(path.to_owned(), fixture.clone());
            Box::new(TestProvider(fixture))
        }
    }
    impl Provider for TestProvider {
        fn initialize(&self, resource: Arc<ResourceData>) {
            assert!(self.0.input.set(resource).is_ok());
        }
        fn prepare<'a>(
            &self,
            source: &'a str,
            resource: &Arc<ResourceData>,
            _: &Path,
            _: Escapes,
            _: Ticket,
            permit: &WorkerPermit,
        ) -> Result<PreparedProjection<'a>, String> {
            permit.check()?;
            assert_eq!(resource.text().unwrap(), source);
            Ok(Projection::plain(std::borrow::Cow::Borrowed(source)).into())
        }
        fn poll(&self) -> Option<Effect> {
            if let Some(effect) = self.0.effects.try_lock().ok()?.pop_front() {
                return Some(effect);
            }
            let mut scheduled = self.0.scheduled.try_lock().ok()?;
            if scheduled
                .as_ref()
                .is_some_and(|(due, _)| *due <= std::time::Instant::now())
            {
                return scheduled.take().map(|(_, effect)| effect);
            }
            None
        }
        fn due(&self) -> Option<std::time::Instant> {
            self.0
                .scheduled
                .try_lock()
                .ok()?
                .as_ref()
                .map(|(due, _)| *due)
        }
        fn suspend(&self) {
            self.0.suspended.fetch_add(1, Ordering::Relaxed);
        }
        fn resume(&self) {
            self.0.resumed.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Drop for TestProvider {
        fn drop(&mut self) {
            self.0.dropped.store(true, Ordering::Release);
        }
    }
    pub(crate) static MODE: MajorMode = MajorMode {
        name: crate::tui::keymap::Name::core("test-preparation-mode"),
        parent: Some(&super::super::ORG_MODE),
        preparation: Some(&Factory),
        ..MajorMode::BASE
    };
    pub(crate) static DERIVED: MajorMode = MajorMode {
        name: crate::tui::keymap::Name::core("test-derived-mode"),
        parent: Some(&MODE),
        ..MajorMode::BASE
    };
    #[test]
    fn runtime_scheduler_hot_paths_do_not_allocate() {
        use std::{borrow::Cow, time::Duration};
        let runtime = DERIVED.create_runtime(Path::new("runtime-allocation.org"));
        let fixture = fixture(Path::new("runtime-allocation.org"));
        let resource = ResourceData::new(b"* Prebuilt content\n".to_vec(), None);
        let content = Content {
            resource,
            projection: Projection::plain(Cow::Owned("* Prebuilt content\n".to_owned())),
            diagnostics: vec!["Prebuilt diagnostic".to_owned()].into(),
        };
        // Build the future deadline and all owned payloads before measurement.
        fixture.schedule(Duration::from_secs(60), content.clone());
        let (_, idle_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(runtime.poll().is_none());
                assert!(runtime.due().is_some());
                let older = runtime.0.context.request();
                assert!(runtime.0.context.current(older));
                let current = runtime.0.context.request();
                assert!(!runtime.0.context.current(older));
                assert!(runtime.0.context.current(current));
            }
        });
        assert_eq!(idle_allocations, 0);

        let old_activation = fixture.generation();
        runtime.suspend();
        runtime.activate();
        let superseded = fixture.generation();
        let current = fixture.generation();
        for index in 0..33 {
            let stale = if index % 2 == 0 {
                old_activation
            } else {
                superseded
            };
            fixture.send(stale, Ok(content.clone()));
        }
        fixture.send(current, Ok(content));
        // More than one bounded drain checks the wake path too. Accepted
        // content is moved out of the queue, not constructed or cloned here.
        let (accepted, drain_allocations) = crate::alloc_count::count_allocations(|| {
            let mut accepted = None;
            for _ in 0..8 {
                if let Some(update) = runtime.poll() {
                    update.acknowledge();
                    assert!(accepted.is_none());
                    accepted = Some(update);
                }
                assert!(runtime.due().is_some());
            }
            accepted
        });
        assert_eq!(drain_allocations, 0);
        let accepted = accepted.expect("current effect survives stale effects");
        // Retrying a delivered effect clones only its immutable payload backing.
        let retry_ticket = fixture.generation();
        fixture.send(
            retry_ticket,
            Ok((*accepted.content.as_ref().unwrap()).as_ref().clone()),
        );
        let retry = runtime.poll().unwrap();
        let (_, retry_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let repeated = runtime.poll().unwrap();
                assert!(Arc::ptr_eq(
                    retry.content.as_ref().unwrap(),
                    repeated.content.as_ref().unwrap()
                ));
            }
        });
        assert_eq!(retry_allocations, 0);
        retry.acknowledge();
        let (_, applicability_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(retry.applicable(&runtime));
                assert!(runtime.poll().is_none());
                assert!(runtime.due().is_some());
            }
        });
        assert_eq!(applicability_allocations, 0);
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::Diagnostics;
    #[test]
    fn immutable_diagnostics_report_once_without_warm_allocations() {
        let messages: Diagnostics = vec!["Problem\u{1b} in prepared input".into()].into();
        let peer = messages.clone();
        assert!(!messages[0].contains('\u{1b}'));
        assert_eq!(peer.claim().unwrap().len(), 1);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(messages.claim().is_none());
                assert!(Diagnostics::default().claim().is_none());
                assert_eq!(messages.len(), 1);
            }
        });
        assert_eq!(allocations, 0);
    }
}
