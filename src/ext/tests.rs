use std::sync::{Mutex, OnceLock, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use pere_ext::wasmtime::Trap;
use pere_ext::{
    Compiler, InProcess, Kind, Loaded, Mode, Outcome, Pool, Settings, content_hash, fixture,
    load_bytes,
};

use super::call::{ErrorKind, GuestError, Point, Policy};
use super::host::{Extension, QUARANTINE_AFTER, Report};
use super::*;
use crate::worker::UiReceiver;

mod evidence;

/// Test-only observation and coordination of a host: where the engine was
/// created, how many instances were made, and calls held at a [`Point`].
#[derive(Default)]
pub(super) struct Probe {
    engine_thread: Mutex<Option<ThreadId>>,
    holds: Mutex<Vec<Hold>>,
}

struct Hold {
    point: Point,
    call: &'static str,
    reached: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl Probe {
    pub(super) fn engine_created_here(&self) {
        *self.engine_thread.lock().unwrap() = Some(std::thread::current().id());
    }

    /// Hold the next `call` at `point`: returns a receiver that fires when
    /// it gets there, and the sender that releases it.
    fn hold_at(&self, point: Point, call: &'static str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (reached, reached_receive) = mpsc::channel();
        let (release_send, release) = mpsc::channel();
        self.holds.lock().unwrap().push(Hold {
            point,
            call,
            reached,
            release,
        });
        (reached_receive, release_send)
    }
}

impl Host {
    pub(super) fn hold(&self, point: Point, call: &'static str) {
        let hold = {
            let mut holds = self.probe.holds.lock().unwrap();
            holds
                .iter()
                .position(|hold| hold.point == point && hold.call == call)
                .map(|index| holds.remove(index))
        };
        if let Some(hold) = hold {
            hold.reached.send(()).unwrap();
            hold.release.recv().unwrap();
        }
    }
}

/// A pool with a 1 MiB memory limit, so the growth fixtures reach it fast.
const SMALL: Pool = Pool {
    slots: 16,
    memory: 1 << 20,
};

/// Bounds every wait for an event, so a broken host fails instead of
/// hanging; no assertion depends on it.
const PATIENCE: Duration = Duration::from_secs(60);

/// The call fixture compiled once per test process.
fn calls_artifact() -> &'static [u8] {
    static ARTIFACT: OnceLock<Vec<u8>> = OnceLock::new();
    ARTIFACT.get_or_init(|| {
        InProcess::default()
            .compile(&fixture::calls(), host::SETTINGS)
            .unwrap()
    })
}

pub(super) fn on_worker<T: Send + 'static>(
    work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
) -> T {
    WorkerJob::spawn("Extension test", work)
        .wait_result()
        .unwrap()
}

/// The call fixture installed as `namespace`, on a worker.
fn install(host: &Arc<Host>, namespace: &'static str) -> Arc<Extension> {
    let host = Arc::clone(host);
    on_worker(move |permit| {
        let engine = host.engine(permit)?;
        let loaded = load_bytes(engine, Kind::Component, calls_artifact()).unwrap();
        host.install(permit, namespace, host::SETTINGS, loaded)
            .map_err(|e| e.to_string())
    })
}

fn setup(namespace: &'static str) -> (Arc<Host>, UiReceiver<Report>, Arc<Extension>) {
    let (host, reports) = Host::new(SMALL);
    let extension = install(&host, namespace);
    (host, reports, extension)
}

/// Call fixture export `name` in a job with `deadline`. `noop` answers 7;
/// the others answer nothing.
fn spawn_call(
    host: &Arc<Host>,
    extension: &Arc<Extension>,
    name: &'static str,
    policy: Policy,
    deadline: Duration,
) -> WorkerJob<Result<Option<u32>, GuestError>> {
    let host = Arc::clone(host);
    let extension = Arc::clone(extension);
    WorkerJob::spawn_with_deadline("Extension test call", deadline, move |permit| {
        Ok(
            host.call(permit, &extension, name, policy, |store, instance| {
                if name == "noop" {
                    let noop = instance.get_typed_func::<(), (u32,)>(&mut *store, name)?;
                    Ok(Some(noop.call(&mut *store, ())?.0))
                } else {
                    let call = instance.get_typed_func::<(), ()>(&mut *store, name)?;
                    call.call(&mut *store, ())?;
                    Ok(None)
                }
            }),
        )
    })
}

