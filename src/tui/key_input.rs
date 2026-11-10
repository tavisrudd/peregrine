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
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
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

/// Install the UI thread's listener, or none. The monitored wait's
/// availability (platform, MONITORX hardware, the `PERE_UI_ACTIVE_WAIT`
/// hint, a listener present) is decided here, once: only then does the
/// decoder get the listener's activity window to extend.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn install_listener(listener: Option<std::rc::Rc<listener::Listener>>) {
    let activity = listener
        .as_ref()
        .and_then(|listener| listener.activity_sink());
    LISTENER.with(|slot| {
        assert!(slot.borrow().is_none(), "one input owner per UI thread");
        *slot.borrow_mut() = listener;
    });
    STREAM_DECODER.with(|decoder| decoder.borrow_mut().activity = activity);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn remove_listener() {
    STREAM_DECODER.with(|decoder| decoder.borrow_mut().activity = None);
    LISTENER.with(|slot| {
        slot.borrow_mut().take();
    });
}

#[cfg(test)]
thread_local! {
    static SCRIPT_SOURCE: std::cell::RefCell<Option<ScriptSource>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
struct ScriptSource(Box<dyn Source>);

#[cfg(test)]
impl Source for ScriptSource {
    fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
        self.0.poll(timeout)
    }
    fn read(&mut self) -> io::Result<Event> {
        self.0.read()
    }
    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        self.0.read_stamped()
    }
    fn ended(&mut self) -> Option<InputEnded> {
        self.0.ended()
    }
}

