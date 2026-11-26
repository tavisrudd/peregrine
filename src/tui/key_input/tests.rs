use super::*;
use crate::document::mode::ORG_MODE;
use crate::test_fixtures::key;
use crate::tui::keymap::{Command, Keymap, Resolution};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn disabled_session_retains_the_original_reader_without_a_listener() {
    let session = Session::start(false, Some(0), ESC_WINDOW).unwrap();
    assert!(session.listener.is_none());
    LISTENER.with(|slot| assert!(slot.borrow().is_none()));
    terminal_active(false);
    terminal_active(true);
    LISTENER.with(|slot| assert!(slot.borrow().is_none()));
}

/// Physical reads handed to the UI decoder in order: each is one read's bytes,
/// its completing time and whether more is queued behind it.
struct Chunks(VecDeque<(Vec<u8>, Instant, bool)>);

impl ingress::RawSource for Chunks {
    fn read(
        &mut self,
        out: &mut [u8; 1024],
        _: Option<Duration>,
        _: bool,
    ) -> io::Result<Option<ingress::Chunk>> {
        Ok(self.0.pop_front().map(|(bytes, at, more)| {
            out[..bytes.len()].copy_from_slice(&bytes);
            ingress::Chunk::Data {
                len: bytes.len(),
                at,
                more,
            }
        }))
    }
}

#[test]
fn streaming_input_is_lazy_and_allocation_free_for_a_full_read() {
    let at = Instant::now() - Duration::from_millis(20);
    let chunks = VecDeque::from([(vec![b'x'; 1024], at, true)]);
    let _reader = ingress::install(Box::new(Chunks(chunks)), ESC_WINDOW, false);
    let mut decoder = Decoder::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(decoder.poll(&mut Terminal, Duration::ZERO).unwrap());
            let input = decoder.read_observed(&mut Terminal).unwrap();
            assert_eq!(input.event, ch('x'));
            assert_eq!(input.stamp.unwrap().started, at);
        }
        assert!(!decoder.poll(&mut Terminal, Duration::ZERO).unwrap());
    });
    assert_eq!(allocations, 0);
}

#[test]
fn delayed_ui_drain_reads_queued_chunks_before_expiring_escape() {
    let at = Instant::now() - Duration::from_secs(1);
    let window = Duration::from_millis(13);
    for (chunks, key, ready_at) in [
        (
            vec![
                (b"\x1b".to_vec(), at, true),
                (b"[A".to_vec(), at + Duration::from_millis(5), false),
            ],
            KeyCode::Up,
            at + Duration::from_millis(5),
        ),
        (
            vec![
                (b"\x1b[".to_vec(), at, true),
                (b"A".to_vec(), at + Duration::from_millis(15), false),
            ],
            KeyCode::Up,
            at + Duration::from_millis(15),
        ),
        (
            vec![(b"\x1b".to_vec(), at, true)],
            KeyCode::Esc,
            at + window,
        ),
    ] {
        let _reader = ingress::install(Box::new(Chunks(chunks.into())), window, false);
        assert!(event::poll(Duration::ZERO).unwrap());
        let stamped = event::read_timed().unwrap();
        assert_eq!(
            stamped.event,
            event::InternalEvent::Event(Event::Key(key.into()))
        );
        assert_eq!((stamped.first_byte_at, stamped.ready_at), (at, ready_at));
    }
}

#[test]
fn bounded_sequence_discard_and_mouse_decoding_do_not_allocate() {
    use crossterm::event::InternalEvent;
    use ingress::Parser;
    let at = Instant::now();
    let mut oversized = [b'1'; 600];
    oversized[..2].copy_from_slice(b"\x1b[");
    oversized[598..].copy_from_slice(b"mx");
    let mut parser = Parser::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        let (used, event) = parser.advance(&oversized, at, false);
        assert_eq!(used, oversized.len());
        assert_eq!(event.unwrap().event, InternalEvent::Event(ch('x')));
        let (_, mouse) = parser.advance(b"\x1b[<0;3;5M", at, false);
        std::assert_matches!(mouse.unwrap().event, InternalEvent::Event(Event::Mouse(_)));
    });
    assert_eq!(allocations, 0);
}

#[test]
fn raw_escape_window_uses_complete_readiness_and_keeps_partial_unicode() {
    use crossterm::event::InternalEvent;
    use ingress::Parser;
    let at = Instant::now() - Duration::from_secs(1);
    let mut parser = Parser::default();
    // A full physical read leaves a bare Esc pending, then UTF-8 starts
    // before its deadline but finishes after it. No UI drain restamps it.
    assert!(parser.advance(b"\x1b", at, true).1.is_none());
    let (used, esc) = parser.advance(&[0xc3], at + Duration::from_millis(5), false);
    assert_eq!(used, 0);
    let esc = esc.unwrap();
    assert!(
        parser
            .advance(&[0xc3], at + Duration::from_millis(5), false)
            .1
            .is_none()
    );
    let (_, character) = parser.advance(&[0xa9], at + Duration::from_millis(15), false);
    let character = character.unwrap();
    assert_eq!(character.first_byte_at, at + Duration::from_millis(5));
    assert_eq!(character.ready_at, at + Duration::from_millis(15));
    let mut decoder = Decoder::default();
    for event in [esc, character] {
        let InternalEvent::Event(raw) = event.event else {
            panic!("expected key");
        };
        decoder.pending.push_back(ObservedRaw {
            event: raw,
            started: event.first_byte_at,
            ready_at: event.ready_at,
        });
    }
    let mut empty = Script::new(VecDeque::new());
    assert_eq!(
        decoder.read(&mut empty).unwrap(),
        key(KeyCode::Esc, KeyModifiers::NONE)
    );
    assert_eq!(decoder.read(&mut empty).unwrap(), ch('é'));
}

