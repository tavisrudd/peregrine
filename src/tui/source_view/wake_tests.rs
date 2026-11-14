//! Shared publication and owner completion hooks for syntax results.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn setup(total: usize) -> WorkerSetup {
    WorkerSetup {
        parsed_lines: Arc::new(AtomicUsize::new(0)),
        source: Arc::new(crate::resource::ResourceBytes::new(
            "plain source row\n".repeat(total).into_bytes(),
        )),
        line_starts: None,
        path: PathBuf::from("highlight-wake.txt"),
        total,
        delta_rows: None,
        full_eligible: true,
        demand: HighlightDemand::FullCache,
        typed_eligible: true,
        highlight: crate::mode::FUNDAMENTAL_MODE.highlight(),
        syntax: SyntaxColours::default(),
    }
}

#[test]
fn requested_rows_and_completion_retain_the_owner_completion_hook() {
    let (requests, input) = mpsc::channel();
    let (output, results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let notifications = Arc::new(AtomicUsize::new(0));
    let notified = notifications.clone();
    requests
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![0],
            visible: None,
            full_pass: true,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let worker = thread::spawn(move || {
        highlight_worker_notifying(setup(CHUNK * 3), input, output, None, || {
            notified.fetch_add(1, Ordering::Relaxed);
        });
    });
    let mut chunks = Vec::new();
    loop {
        match results.recv_timeout(Duration::from_secs(10)).unwrap() {
            HighlightResult::Chunk { chunk, rows, .. } => {
                assert!(rows.is_ok());
                chunks.push(chunk);
            }
            HighlightResult::FullComplete(result, _, _) => {
                assert!(result.is_ok());
                break;
            }
        }
    }
    drop(requests);
    worker.join().unwrap();
    assert_eq!(chunks, [0, 1, 2]);
    assert_eq!(notifications.load(Ordering::Relaxed), 2);
}

#[test]
fn successful_publication_precedes_notification_and_disconnect_never_notifies() {
    let (output, results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let mut notifications = 0;
    assert!(publish_highlight_result(&output, 1, true, &mut || {
        assert_eq!(results.try_recv().unwrap(), 1);
        notifications += 1;
    }));
    assert!(publish_highlight_result(&output, 2, false, &mut || {
        notifications += 1;
    }));
    assert_eq!(results.try_recv().unwrap(), 2);
    assert_eq!(notifications, 1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(publish_highlight_result(&output, 3, true, &mut || {
            assert_eq!(results.try_recv().unwrap(), 3);
            notifications += 1;
        }));
    });
    assert_eq!(allocations, 0, "warm publication and notification");
    assert_eq!(notifications, 2);
    drop(results);
    assert!(!publish_highlight_result(&output, 4, true, &mut || {
        notifications += 1;
    }));
    assert_eq!(notifications, 2);
}

#[test]
fn an_idle_source_service_poll_does_not_allocate() {
    let (_outline_output, outline_results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let (demand, _results) = service::SourceService::start(
        setup(0),
        Arc::new(()),
        service::OutlineWork::new(outline_results, None),
    )
    .unwrap();
    demand.poll();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            demand.poll();
        }
    });
    assert_eq!(allocations, 0);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn source_service_and_opener_publish_directly_without_sigwinch() {
    const CASE: &str = "PERE_TEST_SOURCE_DIRECT_EPOCH";
    if std::env::var_os(CASE).is_none() {
        use std::os::unix::process::CommandExt;
        for startup in ["before", "after"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
            .args(["--exact", "tui::source_view::wake_tests::source_service_and_opener_publish_directly_without_sigwinch", "--nocapture"])
            .env(CASE, startup);
            // SAFETY: only async-signal-safe mask operations run between fork and
            // exec. All threads of the isolated test inherit blocked SIGWINCH, so
            // a kernel signal cannot masquerade as direct doorbell publication.
            unsafe {
                child.pre_exec(|| {
                    let mut blocked = std::mem::zeroed();
                    libc::sigemptyset(&mut blocked);
                    libc::sigaddset(&mut blocked, libc::SIGWINCH);
                    if libc::sigprocmask(libc::SIG_BLOCK, &blocked, std::ptr::null_mut()) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    }

    // Alone in this child: a fallback must reach sigpending below, not be withheld.
    crate::wake::test_signals::deliver_in_this_process();
    let before_input = std::env::var(CASE).unwrap() == "before";
    let wake = (!before_input).then(|| crate::wake::UiWake::new().unwrap());
    let token = Arc::new(());
    let (_outline_output, outline_results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let (demand, results) = service::SourceService::start(
        setup(CHUNK),
        token.clone(),
        service::OutlineWork::new(outline_results, None),
    )
    .unwrap();
    let wake = wake.unwrap_or_else(|| crate::wake::UiWake::new().unwrap());
    wake.notifier.take_worker_bits();
    demand
        .send(Request {
            epoch: 0,
            chunks: vec![0],
            visible: None,
            full_pass: false,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        })
        .unwrap();
    assert!(wake.poll(Duration::from_secs(5)).unwrap());
    assert_ne!(wake.notifier.worker_bits() & crate::wake::SOURCE_RESULTS, 0);
    // The runner takes one word per wake. Only its source bit enters C903's
    // optional-work word; neither generic results nor notices request demand.
    let mask = wake.notifier.take_worker_bits();
    let unrelated = crate::wake::WORKER_RESULTS | crate::wake::EXTERNAL_NOTICES;
    let dirty = super::super::frame_state::SOURCE_DEMAND_DIRTY
        | super::super::input_orchestration::source_results_dirty(mask | unrelated, true);
    assert_eq!(
        dirty,
        super::super::frame_state::SOURCE_DEMAND_DIRTY
            | super::super::frame_state::SOURCE_RESULTS_DIRTY
    );
    assert_eq!(
        super::super::input_orchestration::source_results_dirty(unrelated, false),
        0
    );
    demand.poll();
    assert!(
        results
            .try_iter()
            .any(|result| matches!(result, HighlightResult::Chunk { rows: Ok(_), .. }))
    );
    wake.notifier.take_worker_bits();
    drop(demand);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&token) != 1 {
        assert!(
            std::time::Instant::now() < until,
            "source worker did not stop"
        );
        thread::yield_now();
    }

    assert_ne!(
        wake.notifier.take_worker_bits() & crate::wake::SOURCE_RESULTS,
        0,
        "terminal publication lost the requesting session notifier"
    );
    // The worker has stopped, so no concurrent source publication can refill it.
    assert_eq!(wake.notifier.take_worker_bits(), 0);
    let mut command = std::process::Command::new("sh");
    command.args(["-c", "exit 3"]);
    assert!(crate::tui::external::take_notices().is_empty());
    let mut owner = crate::tui::external::OpenerRequests::default();
    crate::tui::external::opener_wake_fixture(&mut owner, command);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while wake.notifier.worker_bits() & crate::wake::EXTERNAL_NOTICES == 0 {
        assert!(
            std::time::Instant::now() < until,
            "opener did not notify UI"
        );
        thread::yield_now();
    }
    let completed = owner.collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed[0].result,
        Err("Browser opener exited with status 3".into())
    );
    assert!(owner.collect().is_empty());
    wake.notifier.take_worker_bits();
    crate::worker::WorkerJob::<()>::fail_next_start_for_test();
    crate::tui::external::opener_wake_fixture(&mut owner, std::process::Command::new("sh"));
    assert_ne!(
        wake.notifier.worker_bits() & crate::wake::EXTERNAL_NOTICES,
        0
    );
    let failed = owner.collect().pop().unwrap();
    assert_eq!(failed.target, "epoch target");
    assert!(failed.context.is_some());
    assert!(
        failed
            .result
            .unwrap_err()
            .contains("scripted start failure")
    );
    assert!(owner.collect().is_empty());

    // SAFETY: sigpending initializes the valid, writable set on success.
    let pending = unsafe {
        let mut pending = std::mem::zeroed();
        assert_eq!(libc::sigpending(&mut pending), 0);
        libc::sigismember(&pending, libc::SIGWINCH)
    };
    assert_eq!(pending, 0, "ordinary producers sent SIGWINCH");
}

#[test]
fn provisional_partial_rows_remain_available_beside_exact_peer_rows() {
    let (_outline_output, outline_results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let (demand, _results) = service::SourceService::start(
        setup(4),
        Arc::new(()),
        service::OutlineWork::new(outline_results, None),
    )
    .unwrap();
    let service = demand.service();
    let result = |offset, approximate| {
        let mut rows = vec![String::new(); 4];
        rows[offset] = format!("row {offset}");
        HighlightResult::Chunk {
            epoch: 0,
            chunk: 0,
            visible: Some(vec![offset]),
            rows: Ok(Arc::new(rows)),
            typed: None,
            syntax: SyntaxColours::default(),
            approximate,
        }
    };
    service.prepare_publication(result(0, false)).unwrap();
    service.prepare_publication(result(1, true)).unwrap();
    let HighlightResult::Chunk {
        visible,
        rows: Ok(rows),
        ..
    } = service.prepare_publication(result(2, true)).unwrap()
    else {
        panic!("partial provisional rows");
    };
    assert_eq!(visible, Some(vec![1, 2]));
    assert_eq!(
        (&rows[1], &rows[2]),
        (&"row 1".to_owned(), &"row 2".to_owned())
    );
    let HighlightResult::Chunk {
        visible,
        rows: Ok(rows),
        ..
    } = service.prepare_publication(result(3, false)).unwrap()
    else {
        panic!("partial exact rows");
    };
    assert_eq!(visible, Some(vec![0, 3]));
    assert_eq!(
        (&rows[0], &rows[3]),
        (&"row 0".to_owned(), &"row 3".to_owned())
    );
}
