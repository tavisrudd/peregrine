use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn chunk_drains_data_published_between_the_empty_read_and_the_stop_check() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::chunk_drains_data_published_between_the_empty_read_and_the_stop_check",
        |_| {},
    ) {
        return;
    }
    let (listener, mut writer) = socket_listener();
    let control = Arc::clone(&listener.control);
    // After the empty ring read the listener publishes its last byte, then its
    // end record and the stop flag.
    *listener.before_stop_check.borrow_mut() = Some(Box::new(move || {
        writer.write_all(b"x").unwrap();
        drop(writer);
        crate::test_fixtures::poll_until(
            || control.stopped.load(Ordering::Acquire).then_some(()),
            "the listener stop",
        );
    }));
    let mut bytes = [0; 1024];
    let chunk = listener.chunk(&mut bytes, None, false);
    assert!(
        matches!(chunk, Ok(Some(Chunk::Data { len: 1, .. }))),
        "the last byte was dropped at end of input (error: {})",
        chunk.is_err()
    );
    assert_eq!(bytes[0], b'x');
    let ended = listener.chunk(&mut bytes, None, false);
    assert!(ended.is_err(), "end of input follows the data");
}

#[test]
fn fence_waits_for_the_whole_published_prefix() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::fence_waits_for_the_whole_published_prefix",
        |_| {},
    ) {
        return;
    }
    let (listener, mut writer) = socket_listener();
    let ticket = listener.fence(3).unwrap();
    writer.write_all(b"ab").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while listener.published_bytes() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(listener.fence_receipt(ticket), None);
    writer.write_all(b"c").unwrap();
    while listener.fence_receipt(ticket).is_none() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(listener.fence_receipt(ticket), Some(3));
    let mut bytes = [0; 1024];
    let mut received = Vec::new();
    while received.len() < 3 {
        if let Some(Chunk::Data { len, .. }) = listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
        {
            received.extend_from_slice(&bytes[..len]);
        }
    }
    assert_eq!(received, b"abc");
}

#[test]
fn fence_receipt_does_not_hide_an_incomplete_decoder_prefix() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::fence_receipt_does_not_hide_an_incomplete_decoder_prefix",
        |_| {},
    ) {
        return;
    }
    let (listener, mut writer) = socket_listener();
    let listener = Rc::new(listener);
    let (_guard, progress) = super::super::ingress::install(
        Box::new(Input(Rc::clone(&listener))),
        super::super::ESC_WINDOW,
        true,
    );
    let progress = progress.unwrap();
    *listener.ingress_progress.borrow_mut() = Some(Rc::clone(&progress));
    super::super::LISTENER.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&listener)));
    let ticket = listener.fence(2).unwrap();
    writer.write_all(b"\x1b[").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while listener.fence_receipt(ticket).is_none() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!crossterm::event::poll(Duration::ZERO).unwrap());
    assert_eq!(progress.get().consumed, 2);
    assert!(
        !progress.get().boundary,
        "the decoder cannot certify a partial CSI"
    );
    writer.write_all(b"A").unwrap();
    while listener.published_bytes() < 3 || !listener.consumer.borrow_mut().ready() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(crossterm::event::poll(Duration::ZERO).unwrap());
    assert!(progress.get().retained);
    assert!(progress.get().boundary);
    crossterm::event::read().unwrap();
    assert!(!progress.get().retained);
    let complete = listener.fence(3).unwrap();
    while listener.fence_receipt(complete).is_none() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(
                super::super::barrier_progress(complete)
                    .is_some_and(|progress| progress.receipt.is_some())
            );
        }
    });
    assert_eq!(allocations, 0);
    super::super::LISTENER.with(|slot| {
        slot.borrow_mut().take();
    });
}
#[test]
fn publication_generation_survives_hint_clears_and_bounded_drains() {
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::publication_generation_survives_hint_clears_and_bounded_drains",
        |_| {},
    ) {
        return;
    }
    let (listener, _writer) = socket_listener();
    listener.active(false);
    let (send, receive) = crate::worker::ui_channel(0);
    listener.begin_collection();
    listener.collection_complete();
    send.publish(1).unwrap();
    send.publish(2).unwrap();
    listener
        .wake
        .notifier
        .lines
        .doorbell
        .worker_bits
        .fetch_and(!u64::from(u32::MAX), Ordering::AcqRel);
    let mut bytes = [0; 1024];
    assert!(
        listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none()
    );
    // The zero-time probe and clearing the optional hint cannot acknowledge
    // either publication before its collection boundary, even indefinitely.
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(listener.chunk(&mut bytes, None, false).unwrap().is_none());
    });
    assert_eq!(allocations, 0);
    assert_eq!(listener.begin_collection(), 0);
    assert_eq!(receive.try_recv(), Ok(1));
    listener.collection_complete();
    assert!(
        listener.worker_ready(),
        "bounded drain left a queued result"
    );
    listener.begin_collection();
    assert_eq!(receive.try_recv(), Ok(2));
    // A publication after the captured collection generation also survives.
    send.publish(3).unwrap();
    listener.collection_complete();
    assert!(listener.worker_ready());
    listener.begin_collection();
    assert_eq!(receive.try_recv(), Ok(3));
    listener.collection_complete();
    listener.begin_collection();
    assert_eq!(
        receive.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    listener.collection_complete();
    assert!(!listener.worker_ready());
}

#[test]
fn counter_wrap_retains_the_consumed_kernel_collection_obligation() {
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::counter_wrap_retains_the_consumed_kernel_collection_obligation",
        |_| {},
    ) {
        return;
    }
    let (listener, _writer) = socket_listener();
    listener.begin_collection();
    listener.collection_complete();
    let (send, receive) = crate::worker::ui_channel(0);
    listener
        .wake
        .notifier
        .lines
        .doorbell
        .worker_bits
        .store(u64::from(u32::MAX) << 32, Ordering::Release);
    send.publish(42).unwrap();
    assert_eq!(listener.wake.notifier.worker_word(), 0);
    // The socket is still readable. Consuming it must force collection
    // despite an exactly wrapped, unnamed notification count.
    listener.consume().unwrap();
    assert!(listener.worker_ready());
    listener.begin_collection();
    assert!(listener.collection_pending());
    assert_eq!(receive.try_recv(), Ok(42));
    listener.collection_complete();
}