fn wait<T>(job: &WorkerJob<T>) -> T {
    crate::test_fixtures::poll_until_within(|| job.poll(), "the call", PATIENCE).unwrap()
}

fn call(
    host: &Arc<Host>,
    extension: &Arc<Extension>,
    name: &'static str,
) -> Result<Option<u32>, GuestError> {
    wait(&spawn_call(host, extension, name, Policy::Permit, PATIENCE))
}

fn kind(result: Result<Option<u32>, GuestError>) -> ErrorKind {
    result.unwrap_err().kind
}

/// Wait for `condition`, failing after [`PATIENCE`]; shared with the
/// ticker's tests.
pub(super) fn wait_until(what: &str, condition: impl Fn() -> bool) {
    crate::test_fixtures::poll_until_within(|| condition().then_some(()), what, PATIENCE);
}

fn drain(reports: &UiReceiver<Report>) -> Vec<Report> {
    reports.try_iter().collect()
}

#[test]
fn the_engine_and_instances_are_made_on_workers_only() {
    let (host, _reports) = Host::new(SMALL);
    assert_eq!(*host.probe.engine_thread.lock().unwrap(), None);
    let extension = install(&host, "demo");
    let made_on = host.probe.engine_thread.lock().unwrap().unwrap();
    assert_ne!(made_on, std::thread::current().id());
    assert_eq!(call(&host, &extension, "noop"), Ok(Some(7)));
    assert_eq!(host.activity().counts().instances, 1);
    assert!(host.installed_extension("demo").is_some());
}

/// Positive control for the startup guard: each counter moves when its work
/// happens, so a zero reading at the first frame means something.
#[test]
fn activity_counts_engine_manifest_read_and_instantiation() {
    let (host, _reports) = Host::new(SMALL);
    assert_eq!(host.activity().counts(), host::Counts::default());
    let extension = install(&host, "demo");
    assert_eq!(
        host.activity().counts(),
        host::Counts {
            engines: 1,
            manifest_reads: 0,
            instances: 0
        }
    );
    assert_eq!(call(&host, &extension, "noop"), Ok(Some(7)));
    assert_eq!(host.activity().counts().instances, 1);
    let _ = manifest::on_trigger(
        vec![std::path::PathBuf::from("/nonexistent-extension")],
        crate::test_fixtures::catalog(),
        host.activity(),
    )
    .wait_result();
    assert_eq!(host.activity().counts().manifest_reads, 1);
    assert_eq!(host.activity().counts().engines, 1);
}

#[test]
fn checked_installation_keeps_candidates_private_and_preserves_previous_on_refusal() {
    let (host, _reports, original) = setup("checked");
    on_worker(move |permit| {
        let loaded = load_bytes(host.engine(permit)?, Kind::Component, calls_artifact()).unwrap();
        let result = host.install_checked(permit, "checked", host::SETTINGS, loaded, |candidate| {
            assert!(!std::ptr::eq(candidate, original.as_ref()));
            assert!(Arc::ptr_eq(
                &host.installed_extension("checked").unwrap(),
                &original
            ));
            Err(GuestError {
                namespace: "checked",
                call: "describe",
                kind: ErrorKind::Refused("metadata disagreement".into()),
                timing: None,
            })
        });
        assert!(result.is_err());
        assert!(Arc::ptr_eq(
            &host.installed_extension("checked").unwrap(),
            &original
        ));
        Ok(())
    });
}

