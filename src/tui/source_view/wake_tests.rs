//! Source publication notification follows demand, not background parse progress.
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
fn requested_rows_and_completion_wake_but_background_chunks_stay_quiet() {
    let (requests, input) = mpsc::channel();
    let (output, results) = mpsc::channel();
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
    let (output, results) = mpsc::channel();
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
    let (_outline_output, outline_results) = mpsc::channel();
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