#[test]
fn every_owner_publication_wakes_both_idle_paths_without_a_bit_gate() {
    const CASE: &str = "PERE_TEST_DOORBELL_OWNERS";
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::every_owner_publication_wakes_both_idle_paths_without_a_bit_gate",
        |command| {
            command.env(CASE, "1");
        },
    ) {
        return;
    }
    for active in [false, true] {
        for bit in
            std::iter::once(0).chain(crate::wake::WORKER_BIT_NAMES.iter().map(|&(bit, _)| bit))
        {
            let (listener, _writer) = socket_listener();
            let (send, receive) = crate::worker::ui_channel(bit);
            listener.begin_collection();
            listener.collection_complete();
            if active {
                listener.activity(Instant::now());
            }
            let sender = publish_in_ui_wait(&listener, move || send.publish(42).unwrap());
            let mut bytes = [0; 1024];
            // SAFETY: only this isolated child owns this test's watchdog.
            unsafe { libc::alarm(5) };
            let start = Instant::now();
            loop {
                listener.chunk(&mut bytes, None, false).unwrap();
                if let Ok(value) = receive.try_recv() {
                    assert_eq!(value, 42);
                    break;
                }
                listener.begin_collection();
                listener.collection_complete();
                assert!(start.elapsed() < Duration::from_secs(1));
            }
            // SAFETY: cancel the same isolated child's watchdog.
            unsafe { libc::alarm(0) };
            assert!(
                start.elapsed() < Duration::from_millis(250),
                "owner bit {bit:#x} stalled"
            );
            let wait = listener.take_waits(None);
            if active && listener.hardware.is_some() {
                assert!(wait.monitored > 0, "{wait:?}");
            } else {
                assert!(
                    wait.kernel_expired + wait.kernel_unavailable > 0,
                    "{wait:?}"
                );
            }
            sender.join().unwrap();
        }
    }
}
#[cfg(target_os = "linux")]
#[test]
fn startup_preserves_inherited_masks_without_a_placement_requirement() {
    use std::os::unix::process::CommandExt;
    fn mask(tid: libc::pid_t) -> Vec<usize> {
        // SAFETY: the initialized mask is writable and the queried thread
        // belongs to this isolated test process.
        unsafe {
            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
            assert_eq!(
                libc::sched_getaffinity(tid, std::mem::size_of_val(&set), &mut set),
                0
            );
            (0..libc::CPU_SETSIZE as usize)
                .filter(|&cpu| libc::CPU_ISSET(cpu, &set))
                .collect()
        }
    }
    const CASE: &str = "PERE_TEST_UNPINNED_INPUT_STARTUP";
    if std::env::var_os(CASE).is_some() {
        let inherited = mask(0);
        let expected = MonitoredWait::detect(Some(0)).is_some();
        let (reader, _writer) = socket_pair().unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(reader));
        let listener = Listener::start_file(file, Some(0), || Ok((100, 30))).unwrap();
        assert_eq!(listener.hardware_wait().is_some(), expected);
        assert_eq!(mask(0), inherited, "UI mask changed");
        let mut found = false;
        // The kernel keeps 15 bytes of the thread name.
        let full = crate::worker::thread_name("Input listener");
        let comm = &full[..full.len().min(15)];
        for task in std::fs::read_dir("/proc/self/task").unwrap() {
            let task = task.unwrap();
            let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
            if name.trim_end() == comm {
                let tid = task.file_name().to_str().unwrap().parse().unwrap();
                assert_eq!(mask(tid), inherited, "listener mask changed");
                found = true;
            }
        }
        assert!(found, "no input listener thread");
        drop(listener);
        assert_eq!(mask(0), inherited);
        return;
    }
    let inherited = mask(0);
    let mut cases = vec![None, inherited.first().copied(), inherited.last().copied()];
    cases.dedup();
    for cpu in cases {
        crate::test_fixtures::run_isolated(
            "tui::key_input::listener::tests::startup_preserves_inherited_masks_without_a_placement_requirement",
            |child| {
                child.env(CASE, "1");
                if let Some(cpu) = cpu {
                    // SAFETY: the child hook makes only a raw affinity syscall
                    // with a stack mask before exec, without allocating.
                    unsafe {
                        child.pre_exec(move || {
                            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
                            libc::CPU_SET(cpu, &mut set);
                            if libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set) != 0 {
                                return Err(io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }
                }
            },
        );
    }
}

fn socket_listener() -> (Listener, UnixStream) {
    counted_listener(0)
}

/// A socket listener whose input byte count starts at `counted`.
fn counted_listener(counted: u64) -> (Listener, UnixStream) {
    let (reader, writer) = socket_pair().unwrap();
    let file = File::from(std::os::fd::OwnedFd::from(reader));
    let listener = Listener::start_counted(file, None, || Ok((100, 30)), counted).unwrap();
    listener.begin_collection();
    listener.collection_complete();
    (listener, writer)
}

/// Read every data record until the input ends; return the bytes and the
/// error that ended it.
fn read_to_end(listener: &Listener) -> (Vec<u8>, io::Error) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut bytes = [0; 1024];
    let mut received = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "the input never ended");
        match listener.chunk(&mut bytes, Some(Duration::from_millis(100)), false) {
            Ok(Some(Chunk::Data { len, .. })) => received.extend_from_slice(&bytes[..len]),
            Ok(Some(_)) => panic!("unexpected status"),
            Ok(None) => {
                listener.begin_collection();
                listener.collection_complete();
            }
            Err(error) => return (received, error),
        }
    }
}

#[test]
fn an_error_exit_publishes_the_bytes_already_in_the_ring() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::an_error_exit_publishes_the_bytes_already_in_the_ring",
        |_| {},
    ) {
        return;
    }
    // Counting the first byte overflows the byte position, so the listener
    // leaves with an error right after writing that read to the ring, before
    // its batch is published.
    let (listener, mut writer) = counted_listener(u64::MAX);
    writer.write_all(b"x").unwrap();
    let (received, error) = read_to_end(&listener);
    assert_eq!(
        received, b"x",
        "the byte read before the error was dropped ({error})"
    );
    assert_eq!(error.raw_os_error(), Some(libc::EOVERFLOW), "{error}");
}

#[test]
fn an_error_with_a_full_ring_still_reaches_the_ui() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::an_error_with_a_full_ring_still_reaches_the_ui",
        |_| {},
    ) {
        return;
    }
    // Full reads the ring holds from an empty start; the last one fills it.
    let stride = std::mem::size_of::<ring::Record>() + ring::READ_SIZE;
    let reads = (ring::CAPACITY - stride) / stride + 1;
    let total = reads * ring::READ_SIZE;
    // Counting the read that fills the ring overflows the byte position.
    let (listener, mut writer) = counted_listener(u64::MAX - total as u64 + 1);
    // Queue every byte while paused, so each read is a full one.
    listener.active(false);
    let input = vec![b'x'; total];
    let mut sent = 0;
    while sent < total {
        match writer.write(&input[sent..]) {
            Ok(len) => sent += len,
            Err(error) => panic!("the socket holds less than the ring: {error}"),
        }
    }
    listener.active(true);
    let (received, error) = read_to_end(&listener);
    assert_eq!(
        error.raw_os_error(),
        Some(libc::EOVERFLOW),
        "the error was lost: {error}"
    );
    assert_eq!(received.len(), total, "bytes were dropped at the error");
    let free = ring::CAPACITY as u64 - listener.wake.notifier.tail();
    assert!(free < stride as u64, "the ring was not full at the error");
}

