//! Test-only fixture files embedded in the test executable.
//!
//! A test that read its fixtures through `CARGO_MANIFEST_DIR` or the working
//! directory failed when the executable ran away from the checkout it was
//! built in, as a retained control test executable does. `fixture!` embeds a
//! repository file at compile time, and `FixtureDir` writes embedded files to
//! a fresh temporary directory that is removed when it is dropped. Source scans
//! and the ordinary Org corpus read the checkout; retention embeds the Org snapshot.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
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

/// Directory of the pinned deep-open source fixtures (`big.rs`, `huge.rs`,
/// `mode.rs`) that `scripts/deep_open_timing.py` writes when they are missing:
/// `PERE_ORACLE_DIR` if set, else `$PERE_FIXTURE_CACHE/deep-open-timing`, else
/// `$HOME/.cache/peregrine-fixtures/deep-open-timing`.
pub(crate) fn deep_open_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PERE_ORACLE_DIR") {
        return PathBuf::from(dir);
    }
    let cache = match std::env::var_os("PERE_FIXTURE_CACHE").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".cache/peregrine-fixtures")
        }
    };
    cache.join("deep-open-timing")
}

/// Cross-layer scanner, renderer and TAB drawer counterexample.
pub(crate) const GENERIC_DRAWER_ITEMS: &str =
    "* H\n- outer\n  :PROPERTIES:\n  - inner\n    more\n    :END:\n    - after\n";

/// Protected heading/property syntax, shared by structural facts and TAB tests.
pub(crate) fn protected_syntax_projection() -> crate::document::Projection<'static> {
    let source = ":PROPERTIES:\n:ID: file\n:END:\n* Fake\n:PROPERTIES:\n:ID: fake\n:END:\n* Real\n:PROPERTIES:\n:ID: hidden-key\n:CUSTOM_ID: real\n:END:\n* Other\n:PROPERTIES:\n:ID: hidden-drawer\n:END:\n* Root\n* Literal body\n";
    let spans = [
        "* Fake",
        ":ID: hidden-key",
        ":PROPERTIES:",
        "* Literal body",
    ];
    let mut ranges = Vec::new();
    for (index, needle) in spans.iter().enumerate() {
        let start = if index == 2 {
            source.rfind(needle).unwrap()
        } else {
            source.find(needle).unwrap()
        };
        ranges.push(crate::document::LiteralSpan {
            start,
            end: start + needle.len(),
            kind: crate::document::LiteralKind::Text,
        });
    }
    ranges.sort_by_key(|span| span.start);
    let mut projection = crate::document::Projection::plain(std::borrow::Cow::Borrowed(source));
    projection.literals = crate::document::Literals::new(ranges);
    projection
}

/// Rust sources from the checkout, shared by all source-scanning tests.
pub(crate) fn sources() -> &'static [(&'static str, &'static str)] {
    static FILES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    static SOURCES: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
    let files = FILES.get_or_init(|| {
        load_checkout_sources(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            cfg!(pere_embed_test_corpus),
        )
    });
    SOURCES.get_or_init(|| {
        files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect()
    })
}