#[test]
fn unrelated_ready_lookahead_ends_escape_wait_at_its_read_time() {
    let at = Instant::now() - Duration::from_secs(1);
    let ready = at + Duration::from_millis(5);
    let mut decoder = Decoder::default();
    decoder.pending.push_back(ObservedRaw {
        event: esc(),
        started: at,
        ready_at: at,
    });
    decoder.pending.push_back(ObservedRaw {
        event: Event::Resize(100, 30),
        started: ready,
        ready_at: ready,
    });
    let mut empty = Script::new(VecDeque::new());
    assert_eq!(
        decoder.read_observed(&mut empty).unwrap().escape_wait,
        Some(ready)
    );
    let resize = decoder.read_observed(&mut empty).unwrap();
    assert_eq!(resize.stamp.unwrap().started, ready);
}

fn timed_alt_fixture(window: Duration, delay: Duration, arrow: bool) -> (Decoder, Script) {
    let at = Instant::now();
    let mut decoder = Decoder {
        escape_window: window,
        ..Decoder::default()
    };
    for (event, ready_at) in std::iter::once((esc(), at))
        .chain(arrow.then(|| (ch('['), at)))
        .chain(std::iter::once((
            ch(if arrow { 'C' } else { 'x' }),
            at + delay,
        )))
    {
        decoder.pending.push_back(ObservedRaw {
            event,
            started: at,
            ready_at,
        });
    }
    (decoder, Script::new(VecDeque::new()))
}

proptest::proptest! {
    #[test]
    fn configured_escape_window_folds_only_completed_events(
        window_ms in 1u64..1000,
        delay_ms in 0u64..2000,
        arrow in proptest::bool::ANY,
    ) {
        let (mut decoder, mut empty) = timed_alt_fixture(
            Duration::from_millis(window_ms), Duration::from_millis(delay_ms), arrow,
        );
        let first = decoder.read(&mut empty).unwrap();
        let expected = if delay_ms <= window_ms {
            key(if arrow { KeyCode::Right } else { KeyCode::Char('x') }, KeyModifiers::ALT)
        } else { esc() };
        proptest::prop_assert_eq!(first, expected);
        if delay_ms > window_ms && !arrow {
            proptest::prop_assert_eq!(decoder.read(&mut empty).unwrap(), ch('x'));
        }
    }
}

#[test]
fn configured_escape_window_controls_alt_boundary_without_clock_waits() {
    for (delay, expected) in [
        (Duration::from_millis(17), KeyCode::Char('x')),
        (Duration::from_millis(18), KeyCode::Esc),
    ] {
        let (mut decoder, mut empty) = timed_alt_fixture(Duration::from_millis(17), delay, false);
        let first = decoder.read(&mut empty).unwrap();
        if expected == KeyCode::Char('x') {
            assert_eq!(first, key(KeyCode::Char('x'), KeyModifiers::ALT));
        } else {
            assert_eq!(first, key(KeyCode::Esc, KeyModifiers::NONE));
            assert_eq!(decoder.read(&mut empty).unwrap(), ch('x'));
        }
    }
}