#[test]
fn a_read_error_follows_the_bytes_read_before_it() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::a_read_error_follows_the_bytes_read_before_it",
        |_| {},
    ) {
        return;
    }
    let (reader, writer) = socket_pair().unwrap();
    let mut listener_side = reader.try_clone().unwrap();
    let file = File::from(std::os::fd::OwnedFd::from(reader));
    let listener = Listener::start_file(file, None, || Ok((100, 30))).unwrap();
    listener.begin_collection();
    listener.collection_complete();
    (&writer).write_all(b"x").unwrap();
    // Closing a stream socket with unread data in its own queue resets its
    // peer: the listener reads its byte, then ECONNRESET.
    listener_side.write_all(b"unread").unwrap();
    drop(writer);
    let (received, error) = read_to_end(&listener);
    assert_eq!(received, b"x");
    assert_eq!(error.raw_os_error(), Some(libc::ECONNRESET), "{error}");
}

/// Runs `publish` on a new thread once the UI has entered a wait, monitored
/// or kernel, after this call: the test-only `waits_entered` count rises after
/// a wait is armed and rechecked, so the publication ends that same wait.
/// Spawn it just before the UI's wait, with no other wait on this listener in
/// between.
fn publish_in_ui_wait<T: Send + 'static>(
    listener: &Listener,
    publish: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    let waits = listener.wake.notifier.observe_waits_for_test();
    let before = waits.load(Ordering::Acquire);
    std::thread::Builder::new()
        .name("pere-test-publisher".to_owned())
        .spawn(move || {
            crate::test_fixtures::poll_until(
                || (waits.load(Ordering::Acquire) > before).then_some(()),
                "the UI wait",
            );
            publish()
        })
        .unwrap()
}

#[test]
fn raw_listener_batches_input_and_recovers_full_capacity_without_ui_hops() {
    use std::io::{Read, Write};
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::raw_listener_batches_input_and_recovers_full_capacity_without_ui_hops",
        |_| {},
    ) {
        return;
    }
    let (listener, mut writer) = socket_listener();
    if let Some(path) = std::env::var_os("PERE_TEST_RAW_SIGNAL_PEER") {
        let mut peer = UnixStream::connect(path).unwrap();
        let _ = crate::wake::take_terminal_transport();
        peer.write_all(&[1]).unwrap();
        let mut owner = [0; 4];
        peer.read_exact(&mut owner).unwrap();
        if u32::from_ne_bytes(owner) == std::process::id() {
            // Without isolation the peer signal belongs to this listener.
            // Wait for its publication before beginning the data-only check.
            let due = Instant::now() + Duration::from_secs(5);
            while listener.wake.notifier.tail() == 0 {
                assert!(Instant::now() < due);
                std::thread::yield_now();
            }
        }
    }
    let control = Arc::clone(&listener.control);
    let input = [b'x'; 1024];
    let mut sent = 0;
    // Fill the tty transport and ring before the UI starts draining.
    loop {
        match writer.write(&input) {
            Ok(len) => sent += len,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("{error}"),
        }
    }
    assert!(sent > ring::CAPACITY);
    let pending_fence = listener.fence(sent as u64).unwrap();
    // HUP while full must not bypass backpressure or starve cold control.
    drop(writer);
    let until = Instant::now() + Duration::from_secs(5);
    while listener.wake.notifier.tail() < (ring::CAPACITY / 2) as u64 {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    assert!(
        listener.fence_receipt(pending_fence).is_none(),
        "a full ring cannot acknowledge the unread tail"
    );
    // Ack cannot depend on free ring space or on another tty event.
    listener.active(false);
    let paused_tail = listener.wake.notifier.tail();
    assert_eq!(
        listener
            .control
            .notifier
            .lines
            .control
            .acknowledgement
            .load(Ordering::Acquire)
            & 3,
        PAUSE
    );
    listener.active(true);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        let mut bytes = [0; 1024];
        let mut received = 0;
        while received < sent {
            assert!(Instant::now() < until);
            match listener
                .chunk(&mut bytes, Some(Duration::from_millis(100)), false)
                .unwrap()
            {
                Some(Chunk::Data { len, .. }) => {
                    assert!(bytes[..len].iter().all(|&byte| byte == b'x'));
                    received += len;
                }
                Some(_) => panic!("unexpected status"),
                None => {
                    listener.begin_collection();
                    listener.collection_complete();
                }
            }
        }
    });
    assert_eq!(allocations, 0);
    assert!(listener.wake.notifier.tail() > paused_tail);
    let mut bytes = [0; 1024];
    loop {
        match listener.chunk(&mut bytes, Some(Duration::from_secs(5)), false) {
            Err(error) => {
                assert!(super::super::is_input_ended(&error));
                break;
            }
            Ok(None) => {
                listener.begin_collection();
                listener.collection_complete();
            }
            Ok(Some(_)) => panic!("unexpected input after complete drain"),
        }
    }
    drop(listener);
    assert_eq!(control.allocations.load(Ordering::Acquire), 0);
}

#[test]
fn raw_listener_fixture_ignores_peer_sigwinch() {
    use std::io::{Read, Write};
    let directory = crate::test_fixtures::socket_fixture();
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::raw_listener_fixture_ignores_peer_sigwinch",
        |command| {
            command.env("PERE_TEST_RAW_SIGNAL_PEER", directory.path().join("peer"));
        },
    ) {
        return;
    }
    let path = std::env::var_os("PERE_TEST_RAW_SIGNAL_PEER").unwrap();
    let socket = std::os::unix::net::UnixListener::bind(path).unwrap();
    let neighbor = std::thread::spawn(move || {
        let (mut peer, _) = socket.accept().unwrap();
        peer.read_exact(&mut [0]).unwrap();
        let owner = std::process::id();
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::WINCH)
            .unwrap();
        peer.write_all(&owner.to_ne_bytes()).unwrap();
    });
    raw_listener_batches_input_and_recovers_full_capacity_without_ui_hops();
    neighbor.join().unwrap();
}

