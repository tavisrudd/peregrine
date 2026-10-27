//! Test-only fixture files embedded in the test executable.
//!
//! A test that read its fixtures through `CARGO_MANIFEST_DIR` or the working
//! directory failed when the executable ran away from the checkout it was
//! built in, as a retained control test executable does. `fixture!` embeds a
//! repository file at compile time, and `FixtureDir` writes embedded files to
//! a fresh temporary directory that is removed when it is dropped. The ordinary
//! Org corpus is deliberately live; retention explicitly embeds its snapshot.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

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
    "src/org_corpus.rs",
    "src/test_fixtures.rs",
    "src/query/provider/tests.rs",
    "src/directory/tests.rs",
    "src/tui/alloc_regression.rs",
    "src/tui/cursor_tests.rs",
    "src/tui/window_model_spike.rs",
    "src/tui/source_view/scroll_harness.rs",
    "src/ts_highlight/generator.rs",
    "src/tui/source_view/highlight/ts_colour/oracle.rs",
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

const EMBEDDED_ORG_FILES: Option<&[(&str, &[u8])]> =
    include!(concat!(env!("OUT_DIR"), "/org_corpus.rs"));

fn load_org_files(root: &Path, embedded: Option<&[(&str, &[u8])]>) -> Vec<(String, Vec<u8>)> {
    if let Some(embedded) = embedded {
        return embedded
            .iter()
            .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
            .collect();
    }
    assert!(
        root.is_dir(),
        "live Org corpus checkout is missing: {root:?}"
    );
    crate::org_corpus::files(root)
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("read live Org corpus file");
            let relative = path.strip_prefix(root).expect("Org corpus path under root");
            (
                relative.to_str().expect("UTF-8 Org corpus path").to_owned(),
                bytes,
            )
        })
        .collect()
}

/// The complete corpus, read once per test process. Ordinary tests load the
/// current checkout; retained tests use the snapshot requested by retain-bin.sh.
pub(crate) fn org_files() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    static FILES: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();
    FILES
        .get_or_init(|| load_org_files(Path::new(env!("CARGO_MANIFEST_DIR")), EMBEDDED_ORG_FILES))
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
}

// The worktree regression supplies the two marker sets and invokes this test
// explicitly on each resulting executable, including the live-corpus case.
#[test]
#[ignore = "run by scripts/test_fixture_worktrees.py"]
fn worktree_fixture_provenance() {
    let expected = std::env::var("OV_FIXTURE_EXPECTED").expect("fixture arm");
    let peer = if expected == "a" { "b" } else { "a" };
    let source = |arm: &str| {
        SOURCES.iter().any(|(path, text)| {
            *path == format!("src/render/c323_{arm}.rs")
                && text.contains(&format!("source marker {arm}"))
        })
    };
    let org = |arm: &str| {
        org_files().any(|(path, bytes)| {
            path == format!("c323_{arm}.org")
                && String::from_utf8_lossy(bytes).contains(&format!("Org marker {arm}"))
        })
    };
    assert_eq!(
        (source(&expected), source(peer), org(&expected), org(peer)),
        (true, false, true, false)
    );
}

/// Execute a process-global fixture alone. The parent verifies that the
/// selected test actually ran; the child returns true and executes its body.
#[cfg(not(target_os = "wasi"))]
pub(crate) fn run_isolated(test: &str, configure: impl FnOnce(&mut std::process::Command)) -> bool {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    const CASE: &str = "OV_ISOLATED_TEST_CASE";
    if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(test)) {
        return true;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--nocapture"])
        .env(CASE, test);
    #[cfg(unix)]
    command.process_group(0);
    configure(&mut command);
    let output = command.output().expect("run isolated test");
    assert_isolated_test_passed(test, &output);
    false
}

#[cfg(not(target_os = "wasi"))]
fn assert_isolated_test_passed(test: &str, output: &std::process::Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        isolated_test_passed(output),
        "isolated {test}: {}\n{stdout}{stderr}",
        output.status
    );
}

#[cfg(not(target_os = "wasi"))]
fn isolated_test_passed(output: &std::process::Output) -> bool {
    output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed; 0 failed;")
}

