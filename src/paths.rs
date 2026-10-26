//! File paths: display labels (project-relative or `~`-relative, with
//! terminal controls replaced) and resolving an input path, including the
//! Org ID lookup below a directory.

use crate::org_scan::org_id_in_file;
use crate::platform::ffi::OsStringExt;
use crate::worker::run_command;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};

/// Includes captured absence; only pre-startup/isolated callers may consult HOME.
static STARTUP_HOME: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

pub(crate) fn capture_startup_home(home: Option<PathBuf>) {
    let _ = STARTUP_HOME.set(home);
}

pub(crate) fn home_dir() -> Option<std::borrow::Cow<'static, Path>> {
    match STARTUP_HOME.get() {
        Some(home) => home.as_deref().map(std::borrow::Cow::Borrowed),
        None => env::var_os("HOME")
            .map(PathBuf::from)
            .map(std::borrow::Cow::Owned),
    }
}

pub(crate) const JUNK_DIRECTORIES: &[&str] = &[
    ".git",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    "venv",
    ".tox",
    "node_modules",
    "target",
    ".next",
];

/// Shared discovery policy for file pickers and read-only property queries.
/// `hidden` lists dot files and folders too.
pub(crate) fn file_listing_command(root: &Path, no_ignore: bool, hidden: bool) -> Command {
    let mut command = Command::new("rg");
    command
        .args(["--no-config", "--files", "--null"])
        .current_dir(root);
    if hidden {
        command.arg("--hidden");
    }
    if no_ignore {
        command.args(["--no-ignore", "-L"]);
    }
    for directory in JUNK_DIRECTORIES {
        command.arg("-g").arg(format!("!**/{directory}/**"));
    }
    // One case-insensitive glob from the mode loader's list, so `rg` skips
    // the files `mode::is_binary` would hide without walking them.
    command.arg("--iglob").arg(format!(
        "!**/*.{{{}}}",
        crate::mode::HIDDEN_EXTENSIONS.join(",")
    ));
    command
}

// Test-only filesystem injection is scoped to the caller thread, like the
// allocation counter; worker probes cannot be mistaken for input-thread work.
#[cfg(test)]
thread_local! {
    static DISPLAY_PATH_PROBE: std::cell::RefCell<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn with_display_path_filesystem_probe<R>(
    probe: std::sync::Arc<dyn Fn() + Send + Sync>,
    run: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<std::sync::Arc<dyn Fn() + Send + Sync>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DISPLAY_PATH_PROBE.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(DISPLAY_PATH_PROBE.with(|slot| slot.replace(Some(probe))));
    run()
}
#[inline]
fn display_path_filesystem_probe() {
    #[cfg(test)]
    DISPLAY_PATH_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow().as_ref() {
            probe();
        }
    });
}

pub(crate) fn display_path(path: &Path) -> String {
    if let Some(uri) = crate::frontend::label(path) {
        return uri;
    }
    if let Some(name) = stdin_name(path) {
        return name;
    }
    display_path_filesystem_probe();
    let absolute = path.canonicalize().unwrap_or_else(|_| {
        display_path_filesystem_probe();
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    });
    if let Some(root) = absolute.ancestors().find(|candidate| {
        let exists = |name| {
            display_path_filesystem_probe();
            candidate.join(name).exists()
        };
        let is_dir = |name| {
            display_path_filesystem_probe();
            candidate.join(name).is_dir()
        };
        let is_file = |name| {
            display_path_filesystem_probe();
            candidate.join(name).is_file()
        };
        exists(".git") || (is_dir("notes") && is_file("AGENTS.md"))
    }) {
        if let Ok(relative) = absolute.strip_prefix(root) {
            // The project root itself has an empty relative path; label it by
            // its home-relative path rather than with a blank.
            if !relative.as_os_str().is_empty() {
                return ov_text::sanitize_label_owned(relative.display().to_string());
            }
        }
    }
    display_home_path(&absolute)
}

