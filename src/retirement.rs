//! Deferred destruction of bulk values.
use crate::worker::{WorkerJob, WorkerPermit};
#[cfg(test)]
use std::time::Duration;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
};

const RETIRE_GROUP_LIMIT: usize = 16;

#[derive(Default)]
pub(crate) struct RetirementBatch {
    state: Mutex<RetirementBatchState>,
    #[cfg(test)]
    pub(crate) before_idle: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct RetirementBatchState {
    running: bool,
    values: VecDeque<Box<dyn Send>>,
}

#[cfg(test)]
thread_local! {
    static TEST_RETIREMENT_BATCH: std::cell::RefCell<Option<Arc<RetirementBatch>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_RETIREMENT_CONTENTION: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

impl RetirementBatch {
    pub(crate) fn enqueue(self: &Arc<Self>, value: impl Send + 'static) {
        #[cfg(test)]
        let mut state = if let Some(sender) = TEST_RETIREMENT_CONTENTION.take() {
            match self.state.try_lock() {
                Ok(state) => state,
                Err(std::sync::TryLockError::WouldBlock) => {
                    sender.send(()).unwrap();
                    self.state.lock().unwrap_or_else(|e| e.into_inner())
                }
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            }
        } else {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        };
        #[cfg(not(test))]
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.values.push_back(Box::new(value));
        if state.running {
            return;
        }
        state.running = true;
        drop(state);
        // A rejected pool submission drops its closure, and with it this
        // guard, on the submitter, as the original retirement path did; a
        // panicking drain drops it on the worker. Either way the guard frees
        // the queued values and leaves later enqueues free to start a new
        // drain. A drain that reaches idle dismisses it.
        let drain = std::mem::DropGuard::new(Arc::clone(self), |batch| batch.abandon());
        drop(WorkerJob::spawn("entry-retire", move |_| {
            drain.drain();
            std::mem::DropGuard::dismiss(drain);
            Ok(())
        }));
    }

    /// Releases queued values in groups until the queue is empty, then
    /// marks the drain idle under the same lock as enqueue.
    pub(crate) fn drain(&self) {
        loop {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.values.is_empty() {
                #[cfg(test)]
                if let Some(hook) = self.before_idle.lock().unwrap().take() {
                    hook();
                }
                state.running = false;
                return;
            }
            let count = state.values.len().min(RETIRE_GROUP_LIMIT);
            let group: Vec<_> = state.values.drain(..count).collect();
            drop(state);
            drop(group);
        }
    }

    /// Marks the drain idle and releases queued values outside the lock.
    pub(crate) fn abandon(&self) {
        let values = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.running = false;
            std::mem::take(&mut state.values)
        };
        drop(values);
    }
}

// Retired projections and the final discovery owner release their bulk storage
// on workers, including cancellation and stale-result paths.
pub(crate) fn retire<T: Send + 'static>(value: T) {
    if WorkerPermit::current().is_some() {
        drop(value);
        return;
    }
    #[cfg(test)]
    if let Some(batch) = TEST_RETIREMENT_BATCH.with(|batch| batch.borrow().clone()) {
        batch.enqueue(value);
        return;
    }
    static BATCH: OnceLock<Arc<RetirementBatch>> = OnceLock::new();
    BATCH
        .get_or_init(|| Arc::new(RetirementBatch::default()))
        .enqueue(value);
}

#[cfg(test)]
pub(crate) fn retirement_submission_burst(check: impl FnOnce()) {
    struct Probe(std::sync::mpsc::Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(WorkerPermit::current().is_some()).unwrap();
        }
    }
    struct Held {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl Drop for Held {
        fn drop(&mut self) {
            self.entered.send(()).unwrap();
            self.release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
    }
    let batch = Arc::new(RetirementBatch::default());
    TEST_RETIREMENT_BATCH.set(Some(batch));
    let _override = std::mem::DropGuard::new((), |()| {
        TEST_RETIREMENT_BATCH.take();
    });
    let (entered, started) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    retire(Held {
        entered,
        release: held,
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let (send, received) = std::sync::mpsc::channel();
    for _ in 0..40 {
        retire(Probe(send.clone()));
    }
    retire((vec![0_u8; 1024 * 1024], Probe(send)));
    check();
    release.send(()).unwrap();
    for _ in 0..41 {
        assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
    }
}

#[derive(Default)]
struct RetirementOptions<'a> {
    owner: Option<&'a mut Vec<WorkerJob<()>>>,
    #[cfg(test)]
    gate: Option<Box<dyn FnOnce() + Send>>,
}

fn retire_with_options<T: Send + 'static>(value: T, options: RetirementOptions<'_>) {
    let owned = options.owner.is_some();
    if !owned && WorkerPermit::current().is_some() {
        drop(value);
        return;
    }
    let work = move |permit: &WorkerPermit| {
        #[cfg(test)]
        if let Some(gate) = options.gate {
            gate();
        }
        if owned && permit.cancelled() {
            // Only an owner's shutdown skips pending destruction. Once a Rust
            // destructor starts it runs normally; the UI never joins it.
            std::mem::forget(value);
        } else {
            drop(value);
        }
        Ok(())
    };
    if let Some(owner) = options.owner {
        // Disposal must survive any finite open deadline, including time spent
        // waiting to run. Its owner alone decides when shutdown cancels it.
        owner.push(WorkerJob::spawn_service("entry-retire", work));
    } else {
        drop(WorkerJob::spawn("entry-retire", work));
    }
}

/// The shared retirement path with an optional successful-presentation fence.
/// Pending values are unreachable UI state; shutdown may abandon them rather
/// than destroy them synchronously when no replacement frame can be presented.
#[derive(Default)]
pub(crate) struct Retirement<T: Default + Send + 'static> {
    pending: Option<T>,
    pub(crate) jobs: Vec<WorkerJob<()>>,
    #[cfg(test)]
    pub(crate) gate: Option<Box<dyn FnOnce() + Send>>,
}
impl<T: Default + Send + 'static> Retirement<T> {
    pub(crate) fn pending(&mut self) -> &mut T {
        self.pending.get_or_insert_with(T::default)
    }

    pub(crate) fn after_present(&mut self) {
        self.jobs.retain(|job| job.poll().is_none());
        if let Some(value) = self.pending.take() {
            retire_with_options(
                value,
                RetirementOptions {
                    owner: Some(&mut self.jobs),
                    #[cfg(test)]
                    gate: self.gate.take(),
                },
            );
        }
    }
}
impl<T: Default + Send + 'static> Drop for Retirement<T> {
    fn drop(&mut self) {
        std::mem::forget(self.pending.take());
        // WorkerJob Drop cancels without joining. No finite deadline owns these
        // jobs, so ordinary presentation polling cannot discard their payloads.
    }
}
/// Bulk values keep worker retirement ownership even while a ready result is
/// queued, cancelled or rejected. Taking a value is reserved for valid adoption.
pub(crate) struct Retired<T: Send + 'static>(pub(crate) Option<T>);
impl<T: Send + 'static> Retired<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Some(value))
    }
    pub(crate) fn into_inner(mut self) -> T {
        self.0.take().expect("live retired value")
    }
}
impl<T: Send + 'static> std::ops::Deref for Retired<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("live retired value")
    }
}
/// A sole owner may update a retired value in place, as a window renders
/// into its own unshared rows.
impl<T: Send + 'static> std::ops::DerefMut for Retired<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("live retired value")
    }
}
impl<T: Send + 'static> Drop for Retired<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            retire(value);
        }
    }
}
