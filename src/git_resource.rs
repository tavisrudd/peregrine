//! Immutable Git resource reads and commit decoration, independent of views.
//! Callers retain address parsing, repository policy and result admission.

use crate::worker::{Ended, WorkerPermit, run_command};
use std::{
    io,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

/// The short wording for a failed `git show` that git's stderr `message`
/// explains in a few known ways, in the viewer's words; `None` for any other
/// failure. `path` is the file asked for at `revision`, if any.
fn short_git_failure(message: &str, path: Option<&str>, revision: &str) -> Option<String> {
    if message.contains("does not exist in") || message.contains("exists on disk, but not in") {
        path.map(|path| format!("{path} not in {revision}"))
    } else if message.contains("invalid object name")
        || message.contains("bad revision")
        || message.contains("unknown revision")
    {
        Some(format!("unknown revision {revision}"))
    } else if message.contains("not a git repository") {
        Some("not a git repository".to_owned())
    } else {
        None
    }
}

/// A failed `git show` that [`short_git_failure`] recognised: the echo area
/// shows `short` (its `Display`), and `full` is git's own text for `*log*`.
#[derive(Debug)]
pub(crate) struct GitFailure {
    short: String,
    pub(crate) full: String,
}

impl std::fmt::Display for GitFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.short)
    }
}

impl std::error::Error for GitFailure {}

/// The error for a failed `git show` with stderr `stderr`. A recognised
/// failure is a [`GitFailure`]; any other keeps git's wording.
pub(crate) fn git_failure(stderr: &[u8], path: Option<&str>, revision: &str) -> io::Error {
    let full = format!("git show failed: {}", pere_text::external_message(stderr));
    match short_git_failure(&full, path, revision) {
        Some(short) => io::Error::other(GitFailure { short, full }),
        None => io::Error::other(full),
    }
}

pub(crate) fn file_bytes(
    permit: &WorkerPermit,
    root: &Path,
    relative: &Path,
    revision: &str,
) -> io::Result<Vec<u8>> {
    let object = format!("{revision}:{}", relative.display());
    let mut command = crate::worker::git_command();
    command.arg("-C").arg(root).args(["show", &object]);
    let output = permit.run(&mut command, GIT_DEADLINE, GIT_OUTPUT_BYTES)?;
    if output.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "git show exceeded its deadline",
        ));
    }
    if !output.success() {
        return Err(git_failure(
            &output.stderr,
            Some(&relative.display().to_string()),
            revision,
        ));
    }
    Ok(output.stdout)
}

pub(crate) fn file_exists(
    permit: &WorkerPermit,
    root: &Path,
    relative: &Path,
    revision: &str,
) -> io::Result<bool> {
    let object = format!("{revision}:{}", relative.display());
    let mut command = crate::worker::git_command();
    command
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e", &object]);
    crate::worker::ProcessOutput::optional(permit.run(&mut command, GIT_DEADLINE, GIT_OUTPUT_BYTES))
        .map(|output| output.is_some())
}

pub(crate) fn object_is_tree(
    permit: &WorkerPermit,
    root: &Path,
    relative: &Path,
    revision: &str,
) -> Result<bool, String> {
    permit.check()?;
    let object = format!("{revision}:{}", relative.display());
    let mut command = crate::worker::git_command();
    command
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-t", &object]);
    let output = permit
        .run(&mut command, GIT_DEADLINE, GIT_OUTPUT_BYTES)
        .map_err(|error| error.to_string())?;
    if output.ended == Ended::TimedOut {
        return Err("git cat-file exceeded its deadline".to_owned());
    }
    permit.check()?;
    Ok(output.success() && output.stdout.starts_with(b"tree\n"))
}

/// Environment variables that let a user turn on delta features which break
/// the row layout (side-by-side, line numbers, hyperlinks, navigate markers)
/// even with `--no-gitconfig`.
const DELTA_LAYOUT_ENV: [&str; 3] = ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"];