#[test]
fn worker_wakes_defer_escape_expiry_for_default_and_custom_windows() {
    struct EarlyWorker {
        bytes: VecDeque<(Event, Instant)>,
        polls: usize,
        worker_ready: bool,
    }
    impl Source for EarlyWorker {
        fn poll(&mut self, _: Duration) -> io::Result<PollResult> {
            self.polls += 1;
            if self.worker_ready {
                Ok(PollResult::Worker)
            } else if self.bytes.is_empty() {
                Ok(PollResult::Timeout)
            } else {
                Ok(PollResult::Ready)
            }
        }
        fn read(&mut self) -> io::Result<Event> {
            self.bytes
                .pop_front()
                .map(|(event, _)| event)
                .ok_or_else(|| io::Error::other("read without terminal input"))
        }
        fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
            self.bytes
                .pop_front()
                .map(|(event, at)| (event, at, at))
                .ok_or_else(|| io::Error::other("read without terminal input"))
        }
    }

    for (escape_window, key_delay) in [
        (ESC_WINDOW, Duration::from_millis(5)),
        (Duration::from_millis(500), Duration::from_millis(100)),
    ] {
        // The decoder compares the escape deadline with the real clock, and
        // the default window is 10 ms: a deadline placed only milliseconds
        // ahead expired whenever the test thread was descheduled that long.
        // Starting the Esc in the future keeps the deadline unreached through
        // any scheduling delay; the folding rule only compares stamps.
        let started = Instant::now() + Duration::from_secs(60);
        let mut source = EarlyWorker {
            bytes: VecDeque::from([(esc(), started), (ch('x'), started + key_delay)]),
            polls: 0,
            worker_ready: true,
        };
        let mut decoder = Decoder {
            escape_window,
            ..Decoder::default()
        };

        let deferred = decoder.read_observed(&mut source).unwrap();
        std::assert_matches!(
            deferred.event,
            Event::Key(KeyEvent {
                code: KeyCode::Null,
                kind: KeyEventKind::Release,
                ..
            })
        );
        assert!(deferred.stamp.is_none());
        assert_eq!(deferred.escape_wait, None);
        assert_eq!(
            decoder.pending.front().map(|event| &event.event),
            Some(&esc())
        );
        assert_eq!(decoder.deferred_escape_until, Some(started + escape_window));
        assert!(!decoder.poll(&mut source, Duration::from_secs(1)).unwrap());
        assert_eq!(source.polls, 2, "sticky worker readiness must yield once");

        source.worker_ready = false;
        assert!(decoder.poll(&mut source, Duration::from_secs(1)).unwrap());
        let alt = decoder.read_observed(&mut source).unwrap();
        assert_eq!(alt.event, key(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(alt.stamp.unwrap().started, started);
        assert_eq!(alt.escape_wait, None);

        let started = Instant::now() - escape_window - Duration::from_millis(1);
        let mut expired_source = EarlyWorker {
            bytes: VecDeque::from([(esc(), started)]),
            polls: 0,
            worker_ready: true,
        };
        let mut expired_decoder = Decoder {
            escape_window,
            ..Decoder::default()
        };
        let escaped = expired_decoder.read_observed(&mut expired_source).unwrap();
        assert_eq!(escaped.event, esc());
        assert!(
            escaped
                .escape_wait
                .is_some_and(|until| until >= started && until <= Instant::now())
        );
        assert!(expired_decoder.pending.is_empty());
        assert!(
            !expired_decoder
                .poll(&mut expired_source, Duration::from_secs(1))
                .unwrap()
        );
        assert_eq!(expired_source.polls, 2, "expired Esc must not spin");
    }
}

#[test]
fn expired_escape_wait_uses_observation_time_not_a_future_deadline() {
    for escape_window in [ESC_WINDOW, Duration::from_millis(500)] {
        let started = Instant::now() - escape_window - Duration::from_millis(1);
        let mut decoder = Decoder {
            escape_window,
            ..Decoder::default()
        };
        decoder.pending.push_back(ObservedRaw {
            event: esc(),
            started,
            ready_at: started,
        });
        let input = decoder
            .read_observed(&mut Script::new(VecDeque::new()))
            .unwrap();
        assert_eq!(input.event, esc());
        assert!(
            input
                .escape_wait
                .is_some_and(|until| until <= Instant::now())
        );
    }
}

#[test]
fn configured_window_sets_both_escape_prefixed_arrow_deadlines() {
    for (delay, expected) in [
        (Duration::from_millis(17), KeyCode::Right),
        (Duration::from_millis(18), KeyCode::Esc),
    ] {
        let (mut decoder, mut empty) = timed_alt_fixture(Duration::from_millis(17), delay, true);
        let first = decoder.read(&mut empty).unwrap();
        if expected == KeyCode::Right {
            assert_eq!(first, key(KeyCode::Right, KeyModifiers::ALT));
        } else {
            assert_eq!(first, key(KeyCode::Esc, KeyModifiers::NONE));
        }
    }
    let now = Instant::now();
    assert_eq!(
        Decoder::timeout_until(now + Duration::from_millis(17), now),
        Duration::from_millis(17)
    );
    assert_eq!(Decoder::timeout_until(now, now), Duration::ZERO);
}

#[test]
fn zero_escape_window_requests_zero_poll_and_keeps_lone_escape() {
    struct TimeoutSource(Vec<Duration>);
    impl Source for TimeoutSource {
        fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
            self.0.push(timeout);
            Ok(PollResult::Timeout)
        }
        fn read(&mut self) -> io::Result<Event> {
            unreachable!("a zero-timeout poll found no input")
        }
    }

    let at = Instant::now() - Duration::from_secs(1);
    let mut decoder = Decoder {
        escape_window: Duration::ZERO,
        ..Decoder::default()
    };
    decoder.pending.push_back(ObservedRaw {
        event: esc(),
        started: at,
        ready_at: at,
    });
    let mut source = TimeoutSource(Vec::new());
    assert_eq!(
        decoder.read(&mut source).unwrap(),
        key(KeyCode::Esc, KeyModifiers::NONE)
    );
    assert_eq!(source.0, [Duration::ZERO]);
}

#[test]
fn bare_escape_finalizes_but_recognized_partial_sequences_do_not() {
    use ingress::Parser;
    let at = Instant::now();
    let mut parser = Parser::default();
    assert!(parser.advance(b"\x1b", at, true).1.is_none());
    assert!(
        parser
            .finalize_bare_esc(at + ESC_WINDOW - Duration::from_nanos(1))
            .is_none()
    );
    let event = parser.finalize_bare_esc(at + ESC_WINDOW).unwrap();
    assert_eq!((event.first_byte_at, event.ready_at), (at, at + ESC_WINDOW));
    for bytes in [b"\x1b[".as_slice(), b"\x1bO", &[0xc3], b"\x1b[200~paste"] {
        let mut parser = Parser::default();
        assert!(parser.advance(bytes, at, true).1.is_none());
        assert!(
            parser
                .finalize_bare_esc(at + Duration::from_secs(60))
                .is_none()
        );
    }
}

