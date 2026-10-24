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
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    thread::{self, ThreadId},
};

/// One recorded panic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanicReport {
    pub(crate) thread: Option<String>,
    pub(crate) message: String,
    /// `file:line:column` of the panic, when the runtime reports it.
    pub(crate) location: Option<String>,
    /// Rendered backtrace, present only when backtraces are enabled.
    pub(crate) backtrace: Option<String>,
}

/// Result of running a body under [`capture_panics`].
pub(crate) struct Captured<T> {
    /// The body's value, or the report of the panic that unwound it.
    pub(crate) outcome: Result<T, PanicReport>,
    /// Panics recorded on other threads while the body ran.
    pub(crate) background: Vec<PanicReport>,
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
pub(crate) fn take_thread_notice() -> Option<String> {
    THREAD_NOTICE.with(|notice| notice.borrow_mut().take())
}
/// Set when `unread` is non-empty, so the event loop can skip the lock.
static BACKGROUND_PENDING: AtomicBool = AtomicBool::new(false);

/// Runs the interactive session body with panic capture.
///
/// A panic on this thread becomes an `io::Error` carrying the full report.
/// Background panic reports are printed to stderr after `body` returns, when
/// the terminal guard inside it has already restored the terminal.
pub(crate) fn run_capturing<T>(body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let captured = capture_panics(body);
    // Each background report carries the prefix `main` puts on the session
    // error, so every report in the output starts the same way.
    let background = captured
        .background
        .iter()
        .map(|report| format!("org-view: {}", format_report(report)))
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
pub(crate) fn capture_panics<T>(body: impl FnOnce() -> T) -> Captured<T> {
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
    let (owner_report, background) = inbox
        .map(|inbox| (inbox.owner_report, inbox.background))
        .unwrap_or_default();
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
pub(crate) fn take_background_notices() -> Vec<String> {
    // The relaxed load keeps the common case to a plain read of the flag.
    if !BACKGROUND_PENDING.load(Ordering::Relaxed)
        || !BACKGROUND_PENDING.swap(false, Ordering::AcqRel)
    {
        return Vec::new();
    }
    let unread = lock_inbox()
        .as_mut()
        .map(|inbox| inbox.unread.try_iter().collect::<Vec<_>>())
        .unwrap_or_default();
    unread.iter().map(background_notice).collect()
}

/// Formats a report for the terminal after the session ends.
pub(crate) fn format_report(report: &PanicReport) -> String {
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
pub(crate) fn trim_hook_frames(backtrace: &str) -> String {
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

fn record_panic(info: &PanicHookInfo<'_>) {
    let name = crate::worker::current_thread_name();
    if name
        .as_deref()
        .is_some_and(crate::render::is_expected_worker_panic)
    {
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
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    /// The panic hook is process-global; serialize every test that swaps it.
    static HOOK_TESTS: Mutex<()> = Mutex::new(());

    fn hook_guard() -> std::sync::MutexGuard<'static, ()> {
        HOOK_TESTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn session_panic_reports_file_and_line() {
        let _guard = hook_guard();
        let line = line!() + 2;
        let result = run_capturing(|| -> io::Result<()> {
            panic!("deliberate session panic");
        });
        let text = result.expect_err("panic becomes an error").to_string();
        assert!(text.contains("deliberate session panic"), "{text}");
        assert!(
            text.contains(&format!("{}:{line}:", file!())),
            "report should name {}:{line}: {text}",
            file!()
        );
        assert!(
            text.contains("RUST_BACKTRACE=1") != text.contains("stack backtrace:"),
            "exactly one of hint or backtrace: {text}"
        );
    }

    #[test]
    fn previous_hook_is_restored_after_capture() {
        let _guard = hook_guard();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let test_thread = thread::current().id();
        // Panics from other tests go to the original hook, so they are
        // neither counted here nor swallowed.
        let original: Arc<dyn Fn(&PanicHookInfo<'_>) + Send + Sync> = Arc::from(panic::take_hook());
        let forward = Arc::clone(&original);
        panic::set_hook(Box::new(move |info| {
            if thread::current().id() == test_thread {
                counter.fetch_add(1, Ordering::SeqCst);
            } else {
                forward(info);
            }
        }));

        let captured = capture_panics(|| panic!("captured, not counted"));
        assert!(captured.outcome.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let _ = panic::catch_unwind(|| panic!("after capture"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        drop(panic::take_hook());
        panic::set_hook(Box::new(move |info| original(info)));
    }

    #[test]
    fn session_report_keeps_the_latest_panic() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            let _ = panic::catch_unwind(|| panic!("caught inside the session"));
            panic!("the panic that ended the session");
        });
        let report = captured.outcome.expect_err("body panicked");
        assert_eq!(report.message, "the panic that ended the session");
    }

    #[test]
    fn backtrace_trimming_starts_at_the_panicking_frame() {
        let backtrace = "   0: org_view::tui::panic_report::record_panic
             at ./src/tui/panic_report.rs:168:21
   1: core::ops::function::Fn::call
   2: std::panicking::panic_with_hook
   3: std::panicking::panic_handler::{{closure}}
   4: std::sys::backtrace::__rust_end_short_backtrace
   5: __rustc::rust_begin_unwind
             at /rustc/library/std/src/panicking.rs:697:5
   6: core::panicking::panic_fmt
   7: org_view::tui::run_core
             at ./src/tui.rs:8278:13
   8: main
";
        assert_eq!(
            trim_hook_frames(backtrace),
            "   7: org_view::tui::run_core\n             at ./src/tui.rs:8278:13\n   8: main"
        );
        let unmarked = "   0: some::frame\n   1: main\n";
        assert_eq!(trim_hook_frames(unmarked), unmarked);
    }

    #[test]
    fn background_panics_are_queued_not_printed() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            let line = line!() + 3;
            let worker = thread::Builder::new()
                .name("ov-test-stage".to_owned())
                .spawn(|| panic!("stage failed"))
                .unwrap();
            assert!(worker.join().is_err());
            (line, take_background_notices(), take_background_notices())
        });
        let (line, notices, second) = captured.outcome.expect("body returns");
        // Other tests run in parallel; only look at this test's thread.
        let notices: Vec<_> = notices
            .into_iter()
            .filter(|notice| notice.contains("'ov-test-stage'"))
            .collect();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains(&format!("{}:{line}:", file!())),
            "{notices:?}"
        );
        assert!(!second
            .iter()
            .any(|notice| notice.contains("'ov-test-stage'")));
        let background: Vec<_> = captured
            .background
            .iter()
            .filter(|report| report.thread.as_deref() == Some("ov-test-stage"))
            .collect();
        assert_eq!(background.len(), 1);
        assert_eq!(background[0].message, "stage failed");
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn panic_notice_created_before_input_rings_the_session_directly() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            // The inbox channel exists before the terminal session binds it.
            let wake = crate::wake::UiWake::new().unwrap();
            let worker = thread::Builder::new()
                .name("ov-panic-doorbell".to_owned())
                .spawn(|| panic!("direct panic notice"))
                .unwrap();
            assert!(worker.join().is_err());
            // A fallback SIGWINCH can only set TERMINAL_CAUSE, never this bit.
            assert_ne!(wake.notifier.worker_bits() & crate::wake::PANIC_NOTICES, 0);
            assert!(take_background_notices()
                .iter()
                .any(|notice| notice.contains("direct panic notice")));
        });
        assert!(captured.outcome.is_ok());
    }

    #[test]
    fn background_reports_keep_only_the_most_recent() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            for index in 0..MAX_BACKGROUND_REPORTS + 5 {
                let worker = thread::Builder::new()
                    .name("ov-test-flood".to_owned())
                    .spawn(move || panic!("flood {index}"))
                    .unwrap();
                assert!(worker.join().is_err());
            }
            take_background_notices()
        });
        let messages: Vec<_> = captured
            .background
            .iter()
            .filter(|report| report.thread.as_deref() == Some("ov-test-flood"))
            .map(|report| report.message.clone())
            .collect();
        let last = MAX_BACKGROUND_REPORTS + 4;
        assert_eq!(messages.len(), MAX_BACKGROUND_REPORTS, "{messages:?}");
        assert_eq!(messages.last().unwrap(), &format!("flood {last}"));
        assert_eq!(messages[0], "flood 5");
        let notices = captured.outcome.expect("body returns");
        assert!(notices.len() <= MAX_BACKGROUND_REPORTS);
    }

    #[test]
    fn expected_highlight_worker_panics_are_ignored() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            let worker = thread::Builder::new()
                .name("ov-highlight-test".to_owned())
                .spawn(|| panic!("grammar bug"))
                .unwrap();
            assert!(worker.join().is_err());
        });
        assert!(captured.outcome.is_ok());
        assert!(!captured
            .background
            .iter()
            .any(|report| report.thread.as_deref() == Some("ov-highlight-test")));
    }

    #[test]
    fn report_format_includes_backtrace_or_hint() {
        let mut report = PanicReport {
            thread: Some("main".to_owned()),
            message: "boom".to_owned(),
            location: Some("src/tui.rs:10:5".to_owned()),
            backtrace: None,
        };
        assert_eq!(
            format_report(&report),
            "internal error: thread 'main' panicked at src/tui.rs:10:5:\nboom\n\
             note: set RUST_BACKTRACE=1 to include a backtrace"
        );
        report.backtrace = Some("   0: frame\n".to_owned());
        assert_eq!(
            format_report(&report),
            "internal error: thread 'main' panicked at src/tui.rs:10:5:\nboom\n\
             stack backtrace:\n   0: frame"
        );
    }

    #[test]
    fn worker_job_errors_keep_the_detailed_panic_notice() {
        let _guard = hook_guard();
        let captured = capture_panics(|| {
            let line = line!() + 2;
            let job =
                crate::worker::WorkerJob::<()>::spawn("Panic test", |_| panic!("job exploded"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let error = loop {
                if let Some(result) = job.poll() {
                    break result.unwrap_err();
                }
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(std::time::Duration::from_millis(1));
            };
            (line, error)
        });
        let (line, error) = captured.outcome.expect("body returns");
        assert!(error.contains("'ov-panic-test' panicked at"), "{error}");
        assert!(error.contains(&format!("{}:{line}:", file!())), "{error}");
        assert!(error.contains("job exploded"), "{error}");
    }
}
