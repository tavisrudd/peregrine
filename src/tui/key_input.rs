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
#[cfg(test)]
use std::collections::VecDeque;
use std::{
    fmt, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[path = "input_listener.rs"]
mod listener;

#[cfg(any(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
#[path = "input_ingress.rs"]
mod ingress;

// The shared facade is UI-thread-local. The session guard owns the
// service; no process-global interaction state is sent through a side channel.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
thread_local! {
    static LISTENER: std::cell::RefCell<Option<std::rc::Rc<listener::Listener>>> = const { std::cell::RefCell::new(None) };
}

pub(super) struct Session {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    listener: Option<std::rc::Rc<listener::Listener>>,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    source: Option<ingress::SourceGuard>,
}

impl Session {
    pub(super) fn start(
        enabled: bool,
        hint: Option<u32>,
        escape_window: Duration,
    ) -> io::Result<Self> {
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            let listener = enabled
                .then(|| listener::Listener::start(hint))
                .transpose()?
                .map(std::rc::Rc::new);
            LISTENER.with(|slot| {
                assert!(slot.borrow().is_none(), "one input owner per UI thread");
                *slot.borrow_mut() = listener.clone();
            });
            let source = listener.as_ref().map(|listener| {
                ingress::install(
                    Box::new(listener::Input(std::rc::Rc::clone(listener))),
                    escape_window,
                )
            });
            Ok(Self { listener, source })
        }
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        {
            let _ = (enabled, hint, escape_window);
            Ok(Self {})
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        if self.listener.is_some() {
            self.source.take();
            LISTENER.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }
}

/// Persistent shell/editor ownership is independent of accepted mouse geometry.
pub(super) fn terminal_active(active: bool) {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    LISTENER.with(|slot| {
        if let Some(listener) = slot.borrow().as_ref() {
            listener.active(active);
        }
    });
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    let _ = active;
}

/// How long a lone Esc waits for the rest of an Alt key. Shorter than a
/// frame, so Esc still feels instant, and longer than the gap between the
/// packets of one key.
pub(super) const ESC_WINDOW: Duration = ov_input::DEFAULT_ESCAPE_WINDOW;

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
    fn poll(&mut self, timeout: Duration) -> io::Result<PollResult>;
    fn read(&mut self) -> io::Result<Event>;
    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        let event = self.read()?;
        let now = Instant::now();
        Ok((event, now, now))
    }
    /// Whether input can no longer arrive: checked before every wait.
    fn ended(&mut self) -> Option<InputEnded> {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PollResult {
    Ready,
    Timeout,
    Worker,
}

enum Lookahead {
    Event(ObservedRaw),
    Expired,
    Worker,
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
    fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
        if event::poll(timeout).map_err(lost_or)? {
            Ok(PollResult::Ready)
        } else if worker_ready() {
            Ok(PollResult::Worker)
        } else {
            Ok(PollResult::Timeout)
        }
    }

    fn read(&mut self) -> io::Result<Event> {
        event::read().map_err(lost_or)
    }

    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        let stamped = event::read_timed().map_err(lost_or)?;
        let event::InternalEvent::Event(event) = stamped.event else {
            unreachable!("public event filter")
        };
        Ok((event, stamped.first_byte_at, stamped.ready_at))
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
    ready_at: Instant,
}
impl ObservedRaw {
    fn read(source: &mut impl Source) -> io::Result<Self> {
        let (event, started, ready_at) = source.read_stamped()?;
        Ok(Self {
            event,
            started,
            ready_at,
        })
    }
}

/// Alt folding retains at most two unrelated events; capacity is explicit.
struct Pending {
    events: [Option<ObservedRaw>; 4],
    len: usize,
}
impl Pending {
    const fn new() -> Self {
        Self {
            events: [const { None }; 4],
            len: 0,
        }
    }
    fn reserve(&mut self, capacity: usize) {
        assert!(capacity <= 4);
    }
    fn is_empty(&self) -> bool {
        self.len == 0
    }
    fn pop_front(&mut self) -> Option<ObservedRaw> {
        if self.len == 0 {
            return None;
        }
        let first = self.events[0].take();
        for index in 1..self.len {
            self.events[index - 1] = self.events[index].take();
        }
        self.len -= 1;
        first
    }
    fn push_front(&mut self, event: ObservedRaw) {
        assert!(self.len < 4);
        for index in (0..self.len).rev() {
            self.events[index + 1] = self.events[index].take();
        }
        self.events[0] = Some(event);
        self.len += 1;
    }
    #[cfg(test)]
    fn push_back(&mut self, event: ObservedRaw) {
        assert!(self.len < 4);
        self.events[self.len] = Some(event);
        self.len += 1;
    }
    #[cfg(test)]
    fn front(&self) -> Option<&ObservedRaw> {
        self.events[0].as_ref()
    }
}
impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

/// Events read ahead of the caller and not part of an Alt key, in order.
pub(super) struct Decoder {
    pending: Pending,
    terminal_region: Option<(usize, usize)>,
    escape_window: Duration,
    deferred_escape_until: Option<Instant>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            pending: Pending::default(),
            terminal_region: None,
            escape_window: ESC_WINDOW,
            deferred_escape_until: None,
        }
    }
}