#[test]
fn raw_read_through_ui_decoding_and_observation_allocates_nothing() {
    use std::io::Write;
    // UiWake registers a process-wide SIGWINCH callback. A parallel test's
    // wake can interrupt this fixture even though its bytes are private.
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::raw_read_through_ui_decoding_and_observation_allocates_nothing",
        |_| {},
    ) {
        return;
    }
    let (listener, mut writer) = socket_listener();
    let listener = Rc::new(listener);
    let control = Arc::clone(&listener.control);
    super::super::LISTENER.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Rc::clone(&listener));
    });
    let input = super::super::ingress::install(
        Box::new(Input(Rc::clone(&listener))),
        super::super::ESC_WINDOW,
        false,
    );
    // Leave a recognized partial sequence in the UI parser, then force a
    // peer's transport wake before any completing bytes can arrive.
    writer.write_all(b"\x1b[").unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !listener.consumer.borrow_mut().ready() {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    let (ready, allocations) =
        crate::alloc_count::count_allocations(|| crossterm::event::poll(Duration::ZERO).unwrap());
    assert!(!ready);
    assert_eq!(allocations, 0);
    std::thread::spawn(crate::wake::signal_only).join().unwrap();
    // Joining the sender waits for kill(2), not the receiving callback.
    while listener.pending_bits() & crate::wake::TERMINAL_CAUSE == 0 {
        listener.wake.poll(Duration::MAX).unwrap();
        listener.consume().unwrap();
    }
    let mut decoder = super::super::Decoder::default();
    let (error, allocations) =
        crate::alloc_count::count_allocations(|| decoder.read_observed(&mut Terminal).unwrap_err());
    assert_eq!(allocations, 0);
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    // The bridge synthesized an owner-service notification, not EINTR
    // from read(2). Retrying here without collection would spin.
    assert_eq!(error.raw_os_error(), None);
    assert!(listener.worker_ready());
    listener.begin_collection();
    listener.collection_complete();
    assert_ne!(
        listener.collection_mask.get() & crate::wake::TERMINAL_CAUSE,
        0
    );

    // Ring publication precedes notify_input's socket write. The fixture's
    // own SIGWINCH also reaches a separate listener pipe, whose unchanged
    // resize can be published after the UI callback has been collected.
    // Force the late socket half after collection, with no worker bits.
    // Completing bytes remain withheld until that notice is serviced.
    assert_eq!(listener.pending_bits(), 0);
    listener.wake.notifier.notify_input();
    let read_after_collection = |decoder: &mut super::super::Decoder,
                                 collected: &mut dyn FnMut()| loop {
        match decoder.read_observed(&mut Terminal) {
            Ok(observed) => break observed,
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::Interrupted);
                assert_eq!(
                    error.raw_os_error(),
                    None,
                    "kernel errors are not owner wakes"
                );
                assert!(
                    listener.worker_ready(),
                    "interruption requires owner service"
                );
                listener.begin_collection();
                listener.collection_complete();
                collected();
            }
        }
    };
    let mut collections = 0;
    let (observed, allocations) = crate::alloc_count::count_allocations(|| {
        read_after_collection(&mut decoder, &mut || {
            if collections == 0 {
                writer.write_all(b"A").unwrap();
            }
            collections += 1;
        })
    });
    assert!(
        collections > 0,
        "late socket notification must reach collection"
    );
    assert_eq!(allocations, 0);
    assert_eq!(observed.event, key(KeyCode::Up));
    assert!(observed.stamp.is_some());

    writer.write_all(&[b'x'; 1024]).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !listener.consumer.borrow_mut().ready() {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let observed = read_after_collection(&mut decoder, &mut || {});
            assert_eq!(observed.event, key(KeyCode::Char('x')));
            assert!(observed.stamp.is_some());
        }
    });
    assert_eq!(allocations, 0);
    drop(input);
    super::super::LISTENER.with(|slot| {
        slot.borrow_mut().take();
    });
    drop(listener);
    assert_eq!(control.allocations.load(Ordering::Acquire), 0);
}

#[test]
fn worker_wake_survives_probe_and_blocking_read_while_reader_is_paused() {
    let (listener, _writer) = socket_listener();
    listener.active(false);
    listener.begin_collection();
    listener.collection_complete();
    // A worker result through the transport every worker uses. Its sender
    // rings again when it drops (a disconnect is a publication), so a joined
    // thread, unlike a pool job, proves every ring landed before collection.
    let (sender, results) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    let worker = std::thread::spawn(move || sender.publish(42).is_ok());
    assert!(listener.wake.poll(Duration::from_secs(5)).unwrap());
    let mut bytes = [0; 1024];
    assert!(
        listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none()
    );
    assert!(listener.worker_ready());
    // An indefinite read must return collection without listener progress.
    assert!(listener.chunk(&mut bytes, None, false).unwrap().is_none());
    assert!(worker.join().unwrap());
    assert_eq!(results.try_recv().unwrap(), 42);
    assert_ne!(listener.begin_collection() & crate::wake::WORKER_RESULTS, 0);
    listener.collection_complete();
    assert!(!listener.worker_ready());
    // A notification consumed by a nested cursor query after collection
    // starts cannot be acknowledged by that older collection pass.
    listener.begin_collection();
    listener
        .wake
        .notifier
        .notify_for(crate::wake::WORKER_RESULTS);
    assert!(
        listener
            .chunk(&mut bytes, Some(Duration::ZERO), true)
            .unwrap()
            .is_none()
    );
    listener.collection_complete();
    assert!(listener.worker_ready());
    listener.begin_collection();
    listener.collection_complete();
    assert!(!listener.worker_ready());
}

#[test]
fn late_transport_resize_after_collection_never_emits_geometry() {
    const CASE: &str = "PERE_TEST_LATE_RAW_RESIZE";
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::late_transport_resize_after_collection_never_emits_geometry",
        |command| {
            command.env(CASE, "1");
        },
    ) {
        return;
    }
    let (listener, _writer) = socket_listener();
    listener.active(false);
    let job = WorkerJob::spawn_waking("Late resize result", |_| Ok(42));
    let until = Instant::now() + Duration::from_secs(5);
    while !job.finished() {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    let mut bytes = [0; 1024];
    assert!(
        listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none()
    );
    assert!(listener.chunk(&mut bytes, None, false).unwrap().is_none());
    assert_eq!(job.wait_result().unwrap(), 42);
    listener.begin_collection();
    listener.collection_complete();
    let before = listener.wake.notifier.tail();
    // The signal envelope arrives after the result's collection boundary,
    // while tty reading is still held. Its separate identity must survive.
    crate::wake::signal_only();
    listener.active(true);
    loop {
        assert!(
            Instant::now() < until,
            "listener did not publish the envelope"
        );
        assert!(
            listener
                .chunk(&mut bytes, Some(Duration::from_millis(100)), false)
                .unwrap()
                .is_none(),
            "same-size transport requested a resize redraw"
        );
        listener.begin_collection();
        listener.collection_complete();
        if listener.wake.notifier.tail() != before && !listener.consumer.borrow_mut().ready() {
            break;
        }
    }
    assert!(
        listener
            .chunk(&mut bytes, Some(Duration::ZERO), true)
            .unwrap()
            .is_none()
    );
}