/// The buffer standard input fills: its text, the virtual path (see
/// [`crate::mode::stdin_path`]) and the name shown for it. Standard input is
/// read once, so the process holds at most one; every file read goes through
/// [`crate::input_safety::read_text_bytes`], which answers that path from here, so
/// a stdin buffer is opened, buried and visited again like a file.
pub(crate) struct StdinBuffer {
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
    /// The buffer's name, which every place that names a buffer shows:
    /// `*stdin*` unless `--name` or `--as` gave one.
    pub(crate) name: String,
    pub(crate) context: Option<std::sync::Arc<crate::producer::Context>>,
}

impl StdinBuffer {
    pub(crate) fn new(path: PathBuf, bytes: Vec<u8>) -> Self {
        Self {
            path,
            bytes,
            name: crate::mode::STDIN_NAME.to_owned(),
            context: None,
        }
    }
}

static STDIN_BUFFER: std::sync::OnceLock<StdinBuffer> = std::sync::OnceLock::new();

/// Keep `buffer` as the stdin buffer. Its name is shown in the UI, so
/// terminal controls in it are replaced.
pub(crate) fn install_stdin_buffer(mut buffer: StdinBuffer) {
    buffer.name = ov_text::sanitize_label_owned(buffer.name);
    let _ = STDIN_BUFFER.set(buffer);
}

/// The text of the stdin buffer at `path`; `None` for any other path.
pub(crate) fn stdin_bytes(path: &Path) -> Option<Vec<u8>> {
    STDIN_BUFFER
        .get()
        .filter(|buffer| buffer.path == path)
        .map(|buffer| buffer.bytes.clone())
}

pub(crate) fn stdin_context(path: &Path) -> Option<std::sync::Arc<crate::producer::Context>> {
    STDIN_BUFFER
        .get()
        .filter(|buffer| buffer.path == path)
        .and_then(|buffer| buffer.context.clone())
}

/// The name of the stdin buffer at `path`; `None` for any other path.
pub(crate) fn stdin_name(path: &Path) -> Option<String> {
    STDIN_BUFFER
        .get()
        .filter(|buffer| buffer.path == path)
        .map(|buffer| buffer.name.clone())
}

/// Whether `path` is the buffer standard input fills, which has no file.
pub(crate) fn is_stdin_buffer(path: &Path) -> bool {
    STDIN_BUFFER.get().is_some_and(|buffer| buffer.path == path)
}

/// Abbreviate only absolute paths. This is for display; keep the original
/// `Path` for loading, links, and history.
/// A path for display: relative to `$HOME` when below it, with terminal
/// controls in file names replaced (see `ov_text::sanitize_label`).
pub(crate) fn display_home_path(path: &Path) -> String {
    if let Some(uri) = crate::frontend::label(path) {
        return uri;
    }
    ov_text::sanitize_label_owned(home_relative_path(path))
}

pub(crate) fn home_relative_path(path: &Path) -> String {
    let home = path.is_absolute().then(home_dir).flatten();
    home_relative_path_in(path, home.as_deref())
}

fn home_relative_path_in(path: &Path, home: Option<&Path>) -> String {
    if path.is_absolute() {
        if let Some(home) = home {
            if let Ok(relative) = path.strip_prefix(home) {
                return if relative.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", relative.display())
                };
            }
        }
    }
    path.display().to_string()
}

/// Prepared display text and a proved project basename range in sanitized bytes.
/// The raw path remains the authority for navigation and search identity.
pub(crate) struct DirectoryPathLabel {
    pub(crate) text: String,
    pub(crate) project: Option<std::ops::Range<usize>>,
    pub(crate) basename_start: usize,
}

impl DirectoryPathLabel {
    pub(crate) fn new(path: &Path, project: Option<&Path>) -> Self {
        Self::with_home(path, project, home_dir().as_deref())
    }

