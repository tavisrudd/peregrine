//! The session's extension host: the runtime engine, created on first use
//! inside a worker job, its epoch ticker, the prepared instance of each
//! installed extension, each namespace's fault state and the report channel.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use pere_ext::wasmtime::Engine;
use pere_ext::wasmtime::component::{InstancePre, Linker};
use pere_ext::{Allocator, Compiler, Kind, Loaded, Mode, Pool, Settings, runtime_engine};

use super::call::{ErrorKind, Guest, GuestError};
use super::ticker::Ticker;
use crate::worker::{UiReceiver, UiSender, WorkerPermit, ui_channel};

/// The settings of every artifact the host runs: components compiled with
/// epoch checks, so the ticker can stop them.
pub(crate) const SETTINGS: Settings =
    Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);

/// Consecutive faults that quarantine an extension for the session.
pub(crate) const QUARANTINE_AFTER: u32 = 3;

/// What the host tells the session, for `*log*`. Each is published once,
/// when it happens; the receiver belongs to whoever drains it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    /// The instance pool could not be reserved; instances are allocated on
    /// demand.
    OnDemandAllocator { reason: String },
    /// A guest fault: one per faulting call.
    Fault(GuestError),
    /// An extension reached [`QUARANTINE_AFTER`] consecutive faults and is
    /// not called again this session.
    Quarantined { namespace: &'static str },
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OnDemandAllocator { reason } => write!(
                f,
                "Extensions: instance pool unavailable, allocating on demand: {reason}"
            ),
            Self::Fault(error) => error.fmt(f),
            Self::Quarantined { namespace } => write!(
                f,
                "Extension {namespace}: quarantined for this session after \
                 {QUARANTINE_AFTER} consecutive faults"
            ),
        }
    }
}

/// What the host has done, counted so a test can prove that a startup does
/// none of it. The three costs that decision-startup keeps off the path to
/// the first frame: creating the Wasmtime engine, reading a manifest and its
/// component, and instantiating a guest.
#[derive(Default)]
pub(crate) struct Activity {
    engines: AtomicUsize,
    manifest_reads: AtomicUsize,
    instances: AtomicUsize,
}

/// A reading of [`Activity`], for the startup guard test.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) engines: usize,
    pub(crate) manifest_reads: usize,
    pub(crate) instances: usize,
}

impl Activity {
    #[cfg(test)]
    pub(crate) fn counts(&self) -> Counts {
        Counts {
            engines: self.engines.load(Ordering::Relaxed),
            manifest_reads: self.manifest_reads.load(Ordering::Relaxed),
            instances: self.instances.load(Ordering::Relaxed),
        }
    }

    pub(super) fn manifest_read(&self) {
        self.manifest_reads.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn instance(&self) {
        self.instances.fetch_add(1, Ordering::Relaxed);
    }

    fn engine(&self) {
        self.engines.fetch_add(1, Ordering::Relaxed);
    }
}

/// One namespace's consecutive faults and its quarantine latch, kept for
/// the whole session and shared by every installation of that namespace.
#[derive(Default)]
pub(crate) struct FaultState(Mutex<Faults>);

#[derive(Default)]
struct Faults {
    consecutive: u32,
    quarantined: bool,
}

impl FaultState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Faults> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn quarantined(&self) -> bool {
        self.lock().quarantined
    }

    /// A success ends a run of faults, unless the latch is already set: a
    /// call admitted before the quarantine and finishing after it never
    /// lifts it.
    pub(crate) fn succeeded(&self) {
        let mut faults = self.lock();
        if !faults.quarantined {
            faults.consecutive = 0;
        }
    }

    /// Count a fault; true when this one set the latch.
    fn faulted(&self) -> bool {
        let mut faults = self.lock();
        faults.consecutive = faults.consecutive.saturating_add(1);
        let latch = !faults.quarantined && faults.consecutive >= QUARANTINE_AFTER;
        faults.quarantined |= latch;
        latch
    }
}

/// An installed extension: its prepared component and its namespace's
/// fault state.
pub(crate) struct Extension {
    pub(crate) namespace: &'static str,
    pub(super) pre: InstancePre<Guest>,
    pub(super) faults: Arc<FaultState>,
}

pub(super) struct Runtime {
    pub(super) engine: Engine,
    pub(super) ticker: Ticker,
}

/// One per session. Constructing it allocates the report channel and
/// nothing else: no engine, no thread.
pub(crate) struct Host {
    pool: Pool,
    runtime: OnceLock<Result<Runtime, String>>,
    extensions: Mutex<HashMap<&'static str, Arc<Extension>>>,
    faults: Mutex<HashMap<&'static str, Arc<FaultState>>>,
    reports: UiSender<Report>,
    reports_ready: Arc<AtomicBool>,
    pub(super) activity: Arc<Activity>,
    #[cfg(test)]
    pub(super) probe: super::tests::Probe,
}

impl Host {
    /// The shared host and the receiver of its reports, which is not `Sync`
    /// and goes to whoever drains it.
    pub(crate) fn new(pool: Pool) -> (Arc<Self>, UiReceiver<Report>) {
        let (reports, receiver) = ui_channel(crate::wake::WORKER_RESULTS);
        let host = Self {
            pool,
            runtime: OnceLock::new(),
            extensions: Mutex::new(HashMap::new()),
            faults: Mutex::new(HashMap::new()),
            reports,
            reports_ready: Arc::new(AtomicBool::new(false)),
            activity: Arc::default(),
            #[cfg(test)]
            probe: super::tests::Probe::default(),
        };
        (Arc::new(host), receiver)
    }