#[test]
fn raw_bytes_resume_monitored_and_kernel_waits_without_a_timer() {
    const CASE: &str = "PERE_TEST_RAW_WAIT_ADMISSION";
    const TEST: &str = "tui::key_input::listener::tests::raw_bytes_resume_monitored_and_kernel_waits_without_a_timer";
    // Each case runs alone in its own child, so its listener's wake owner is
    // the only one the process has had. A worker publishes its result before
    // it rings, and a ring from an earlier wake session reaches the newest
    // owner: the kernel case's listener, still finishing after its drop,
    // could set the worker bit inside the monitored case's wait, which then
    // ends with no chunk before the byte arrives.
    if !["kernel", "monitored"].into_iter().any(|case| {
        crate::test_fixtures::run_isolated(TEST, |command| {
            command.env(CASE, case);
        })
    }) {
        return;
    }
    let monitored = std::env::var(CASE).as_deref() == Ok("monitored");
    use std::io::Write;
    let (reader, mut writer) = socket_pair().unwrap();
    let file = File::from(std::os::fd::OwnedFd::from(reader));
    let listener = Listener::start_file(file, Some(0), || Ok((100, 30))).unwrap();
    // The listener stores its startup acknowledgement before it rings the
    // UI socket, and startup returns on the store. Unless startup already
    // consumed that ring, wait for it, so the collection below takes it
    // and the waits measured next see only the byte.
    if listener.notification_generation.get() == 0 {
        assert!(
            listener.wake.poll(Duration::from_secs(5)).unwrap(),
            "the startup ring never arrived"
        );
    }
    listener.begin_collection();
    listener.collection_complete();
    if monitored {
        listener.activity(Instant::now());
    }
    let mut bytes = [0; 1024];
    // SAFETY: this watchdog belongs only to the isolated child.
    unsafe { libc::alarm(5) };
    let started = Instant::now();
    // The byte and listener socket publication end the UI's wait, and
    // they are its only wake sources.
    let writer = publish_in_ui_wait(&listener, move || {
        writer.write_all(b"x").map_err(|error| error.to_string())
    });
    let chunk = listener.chunk(&mut bytes, None, false).unwrap();
    // SAFETY: cancel the same child-local watchdog after admission.
    unsafe { libc::alarm(0) };
    assert!(
        matches!(chunk, Some(Chunk::Data { len: 1, .. })),
        "expected the published raw byte (monitored {monitored}), got {}; worker bits {:#x}; {:?}",
        match chunk {
            None => "no chunk".to_owned(),
            Some(Chunk::Data { len, .. }) => format!("{len} bytes"),
            Some(Chunk::Resize { width, height, .. }) => format!("resize {width}x{height}"),
        },
        listener.pending_bits(),
        listener.take_waits(None)
    );
    assert_eq!(bytes[0], b'x');
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "byte admission stalled"
    );
    let wait = listener.take_waits(None);
    if monitored && listener.hardware.is_some() {
        assert!(wait.monitored > 0, "{wait:?}");
    } else {
        assert!(
            wait.kernel_expired + wait.kernel_unavailable > 0,
            "{wait:?}"
        );
        assert_eq!(wait.ended, crate::event_trace::WaitEnd::KernelWake);
    }
    writer.join().unwrap().unwrap();
}

#[test]
fn active_window_expires_at_its_end_and_slices_stay_bounded() {
    const ACTIVE_WINDOW: Duration = Duration::from_secs(3);
    let now = Instant::now();
    assert_eq!(Listener::active_slice(now, None, Duration::MAX), None);
    assert_eq!(
        Listener::active_slice(now, Some(now + ACTIVE_WINDOW), Duration::MAX),
        Some(WAIT_SLICE)
    );
    assert_eq!(
        Listener::active_slice(
            now + ACTIVE_WINDOW,
            Some(now + ACTIVE_WINDOW),
            Duration::MAX
        ),
        None
    );
    assert_eq!(
        Listener::active_slice(now, Some(now + ACTIVE_WINDOW), Duration::from_micros(7)),
        Some(Duration::from_micros(7))
    );
}