    fn with_home(path: &Path, project: Option<&Path>, home: Option<&Path>) -> Self {
        let text = crate::frontend::label(path)
            .unwrap_or_else(|| ov_text::sanitize_label_owned(home_relative_path_in(path, home)));
        let basename = ov_text::sanitize_label_owned(
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        let basename_start = text.strip_suffix(&basename).map_or(0, str::len);
        let project = project
            .filter(|root| path != *root && path.starts_with(root))
            .and_then(|root| {
                // A home abbreviation must not invent a visible project component.
                let root_label = ov_text::sanitize_label_owned(home_relative_path_in(root, home));
                let basename =
                    ov_text::sanitize_label_owned(root.file_name()?.to_string_lossy().into_owned());
                let start = root_label.len().checked_sub(basename.len())?;
                (root_label.ends_with(&basename) && text.starts_with(&format!("{root_label}/")))
                    .then_some(start..root_label.len())
            });
        Self {
            text,
            project,
            basename_start,
        }
    }
}

/// The file to view, as an absolute path so link, editor and Git lookups do
/// not depend on a bare relative name such as `x.org` having a parent.
///
/// For a directory and an Org ID, the file below it that holds the ID. When
/// several do, a single one tracked by the Git repository holding the
/// directory wins silently; otherwise the preferred one (see
/// [`sort_preferred`]) among the tracked copies, or among all when none is
/// tracked, wins with a [`DuplicateId`] warning.
pub(crate) fn resolve_input_path(
    path: &Path,
    target: Option<&crate::navigation_target::InitialTarget>,
) -> io::Result<Resolved> {
    let path = &std::path::absolute(path)?;
    if !path.is_dir() {
        return Ok(Resolved {
            path: path.to_owned(),
            duplicate: None,
        });
    }
    let Some(crate::navigation_target::InitialTarget::Jump(
        crate::navigation_target::JumpTarget::Id(id),
    )) = target
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a directory needs --jump id:ORG-ID",
        ));
    };
    // Search every Org file, including hidden and ignored ones, so an ID is
    // found wherever it lives and duplicates cannot hide from the check.
    let mut command = Command::new("rg");
    command
        .args([
            "--no-config",
            "--no-ignore",
            "--hidden",
            "--glob-case-insensitive",
            "--files-with-matches",
            "--null",
            "--fixed-strings",
        ])
        .args(
            crate::mode::org_source_globs()
                .iter()
                .flat_map(|glob| ["--glob", glob]),
        )
        .args(["--glob", "!.git", "--"])
        .arg(id)
        .arg(path);
    // On a worker thread the job's own deadline and cancellation apply too.
    let output = run_command(
        &mut command,
        None,
        Instant::now() + RG_DEADLINE,
        None,
        crate::worker::CapturePolicy::stdout(64 * 1024 * 1024),
        |_| true,
    )
    .map_err(|error| io::Error::new(error.kind(), format!("directory lookup needs rg: {error}")))?;
    if output.timed_out() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "rg exceeded its {}s deadline searching {}",
                RG_DEADLINE.as_secs(),
                display_home_path(path)
            ),
        ));
    }
    // Exit code 2 means some path could not be read; matches found elsewhere
    // still count.
    let partial = output.code() == Some(2) && !output.stdout.is_empty();
    if !output.success() && output.code() != Some(1) && !partial {
        return Err(io::Error::other(format!(
            "rg failed while searching {}: {}",
            display_home_path(path),
            ov_text::external_message(&output.stderr)
        )));
    }
    let permit = crate::worker::WorkerPermit::current();
    let check = || match &permit {
        Some(permit) => permit.check().map_err(io::Error::other),
        None => Ok(()),
    };
    let mut found = Vec::new();
    for candidate in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
    {
        check()?;
        let candidate = PathBuf::from(OsString::from_vec(candidate.to_vec()));
        let bytes = match &permit {
            Some(permit) => crate::loading::read_file_snapshot(&candidate, permit)
                .map(|resource| resource.bytes.clone()),
            None => fs::read(&candidate)
                .map(|bytes| std::sync::Arc::new(crate::resource::ResourceBytes::new(bytes))),
        }
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", display_home_path(&candidate)),
            )
        })?;
        if org_id_in_file(&String::from_utf8_lossy(&bytes), id)? {
            found.push(candidate);
        }
        check()?;
    }
    if found.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {id:?} not found below {}", display_home_path(path)),
        ));
    }
    if found.len() > 1 {
        let tracked = git_tracked(path, &found)?;
        if !tracked.is_empty() {
            found.retain(|file| tracked.contains(file));
        }
    }
    check()?;
    sort_preferred(path, &mut found);
    check()?;
    let chosen = found.remove(0);
    let duplicate = (!found.is_empty()).then(|| DuplicateId::new(id, path, &chosen, &found));
    Ok(Resolved {
        path: chosen,
        duplicate,
    })
}

