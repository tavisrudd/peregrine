//! Panic capture for the interactive session.
//!
//! The panic hook runs before unwinding, while the viewer still holds the
//! alternate screen and raw mode, so anything the default hook prints is
//! drawn over the live screen and then erased when `TerminalGuard` leaves the
//! alternate screen. While the session runs, [`run_capturing`] replaces the
//! hook with one that records each panic instead of printing it. The report
//! for a panic on the session thread is returned as the session's error after
//! the terminal is restored. Panics on other threads are queued for the echo
//! area and `*log*` (see [`take_background_notices`]) and printed to stderr
//! once the session ends.

use std::{
    backtrace::{Backtrace, BacktraceStatus},
    io,
    panic::{self, AssertUnwindSafe, PanicHookInfo},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, ThreadId},
};

/// One recorded panic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanicReport {
    pub thread: Option<String>,
    pub message: String,
    /// `file:line:column` of the panic, when the runtime reports it.
    pub location: Option<String>,
    /// Rendered backtrace, present only when backtraces are enabled.
    pub backtrace: Option<String>,
}

/// Result of running a body under [`capture_panics`].
pub struct Captured<T> {
    /// The body's value, or the report of the panic that unwound it.
    pub outcome: Result<T, PanicReport>,
    /// Panics recorded on other threads while the body ran.
    pub background: Vec<PanicReport>,
}

/// Background panic reports kept, in each of the lists below: a report
/// beyond this many drops the oldest, so a worker that keeps panicking
/// cannot grow the inbox for the rest of the session.
const MAX_BACKGROUND_REPORTS: usize = 32;

/// Appends `report`, dropping the oldest when the list is full.
fn push_bounded(reports: &mut Vec<PanicReport>, report: PanicReport) {
    if reports.len() >= MAX_BACKGROUND_REPORTS {
        reports.remove(0);
    }
    reports.push(report);
}

struct Inbox {
    owner: ThreadId,
    owner_report: Option<PanicReport>,
    background: Vec<PanicReport>,
    unread: crate::worker::UiReceiver<PanicReport>,
    notices: crate::worker::UiSender<PanicReport>,
}

static INBOX: Mutex<Option<Inbox>> = Mutex::new(None);

thread_local! {
    /// The notice for the latest panic recorded on this thread, so a worker
    /// that catches its own panic can report the same detail.
    static THREAD_NOTICE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Takes the notice for the latest panic recorded on the calling thread.
/// `WorkerJob` uses it so the job's error carries the panic's location and
/// message instead of a generic "worker panicked", which would replace the
/// detailed notice in the echo area.
pub fn take_thread_notice() -> Option<String> {
    THREAD_NOTICE.with(|notice| notice.borrow_mut().take())
}
/// Set when `unread` is non-empty, so the event loop can skip the lock.
static BACKGROUND_PENDING: AtomicBool = AtomicBool::new(false);

/// Runs the interactive session body with panic capture.
///
/// A panic on this thread becomes an `io::Error` carrying the full report.
/// Background panic reports are printed to stderr after `body` returns, when
/// the terminal guard inside it has already restored the terminal.
pub fn run_capturing<T>(body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let captured = capture_panics(body);
    // Each background report carries the prefix `main` puts on the session
    // error, so every report in the output starts the same way.
    let background = captured
        .background
        .iter()
        .map(|report| format!("peregrine: {}", format_report(report)))
        .collect::<Vec<_>>();
    match captured.outcome {
        Ok(result) => {
            if !background.is_empty() {
                eprintln!("{}", background.join("\n"));
            }
            result
        }
        Err(report) => {
            let text = std::iter::once(format_report(&report))
                .chain(background)
                .collect::<Vec<_>>()
                .join("\n");
            Err(io::Error::other(text))
        }
    }
}

/// Runs `body` with a recording panic hook and restores the previous hook
/// afterwards, whether or not `body` panicked.
pub fn capture_panics<T>(body: impl FnOnce() -> T) -> Captured<T> {
    let (notices, unread) =
        crate::worker::ui_sync_channel(MAX_BACKGROUND_REPORTS, crate::wake::PANIC_NOTICES);
    *lock_inbox() = Some(Inbox {
        owner: thread::current().id(),
        owner_report: None,
        background: Vec::new(),
        unread,
        notices,
    });
    BACKGROUND_PENDING.store(false, Ordering::Release);
    let previous = panic::take_hook();
    panic::set_hook(Box::new(record_panic));
    let result = panic::catch_unwind(AssertUnwindSafe(body));
    drop(panic::take_hook());
    panic::set_hook(previous);
    let inbox = lock_inbox().take();
    BACKGROUND_PENDING.store(false, Ordering::Release);
    let (owner_report, background) =
        inbox.map_or_default(|inbox| (inbox.owner_report, inbox.background));
    let outcome = result.map_err(|payload| {
        owner_report.unwrap_or_else(|| PanicReport {
            thread: crate::worker::current_thread_name(),
            message: payload_message(payload.as_ref()),
            location: None,
            backtrace: None,
        })
    });
    Captured {
        outcome,
        background,
    }
}

/// One-line summaries of background panics recorded since the last call,
/// for the echo area and `*log*`. Cheap when nothing is pending.
pub fn take_background_notices() -> Vec<String> {
    // The relaxed load keeps the common case to a plain read of the flag.
    if !BACKGROUND_PENDING.load(Ordering::Relaxed)
        || !BACKGROUND_PENDING.swap(false, Ordering::AcqRel)
    {
        return Vec::new();
    }
    let unread = lock_inbox()
        .as_mut()
        .map_or_default(|inbox| inbox.unread.try_iter().collect::<Vec<_>>());
    unread.iter().map(background_notice).collect()
}

/// Formats a report for the terminal after the session ends.
pub fn format_report(report: &PanicReport) -> String {
    let thread = report.thread.as_deref().unwrap_or("<unnamed>");
    let mut text = format!("internal error: thread '{thread}' panicked");
    if let Some(location) = &report.location {
        text.push_str(" at ");
        text.push_str(location);
    }
    text.push_str(":\n");
    text.push_str(&report.message);
    match &report.backtrace {
        Some(backtrace) => {
            text.push_str("\nstack backtrace:\n");
            text.push_str(backtrace.trim_end());
        }
        None => text.push_str("\nnote: set RUST_BACKTRACE=1 to include a backtrace"),
    }
    text
}

/// Frame names that mark the panic machinery in a backtrace.
const PANIC_MACHINERY_FRAMES: [&str; 3] = [
    "rust_begin_unwind",
    "panic_with_hook",
    "begin_panic_handler",
];

/// Drops the hook and panic-machinery frames from a rendered backtrace: every
/// frame up to the last one naming the panic machinery, plus the frame after
/// it (`core::panicking::panic_fmt`), so the output starts at the code that
/// panicked. Returns the backtrace unchanged when no marker frame is found.
pub fn trim_hook_frames(backtrace: &str) -> String {
    let lines = backtrace.lines().collect::<Vec<_>>();
    let frame_starts = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_frame_start(line))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let marker = frame_starts.iter().rposition(|&start| {
        PANIC_MACHINERY_FRAMES
            .iter()
            .any(|name| lines[start].contains(name))
    });
    match marker.and_then(|marker| frame_starts.get(marker + 2)) {
        Some(&first_kept) => lines[first_kept..].join("\n"),
        None => backtrace.to_owned(),
    }
}

