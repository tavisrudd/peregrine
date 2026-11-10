use super::*;
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn channel_created_before_input_targets_the_session_when_it_starts() {
    let (send, receive) = ui_channel(crate::wake::MODE_RESULTS);
    let wake = crate::wake::UiWake::new().unwrap();
    let before = wake.notifier.publications();
    std::thread::spawn(move || send.publish(42).unwrap())
        .join()
        .unwrap();
    assert!(wake.notifier.publications() > before);
    assert_ne!(wake.notifier.worker_bits() & crate::wake::MODE_RESULTS, 0);
    assert_eq!(receive.try_recv(), Ok(42));
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn owner_metadata_precedes_the_doorbell_and_disconnect_is_a_publication() {
    // Every live UiWake's SIGWINCH handler rings its own doorbell with
    // TERMINAL_CAUSE whenever any test in the process sends SIGWINCH, so the
    // publication count is shared with parallel tests. Assert on this channel's
    // owner bit instead, and inject a terminal wake at each step to keep that
    // independence covered.
    let owner = crate::wake::MODE_RESULTS;
    let wake = crate::wake::UiWake::new().unwrap();
    let (send, receive) = ui_channel(owner);
    let stray = || wake.notifier.notify_for(crate::wake::TERMINAL_CAUSE);
    wake.notifier.take_worker_bits();
    send.publish_with(1, || {
        stray();
        assert_eq!(wake.notifier.worker_bits() & owner, 0);
        assert_eq!(receive.try_recv(), Ok(1));
    })
    .unwrap();
    assert_ne!(wake.notifier.take_worker_bits() & owner, 0);
    send.try_publish_with(2, || {
        stray();
        assert_eq!(wake.notifier.worker_bits() & owner, 0);
        assert_eq!(receive.try_recv(), Ok(2));
    })
    .unwrap();
    assert_ne!(wake.notifier.take_worker_bits() & owner, 0);
    stray();
    drop(send);
    assert_ne!(wake.notifier.take_worker_bits() & owner, 0);
    assert_eq!(receive.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn metadata_unwind_cannot_strand_an_enqueued_result() {
    let wake = crate::wake::UiWake::new().unwrap();
    let (send, receive) = ui_channel(crate::wake::MODE_RESULTS);
    let _still_alive = send.clone();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = send.publish_with(42, || panic!("scripted metadata failure"));
    }));
    assert!(failed.is_err());
    assert_ne!(wake.notifier.worker_bits() & crate::wake::MODE_RESULTS, 0);
    assert_eq!(receive.try_recv(), Ok(42));

    let generation = wake.notifier.publications();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = send.try_publish_with(43, || panic!("scripted metadata failure"));
    }));
    assert!(failed.is_err());
    assert!(wake.notifier.publications() > generation);
    assert_eq!(receive.try_recv(), Ok(43));
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn assert_disconnected(send: &UiSender<i32>, pending: usize, first: i32) {
    let mut committed = false;
    match send.publish_with(first, || committed = true) {
        Err(mpsc::SendError(value)) if value == first => {}
        result => panic!("unexpected blocking disconnect result: {result:?}"),
    }
    assert!(!committed);
    assert_eq!(send.publication.pending.load(Ordering::Acquire), pending);

    let mut committed = false;
    match send.try_publish_with(first + 1, || committed = true) {
        Err(mpsc::TrySendError::Disconnected(value)) if value == first + 1 => {}
        result => panic!("unexpected nonblocking disconnect result: {result:?}"),
    }
    assert!(!committed);
    assert_eq!(send.publication.pending.load(Ordering::Acquire), pending);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn failed_bounded_publications_preserve_payload_callback_and_pending_count() {
    let (send, receive) = ui_sync_channel(1, 0);
    send.publish(1).unwrap();
    let pending = send.publication.pending.load(Ordering::Acquire);
    assert_eq!(pending, 1);

    let mut committed = false;
    match send.try_publish_with(2, || committed = true) {
        Err(mpsc::TrySendError::Full(2)) => {}
        result => panic!("unexpected bounded full result: {result:?}"),
    }
    assert!(!committed);
    assert_eq!(send.publication.pending.load(Ordering::Acquire), pending);

    drop(receive);
    assert_disconnected(&send, pending, 3);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn failed_unbounded_publications_preserve_payload_callback_and_pending_count() {
    let (send, receive) = ui_channel(0);
    send.publish(1).unwrap();
    let pending = send.publication.pending.load(Ordering::Acquire);
    assert_eq!(pending, 1);
    drop(receive);

    assert_disconnected(&send, pending, 2);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn blocking_publication_waits_for_bounded_capacity() {
    let (send, receive) = ui_sync_channel(1, 0);
    send.publish(1).unwrap();
    let sender = send.clone();
    let (started, started_rx) = mpsc::channel();
    let (committed, committed_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        sender
            .publish_with(2, || committed.send(()).unwrap())
            .unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while send.publication.pending.load(Ordering::Acquire) != 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "send was not admitted"
        );
        std::thread::yield_now();
    }
    assert_eq!(committed_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert_eq!(receive.try_recv(), Ok(1));
    committed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(receive.try_recv(), Ok(2));
    assert_eq!(send.publication.pending.load(Ordering::Acquire), 0);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn warm_bounded_publication_through_both_entry_points_allocates_nothing() {
    let _wake = crate::wake::UiWake::new().unwrap();
    let (send, receive) = ui_sync_channel(16, 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for value in 0..8 {
            send.publish_with(value, || {}).unwrap();
        }
        for value in 8..16 {
            send.try_publish_with(value, || {}).unwrap();
        }
    });
    assert_eq!(allocations, 0);
    for expected in 0..16 {
        assert_eq!(receive.try_recv(), Ok(expected));
    }
}
