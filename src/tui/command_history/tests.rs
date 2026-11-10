use super::*;
use std::sync::Mutex;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

static WRITERS: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

/// The next write waits here until its sender sends or drops.
static WRITE_GATE: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);

/// Hold the process's next history write until the returned sender sends,
/// so a test can quit while the write is still running. Only for tests
/// that run in their own process.
pub(in crate::tui) fn hold_next_write() -> std::sync::mpsc::Sender<()> {
    let (release, wait) = std::sync::mpsc::channel();
    *WRITE_GATE.lock().unwrap() = Some(wait);
    release
}

/// Called by the write job: wait at a gate set by [`hold_next_write`]. A
/// gate whose sender is dropped unsent abandons the write, so a session that
/// exits without waiting leaves no file behind.
pub(super) fn wait_at_write_gate() -> Result<(), String> {
    let gate = WRITE_GATE.lock().unwrap().take();
    match gate {
        Some(wait) => wait
            .recv()
            .map_err(|_| "test history write abandoned".to_owned()),
        None => Ok(()),
    }
}

/// Called by the write job: which thread wrote.
pub(super) fn note_writer_thread() {
    WRITERS.lock().unwrap().push(std::thread::current().id());
}

/// Poll until no read or write runs; the failures `poll` reported.
fn settle(history: &mut CommandHistory) -> Vec<String> {
    let start = Instant::now();
    let mut failures = Vec::new();
    loop {
        failures.extend(history.poll());
        if !history.busy() {
            return failures;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "history never settled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn records_most_recent_first_distinct_and_bounded() {
    let mut history = CommandHistory::open(None);
    for index in 0..LIMIT + 5 {
        history.record(format!("core/command-{index}"));
    }
    history.record("core/command-104".to_owned());
    history.record("core/command-50".to_owned());
    assert_eq!(history.names().len(), LIMIT);
    assert_eq!(history.names()[0], "core/command-50");
    assert_eq!(history.names()[1], "core/command-104");
    assert_eq!(
        history
            .names()
            .iter()
            .filter(|name| *name == "core/command-50")
            .count(),
        1
    );
    assert!(!history.names().contains(&"core/command-0".to_owned()));
}

#[test]
fn history_round_trips_through_workers_and_the_newest_write_wins() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("peregrine");
    let mut history = CommandHistory::open(Some(state.clone()));
    // Commands accepted before the read lands stay first.
    history.record("core/widen".to_owned());
    assert!(settle(&mut history).is_empty());
    for name in ["core/next-line", "core/help", "core/widen"] {
        history.record(name.to_owned());
    }
    assert!(settle(&mut history).is_empty());
    let text = std::fs::read_to_string(state.join(FILE)).unwrap();
    assert_eq!(text, "core/widen\ncore/help\ncore/next-line\n");
    let writers = WRITERS.lock().unwrap().clone();
    assert!(!writers.is_empty());
    assert!(
        !writers.contains(&std::thread::current().id()),
        "written on the UI thread"
    );

    // The next session reads it, and its own commands come first.
    let mut next = CommandHistory::open(Some(state));
    next.record("core/org-cycle".to_owned());
    assert!(settle(&mut next).is_empty());
    assert_eq!(
        next.names(),
        [
            "core/org-cycle",
            "core/widen",
            "core/help",
            "core/next-line"
        ]
    );
}

#[test]
fn a_missing_or_corrupt_file_is_tolerated() {
    let dir = tempfile::tempdir().unwrap();
    let mut missing = CommandHistory::open(Some(dir.path().join("absent")));
    assert!(settle(&mut missing).is_empty());
    assert!(missing.names().is_empty());

    std::fs::write(
        dir.path().join(FILE),
        b"core/help\n\n\xff\xfe junk\ncore/help\n",
    )
    .unwrap();
    let mut corrupt = CommandHistory::open(Some(dir.path().to_owned()));
    assert!(settle(&mut corrupt).is_empty());
    assert_eq!(corrupt.names()[0], "core/help");
    assert_eq!(corrupt.names().len(), 2);
}

#[test]
fn a_failure_is_reported_once() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the file belongs: reads and writes both fail.
    std::fs::create_dir_all(dir.path().join(FILE)).unwrap();
    let mut history = CommandHistory::open(Some(dir.path().to_owned()));
    let mut failures = settle(&mut history);
    for name in ["core/help", "core/widen"] {
        history.record(name.to_owned());
        failures.extend(settle(&mut history));
    }
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].starts_with("M-x history not"), "{failures:?}");
}

/// A history file that exists but cannot be read is never replaced, even
/// after this session records commands; the failure is noted once.
#[test]
fn an_unreadable_file_is_left_intact() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    std::fs::write(&path, "core/help\ncore/widen\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_ok() {
        // Running as root: permissions do not stop the read.
        return;
    }
    let mut history = CommandHistory::open(Some(dir.path().to_owned()));
    let mut failures = settle(&mut history);
    for name in ["core/next-line", "core/org-cycle"] {
        history.record(name.to_owned());
        failures.extend(settle(&mut history));
    }
    assert_eq!(failures.len(), 1, "{failures:?}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "core/help\ncore/widen\n"
    );
}

/// Two viewers sharing the state directory keep each other's commands: each
/// write merges the saved file under its own session's list.
#[test]
fn two_writers_merge_their_histories() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = CommandHistory::open(Some(dir.path().to_owned()));
    let mut second = CommandHistory::open(Some(dir.path().to_owned()));
    assert!(settle(&mut first).is_empty() && settle(&mut second).is_empty());
    first.record("core/help".to_owned());
    first.record("core/widen".to_owned());
    assert!(settle(&mut first).is_empty());
    second.record("core/org-cycle".to_owned());
    second.record("core/help".to_owned());
    assert!(settle(&mut second).is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
        "core/help\ncore/org-cycle\ncore/widen\n"
    );
    first.record("core/next-line".to_owned());
    assert!(settle(&mut first).is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
        "core/next-line\ncore/widen\ncore/help\ncore/org-cycle\n"
    );
}