#[test]
fn terminal_contract_probe() {
    use std::io::{Read, Write};
    let Some(mode) = std::env::var_os("PERE_TEST_INPUT_LISTENER") else {
        return;
    };
    let enabled = mode == "on";
    // This child runs alone on its PTY. With the listener off, a worker's
    // wake is the real SIGWINCH fallback, which crossterm reads as a resize.
    {
        use std::os::unix::fs::MetadataExt;
        let original = rustix::fs::fcntl_getfl(std::io::stdin()).unwrap();
        let reopened = terminal_file().unwrap();
        let flags = rustix::fs::fcntl_getfl(&reopened).unwrap();
        assert!(flags.contains(rustix::fs::OFlags::NONBLOCK));
        rustix::fs::fcntl_setfl(&reopened, flags & !rustix::fs::OFlags::NONBLOCK).unwrap();
        assert_eq!(rustix::fs::fcntl_getfl(std::io::stdin()).unwrap(), original);
        let actual = reopened.metadata().unwrap();
        let stdin = std::fs::metadata("/dev/stdin").unwrap();
        assert_eq!(
            (actual.dev(), actual.ino(), actual.rdev()),
            (stdin.dev(), stdin.ino(), stdin.rdev())
        );
    }
    crossterm::terminal::enable_raw_mode().unwrap();
    let session = super::super::Session::start(enabled, Some(0), super::super::ESC_WINDOW).unwrap();
    super::super::terminal_active(true);
    super::super::accept_terminal_region(0, 30);
    fn marker(text: &str) {
        println!("{text}");
        std::io::stdout().flush().unwrap();
    }
    fn wait() {
        loop {
            match super::super::readiness(Duration::from_secs(5)).unwrap() {
                super::super::Readiness::Terminal => return,
                super::super::Readiness::Worker => {
                    super::super::begin_collection();
                    super::super::collection_complete();
                }
                super::super::Readiness::Timeout => panic!("terminal event deadline"),
            }
        }
    }
    fn next() -> super::super::InputEvent {
        loop {
            wait();
            let input = super::super::read_observed().unwrap();
            if matches!(input.event, Event::Resize(..)) {
                continue;
            }
            if matches!(
                input.event,
                Event::Key(KeyEvent {
                    code: KeyCode::Null,
                    kind: KeyEventKind::Release,
                    ..
                })
            ) {
                assert!(input.stamp.is_none());
                assert_eq!(input.escape_wait, None);
                continue;
            }
            return input;
        }
    }
    marker("UTF8_SEND");
    assert!(!super::super::poll(Duration::from_millis(50)).unwrap());
    marker("UTF8_WAITED");
    assert_eq!(next().event, key(KeyCode::Char('é')));
    marker("CSI_SEND");
    assert!(!super::super::poll(Duration::from_millis(50)).unwrap());
    marker("CSI_WAITED");
    assert_eq!(next().event, key(KeyCode::Up));
    marker("ORDER_SEND");
    assert_eq!(next().event, key(KeyCode::Char('a')));
    std::assert_matches!(
        next().event,
        Event::Mouse(MouseEvent {
            column: 3,
            row: 6,
            ..
        })
    );
    assert_eq!(next().event, Event::Paste("hello\nworld".into()));
    assert_eq!(next().event, key(KeyCode::Char('b')));
    marker("ESC_SEND");
    let escape = next();
    assert_eq!(escape.event, key(KeyCode::Esc));
    assert!(escape.escape_wait.is_some());
    {
        let position = crossterm::cursor::position_with_timeout(
            &mut std::io::stdout(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(position, (11, 6));
    }
    assert_eq!(next().event, key(KeyCode::Char('x')));
    marker("RETENTION_SEND");
    let (position, allocations) = crate::alloc_count::count_allocations(|| {
        crossterm::cursor::position_with_timeout(&mut std::io::stdout(), Duration::from_secs(5))
    });
    assert_eq!(position.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert_eq!(allocations, 0);
    for _ in 0..129 {
        assert_eq!(next().event, key(KeyCode::Char('v')));
    }
    super::super::terminal_active(false);
    // Worker publication wakes UI directly even when input cannot run.
    let job = WorkerJob::spawn_waking("Paused listener wake", |_| Ok(()));
    if enabled {
        loop {
            match super::super::read_interruptible().unwrap() {
                None => break,
                // A control pause may already have buffered a same-size resize.
                Some(input) => assert_eq!(input.event, Event::Resize(100, 30)),
            }
        }
    } else {
        assert!(super::super::poll(Duration::from_secs(5)).unwrap());
        let wake = super::super::read_observed().unwrap();
        assert!(crate::wake::is_wake(&wake.event, 100, 30));
    }
    job.wait_result().unwrap();
    super::super::begin_collection();
    super::super::collection_complete();
    marker("HANDOFF_SEND");
    let mut byte = [0];
    std::io::stdin().read_exact(&mut byte).unwrap();
    assert_eq!(byte, [b'z']);
    super::super::terminal_active(true);
    marker("RESUMED_SEND");
    assert_eq!(next().event, key(KeyCode::Char('y')));
    marker("RESIZE_SEND");
    loop {
        wait();
        let input = super::super::read_observed().unwrap();
        if input.event == Event::Resize(54, 30) {
            assert!(input.stamp.is_some());
            break;
        }
    }
    super::super::terminal_active(false);
    drop(session);
    crossterm::terminal::disable_raw_mode().unwrap();
    marker("CONTRACT_DONE");
}

#[test]
fn real_terminal_contracts_hold_with_listener_on_and_off() {
    use std::{
        io::{Read, Write},
        os::{fd::AsFd, unix::process::CommandExt},
        process::Command,
    };
    fn expect(master: &mut std::fs::File, received: &mut Vec<u8>, wanted: &[u8]) {
        let until = Instant::now() + Duration::from_secs(5);
        while !received
            .windows(wanted.len())
            .any(|window| window == wanted)
        {
            assert!(
                Instant::now() < until,
                "missing {:?}: {}",
                String::from_utf8_lossy(wanted),
                String::from_utf8_lossy(received)
            );
            let mut fd = [crate::platform::poll::Slot::new(
                Some(master.as_fd()),
                libc::POLLIN,
            )];
            if !matches!(crate::platform::poll::poll(&mut fd, 100), Ok(n) if n > 0) {
                continue;
            }
            let mut bytes = [0u8; 1024];
            let length = master.read(&mut bytes).expect("child PTY output");
            assert!(length > 0, "child exited before expected marker");
            received.extend_from_slice(&bytes[..length]);
        }
    }
    for mode in ["off", "on"] {
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut master, slave) = crate::test_fixtures::open_test_pty(Some(size));
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "tui::key_input::listener::tests::terminal_contract_probe",
                "--nocapture",
            ])
            .env("PERE_TEST_INPUT_LISTENER", mode);
        crate::test_fixtures::test_pty_stdio(&mut command, slave);
        // SAFETY: the child only calls async-signal-safe syscalls before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut process = crate::test_fixtures::TestChild(command.spawn().unwrap());
        let mut received = Vec::new();
        expect(&mut master, &mut received, b"UTF8_SEND");
        master.write_all(&[0xc3]).unwrap();
        expect(&mut master, &mut received, b"UTF8_WAITED");
        master.write_all(&[0xa9]).unwrap();
        expect(&mut master, &mut received, b"CSI_SEND");
        master.write_all(b"\x1b[").unwrap();
        expect(&mut master, &mut received, b"CSI_WAITED");
        master.write_all(b"A").unwrap();
        expect(&mut master, &mut received, b"ORDER_SEND");
        master
            .write_all(b"a\x1b[<0;4;7M\x1b[200~hello\nworld\x1b[201~b")
            .unwrap();
        expect(&mut master, &mut received, b"ESC_SEND");
        master.write_all(b"\x1b").unwrap();
        expect(&mut master, &mut received, b"\x1b[6n");
        received.clear();
        master.write_all(b"x\x1b[7;12R").unwrap();
        expect(&mut master, &mut received, b"RETENTION_SEND");
        expect(&mut master, &mut received, b"\x1b[6n");
        // One physical read tests decoder retention. A second write could
        // arrive after handoff and belong to the external stdin reader.
        let mut retained_input = vec![b'v'; 129];
        retained_input.extend_from_slice(b"\x1b[7;12R");
        master.write_all(&retained_input).unwrap();
        expect(&mut master, &mut received, b"HANDOFF_SEND");
        master.write_all(b"z").unwrap();
        expect(&mut master, &mut received, b"RESUMED_SEND");
        master.write_all(b"y").unwrap();
        expect(&mut master, &mut received, b"RESIZE_SEND");
        rustix::termios::tcsetwinsize(
            &master,
            rustix::termios::Winsize {
                ws_row: size.ws_row,
                ws_col: 54,
                ws_xpixel: size.ws_xpixel,
                ws_ypixel: size.ws_ypixel,
            },
        )
        .unwrap();
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(process.0.id() as i32).unwrap(),
            rustix::process::Signal::WINCH,
        )
        .unwrap();
        expect(&mut master, &mut received, b"CONTRACT_DONE");
        assert!(
            process.0.wait().unwrap().success(),
            "{mode}: {}",
            String::from_utf8_lossy(&received)
        );
    }
}

