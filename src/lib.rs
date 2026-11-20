//! Read-only terminal preview and interactive explorer for Org documents.
//! The application library; the `pere` binary (`crates/pere-bin/src/main.rs`) calls [`run`]
//! with its build identity and the catalog of its mode packages.
// The unit-test harness is a binary built from this library, in which the
// public entry point [`run`] has no caller: only the `pere` binary calls it.
// The lint can only be expected at crate level.
#![cfg_attr(test, expect(dead_code_pub_in_binary))]

#[cfg(test)]
mod alloc_count;
mod cli;
mod commit_outline;
#[cfg(test)]
mod context_routes;
mod directory;
mod document;
mod entry_source;
#[cfg(feature = "ext")]
mod ext;
mod file_link;
mod fix_org_links;
mod folds;
mod frontend;
mod git_resource;
mod glyph_width;
mod headless;
#[cfg(test)]
mod import_guard;
mod input_safety;
mod key_column;
mod latex;
mod loading;
pub mod mode;
mod navigation_target;
#[cfg(test)]
mod org_corpus;
mod org_node;
mod org_scan;
mod paths;
mod pick;
mod position;
mod producer;
mod provenance;
mod query;
mod render;
mod resource;
mod retained;
mod retirement;
mod root_policy;
#[cfg(test)]
mod runtime_tests;
mod search_pattern;
mod selection;
mod session_result;
mod source_outline;
mod syntax_assets;
mod target_selection;
#[cfg(test)]
mod test_fixtures;
mod tmux_pick;
#[cfg(test)]
mod ts_highlight;
mod tui;
mod xref;

// The runtime services live in `pere-runtime`; the application names them
// from its root, as `crate::worker` and so on.
#[cfg(all(test, target_os = "linux"))]
use pere_runtime::startup_audit;
use pere_runtime::{
    Allocator, PROCESS_ALLOCATOR, event_trace, panic_report, platform, wake, worker,
};
// The core interfaces live in `pere-core`, named from the root the same way.
use pere_core::command_name;
use pere_core::faces;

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
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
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
/// to [`run`] (see `crates/pere-bin/src/main.rs`), which hands it to every consumer (the
/// `--version` text and the disk log), so this library's code never reads the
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

/// Where a package records its build identity, relative to the directory
/// of the executable ([`BuildIdentity::noting_installed`]).
pub const INSTALLED_IDENTITY: &str = "../share/peregrine/build-identity";

/// The executable's directory, noted by [`BuildIdentity::noting_installed`] for a
/// build whose revision is in [`INSTALLED_IDENTITY`].
static INSTALLED_DIRECTORY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

impl BuildIdentity {
    /// The identity of dev and test builds.
    pub const DEV: Self = Self {
        rev: "dev",
        dirty: false,
        profile: "debug",
    };

    /// The identity of a build from its compile-time values: Cargo's profile
    /// base and the `PERE_BUILD_REV` and `PERE_BUILD_DIRTY` values, if any.
    /// A `debug` (dev or test) build is always [`Self::DEV`], whatever the
    /// environment held, so those builds never depend on the revision.
    pub fn from_build(
        profile: &'static str,
        rev: Option<&'static str>,
        dirty: Option<&'static str>,
    ) -> Self {
        if profile == Self::DEV.profile {
            return Self::DEV;
        }
        Self {
            rev: rev.filter(|rev| !rev.is_empty()).unwrap_or("unknown"),
            dirty: dirty == Some("1"),
            profile,
        }
    }

    /// This identity, noting that a release build that recorded no revision
    /// takes the one its package installed beside the executable in
    /// `executable_dir` ([`Self::with_installed`]). The Nix package keeps the
    /// commit out of the binary, so a commit that leaves the Rust sources
    /// alone does not rebuild it; the package writes the commit to a file
    /// instead. The file is read once, by `--version` or by the disk-log
    /// writer thread when it starts ([`Self::resolved`]), never on the UI
    /// thread's startup path.
    pub fn noting_installed(self, executable_dir: Option<std::path::PathBuf>) -> Self {
        if self.rev == "unknown"
            && let Some(directory) = executable_dir
        {
            let _ = INSTALLED_DIRECTORY.set(directory);
        }
        self
    }

    /// This identity with the installed revision when [`Self::noting_installed`]
    /// noted where to find it; the file is read once per process.
    pub(crate) fn resolved(self) -> Self {
        static RESOLVED: std::sync::OnceLock<BuildIdentity> = std::sync::OnceLock::new();
        self.resolved_from(
            INSTALLED_DIRECTORY.get().map(|dir| dir.as_path()),
            &RESOLVED,
        )
    }

    /// [`Self::resolved`] with an explicit directory and result cell.
    fn resolved_from(
        self,
        executable_dir: Option<&std::path::Path>,
        resolved: &std::sync::OnceLock<Self>,
    ) -> Self {
        match executable_dir {
            Some(directory) if self.rev == "unknown" => {
                *resolved.get_or_init(|| self.with_installed(directory))
            }
            _ => self,
        }
    }

    /// This identity with the revision recorded in
    /// [`INSTALLED_IDENTITY`] relative to `executable_dir`: one line, the
    /// revision (ASCII letters and digits, at most 40), then ` dirty` when
    /// the tree had changes. A missing or malformed file leaves it unchanged.
    fn with_installed(self, executable_dir: &std::path::Path) -> Self {
        use std::io::Read as _;
        let mut text = String::new();
        let read = std::fs::File::open(executable_dir.join(INSTALLED_IDENTITY))
            .and_then(|file| file.take(128).read_to_string(&mut text));
        if read.is_err() {
            return self;
        }
        let mut words = text.split_whitespace();
        let (Some(rev), dirty, None) = (words.next(), words.next(), words.next()) else {
            return self;
        };
        if rev.len() > 40
            || !rev.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || !matches!(dirty, None | Some("dirty"))
        {
            return self;
        }
        Self {
            // Read once per process; the identity lives for the process.
            rev: Box::leak(rev.to_owned().into_boxed_str()),
            dirty: dirty.is_some(),
            profile: self.profile,
        }
    }

    /// The text after the program name in `pere --version`: the package
    /// version and the revision, with `dirty` when the tree had changes.
    pub(crate) fn version_text(self) -> String {
        let identity = self.resolved();
        let dirty = if identity.dirty { ", dirty" } else { "" };
        format!("{} ({}{dirty})", env!("CARGO_PKG_VERSION"), identity.rev)
    }
}

/// Unit tests that build startup structures field by field use the dev identity.
#[cfg(test)]
impl Default for BuildIdentity {
    fn default() -> Self {
        Self::DEV
    }
}

/// The viewer's entry point: records the launch time, then dispatches the
/// command line, carrying `identity` to the commands that report it and
/// `catalog`, the application's mode packages, to every reader of the modes.
pub fn run(identity: BuildIdentity, catalog: pere_core::mode::Catalog) {
    let _ = tui::LAUNCHED.set(std::time::Instant::now());
    // Before any dispatch, so no command lists files without it.
    paths::install_listing_visibility(&catalog);
    cli::run(identity, catalog);
}
