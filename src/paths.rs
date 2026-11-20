//! File paths: display labels (project-relative or `~`-relative, with
//! terminal controls replaced) and resolving an input path, including the
//! Org ID lookup below a directory.

use crate::document::OrgCapabilities as _;
use crate::org_scan::org_id_in_file;
use crate::platform::ffi::OsStringExt;
#[cfg(test)]
use crate::test_fixtures::CATALOG;
use crate::worker::run_command;
use pere_core::mode::Catalog;
use pere_text::looks_binary;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(test)]
use std::sync::LazyLock;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{env, fs};

/// The extensions a file listing hides, matched case-insensitively, as the
/// mode packages declare them ([`pere_core::mode::ModePackage::hidden_extensions`]).
/// Installed once from the session catalog; tests read the fixture catalog.
static LISTING_HIDDEN: OnceLock<Vec<&'static str>> = OnceLock::new();

/// Record the catalog's hidden extensions for every listing.
pub(crate) fn install_listing_visibility(catalog: &Catalog) {
    let _ = LISTING_HIDDEN.set(catalog.hidden_extensions().collect());
}

/// The files a listing hides: files the viewer cannot show (images, media,
/// archives, fonts, office files, objects) and compiled or cache artefacts.
/// The `rg` globs of [`crate::paths::file_listing_command`], the picker's
/// junk check and [`is_binary`] all read it.
pub(crate) fn hidden_extensions() -> &'static [&'static str] {
    #[cfg(test)]
    LazyLock::force(&CATALOG);
    LISTING_HIDDEN
        .get()
        .expect("listing visibility is installed before any listing")
}

/// Name-only exclusion for discovery; content sniffing belongs to file loading.
pub(crate) fn excluded_listing_path(path: &Path) -> bool {
    path.extension().is_some_and(is_hidden_extension)
}

/// Whether a listing hides `extension`.
pub(crate) fn is_hidden_extension(extension: &OsStr) -> bool {
    hidden_extensions()
        .iter()
        .any(|hidden| extension.eq_ignore_ascii_case(hidden))
}

/// The one rule every file listing uses to hide binary files: a hidden
/// extension ([`hidden_extensions`]), or, for a file with no extension, a
/// leading sample the viewer
/// itself would refuse ([`pere_text::looks_binary`]). A file with any other
/// extension counts as text: sniffing those too cost about 1.5 s warm and
/// 27 s cold over 130 000 files, against 30 ms for the extensionless ones.
/// It reads files, so it runs in the scan's background job only.
pub(crate) fn is_binary(path: &Path) -> bool {
    match path.extension() {
        None => sniffed_binary(path),
        Some(extension) => is_hidden_extension(extension),
    }
}

/// Whether the first bytes of the file at `path` are binary; an unreadable
/// file is not.
fn sniffed_binary(path: &Path) -> bool {
    let mut sample = [0_u8; 8192];
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let Ok(read) = file.read(&mut sample) else {
        return false;
    };
    looks_binary(&sample[..read])
}

/// One immutable startup path capture, shared with the environment owner.
pub(crate) struct StartupPaths {
    pub(crate) home: Option<PathBuf>,
    pub(crate) git_config: [Option<PathBuf>; 4],
    /// Only directory scan workers acquire this lock; never the UI thread.
    pub(crate) git_excludes_cache: std::sync::Mutex<Option<std::sync::Arc<GitExcludesCache>>>,
    /// The process working directory at startup. The viewer never changes
    /// it, so relative paths resolve against this spelling for the whole
    /// session, even if the directory is renamed meanwhile.
    pub(crate) working_directory: Option<PathBuf>,
    /// Why the startup working directory could not be read, as the OS said.
    pub(crate) working_directory_error: Option<String>,
}

pub(crate) struct GitExcludesCache {
    pub(crate) stamps: Vec<Option<crate::resource::FileStamp>>,
    pub(crate) path: Option<PathBuf>,
}

