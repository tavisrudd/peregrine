//! The one place terminal input is read: `poll` and `read` here replace
//! crossterm's, so every wait and every read in the event loop sees the same
//! decoded events.
//!
//! Terminals send Alt as a bare ESC before the key, and some send an arrow as
//! `ESC ESC [ C`. crossterm turns the second ESC of that into its own Esc
//! event and then types `[` and `C`, so the viewer folds them back: an Esc
//! followed within [`ESC_WINDOW`] by a plain key becomes that key with Alt
//! (Emacs's ESC prefix), and Esc, `[` or `O`, and an arrow letter become the
//! arrow with Alt. An Esc with nothing after it in the window stays Esc.
//!
//! The window is the only lag this adds, and only to a lone Esc. A terminal
//! writes the bytes of one key together, and tmux delivers them in one read,
//! so they are already queued when the Esc is read. The short wait covers
//! a sequence split across packets (SSH, a phone keyboard).

use super::{interaction_input::InputEvent, interaction_statistics::Kind};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    collections::VecDeque,
    fmt, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

/// How long a lone Esc waits for the rest of an Alt key. Shorter than a
/// frame, so Esc still feels instant, and longer than the gap between the
/// packets of one key.
pub(super) const ESC_WINDOW: Duration = Duration::from_millis(10);

/// Why input can no longer arrive. It is an `io::Error` so that every `?` in
/// the event loop ends the loop through the normal cleanup; `run_interactive`
/// recognizes it with [`is_input_ended`] and treats it as a quit.
#[derive(Debug)]
pub(super) enum InputEnded {
    /// The terminal hung up: EOF, a hangup, or a read error that cannot heal.
    TerminalLost,
    /// `SIGHUP` or `SIGTERM` arrived ([`super::fatal_signal`]).
    FatalSignal,
}

impl fmt::Display for InputEnded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TerminalLost => "terminal closed",
            Self::FatalSignal => "terminated by signal",
        })
    }
}

impl std::error::Error for InputEnded {}

impl From<InputEnded> for io::Error {
    fn from(ended: InputEnded) -> Self {
        io::Error::new(io::ErrorKind::ConnectionAborted, ended)
    }
}

/// Whether `error` says input ended for good (see [`InputEnded`]): the
/// viewer should quit, not report a failure.
pub(super) fn is_input_ended(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<InputEnded>().is_some())
}

/// A read or poll error on a terminal that is gone (EIO on a hung-up pty, a
/// broken pipe, end of file) is the terminal being lost, not a failure.
fn lost_or(error: io::Error) -> io::Error {
    let gone = HUNG_UP.load(Ordering::Acquire)
        || matches!(
            error.kind(),
            io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
        )
        || error.raw_os_error() == Some(libc::EIO);
    if gone {
        InputEnded::TerminalLost.into()
    } else {
        error
    }
}

/// Where events come from: crossterm, or a script in tests.
pub(super) trait Source {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool>;
    fn read(&mut self) -> io::Result<Event>;
    /// Whether input can no longer arrive: checked before every wait.
    fn ended(&mut self) -> Option<InputEnded> {
        None
    }
}

struct Terminal;

/// Set by the watcher thread when the terminal on standard input hung up.
static HUNG_UP: AtomicBool = AtomicBool::new(false);

/// Make `/dev/tty` standard input, for a viewer whose standard input was a
/// pipe that has been read. Call it before [`watch_for_hangup`] and any
/// terminal use, so that crossterm's reader and the watcher see the terminal
/// and not the closed pipe.
pub(super) fn use_controlling_terminal() -> io::Result<()> {
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("no terminal to read keys from: {error}"),
            )
        })?;
    use_terminal_input(&tty)
}