/// A frame line looks like `  12: symbol::path`.
fn is_frame_start(line: &str) -> bool {
    line.trim_start()
        .split_once(": ")
        .is_some_and(|(number, _)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn background_notice(report: &PanicReport) -> String {
    let thread = report.thread.as_deref().unwrap_or("<unnamed>");
    let first_line = report.message.lines().next().unwrap_or_default();
    match &report.location {
        Some(location) => {
            format!("Internal error: thread '{thread}' panicked at {location}: {first_line}")
        }
        None => format!("Internal error: thread '{thread}' panicked: {first_line}"),
    }
}

/// Highlight workers (the renderer's code-block highlighting) catch their own
/// panics, since bat grammars can panic on valid input, and fall back to plain
/// text, so neither this capture nor the renderer's worker panic hook reports
/// them. They are known by their thread name.
pub fn is_expected_worker_panic(thread_name: &str) -> bool {
    thread_name.starts_with("pere-highlight-")
}

fn record_panic(info: &PanicHookInfo<'_>) {
    let name = crate::worker::current_thread_name();
    if name.as_deref().is_some_and(is_expected_worker_panic) {
        return;
    }
    let backtrace = Backtrace::capture();
    let report = PanicReport {
        thread: name,
        message: payload_message(info.payload()),
        location: info.location().map(|location| {
            format!(
                "{}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            )
        }),
        backtrace: (backtrace.status() == BacktraceStatus::Captured)
            .then(|| trim_hook_frames(&backtrace.to_string())),
    };
    let mut inbox = lock_inbox();
    let Some(inbox) = inbox.as_mut() else {
        return;
    };
    if thread::current().id() == inbox.owner {
        // Keep the latest: an earlier panic on this thread was caught
        // somewhere inside the session, so the last one is what unwound it.
        inbox.owner_report = Some(report);
    } else {
        let notice = background_notice(&report);
        THREAD_NOTICE.with(|slot| *slot.borrow_mut() = Some(notice));
        push_bounded(&mut inbox.background, report.clone());
        let commit = || BACKGROUND_PENDING.store(true, Ordering::Release);
        if let Err(std::sync::mpsc::TrySendError::Full(report)) =
            inbox.notices.try_publish_with(report, commit)
        {
            // Preserve the existing bounded inbox's newest-report policy.
            let _ = inbox.unread.try_recv();
            let _ = inbox.notices.try_publish_with(report, commit);
        }
    }
}

fn payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_else(|| "unknown panic".to_owned())
}

fn lock_inbox() -> std::sync::MutexGuard<'static, Option<Inbox>> {
    INBOX.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