impl StartupPaths {
    pub(crate) fn new(
        home: Option<PathBuf>,
        git_home: Option<&Path>,
        working_directory: Result<PathBuf, String>,
        mut var: impl FnMut(&str) -> Option<OsString>,
    ) -> Self {
        // Potential inputs in ignore's lookup order, including its fallbacks.
        let global = var("GIT_CONFIG_GLOBAL").filter(|value| !value.is_empty());
        let xdg = pere_text::fs::xdg_dir(var("XDG_CONFIG_HOME").as_deref(), git_home, ".config");
        let system = var("GIT_CONFIG_SYSTEM")
            .filter(|value| !value.is_empty())
            .map_or_else(|| PathBuf::from("/etc/gitconfig"), PathBuf::from);
        Self {
            home,
            git_excludes_cache: std::sync::Mutex::new(None),
            git_config: [
                global.map(PathBuf::from),
                git_home.map(|home| home.join(".gitconfig")),
                xdg.map(|xdg| xdg.join("git/config")),
                Some(system),
            ],
            working_directory_error: working_directory.as_ref().err().cloned(),
            working_directory: working_directory.ok(),
        }
    }
}

/// Includes captured absence; only pre-startup/isolated callers may consult HOME.
static STARTUP_PATHS: std::sync::OnceLock<std::sync::Arc<StartupPaths>> =
    std::sync::OnceLock::new();

pub(crate) fn capture_startup_paths(paths: std::sync::Arc<StartupPaths>) {
    let _ = STARTUP_PATHS.set(paths);
}

pub(crate) fn startup_paths() -> Option<&'static StartupPaths> {
    STARTUP_PATHS.get().map(std::sync::Arc::as_ref)
}

pub(crate) fn home_dir() -> Option<std::borrow::Cow<'static, Path>> {
    match startup_paths() {
        Some(paths) => paths.home.as_deref().map(std::borrow::Cow::Borrowed),
        None => env::var_os("HOME")
            .map(PathBuf::from)
            .map(std::borrow::Cow::Owned),
    }
}

/// The working directory captured at startup; `None` when it could not be
/// read then. Unit tests that run before any capture read the live value,
/// which no test changes.
pub(crate) fn working_directory() -> Option<std::borrow::Cow<'static, Path>> {
    match startup_paths() {
        Some(paths) => paths
            .working_directory
            .as_deref()
            .map(std::borrow::Cow::Borrowed),
        None => uncaptured_working_directory(),
    }
}

#[cfg(test)]
fn uncaptured_working_directory() -> Option<std::borrow::Cow<'static, Path>> {
    env::current_dir().ok().map(std::borrow::Cow::Owned)
}

// `cli::run` captures before dispatch, so production never reaches this.
#[cfg(not(test))]
fn uncaptured_working_directory() -> Option<std::borrow::Cow<'static, Path>> {
    None
}

/// The startup working directory, or an error naming its absence for
/// callers that cannot proceed without it.
pub(crate) fn require_working_directory() -> io::Result<PathBuf> {
    working_directory()
        .map(std::borrow::Cow::into_owned)
        .ok_or_else(|| {
            // The OS reason from startup, as a live read would have given it.
            let reason = startup_paths()
                .and_then(|paths| paths.working_directory_error.clone())
                .unwrap_or_else(|| "the working directory was not captured".to_owned());
            io::Error::new(io::ErrorKind::NotFound, reason)
        })
}

/// `path` made absolute by `std::path::absolute`, but against the startup
/// working directory rather than a fresh `getcwd`: std reads the working
/// directory only for relative input, and here it only sees absolute paths
/// (or the empty path, which it rejects). The captured directory is already
/// normalized, so the result has the same bytes std would give. Errors for an
/// empty path, or a relative one when the working directory was unreadable
/// at startup.
pub(crate) fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() || path.as_os_str().is_empty() {
        std::path::absolute(path)
    } else {
        std::path::absolute(require_working_directory()?.join(path))
    }
}

/// [`absolute_path`], or `path` unchanged when it cannot be made absolute.
pub(crate) fn absolute_from_working_directory(path: &Path) -> PathBuf {
    absolute_path(path).unwrap_or_else(|_| path.to_owned())
}

/// Look up a named account without consulting the process environment.
#[cfg(unix)]
pub(crate) fn passwd_home_by_name(user: &str) -> Option<PathBuf> {
    let name = std::ffi::CString::new(user).ok()?;
    passwd_home(|entry, buffer, found| {
        // SAFETY: all output pointers refer to live storage for this call.
        unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                found,
            )
        }
    })
}

/// Look up the current account without consulting the process environment.
#[cfg(unix)]
pub(crate) fn passwd_current_home() -> Option<PathBuf> {
    passwd_home(|entry, buffer, found| {
        // SAFETY: all output pointers refer to live storage for this call.
        unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                found,
            )
        }
    })
    .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(not(unix))]