/// Bind the event reader and hangup watcher to the UI transport's terminal.
pub(super) fn use_terminal_input(tty: &std::fs::File) -> io::Result<()> {
    // SAFETY: both descriptors are open; `dup2` replaces standard input.
    if unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(tty), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Darwin has no `pipe2` binding: configure both ends before publishing them.
/// Owned descriptors close automatically if any setup operation fails.
#[cfg(any(target_vendor = "apple", test))]
fn darwin_hangup_pipe() -> io::Result<[std::os::fd::RawFd; 2]> {
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

    let mut ends = [-1; 2];
    // SAFETY: `ends` has room for the two descriptors `pipe` writes.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful `pipe` returns two new, uniquely owned descriptors.
    let ends = ends.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    for end in &ends {
        let fd = end.as_raw_fd();
        for (get, set, flag) in [
            (libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC),
            (libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK),
        ] {
            // SAFETY: `fd` is open and these commands take integer arguments.
            let flags = unsafe { libc::fcntl(fd, get) };
            if flags < 0 || unsafe { libc::fcntl(fd, set, flags | flag) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(ends.map(IntoRawFd::into_raw_fd))
}

/// Watch the terminal on standard input for a hangup (tmux killed, an SSH
/// connection dropped) and make the input functions here report it.
///
/// crossterm cannot do this itself: once the terminal hung up, its reader
/// calls `read(0)` in a loop that only ends on data or an error, and `read`
/// returns zero bytes forever, so a `poll` or `read` call never returns and
/// the event loop never reaches its top to see a signal. The watcher waits
/// for the hangup (`poll(2)` reports it whatever events are asked for), sets
/// [`HUNG_UP`], and swaps standard input for an empty non-blocking pipe
/// (whose reads fail with `WouldBlock`, the one error crossterm's loop ends
/// on). crossterm's `poll` then returns within its timeout, the next wait
/// here sees [`HUNG_UP`] and reports [`InputEnded::TerminalLost`], and the
/// viewer quits through its normal cleanup. Does nothing when standard input
/// is not a terminal.
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(super) fn watch_for_hangup() {
    // The WASIX crossterm source reports stdin EOF and poll errors directly.
    // It does not need the native reader's descriptor-replacement workaround.
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(super) fn watch_for_hangup() {
    // SAFETY: `isatty` only inspects a file descriptor.
    if unsafe { libc::isatty(0) } != 1 {
        return;
    }
    // An empty pipe whose write end stays open (and so is never read as
    // end of file). Made now, not in the watcher.
    #[cfg(target_vendor = "apple")]
    let ends = match darwin_hangup_pipe() {
        Ok(ends) => ends,
        Err(_) => return,
    };
    #[cfg(not(target_vendor = "apple"))]
    let ends = {
        let mut ends = [-1; 2];
        // SAFETY: `ends` has room for the two descriptors `pipe2` writes.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return;
        }
        ends
    };
    let [failing, writer] = ends;
    let spawned = std::thread::Builder::new()
        .name("ov-terminal-watch".into())
        .spawn(move || {
            let mut fd = libc::pollfd {
                fd: 0,
                events: 0,
                revents: 0,
            };
            loop {
                // SAFETY: one valid `pollfd`; blocks until a hangup or error.
                let ready = unsafe { libc::poll(&mut fd, 1, -1) };
                if ready > 0 {
                    break;
                }
                if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return;
                }
            }
            HUNG_UP.store(true, Ordering::Release);
            // SAFETY: both descriptors are open; `dup2` replaces standard input.
            unsafe {
                libc::dup2(failing, 0);
            }
            super::wake::signal_only();
        });
    if spawned.is_err() {
        // SAFETY: both ends are open and unused.
        unsafe {
            libc::close(failing);
            libc::close(writer);
        }
    }
}

impl Source for Terminal {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
        event::poll(timeout).map_err(lost_or)
    }

    fn read(&mut self) -> io::Result<Event> {
        event::read().map_err(lost_or)
    }

    fn ended(&mut self) -> Option<InputEnded> {
        if super::fatal_signal::received().is_some() {
            Some(InputEnded::FatalSignal)
        } else if HUNG_UP.load(Ordering::Acquire) {
            Some(InputEnded::TerminalLost)
        } else {
            None
        }
    }
}

struct ObservedRaw {
    event: Event,
    started: Instant,
}
impl ObservedRaw {
    fn read(source: &mut impl Source) -> io::Result<Self> {
        let event = source.read()?;
        let started = Instant::now();
        Ok(Self { event, started })
    }
}

/// Events read ahead of the caller and not part of an Alt key, in order.
#[derive(Default)]
pub(super) struct Decoder {
    pending: VecDeque<ObservedRaw>,
    terminal_region: Option<(usize, usize)>,
}

static DECODER: Mutex<Decoder> = Mutex::new(Decoder {
    pending: VecDeque::new(),
    terminal_region: None,
});

/// Reserve bounded Alt-sequence lookahead before input handling starts.
pub(super) fn prepare() {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pending
        .reserve(4);
}

/// Whether an event is ready within `timeout`, like `crossterm::event::poll`.
pub(super) fn poll(timeout: Duration) -> io::Result<bool> {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .poll(&mut Terminal, timeout)
}

/// The next decoded event with its original application-observed ingress.
pub(super) fn read_observed() -> io::Result<InputEvent> {
    let mut decoder = DECODER.lock().unwrap_or_else(PoisonError::into_inner);
    let observed = decoder.read_observed(&mut Terminal)?;
    Ok(local_observed(observed, decoder.terminal_region))
}

fn local_observed(mut observed: InputEvent, region: Option<(usize, usize)>) -> InputEvent {
    observed.event = local_event(observed.event, region);
    observed
}

/// Publish only the region of a successfully presented terminal image. Pending
/// events stay in terminal coordinates until they leave the one input decoder.
pub(super) fn accept_terminal_region(origin: usize, height: usize) {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .terminal_region = Some((origin, height));
}

pub(super) fn invalidate_terminal_region() {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .terminal_region = None;
}

fn local_event(event: Event, region: Option<(usize, usize)>) -> Event {
    let Event::Mouse(mut mouse) = event else {
        return event;
    };
    if let Some((origin, height)) = region {
        if let Some(row) = (mouse.row as usize)
            .checked_sub(origin)
            .filter(|row| *row < height)
        {
            mouse.row = row as u16;
            return Event::Mouse(mouse);
        }
    }
    Event::Key(KeyEvent::new_with_kind(
        KeyCode::Null,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ))
}

fn press(event: &Event) -> Option<KeyEvent> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(*key),
        _ => None,
    }
}