#[test]
fn hangup_pipe_flags_and_empty_read() {
    use std::os::fd::AsFd;
    let (reader, writer) = hangup_pipe().unwrap();
    for end in [reader.as_fd(), writer.as_fd()] {
        assert!(
            rustix::io::fcntl_getfd(end)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        assert!(
            rustix::fs::fcntl_getfl(end)
                .unwrap()
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
    }
    assert_eq!(
        rustix::io::read(&reader, &mut [0]).unwrap_err(),
        rustix::io::Errno::AGAIN
    );
}

#[cfg(target_os = "linux")]
#[test]
fn hangup_task_closes_pipe_when_thread_spawn_fails() {
    use std::io::Read;
    // The pipe is close-on-exec, but a child that another test forks holds a
    // copy of its write end until that child execs, and the read below would
    // then see no end-of-file. Run alone, so nothing else forks meanwhile.
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::tests::hangup_task_closes_pipe_when_thread_spawn_fails",
        |_| {},
    ) {
        return;
    }
    let (reader, writer) = hangup_pipe().unwrap();
    let mut observer = reader.try_clone().unwrap();
    let task = hangup_task(reader, writer);
    let mut byte = [0];
    assert_eq!(
        observer.read(&mut byte).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let result = std::thread::Builder::new()
        .stack_size(usize::MAX / 2)
        .spawn(task);
    assert!(result.is_err());
    assert_eq!(observer.read(&mut byte).unwrap(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn hangup_and_stdin_rebind_in_isolated_pty() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    const PROBE: &str = "PERE_TEST_HANGUP_PIPE";
    if std::env::var_os(PROBE).is_some() {
        let tty = std::fs::File::open("/dev/stdin").unwrap();
        let before = rustix::fs::fcntl_getfl(&tty).unwrap();
        use_terminal_input(&tty).unwrap();
        assert_eq!(rustix::fs::fcntl_getfl(std::io::stdin()).unwrap(), before);
        assert_eq!(rustix::fs::fcntl_getfl(&tty).unwrap(), before);
        watch_for_hangup();
        println!("HANGUP_PROBE_READY");
        std::io::stdout().flush().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let mut byte = [0];
            let result = std::io::stdin().read(&mut byte);
            if HUNG_UP.load(Ordering::Acquire)
                && matches!(result, Err(ref error) if error.kind() == io::ErrorKind::WouldBlock)
            {
                break;
            }
            assert!(Instant::now() < until, "hangup did not replace stdin");
            std::thread::yield_now();
        }
        // The writer must outlive the watcher, so later reads do not see EOF.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            std::io::stdin().read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        return;
    }
    let size = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (master, slave) = crate::test_fixtures::open_test_pty(Some(size));
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC).unwrap();
    let mut child = crate::test_fixtures::TestChild(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tui::key_input::tests::hangup_and_stdin_rebind_in_isolated_pty",
                "--nocapture",
            ])
            .env(PROBE, "1")
            .stdin(Stdio::from(slave))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "probe exited early"
        );
        if line.contains("HANGUP_PROBE_READY") {
            break;
        }
    }
    drop(master);
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < until, "probe did not exit after hangup");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Events that are all ready at once, as one terminal read delivers them:
/// every event carries the time of the first read, so a descheduled test
/// thread cannot push a later event past the escape window.
struct Script {
    events: VecDeque<Event>,
    read_at: Option<Instant>,
}

impl Script {
    fn new(events: impl Into<VecDeque<Event>>) -> Self {
        Self {
            events: events.into(),
            read_at: None,
        }
    }
}

impl Source for Script {
    fn poll(&mut self, _: Duration) -> io::Result<PollResult> {
        Ok(if self.events.is_empty() {
            PollResult::Timeout
        } else {
            PollResult::Ready
        })
    }

    fn read(&mut self) -> io::Result<Event> {
        Ok(self.events.pop_front().expect("read with nothing ready"))
    }

    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        let event = self.read()?;
        let at = *self.read_at.get_or_insert_with(Instant::now);
        Ok((event, at, at))
    }
}

/// A terminal that hangs up while a wait is blocked: the watcher wakes
/// the wait (a same-size resize event) and records the loss, as
/// `watch_for_hangup` and the fatal-signal handler do.
struct Waking {
    waits: usize,
    ended: Option<InputEnded>,
    lost: bool,
}

impl Source for Waking {
    fn poll(&mut self, _: Duration) -> io::Result<PollResult> {
        self.waits += 1;
        self.lost = true;
        Ok(PollResult::Ready)
    }

    fn read(&mut self) -> io::Result<Event> {
        self.waits += 1;
        self.lost = true;
        Ok(Event::Resize(80, 24))
    }

    fn ended(&mut self) -> Option<InputEnded> {
        if self.lost { self.ended.take() } else { None }
    }
}

fn waking(ended: InputEnded) -> Waking {
    Waking {
        waits: 0,
        ended: Some(ended),
        lost: false,
    }
}

#[test]
fn a_wait_woken_by_a_lost_terminal_ends_instead_of_reporting_input() {
    let mut source = waking(InputEnded::TerminalLost);
    let error = Decoder::default()
        .poll(&mut source, Duration::from_secs(86_400))
        .unwrap_err();
    assert!(is_input_ended(&error));
    assert_eq!(source.waits, 1);
}

#[test]
fn a_read_woken_by_a_lost_terminal_ends_instead_of_returning_the_wake() {
    let mut source = waking(InputEnded::TerminalLost);
    let error = Decoder::default().read(&mut source).unwrap_err();
    assert!(is_input_ended(&error));
    assert_eq!(source.waits, 1);
}

