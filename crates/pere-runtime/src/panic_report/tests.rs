use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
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
    let backtrace = "   0: pere::tui::panic_report::record_panic
             at ./src/tui/panic_report.rs:168:21
   1: core::ops::function::Fn::call
   2: std::panicking::panic_with_hook
   3: std::panicking::panic_handler::{{closure}}
   4: std::sys::backtrace::__rust_end_short_backtrace
   5: __rustc::rust_begin_unwind
             at /rustc/library/std/src/panicking.rs:697:5
   6: core::panicking::panic_fmt
   7: pere::tui::run_core
             at ./src/tui.rs:8278:13
   8: main
";
    assert_eq!(
        trim_hook_frames(backtrace),
        "   7: pere::tui::run_core\n             at ./src/tui.rs:8278:13\n   8: main"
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
            .name("pere-test-stage".to_owned())
            .spawn(|| panic!("stage failed"))
            .unwrap();
        assert!(worker.join().is_err());
        (line, take_background_notices(), take_background_notices())
    });
    let (line, notices, second) = captured.outcome.expect("body returns");
    // Other tests run in parallel; only look at this test's thread.
    let notices: Vec<_> = notices
        .into_iter()
        .filter(|notice| notice.contains("'pere-test-stage'"))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(&format!("{}:{line}:", file!())),
        "{notices:?}"
    );
    assert!(
        !second
            .iter()
            .any(|notice| notice.contains("'pere-test-stage'"))
    );
    let background: Vec<_> = captured
        .background
        .iter()
        .filter(|report| report.thread.as_deref() == Some("pere-test-stage"))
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
            .name("pere-panic-doorbell".to_owned())
            .spawn(|| panic!("direct panic notice"))
            .unwrap();
        assert!(worker.join().is_err());
        // A fallback SIGWINCH can only set TERMINAL_CAUSE, never this bit.
        assert_ne!(wake.notifier.worker_bits() & crate::wake::PANIC_NOTICES, 0);
        assert!(
            take_background_notices()
                .iter()
                .any(|notice| notice.contains("direct panic notice"))
        );
    });
    assert!(captured.outcome.is_ok());
}

#[test]
fn background_reports_keep_only_the_most_recent() {
    // The bounded inbox is process-wide: a concurrent test's background panic
    // would evict one of the flood's reports, so the flood runs alone.
    if !crate::test_support::run_isolated(
        "panic_report::tests::background_reports_keep_only_the_most_recent",
        |_| {},
    ) {
        return;
    }
    let _guard = hook_guard();
    let captured = capture_panics(|| {
        for index in 0..MAX_BACKGROUND_REPORTS + 5 {
            let worker = thread::Builder::new()
                .name("pere-test-flood".to_owned())
                .spawn(move || panic!("flood {index}"))
                .unwrap();
            assert!(worker.join().is_err());
        }
        take_background_notices()
    });
    let messages: Vec<_> = captured
        .background
        .iter()
        .filter(|report| report.thread.as_deref() == Some("pere-test-flood"))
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
            .name("pere-highlight-test".to_owned())
            .spawn(|| panic!("grammar bug"))
            .unwrap();
        assert!(worker.join().is_err());
    });
    assert!(captured.outcome.is_ok());
    assert!(
        !captured
            .background
            .iter()
            .any(|report| report.thread.as_deref() == Some("pere-highlight-test"))
    );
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
        let line = line!() + 1;
        let job = crate::worker::WorkerJob::<()>::spawn("Panic test", |_| panic!("job exploded"));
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
    assert!(error.contains("'pere-panic-test' panicked at"), "{error}");
    assert!(error.contains(&format!("{}:{line}:", file!())), "{error}");
    assert!(error.contains("job exploded"), "{error}");
}