pub(crate) fn passwd_current_home() -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn passwd_home(
    mut lookup: impl FnMut(
        &mut libc::passwd,
        &mut [libc::c_char],
        &mut *mut libc::passwd,
    ) -> libc::c_int,
) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: passwd consists of pointers and integers and is an output parameter.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        let status = lookup(&mut entry, &mut buffer, &mut found);
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        // SAFETY: successful passwd lookups provide a NUL-terminated directory
        // in the live buffer. Copy its bytes before dropping the buffer.
        let directory = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) }.to_bytes();
        return Some(PathBuf::from(OsString::from_vec(directory.to_vec())));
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
    // the files `is_binary` would hide without walking them.
    command
        .arg("--iglob")
        .arg(format!("!**/*.{{{}}}", hidden_extensions().join(",")));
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
    let previous = DISPLAY_PATH_PROBE.with(|slot| slot.replace(Some(probe)));
    let _restore = std::mem::DropGuard::new(previous, |previous| {
        DISPLAY_PATH_PROBE.with(|slot| slot.replace(previous));
    });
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
    // Join before canonicalizing: realpath would otherwise ask the kernel
    // for the working directory again.
    let joined = absolute_from_working_directory(path);
    let absolute = joined.canonicalize().unwrap_or_else(|_| {
        display_path_filesystem_probe();
        joined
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
    }) && let Ok(relative) = absolute.strip_prefix(root)
    {
        // The project root itself has an empty relative path; label it by
        // its home-relative path rather than with a blank.
        if !relative.as_os_str().is_empty() {
            return pere_text::sanitize_label_owned(relative.display().to_string());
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
            name: pere_core::mode::STDIN_NAME.to_owned(),
            context: None,
        }
    }
}

static STDIN_BUFFER: std::sync::OnceLock<StdinBuffer> = std::sync::OnceLock::new();

/// Keep `buffer` as the stdin buffer. Its name is shown in the UI, so
/// terminal controls in it are replaced.
pub(crate) fn install_stdin_buffer(mut buffer: StdinBuffer) {
    buffer.name = pere_text::sanitize_label_owned(buffer.name);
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
/// controls in file names replaced (see `pere_text::sanitize_label`).
pub(crate) fn display_home_path(path: &Path) -> String {
    if let Some(uri) = crate::frontend::label(path) {
        return uri;
    }
    pere_text::sanitize_label_owned(home_relative_path(path))
}

pub(crate) fn home_relative_path(path: &Path) -> String {
    let home = path.is_absolute().then(home_dir).flatten();
    home_relative_path_in(path, home.as_deref())
}

fn home_relative_path_in(path: &Path, home: Option<&Path>) -> String {
    if path.is_absolute()
        && let Some(home) = home
        && let Ok(relative) = path.strip_prefix(home)
    {
        return if relative.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~/{}", relative.display())
        };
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
            .unwrap_or_else(|| pere_text::sanitize_label_owned(home_relative_path_in(path, home)));
        let basename = pere_text::sanitize_label_owned(
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        let basename_start = text.strip_suffix(&basename).map_or_default(str::len);
        let project = project
            .filter(|root| path != *root && path.starts_with(root))
            .and_then(|root| {
                // A home abbreviation must not invent a visible project component.
                let root_label = pere_text::sanitize_label_owned(home_relative_path_in(root, home));
                let basename = pere_text::sanitize_label_owned(
                    root.file_name()?.to_string_lossy().into_owned(),
                );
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
/// tracked, wins with a [`DuplicateId`] warning. `catalog` is the session's
/// mode catalog: a file counts only when it selects an Org-source mode there.
pub(crate) fn resolve_input_path(
    path: &Path,
    target: Option<&crate::navigation_target::InitialTarget>,
    catalog: &pere_core::mode::Catalog,
) -> io::Result<Resolved> {
    let path = &absolute_path(path)?;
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
            crate::mode::org_source_globs_in(catalog)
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
            pere_text::external_message(&output.stderr)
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
        // The globs only narrow discovery; the catalog's selected mode decides.
        if !catalog.mode_for(&candidate).org_source() {
            continue;
        }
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
            pere_text::sanitize_label_owned(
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
            pere_text::sanitize_label_owned(format!("{id:?}")),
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
    let mut command = crate::worker::git_command();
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
        let relative = file.trim_prefix(root);
        let directories: Vec<_> = relative
            .parent()
            .map_or_default(|parent| parent.components().collect());
        let hidden = directories
            .iter()
            .any(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."));
        (hidden, directories.len(), file.clone())
    });
}

#[cfg(test)]
mod tests;