#[test]
fn a_fatal_signal_ends_a_wait() {
    let mut source = waking(InputEnded::FatalSignal);
    let error = Decoder::default()
        .poll(&mut source, Duration::from_secs(86_400))
        .unwrap_err();
    assert!(is_input_ended(&error));
    assert!(error.to_string().contains("signal"));
}

#[test]
fn a_wait_on_an_already_ended_input_does_not_start() {
    let mut source = waking(InputEnded::TerminalLost);
    source.lost = true;
    assert!(
        Decoder::default()
            .poll(&mut source, Duration::ZERO)
            .is_err()
    );
    assert_eq!(source.waits, 0);
}

#[test]
fn eio_eof_and_broken_pipe_are_a_lost_terminal_other_errors_are_not() {
    assert!(is_input_ended(&lost_or(io::Error::from_raw_os_error(
        libc::EIO
    ))));
    for kind in [io::ErrorKind::UnexpectedEof, io::ErrorKind::BrokenPipe] {
        assert!(is_input_ended(&lost_or(io::Error::from(kind))));
    }
    assert!(!is_input_ended(&lost_or(io::Error::from(
        io::ErrorKind::PermissionDenied
    ))));
}

fn esc() -> Event {
    key(KeyCode::Esc, KeyModifiers::NONE)
}

fn ch(c: char) -> Event {
    key(KeyCode::Char(c), KeyModifiers::NONE)
}

/// Everything the decoder yields for `input`.
fn decode(input: Vec<Event>) -> Vec<Event> {
    let mut source = Script::new(input);
    let mut decoder = Decoder::default();
    let mut out = Vec::new();
    while decoder.poll(&mut source, Duration::ZERO).unwrap() {
        out.push(decoder.read(&mut source).unwrap());
    }
    out
}

#[test]
fn observed_source_ingress_precedes_return_and_assigns_one_logical_id() {
    let mut decoder = Decoder::default();
    let mut source = Script::new(vec![esc(), ch('x'), ch('y')]);
    let before = Instant::now();
    let alt = decoder.read_observed(&mut source).unwrap();
    let after = Instant::now();
    assert_eq!(alt.event, key(KeyCode::Char('x'), KeyModifiers::ALT));
    let stamp = alt.stamp.unwrap();
    assert!(stamp.id > 0);
    assert!(stamp.started >= before && stamp.started <= after);
    let next = decoder.read_observed(&mut source).unwrap();
    assert_eq!(next.event, ch('y'));
    assert!(next.stamp.unwrap().id > stamp.id);
}

#[test]
fn alt_folding_keeps_earliest_ingress_without_restamping_pending_events() {
    let first = Instant::now() - Duration::from_secs(1);
    let second = first + Duration::from_millis(1);
    let third = first + Duration::from_millis(2);
    let mut decoder = Decoder::default();
    decoder.pending.push_back(ObservedRaw {
        event: esc(),
        started: first,
        ready_at: first,
    });
    decoder.pending.push_back(ObservedRaw {
        event: ch('['),
        started: second,
        ready_at: second,
    });
    decoder.pending.push_back(ObservedRaw {
        event: ch('C'),
        started: third,
        ready_at: third,
    });
    let alt = decoder
        .read_observed(&mut Script::new(VecDeque::new()))
        .unwrap();
    assert_eq!(alt.event, key(KeyCode::Right, KeyModifiers::ALT));
    assert_eq!(alt.stamp.unwrap().started, first);

    decoder.pending.push_back(ObservedRaw {
        event: esc(),
        started: first,
        ready_at: first,
    });
    decoder.pending.push_back(ObservedRaw {
        event: ch('['),
        started: second,
        ready_at: second,
    });
    decoder.pending.push_back(ObservedRaw {
        event: ch('z'),
        started: third,
        ready_at: third,
    });
    let mut empty = Script::new(VecDeque::new());
    assert_eq!(
        decoder
            .read_observed(&mut empty)
            .unwrap()
            .stamp
            .unwrap()
            .started,
        first
    );
    let bracket = decoder.read_observed(&mut empty).unwrap();
    assert_eq!(bracket.event, ch('['));
    assert_eq!(bracket.stamp.unwrap().started, second);
    let tail = decoder.read_observed(&mut empty).unwrap();
    assert_eq!(tail.event, ch('z'));
    assert_eq!(tail.stamp.unwrap().started, third);
}

#[test]
fn actual_lookahead_retains_the_time_it_was_read() {
    let mut decoder = Decoder::default();
    let mut source = Script::new(vec![esc(), ch('[')]);
    assert_eq!(decoder.read_observed(&mut source).unwrap().event, esc());
    let retained = decoder.pending.front().unwrap().started;
    let read_later = decoder
        .read_observed(&mut Script::new(VecDeque::new()))
        .unwrap();
    assert_eq!(read_later.event, ch('['));
    assert_eq!(read_later.stamp.unwrap().started, retained);
}