/// How long the `rg` search for an Org ID may take.
const RG_DEADLINE: Duration = Duration::from_secs(10);

/// A lookup result: the file to open, and a warning when the Org ID is in
/// more than one candidate file.
#[derive(Debug)]
pub(crate) struct Resolved {
    pub(crate) path: PathBuf,
    pub(crate) duplicate: Option<DuplicateId>,
}

/// The warning for an Org ID found in more than one file.
#[derive(Clone, Debug)]
pub(crate) struct DuplicateId {
    /// One line for the echo area: the chosen file and how many others.
    pub(crate) summary: String,
    /// One line naming the search root and every candidate file, for
    /// stderr.
    pub(crate) details: String,
    /// The ID, the search root, the file opened and the other files that
    /// hold it, for the message log.
    pub(crate) id: String,
    pub(crate) root: PathBuf,
    pub(crate) chosen: PathBuf,
    pub(crate) others: Vec<PathBuf>,
}

impl DuplicateId {
    fn new(id: &str, root: &Path, chosen: &Path, others: &[PathBuf]) -> Self {
        let label = |file: &Path| {
            ov_text::sanitize_label_owned(
                file.strip_prefix(root)
                    .unwrap_or(file)
                    .display()
                    .to_string(),
            )
        };
        let count = others.len() + 1;
        let summary = format!("Duplicate ID in {count} files; opened {}", label(chosen));
        let files = std::iter::once(format!("{} (opened)", label(chosen)))
            .chain(others.iter().map(|file| label(file)))
            .collect::<Vec<_>>()
            .join(", ");
        let details = format!(
            "Org ID {} is in {count} files below {}: {files}",
            ov_text::sanitize_label_owned(format!("{id:?}")),
            display_home_path(root)
        );
        Self {
            summary,
            details,
            id: id.to_owned(),
            root: root.to_owned(),
            chosen: chosen.to_owned(),
            others: others.to_vec(),
        }
    }
}

/// How long the Git check for tracked copies of a duplicate ID may take.
const GIT_TRACKED_DEADLINE: Duration = Duration::from_secs(3);

/// The files among `files` that the Git repository holding `root` tracks.
/// Copies in other worktrees, ignored and untracked files are not tracked.
/// Without Git, outside a repository or on an unsuccessful exit, none are.
/// Capture failures propagate instead of admitting an empty tracked set.
fn git_tracked(root: &Path, files: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--"])
        .args(files);
    let Some(output) = crate::worker::ProcessOutput::optional(run_command(
        &mut command,
        None,
        Instant::now() + GIT_TRACKED_DEADLINE,
        None,
        crate::worker::CapturePolicy::stdout(64 * 1024 * 1024),
        |_| true,
    ))?
    else {
        return Ok(Vec::new());
    };
    // `ls-files` prints paths relative to `-C`, which is `root`.
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| root.join(OsString::from_vec(bytes.to_vec())))
        .collect())
}

