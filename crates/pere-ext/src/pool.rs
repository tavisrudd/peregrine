//! The compile pool: one private rayon pool that runs every Cranelift
//! compile, so Wasmtime's parallel compilation (`par_iter` over one
//! component's functions) and compiles of several components side by side
//! share one bound on threads. Outside a pool, Wasmtime's `par_iter` would
//! run on rayon's global pool, one normal-priority thread per CPU.
//!
//! The pool is built on its first use, so a session whose lookups all hit
//! starts no thread. Idle threads wait on a condition variable without a
//! timeout.

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

/// Runs once on each pool thread as it starts; the viewer passes its
/// low-priority setting here.
pub type ThreadStart = Arc<dyn Fn() + Send + Sync>;

/// A private, bounded rayon pool for compiles.
pub struct CompilePool {
    threads: usize,
    on_start: Option<ThreadStart>,
    pool: OnceLock<Result<rayon::ThreadPool, String>>,
}

/// What a running task asks its coordinator.
enum Message<T> {
    /// May I start? The coordinator answers on the enclosed channel.
    Admit(mpsc::SyncSender<bool>),
    Done(usize, Result<T, String>),
}

impl CompilePool {
    /// Two threads cut a miss nearly in half for little extra memory (C1132).
    pub const DEFAULT_THREADS: usize = 2;
    /// More threads add compiler memory for less and less time saved.
    pub const MAX_THREADS: usize = 4;

    /// A pool of `threads` threads, clamped to one to [`Self::MAX_THREADS`].
    pub fn new(threads: usize, on_start: Option<ThreadStart>) -> Self {
        Self {
            threads: threads.clamp(1, Self::MAX_THREADS),
            on_start,
            pool: OnceLock::new(),
        }
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    fn pool(&self) -> Result<&rayon::ThreadPool, String> {
        self.pool
            .get_or_init(|| {
                let mut builder = rayon::ThreadPoolBuilder::new()
                    .num_threads(self.threads)
                    .thread_name(|index| format!("pere-ext-cc-{index}"));
                if let Some(on_start) = self.on_start.clone() {
                    builder = builder.start_handler(move |_| on_start());
                }
                builder.build().map_err(|e| format!("compile pool: {e}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Run `work` on the pool, so any rayon work inside it stays there.
    pub fn install<T: Send>(&self, work: impl FnOnce() -> T + Send) -> Result<T, String> {
        Ok(self.pool()?.install(work))
    }

    /// Run `task` for each index in `0..count` on the pool and report each
    /// result to `done` on the calling thread, as it arrives.
    ///
    /// Every task is queued at once; the pool's thread count bounds how many
    /// run. A task that starts first asks the calling thread for admission,
    /// and the calling thread checks `cancelled` then (once true, it stays
    /// true): so no task starts its work after the caller has seen the
    /// cancellation, and `cancelled` never leaves the calling thread. A
    /// refused task reports nothing. An admitted task runs to its end, since
    /// a compile cannot be stopped midway, and is reported. A panic in a task
    /// is reported as its error.
    pub fn run_each<T: Send>(
        &self,
        count: usize,
        task: &(dyn Fn(usize) -> Result<T, String> + Sync),
        cancelled: &dyn Fn() -> bool,
        done: &mut dyn FnMut(usize, Result<T, String>),
    ) {
        let pool = match self.pool() {
            Ok(pool) => pool,
            Err(e) => {
                for index in 0..count {
                    done(index, Err(e.clone()));
                }
                return;
            }
        };
        let (sender, messages) = mpsc::channel::<Message<T>>();
        // The pool's own scope: its tasks run on this pool, while the closure
        // below runs here, on the calling thread.
        pool.in_place_scope(|scope| {
            for index in 0..count {
                let sender = sender.clone();
                scope.spawn(move |_| {
                    let (reply, admission) = mpsc::sync_channel(1);
                    // A coordinator that unwound drops its receiver and the
                    // queued reply senders: both read as "stop".
                    if sender.send(Message::Admit(reply)).is_err() || admission.recv() != Ok(true) {
                        return;
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| task(index)))
                        .unwrap_or_else(|panic| Err(panic_text(panic.as_ref())));
                    let _ = sender.send(Message::Done(index, result));
                });
            }
            drop(sender);
            let mut stopped = false;
            // Ends once every task has ended and dropped its sender.
            for message in messages {
                match message {
                    Message::Admit(reply) => {
                        stopped = stopped || cancelled();
                        let _ = reply.send(!stopped);
                    }
                    Message::Done(index, result) => done(index, result),
                }
            }
        });
    }
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    let text = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    format!("compile panicked: {text}")
}

#[cfg(test)]
mod tests;