/// The script shares the real listener's notification owner and decoder.
#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
pub(super) struct ScriptSession {
    _listener: std::rc::Rc<listener::Listener>,
    _writer: std::os::unix::net::UnixStream,
    decoder: Option<Decoder>,
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
impl ScriptSession {
    pub(super) fn start(source: impl Source + 'static) -> io::Result<Self> {
        let (listener, writer) = listener::Listener::headless()?;
        let listener = std::rc::Rc::new(listener);
        SCRIPT_SOURCE.with(|slot| {
            assert!(slot.borrow().is_none(), "one scripted source per UI thread");
            *slot.borrow_mut() = Some(ScriptSource(Box::new(source)));
        });
        let decoder = STREAM_DECODER.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
        install_listener(Some(std::rc::Rc::clone(&listener)));
        Ok(Self {
            _listener: listener,
            _writer: writer,
            decoder: Some(decoder),
        })
    }
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
impl Drop for ScriptSession {
    fn drop(&mut self) {
        SCRIPT_SOURCE.with(|slot| {
            slot.borrow_mut().take();
        });
        remove_listener();
        STREAM_DECODER.with(|slot| *slot.borrow_mut() = self.decoder.take().unwrap());
    }
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
pub(super) fn wait_scripted_wake(timeout: Duration) -> io::Result<bool> {
    LISTENER.with(|slot| {
        slot.borrow()
            .as_ref()
            .expect("script listener")
            .wait_scripted(timeout)
    })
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
            install_listener(listener.clone());
            let source = listener.as_ref().map(|listener| {
                let (source, progress) = ingress::install(
                    Box::new(listener::Input(std::rc::Rc::clone(listener))),
                    escape_window,
                    crate::frontend::active().is_some(),
                );
                *listener.ingress_progress.borrow_mut() = progress;
                source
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
            remove_listener();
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
pub(super) const ESC_WINDOW: Duration = pere_input::DEFAULT_ESCAPE_WINDOW;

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
    #[cfg(not(target_os = "wasi"))]
    {
        rustix::stdio::dup2_stdin(tty).map_err(Into::into)
    }
    #[cfg(target_os = "wasi")]
    {
        // SAFETY: both descriptors are open; `dup2` replaces standard input.
        if unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(tty), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn hangup_pipe() -> io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    let (reader, writer) = std::io::pipe()?;
    rustix::io::ioctl_fionbio(&reader, true)?;
    rustix::io::ioctl_fionbio(&writer, true)?;
    Ok((reader, writer))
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
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return;
    }
    // An empty pipe whose write end stays open (and so is never read as
    // end of file). Made now, not in the watcher.
    let (failing, writer) = match hangup_pipe() {
        Ok(ends) => ends,
        Err(_) => return,
    };
    let _ = std::thread::Builder::new()
        .name("pere-terminal-watch".into())
        .spawn(hangup_task(failing, writer));
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn hangup_task(
    failing: std::io::PipeReader,
    writer: std::io::PipeWriter,
) -> impl FnOnce() + Send + 'static {
    move || {
        use std::os::fd::AsFd;
        let stdin = std::io::stdin();
        let mut fd = [crate::platform::poll::Slot::new(Some(stdin.as_fd()), 0)];
        loop {
            match crate::platform::poll::poll(&mut fd, -1) {
                Ok(ready) if ready > 0 => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
        HUNG_UP.store(true, Ordering::Release);
        let _ = rustix::stdio::dup2_stdin(&failing);
        // Keep the replacement pipe from reaching EOF until process exit.
        std::mem::forget(writer);
        super::wake::signal_only();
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
    /// Where keyboard and mouse input extends the activity window. Present
    /// only when the monitored wait was found available at listener
    /// installation; without it the decoder does no arming work.
    activity: Option<Arc<ActivityWindow>>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            pending: Pending::default(),
            terminal_region: None,
            escape_window: ESC_WINDOW,
            deferred_escape_until: None,
            activity: None,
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
    activity: None,
});
thread_local! {
    static STREAM_DECODER: std::cell::RefCell<Decoder> = const { std::cell::RefCell::new(Decoder { pending: Pending::new(), terminal_region: None, escape_window: ESC_WINDOW, deferred_escape_until: None, activity: None }) };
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

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(super) fn barrier_epoch() -> Option<std::rc::Rc<str>> {
    LISTENER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|listener| listener.epoch.borrow().clone())
    })
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(super) fn barrier_stream_live() -> bool {
    LISTENER.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|listener| listener.live())
    })
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(super) fn barrier_fence(through: u64) -> Option<u64> {
    LISTENER.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|listener| listener.fence(through))
    })
}

/// How far the ingress reader has consumed published input bytes. Plain
/// data, so every platform names it; only native builds have a reader that
/// fills it, and the browser's `barrier_progress` answers `None`.
#[derive(Clone, Copy, Default)]
pub(in crate::tui) struct ReaderProgress {
    pub consumed: u64,
    pub boundary: bool,
    pub retained: bool,
}

pub(super) struct BarrierProgress {
    pub receipt: Option<u64>,
    pub published: u64,
    pub reader: ReaderProgress,
    pub decoder_empty: bool,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(super) fn barrier_progress(generation: u64) -> Option<BarrierProgress> {
    LISTENER.with(|slot| {
        let slot = slot.borrow();
        let listener = slot.as_ref()?;
        let reader = listener.ingress_progress.borrow().as_ref()?.get();
        Some(BarrierProgress {
            receipt: listener.fence_receipt(generation),
            published: listener.published_bytes(),
            reader,
            decoder_empty: with_decoder(|decoder| {
                decoder.pending.is_empty() && decoder.deferred_escape_until.is_none()
            }),
        })
    })
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(super) fn barrier_epoch() -> Option<std::rc::Rc<str>> {
    None
}
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(super) fn barrier_stream_live() -> bool {
    false
}
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(super) fn barrier_fence(_: u64) -> Option<u64> {
    None
}
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(super) fn barrier_progress(_: u64) -> Option<BarrierProgress> {
    None
}

/// Startup-only description of the actual input wait capability.
pub(super) fn startup_wait_message() -> &'static str {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    {
        LISTENER.with(|slot| match slot.borrow().as_ref() {
            Some(listener) => match listener.hardware_wait() {
                Some(hardware) => hardware.instructions().description(),
                None => {
                    "Input wait: listener with kernel fallback; hardware unavailable or hint disabled"
                }
            },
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
    #[cfg(test)]
    let scripted = SCRIPT_SOURCE.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|source| with_decoder(|decoder| decoder.poll_result(source, timeout)))
    });
    #[cfg(test)]
    let ready = match scripted {
        Some(result) => result?,
        None => with_decoder(|decoder| decoder.poll_result(&mut Terminal, timeout))?,
    };
    #[cfg(not(test))]
    let ready = with_decoder(|decoder| decoder.poll_result(&mut Terminal, timeout))?;
    Ok(match ready {
        PollResult::Ready => Readiness::Terminal,
        PollResult::Worker => Readiness::Worker,
        PollResult::Timeout => Readiness::Timeout,
    })
}

/// The UI owns this decoder in both modes, including cursor query retention.
pub(super) fn read_observed() -> io::Result<InputEvent> {
    #[cfg(test)]
    if let Some(result) = SCRIPT_SOURCE.with(|slot| {
        slot.borrow_mut().as_mut().map(|source| {
            with_decoder(|decoder| {
                decoder
                    .read_observed(source)
                    .map(|observed| local_observed(observed, decoder.terminal_region))
            })
        })
    }) {
        return result;
    }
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

/// Until when the UI thread may enter the monitored wait (ADR 0002): the
/// listener's activity window, which keyboard and mouse input extends. The
/// listener owns it and hands the decoder a handle only when the monitored
/// wait is available, a decision made once at installation. Plain data, so it
/// names no platform; an atomic only because the direct decoder is a static.
pub(super) struct ActivityWindow {
    base: Instant,
    /// Nanoseconds; the listener sets it again when the power answer lands.
    length: AtomicU64,
    /// Nanoseconds after `base` plus one; zero means never armed.
    until: AtomicU64,
}

impl ActivityWindow {
    /// Only the native listener creates and reads a window; the browser build
    /// has none, so its decoder's `activity` stays empty.
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    pub(super) fn new(base: Instant, length: Duration) -> Self {
        Self {
            base,
            length: AtomicU64::new(Self::nanos(length)),
            until: AtomicU64::new(0),
        }
    }

    fn nanos(length: Duration) -> u64 {
        length.as_nanos().min(u128::from(u64::MAX)) as u64
    }

    /// Change the length later inputs arm; an armed window keeps its end.
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    pub(super) fn set_length(&self, length: Duration) {
        self.length.store(Self::nanos(length), Ordering::Relaxed);
    }

    /// Extend the window to `length` after input that was ready at `ready_at`.
    /// Only the UI thread writes, so a relaxed load and store suffice.
    pub(super) fn extend(&self, ready_at: Instant) {
        let until =
            self.encode(ready_at + Duration::from_nanos(self.length.load(Ordering::Relaxed)));
        if until > self.until.load(Ordering::Relaxed) {
            self.until.store(until, Ordering::Relaxed);
        }
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    pub(super) fn until(&self) -> Option<Instant> {
        match self.until.load(Ordering::Relaxed) {
            0 => None,
            until => Some(self.base + Duration::from_nanos(until - 1)),
        }
    }

    /// Set the window's end directly, for tests that need it expired.
    #[cfg(test)]
    pub(super) fn set_until(&self, until: Instant) {
        self.until.store(self.encode(until), Ordering::Relaxed);
    }

    fn encode(&self, at: Instant) -> u64 {
        (at.saturating_duration_since(self.base)
            .as_nanos()
            .min(u128::from(u64::MAX - 1)) as u64)
            + 1
    }
}

/// Whether a decoded event of this kind arms or extends the listener's
/// activity window, the only way the UI thread enters the monitored wait
/// (ADR 0002). Only keyboard and mouse input does: key presses and repeats,
/// clicks, motion, drags and the wheel, plus bracketed paste, which a key
/// chord sends. Focus and resize reports, worker and controller socket wakes
/// and every other cause are served by the kernel wait. The match is
/// exhaustive so a new kind must choose. A pure classification: whether the
/// host has the monitored wait at all is decided once, when the listener is
/// installed, by whether the decoder holds an [`ActivityWindow`].
fn arms_monitored_wait(kind: Kind) -> bool {
    match kind {
        Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste => true,
        Kind::Focus
        | Kind::Resize
        | Kind::Socket
        | Kind::Worker
        | Kind::File
        | Kind::Timer
        | Kind::Startup
        | Kind::AsyncPreview => false,
    }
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
        if let Some(window) = &self.activity {
            if kind.is_some_and(arms_monitored_wait) {
                window.extend(decoded.ready_at);
            }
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
mod tests;

#[cfg(test)]
mod terminal_region_tests;