#[test]
fn only_external_interaction_classes_receive_stamps() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 2,
            row: 3,
            modifiers: KeyModifiers::NONE,
        })
    };
    let observed = vec![
        ch('a'),
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
        mouse(MouseEventKind::Moved),
        mouse(MouseEventKind::Up(event::MouseButton::Left)),
        Event::Resize(54, 24),
        Event::Paste("private pasted contents".into()),
        Event::FocusGained,
        Event::FocusLost,
    ];
    let mut source = Script::new(observed);
    let mut decoder = Decoder::default();
    let mut previous = 0;
    for kind in [
        Kind::Key,
        Kind::Key,
        Kind::Mouse,
        Kind::Mouse,
        Kind::Resize,
        Kind::Paste,
        Kind::Focus,
        Kind::Focus,
    ] {
        let stamp = decoder.read_observed(&mut source).unwrap().stamp.unwrap();
        assert!(stamp.id > previous);
        assert_eq!(stamp.kind, kind);
        previous = stamp.id;
    }
    let ignored = vec![
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        )),
        key(KeyCode::Null, KeyModifiers::NONE),
    ];
    let mut source = Script::new(ignored);
    for _ in 0..2 {
        assert!(decoder.read_observed(&mut source).unwrap().stamp.is_none())
    }
    assert!(InputEvent::synthetic(ch('a')).stamp.is_none());
}

