//! Read-only terminal preview and interactive explorer for Org documents.
//! The application library; the `pere` binary (`src/main.rs`) calls [`run`]
//! with its build identity.
// The unit-test harness is a binary built from this library, in which the
// public entry point [`run`] has no caller: only the `pere` binary calls it.
// The lint can only be expected at crate level.
#![cfg_attr(test, expect(dead_code_pub_in_binary))]

#[cfg(test)]
mod alloc_count;
mod cli;
mod command_name;
mod commit_outline;
#[cfg(test)]
mod context_routes;
mod directory;
mod document;
mod event_trace;
#[cfg(feature = "ext")]
mod ext;
mod file_link;
mod fix_org_links;
mod folds;
mod frontend;
mod git_resource;
mod headless;
#[cfg(test)]
mod import_guard;
mod input_safety;
mod key_column;
mod latex;
mod loading;
mod mode;
mod navigation_target;
#[cfg(test)]
mod org_corpus;
mod org_node;
mod org_scan;
mod panic_report;
mod paths;
mod pick;
mod platform;
mod position;
mod producer;
mod query;
mod render;
mod resource;
mod search_pattern;
mod selection;
mod source_outline;
mod target_selection;
#[cfg(test)]
mod test_fixtures;
mod tmux_pick;
mod ts_highlight;
mod tui;
mod wake;
mod worker;
mod xref;

/// Native allocator. glibc's per-thread arenas retained bulk values freed
/// by other workers, growing resident memory far beyond the live heap.
/// mimalloc returns freed pages without sharing the UI thread's arena lock.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) type Allocator = mimalloc::MiMalloc;
/// WASIX uses its runtime allocator to reuse shared linear-heap capacity
/// across repeated source-preview replacement.
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) type Allocator = std::alloc::System;

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) const PROCESS_ALLOCATOR: Allocator = mimalloc::MiMalloc;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) const PROCESS_ALLOCATOR: Allocator = std::alloc::System;

/// Tests install the counting allocator instead, which forwards to the same
/// [`Allocator`].
#[cfg(not(test))]
#[global_allocator]
static GLOBAL: Allocator = PROCESS_ALLOCATOR;

/// Tree-sitter's C library allocates its trees, parsers and queries with
/// libc `malloc` unless told otherwise, so a freed whole-source tree stayed
/// resident in a worker's glibc arena (C1075). Routing it to mimalloc puts
/// those pages in the heap the pool collects after each job. The swap must
/// precede every tree-sitter allocation, or mimalloc would free a glibc
/// pointer; a load-time constructor runs before `main` and before the test
/// harness starts its threads, so both the viewer and the unit tests get it
/// from this one place. WASIX keeps its runtime allocator.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[used]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".init_array"))]
static TREE_SITTER_ALLOCATOR: extern "C" fn() = {
    unsafe extern "C" {
        // mimalloc's own entry points, linked through the `mimalloc` crate.
        fn mi_malloc(size: usize) -> *mut std::ffi::c_void;
        fn mi_calloc(count: usize, size: usize) -> *mut std::ffi::c_void;
        fn mi_realloc(ptr: *mut std::ffi::c_void, size: usize) -> *mut std::ffi::c_void;
        fn mi_free(ptr: *mut std::ffi::c_void);
    }
    extern "C" fn route_tree_sitter_to_mimalloc() {
        // SAFETY: runs once at load time, before any thread exists or any
        // tree-sitter object is allocated; the four functions are one
        // allocator's matching malloc/calloc/realloc/free.
        unsafe {
            tree_sitter::set_allocator(
                Some(mi_malloc),
                Some(mi_calloc),
                Some(mi_realloc),
                Some(mi_free),
            )
        };
    }
    route_tree_sitter_to_mimalloc
};

/// The executable that is running: its revision, whether its tree had
/// uncommitted changes, and its Cargo profile. The `pere` binary supplies it
/// at startup (see `src/main.rs`), so this library's code never reads the
/// revision; only the build script's reruns (see `build.rs`) rebuild it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildIdentity {
    /// Short Git revision; `dev` for dev and test builds, `unknown` when a
    /// release build had neither a checkout nor `PERE_BUILD_REV`.
    pub rev: &'static str,
    pub dirty: bool,
    /// `debug` or `release`, as Cargo's `PROFILE` names the profile's base.
    pub profile: &'static str,
}

impl BuildIdentity {
    /// The identity of dev and test builds, and of code that runs without
    /// [`run`] (the unit tests).
    pub const DEV: Self = Self {
        rev: "dev",
        dirty: false,
        profile: "debug",
    };

    /// The identity given to [`run`], else [`Self::DEV`].
    pub(crate) fn current() -> Self {
        BUILD_IDENTITY.get().copied().unwrap_or(Self::DEV)
    }

    /// The text after the program name in `pere --version`: the package
    /// version and the revision, with `dirty` when the tree had changes.
    pub(crate) fn version_text() -> &'static str {
        static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TEXT.get_or_init(|| {
            let identity = Self::current();
            let dirty = if identity.dirty { ", dirty" } else { "" };
            format!("{} ({}{dirty})", env!("CARGO_PKG_VERSION"), identity.rev)
        })
    }
}

/// Set once by [`run`] before anything reads it; process-wide like
/// [`tui::LAUNCHED`], since the running executable cannot change.
static BUILD_IDENTITY: std::sync::OnceLock<BuildIdentity> = std::sync::OnceLock::new();

/// The viewer's entry point: records the launch time and the build identity,
/// then dispatches the command line.
pub fn run(identity: BuildIdentity) {
    let _ = tui::LAUNCHED.set(std::time::Instant::now());
    let _ = BUILD_IDENTITY.set(identity);
    cli::run();
}
