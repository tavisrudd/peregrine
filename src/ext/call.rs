//! The guest-call wrapper: the one way guest code runs. Every capability and
//! command calls through [`Host::call`], which admits the call, keeps the
//! epoch ticker running for it, enforces its deadline and memory limit, maps
//! how it ended to a typed error, reports faults and records the call as a
//! worker task.

use std::fmt;
use std::time::{Duration, Instant};

use pere_ext::wasmtime::component::Instance;
use pere_ext::wasmtime::{self, ResourceLimiter, Store, Trap, UpdateDeadline};

use super::host::{Extension, Host, Runtime};
use crate::worker::{ExtensionTask, WorkerPermit};

/// The worker-task name of a guest call; the extension and the call are its
/// attributes.
const TASK: &str = "Extension call";

/// When a call must end besides cancellation, which always ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Policy {
    /// The job's own deadline.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "C1115 activates the permit-budgeted outline capability"
        )
    )]
    Permit,
    /// At most this long from the start of the call, and never past the
    /// job's deadline.
    Budget(Duration),
}

/// Why the host stopped a guest at the operation where it stopped: returned
/// from the epoch callback or the memory limiter as the error itself, so
/// Wasmtime unwinds the guest with this value and nothing is remembered
/// elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopKind {
    Deadline,
    Cancelled,
    MemoryLimit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stop {
    kind: StopKind,
    at: Instant,
}
impl Stop {
    fn new(kind: StopKind) -> Self {
        Self {
            kind,
            at: Instant::now(),
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            StopKind::Deadline => "deadline passed",
            StopKind::Cancelled => "cancelled",
            StopKind::MemoryLimit => "memory limit reached",
        })
    }
}

impl std::error::Error for Stop {}

/// How a guest call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// The call ran past its effective deadline.
    Deadline,
    /// The job was cancelled or dropped: superseded work, not a fault.
    Cancelled,
    /// The guest asked for more memory than its limit.
    MemoryLimit,
    /// The guest trapped: a panic is `UnreachableCodeReached`, runaway
    /// recursion `StackOverflow`.
    Trap(Trap),
    /// The extension is quarantined for the rest of the session.
    Quarantined,
    /// The artifact cannot run here (settings that the epoch cannot
    /// interrupt, or a core module).
    Refused(String),
    /// The host failed: the pool is exhausted, the engine could not be made,
    /// or linking or instantiation failed without a trap.
    Host(String),
}

impl ErrorKind {
    /// Whether this is the guest's fault: reported once and counted towards
    /// quarantine.
    pub(crate) fn is_fault(&self) -> bool {
        matches!(self, Self::Deadline | Self::MemoryLimit | Self::Trap(_))
    }

    fn of(error: &wasmtime::Error) -> Self {
        if let Some(stop) = error.downcast_ref::<Stop>() {
            match stop.kind {
                StopKind::Deadline => Self::Deadline,
                StopKind::Cancelled => Self::Cancelled,
                StopKind::MemoryLimit => Self::MemoryLimit,
            }
        } else if let Some(trap) = error.downcast_ref::<Trap>() {
            Self::Trap(*trap)
        } else {
            Self::Host(format!("{error:#}"))
        }
    }
}

/// A failed guest call, naming the extension and what was called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GuestError {
    pub(crate) namespace: &'static str,
    pub(crate) call: &'static str,
    pub(crate) kind: ErrorKind,
    pub(crate) timing: Option<CallTiming>,
}

/// Stop time belongs to the typed fault, independent of later UI collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CallTiming {
    pub(crate) started: Instant,
    pub(crate) deadline: Option<Instant>,
    pub(crate) stopped: Option<Instant>,
}
struct Failure {
    kind: ErrorKind,
    stopped: Option<Instant>,
}
impl Failure {
    fn of(error: &wasmtime::Error) -> Self {
        Self {
            kind: ErrorKind::of(error),
            stopped: error.downcast_ref::<Stop>().map(|stop| stop.at),
        }
    }
}

impl fmt::Display for GuestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Extension {}: {}: ", self.namespace, self.call)?;
        match &self.kind {
            ErrorKind::Deadline => f.write_str("stopped at its deadline"),
            ErrorKind::Cancelled => f.write_str("cancelled"),
            ErrorKind::MemoryLimit => f.write_str("stopped at its memory limit"),
            ErrorKind::Trap(Trap::UnreachableCodeReached) => {
                f.write_str("the guest panicked (unreachable code reached)")
            }
            ErrorKind::Trap(trap) => write!(f, "the guest trapped: {trap}"),
            ErrorKind::Quarantined => f.write_str("not called: quarantined after repeated faults"),
            ErrorKind::Refused(reason) => write!(f, "refused: {reason}"),
            ErrorKind::Host(reason) => write!(f, "host error: {reason}"),
        }
    }
}

/// A store's data: what the host keeps per call.
pub(crate) struct Guest {
    limiter: Limiter,
}

/// Enforces the per-instance memory limit by stopping the guest at the
/// growth that passes it. Returning `Ok(false)` instead would only make
/// `memory.grow` fail, which a guest may ignore and run on.
struct Limiter {
    memory: usize,
}