/// The arrow or edge key an `ESC ESC [ X` or `ESC ESC O X` spells.
fn arrow(letter: KeyEvent) -> Option<KeyCode> {
    let KeyCode::Char(letter) = letter.code else {
        return None;
    };
    Some(match letter {
        'A' => KeyCode::Up,
        'B' => KeyCode::Down,
        'C' => KeyCode::Right,
        'D' => KeyCode::Left,
        'H' => KeyCode::Home,
        'F' => KeyCode::End,
        _ => return None,
    })
}

impl Decoder {
    pub(super) fn poll(&mut self, source: &mut impl Source, timeout: Duration) -> io::Result<bool> {
        if !self.pending.is_empty() {
            return Ok(true);
        }
        // A hangup or a fatal signal during the wait wakes it (see
        // `watch_for_hangup` and `fatal_signal`), so it checks once on each
        // side of the wait and never wakes on a timer.
        if let Some(ended) = source.ended() {
            return Err(ended.into());
        }
        let ready = source.poll(timeout)?;
        match source.ended() {
            Some(ended) => Err(ended.into()),
            None => Ok(ready),
        }
    }

    #[cfg(test)]
    pub(super) fn read(&mut self, source: &mut impl Source) -> io::Result<Event> {
        self.read_observed(source).map(|observed| observed.event)
    }