// Approved complete blob/commit/delta budget; overflow fails the read.
const GIT_OUTPUT_BYTES: usize = 256 * 1024 * 1024;
/// Local process limit, intersected with the calling worker deadline.
const GIT_DEADLINE: Duration = Duration::from_secs(10);

fn delta_command(width: usize, header_color: Option<[u8; 3]>) -> Command {
    let mut command = Command::new("delta");
    command.args([
        // Ignore the user's [delta] gitconfig: hyperlinks, side-by-side
        // and line numbers would break the row layout.
        "--no-gitconfig",
        "--paging=never",
        "--width",
        &width.max(20).to_string(),
    ]);
    // Delta's default file and hunk header colour is dark blue, unreadable
    // here; keep its underline and box decorations in the viewer's colour.
    if let Some([r, g, b]) = header_color {
        let style = format!("#{r:02x}{g:02x}{b:02x}");
        for (option, value) in [
            ("--file-style", style.clone()),
            ("--hunk-header-file-style", style.clone()),
            ("--hunk-header-line-number-style", style.clone()),
            ("--file-decoration-style", format!("{style} ul")),
            ("--hunk-header-decoration-style", format!("{style} box")),
        ] {
            command.arg(option).arg(value);
        }
    }
    for name in DELTA_LAYOUT_ENV {
        command.env_remove(name);
    }
    command
}

pub(crate) fn show_commit(
    permit: &WorkerPermit,
    root: &Path,
    revision: &str,
    width: usize,
    header_color: Option<[u8; 3]>,
) -> io::Result<(Vec<u8>, Vec<String>)> {
    let mut command = crate::worker::git_command();
    command.arg("-C").arg(root).args([
        "show",
        "--no-ext-diff",
        "--format=fuller",
        "--color=never",
        &format!("--stat={}", width.max(40)),
        "--patch",
        revision,
    ]);
    let mut shown = permit.run(&mut command, GIT_DEADLINE, GIT_OUTPUT_BYTES)?;
    if shown.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "git show exceeded its 10s deadline",
        ));
    }
    if !shown.success() {
        return Err(git_failure(&shown.stderr, None, revision));
    }
    pere_text::sanitize_bytes(&mut shown.stdout);
    let shown = Arc::new(shown.stdout);
    let colored = match colorize_with_delta(
        permit,
        delta_command(width, header_color),
        Arc::clone(&shown),
    )? {
        Some(colored) => colored,
        // Without delta the commit still shows, uncolored.
        None => String::from_utf8_lossy(&shown)
            .lines()
            .map(str::to_owned)
            .collect(),
    };
    let mut plain = String::new();
    for row in &colored {
        plain.push_str(&pere_text::strip_ansi(row));
        plain.push('\n');
    }
    Ok((plain.into_bytes(), colored))
}

/// Pipe `input` through `delta` (as [`delta_command`] builds it) under a
/// deadline and return its rows, or `None` when delta is not installed.
fn colorize_with_delta(
    permit: &WorkerPermit,
    mut delta: Command,
    input: Arc<Vec<u8>>,
) -> io::Result<Option<Vec<String>>> {
    permit.check().map_err(io::Error::other)?;
    // This service runs on the worker thread that supplied the permit.
    // The shared piped-input runner inherits that job's cancellation token;
    // keep its simultaneous input feed/output drain rather than a second runner.
    let deadline = Instant::now() + GIT_DEADLINE;
    let deadline = permit.deadline().map_or(deadline, |due| deadline.min(due));
    // `run_command` feeds the input from its own thread while draining the
    // output, so a large commit cannot fill delta's pipe and deadlock.
    let rendered = match run_command(
        &mut delta,
        Some(input),
        deadline,
        None,
        crate::worker::CapturePolicy::stdout(GIT_OUTPUT_BYTES),
        |_| true,
    ) {
        Ok(rendered) => rendered,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if rendered.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "delta exceeded its 10s deadline",
        ));
    }
    if !rendered.success() {
        return Err(io::Error::other(pere_text::external_message(
            &rendered.stderr,
        )));
    }
    Ok(Some(
        String::from_utf8_lossy(&rendered.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
    ))
}

#[cfg(test)]
mod tests;
