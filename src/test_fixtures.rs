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

/// Every Rust source file under `src/`, as `(repository-relative path,
/// contents)`, embedded by `build.rs` for tests that scan the production
/// source.
pub(crate) const SOURCES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/sources.rs"));

/// Every Org file of the repository, as `(repository-relative path,
/// contents)`, copied by `build.rs` when it last ran (a change under
/// `src/`), for the render parity test.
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
