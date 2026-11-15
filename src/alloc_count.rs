//! Test-only counters for regressions that must not depend on machine load,
//! from `pere-test-support`: this test harness counts allocations of the
//! allocator the viewer runs with.

pub(crate) use pere_test_support::{assert_linear_time, count_allocations, thread_cpu_time};

#[global_allocator]
static GLOBAL: pere_test_support::CountingAllocator<crate::Allocator> =
    pere_test_support::CountingAllocator(crate::PROCESS_ALLOCATOR);