// Off retains the existing direct reader's lock and kernel wait. The raw
// listener decoder is UI-only and never acquires that lock on its input path.
static DIRECT_DECODER: Mutex<Decoder> = Mutex::new(Decoder {
    pending: Pending::new(),
    terminal_region: None,
    escape_window: ESC_WINDOW,
    deferred_escape_until: None,
});
thread_local! {
    static STREAM_DECODER: std::cell::RefCell<Decoder> = const { std::cell::RefCell::new(Decoder { pending: Pending::new(), terminal_region: None, escape_window: ESC_WINDOW, deferred_escape_until: None }) };
}
fn with_decoder<T>(work: impl FnOnce(&mut Decoder) -> T) -> T {
    if listener_enabled() {
        STREAM_DECODER.with(|decoder| work(&mut decoder.borrow_mut()))
    } else {
        work(
            &mut DIRECT_DECODER
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

/// Reserve bounded Alt-sequence lookahead before input handling starts.
pub(super) fn prepare(escape_window: Duration) {
    if !listener_enabled() {
        event::prepare_reader(escape_window);
    }
    with_decoder(|decoder| {
        decoder.pending.reserve(4);
        decoder.escape_window = escape_window;
    });
}

/// Probes distinguish worker readiness from terminal events and timeouts.
/// Worker readiness is sticky until the UI begins collecting results.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Readiness {
    Terminal,
    Worker,
    Timeout,
}

fn listener_enabled() -> bool {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| slot.borrow().is_some())
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        false
    }
}

/// Startup-only description of the actual input wait capability.
pub(super) fn startup_wait_message() -> &'static str {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| match slot.borrow().as_ref() {
            Some(listener) if listener.hardware_wait_available() => {
                "Input wait: unpinned MWAITX; 3 s active window, 250 us maximum slices"
            }
            Some(_) => {
                "Input wait: listener with kernel fallback; hardware unavailable or hint disabled"
            }
            None => "Input wait: direct terminal/kernel; active wait off",
        })
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        "Input wait: direct terminal/kernel"
    }
}

pub(super) fn pending_worker_bits() -> u64 {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(0, |listener| listener.pending_bits())
        })
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        0
    }
}

pub(super) fn begin_collection() -> u64 {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(0, |listener| listener.begin_collection())
        })
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        0
    }
}

pub(super) fn collection_pending() -> bool {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|listener| listener.collection_pending())
        })
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        false
    }
}

pub(super) fn collection_complete() {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    LISTENER.with(|slot| {
        if let Some(listener) = slot.borrow().as_ref() {
            listener.collection_complete();
        }
    });
}

fn worker_ready() -> bool {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|listener| listener.worker_ready())
        })
    }
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    {
        false
    }
}

/// Identified listener transport never reaches UI. The direct reader retains
/// its original SIGWINCH envelope admission and resize-burst acknowledgement.
pub(super) fn is_wake(input: &Event, width: usize, height: usize) -> bool {
    !listener_enabled() && crate::wake::is_wake(input, width, height)
}
pub(super) fn finish_resize_burst() {
    if !listener_enabled() {
        crate::wake::clear();
    }
}

/// Whether an event is ready within `timeout`, like `crossterm::event::poll`.
pub(super) fn poll(timeout: Duration) -> io::Result<bool> {
    readiness(timeout).map(|ready| ready == Readiness::Terminal)
}

pub(super) fn readiness(timeout: Duration) -> io::Result<Readiness> {
    let ready = with_decoder(|decoder| decoder.poll_result(&mut Terminal, timeout))?;
    Ok(match ready {
        PollResult::Ready => Readiness::Terminal,
        PollResult::Worker => Readiness::Worker,
        PollResult::Timeout => Readiness::Timeout,
    })
}