/// Put the file a reader most likely means first: no hidden directory below
/// `root`, then the fewest directories below `root`, then path order.
fn sort_preferred(root: &Path, files: &mut [PathBuf]) {
    files.sort_by_cached_key(|file| {
        let relative = file.strip_prefix(root).unwrap_or(file);
        let directories: Vec<_> = relative
            .parent()
            .map(|parent| parent.components().collect())
            .unwrap_or_default();
        let hidden = directories
            .iter()
            .any(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."));
        (hidden, directories.len(), file.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::{capture_startup_home, home_dir, home_relative_path, DirectoryPathLabel};
    use std::{path::PathBuf, process::Command};

    #[test]
    fn shared_home_capture_includes_absence_and_leaves_the_child_environment_real() {
        const MARKER: &str = "OV_STARTUP_HOME_TEST";
        if let Ok(case) = std::env::var(MARKER) {
            if case != "fallback" {
                capture_startup_home((case == "captured").then(|| PathBuf::from("/captured-home")));
            }
            let expected = match case.as_str() {
                "captured" => Some(Path::new("/captured-home")),
                "absent" => None,
                "fallback" => Some(Path::new("/real-environment")),
                _ => unreachable!(),
            };
            assert_eq!(home_dir().as_deref(), expected);
            assert_eq!(
                crate::file_link::map_path(Path::new("/base"), "~/child"),
                expected.map(|home| home.join("child"))
            );
            if let Some(home) = expected {
                let path = home.join("child");
                assert_eq!(home_relative_path(&path), "~/child");
                assert_eq!(DirectoryPathLabel::new(&path, None).text, "~/child");
            }
            assert_eq!(
                std::env::var_os("HOME").as_deref(),
                Some(std::ffi::OsStr::new("/real-environment"))
            );
            return;
        }
        for case in ["captured", "absent", "fallback"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "paths::tests::shared_home_capture_includes_absence_and_leaves_the_child_environment_real", "--nocapture"])
                .env(MARKER, case).env("HOME", "/real-environment").output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
        }
    }

    #[test]
    fn project_root_display_path_is_not_blank() {
        let root = std::env::temp_dir().join(format!("ov-root-label-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        assert!(super::display_path(&root).ends_with(name));
        assert_eq!(super::display_path(&root.join("sub")), "sub");
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn directory_path_labels_prove_visible_project_components() {
        let home = Some(std::path::Path::new("/home/test"));
        for (path, root, expected, highlighted) in [
            (
                "/home/test/project",
                Some("/home/test/project"),
                "~/project",
                None,
            ),
            (
                "/home/test/project/deep",
                Some("/home/test/project"),
                "~/project/deep",
                Some("project"),
            ),
            (
                "/elsewhere/project/deep",
                Some("/elsewhere/project"),
                "/elsewhere/project/deep",
                Some("project"),
            ),
            (
                "/home/test/项目/é",
                Some("/home/test/项目"),
                "~/项目/é",
                Some("项目"),
            ),
            (
                "/home/test/project-other",
                Some("/home/test/project"),
                "~/project-other",
                None,
            ),
            (
                "/home/test/proj\x1bect/deep",
                Some("/home/test/proj\x1bect"),
                "~/proj?ect/deep",
                Some("proj?ect"),
            ),
            ("/home/test/deep", Some("/home/test"), "~/deep", None),
            ("/home/test/deep", None, "~/deep", None),
            ("/", None, "/", None),
        ] {
            let label = super::DirectoryPathLabel::with_home(
                std::path::Path::new(path),
                root.map(std::path::Path::new),
                home,
            );
            assert_eq!(label.text, expected);
            assert_eq!(
                label
                    .project
                    .as_ref()
                    .map(|range| &label.text[range.clone()]),
                highlighted
            );
        }
    }

    use super::resolve_input_path;

    use crate::navigation_target::{InitialTarget, JumpTarget};
    use std::fs;
    use std::path::Path;

    #[test]
    fn tracked_path_overflow_reaches_lookup_error() {
        if !crate::test_fixtures::run_isolated(
            "paths::tests::tracked_path_overflow_reaches_lookup_error",
            |_| {},
        ) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let fixture = crate::test_fixtures::FixtureDir::new(&[(
            "git",
            b"#!/bin/sh\nhead -c 67108865 /dev/zero\n",
        )]);
        fs::set_permissions(
            fixture.path().join("git"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let mut paths = vec![fixture.path().to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        let error =
            super::git_tracked(fixture.path(), &[fixture.path().join("source.org")]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "stdout exceeded capture limit of 67108864 bytes"
        );
    }

    #[test]
    fn listing_globs_come_from_the_mode_loaders_extension_list() {
        let command = super::file_listing_command(Path::new("."), false, true);
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|arg| arg == "--iglob").unwrap();
        let glob = &args[at + 1];
        assert_eq!(
            glob,
            &format!("!**/*.{{{}}}", crate::mode::HIDDEN_EXTENSIONS.join(","))
        );
        assert_eq!(args.iter().filter(|arg| *arg == "--iglob").count(), 1);
    }

    #[test]
    fn rg_listing_skips_hidden_extensions_in_any_case() {
        if !rg_available() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-hidden-ext-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for name in [
            "keep.txt", "keep.svg", "a.png", "b.PYC", "c.elc", "d.beam", "e.Zip",
        ] {
            fs::write(root.join(name), "x").unwrap();
        }
        let output = super::file_listing_command(&root, false, true)
            .output()
            .unwrap();
        let mut listed: Vec<_> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect();
        listed.sort();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(listed, ["keep.svg", "keep.txt"]);
    }

    fn rg_available() -> bool {
        std::process::Command::new("rg")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[test]
    fn relative_input_paths_become_absolute() {
        use crate::test_fixtures::{fixture, FixtureDir};
        let cwd = std::env::current_dir().unwrap();
        let bare = resolve_input_path(Path::new("x.org"), None).unwrap().path;
        assert_eq!(bare, cwd.join("x.org"));
        assert_eq!(bare.parent(), Some(cwd.as_path()));
        if !rg_available() {
            return;
        }
        let dir = FixtureDir::new(&[fixture!("tests/fixtures/lookup/nested/match.org")]);
        // A relative path from the working directory to the fixtures, so the
        // test runs from any directory, not only the checkout.
        let mut relative = std::path::PathBuf::new();
        for _ in cwd.components().skip(1) {
            relative.push("..");
        }
        let relative = relative.join(dir.path().strip_prefix("/").unwrap());
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(&relative.join("tests/fixtures/lookup"), Some(&target))
            .unwrap()
            .path;
        assert!(found.is_absolute());
        assert!(found.ends_with("lookup/nested/match.org"));
    }

    #[test]
    fn directory_lookup_verifies_exact_id_and_warns_on_duplicates() {
        if !rg_available() {
            return;
        }
        use crate::test_fixtures::{fixture, FixtureDir};
        let dir = FixtureDir::new(&[
            fixture!("tests/fixtures/lookup/other.org"),
            fixture!("tests/fixtures/lookup/nested/match.org"),
            fixture!("tests/fixtures/lookup/nested/archive.org_archive"),
            fixture!("tests/fixtures/duplicates/one.org"),
            fixture!("tests/fixtures/duplicates/two.org"),
        ]);
        let fixtures = dir.path().join("tests/fixtures");
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&target)).unwrap();
        assert!(found.path.ends_with("lookup/nested/match.org"));
        assert!(found.duplicate.is_none());
        let archived = InitialTarget::Jump(JumpTarget::Id("org:archive-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&archived))
            .unwrap()
            .path;
        assert!(found.ends_with("lookup/nested/archive.org_archive"));
        assert!(crate::mode::mode_for(&found).org_source());
        assert!(resolve_input_path(&fixtures.join("lookup"), None).is_err());
        let duplicate = InitialTarget::Jump(JumpTarget::Id("org:duplicate-target".into()));
        let found = resolve_input_path(&fixtures.join("duplicates"), Some(&duplicate)).unwrap();
        assert!(found.path.ends_with("duplicates/one.org"));
        let warning = found.duplicate.expect("a duplicate warning");
        assert_eq!(warning.summary, "Duplicate ID in 2 files; opened one.org");
        assert!(
            warning
                .details
                .starts_with("Org ID \"org:duplicate-target\" is in 2 files below ")
                && warning.details.ends_with(": one.org (opened), two.org"),
            "{}",
            warning.details
        );
        let missing = InitialTarget::Jump(JumpTarget::Id("org:missing".into()));
        let error = resolve_input_path(&fixtures.join("lookup"), Some(&missing)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn directory_lookup_searches_hidden_ignored_and_uppercase_files() {
        if !rg_available() {
            return;
        }
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        let root = fixture.path().join("lookup");
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".ignore"), "ignored.org\n").unwrap();
        let entry = |id: &str| format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n");
        fs::write(root.join("ignored.org"), entry("org:ignored")).unwrap();
        fs::write(root.join(".hidden/note.org"), entry("org:hidden")).unwrap();
        let mut latin1 = entry("org:upper").into_bytes();
        latin1.extend_from_slice(b"caf\xe9\n");
        fs::write(root.join("NOTE.ORG"), latin1).unwrap();
        fs::write(root.join("a.org"), entry("org:twice")).unwrap();
        fs::write(root.join(".hidden/b.org"), entry("org:twice")).unwrap();
        let lookup = |id: &str| {
            resolve_input_path(&root, Some(&InitialTarget::Jump(JumpTarget::Id(id.into()))))
                .map(|found| found.path)
        };
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(lookup("org:ignored").unwrap().ends_with("ignored.org"));
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(lookup("org:hidden").unwrap().ends_with(".hidden/note.org"));
        assert!(lookup("org:upper").unwrap().ends_with("NOTE.ORG"));
        assert!(lookup("org:twice").unwrap().ends_with("a.org"));
    }

    fn entry(id: &str) -> Vec<u8> {
        format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n").into_bytes()
    }

    /// The file a duplicate ID opens below `root`, relative to it, and the
    /// echo-area summary when it warns.
    fn open_duplicate(root: &Path, id: &str) -> (String, Option<String>) {
        let target = InitialTarget::Jump(JumpTarget::Id(id.into()));
        let found = resolve_input_path(root, Some(&target)).unwrap();
        let path = found.path.strip_prefix(root).unwrap().display().to_string();
        (path, found.duplicate.map(|warning| warning.summary))
    }

    #[test]
    fn duplicate_ids_prefer_visible_then_shallow_then_path_order() {
        use crate::test_fixtures::FixtureDir;
        let hidden = entry("org:hidden-vs-deep");
        let shallow = entry("org:shallow");
        let order = entry("org:order");
        let dir = FixtureDir::new(&[
            (".hidden/x.org", &hidden),
            ("a/b/c/x.org", &hidden),
            ("a/x.org", &shallow),
            ("z.org", &shallow),
            ("b.org", &order),
            ("a.org", &order),
            ("c.org", &order),
        ]);
        let root = dir.path();
        assert_eq!(
            open_duplicate(root, "org:hidden-vs-deep"),
            (
                "a/b/c/x.org".into(),
                Some("Duplicate ID in 2 files; opened a/b/c/x.org".into())
            )
        );
        assert_eq!(open_duplicate(root, "org:shallow").0, "z.org");
        assert_eq!(
            open_duplicate(root, "org:order"),
            (
                "a.org".into(),
                Some("Duplicate ID in 3 files; opened a.org".into())
            )
        );
    }

    #[test]
    fn duplicate_ids_prefer_the_one_git_tracked_copy_silently() {
        use crate::test_fixtures::FixtureDir;
        use std::process::Command;
        let one = entry("org:one-tracked");
        let two = entry("org:two-tracked");
        let none = entry("org:none-tracked");
        let dir = FixtureDir::new(&[
            ("notes/deep/tracked.org", &one),
            ("copy.org", &one),
            (".worktrees/w/notes/deep/tracked.org", &one),
            ("notes/deep/second.org", &two),
            ("notes/first.org", &two),
            ("untracked.org", &two),
            ("x.org", &none),
            ("y.org", &none),
        ]);
        let root = dir.path();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&[
            "add",
            "notes/deep/tracked.org",
            "notes/deep/second.org",
            "notes/first.org",
        ]);
        // One tracked copy: it wins over shallower untracked ones, silently.
        assert_eq!(
            open_duplicate(root, "org:one-tracked"),
            ("notes/deep/tracked.org".into(), None)
        );
        // Two tracked: the preferred tracked one, with a warning that
        // counts only the tracked copies.
        assert_eq!(
            open_duplicate(root, "org:two-tracked"),
            (
                "notes/first.org".into(),
                Some("Duplicate ID in 2 files; opened notes/first.org".into())
            )
        );
        // None tracked: the preferred of all, with a warning.
        assert_eq!(
            open_duplicate(root, "org:none-tracked"),
            (
                "x.org".into(),
                Some("Duplicate ID in 2 files; opened x.org".into())
            )
        );
        // A search root below the repository's top works the same.
        assert_eq!(
            open_duplicate(&root.join("notes"), "org:two-tracked"),
            (
                "first.org".into(),
                Some("Duplicate ID in 2 files; opened first.org".into())
            )
        );
    }
}