/// Wait only for availability; preserve the polled value, including any error.
pub(crate) fn poll_until<T>(mut poll: impl FnMut() -> Option<T>, label: &str) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{label} did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Atomically replace a fixture's inode while retaining its observed mtime.
/// Call inside the injected race when testing descriptor/path disagreement.
pub(crate) fn replace_preserving_mtime(path: &Path, bytes: &[u8], modified: std::time::SystemTime) {
    use std::io::Write;
    let mut replacement = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    replacement.write_all(bytes).unwrap();
    replacement
        .as_file()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    replacement.persist(path).unwrap();
}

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

    /// Publish only after the executable writer is closed.
    #[cfg(unix)]
    pub(crate) fn executable(&self, name: &str, bytes: &[u8]) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
        file.write_all(bytes).unwrap();
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        file.into_temp_path().persist(path).unwrap();
    }

    /// Process-wide mutation: call only inside a run_isolated child.
    #[cfg(unix)]
    pub(crate) fn prepend_to_path(&self) {
        let mut paths = vec![self.path().to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Build a host projection containing a copied range from a member resource.
pub(crate) fn included_document(
    text: &str,
    member_path: &Path,
    member_bytes: &[u8],
    prepared: std::ops::Range<usize>,
    source_start: usize,
) -> crate::document::OutlineDocument {
    use crate::document::{
        origins::{Mapping, Origins, Run, Snapshot},
        Literals, Projection,
    };
    let member = std::sync::Arc::new(Snapshot {
        path: member_path.to_owned(),
        resource: crate::resource::ResourceData::new(member_bytes.to_vec(), None),
    });
    crate::document::OutlineDocument::from_projection(
        &crate::mode::ORG_MODE,
        Projection {
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed(text),
            literals: Literals::default(),
            origins: Some(
                Origins::new(
                    text,
                    vec![Run {
                        prepared,
                        source: member,
                        mapping: Mapping::Copied {
                            start: source_start,
                        },
                    }],
                )
                .unwrap(),
            ),
        },
    )
    .unwrap()
}

/// A private test PTY with uniquely owned master and slave descriptors.
#[cfg(unix)]
pub(crate) fn open_test_pty(size: libc::winsize) -> (std::fs::File, std::fs::File) {
    use std::os::fd::FromRawFd;
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: descriptor slots and size are valid; null arguments request defaults.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        },
        0
    );
    // SAFETY: openpty returned fresh descriptors, each owned exactly once.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    }
}

/// Connect all child terminal streams to the owned slave.
#[cfg(unix)]
pub(crate) fn test_pty_stdio(command: &mut std::process::Command, slave: std::fs::File) {
    use std::process::Stdio;
    command
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
}

/// Reap the fixture child even when an assertion aborts its parent test.
#[cfg(unix)]
pub(crate) struct TestChild(pub(crate) std::process::Child);
#[cfg(unix)]
impl Drop for TestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::load_org_files;

    #[cfg(unix)]
    #[test]
    fn isolated_test_rejects_successful_child_with_no_selected_test() {
        use std::os::unix::process::ExitStatusExt;

        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"running 0 tests\ntest result: ok. 0 passed; 0 failed;\n".to_vec(),
            stderr: Vec::new(),
        };
        assert!(!super::isolated_test_passed(&output));
    }

    #[test]
    fn live_corpus_observes_additions_edits_and_removals() {
        let root = tempfile::tempdir().unwrap();
        let note = root.path().join("notes/nested/first.org");
        std::fs::create_dir_all(note.parent().unwrap()).unwrap();
        std::fs::write(&note, "before").unwrap();
        for excluded in [".hidden/hidden.org", "target/bulk.org"] {
            let path = root.path().join(excluded);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "excluded").unwrap();
        }
        assert_eq!(
            load_org_files(root.path(), None),
            [("notes/nested/first.org".to_owned(), b"before".to_vec())]
        );
        std::fs::write(&note, "after").unwrap();
        let second = root.path().join("second.org");
        std::fs::write(&second, "new").unwrap();
        assert_eq!(
            load_org_files(root.path(), None),
            [
                ("notes/nested/first.org".to_owned(), b"after".to_vec()),
                ("second.org".to_owned(), b"new".to_vec())
            ]
        );
        std::fs::remove_file(note).unwrap();
        assert_eq!(
            load_org_files(root.path(), None),
            [("second.org".to_owned(), b"new".to_vec())]
        );
    }

    #[test]
    fn embedded_corpus_needs_no_checkout() {
        let root = tempfile::tempdir().unwrap();
        let absent = root.path().join("absent");
        let embedded = [("notes/frozen.org", b"frozen".as_slice())];
        assert_eq!(
            load_org_files(&absent, Some(&embedded)),
            [("notes/frozen.org".to_owned(), b"frozen".to_vec())]
        );
        assert!(load_org_files(&absent, Some(&[])).is_empty());
    }
}