#[test]
fn prepare_compiles_misses_off_the_calling_thread() {
    /// Records the thread each compile ran on.
    #[derive(Default)]
    struct Recording {
        inner: InProcess,
        threads: Mutex<Vec<ThreadId>>,
    }
    impl Compile for Recording {
        fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
            self.threads
                .lock()
                .unwrap()
                .push(std::thread::current().id());
            self.inner.compile(wasm, settings)
        }
    }
    let outcomes = |job: &WorkerJob<Vec<Prepared>>| -> Vec<Outcome> {
        job.wait_result()
            .unwrap()
            .into_iter()
            .map(|prepared| match prepared {
                Prepared::Ready { outcome, .. } => outcome,
                Prepared::Declined(reason) | Prepared::Failed(reason) => panic!("{reason}"),
                Prepared::Cancelled => panic!("cancelled"),
            })
            .collect()
    };
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(ArtifactCache::new(dir.path().join("wasm")));
    let recording = Arc::new(Recording::default());
    let compiler: Arc<dyn Compile> = recording.clone();
    let (host, _reports) = Host::new(SMALL);
    let wasm = fixture::calls();
    let requests = vec![Request {
        settings: host::SETTINGS,
        content: content_hash(&wasm),
        wasm: wasm.as_slice().into(),
    }];
    let prepare = || {
        prepare(
            host.clone(),
            cache.clone(),
            compiler.clone(),
            requests.clone(),
        )
    };
    std::assert_matches!(outcomes(&prepare())[..], [Outcome::Compiled { .. }]);
    assert_eq!(outcomes(&prepare()), [Outcome::Hit]);
    let threads = recording.threads.lock().unwrap();
    assert_eq!(threads.len(), 1, "a hit compiled again");
    assert_ne!(
        threads[0],
        std::thread::current().id(),
        "compiled on the calling thread"
    );
    // Prepared on the host's own engine, so it installs and runs.
    let artifact = match prepare().wait_result().unwrap().pop().unwrap() {
        Prepared::Ready { artifact, .. } => artifact,
        _ => panic!("not ready"),
    };
    let installed = Arc::clone(&host);
    let extension = on_worker(move |permit| {
        installed
            .install(permit, "demo", host::SETTINGS, artifact)
            .map_err(|e| e.to_string())
    });
    assert_eq!(call(&host, &extension, "noop"), Ok(Some(7)));
}

#[test]
#[cfg(target_os = "linux")]
fn the_compile_pool_runs_at_the_worker_pools_low_priority() {
    let pool = compile_pool();
    let low = pool.install(crate::worker::has_low_priority).unwrap();
    assert!(low, "a compile pool thread kept the caller's priority");
}

#[test]
fn prepare_ends_with_an_eviction_pass() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("wasm");
    // An entry another engine (another Wasmtime version, say) left unused
    // for a week and a day.
    let stale_dir = root.join("deadline-cranelift-component-000000000000");
    std::fs::create_dir_all(&stale_dir).unwrap();
    let stale = stale_dir.join(format!("{}.cwasm", content_hash(b"stale")));
    std::fs::write(&stale, b"artifact").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60))
        .unwrap();
    let cache = Arc::new(ArtifactCache::new(root.clone()));
    let (host, _reports) = Host::new(SMALL);
    let wasm = fixture::calls();
    let request = Request {
        settings: host::SETTINGS,
        content: content_hash(&wasm),
        wasm: wasm.as_slice().into(),
    };
    let prepared = prepare(host, cache.clone(), compiler(), vec![request.clone()])
        .wait_result()
        .unwrap();
    std::assert_matches!(prepared[..], [Prepared::Ready { .. }]);
    assert!(!stale_dir.exists(), "the stale engine's entry was kept");
    let entry = cache.entry(request.settings, &request.content).unwrap();
    assert!(entry.artifact.exists(), "the pass removed the fresh entry");
}

#[test]
fn a_host_refuses_an_extension_installed_on_another_host() {
    let (owner, _owner_reports, extension) = setup("demo");
    let foreign = |host: &Arc<Host>| {
        let error = call(host, &extension, "noop").unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::Host("installed on another host".to_owned())
        );
        assert_eq!(host.activity().counts().instances, 0);
    };
    // A cold host has no engine: it refuses without making one.
    let (cold, cold_reports) = Host::new(SMALL);
    foreign(&cold);
    assert!(cold.ticker().is_none());
    assert_eq!(*cold.probe.engine_thread.lock().unwrap(), None);
    // An initialized host has its own engine and ticker.
    let (warm, warm_reports) = Host::new(SMALL);
    install(&warm, "other");
    foreign(&warm);
    assert_eq!(warm.ticker().unwrap().in_flight(), 0);
    // Not guest faults: nothing is reported or counted.
    assert_eq!(drain(&cold_reports), []);
    assert_eq!(drain(&warm_reports), []);
    assert!(!extension.faults.quarantined());
    assert_eq!(call(&owner, &extension, "noop"), Ok(Some(7)));
}

