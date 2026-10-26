//! Immutable Git resource reads and commit decoration, independent of views.
//! Callers retain address parsing, repository policy and result admission.

use crate::worker::{run_command, Ended, WorkerPermit};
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
    let full = format!("git show failed: {}", ov_text::external_message(stderr));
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
    let mut command = Command::new("git");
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
    let mut command = Command::new("git");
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
    let mut command = Command::new("git");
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
    let mut command = Command::new("git");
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
    ov_text::sanitize_bytes(&mut shown.stdout);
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
        plain.push_str(&ov_text::strip_ansi(row));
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
        return Err(io::Error::other(ov_text::external_message(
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
mod tests {
    use super::*;
    use crate::worker::WorkerJob;

    fn colorize(command: Command, input: Arc<Vec<u8>>) -> io::Result<Option<Vec<String>>> {
        WorkerJob::spawn("Delta fixture", move |permit| {
            Ok(colorize_with_delta(permit, command, input))
        })
        .wait_result()
        .unwrap()
    }

    #[test]
    fn missing_delta_falls_back_to_plain_rows() {
        use std::{process::Command, sync::Arc};
        let missing = Command::new("/nonexistent/ov-delta");
        let input = Arc::new(b"commit abc\n+added line\n".repeat(20_000));
        assert_eq!(colorize(missing, Arc::clone(&input)).unwrap(), None);
        let cat = Command::new("cat");
        let rows = colorize(cat, input).unwrap().unwrap();
        assert_eq!(rows.len(), 40_000);
        assert_eq!(rows[1], "+added line");
    }

    #[test]
    fn git_failures_read_short_and_unknown_ones_keep_gits_words() {
        let missing = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
        let error = git_failure(missing, Some("a/b.org"), "c18f656");
        assert_eq!(error.to_string(), "a/b.org not in c18f656");
        let unknown = b"fatal: invalid object name '0000000'.\n";
        let error = git_failure(unknown, Some("a.org"), "0000000");
        assert_eq!(error.to_string(), "unknown revision 0000000");
        let error = git_failure(unknown, None, "0000000");
        assert_eq!(error.to_string(), "unknown revision 0000000");
        let none = b"fatal: not a git repository (or any parent up to mount point /)\nStopping.\n";
        let error = git_failure(none, Some("a.org"), "HEAD");
        assert_eq!(error.to_string(), "not a git repository");
        let other = b"error: something odd\n";
        let error = git_failure(other, Some("a.org"), "HEAD");
        assert_eq!(error.to_string(), "git show failed: error: something odd");
    }

    #[test]
    fn delta_ignores_user_features_from_the_environment() {
        let command = delta_command(80, Some([1, 2, 3]));
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        for name in ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"] {
            assert!(removed.iter().any(|removed| removed == name), "{name}");
        }
        assert!(command.get_args().any(|arg| arg == "--no-gitconfig"));
    }

    #[test]
    fn delta_uses_the_supplied_header_color() {
        let args: Vec<_> = delta_command(80, Some([1, 2, 3]))
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let [r, g, b] = [1, 2, 3];
        let colour = format!("#{r:02x}{g:02x}{b:02x}");
        for option in [
            "--hunk-header-line-number-style",
            "--hunk-header-file-style",
            "--file-style",
        ] {
            let at = args.iter().position(|arg| arg == option).unwrap();
            assert_eq!(args[at + 1], colour, "{option}");
        }
        let at = args
            .iter()
            .position(|arg| arg == "--hunk-header-decoration-style")
            .unwrap();
        assert_eq!(args[at + 1], format!("{colour} box"));
    }

    #[test]
    fn absent_header_color_keeps_delta_defaults_and_narrow_width_is_bounded() {
        let command = delta_command(0, None);
        let args: Vec<_> = command.get_args().collect();
        let width = args.iter().position(|arg| *arg == "--width").unwrap();
        assert_eq!(args[width + 1], "20");
        assert!(!args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("-style")));
    }

    #[test]
    fn present_delta_failure_is_an_error() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'failed decoration' >&2; exit 7"]);
        let error = colorize(command, Arc::new(Vec::new())).unwrap_err();
        assert_eq!(error.to_string(), "failed decoration");
    }

    #[test]
    fn delta_obeys_the_calling_worker_deadline() {
        let result = WorkerJob::spawn_with_deadline(
            "Delta deadline fixture",
            Duration::from_millis(100),
            |permit| {
                let mut command = Command::new("sh");
                command.args(["-c", "exec sleep 30"]);
                Ok(colorize_with_delta(permit, command, Arc::new(Vec::new())))
            },
        )
        .wait_result()
        .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn cancelling_the_worker_stops_delta_even_without_output() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("seed", b"")]);
        let ready = fixture.path().join("delta-started");
        let marker = ready.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn("Delta cancellation fixture", move |permit| {
            let mut command = Command::new("sh");
            command
                .args(["-c", "printf ready > \"$1\"; exec sleep 30", "sh"])
                .arg(marker);
            let result = colorize_with_delta(permit, command, Arc::new(Vec::new()));
            send.send((result, permit.cancelled())).unwrap();
            Ok(())
        });
        let due = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < due, "delta child did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(job);
        let (result, cancelled) = receive.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(cancelled);
        assert!(result.is_err());
    }
}