/// A listener installed as this UI thread's input owner, so terminal bytes
/// take the production path: listener ring, ingress decoding and the UI
/// decoder, whose classification is the only caller of `activity`.
struct Owner {
    listener: Rc<Listener>,
    writer: UnixStream,
    _source: super::super::ingress::SourceGuard,
}
impl Owner {
    fn start(size: fn() -> io::Result<(u16, u16)>) -> Self {
        Self::start_with_hint(size, Some(0))
    }
    /// `hint: None` is a host without the monitored wait, as an invalid
    /// `PERE_UI_ACTIVE_WAIT` or a CPU without MONITORX leaves it.
    fn start_with_hint(size: fn() -> io::Result<(u16, u16)>, hint: Option<u32>) -> Self {
        let (reader, writer) = socket_pair().unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(reader));
        let listener = Rc::new(Listener::start_file(file, hint, size).unwrap());
        listener.begin_collection();
        listener.collection_complete();
        let (source, _) = super::super::ingress::install(
            Box::new(Input(Rc::clone(&listener))),
            super::super::ESC_WINDOW,
            false,
        );
        super::super::install_listener(Some(Rc::clone(&listener)));
        super::super::prepare(super::super::ESC_WINDOW);
        super::super::accept_terminal_region(0, 30);
        Self {
            listener,
            writer,
            _source: source,
        }
    }
    fn armed(&self) -> bool {
        self.listener
            .activity
            .until()
            .is_some_and(|until| until > Instant::now())
    }
    /// The next decoded input, read as the event loop does: wait for
    /// readiness, collect on worker wakes, read only when input is ready.
    fn next_input(&self) -> super::super::InputEvent {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < until, "no input arrived");
            match super::super::readiness(Duration::from_millis(100)).unwrap() {
                super::super::Readiness::Terminal => {
                    return super::super::read_observed().unwrap();
                }
                super::super::Readiness::Worker => {
                    self.listener.begin_collection();
                    self.listener.collection_complete();
                }
                super::super::Readiness::Timeout => {}
            }
        }
    }
    /// The next idle wait after a collection pass with nothing pending:
    /// monitored only inside an activity window that keyboard or mouse
    /// input armed.
    ///
    /// A case's own wake can have a tail that lands after the pass that
    /// collected it: the listener thread publishes its record of a signal
    /// after the signal handler rang. Such a wake ends the next chunk before
    /// it waits (`Queued`). Collect it as the event loop would and wait
    /// again. Outside an armed window no pass, waiting or not, may enter the
    /// monitored wait.
    fn assert_idle_wait(&self, armed: bool, case: &str) {
        let listener = &self.listener;
        let until = Instant::now() + Duration::from_secs(5);
        let mut bytes = [0; 1024];
        let wait = loop {
            listener.begin_collection();
            listener.collection_complete();
            listener.take_waits(None);
            assert!(
                listener
                    .chunk(&mut bytes, Some(Duration::from_millis(2)), false)
                    .unwrap()
                    .is_none(),
                "{case}: nothing else was pending"
            );
            let wait = listener.take_waits(None);
            if !armed {
                assert_eq!(wait.monitored + wait.recheck, 0, "{case}: {wait:?}");
            }
            if wait.path != crate::event_trace::InputWaitPath::Queued {
                break wait;
            }
            assert!(
                Instant::now() < until,
                "{case}: wakes never stopped: {wait:?}"
            );
        };
        assert_eq!(wait.kernel_query, 0, "{case}: {wait:?}");
        if listener.hardware.is_none() {
            assert_eq!(
                wait.path,
                crate::event_trace::InputWaitPath::Unavailable,
                "{case}: {wait:?}"
            );
        } else if armed {
            assert!(wait.monitored > 0, "{case}: {wait:?}");
            assert_eq!(wait.kernel_expired, 0, "{case}: {wait:?}");
        } else {
            assert_eq!(
                wait.path,
                crate::event_trace::InputWaitPath::Expired,
                "{case}: {wait:?}"
            );
            assert_eq!(wait.monitored + wait.recheck, 0, "{case}: {wait:?}");
            assert!(wait.kernel_expired > 0, "{case}: {wait:?}");
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        super::super::remove_listener();
    }
}

#[test]
fn only_keyboard_and_mouse_input_enters_the_monitored_wait() {
    use crate::tui::interaction_statistics::Kind;
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::only_keyboard_and_mouse_input_enters_the_monitored_wait",
        |_| {},
    ) {
        return;
    }
    // (case, terminal bytes, decoded kind, arms the monitored wait)
    let cases: &[(&str, &[u8], Option<Kind>, bool)] = &[
        ("key press", b"a", Some(Kind::Key), true),
        ("key repeat", b"\x1b[97;1:2u", Some(Kind::Key), true),
        ("arrow key", b"\x1b[A", Some(Kind::Key), true),
        ("mouse press", b"\x1b[<0;5;5M", Some(Kind::Mouse), true),
        ("mouse release", b"\x1b[<0;5;5m", Some(Kind::Mouse), true),
        ("mouse drag", b"\x1b[<32;6;5M", Some(Kind::Mouse), true),
        ("mouse motion", b"\x1b[<35;6;5M", Some(Kind::Mouse), true),
        ("wheel up", b"\x1b[<64;5;5M", Some(Kind::Wheel), true),
        ("wheel down", b"\x1b[<65;5;5M", Some(Kind::Wheel), true),
        // Human keyboard input (ADR 0002 decision point 5).
        (
            "bracketed paste",
            b"\x1b[200~pasted\x1b[201~",
            Some(Kind::Paste),
            true,
        ),
        ("focus gained", b"\x1b[I", Some(Kind::Focus), false),
        ("focus lost", b"\x1b[O", Some(Kind::Focus), false),
        // Unsolicited cursor, device-attribute and keyboard-flag reports are
        // filtered before the decoder; only the focus report surfaces.
        (
            "terminal reports",
            b"\x1b[5;5R\x1b[?62c\x1b[?1u\x1b[I",
            Some(Kind::Focus),
            false,
        ),
        // Releases are inert, and the press before one already armed.
        ("key release", b"\x1b[97;1:3u", None, false),
    ];
    for &(case, bytes, kind, arms) in cases {
        let mut owner = Owner::start(|| Ok((100, 30)));
        assert!(!owner.armed(), "{case}: startup armed the window");
        owner.writer.write_all(bytes).unwrap();
        let input = owner.next_input();
        assert_eq!(
            input.stamp.as_ref().map(|stamp| stamp.kind),
            kind,
            "{case}: {input:?}"
        );
        // Nothing armed the window before this event, so it arrived
        // without a monitored slice whatever its kind.
        if let Some(wait) = input.wait {
            assert_eq!(wait.monitored, 0, "{case}: {wait:?}");
        }
        // Only a host with the monitored wait gets an activity window.
        let arms = arms && owner.listener.hardware_wait().is_some();
        assert_eq!(owner.armed(), arms, "{case}");
        owner.assert_idle_wait(arms, case);
    }
}

