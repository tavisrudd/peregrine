//! The listener copies physical terminal reads into the raw SPSC ring.
//! UI alone decodes them. Only terminal ownership release uses cold control;
//! neither input publication nor capacity recovery needs a UI acknowledgement.
use super::ingress::{Chunk, RawSource};
use super::{InputEnded, Source, Terminal};
use crate::{
    wake::{MonitoredWait, UiNotifier, UiWake},
    worker::{WorkerJob, WorkerPermit},
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{fs::OpenOptionsExt, net::UnixStream},
    },
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[path = "input_hop_harness.rs"]
mod hop_harness;
#[path = "input_ring.rs"]
mod ring;
const ACTIVE_WINDOW: Duration = Duration::from_secs(3);
const WAIT_SLICE: Duration = Duration::from_micros(250);
const RUN: u64 = 0;
const PAUSE: u64 = 1;
const STOP: u64 = 2;

struct Control {
    notifier: Arc<UiNotifier>,
    writer: UnixStream,
    stopped: AtomicBool,
    #[cfg(test)]
    allocations: std::sync::atomic::AtomicU64,
}
struct SignalPipe {
    reader: UnixStream,
    id: signal_hook::SigId,
}
impl SignalPipe {
    fn new() -> io::Result<Self> {
        let (reader, writer) = socket_pair()?;
        let id = signal_hook::low_level::pipe::register(libc::SIGWINCH, writer)?;
        Ok(Self { reader, id })
    }
}
impl Drop for SignalPipe {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.id);
    }
}
fn socket_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (a, b) = UnixStream::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((a, b))
}
fn drain(reader: &mut &UnixStream) -> io::Result<()> {
    let mut bytes = [0; 1024];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}
