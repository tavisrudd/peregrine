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

/// The longest one wait on the terminal lasts before the decoder looks at
/// [`Source::ended`] again. crossterm's own wait spins at full speed on a
/// terminal that hung up (it reads zero bytes and waits again), so this is
/// also the most CPU one orphaned wait can burn before the viewer quits.
pub(super) const WAIT_SLICE: Duration = Duration::from_millis(50);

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
pub(super) fn watch_for_hangup() {
    // SAFETY: `isatty` only inspects a file descriptor.
    if unsafe { libc::isatty(0) } != 1 {
        return;
    }
    // An empty pipe whose write end stays open (and so is never read as
    // end of file). Made now, not in the watcher.
    let mut ends = [-1; 2];
    // SAFETY: `ends` has room for the two descriptors `pipe2` writes.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return;
    }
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
            super::wake::request();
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

/// Events read ahead of the caller and not part of an Alt key, in order.
#[derive(Default)]
pub(super) struct Decoder {
    pending: VecDeque<Event>,
}

static DECODER: Mutex<Decoder> = Mutex::new(Decoder {
    pending: VecDeque::new(),
});

/// Whether an event is ready within `timeout`, like `crossterm::event::poll`.
pub(super) fn poll(timeout: Duration) -> io::Result<bool> {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .poll(&mut Terminal, timeout)
}

/// The next event, like `crossterm::event::read`.
pub(super) fn read() -> io::Result<Event> {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .read(&mut Terminal)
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
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ended) = source.ended() {
                return Err(ended.into());
            }
            let slice = deadline
                .saturating_duration_since(Instant::now())
                .min(WAIT_SLICE);
            if source.poll(slice)? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
        }
    }

    pub(super) fn read(&mut self, source: &mut impl Source) -> io::Result<Event> {
        let first = match self.pending.pop_front() {
            Some(event) => event,
            None => {
                // Never block in the source's own read: it cannot notice a
                // lost terminal or a signal while it waits.
                while !self.poll(source, WAIT_SLICE)? {}
                source.read()?
            }
        };
        match press(&first) {
            Some(key) if key.code == KeyCode::Esc && key.modifiers.is_empty() => {
                self.fold_alt(first, source)
            }
            _ => Ok(first),
        }
    }

    /// `esc` was just read: fold what follows it into Alt, or give it back
    /// unchanged and keep what was read for the next reads.
    fn fold_alt(&mut self, esc: Event, source: &mut impl Source) -> io::Result<Event> {
        let Some(second) = self.next_within_window(source)? else {
            return Ok(esc);
        };
        let Some(key) = press(&second) else {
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
            if let Some(code) = press(&third).and_then(arrow) {
                return Ok(Event::Key(KeyEvent::new_with_kind(
                    code,
                    KeyModifiers::ALT,
                    KeyEventKind::Press,
                )));
            }
            self.pending.push_front(third);
            self.pending.push_front(second);
            return Ok(esc);
        }
        Ok(Event::Key(KeyEvent::new_with_kind(
            key.code,
            key.modifiers | KeyModifiers::ALT,
            key.kind,
        )))
    }

    /// The next event if one is queued or arrives within [`ESC_WINDOW`].
    fn next_within_window(&mut self, source: &mut impl Source) -> io::Result<Option<Event>> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        if source.poll(ESC_WINDOW)? {
            return source.read().map(Some);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A terminal that hung up: crossterm's wait returns at once with no
    /// event, as it does on a pty whose other end closed.
    struct Hung {
        polls: usize,
        ended: Option<InputEnded>,
        fail_after: Option<usize>,
    }

    impl Source for Hung {
        fn poll(&mut self, _: Duration) -> io::Result<bool> {
            self.polls += 1;
            match self.fail_after {
                Some(n) if self.polls > n => Err(io::Error::from_raw_os_error(libc::EIO)),
                _ => Ok(false),
            }
        }

        fn read(&mut self) -> io::Result<Event> {
            Err(io::Error::from(io::ErrorKind::UnexpectedEof))
        }

        fn ended(&mut self) -> Option<InputEnded> {
            // Reports the loss once the wait has been tried a few times.
            if self.polls >= 3 {
                self.ended.take()
            } else {
                None
            }
        }
    }

    #[test]
    fn a_wait_on_a_lost_terminal_ends_instead_of_spinning() {
        let mut source = Hung {
            polls: 0,
            ended: Some(InputEnded::TerminalLost),
            fail_after: None,
        };
        let mut decoder = Decoder::default();
        // A day-long wait must still end on the loss.
        let error = decoder
            .poll(&mut source, Duration::from_secs(86_400))
            .unwrap_err();
        assert!(is_input_ended(&error));
        assert!(source.polls < 100, "spun {} times", source.polls);
    }

    #[test]
    fn a_blocking_read_on_a_lost_terminal_ends_instead_of_spinning() {
        let mut source = Hung {
            polls: 0,
            ended: Some(InputEnded::TerminalLost),
            fail_after: None,
        };
        let mut decoder = Decoder::default();
        let error = decoder.read(&mut source).unwrap_err();
        assert!(is_input_ended(&error));
        assert!(source.polls < 100, "spun {} times", source.polls);
    }

    #[test]
    fn a_fatal_signal_ends_a_busy_wait() {
        let mut source = Hung {
            polls: 0,
            ended: Some(InputEnded::FatalSignal),
            fail_after: None,
        };
        let mut decoder = Decoder::default();
        let error = decoder
            .poll(&mut source, Duration::from_secs(86_400))
            .unwrap_err();
        assert!(is_input_ended(&error));
        assert!(error.to_string().contains("signal"));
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

    #[test]
    fn a_short_wait_with_nothing_to_read_returns_false() {
        let mut source = Hung {
            polls: 0,
            ended: None,
            fail_after: None,
        };
        let mut decoder = Decoder::default();
        assert!(!decoder.poll(&mut source, Duration::ZERO).unwrap());
        assert!(!decoder.poll(&mut source, Duration::from_millis(5)).unwrap());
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