#[test]
fn a_host_without_the_monitored_wait_never_touches_the_activity_window() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::a_host_without_the_monitored_wait_never_touches_the_activity_window",
        |_| {},
    ) {
        return;
    }
    let mut owner = Owner::start_with_hint(|| Ok((100, 30)), None);
    assert!(owner.listener.hardware_wait().is_none());
    // Decided once at installation: the decoder holds no window to extend.
    assert!(owner.listener.activity_sink().is_none());
    assert!(super::super::STREAM_DECODER.with(|decoder| decoder.borrow().activity.is_none()));
    for (case, bytes) in [
        ("key press", &b"a"[..]),
        ("mouse press", b"\x1b[<0;5;5M"),
        ("wheel up", b"\x1b[<64;5;5M"),
        ("bracketed paste", b"\x1b[200~pasted\x1b[201~"),
    ] {
        owner.writer.write_all(bytes).unwrap();
        let input = owner.next_input();
        assert!(input.stamp.is_some(), "{case}: {input:?}");
        assert_eq!(owner.listener.activity.until(), None, "{case}");
        owner.assert_idle_wait(false, case);
    }
}

#[test]
fn a_closed_power_gate_keeps_the_kernel_wait_inside_the_window() {
    let owner = Owner::start(|| Ok((100, 30)));
    let listener = &owner.listener;
    // MWAITX needs no power answer: no read is spawned and the gate is open.
    assert!(listener.power.borrow().is_none());
    let Some(_) = listener.hardware_wait() else {
        return;
    };
    assert!(listener.power_permits.get());
    // A backend waiting for its power answer (macOS before pmset replies,
    // or on battery) takes the kernel wait even with the window armed.
    listener.power_permits.set(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut bytes = [0; 1024];
    loop {
        // A startup wake may still be queued; collect it and wait again.
        listener.begin_collection();
        listener.collection_complete();
        listener.activity(Instant::now());
        listener
            .chunk(&mut bytes, Some(Duration::from_millis(1)), false)
            .unwrap();
        let wait = listener.take_waits(None);
        assert_eq!(wait.monitored, 0, "{wait:?}");
        if wait.path == crate::event_trace::InputWaitPath::PowerState {
            assert!(wait.kernel_unavailable > 0, "{wait:?}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never took the kernel wait: {wait:?}"
        );
    }
}

static TEST_SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100 << 16 | 30);
fn test_size() -> io::Result<(u16, u16)> {
    let size = TEST_SIZE.load(Ordering::Relaxed);
    Ok(((size >> 16) as u16, size as u16))
}

#[test]
fn resize_and_signal_wakes_never_enter_the_monitored_wait() {
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::resize_and_signal_wakes_never_enter_the_monitored_wait",
        |_| {},
    ) {
        return;
    }
    let owner = Owner::start(test_size);
    let until = Instant::now() + Duration::from_secs(5);
    let mut bytes = [0; 1024];
    // A signal-only wake (fatal-signal and hangup callbacks, the resize
    // envelope of a same-size transport) is collection, not input.
    let before = owner.listener.wake.notifier.tail();
    crate::wake::signal_only();
    // The wake callback rings before the listener thread publishes its
    // same-size transport record. Wait for that record too: published after
    // the size change below, it would read as a second resize.
    while !owner.listener.worker_ready() || owner.listener.wake.notifier.tail() == before {
        assert!(Instant::now() < until, "signal wake never arrived");
        assert!(
            owner
                .listener
                .chunk(&mut bytes, Some(Duration::from_millis(10)), false)
                .unwrap()
                .is_none()
        );
    }
    owner.listener.begin_collection();
    owner.listener.collection_complete();
    assert!(!owner.armed());
    owner.assert_idle_wait(false, "signal wake");
    // A real terminal resize: SIGWINCH with a new size reaches the decoder
    // as a resize event, through the listener's resize record.
    TEST_SIZE.store(54 << 16 | 30, Ordering::Relaxed);
    rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::WINCH)
        .unwrap();
    let input = owner.next_input();
    assert_eq!(input.event, Event::Resize(54, 30));
    assert_eq!(
        input.stamp.as_ref().map(|stamp| stamp.kind),
        Some(crate::tui::interaction_statistics::Kind::Resize)
    );
    assert!(!owner.armed(), "a resize armed the window");
    owner.assert_idle_wait(false, "resize");
}

#[test]
fn worker_and_controller_socket_wakes_never_enter_the_monitored_wait() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::listener::tests::worker_and_controller_socket_wakes_never_enter_the_monitored_wait",
        |_| {},
    ) {
        return;
    }
    // The controller connects before the UI starts, as `--frontend-fd` does.
    let (connection, controller) = crate::frontend::test_connection(None);
    let owner = Owner::start(|| Ok((100, 30)));
    let (sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    let publish_worker = move || sender.publish(42).map_err(|_| "receiver gone".to_owned());
    // The controller stays connected through every case: a hangup would end
    // the frontend pump, and its disconnect and job-end wakes would land
    // after the case under test.
    let mut writer = controller.try_clone().unwrap();
    let publish_controller = move || {
        writeln!(
            writer,
            r#"{{"jsonrpc":"2.0","method":"fs.changed","params":{{"uri":"vfs://cards/a.org"}}}}"#
        )
        .map_err(|error| error.to_string())
    };
    type Publish = Box<dyn FnOnce() -> Result<(), String> + Send>;
    let cases: [(&str, u64, Publish); 2] = [
        (
            "worker result",
            crate::wake::WORKER_RESULTS,
            Box::new(publish_worker),
        ),
        (
            "controller socket",
            crate::wake::CONTROLLER_RESULTS,
            Box::new(publish_controller),
        ),
    ];
    for (case, bit, publish) in cases {
        // Publish while the UI waits, so the wake ends a real wait.
        let until = Instant::now() + Duration::from_secs(5);
        let mut bytes = [0; 1024];
        owner.listener.take_waits(None);
        let publisher = publish_in_ui_wait(&owner.listener, publish);
        while !owner.listener.worker_ready() {
            assert!(Instant::now() < until, "{case}: wake never arrived");
            assert!(
                owner
                    .listener
                    .chunk(&mut bytes, Some(Duration::from_millis(50)), false)
                    .unwrap()
                    .is_none()
            );
        }
        publisher.join().unwrap().unwrap();
        let wait = owner.listener.take_waits(None);
        assert_eq!(wait.monitored + wait.recheck, 0, "{case}: {wait:?}");
        assert_ne!(owner.listener.begin_collection() & bit, 0, "{case}");
        owner.listener.collection_complete();
        assert!(!owner.armed(), "{case} armed the window");
        owner.assert_idle_wait(false, case);
    }
    assert_eq!(receiver.try_recv().unwrap(), 42);
    drop(controller);
    drop(connection);
}