    /// Capture once at construction; idle UI turns never enter the host.
    pub(crate) fn report_signal(&self) -> Arc<AtomicBool> {
        self.reports_ready.clone()
    }

    /// The counters of engine creations, manifest reads and instantiations;
    /// shared so a manifest job can count its reads without the host.
    pub(crate) fn activity(&self) -> Arc<Activity> {
        self.activity.clone()
    }

    pub(super) fn pool(&self) -> Pool {
        self.pool
    }

    /// The runtime engine, created on first use. Needs the worker permit,
    /// which the UI thread never holds: creating a pooled engine maps its
    /// whole reservation and starts the ticker thread.
    pub(crate) fn engine(&self, permit: &WorkerPermit) -> Result<&Engine, String> {
        self.runtime(permit).map(|runtime| &runtime.engine)
    }

    fn runtime(&self, _permit: &WorkerPermit) -> Result<&Runtime, String> {
        self.runtime
            .get_or_init(|| {
                self.activity.engine();
                #[cfg(test)]
                self.probe.engine_created_here();
                let (engine, allocator) = runtime_engine(SETTINGS, self.pool)?;
                if let Allocator::OnDemand { reason } = allocator {
                    self.report(Report::OnDemandAllocator { reason });
                }
                let ticker = Ticker::start(engine.clone());
                Ok(Runtime { engine, ticker })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// This host's runtime if `engine` is its engine: the one identity
    /// check for components to install and for installed extensions to
    /// call. `None` for a host whose engine does not exist yet.
    pub(super) fn runtime_of(&self, engine: &Engine) -> Option<&Runtime> {
        self.runtime
            .get()
            .and_then(|runtime| runtime.as_ref().ok())
            .filter(|runtime| Engine::same(&runtime.engine, engine))
    }

    /// The ticker, once the engine exists.
    #[cfg(test)]
    pub(super) fn ticker(&self) -> Option<&Ticker> {
        self.runtime
            .get()
            .and_then(|runtime| runtime.as_ref().ok())
            .map(|runtime| &runtime.ticker)
    }

    /// Prepare `artifact`, compiled with `settings`, as the extension
    /// owning `namespace`, replacing any earlier installation of that
    /// namespace. Only [`SETTINGS`] artifacts run here; anything else is
    /// refused before linking. A quarantined namespace stays quarantined.
    #[cfg(test)]
    pub(crate) fn install(
        &self,
        permit: &WorkerPermit,
        namespace: &'static str,
        settings: Settings,
        artifact: Loaded,
    ) -> Result<Arc<Extension>, GuestError> {
        self.install_checked(permit, namespace, settings, artifact, |_| Ok(()))
    }

    /// Link a private candidate, validate it, then publish it. A failed
    /// validation cannot replace a previous installation or expose the
    /// candidate through `extension`.
    pub(super) fn install_checked(
        &self,
        permit: &WorkerPermit,
        namespace: &'static str,
        settings: Settings,
        artifact: Loaded,
        validate: impl FnOnce(&Extension) -> Result<(), GuestError>,
    ) -> Result<Arc<Extension>, GuestError> {
        let error = |kind| GuestError {
            namespace,
            call: "install",
            kind,
            timing: None,
        };
        if settings != SETTINGS {
            return Err(error(ErrorKind::Refused(format!(
                "compiled as {}, the host runs only {}",
                settings.encode(),
                SETTINGS.encode()
            ))));
        }
        let Loaded::Component(component) = artifact else {
            return Err(error(ErrorKind::Refused(
                "a core module, the host runs only components".to_owned(),
            )));
        };
        self.engine(permit).map_err(|e| error(ErrorKind::Host(e)))?;
        let Some(runtime) = self.runtime_of(component.engine()) else {
            return Err(error(ErrorKind::Host(
                "loaded into another engine".to_owned(),
            )));
        };
        let engine = &runtime.engine;
        let pre = Linker::<Guest>::new(engine)
            .instantiate_pre(&component)
            .map_err(|e| error(ErrorKind::Host(format!("{e:#}"))))?;
        let faults = Arc::clone(
            self.faults
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(namespace)
                .or_default(),
        );
        let extension = Arc::new(Extension {
            namespace,
            pre,
            faults,
        });
        validate(&extension)?;
        permit.check().map_err(|_| {
            error(if permit.cancelled() {
                ErrorKind::Cancelled
            } else {
                ErrorKind::Deadline
            })
        })?;
        self.extensions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(namespace, Arc::clone(&extension));
        Ok(extension)
    }

    /// The installed extension owning `namespace`.
    pub(crate) fn installed_extension(&self, namespace: &str) -> Option<Arc<Extension>> {
        self.extensions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(namespace)
            .cloned()
    }

    /// Report a fault, count it and, when it sets the quarantine latch,
    /// report that too.
    pub(super) fn fault(&self, extension: &Extension, error: &GuestError) {
        self.report(Report::Fault(error.clone()));
        if extension.faults.faulted() {
            self.report(Report::Quarantined {
                namespace: extension.namespace,
            });
        }
    }

    fn report(&self, report: Report) {
        // A dropped receiver means no one drains reports any more; the
        // session is ending.
        let _ = self.reports.publish_with(report, || {
            self.reports_ready.store(true, Ordering::Release);
        });
    }
}