fn write_control(writer: &UnixStream) {
    let byte = 1u8;
    loop {
        // SAFETY: a retained nonblocking descriptor and one initialized byte.
        if unsafe { libc::write(writer.as_raw_fd(), (&byte as *const u8).cast(), 1) } >= 0 {
            return;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}
fn terminal_file() -> io::Result<File> {
    let mut path = [0u8; 1024];
    // SAFETY: stdin is borrowed and path has the declared writable capacity.
    let result = unsafe { libc::ttyname_r(0, path.as_mut_ptr().cast(), path.len()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let name =
        std::ffi::CStr::from_bytes_until_nul(&path).map_err(|_| io::ErrorKind::InvalidData)?;
    use std::os::unix::ffi::OsStrExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
        .open(std::ffi::OsStr::from_bytes(name.to_bytes()))?;
    // Opening the tty path creates an independent file description. A dup and
    // fcntl would instead change stdin's flags across shell/editor ownership.
    use std::os::unix::fs::MetadataExt;
    let actual = file.metadata()?;
    let stdin = std::fs::metadata("/dev/stdin")?;
    if actual.dev() != stdin.dev() || actual.ino() != stdin.ino() || actual.rdev() != stdin.rdev() {
        return Err(io::Error::other(
            "input terminal changed while opening listener",
        ));
    }
    Ok(file)
}

pub(super) struct Listener {
    wake: UiWake,
    consumer: RefCell<ring::Consumer>,
    control: Arc<Control>,
    job: WorkerJob<()>,
    sequence: Cell<u64>,
    holds: Cell<usize>,
    clock: Instant,
    physical: Cell<Option<(u16, u16)>>,
    delivery: Cell<Option<(u64, u64)>>,
    size: fn() -> io::Result<(u16, u16)>,
    active_until: Cell<Option<Instant>>,
    waits: Cell<crate::event_trace::InputWait>,
    hardware: Option<MonitoredWait>,
    notification_generation: Cell<u64>,
    collecting_generation: Cell<u64>,
    collection_mask: Cell<u64>,
    collection_pending: Cell<bool>,
    collected_generation: Cell<u64>,
    publication_generation: Cell<u64>,
    failure: RefCell<Option<io::Error>>,
}
impl Listener {
    pub(super) fn start(hint: Option<u32>) -> io::Result<Self> {
        Self::start_file(terminal_file()?, hint, crossterm::terminal::size)
    }
    fn start_file(
        file: File,
        hint: Option<u32>,
        size: fn() -> io::Result<(u16, u16)>,
    ) -> io::Result<Self> {
        #[cfg(all(test, target_os = "linux"))]
        crate::cli::startup_audit::check("input listener");
        let hardware = MonitoredWait::detect(hint);
        let wake = UiWake::new()?;
        let clock = crate::tui::LAUNCHED
            .get()
            .copied()
            .unwrap_or_else(Instant::now);
        let (mut producer, consumer) = ring::split(Arc::clone(&wake.notifier.lines));
        let (control_reader, control_writer) = socket_pair()?;
        let signals = SignalPipe::new()?;
        let control = Arc::new(Control {
            notifier: Arc::clone(&wake.notifier),
            writer: control_writer,
            stopped: AtomicBool::new(false),
            #[cfg(test)]
            allocations: std::sync::atomic::AtomicU64::new(u64::MAX),
        });
        let service = Arc::clone(&control);
        // No acknowledgement can accidentally match before worker startup.
        wake.notifier
            .lines
            .control
            .acknowledgement
            .store(u64::MAX, Ordering::Relaxed);
        let job = WorkerJob::spawn_service("Input listener", move |permit| {
            struct Finished(Arc<Control>);
            impl Drop for Finished {
                fn drop(&mut self) {
                    self.0.stopped.store(true, Ordering::Release);
                    self.0.notifier.notify_input();
                }
            }
            let _finished = Finished(Arc::clone(&service));
            let work = || {
                run(
                    &service,
                    &mut producer,
                    TerminalReads {
                        file,
                        control_reader,
                        signals: &signals,
                    },
                    clock,
                    permit,
                )
            };
            #[cfg(not(test))]
            {
                work()
            }
            #[cfg(test)]
            {
                let (result, allocations) = crate::alloc_count::count_allocations(work);
                service.allocations.store(allocations, Ordering::Release);
                result
            }
        });
        let listener = Self {
            wake,
            consumer: RefCell::new(consumer),
            control,
            job,
            sequence: Cell::new(0),
            holds: Cell::new(0),
            clock,
            physical: Cell::new(size().ok()),
            delivery: Cell::new(None),
            size,
            active_until: Cell::new(None),
            waits: Cell::new(crate::event_trace::InputWait::default()),
            hardware,
            notification_generation: Cell::new(0),
            collecting_generation: Cell::new(0),
            collection_mask: Cell::new(0),
            collection_pending: Cell::new(false),
            collected_generation: Cell::new(0),
            publication_generation: Cell::new(0),
            failure: RefCell::new(None),
        };
        listener.wait_ack(RUN);
        Ok(listener)
    }
    pub(super) fn hardware_wait_available(&self) -> bool {
        self.hardware.is_some()
    }
    fn consume(&self) -> io::Result<()> {
        if self.wake.consume()? {
            self.notification_generation
                .set(self.notification_generation.get().wrapping_add(1));
        }
        Ok(())
    }
    fn wait_ack(&self, command: u64) {
        while self
            .wake
            .notifier
            .lines
            .control
            .acknowledgement
            .load(Ordering::Acquire)
            != command
        {
            if self.control.stopped.load(Ordering::Acquire) || self.job.result_ready() {
                return;
            }
            let _ = self.wake.poll(Duration::from_millis(100));
            if let Err(error) = self.consume() {
                *self.failure.borrow_mut() = Some(error);
            }
        }
    }
    fn command(&self, kind: u64) {
        let sequence = self.sequence.get().wrapping_add(4) & !3;
        self.sequence.set(sequence);
        let command = sequence | kind;
        self.wake
            .notifier
            .lines
            .control
            .command
            .store(command, Ordering::Release);
        write_control(&self.control.writer);
        self.wait_ack(command);
    }
    pub(super) fn active(&self, active: bool) {
        if active {
            if self.holds.get() == 0 {
                return;
            }
            self.holds.set(self.holds.get() - 1);
            if self.holds.get() == 0 {
                self.command(RUN);
            }
        } else {
            self.holds.set(self.holds.get() + 1);
            if self.holds.get() == 1 {
                self.command(PAUSE);
            }
        }
    }
    pub(super) fn take_waits(&self, read: Option<Instant>) -> crate::event_trace::InputWait {
        let mut wait = self.waits.take();
        wait.placement = if self.hardware.is_some() {
            "unpinned"
        } else {
            "kernel fallback"
        };
        if let Some(read) = read {
            let at = read
                .saturating_duration_since(self.clock)
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64;
            wait.read_ns = Some(at);
            wait.publish_ns = self
                .delivery
                .get()
                .filter(|&(received, _)| received == at)
                .map(|(_, published)| published);
            if wait
                .wake_ns
                .zip(wait.publish_ns.or(wait.read_ns))
                .is_some_and(|(wake, published)| wake < published)
            {
                wait.wake_ns = None;
            }
        }
        wait.worker_bits = self.collection_mask.get();
        wait.notification_generation = self
            .publication_generation
            .get()
            .wrapping_add(self.wake.notifier.publications());
        wait
    }
    pub(super) fn pending_bits(&self) -> u64 {
        self.wake.notifier.worker_bits()
    }
    pub(super) fn activity(&self, ready_at: Instant) {
        let until = ready_at + ACTIVE_WINDOW;
        self.active_until.set(Some(
            self.active_until.get().map_or(until, |old| old.max(until)),
        ));
    }
    pub(super) fn begin_collection(&self) -> u64 {
        if let Err(error) = self.consume() {
            *self.failure.borrow_mut() = Some(error);
        }
        self.collection_pending.set(self.worker_ready());
        crate::wake::begin_collection();
        crate::wake::begin_drain();
        self.collecting_generation
            .set(self.notification_generation.get());
        let word = self.wake.notifier.take_worker_word();
        self.collection_pending
            .set(self.collection_pending.get() || word != 0);
        self.publication_generation
            .set(self.publication_generation.get().wrapping_add(word >> 32));
        let mask = word & u64::from(u32::MAX);
        self.collection_mask.set(mask);
        mask
    }
    pub(super) fn collection_pending(&self) -> bool {
        self.collection_pending.get()
    }
    pub(super) fn collection_complete(&self) {
        // A notification drained in a nested query after the pass started
        // still forces a subsequent pass; it cannot be acknowledged early.
        self.collected_generation
            .set(self.collecting_generation.get());
    }
    pub(super) fn worker_ready(&self) -> bool {
        self.wake.notifier.worker_word() != 0
            || crate::wake::drain_requested()
            || self.notification_generation.get() != self.collected_generation.get()
    }
    fn active_slice(now: Instant, until: Option<Instant>, left: Duration) -> Option<Duration> {
        let slice = until?
            .saturating_duration_since(now)
            .min(left)
            .min(WAIT_SLICE);
        (!slice.is_zero()).then_some(slice)
    }
    fn chunk(
        &self,
        bytes: &mut [u8; 1024],
        timeout: Option<Duration>,
        query: bool,
    ) -> io::Result<Option<Chunk>> {
        let started = Instant::now();
        loop {
            if let Some(error) = self.failure.borrow_mut().take() {
                return Err(error);
            }
            if let Some(ended) = Terminal.ended() {
                return Err(ended.into());
            }
            if let Some(record) = self.consumer.borrow_mut().read(bytes) {
                let at = self.clock + Duration::from_nanos(record.at);
                match record.kind {
                    ring::RESIZE => {
                        let dimensions = (self.size)()?;
                        let old = self.physical.replace(Some(dimensions));
                        if record.flags != 0 && old == Some(dimensions) {
                            continue;
                        }
                        return Ok(Some(Chunk::Resize {
                            width: dimensions.0,
                            height: dimensions.1,
                            at,
                        }));
                    }
                    ring::END => return Err(InputEnded::TerminalLost.into()),
                    ring::ERROR => return Err(io::Error::from_raw_os_error(record.detail)),
                    _ => {
                        self.delivery.set(Some((record.at, record.published)));
                        return Ok(Some(Chunk::Data {
                            len: usize::from(record.len),
                            at,
                            more: usize::from(record.len) == ring::READ_SIZE,
                        }));
                    }
                }
            }
            if self.control.stopped.load(Ordering::Acquire) {
                return Err(InputEnded::TerminalLost.into());
            }
            if !query && self.worker_ready() {
                return Ok(None);
            }
            self.consume()?;
            if self.consumer.borrow_mut().ready() {
                continue;
            }
            if !query && self.worker_ready() {
                return Ok(None);
            }
            let left = timeout.map(|timeout| timeout.saturating_sub(started.elapsed()));
            if left.is_some_and(|left| left.is_zero()) {
                return Ok(None);
            }
            if !query {
                if let Some((hardware, slice)) = self.hardware.and_then(|hardware| {
                    Self::active_slice(
                        Instant::now(),
                        self.active_until.get(),
                        left.unwrap_or(Duration::MAX),
                    )
                    .map(|slice| (hardware, slice))
                }) {
                    let until = Instant::now() + slice;
                    let observed = self.wake.notifier.tail();
                    let (end, woke) =
                        self.wake.monitored_wait(observed, slice, hardware, || {
                            Ok(self.consumer.borrow_mut().ready()
                                || self.worker_ready()
                                || Terminal.ended().is_some()
                                || Instant::now() >= until)
                        })?;
                    let mut waits = self.waits.get();
                    waits.wake_ns = Some(
                        woke.saturating_duration_since(self.clock)
                            .as_nanos()
                            .min(u128::from(u64::MAX)) as u64,
                    );
                    waits.path = if end == crate::wake::MonitoredEnd::Recheck {
                        crate::event_trace::InputWaitPath::Recheck
                    } else {
                        crate::event_trace::InputWaitPath::Monitored
                    };
                    if end != crate::wake::MonitoredEnd::Recheck {
                        waits.monitored = waits.monitored.saturating_add(1);
                    }
                    waits.ended = match end {
                        crate::wake::MonitoredEnd::Recheck => crate::event_trace::WaitEnd::Recheck,
                        crate::wake::MonitoredEnd::Store => crate::event_trace::WaitEnd::Store,
                        crate::wake::MonitoredEnd::Timeout => {
                            crate::event_trace::WaitEnd::SliceTimeout
                        }
                        crate::wake::MonitoredEnd::Spurious => {
                            crate::event_trace::WaitEnd::Spurious
                        }
                    };
                    let count = match end {
                        crate::wake::MonitoredEnd::Recheck => &mut waits.recheck,
                        crate::wake::MonitoredEnd::Store => &mut waits.store,
                        crate::wake::MonitoredEnd::Timeout => &mut waits.timeout,
                        crate::wake::MonitoredEnd::Spurious => &mut waits.spurious,
                    };
                    *count = count.saturating_add(1);
                    self.waits.set(waits);
                    continue;
                }
            }
            let mut waits = self.waits.get();
            let (path, count) = match query {
                true => (
                    crate::event_trace::InputWaitPath::Query,
                    &mut waits.kernel_query,
                ),
                false if self.hardware.is_none() => (
                    crate::event_trace::InputWaitPath::Unavailable,
                    &mut waits.kernel_unavailable,
                ),
                _ => (
                    crate::event_trace::InputWaitPath::Expired,
                    &mut waits.kernel_expired,
                ),
            };
            *count = count.saturating_add(1);
            waits.path = path;
            self.waits.set(waits);
            let woken = self
                .wake
                .poll(left.unwrap_or(Duration::from_secs(86_400)))?;
            let woke = Instant::now();
            let mut waits = self.waits.get();
            waits.wake_ns = Some(
                woke.saturating_duration_since(self.clock)
                    .as_nanos()
                    .min(u128::from(u64::MAX)) as u64,
            );
            waits.ended = if woken {
                crate::event_trace::WaitEnd::KernelWake
            } else {
                crate::event_trace::WaitEnd::KernelTimeout
            };
            self.waits.set(waits);
            if !woken {
                return Ok(None);
            }
        }
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.command(STOP);
        self.job.cancel();
        write_control(&self.control.writer);
        let _ = self.job.wait_result();
    }
}
pub(super) struct Input(pub(super) Rc<Listener>);
impl RawSource for Input {
    fn read(
        &mut self,
        bytes: &mut [u8; 1024],
        timeout: Option<Duration>,
        query: bool,
    ) -> io::Result<Option<Chunk>> {
        self.0.chunk(bytes, timeout, query)
    }
}
fn flush(producer: &mut ring::Producer, notifier: &UiNotifier, clock: Instant) {
    if producer.publish(|| clock.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64) {
        notifier.notify_input();
    }
}
struct TerminalReads<'a> {
    file: File,
    control_reader: UnixStream,
    signals: &'a SignalPipe,
}
fn run(
    control: &Control,
    producer: &mut ring::Producer,
    input: TerminalReads<'_>,
    clock: Instant,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let TerminalReads {
        mut file,
        control_reader,
        signals,
    } = input;
    let lines = &control.notifier.lines;
    let mut acknowledged = u64::MAX;
    let mut resize = None;
    loop {
        let command = lines.control.command.load(Ordering::Acquire);
        if command != acknowledged {
            flush(producer, &control.notifier, clock);
            // No terminal access after the acknowledgement until RUN arrives.
            lines
                .control
                .acknowledgement
                .store(command, Ordering::Release);
            control.notifier.notify_input();
            acknowledged = command;
        }
        if command & 3 == STOP || permit.cancelled() {
            return Ok(());
        }
        let active = command & 3 == RUN;
        if active {
            if let Some((flags, at)) = resize {
                if producer.status(ring::RESIZE, flags, 0, at) {
                    resize = None;
                }
            }
            for _ in 0..4 {
                match producer.read(
                    |bytes| file.read(bytes),
                    || clock.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
                ) {
                    Ok(Some(0)) => {
                        flush(producer, &control.notifier, clock);
                        return Ok(());
                    }
                    Ok(Some(len)) if len < ring::READ_SIZE => break,
                    Ok(Some(_)) => (),
                    Ok(None) => break,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
                    Err(error) => {
                        let _ = producer.status(
                            ring::ERROR,
                            0,
                            error.raw_os_error().unwrap_or(libc::EIO),
                            clock.elapsed().as_nanos() as u64,
                        );
                        flush(producer, &control.notifier, clock);
                        return Ok(());
                    }
                }
            }
        }
        flush(producer, &control.notifier, clock);
        if lines.control.command.load(Ordering::Acquire) != command {
            continue;
        }
        let full = active && !producer.has_space();
        let mut descriptors = [
            libc::pollfd {
                fd: control_reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: signals.reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if active && !full {
                    file.as_raw_fd()
                } else {
                    -1
                },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: the initialized descriptors are owned for this call; -1
        // excludes a paused/full tty entirely, including HUP readiness.
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as _,
                if full { 1 } else { -1 },
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.to_string());
        }
        if descriptors[0].revents != 0 {
            drain(&mut &control_reader).map_err(|e| e.to_string())?;
        }
        if descriptors[1].revents != 0 {
            drain(&mut &signals.reader).map_err(|e| e.to_string())?;
            let transport = crate::wake::take_terminal_transport();
            let flags = u8::from(transport);
            resize = Some((
                flags,
                clock.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
            ));
        }
    }
}

/// The lifecycle regressions invoke the actual idle implementation after
/// opening, burying and splitting buffers. No owner predicate is involved.
#[cfg(test)]
pub(super) fn assert_rearmed_wait_for_test() {
    let (reader, _writer) = socket_pair().unwrap();
    let listener = Listener::start_file(
        File::from(std::os::fd::OwnedFd::from(reader)),
        Some(0),
        || Ok((100, 30)),
    )
    .unwrap();
    let mut bytes = [0; 1024];
    for expired in [true, false, true, false] {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            listener.begin_collection();
            listener.collection_complete();
            if expired {
                listener
                    .active_until
                    .set(Some(Instant::now() - Duration::from_millis(1)));
            } else {
                listener.activity(Instant::now());
            }
            listener
                .chunk(&mut bytes, Some(Duration::from_millis(1)), false)
                .unwrap();
            let wait = listener.take_waits(None);
            assert_eq!(wait.kernel_query, 0, "{wait:?}");
            let observed = if listener.hardware.is_none() {
                wait.kernel_unavailable > 0
            } else if expired {
                wait.kernel_expired > 0
            } else {
                wait.monitored > 0
            };
            if observed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "idle never entered its expected path: {wait:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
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
        assert!(listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none());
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
        const CASE: &str = "OV_TEST_DOORBELL_OWNERS";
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
                let sender = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(5));
                    send.publish(42).unwrap();
                });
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
        const CASE: &str = "OV_TEST_UNPINNED_INPUT_STARTUP";
        if std::env::var_os(CASE).is_some() {
            let inherited = mask(0);
            let expected = MonitoredWait::detect(Some(0)).is_some();
            let (reader, _writer) = socket_pair().unwrap();
            let file = File::from(std::os::fd::OwnedFd::from(reader));
            let listener = Listener::start_file(file, Some(0), || Ok((100, 30))).unwrap();
            assert_eq!(listener.hardware_wait_available(), expected);
            assert_eq!(mask(0), inherited, "UI mask changed");
            let mut found = false;
            for task in std::fs::read_dir("/proc/self/task").unwrap() {
                let task = task.unwrap();
                let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
                if name.contains("input-listen") {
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
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "tui::key_input::listener::tests::startup_preserves_inherited_masks_without_a_placement_requirement", "--nocapture"])
                .env(CASE, "1");
            if let Some(cpu) = cpu {
                // SAFETY: this child-only hook performs just the raw affinity
                // syscall with a stack mask before exec, without allocating.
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
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{cpu:?}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn socket_listener() -> (Listener, UnixStream) {
        let (reader, writer) = socket_pair().unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(reader));
        let listener = Listener::start_file(file, None, || Ok((100, 30))).unwrap();
        listener.begin_collection();
        listener.collection_complete();
        (listener, writer)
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
        if let Some(path) = std::env::var_os("OV_TEST_RAW_SIGNAL_PEER") {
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
        // HUP while full must not bypass backpressure or starve cold control.
        drop(writer);
        let until = Instant::now() + Duration::from_secs(5);
        while listener.wake.notifier.tail() < (ring::CAPACITY / 2) as u64 {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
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
        let directory = tempfile::tempdir().unwrap();
        if !crate::test_fixtures::run_isolated(
            "tui::key_input::listener::tests::raw_listener_fixture_ignores_peer_sigwinch",
            |command| {
                command.env("OV_TEST_RAW_SIGNAL_PEER", directory.path().join("peer"));
            },
        ) {
            return;
        }
        let path = std::env::var_os("OV_TEST_RAW_SIGNAL_PEER").unwrap();
        let socket = std::os::unix::net::UnixListener::bind(path).unwrap();
        let neighbor = std::thread::spawn(move || {
            let (mut peer, _) = socket.accept().unwrap();
            peer.read_exact(&mut [0]).unwrap();
            let owner = std::process::id();
            // SAFETY: this isolated controller sends a standard signal only
            // to its own process, just as the parallel WinchFlag test does.
            assert_eq!(
                unsafe { libc::kill(owner as libc::pid_t, libc::SIGWINCH) },
                0
            );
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
        );
        // Leave a recognized partial sequence in the UI parser, then force a
        // peer's transport wake before any completing bytes can arrive.
        writer.write_all(b"\x1b[").unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !listener.consumer.borrow_mut().ready() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let (ready, allocations) = crate::alloc_count::count_allocations(|| {
            crossterm::event::poll(Duration::ZERO).unwrap()
        });
        assert!(!ready);
        assert_eq!(allocations, 0);
        std::thread::spawn(crate::wake::signal_only).join().unwrap();
        // Joining the sender waits for kill(2), not the receiving callback.
        while listener.pending_bits() & crate::wake::TERMINAL_CAUSE == 0 {
            listener.wake.poll(Duration::MAX).unwrap();
            listener.consume().unwrap();
        }
        let mut decoder = super::super::Decoder::default();
        let (error, allocations) = crate::alloc_count::count_allocations(|| {
            decoder.read_observed(&mut Terminal).unwrap_err()
        });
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
        let read_after_collection =
            |decoder: &mut super::super::Decoder, collected: &mut dyn FnMut()| loop {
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
        let worker = WorkerJob::spawn_waking("Held raw reader regression", |_| Ok(42));
        assert!(listener.wake.poll(Duration::from_secs(5)).unwrap());
        let mut bytes = [0; 1024];
        assert!(listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none());
        assert!(listener.worker_ready());
        // An indefinite read must return collection without listener progress.
        assert!(listener.chunk(&mut bytes, None, false).unwrap().is_none());
        assert_eq!(worker.wait_result().unwrap(), 42);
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
        assert!(listener
            .chunk(&mut bytes, Some(Duration::ZERO), true)
            .unwrap()
            .is_none());
        listener.collection_complete();
        assert!(listener.worker_ready());
        listener.begin_collection();
        listener.collection_complete();
        assert!(!listener.worker_ready());
    }

    #[test]
    fn late_transport_resize_after_collection_never_emits_geometry() {
        const CASE: &str = "OV_TEST_LATE_RAW_RESIZE";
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
        assert!(listener
            .chunk(&mut bytes, Some(Duration::ZERO), false)
            .unwrap()
            .is_none());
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
        assert!(listener
            .chunk(&mut bytes, Some(Duration::ZERO), true)
            .unwrap()
            .is_none());
    }

    #[test]
    fn raw_bytes_resume_monitored_and_kernel_waits_without_a_timer() {
        const CASE: &str = "OV_TEST_RAW_WAIT_ADMISSION";
        if !crate::test_fixtures::run_isolated(
            "tui::key_input::listener::tests::raw_bytes_resume_monitored_and_kernel_waits_without_a_timer",
            |command| {
                command.env(CASE, "1");
            },
        ) {
            return;
        }
        use std::io::Write;
        for monitored in [false, true] {
            let (reader, mut writer) = socket_pair().unwrap();
            let file = File::from(std::os::fd::OwnedFd::from(reader));
            let listener = Listener::start_file(file, Some(0), || Ok((100, 30))).unwrap();
            listener.begin_collection();
            listener.collection_complete();
            if monitored {
                listener.activity(Instant::now());
            }
            let (release, held) = std::sync::mpsc::channel();
            let writer = std::thread::Builder::new()
                .name("ov-test-raw-byte-writer".to_owned())
                .spawn(move || {
                    held.recv().map_err(|error| error.to_string())?;
                    // Let the UI enter the actual wait. The byte and listener
                    // socket publication are the only wake sources after this.
                    std::thread::sleep(Duration::from_millis(5));
                    writer.write_all(b"x").map_err(|error| error.to_string())
                })
                .unwrap();
            let mut release = Some(release);
            let mut bytes = [0; 1024];
            // SAFETY: this watchdog belongs only to the isolated child.
            unsafe { libc::alarm(5) };
            let started = Instant::now();
            release.take().unwrap().send(()).unwrap();
            let chunk = listener.chunk(&mut bytes, None, false).unwrap();
            // SAFETY: cancel the same child-local watchdog after admission.
            unsafe { libc::alarm(0) };
            assert!(
                matches!(chunk, Some(Chunk::Data { len: 1, .. })),
                "expected the published raw byte"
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
    }

    #[test]
    fn active_window_expires_after_three_seconds_and_slices_stay_bounded() {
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
        let Some(mode) = std::env::var_os("OV_TEST_INPUT_LISTENER") else {
            return;
        };
        let enabled = mode == "on";
        crossterm::terminal::enable_raw_mode().unwrap();
        let session =
            super::super::Session::start(enabled, Some(0), super::super::ESC_WINDOW).unwrap();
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
        assert!(matches!(
            next().event,
            Event::Mouse(MouseEvent {
                column: 3,
                row: 6,
                ..
            })
        ));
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
            os::{
                fd::{AsRawFd, FromRawFd, OwnedFd},
                unix::process::CommandExt,
            },
            process::{Child, Command, Stdio},
        };
        struct Process(Child);
        impl Drop for Process {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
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
                let mut fd = libc::pollfd {
                    fd: master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: the owned master and one initialized descriptor remain valid.
                if unsafe { libc::poll(&mut fd, 1, 100) } <= 0 {
                    continue;
                }
                let mut bytes = [0u8; 1024];
                let length = master.read(&mut bytes).expect("child PTY output");
                assert!(length > 0, "child exited before expected marker");
                received.extend_from_slice(&bytes[..length]);
            }
        }
        for mode in ["off", "on"] {
            let mut master = -1;
            let mut slave = -1;
            let size = libc::winsize {
                ws_row: 30,
                ws_col: 100,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: writable descriptor slots and a valid initial window size.
            assert_eq!(
                unsafe {
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        &size,
                    )
                },
                0
            );
            // SAFETY: openpty returns two new, uniquely owned descriptors.
            let mut master = unsafe { std::fs::File::from_raw_fd(master) };
            let slave = unsafe { OwnedFd::from_raw_fd(slave) };
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "tui::key_input::listener::tests::terminal_contract_probe",
                    "--nocapture",
                ])
                .env("OV_TEST_INPUT_LISTENER", mode)
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(Stdio::from(slave));
            // SAFETY: the child only calls async-signal-safe syscalls before exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut process = Process(command.spawn().unwrap());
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
            let size = libc::winsize { ws_col: 54, ..size };
            // SAFETY: valid PTY, size and live child PID owned by this test.
            unsafe {
                assert_eq!(libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size), 0);
                libc::kill(process.0.id() as libc::pid_t, libc::SIGWINCH);
            }
            expect(&mut master, &mut received, b"CONTRACT_DONE");
            assert!(
                process.0.wait().unwrap().success(),
                "{mode}: {}",
                String::from_utf8_lossy(&received)
            );
        }
    }
}
