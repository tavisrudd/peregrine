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
    pub(crate) polls: AtomicU64,
    pub(crate) due_queries: AtomicU64,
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
    fn create(&self, _: &'static MajorMode, path: &Path, context: Context) -> Box<dyn Provider> {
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
            polls: AtomicU64::new(0),
            due_queries: AtomicU64::new(0),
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
        self.0.polls.fetch_add(1, Ordering::Relaxed);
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
        self.0.due_queries.fetch_add(1, Ordering::Relaxed);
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
    name: crate::command_name::Name::core("test-preparation-mode"),
    parent: Some(&super::super::ORG_MODE),
    capabilities: pere_core::capabilities![
        dyn super::Preparation => &Factory,
    ],
    ..MajorMode::BASE
};
pub(crate) static DERIVED: MajorMode = MajorMode {
    name: crate::command_name::Name::core("test-derived-mode"),
    parent: Some(&MODE),
    ..MajorMode::BASE
};
#[test]
fn runtime_scheduler_hot_paths_do_not_allocate() {
    use std::{borrow::Cow, time::Duration};
    let runtime = DERIVED.create_runtime(
        Path::new("runtime-allocation.org"),
        &crate::test_fixtures::catalog(),
    );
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