impl ResourceLimiter for Limiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory {
            Err(wasmtime::Error::new(Stop::new(StopKind::MemoryLimit)))
        } else {
            Ok(true)
        }
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        // Tables stay within the pool's per-table limit.
        Ok(true)
    }
}

/// Where a test can hold a call: the name of the call it holds, and the
/// point.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    /// Before admission reads the quarantine latch.
    Admission,
    /// After the guest returned, before the outcome is counted.
    Accounting,
}

impl Host {
    /// Call guest code of `extension`: create a fresh instance from its
    /// cached `InstancePre` and run `body` on it, which makes the typed
    /// export call. Admission comes first and instantiates nothing when it
    /// refuses: a quarantined extension, a cancelled job or a passed
    /// deadline. The epoch ticker runs from before instantiation until the
    /// call returns.
    ///
    /// The effective deadline is the job's deadline under [`Policy::Permit`],
    /// and the earlier of that and the call's budget under
    /// [`Policy::Budget`]; cancellation always ends the call. Each epoch tick
    /// asks the job's permit ([`WorkerPermit::current`]), so call this only
    /// from inside the job whose permit it is given.
    ///
    /// A fault (a deadline, the memory limit, a trap) publishes one report
    /// and counts towards quarantine; the caller keeps its previous
    /// complete result.
    pub(crate) fn call<R>(
        &self,
        permit: &WorkerPermit,
        extension: &Extension,
        call: &'static str,
        policy: Policy,
        body: impl FnOnce(&mut Store<Guest>, &Instance) -> wasmtime::Result<R>,
    ) -> Result<R, GuestError> {
        let error = |kind| GuestError {
            namespace: extension.namespace,
            call,
            kind,
            timing: None,
        };
        #[cfg(test)]
        self.hold(Point::Admission, call);
        if extension.faults.quarantined() {
            return Err(error(ErrorKind::Quarantined));
        }
        // An extension runs only on the host that installed it: its store
        // must use the engine this host's ticker advances.
        let Some(runtime) = self.runtime_of(extension.pre.engine()) else {
            return Err(error(ErrorKind::Host(
                "installed on another host".to_owned(),
            )));
        };
        let start = Instant::now();
        let deadline = match policy {
            Policy::Permit => permit.deadline(),
            Policy::Budget(budget) => {
                let budget = start + budget;
                Some(permit.deadline().map_or(budget, |job| job.min(budget)))
            }
        };
        if permit.cancelled() {
            return Err(error(ErrorKind::Cancelled));
        }
        if deadline.is_some_and(|deadline| start >= deadline) {
            return Err(error(ErrorKind::Deadline));
        }
        let task = ExtensionTask {
            namespace: extension.namespace,
            call,
        };
        let mut outcome = None;
        let traced = permit.trace_extension_task(TASK, task, || {
            let result = self.run(runtime, extension, deadline, body);
            let status = match &result {
                Ok(_) => Ok(()),
                Err(failure) => Err(error(failure.kind.clone()).to_string()),
            };
            outcome = Some(result);
            status
        });
        let result = match outcome {
            Some(result) => result,
            // The task helper's own entry check refused: the job was
            // cancelled or passed its deadline after admission.
            None => {
                debug_assert!(traced.is_err());
                return Err(error(if permit.cancelled() {
                    ErrorKind::Cancelled
                } else {
                    ErrorKind::Deadline
                }));
            }
        };
        #[cfg(test)]
        self.hold(Point::Accounting, call);
        match result {
            Ok(value) => {
                extension.faults.succeeded();
                Ok(value)
            }
            Err(failure) => {
                let mut error = error(failure.kind);
                error.timing = Some(CallTiming {
                    started: start,
                    deadline,
                    stopped: failure.stopped,
                });
                if error.kind.is_fault() {
                    self.fault(extension, &error);
                }
                Err(error)
            }
        }
    }

    /// Instantiate and run on `runtime`, the extension's own, with its
    /// ticker armed throughout.
    fn run<R>(
        &self,
        runtime: &Runtime,
        extension: &Extension,
        deadline: Option<Instant>,
        body: impl FnOnce(&mut Store<Guest>, &Instance) -> wasmtime::Result<R>,
    ) -> Result<R, Failure> {
        let _ticking = runtime.ticker.arm();
        let mut store = Store::new(
            &runtime.engine,
            Guest {
                limiter: Limiter {
                    memory: self.pool().memory,
                },
            },
        );
        store.limiter(|guest| &mut guest.limiter);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(move |_| {
            let live = WorkerPermit::current().filter(|permit| !permit.cancelled());
            if live.is_none() {
                Err(wasmtime::Error::new(Stop::new(StopKind::Cancelled)))
            } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                Err(wasmtime::Error::new(Stop::new(StopKind::Deadline)))
            } else {
                Ok(UpdateDeadline::Continue(1))
            }
        });
        #[cfg(test)]
        self.counted_instance();
        let instance = extension
            .pre
            .instantiate(&mut store)
            .map_err(|e| Failure::of(&e))?;
        body(&mut store, &instance).map_err(|e| Failure::of(&e))
    }
}