#[test]
fn only_interruptible_components_are_installed() {
    let (host, _reports) = Host::new(SMALL);
    let installed = Arc::clone(&host);
    let refusals = on_worker(move |permit| {
        let engine = installed.engine(permit)?;
        let loaded = || load_bytes(engine, Kind::Component, calls_artifact()).unwrap();
        let free = Settings::new(Mode::Free, Compiler::Cranelift, Kind::Component);
        let module = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Module);
        let core = load_bytes(
            engine,
            Kind::Module,
            &InProcess::default()
                .compile(&fixture::module(b"core", None), module)
                .unwrap(),
        )
        .unwrap();
        std::assert_matches!(core, Loaded::Module(_));
        Ok([
            installed.install(permit, "free", free, loaded()).err(),
            installed.install(permit, "module", module, loaded()).err(),
            installed
                .install(permit, "core", host::SETTINGS, core)
                .err(),
        ])
    });
    for refusal in refusals {
        std::assert_matches!(refusal.unwrap().kind, ErrorKind::Refused(_));
    }
    assert!(host.installed_extension("free").is_none());
    assert_eq!(host.activity().counts().instances, 0);
}

#[test]
fn a_runaway_guest_ends_at_its_job_deadline() {
    let (host, reports, extension) = setup("demo");
    let job = spawn_call(
        &host,
        &extension,
        "spin",
        Policy::Permit,
        Duration::from_millis(30),
    );
    let error = wait(&job).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Deadline);
    assert_eq!(drain(&reports), [Report::Fault(error)]);
}

#[test]
fn the_earlier_of_budget_and_job_deadline_ends_the_call() {
    let (host, _reports, extension) = setup("demo");
    let short = Duration::from_millis(20);
    // A short budget inside a long job, and a short job with a budget that
    // would outlast the test's patience: both end with the deadline.
    for (budget, job) in [(short, PATIENCE * 2), (PATIENCE * 2, short)] {
        let job = spawn_call(&host, &extension, "spin", Policy::Budget(budget), job);
        assert_eq!(kind(wait(&job)), ErrorKind::Deadline);
    }
}

#[test]
fn admission_refuses_cancelled_and_expired_calls_without_instantiating() {
    let (host, reports, extension) = setup("demo");
    // A job already past its deadline, and a zero budget.
    let expired = spawn_call(&host, &extension, "noop", Policy::Permit, Duration::ZERO);
    assert_eq!(kind(wait(&expired)), ErrorKind::Deadline);
    let zero = spawn_call(
        &host,
        &extension,
        "noop",
        Policy::Budget(Duration::ZERO),
        PATIENCE,
    );
    assert_eq!(kind(wait(&zero)), ErrorKind::Deadline);
    // A job cancelled before its call is admitted.
    let (reached, release) = host.probe.hold_at(Point::Admission, "noop");
    let cancelled = spawn_call(&host, &extension, "noop", Policy::Permit, PATIENCE);
    reached.recv_timeout(PATIENCE).unwrap();
    cancelled.cancel();
    release.send(()).unwrap();
    assert_eq!(kind(cancelled.wait_result().unwrap()), ErrorKind::Cancelled);
    assert_eq!(host.activity().counts().instances, 0);
    // Refusals at admission are not faults.
    assert_eq!(drain(&reports), []);
}

#[test]
fn cancelling_or_dropping_the_job_stops_a_running_guest() {
    let (host, reports, extension) = setup("demo");
    let ticker = || host.ticker().unwrap();
    let job = spawn_call(&host, &extension, "spin", Policy::Permit, PATIENCE);
    wait_until("the call is in flight", || ticker().in_flight() == 1);
    job.cancel();
    assert_eq!(kind(job.wait_result().unwrap()), ErrorKind::Cancelled);
    let dropped = spawn_call(&host, &extension, "spin", Policy::Permit, PATIENCE);
    wait_until("the call is in flight", || ticker().in_flight() == 1);
    drop(dropped);
    wait_until("the call ended", || ticker().in_flight() == 0);
    wait_until("the ticker parked", || ticker().parked());
    // Superseded work is not a fault.
    assert_eq!(drain(&reports), []);
    assert_eq!(call(&host, &extension, "noop"), Ok(Some(7)));
}

