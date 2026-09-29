//! Test-only counting allocator for allocation regressions.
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
