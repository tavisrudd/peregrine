//! Test-only counters for regressions that must not depend on machine load:
//! a counting allocator, and the CPU time of the current thread.
//!
//! Every allocation, zeroed allocation and reallocation on a thread increments
//! that thread's counter, so tests running in parallel do not see each other's
//! allocations. Work done on background threads (syntax workers, for example)
//! is not counted against the thread that measures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct CountingAllocator;

thread_local! {
    // A const-initialized `Cell` has no destructor and no lazy setup, so
    // touching it from inside the allocator cannot allocate or recurse.
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn record() {
    // `try_with` fails only during thread teardown; those calls go uncounted.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every method forwards its arguments unchanged to the system
// allocator, which upholds the `GlobalAlloc` contract; counting touches only a
// thread-local `Cell`.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `alloc`'s contract for `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `alloc_zeroed`'s contract for `layout`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record();
        // SAFETY: the caller upholds `realloc`'s contract for `ptr` and `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract for `ptr` and `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// Runs `work` and returns its result with the number of allocations and
/// reallocations the current thread made while it ran.
pub(crate) fn count_allocations<R>(work: impl FnOnce() -> R) -> (R, u64) {
    let before = ALLOCATIONS.with(Cell::get);
    let result = work();
    let after = ALLOCATIONS.with(Cell::get);
    (result, after - before)
}

/// CPU time the current thread has used. Unlike wall time it does not grow
/// while the thread waits for a core on a loaded machine.
fn thread_cpu_time() -> std::time::Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable `timespec`.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
    assert_eq!(status, 0, "no thread CPU clock");
    std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// Asserts that `work(size)` takes time linear in `size`, by comparing the
/// thread's CPU time at `size` and at twice `size` (the best of a few runs
/// each). Linear work doubles; quadratic work quadruples; the limit sits
/// between them. CPU time and a ratio make it independent of how loaded the
/// machine is; `size` should make the work take at least some tens of
/// milliseconds.
pub(crate) fn assert_linear_time(what: &str, size: usize, work: impl Fn(usize)) {
    const RUNS: usize = 5;
    const LIMIT: f64 = 3.0;
    let best = |size: usize| {
        (0..RUNS)
            .map(|_| {
                let before = thread_cpu_time();
                work(size);
                thread_cpu_time() - before
            })
            .min()
            .unwrap()
    };
    let small = best(size);
    let large = best(size * 2);
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-9);
    assert!(
        ratio < LIMIT,
        "{what}: {size} items took {small:?} of CPU, {} took {large:?}, a ratio of {ratio:.2} (linear is 2, quadratic 4)",
        size * 2
    );
}

#[test]
fn counts_only_the_current_thread() {
    let (vector, count) = count_allocations(|| Vec::<u8>::with_capacity(64));
    assert_eq!(count, 1);
    drop(vector);
    let (_, count) = count_allocations(|| {
        std::thread::spawn(|| (0..100).map(|_| Box::new(1u64)).collect::<Vec<_>>().len())
            .join()
            .unwrap()
    });
    // Spawning and joining allocate on this thread; the hundred boxes do not.
    assert!(count < 100, "counted {count} allocations");
    let mut buffer = Vec::<u8>::with_capacity(64);
    let ((), count) = count_allocations(|| buffer.extend_from_slice(&[1; 32]));
    assert_eq!(count, 0);
}

#[test]
fn linear_time_check_passes_linear_work_and_fails_quadratic_work() {
    let spin = |steps: usize| {
        let mut sum = 0usize;
        for step in 0..steps {
            sum = std::hint::black_box(sum.wrapping_add(step));
        }
        sum
    };
    assert_linear_time("a loop", 20_000_000, |size| {
        spin(size);
    });
    let result = std::panic::catch_unwind(|| {
        assert_linear_time("nested loops", 3_000, |size| {
            for _ in 0..size {
                spin(size);
            }
        })
    });
    assert!(result.is_err(), "quadratic work passed");
}