fn load_checkout_sources(root: &Path, retained: bool) -> Vec<(String, String)> {
    assert!(!retained, "source scans require the build checkout");
    fn visit(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("read source directory") {
            let path = entry.expect("source entry").path();
            if path.is_dir() {
                visit(root, &path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let relative = path.strip_prefix(root).expect("source under checkout");
                files.push((
                    relative.to_str().expect("UTF-8 source path").to_owned(),
                    std::fs::read_to_string(&path).expect("read source file"),
                ));
            }
        }
    }
    let mut files = Vec::new();
    visit(root, &root.join("src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).expect("read workspace crates") {
        let dir = entry.expect("workspace crate entry").path().join("src");
        if dir.is_dir() {
            visit(root, &dir, &mut files);
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    files
}

/// Source files that are entirely test-only, so the source scans (the mode
/// loader's and the import-direction guard) skip them.
pub(crate) const TEST_ONLY_SOURCES: &[&str] = &[
    "src/alloc_count.rs",
    "src/import_guard.rs",
    "src/org_corpus.rs",
    "src/test_fixtures.rs",
    "src/test_executable.rs",
    "src/test_executable/tests.rs",
    "src/test_root.rs",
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

/// Whether `path` holds only test code, so the source scans skip it: a file in
/// `TEST_ONLY_SOURCES`, a TUI test suite, or a file of a test-only module
/// (see `test_module_owner`).
pub(crate) fn is_test_only_source(path: &str) -> bool {
    TEST_ONLY_SOURCES.contains(&path)
        || is_tui_test_suite(path, sources())
        || test_module_owner(path).is_some()
}

/// The production file that declares the test-only module `path` belongs to,
/// or `None` when `path` is not part of one. A production file declares a test
/// module with a top-level `#[cfg(test)] mod name;` (or `#[cfg(all(test, ..))]`,
/// with any other attributes, `#[path]` included); the module's file and every
/// file below the module's directory belong to it.
pub(crate) fn test_module_owner(path: &str) -> Option<&'static str> {
    static OWNERS: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    OWNERS
        .get_or_init(|| test_module_owners(sources()))
        .iter()
        .find(|(file, _)| *file == path)
        .map(|(_, owner)| *owner)
}

fn test_module_owners(
    sources: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    let mut parents: Vec<_> = sources.iter().collect();
    // Shallow files first, so a module's outermost test declaration owns it.
    parents.sort_by_key(|(path, _)| path.matches('/').count());
    let mut owners: Vec<(&'static str, &'static str)> = Vec::new();
    for &(parent, text) in parents {
        if owners.iter().any(|(file, _)| *file == parent) {
            continue;
        }
        for (name, path_attribute) in test_module_declarations(text) {
            let directory = parent.rsplit_once('/').map_or_default(|(dir, _)| dir);
            let file = match path_attribute {
                Some(relative) => format!("{directory}/{relative}"),
                None => format!("{}/{name}.rs", module_directory(parent)),
            };
            let below = format!("{}/", file.trim_end_matches(".rs").trim_end_matches("/mod"));
            for &(candidate, _) in sources {
                if (candidate == file || candidate.starts_with(&below))
                    && !owners.iter().any(|(owned, _)| *owned == candidate)
                {
                    owners.push((candidate, parent));
                }
            }
        }
    }
    owners
}

/// The directory a file's `mod name;` children live in: beside a crate root
/// or `mod.rs`, otherwise in the directory named after the file.
fn module_directory(path: &str) -> String {
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    let crate_root = directory.ends_with("src") && matches!(file, "main.rs" | "lib.rs");
    if crate_root || file == "mod.rs" {
        directory.to_owned()
    } else {
        path.trim_end_matches(".rs").to_owned()
    }
}

/// The top-level `#[cfg(test)] mod name;` declarations of `text`, each with
/// its `#[path]` attribute.
fn test_module_declarations(text: &str) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    let (mut test, mut path) = (false, None);
    for line in text.lines() {
        if line.starts_with("#[") {
            test |= line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test,");
            if let Some(rest) = line.strip_prefix("#[path = \"") {
                path = rest.split('"').next();
            }
            continue;
        }
        if line.starts_with("///") {
            continue;
        }
        let item = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub(super) "))
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line);
        if test
            && let Some(name) = item
                .strip_prefix("mod ")
                .and_then(|rest| rest.strip_suffix(';'))
        {
            found.push((name, path));
        }
        (test, path) = (false, None);
    }
    found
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
    let expected = std::env::var("PERE_FIXTURE_EXPECTED").expect("fixture arm");
    let peer = if expected == "a" { "b" } else { "a" };
    let source = |arm: &str| {
        sources().iter().any(|(path, text)| {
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
    if !cfg!(pere_embed_test_corpus) {
        assert_eq!((source(&expected), source(peer)), (true, false));
    }
    assert_eq!((org(&expected), org(peer)), (true, false));
}

/// Whether `dir` is a test fixture: under the temporary directory, or under
/// `/dev/null`, which no write can reach.
fn is_fixture_directory(dir: &Path) -> bool {
    dir.starts_with(fixture_temp_root())
        || dir.starts_with(std::env::temp_dir())
        || dir.starts_with("/dev/null")
}

/// A test process never uses the user's own state or config directory: a
/// viewer started there would save its `M-x` history, logs and faces in
/// them and read the user's configuration. Startup drops each directory
/// that is not a fixture, so the session saves and reads nothing there.
/// `run_isolated` gives each child fixture directories unless the test
/// names its own; a test that saves state names fixture directories.
pub(crate) fn drop_user_directories(state: &mut Option<PathBuf>, config: &mut Option<PathBuf>) {
    for dir in [state, config] {
        if dir.as_deref().is_some_and(|dir| !is_fixture_directory(dir)) {
            *dir = None;
        }
    }
}

/// Execute a process-global fixture alone. The parent verifies that the
/// selected test actually ran; the child returns true and executes its body.
#[cfg(not(target_os = "wasi"))]
pub(crate) fn run_isolated(test: &str, configure: impl FnOnce(&mut std::process::Command)) -> bool {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    const CASE: &str = "PERE_ISOLATED_TEST_CASE";
    if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(test)) {
        // This process runs the one test, so a real SIGWINCH reaches only it.
        crate::wake::test_signals::deliver_in_this_process();
        return true;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--nocapture"])
        .env(CASE, test);
    #[cfg(unix)]
    command.process_group(0);
    configure(&mut command);
    // A child that did not choose its own state and config directories gets
    // fixture ones, never the user's (`drop_user_directories`).
    let homes = FixtureDir::new(&[("state/.keep", b""), ("config/.keep", b"")]);
    for (name, dir) in [("XDG_STATE_HOME", "state"), ("XDG_CONFIG_HOME", "config")] {
        if !command.get_envs().any(|(key, _)| key == name) {
            command.env(name, homes.path().join(dir));
        }
    }
    let output = command.output().expect("run isolated test");
    // A failing child's stderr is part of the parent's failure message below.
    // Set this to see it from passing children too (run with --nocapture).
    if std::env::var_os("PERE_ISOLATED_STDERR").is_some() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    assert_isolated_test_passed(test, &output);
    false
}

#[cfg(not(target_os = "wasi"))]
fn assert_isolated_test_passed(test: &str, output: &std::process::Output) {
    assert!(
        isolated_test_passed(output),
        "{}",
        isolated_report(test, output)
    );
}

/// The parent's failure message: the child's status, stdout and stderr.
#[cfg(not(target_os = "wasi"))]
fn isolated_report(test: &str, output: &std::process::Output) -> String {
    format!(
        "isolated {test}: {}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[cfg(not(target_os = "wasi"))]
fn isolated_test_passed(output: &std::process::Output) -> bool {
    output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed; 0 failed;")
}

/// Wait only for availability; preserve the polled value, including any error.
pub(crate) fn poll_until<T>(poll: impl FnMut() -> Option<T>, label: &str) -> T {
    poll_until_within(poll, label, std::time::Duration::from_secs(10))
}

/// [`poll_until`] with its own bound. The bound only turns a hang into a
/// failure; a test must not depend on it for timing.
pub(crate) fn poll_until_within<T>(
    mut poll: impl FnMut() -> Option<T>,
    label: &str,
    within: std::time::Duration,
) -> T {
    let deadline = std::time::Instant::now() + within;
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
/// Run a display fixture with its physical temporary base as HOME, so the
/// same visible geometry is available regardless of the caller's TMPDIR.
#[cfg(not(target_os = "wasi"))]
pub(crate) fn run_with_fixture_home(test: &str) -> bool {
    run_isolated(test, |command| {
        command.env("HOME", fixture_temp_root());
    })
}

/// A short private directory for Unix socket paths, whose OS limit can be
/// smaller than a valid TMPDIR. Other fixture files stay under TMPDIR.
#[cfg(unix)]
pub(crate) fn socket_fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("pere-s-")
        .tempdir_in("/tmp")
        .unwrap()
}

#[path = "test_root.rs"]
mod test_root;
pub(crate) use test_root::fixture_temp_root;

#[cfg(unix)]
#[path = "test_executable.rs"]
mod test_executable;
#[cfg(unix)]
pub(crate) use test_executable::{InheritedWriter, publish_executable};
#[cfg(unix)]
#[path = "test_executable/tests.rs"]
mod test_executable_tests;

pub(crate) struct FixtureDir {
    root: PathBuf,
}

impl FixtureDir {
    pub(crate) fn new(files: &[(&str, &[u8])]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = fixture_temp_root().join(format!(
            "pere-fixtures-{}-{}",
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

    /// Publish an executable through [`publish_executable`], which never
    /// holds a writer a sibling test's child could inherit.
    #[cfg(unix)]
    pub(crate) fn executable(&self, name: &str, bytes: &[u8]) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        publish_executable(&path, bytes);
    }

    /// Process-wide mutation: call only inside a run_isolated child.
    #[cfg(unix)]
    pub(crate) fn prepend_to_path(&self) {
        let mut paths = vec![self.path().to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        // SAFETY: callers run inside a run_isolated child, which runs one
        // test, and call this before that test starts any thread that could
        // read the environment concurrently.
        unsafe { std::env::set_var("PATH", std::env::join_paths(paths).unwrap()) };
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
        Literals, Projection,
        origins::{Mapping, Origins, Run, Snapshot},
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
pub(crate) fn open_test_pty(size: Option<libc::winsize>) -> (std::fs::File, std::fs::File) {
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
                size.as_ref().map_or(std::ptr::null(), |size| size),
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

/// Create a FIFO fixture with the requested permissions.
#[cfg(unix)]
pub(crate) fn test_fifo(path: &std::path::Path, mode: u32) {
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        path,
        rustix::fs::Mode::from_bits_truncate(mode),
    )
    .unwrap();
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
    use super::{load_checkout_sources, load_org_files, test_module_owners};

    #[test]
    fn source_reader_rejects_missing_or_retained_checkouts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("checkout");
        assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, false)).is_err());
        assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, true)).is_err());
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("crates")).unwrap();
        std::fs::write(root.join("src/reused.rs"), "other revision").unwrap();
        assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, true)).is_err());
        assert_eq!(load_checkout_sources(&root, false)[0].1, "other revision");
    }

    #[test]
    fn source_guard_reports_retained_skip() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mode::tests::only_packages_and_the_catalog_name_modes_or_file_types",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        if cfg!(pere_embed_test_corpus) {
            assert!(
                stdout.contains("ignored, source scans require the build checkout"),
                "{stdout}"
            );
        } else {
            assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
        }
    }

    #[test]
    fn test_modules_are_owned_by_the_file_that_declares_them() {
        let sources: &[(&str, &str)] = &[
            ("src/main.rs", "mod a;\n#[cfg(test)]\nmod tests;\n"),
            ("src/tests.rs", ""),
            (
                "src/a.rs",
                "/// Doc.\n#[cfg(test)]\n#[path = \"a_suite.rs\"]\npub(crate) mod suite;\nmod b;\n",
            ),
            ("src/a_suite.rs", ""),
            ("src/a/b.rs", "#[cfg(all(test, unix))]\nmod tests;\n"),
            ("src/a/b/tests.rs", "mod nested;\n"),
            ("src/a/b/tests/nested.rs", ""),
            (
                "src/a/c.rs",
                "#[cfg(not(test))]\nmod tests;\n    #[cfg(test)]\n    mod inner;\n",
            ),
            ("src/a/c/tests.rs", ""),
            ("src/a/c/inner.rs", ""),
        ];
        let mut owners = test_module_owners(sources);
        owners.sort();
        assert_eq!(
            owners,
            [
                ("src/a/b/tests.rs", "src/a/b.rs"),
                ("src/a/b/tests/nested.rs", "src/a/b.rs"),
                ("src/a_suite.rs", "src/a.rs"),
                ("src/tests.rs", "src/main.rs"),
            ]
        );
    }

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

    #[cfg(unix)]
    #[test]
    fn isolated_failure_report_carries_child_stderr() {
        use std::os::unix::process::ExitStatusExt;

        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(101 << 8),
            stdout: b"test result: FAILED. 0 passed; 1 failed;\n".to_vec(),
            stderr: b"CHILD-STDERR-MARK\npanicked at child boom\n".to_vec(),
        };
        let report = super::isolated_report("a::b", &output);
        assert!(
            report.starts_with("isolated a::b: exit status: 101"),
            "{report}"
        );
        assert!(report.contains("CHILD-STDERR-MARK"), "{report}");
        assert!(report.contains("panicked at child boom"), "{report}");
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
