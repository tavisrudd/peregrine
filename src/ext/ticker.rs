//! The epoch ticker: one thread per runtime engine that advances the
//! engine's epoch every [`TICK`] while a guest call is in flight, and parks
//! with no timeout while none is, so an idle session never wakes for it.
//!
//! Protocol:
//! - The thread publishes its handle before [`Ticker::start`] returns, so
//!   the first guard always finds a thread to unpark.
//! - A [`Ticking`] guard raises the in-flight count and, when it raised it
//!   from zero, unparks the thread; the count is published before the
//!   unpark. Its drop lowers the count.
//! - The thread decides on predicates, never on having been woken: stopped
//!   means return; a zero count, read again just before parking, means
//!   park, then decide again (a spurious wakeup costs one recheck);
//!   otherwise it waits one tick, rechecks both, and only then advances the
//!   epoch.
//! - Dropping the ticker sets the stop flag, then unparks. Nothing ever joins
//!   the thread or waits for it.
//!
//! The thread's state holds a clone of the engine and nothing of the host,
//! so no cycle keeps either alive.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, OnceLock};
use std::thread::Thread;
use std::time::Duration;

use pere_ext::wasmtime::Engine;

/// How often the epoch advances while a call runs: the granularity of every
/// guest deadline and cancellation.
pub(crate) const TICK: Duration = Duration::from_millis(1);

/// The ticker's decision points, where a test can hold the thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// The count read zero; the thread is about to park.
    BeforePark,
    /// One tick's wait ended; the thread is about to recheck and tick.
    AfterWait,
}

#[cfg(test)]
pub(super) type Hook = Arc<dyn Fn(Step) + Send + Sync>;

struct Shared {
    engine: Engine,
    in_flight: AtomicUsize,
    stop: AtomicBool,
    /// Set by the thread itself before [`Ticker::start`] returns.
    thread: OnceLock<Thread>,
    /// Epoch increments made, and whether the thread is parked (or about to
    /// park): read by tests and the measurements.
    ticks: AtomicU64,
    parked: AtomicBool,
    #[cfg(test)]
    exited: AtomicBool,
    #[cfg(test)]
    hook: Option<Hook>,
}

impl Shared {
    #[cfg(test)]
    fn step(&self, step: Step) {
        if let Some(hook) = &self.hook {
            hook(step);
        }
    }

    #[cfg(not(test))]
    fn step(&self, _: Step) {}

    fn unpark(&self) {
        self.thread
            .get()
            .expect("the ticker thread publishes its handle before start returns")
            .unpark();
    }

    fn run(&self) {
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                self.parked.store(true, Ordering::SeqCst);
                self.step(Step::BeforePark);
                // Read the predicates again just before parking: a guard
                // armed after this read leaves the park token set, so the
                // park returns at once. Re-reading also keeps the protocol
                // correct if anything else on this thread consumed the token
                // since the first read (the test hook blocks on a channel).
                if !self.stop.load(Ordering::SeqCst) && self.in_flight.load(Ordering::SeqCst) == 0 {
                    std::thread::park();
                }
                self.parked.store(false, Ordering::SeqCst);
                continue;
            }
            std::thread::sleep(TICK);
            self.step(Step::AfterWait);
            if self.stop.load(Ordering::SeqCst) || self.in_flight.load(Ordering::SeqCst) == 0 {
                continue;
            }
            self.engine.increment_epoch();
            self.ticks.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The engine's epoch ticker. Owned by the host; dropping it ends the
/// thread without waiting for it.
pub(crate) struct Ticker {
    shared: Arc<Shared>,
}

/// Holds the ticker running for one guest call, from before instantiation
/// until the call returns.
pub(crate) struct Ticking {
    shared: Arc<Shared>,
}

impl Ticker {
    /// Start the ticker thread, parked. Waits for the thread to publish its
    /// handle; the host starts the ticker inside the worker job that creates
    /// the engine, never on the UI thread.
    pub(crate) fn start(engine: Engine) -> Self {
        Self::start_inner(
            engine,
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn start_with_hook(engine: Engine, hook: Hook) -> Self {
        Self::start_inner(engine, Some(hook))
    }

    fn start_inner(engine: Engine, #[cfg(test)] hook: Option<Hook>) -> Self {
        let shared = Arc::new(Shared {
            engine,
            in_flight: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            thread: OnceLock::new(),
            ticks: AtomicU64::new(0),
            parked: AtomicBool::new(false),
            #[cfg(test)]
            exited: AtomicBool::new(false),
            #[cfg(test)]
            hook,
        });
        let started = Arc::new(Barrier::new(2));
        let thread_shared = Arc::clone(&shared);
        let thread_started = Arc::clone(&started);
        crate::worker::spawn_dedicated("pere-ext-epoch", move || {
            let _ = thread_shared.thread.set(std::thread::current());
            thread_started.wait();
            drop(thread_started);
            thread_shared.run();
            #[cfg(test)]
            thread_shared.exited.store(true, Ordering::SeqCst);
        });
        started.wait();
        Self { shared }
    }

    /// Keep the epoch advancing until the guard drops.
    pub(crate) fn arm(&self) -> Ticking {
        if self.shared.in_flight.fetch_add(1, Ordering::SeqCst) == 0 {
            self.shared.unpark();
        }
        Ticking {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Epoch increments so far.
    #[cfg(test)]
    pub(crate) fn ticks(&self) -> u64 {
        self.shared.ticks.load(Ordering::Relaxed)
    }

    /// Whether the thread is parked, or about to park, with nothing in
    /// flight.
    #[cfg(test)]
    pub(crate) fn parked(&self) -> bool {
        self.shared.parked.load(Ordering::SeqCst)
    }

    /// Guest calls in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.shared.in_flight.load(Ordering::SeqCst)
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.unpark();
    }
}

impl Drop for Ticking {
    fn drop(&mut self) {
        self.shared.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
