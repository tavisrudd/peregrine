//! Test-only counters for regressions that must not depend on machine load:
//! a counting allocator, and the CPU time of the current thread.
//!
//! Every allocation, zeroed allocation and reallocation on a thread increments
//! that thread's counter, so tests running in parallel do not see each other's
//! allocations. Work done on background threads (syntax workers, for example)
//! is not counted against the thread that measures.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;

/// A global allocator that counts the current thread's calls and forwards
/// each one to `A`. A test harness installs it over the allocator the viewer
/// runs with, so tests exercise the production heap:
/// `#[global_allocator] static GLOBAL: CountingAllocator<Allocator> =
/// CountingAllocator(PROCESS_ALLOCATOR);`
pub struct CountingAllocator<A>(pub A);

thread_local! {
    // A const-initialized `Cell` has no destructor and no lazy setup, so
    // touching it from inside the allocator cannot allocate or recurse.
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn record() {
    // `try_with` fails only during thread teardown; those calls go uncounted.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every method forwards its arguments unchanged to the wrapped
// allocator, which upholds the `GlobalAlloc` contract; counting touches only a
// thread-local `Cell`.
unsafe impl<A: GlobalAlloc> GlobalAlloc for CountingAllocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `alloc`'s contract for `layout`.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `alloc_zeroed`'s contract for `layout`.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `realloc`'s contract for `ptr` and `layout`.
        unsafe { self.0.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract for `ptr` and `layout`.
        unsafe { self.0.dealloc(ptr, layout) }
    }
}

/// Runs `work` and returns its result with the number of allocations and
/// reallocations the current thread made while it ran. Counts only in a
/// process whose global allocator is a [`CountingAllocator`].
pub fn count_allocations<R>(work: impl FnOnce() -> R) -> (R, u64) {
    let before = ALLOCATIONS.with(Cell::get);
    let result = work();
    let after = ALLOCATIONS.with(Cell::get);
    (result, after - before)
}

/// CPU time the current thread has used. Unlike wall time it does not grow
/// while the thread waits for a core on a loaded machine.
pub fn thread_cpu_time() -> std::time::Duration {
    let now = rustix::time::clock_gettime_dynamic(rustix::time::DynamicClockId::Known(
        rustix::time::ClockId::ThreadCPUTime,
    ))
    .expect("no thread CPU clock");
    std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// Asserts that `work(size)` takes time linear in `size`, by comparing the
/// thread's CPU time at `size` and at twice `size`. Linear work doubles;
/// quadratic work quadruples; the limit sits between them. The two sizes are
/// timed in alternation and the median of the pairs' ratios is taken, so a
/// change in clock speed or a preempted run skews one pair and not the
/// verdict. CPU time and a ratio make it independent of how loaded the
/// machine is; `size` should make the work take at least about 50 ms.
pub fn assert_linear_time(what: &str, size: usize, work: impl Fn(usize)) {
    const PAIRS: usize = 7;
    const LIMIT: f64 = 3.0;
    let cpu = |size: usize| {
        let before = thread_cpu_time();
        work(size);
        (thread_cpu_time() - before).as_secs_f64().max(1e-9)
    };
    let mut ratios: Vec<f64> = (0..PAIRS)
        .map(|_| {
            let small = cpu(size);
            cpu(size * 2) / small
        })
        .collect();
    ratios.sort_unstable_by(f64::total_cmp);
    let ratio = ratios[PAIRS / 2];
    assert!(
        ratio < LIMIT,
        "{what}: doubling {size} items multiplied the CPU time by {ratio:.2} at the median of {ratios:.2?} (linear is 2, quadratic 4)"
    );
}

#[cfg(test)]
mod tests;