    pub(super) fn read_observed(&mut self, source: &mut impl Source) -> io::Result<InputEvent> {
        let first = match self.pending.pop_front() {
            Some(event) => event,
            None => {
                if let Some(ended) = source.ended() {
                    return Err(ended.into());
                }
                let observed = ObservedRaw::read(source)?;
                if let Some(ended) = source.ended() {
                    return Err(ended.into());
                }
                observed
            }
        };
        let mut escape_wait = None;
        let decoded = match press(&first.event) {
            Some(key) if key.code == KeyCode::Esc && key.modifiers.is_empty() => {
                let decoded = self.fold_alt(first, source)?;
                // Still a lone Esc: the window, or the next unrelated event,
                // decided it, and the time until now is the decoder's wait.
                if press(&decoded.event).is_some_and(|key| key.code == KeyCode::Esc) {
                    escape_wait = Some(Instant::now());
                }
                decoded
            }
            _ => first,
        };
        let kind = match &decoded.event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.code != KeyCode::Null => {
                Some(Kind::Key)
            }
            Event::Key(_) => None,
            Event::FocusGained | Event::FocusLost => Some(Kind::Focus),
            Event::Mouse(mouse) => Some(match mouse.kind {
                event::MouseEventKind::ScrollUp
                | event::MouseEventKind::ScrollDown
                | event::MouseEventKind::ScrollLeft
                | event::MouseEventKind::ScrollRight => Kind::Wheel,
                _ => Kind::Mouse,
            }),
            Event::Resize(..) => Some(Kind::Resize),
            Event::Paste(_) => Some(Kind::Paste),
        };
        Ok(match (kind, escape_wait) {
            (Some(kind), Some(until)) => {
                InputEvent::observed(decoded.event, kind, decoded.started).after_escape_wait(until)
            }
            (Some(kind), None) => InputEvent::observed(decoded.event, kind, decoded.started),
            (None, _) => InputEvent::synthetic(decoded.event),
        })
    }

    /// Alt folding yields one logical interaction, retaining its earliest
    /// observed constituent; unread lookahead retains its own ingress time.
    fn fold_alt(&mut self, esc: ObservedRaw, source: &mut impl Source) -> io::Result<ObservedRaw> {
        let Some(second) = self.next_within_window(source)? else {
            return Ok(esc);
        };
        let Some(key) = press(&second.event) else {
            self.pending.push_front(second);
            return Ok(esc);
        };
        if key.code == KeyCode::Esc || key.modifiers.contains(KeyModifiers::ALT) {
            self.pending.push_front(second);
            return Ok(esc);
        }
        if matches!(key.code, KeyCode::Char('[' | 'O')) && key.modifiers.is_empty() {
            let Some(third) = self.next_within_window(source)? else {
                self.pending.push_front(second);
                return Ok(esc);
            };
            if let Some(code) = press(&third.event).and_then(arrow) {
                return Ok(ObservedRaw {
                    event: Event::Key(KeyEvent::new_with_kind(
                        code,
                        KeyModifiers::ALT,
                        KeyEventKind::Press,
                    )),
                    started: esc.started.min(second.started).min(third.started),
                });
            }
            self.pending.push_front(third);
            self.pending.push_front(second);
            return Ok(esc);
        }
        Ok(ObservedRaw {
            event: Event::Key(KeyEvent::new_with_kind(
                key.code,
                key.modifiers | KeyModifiers::ALT,
                key.kind,
            )),
            started: esc.started.min(second.started),
        })
    }

    fn next_within_window(&mut self, source: &mut impl Source) -> io::Result<Option<ObservedRaw>> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        if source.poll(ESC_WINDOW)? {
            return ObservedRaw::read(source).map(Some);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darwin_pipe_flags_and_empty_read() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let ends = darwin_hangup_pipe().unwrap();
        // SAFETY: the helper transfers two uniquely owned descriptors.
        let ends = ends.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        for end in &ends {
            // SAFETY: the owned descriptor is open; these commands inspect flags.
            unsafe {
                assert_ne!(
                    libc::fcntl(end.as_raw_fd(), libc::F_GETFD) & libc::FD_CLOEXEC,
                    0
                );
                assert_ne!(
                    libc::fcntl(end.as_raw_fd(), libc::F_GETFL) & libc::O_NONBLOCK,
                    0
                );
            }
        }
        let mut byte = 0u8;
        // SAFETY: the read end is open and `byte` is writable for one byte.
        assert_eq!(
            unsafe { libc::read(ends[0].as_raw_fd(), (&mut byte as *mut u8).cast(), 1) },
            -1
        );
        assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
    }

    /// Events that are all ready at once, as one terminal read delivers them.
    struct Script(VecDeque<Event>);

    impl Source for Script {
        fn poll(&mut self, _: Duration) -> io::Result<bool> {
            Ok(!self.0.is_empty())
        }

        fn read(&mut self) -> io::Result<Event> {
            Ok(self.0.pop_front().expect("read with nothing ready"))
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
        fn poll(&mut self, _: Duration) -> io::Result<bool> {
            self.waits += 1;
            self.lost = true;
            Ok(true)
        }

        fn read(&mut self) -> io::Result<Event> {
            self.waits += 1;
            self.lost = true;
            Ok(Event::Resize(80, 24))
        }

        fn ended(&mut self) -> Option<InputEnded> {
            if self.lost {
                self.ended.take()
            } else {
                None
            }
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
        assert!(Decoder::default()
            .poll(&mut source, Duration::ZERO)
            .is_err());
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

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn esc() -> Event {
        key(KeyCode::Esc, KeyModifiers::NONE)
    }

    fn ch(c: char) -> Event {
        key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// Everything the decoder yields for `input`.
    fn decode(input: Vec<Event>) -> Vec<Event> {
        let mut source = Script(input.into());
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
        let mut source = Script(vec![esc(), ch('x'), ch('y')].into());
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
        });
        decoder.pending.push_back(ObservedRaw {
            event: ch('['),
            started: second,
        });
        decoder.pending.push_back(ObservedRaw {
            event: ch('C'),
            started: third,
        });
        let alt = decoder.read_observed(&mut Script(VecDeque::new())).unwrap();
        assert_eq!(alt.event, key(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(alt.stamp.unwrap().started, first);

        decoder.pending.push_back(ObservedRaw {
            event: esc(),
            started: first,
        });
        decoder.pending.push_back(ObservedRaw {
            event: ch('['),
            started: second,
        });
        decoder.pending.push_back(ObservedRaw {
            event: ch('z'),
            started: third,
        });
        let mut empty = Script(VecDeque::new());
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
        let mut source = Script(vec![esc(), ch('[')].into());
        assert_eq!(decoder.read_observed(&mut source).unwrap().event, esc());
        let retained = decoder.pending.front().unwrap().started;
        let read_later = decoder.read_observed(&mut Script(VecDeque::new())).unwrap();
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
        let mut source = Script(observed.into());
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
        let mut source = Script(ignored.into());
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
            .read_observed(&mut Script(vec![mouse].into()))
            .unwrap();
        let started = observed.stamp.as_ref().unwrap().started;
        let id = observed.stamp.as_ref().unwrap().id;
        let mapped = local_observed(observed, Some((10, 5)));
        assert!(matches!(
            mapped.event,
            Event::Key(KeyEvent {
                code: KeyCode::Null,
                ..
            })
        ));
        let stamp = mapped.stamp.unwrap();
        assert_eq!(stamp.kind, Kind::Mouse);
        assert_eq!(stamp.id, id);
        assert_eq!(stamp.started, started);
    }

    #[test]
    fn ordinary_observed_input_adds_no_allocations() {
        struct Repeated;
        impl Source for Repeated {
            fn poll(&mut self, _: Duration) -> io::Result<bool> {
                Ok(true)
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
    fn a_lone_esc_stays_esc() {
        assert_eq!(decode(vec![esc()]), vec![esc()]);
    }

    #[test]
    fn only_a_lone_esc_reports_its_decoder_wait() {
        let observed = |input: Vec<Event>| {
            let mut source = Script(input.into());
            let before = Instant::now();
            let event = Decoder::default().read_observed(&mut source).unwrap();
            (event.escape_wait, before)
        };
        let (wait, before) = observed(vec![esc()]);
        assert!(wait.is_some_and(|until| until >= before));
        assert_eq!(observed(vec![esc(), ch('x')]).0, None);
        assert_eq!(observed(vec![ch('x')]).0, None);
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
    fn a_key_after_a_folded_alt_key_is_left_alone() {
        assert_eq!(
            decode(vec![esc(), ch('x'), ch('y')]),
            vec![key(KeyCode::Char('x'), KeyModifiers::ALT), ch('y')]
        );
    }

    #[test]
    fn poll_sees_events_read_ahead() {
        let mut source = Script(vec![esc(), ch('[')].into());
        let mut decoder = Decoder::default();
        assert_eq!(decoder.read(&mut source).unwrap(), esc());
        assert!(decoder
            .poll(&mut Script(VecDeque::new()), Duration::ZERO)
            .unwrap());
        assert_eq!(decoder.read(&mut Script(VecDeque::new())).unwrap(), ch('['));
    }
}

#[cfg(test)]
mod terminal_region_tests {
    use super::*;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    #[test]
    fn mouse_input_uses_only_the_presented_terminal_region() {
        let at = |row| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 7,
                row,
                modifiers: KeyModifiers::CONTROL,
            })
        };
        for row in [10, 12] {
            let Event::Mouse(mouse) = local_event(at(row), Some((10, 3))) else {
                panic!("inside contents")
            };
            assert_eq!(mouse.row, row - 10);
            assert_eq!(mouse.column, 7);
            assert_eq!(mouse.modifiers, KeyModifiers::CONTROL);
        }
        for (event, region) in [
            (at(9), Some((10, 3))),
            (at(13), Some((10, 3))),
            (at(10), None),
        ] {
            let Event::Key(key) = local_event(event, region) else {
                panic!("outside contents")
            };
            assert_eq!(key.kind, KeyEventKind::Release);
            assert_eq!(key.code, KeyCode::Null);
        }
        let key = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(local_event(key.clone(), None), key);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(local_event(at(10), Some((10, 3))));
            }
        });
        assert_eq!(allocations, 0);
    }
}
