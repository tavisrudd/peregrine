//! Peregrine's runtime services, below every document, mode and view:
//!
//! - [`worker`]: background jobs (`WorkerJob`, `WorkerPermit`), the thread
//!   pool and its CPU affinity, child processes, and the UI result channel.
//! - [`wake`]: the UI wake (doorbell, kernel socket and signal fallback) and
//!   the monitored wait.
//! - [`platform`]: native and WASIX operating-system adapters.
//! - [`event_trace`]: causal event tracing.
//! - [`command_name`]: qualified name values and their display policy.
//! - [`panic_report`]: panic capture and the background-panic channel.
//! - [`startup_audit`]: the test guard on non-interactive startup.
//!
//! The application re-exports these modules at its crate root, so its code
//! names them `crate::worker` and so on. Test hooks that the application's
//! tests call are behind the `test-support` feature, which it enables as a
//! development dependency; none of them changes what a viewer process does.

pub mod command_name;
pub mod event_trace;
pub mod panic_report;
pub mod platform;
#[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
pub mod startup_audit;
pub mod wake;
pub mod worker;

/// Native allocator. glibc's per-thread arenas retained bulk values freed
/// by other workers, growing resident memory far beyond the live heap.
/// mimalloc returns freed pages without sharing the UI thread's arena lock.
/// The worker pool collects this heap's free pages after each job.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub type Allocator = mimalloc::MiMalloc;
/// WASIX uses its runtime allocator to reuse shared linear-heap capacity
/// across repeated source-preview replacement.
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub type Allocator = std::alloc::System;

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub const PROCESS_ALLOCATOR: Allocator = mimalloc::MiMalloc;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub const PROCESS_ALLOCATOR: Allocator = std::alloc::System;

/// This crate's tests count allocations of the process allocator.
#[cfg(test)]
#[global_allocator]
static GLOBAL: pere_test_support::CountingAllocator<Allocator> =
    pere_test_support::CountingAllocator(PROCESS_ALLOCATOR);

#[cfg(test)]
mod test_support {
    /// `pere_test_support::run_isolated`; the child, which runs only this
    /// test, delivers real SIGWINCH signals (`wake::test_signals`).
    pub(crate) fn run_isolated(
        test: &str,
        configure: impl FnOnce(&mut std::process::Command),
    ) -> bool {
        let child = pere_test_support::run_isolated(test, configure);
        if child {
            crate::wake::test_signals::deliver_in_this_process();
        }
        child
    }
}
