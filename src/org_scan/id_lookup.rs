//! Resolve an input path and find Org IDs beneath directories.

use super::org_id_in_file;
use crate::document::OrgCapabilities as _;
use crate::paths::{absolute_path, display_home_path};
use crate::platform::ffi::OsStringExt;
use crate::worker::run_command;
use pere_core::mode::Catalog;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
            org_source_globs_in(catalog)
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

/// Globs for files whose text is Org as written.
pub(crate) fn org_source_globs_in(catalog: &Catalog) -> Vec<String> {
    catalog.discovery_globs(|mode| mode.org_source())
}

#[cfg(test)]
mod tests;
