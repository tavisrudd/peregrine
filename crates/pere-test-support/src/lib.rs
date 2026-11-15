//! Test fixtures that the tests of several workspace crates share.
//!
//! A `#[cfg(test)]` item is invisible to another crate's tests, so fixtures
//! that both the application and a lower crate (`pere-runtime`) test with live
//! here, and each crate takes this one as a development dependency:
//!
//! - [`CountingAllocator`], [`count_allocations`] and [`thread_cpu_time`]:
//!   load-independent counters. Each test harness installs the allocator
//!   itself, over the allocator the viewer runs with.
//! - [`run_isolated`]: run one test alone in a child process.
//! - [`FixtureDir`]: a temporary directory of fixture files, and
//!   [`executable`] for stub executables published without an inheritable
//!   writer.
//! - [`open_test_pty`], [`test_pty_stdio`] and [`socket_fixture`].

mod alloc_count;
mod fixture_dir;
#[cfg(not(target_os = "wasi"))]
mod isolated;

#[cfg(unix)]
pub mod executable;

pub use alloc_count::{CountingAllocator, assert_linear_time, count_allocations, thread_cpu_time};
pub use fixture_dir::{FixtureDir, fixture_temp_root};
#[cfg(unix)]
pub use fixture_dir::{open_test_pty, socket_fixture, test_pty_stdio};
#[cfg(not(target_os = "wasi"))]
pub use isolated::run_isolated;

/// This crate's own tests count allocations of the system allocator.
#[cfg(test)]
#[global_allocator]
static GLOBAL: CountingAllocator<std::alloc::System> = CountingAllocator(std::alloc::System);