#[test]
fn inline_mouse_rejection_retains_original_observation_kind() {
    let mouse = Event::Mouse(event::MouseEvent {
        kind: event::MouseEventKind::Moved,
        column: 4,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    let mut decoder = Decoder::default();
    let observed = decoder
        .read_observed(&mut Script::new(vec![mouse]))
        .unwrap();
    let started = observed.stamp.as_ref().unwrap().started;
    let id = observed.stamp.as_ref().unwrap().id;
    let mapped = local_observed(observed, Some((10, 5)));
    std::assert_matches!(
        mapped.event,
        Event::Key(KeyEvent {
            code: KeyCode::Null,
            ..
        })
    );
    let stamp = mapped.stamp.unwrap();
    assert_eq!(stamp.kind, Kind::Mouse);
    assert_eq!(stamp.id, id);
    assert_eq!(stamp.started, started);
}

#[test]
fn ordinary_observed_input_adds_no_allocations() {
    struct Repeated;
    impl Source for Repeated {
        fn poll(&mut self, _: Duration) -> io::Result<PollResult> {
            Ok(PollResult::Ready)
        }
        fn read(&mut self) -> io::Result<Event> {
            Ok(ch('x'))
        }
    }
    let mut decoder = Decoder::default();
    let mut previous = 0;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1000 {
            let observed = decoder.read_observed(&mut Repeated).unwrap();
            let id = observed.stamp.unwrap().id;
            assert!(id > previous);
            previous = id;
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn esc_then_bracket_and_arrow_letter_is_alt_arrow() {
    // What crossterm yields for `ESC ESC [ C`.
    let shifted_c = key(KeyCode::Char('C'), KeyModifiers::SHIFT);
    assert_eq!(
        decode(vec![esc(), ch('['), shifted_c]),
        vec![key(KeyCode::Right, KeyModifiers::ALT)]
    );
    assert_eq!(
        decode(vec![
            esc(),
            ch('O'),
            key(KeyCode::Char('D'), KeyModifiers::SHIFT)
        ]),
        vec![key(KeyCode::Left, KeyModifiers::ALT)]
    );
}

#[test]
fn esc_then_a_plain_key_is_that_key_with_alt() {
    assert_eq!(
        decode(vec![esc(), ch('x')]),
        vec![key(KeyCode::Char('x'), KeyModifiers::ALT)]
    );
    assert_eq!(
        decode(vec![esc(), key(KeyCode::Right, KeyModifiers::NONE)]),
        vec![key(KeyCode::Right, KeyModifiers::ALT)]
    );
}

#[test]
fn only_a_lone_esc_reports_its_decoder_wait() {
    let observed = |input: Vec<Event>| {
        let mut source = Script::new(input);
        let before = Instant::now();
        let event = Decoder::default().read_observed(&mut source).unwrap();
        (event.event, event.escape_wait, before)
    };
    let (event, wait, before) = observed(vec![esc()]);
    assert_eq!(event, esc());
    assert!(wait.is_some_and(|until| until >= before));
    assert_eq!(observed(vec![esc(), ch('x')]).1, None);
    assert_eq!(observed(vec![ch('x')]).1, None);
}

#[test]
fn what_does_not_fold_is_returned_in_order() {
    let resize = Event::Resize(80, 24);
    assert_eq!(decode(vec![esc(), resize.clone()]), vec![esc(), resize]);
    assert_eq!(decode(vec![esc(), esc()]), vec![esc(), esc()]);
    assert_eq!(
        decode(vec![esc(), ch('['), ch('q')]),
        vec![esc(), ch('['), ch('q')]
    );
    assert_eq!(decode(vec![esc(), ch('[')]), vec![esc(), ch('[')]);
    let alt_x = key(KeyCode::Char('x'), KeyModifiers::ALT);
    assert_eq!(decode(vec![esc(), alt_x.clone()]), vec![esc(), alt_x]);
}

#[test]
fn poll_sees_events_read_ahead() {
    let mut source = Script::new(vec![esc(), ch('[')]);
    let mut decoder = Decoder::default();
    assert_eq!(decoder.read(&mut source).unwrap(), esc());
    assert!(
        decoder
            .poll(&mut Script::new(VecDeque::new()), Duration::ZERO)
            .unwrap()
    );
    assert_eq!(
        decoder.read(&mut Script::new(VecDeque::new())).unwrap(),
        ch('[')
    );
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn scripted_source_uses_the_decoder_and_real_worker_collection() {
    if !crate::test_fixtures::run_isolated(
        "tui::key_input::tests::scripted_source_uses_the_decoder_and_real_worker_collection",
        |_| {},
    ) {
        return;
    }
    struct Script(Option<Event>, Instant);
    impl Source for Script {
        fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
            if self.0.is_some() {
                Ok(PollResult::Ready)
            } else if wait_scripted_wake(timeout)? {
                Ok(PollResult::Worker)
            } else {
                Ok(PollResult::Timeout)
            }
        }
        fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
            let event = self.read()?;
            Ok((event, self.1, self.1))
        }
        fn read(&mut self) -> io::Result<Event> {
            self.0
                .take()
                .ok_or_else(|| io::Error::other("script exhausted"))
        }
    }
    let input = ch('x');
    let at = Instant::now() - Duration::from_millis(1);
    let session = ScriptSession::start(Script(Some(input.clone()), at)).unwrap();
    prepare(ESC_WINDOW);
    assert_eq!(readiness(Duration::ZERO).unwrap(), Readiness::Terminal);
    let observed = read_observed().unwrap();
    assert_eq!(observed.event, input);
    assert_eq!(observed.stamp.unwrap().started, at);
    begin_collection();
    collection_complete();
    let (send, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    send.publish(42).unwrap();
    assert_eq!(
        readiness(Duration::from_secs(1)).unwrap(),
        Readiness::Worker
    );
    assert_ne!(begin_collection() & crate::wake::WORKER_RESULTS, 0);
    assert!(collection_pending());
    assert_eq!(receiver.try_recv().unwrap(), 42);
    collection_complete();
    drop(session);
    LISTENER.with(|slot| assert!(slot.borrow().is_none()));
    SCRIPT_SOURCE.with(|slot| assert!(slot.borrow().is_none()));
}

#[test]
fn the_activity_window_starts_unarmed_and_only_grows() {
    let base = Instant::now();
    let window = ActivityWindow::new(base, Duration::from_secs(3));
    assert_eq!(window.until(), None);
    let later = base + Duration::from_millis(10);
    window.extend(later);
    assert_eq!(window.until(), Some(later + Duration::from_secs(3)));
    // Input read out of order never shortens the window.
    window.extend(base);
    assert_eq!(window.until(), Some(later + Duration::from_secs(3)));
}

#[test]
fn a_new_window_length_applies_to_later_input_only() {
    let base = Instant::now();
    let window = ActivityWindow::new(base, Duration::from_secs(1));
    window.extend(base);
    window.set_length(Duration::from_millis(500));
    // The armed end stays; the next input arms the shorter length.
    assert_eq!(window.until(), Some(base + Duration::from_secs(1)));
    let later = base + Duration::from_secs(5);
    window.extend(later);
    assert_eq!(window.until(), Some(later + Duration::from_millis(500)));
}

#[test]
fn only_keyboard_and_mouse_kinds_arm_the_monitored_wait() {
    use super::super::interaction_statistics::Kind;
    for kind in [Kind::Key, Kind::Mouse, Kind::Wheel, Kind::Paste] {
        assert!(arms_monitored_wait(kind), "{kind:?}");
    }
    for kind in [
        Kind::Focus,
        Kind::Resize,
        Kind::Socket,
        Kind::Worker,
        Kind::File,
        Kind::Timer,
        Kind::Startup,
        Kind::AsyncPreview,
    ] {
        assert!(!arms_monitored_wait(kind), "{kind:?}");
    }
}

/// The commands the event loop would run for `reads`, each one physical
/// terminal read: bytes through the UI decoder, then the document keymap.
/// Kitty releases and bare modifier presses are dropped as the loop drops them.
fn commands_for_reads(reads: &[&[u8]]) -> Vec<Command> {
    commands_for_reads_in(reads, &crate::document::mode::ORG_MODE, &[])
}

/// [`commands_for_reads`] with `mode` and `minors` active in the keymap.
fn commands_for_reads_in(
    reads: &[&[u8]],
    mode: &'static pere_core::mode::MajorMode,
    minors: &[crate::tui::keymap::Mode],
) -> Vec<Command> {
    use crate::tui::keymap::{Keymap, Resolution};
    let at = Instant::now() - Duration::from_secs(1);
    let chunks = reads
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let ms = Duration::from_millis(index as u64);
            (bytes.to_vec(), at + ms, false)
        })
        .collect();
    let _reader = ingress::install(Box::new(Chunks(chunks)), ESC_WINDOW, false);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(mode, minors);
    let mut decoder = Decoder::default();
    let mut commands = Vec::new();
    while decoder.poll(&mut Terminal, Duration::ZERO).unwrap() {
        let event = decoder.read(&mut Terminal).unwrap();
        if crate::tui::input_orchestration::ignored_input(&event) {
            continue;
        }
        let Event::Key(key) = event else {
            panic!("expected only keys, got {event:?}");
        };
        match keymap.feed(key) {
            Resolution::Command(command) => commands.push(command),
            other => panic!("{key:?} resolved to {other:?} for reads {reads:?}"),
        }
    }
    commands
}

/// Every way the terminal can deliver `stream`: one coalesced read, one read
/// per byte, and each two-read split.
fn deliveries(stream: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut all = vec![vec![stream], stream.chunks(1).collect()];
    all.extend((1..stream.len()).map(|cut| vec![&stream[..cut], &stream[cut..]]));
    all
}

/// C1193: a held `C-<right>` turning into `C-<left>` (and plain arrows turning
/// into Control arrows and back) stays word motion for every encoding the
/// terminal stack can send and every way its bytes can be split across reads,
/// and the commands move by words and cells through the real cursor engine.
#[test]
fn held_arrow_runs_that_change_direction_or_modifier_keep_their_unit() {
    use crate::tui::cursor_tests::{at, document, present, step};
    use Command::{BackwardChar, BackwardWord, ForwardChar, ForwardWord};
    let repeat = |unit: &[u8], times: usize| unit.repeat(times);
    // Legacy xterm modifier encoding, as tmux and most terminals send it.
    let legacy_words = [repeat(b"\x1b[1;5C", 4), repeat(b"\x1b[1;5D", 4)].concat();
    // Kitty keyboard protocol with event types: Control press, key press,
    // repeats, the key release, the next key press while Control stays down.
    let kitty_words = [
        b"\x1b[57442;5u".to_vec(),
        b"\x1b[1;5:1C".to_vec(),
        repeat(b"\x1b[1;5:2C", 2),
        b"\x1b[1;5:3C".to_vec(),
        b"\x1b[1;5:1D".to_vec(),
        repeat(b"\x1b[1;5:2D", 2),
        b"\x1b[1;5:3D".to_vec(),
        b"\x1b[57442;1:3u".to_vec(),
    ]
    .concat();
    let mixed = [
        repeat(b"\x1b[C", 2),
        repeat(b"\x1b[1;5C", 3),
        repeat(b"\x1b[C", 1),
        repeat(b"\x1b[1;5D", 2),
        repeat(b"\x1b[D", 2),
        repeat(b"\x1bOC", 1),
    ]
    .concat();
    let words = |n: usize, m: usize| [vec![ForwardWord; n], vec![BackwardWord; m]].concat();
    let cases = [
        (legacy_words, words(4, 4)),
        (kitty_words, words(3, 3)),
        (
            mixed,
            [
                vec![ForwardChar; 2],
                vec![ForwardWord; 3],
                vec![ForwardChar],
                vec![BackwardWord; 2],
                vec![BackwardChar; 2],
                vec![ForwardChar],
            ]
            .concat(),
        ),
    ];
    for (stream, expected) in &cases {
        for reads in deliveries(stream) {
            assert_eq!(
                &commands_for_reads(&reads),
                expected,
                "reads {:?}",
                reads
                    .iter()
                    .map(|read| String::from_utf8_lossy(read))
                    .collect::<Vec<_>>()
            );
        }
    }
    // The commands reach the one cursor engine as word and cell motion.
    let text = "* Heading\nalpha beta gamma delta epsilon zeta\n";
    let mut nav = document(text, "cursor.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let start = text.find("alpha").unwrap();
    let mut state = at(&canvas, &witness, start);
    for (_, commands) in &cases {
        for command in commands {
            let operation = crate::tui::cursor_dispatch::cursor_command(*command).unwrap();
            let next = step(&canvas, &witness, state, operation);
            let moved = next.target.hit.byte.abs_diff(state.target.hit.byte);
            match command {
                ForwardChar | BackwardChar => assert!(moved <= 1, "{command:?} moved {moved}"),
                _ => assert!(moved > 1, "{command:?} moved {moved} bytes: not a word"),
            }
            state = next;
        }
        state = at(&canvas, &witness, start);
    }
}

/// C1432: directory history forward is `C-M-,`, which only a terminal
/// reporting CSI-u (kitty keyboard) codes can send; back is `M-,`, sent as
/// ESC then comma by every terminal. Both reach their commands in directory
/// mode however the bytes are split across reads.
#[test]
fn csi_u_control_meta_comma_reaches_directory_history_forward() {
    use crate::tui::keymap::Mode;
    let minors = [Mode::Minibuffer, Mode::EntrySearch];
    for (stream, expected) in [
        (&b"\x1b[44;7u"[..], Command::EntryHistoryForward),
        (&b"\x1b[44;3u"[..], Command::EntryHistoryBack),
        (&b"\x1b,"[..], Command::EntryHistoryBack),
    ] {
        for reads in deliveries(stream) {
            assert_eq!(
                commands_for_reads_in(&reads, &crate::mode::DIRECTORY_MODE, &minors),
                [expected],
                "{:?}",
                String::from_utf8_lossy(stream)
            );
        }
    }
}

#[test]
fn shift_selection_raw_terminal_encodings_preserve_backtab() {
    let at = Instant::now();
    for (bytes, expected) in [
        (&b"\x1b[1;2B"[..], Command::LineDown),
        (&b"\x1b[1;2H"[..], Command::Start),
        (&b"\x1b[1;2F"[..], Command::End),
        (&b"\x1b[57420;2u"[..], Command::LineDown),
        (&b"\x1b[102;6u"[..], Command::ForwardChar),
        (&b"\x1b[Z"[..], Command::OrgShifttab),
        (&b"\x1b[9;2u"[..], Command::OrgShifttab),
    ] {
        for split in 1..=bytes.len() {
            let mut chunks = VecDeque::from([(bytes[..split].to_vec(), at, split < bytes.len())]);
            if split < bytes.len() {
                chunks.push_back((bytes[split..].to_vec(), at, false));
            }
            let _reader = ingress::install(Box::new(Chunks(chunks)), ESC_WINDOW, false);
            let mut decoder = Decoder::default();
            let Event::Key(key) = decoder.read_observed(&mut Terminal).unwrap().event else {
                panic!("expected a keyboard event");
            };
            let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
            map.set_modes(&ORG_MODE, &[]);
            assert_eq!(
                map.feed(key),
                Resolution::Command(expected),
                "{bytes:?} split {split}"
            );
        }
    }
}