#[test]
fn memory_limit_and_traps_are_typed_and_reported_once() {
    let (host, reports) = Host::new(SMALL);
    for (namespace, name, expected) in [
        ("grow", "grow", ErrorKind::MemoryLimit),
        ("ignoring", "grow-ignoring", ErrorKind::MemoryLimit),
        (
            "panic",
            "panic",
            ErrorKind::Trap(Trap::UnreachableCodeReached),
        ),
        ("recurse", "recurse", ErrorKind::Trap(Trap::StackOverflow)),
    ] {
        let extension = install(&host, namespace);
        let error = call(&host, &extension, name).unwrap_err();
        assert_eq!(error.kind, expected, "{name}");
        assert_eq!(drain(&reports), [Report::Fault(error.clone())]);
        let text = error.to_string();
        assert!(
            text.starts_with(&format!("Extension {namespace}: {name}: ")),
            "{text}"
        );
        // One fault does not quarantine: the extension still runs.
        assert_eq!(call(&host, &extension, "noop"), Ok(Some(7)));
    }
}

#[test]
fn repeated_faults_quarantine_the_namespace_for_the_session() {
    let (host, reports, extension) = setup("demo");
    // A success between faults resets the run.
    for name in ["panic", "panic", "noop", "panic", "panic"] {
        let _ = call(&host, &extension, name);
    }
    assert!(!extension.faults.quarantined());
    assert!(call(&host, &extension, "panic").is_err());
    let reports = drain(&reports);
    assert_eq!(reports.len(), 6, "{reports:?}");
    assert_eq!(
        reports.last(),
        Some(&Report::Quarantined { namespace: "demo" })
    );
    let instances = host.activity().counts().instances;
    assert_eq!(
        kind(call(&host, &extension, "noop")),
        ErrorKind::Quarantined
    );
    // Reinstalling the namespace does not lift the quarantine.
    let reinstalled = install(&host, "demo");
    assert_eq!(
        kind(call(&host, &reinstalled, "noop")),
        ErrorKind::Quarantined
    );
    assert_eq!(host.activity().counts().instances, instances);
}

#[test]
fn a_late_success_keeps_the_latch_and_held_admission_is_refused() {
    let (host, reports, extension) = setup("demo");
    let (finished, release_success) = host.probe.hold_at(Point::Accounting, "noop");
    let success = spawn_call(&host, &extension, "noop", Policy::Permit, PATIENCE);
    finished.recv_timeout(PATIENCE).unwrap();
    for _ in 0..QUARANTINE_AFTER {
        let _ = call(&host, &extension, "panic");
    }
    assert!(extension.faults.quarantined());
    release_success.send(()).unwrap();
    assert_eq!(wait(&success), Ok(Some(7)));
    assert!(extension.faults.quarantined());

    let (host, _reports, extension) = setup("demo");
    let (admitting, release_admission) = host.probe.hold_at(Point::Admission, "noop");
    let held = spawn_call(&host, &extension, "noop", Policy::Permit, PATIENCE);
    admitting.recv_timeout(PATIENCE).unwrap();
    for _ in 0..QUARANTINE_AFTER {
        let _ = call(&host, &extension, "panic");
    }
    let instances = host.activity().counts().instances;
    release_admission.send(()).unwrap();
    assert_eq!(kind(wait(&held)), ErrorKind::Quarantined);
    assert_eq!(host.activity().counts().instances, instances);
    drop(reports);
}

#[test]
fn a_guest_call_is_a_worker_task_attributed_to_its_extension() {
    use crate::event_trace::{self as trace, AttributeValue, Context, Record};
    if !crate::test_fixtures::run_isolated(
        "ext::tests::a_guest_call_is_a_worker_task_attributed_to_its_extension",
        |_| {},
    ) {
        return;
    }
    let (host, _reports, extension) = setup("demo");
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let context = Context::root(trace::new_event_id());
    let job = {
        let _context = trace::context_guard(context);
        spawn_call(&host, &extension, "noop", Policy::Permit, PATIENCE)
    };
    assert_eq!(wait(&job), Ok(Some(7)));
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    let attributed = |key, expected| {
        records.iter().any(|record| {
            matches!(*record, Record::Attribute {
                context: span, key: k, value: AttributeValue::Text(value)
            } if span.event_id == context.event_id && k == key && value == expected)
        })
    };
    assert!(attributed("pere.task.name", "Extension call"));
    assert!(attributed(crate::worker::TASK_NAMESPACE, "demo"));
    assert!(attributed(crate::worker::TASK_CALL, "noop"));
}
