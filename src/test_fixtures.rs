//! Test-only fixture files embedded in the test executable.
//!
//! A test that read its fixtures through `CARGO_MANIFEST_DIR` or the working
//! directory failed when the executable ran away from the checkout it was
//! built in, as a retained control test executable does. `fixture!` embeds a
//! repository file at compile time, and `FixtureDir` writes embedded files to
//! a fresh temporary directory that is removed when it is dropped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `fixture!("tests/fixtures/x.org")` is `(path, contents)` for that
/// repository-relative path, with the contents embedded at compile time.
macro_rules! fixture {
    ($path:literal) => {
        (
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $path)) as &[u8],
        )
    };
}
pub(crate) use fixture;

/// Every Rust source file under `src/` and `crates/*/src/`, as `(repository-relative path,
/// contents)`, embedded by `build.rs` for tests that scan the production
/// source.
pub(crate) const SOURCES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/sources.rs"));

/// Source files that are entirely test-only, so the source scans (the mode
/// loader's and the import-direction guard) skip them.
pub(crate) const TEST_ONLY_SOURCES: &[&str] = &[
    "src/alloc_count.rs",
    "src/import_guard.rs",
    "src/test_fixtures.rs",
    "src/query/provider/tests.rs",
    "src/directory/tests.rs",
    "src/tui/alloc_regression.rs",
    "src/tui/cursor_tests.rs",
    "src/tui/window_model_spike.rs",
    "src/tui/source_view/scroll_harness.rs",
    "src/tui/source_view/highlight/ts_colour_spike/matcher_gen.rs",
    "src/tui/source_view/highlight/ts_colour_spike/matcher_runtime.rs",
    "src/tui/source_view/highlight/ts_colour_spike/matcher_rust.rs",
    "src/tui/source_view/wake_tests.rs",
];

/// The production part of a source file: the text before its inline test
/// module (`#[cfg(test)] mod tests`, or the test provider module), or all of
/// it when it has none.
pub(crate) fn production_part(text: &str) -> &str {
    text.find("#[cfg(test)]\nmod tests")
        .or_else(|| text.find("#[cfg(test)]\npub(crate) mod test_provider"))
        .map_or(text, |end| &text[..end])
}

/// Whether `path` is the TUI's test module or one of its suites: under
/// `src/tui/tests/` (or `src/tui/tests.rs` itself), while the TUI root
/// registers `tests` only under `#[cfg(test)]`. Without that
/// registration the files are production, and the source scans (the mode
/// loader's and the face table's guards) check them.
pub(crate) fn is_tui_test_suite(path: &str, sources: &[(&str, &str)]) -> bool {
    let test_only = sources
        .iter()
        .find(|(root, _)| *root == "src/tui.rs")
        .is_some_and(|(_, root)| root.contains("\n#[cfg(test)]\nmod tests;\n"));
    test_only && (path == "src/tui/tests.rs" || path.starts_with("src/tui/tests/"))
}

/// Every Org file of the repository, as `(repository-relative path,
/// contents)`, copied by `build.rs` when it last ran (a change under
/// `src/` or `crates/`), for the render parity test.
pub(crate) const ORG_FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/org_corpus.rs"));

/// A temporary directory holding fixture files at their repository-relative
/// paths.
pub(crate) struct FixtureDir {
    root: PathBuf,
}

impl FixtureDir {
    pub(crate) fn new(files: &[(&str, &[u8])]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "ov-fixtures-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (path, contents) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        Self { root }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