/// The UI owns this decoder in both modes, including cursor query retention.
pub(super) fn read_observed() -> io::Result<InputEvent> {
    with_decoder(|decoder| {
        decoder
            .read_observed(&mut Terminal)
            .map(|observed| local_observed(observed, decoder.terminal_region))
    })
}

pub(super) fn read_interruptible() -> io::Result<Option<InputEvent>> {
    if listener_enabled() && readiness(Duration::from_secs(86_400))? != Readiness::Terminal {
        return Ok(None);
    }
    read_observed().map(Some)
}

fn local_observed(mut observed: InputEvent, region: Option<(usize, usize)>) -> InputEvent {
    observed.event = local_event(observed.event, region);
    observed
}

/// Publish only the region of a successfully presented terminal image. Pending
/// events stay in terminal coordinates until they leave the one input decoder.
pub(super) fn accept_terminal_region(origin: usize, height: usize) {
    with_decoder(|decoder| decoder.terminal_region = Some((origin, height)));
}

pub(super) fn invalidate_terminal_region() {
    with_decoder(|decoder| decoder.terminal_region = None);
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
    #[cfg(test)]
    pub(super) fn poll(&mut self, source: &mut impl Source, timeout: Duration) -> io::Result<bool> {
        self.poll_result(source, timeout)
            .map(|ready| ready == PollResult::Ready)
    }

    fn poll_result(
        &mut self,
        source: &mut impl Source,
        timeout: Duration,
    ) -> io::Result<PollResult> {
        if !self.pending.is_empty() {
            let Some(deadline) = self.deferred_escape_until else {
                return Ok(PollResult::Ready);
            };
            let now = Instant::now();
            if now >= deadline {
                self.deferred_escape_until = None;
                return Ok(PollResult::Ready);
            }
            let wait = timeout.min(deadline.saturating_duration_since(now));
            let reached_deadline = wait == deadline.saturating_duration_since(now);
            if let Some(ended) = source.ended() {
                return Err(ended.into());
            }
            let ready = source.poll(wait)?;
            return match source.ended() {
                Some(ended) => Err(ended.into()),
                None => Ok(match ready {
                    PollResult::Ready => PollResult::Ready,
                    PollResult::Timeout if reached_deadline || Instant::now() >= deadline => {
                        self.deferred_escape_until = None;
                        PollResult::Ready
                    }
                    PollResult::Worker if Instant::now() >= deadline => {
                        self.deferred_escape_until = None;
                        PollResult::Ready
                    }
                    PollResult::Timeout => PollResult::Timeout,
                    PollResult::Worker => PollResult::Worker,
                }),
            };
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
        self.deferred_escape_until = None;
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
                let Some(decoded) = self.fold_alt(first, source)? else {
                    // This call's contract has no wake-only result. A Null
                    // release is already inert throughout input dispatch;
                    // the Esc remains queued for the next turn.
                    return Ok(InputEvent::synthetic(Event::Key(KeyEvent::new_with_kind(
                        KeyCode::Null,
                        KeyModifiers::NONE,
                        KeyEventKind::Release,
                    ))));
                };
                // Still a lone Esc: the window, or the next unrelated event,
                // decided it, and the time until now is the decoder's wait.
                if press(&decoded.event).is_some_and(|key| key.code == KeyCode::Esc) {
                    escape_wait = Some(decoded.ready_at);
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
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        if matches!(
            kind,
            Some(Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste)
        ) {
            LISTENER.with(|slot| {
                if let Some(listener) = slot.borrow().as_ref() {
                    listener.activity(decoded.ready_at);
                }
            });
        }
        let mut input = match (kind, escape_wait) {
            (Some(kind), Some(until)) => {
                InputEvent::observed(decoded.event, kind, decoded.started).after_escape_wait(until)
            }
            (Some(kind), None) => InputEvent::observed(decoded.event, kind, decoded.started),
            (None, _) => InputEvent::synthetic(decoded.event),
        };
        if let Some(stamp) = input.stamp.as_ref() {
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            let wait = LISTENER.with(|slot| {
                slot.borrow().as_ref().map_or_else(
                    || crate::event_trace::InputWait {
                        path: crate::event_trace::InputWaitPath::Direct,
                        placement: "kernel fallback/direct",
                        ..Default::default()
                    },
                    |listener| listener.take_waits(Some(stamp.started)),
                )
            });
            #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
            let wait = crate::event_trace::InputWait {
                path: crate::event_trace::InputWaitPath::Direct,
                ..Default::default()
            };
            let mut wait = wait;
            wait.event = stamp.id;
            input.wait = Some(wait);
        }
        Ok(input)
    }

    /// Alt folding yields one logical interaction, retaining its earliest
    /// observed constituent; unread lookahead retains its own ingress time.
    fn fold_alt(
        &mut self,
        mut esc: ObservedRaw,
        source: &mut impl Source,
    ) -> io::Result<Option<ObservedRaw>> {
        let deadline = esc.started + self.escape_window;
        let second = match self.next_within_window(source, deadline)? {
            Lookahead::Event(second) => second,
            Lookahead::Expired => {
                esc.ready_at = Instant::now();
                return Ok(Some(esc));
            }
            Lookahead::Worker => {
                if Instant::now() >= deadline {
                    esc.ready_at = Instant::now();
                    return Ok(Some(esc));
                }
                self.pending.push_front(esc);
                self.deferred_escape_until = Some(deadline);
                return Ok(None);
            }
        };
        let Some(key) = press(&second.event) else {
            esc.ready_at = second.ready_at;
            self.pending.push_front(second);
            return Ok(Some(esc));
        };
        if key.code == KeyCode::Esc || key.modifiers.contains(KeyModifiers::ALT) {
            esc.ready_at = second.ready_at;
            self.pending.push_front(second);
            return Ok(Some(esc));
        }
        if matches!(key.code, KeyCode::Char('[' | 'O')) && key.modifiers.is_empty() {
            let arrow_deadline = second.ready_at + self.escape_window;
            let third = match self.next_within_window(source, arrow_deadline)? {
                Lookahead::Event(third) => third,
                Lookahead::Expired => {
                    esc.ready_at = Instant::now();
                    self.pending.push_front(second);
                    return Ok(Some(esc));
                }
                Lookahead::Worker => {
                    if Instant::now() >= arrow_deadline {
                        esc.ready_at = Instant::now();
                        self.pending.push_front(second);
                        return Ok(Some(esc));
                    }
                    self.pending.push_front(second);
                    self.pending.push_front(esc);
                    self.deferred_escape_until = Some(arrow_deadline);
                    return Ok(None);
                }
            };
            if let Some(code) = press(&third.event).and_then(arrow) {
                return Ok(Some(ObservedRaw {
                    event: Event::Key(KeyEvent::new_with_kind(
                        code,
                        KeyModifiers::ALT,
                        KeyEventKind::Press,
                    )),
                    started: esc.started.min(second.started).min(third.started),
                    ready_at: third.ready_at,
                }));
            }
            esc.ready_at = third.ready_at;
            self.pending.push_front(third);
            self.pending.push_front(second);
            return Ok(Some(esc));
        }
        Ok(Some(ObservedRaw {
            event: Event::Key(KeyEvent::new_with_kind(
                key.code,
                key.modifiers | KeyModifiers::ALT,
                key.kind,
            )),
            started: esc.started.min(second.started),
            ready_at: second.ready_at,
        }))
    }

    fn next_within_window(
        &mut self,
        source: &mut impl Source,
        deadline: Instant,
    ) -> io::Result<Lookahead> {
        let event = if let Some(event) = self.pending.pop_front() {
            event
        } else {
            match source.poll(Self::timeout_until(deadline, Instant::now()))? {
                PollResult::Ready => ObservedRaw::read(source)?,
                PollResult::Timeout => return Ok(Lookahead::Expired),
                PollResult::Worker => return Ok(Lookahead::Worker),
            }
        };
        if event.ready_at > deadline {
            self.pending.push_front(event);
            return Ok(Lookahead::Expired);
        }
        Ok(Lookahead::Event(event))
    }

    fn timeout_until(deadline: Instant, now: Instant) -> Duration {
        deadline.saturating_duration_since(now)
    }
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
pub(super) fn assert_rearmed_wait_for_test() {
    listener::assert_rearmed_wait_for_test();
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn streaming_input_is_lazy_and_allocation_free_for_a_full_read() {
        use ingress::{self, Chunk, RawSource};
        struct Bytes {
            at: Instant,
            sent: bool,
        }
        impl RawSource for Bytes {
            fn read(
                &mut self,
                bytes: &mut [u8; 1024],
                _: Option<Duration>,
                _: bool,
            ) -> io::Result<Option<Chunk>> {
                if self.sent {
                    return Ok(None);
                }
                self.sent = true;
                bytes.fill(b'x');
                Ok(Some(Chunk::Data {
                    len: bytes.len(),
                    at: self.at,
                    more: true,
                }))
            }
        }
        let at = Instant::now() - Duration::from_millis(20);
        let _reader = ingress::install(Box::new(Bytes { at, sent: false }), ESC_WINDOW);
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
        use ingress::{self, Chunk, RawSource};
        struct Chunks(VecDeque<(&'static [u8], Instant, bool)>);
        impl RawSource for Chunks {
            fn read(
                &mut self,
                out: &mut [u8; 1024],
                _: Option<Duration>,
                _: bool,
            ) -> io::Result<Option<Chunk>> {
                Ok(self.0.pop_front().map(|(bytes, at, more)| {
                    out[..bytes.len()].copy_from_slice(bytes);
                    Chunk::Data {
                        len: bytes.len(),
                        at,
                        more,
                    }
                }))
            }
        }
        let at = Instant::now() - Duration::from_secs(1);
        let window = Duration::from_millis(13);
        for (chunks, key, ready_at) in [
            (
                vec![
                    (b"\x1b".as_slice(), at, true),
                    (b"[A", at + Duration::from_millis(5), false),
                ],
                KeyCode::Up,
                at + Duration::from_millis(5),
            ),
            (
                vec![
                    (b"\x1b[".as_slice(), at, true),
                    (b"A", at + Duration::from_millis(15), false),
                ],
                KeyCode::Up,
                at + Duration::from_millis(15),
            ),
            (
                vec![(b"\x1b".as_slice(), at, true)],
                KeyCode::Esc,
                at + window,
            ),
        ] {
            let _reader = ingress::install(Box::new(Chunks(chunks.into())), window);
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
            assert!(matches!(
                mouse.unwrap().event,
                InternalEvent::Event(Event::Mouse(_))
            ));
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
        assert!(parser
            .advance(&[0xc3], at + Duration::from_millis(5), false)
            .1
            .is_none());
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
        let mut empty = Script(VecDeque::new());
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
        let mut empty = Script(VecDeque::new());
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
        (decoder, Script(VecDeque::new()))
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
            let (mut decoder, mut empty) =
                timed_alt_fixture(Duration::from_millis(17), delay, false);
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
            let started = Instant::now() - (escape_window - key_delay / 2);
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
            assert!(matches!(
                deferred.event,
                Event::Key(KeyEvent {
                    code: KeyCode::Null,
                    kind: KeyEventKind::Release,
                    ..
                })
            ));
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
            assert!(escaped
                .escape_wait
                .is_some_and(|until| until >= started && until <= Instant::now()));
            assert!(expired_decoder.pending.is_empty());
            assert!(!expired_decoder
                .poll(&mut expired_source, Duration::from_secs(1))
                .unwrap());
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
            let input = decoder.read_observed(&mut Script(VecDeque::new())).unwrap();
            assert_eq!(input.event, esc());
            assert!(input
                .escape_wait
                .is_some_and(|until| until <= Instant::now()));
        }
    }

    #[test]
    fn configured_window_sets_both_escape_prefixed_arrow_deadlines() {
        for (delay, expected) in [
            (Duration::from_millis(17), KeyCode::Right),
            (Duration::from_millis(18), KeyCode::Esc),
        ] {
            let (mut decoder, mut empty) =
                timed_alt_fixture(Duration::from_millis(17), delay, true);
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
        assert!(parser
            .finalize_bare_esc(at + ESC_WINDOW - Duration::from_nanos(1))
            .is_none());
        let event = parser.finalize_bare_esc(at + ESC_WINDOW).unwrap();
        assert_eq!((event.first_byte_at, event.ready_at), (at, at + ESC_WINDOW));
        for bytes in [b"\x1b[".as_slice(), b"\x1bO", &[0xc3], b"\x1b[200~paste"] {
            let mut parser = Parser::default();
            assert!(parser.advance(bytes, at, true).1.is_none());
            assert!(parser
                .finalize_bare_esc(at + Duration::from_secs(60))
                .is_none());
        }
    }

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
        fn poll(&mut self, _: Duration) -> io::Result<PollResult> {
            Ok(if self.0.is_empty() {
                PollResult::Timeout
            } else {
                PollResult::Ready
            })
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
        let alt = decoder.read_observed(&mut Script(VecDeque::new())).unwrap();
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
