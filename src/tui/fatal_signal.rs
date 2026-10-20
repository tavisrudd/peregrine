//! Fatal signals: `SIGHUP` (the terminal closed) and `SIGTERM`.
//!
//! The handler only records the signal and wakes the event loop
//! ([`super::wake::signal_only`]), both safe in a signal handler. The loop sees
//! the record at the top of its next pass and returns, so the terminal guard
//! restores the terminal and `run_interactive` kills the child process
//! groups, the same path as a quit. Then [`die`] ends the process with the
//! signal's own default action, so the parent sees it was killed by it.

use std::sync::atomic::{AtomicI32, Ordering};

/// The first fatal signal received, or 0.
static RECEIVED: AtomicI32 = AtomicI32::new(0);

const FATAL: [i32; 2] = [libc::SIGHUP, libc::SIGTERM];

/// The handlers, registered for as long as this lives.
pub(super) struct FatalSignals {
    ids: Vec<signal_hook::SigId>,
}

impl FatalSignals {
    pub(super) fn register() -> Self {
        let ids = FATAL
            .iter()
            .filter_map(|&signal| {
                // SAFETY: the handler stores to an atomic and publishes a wake
                // through kill (native) or an already initialized eventfd
                // (WASIX). Neither path initializes or takes the input lock.
                unsafe {
                    signal_hook::low_level::register(signal, move || {
                        let _ = RECEIVED.compare_exchange(
                            0,
                            signal,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        super::wake::signal_only();
                    })
                }
                .ok()
            })
            .collect();
        Self { ids }
    }
}

impl Drop for FatalSignals {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

/// The fatal signal that arrived, if any.
pub(super) fn received() -> Option<i32> {
    match RECEIVED.load(Ordering::Acquire) {
        0 => None,
        signal => Some(signal),
    }
}

/// After cleanup: end the process as the received signal would have, if one
/// arrived. Returns when none did.
pub(super) fn die() {
    if let Some(signal) = received() {
        let _ = signal_hook::low_level::emulate_default_handler(signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fatal_signal_is_recorded_not_fatal() {
        let handlers = FatalSignals::register();
        assert_eq!(received(), None);
        // SAFETY: raising a signal this process handles touches no memory.
        unsafe {
            libc::raise(libc::SIGTERM);
        }
        // The handler ran on this thread before `raise` returned.
        assert_eq!(received(), Some(libc::SIGTERM));
        drop(handlers);
        RECEIVED.store(0, Ordering::Release);
    }
}
