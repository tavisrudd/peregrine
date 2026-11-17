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
        fd::AsFd,
        unix::{fs::OpenOptionsExt, net::UnixStream},
    },
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[path = "input_hop_harness.rs"]
mod hop_harness;
#[path = "input_ring.rs"]
mod ring;
const WAIT_SLICE: Duration = Duration::from_micros(250);
const RUN: u64 = 0;
const PAUSE: u64 = 1;
const STOP: u64 = 2;

struct Control {
    notifier: Arc<UiNotifier>,
    writer: UnixStream,
    stopped: AtomicBool,
    /// The OS error code that ended the listener, 0 when it ended without
    /// one. Stored before `stopped` (Release), so the UI reads it after the
    /// last ring records, and no full ring can drop it.
    error: AtomicI32,
    observe: bool,
    fence_target: AtomicU64,
    fence_request: AtomicU64,
    fence_receipt: AtomicU64,
    fence_published: AtomicU64,
    published_bytes: AtomicU64,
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
    crate::platform::prepare_notification_socket(&b)?;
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
fn terminal_file() -> io::Result<File> {
    #[cfg(target_os = "linux")]
    let name = std::fs::read_link("/proc/self/fd/0")?;
    #[cfg(not(target_os = "linux"))]
    let name = {
        let mut path = [0u8; 1024];
        // SAFETY: stdin is borrowed and path has the declared writable capacity.
        let result = unsafe { libc::ttyname_r(0, path.as_mut_ptr().cast(), path.len()) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        let name =
            std::ffi::CStr::from_bytes_until_nul(&path).map_err(|_| io::ErrorKind::InvalidData)?;
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes()))
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
        .open(name)?;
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
    activity: Arc<super::ActivityWindow>,
    waits: Cell<crate::event_trace::InputWait>,
    hardware: Option<MonitoredWait>,
    /// Whether the detected hardware wait may run now. Open from the start
    /// unless the backend waits for the platform's power state.
    power_permits: Cell<bool>,
    /// The startup power-state read for a backend whose rule needs it,
    /// polled while the gate is closed and dropped once answered.
    power: RefCell<Option<WorkerJob<crate::wake::PowerState>>>,
    notification_generation: Cell<u64>,
    collecting_generation: Cell<u64>,
    collection_mask: Cell<u64>,
    collection_pending: Cell<bool>,
    collected_generation: Cell<u64>,
    publication_generation: Cell<u64>,
    failure: RefCell<Option<io::Error>>,
    /// Runs once between an empty ring read and the stop check.
    #[cfg(test)]
    pub(super) before_stop_check: RefCell<Option<Box<dyn FnOnce()>>>,
    pub(super) ingress_progress: RefCell<Option<Rc<Cell<super::ReaderProgress>>>>,
    pub(super) epoch: RefCell<Rc<str>>,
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
        Self::start_counted(file, hint, size, 0)
    }
    /// `counted` is the terminal byte position the listener counts from.
    fn start_counted(
        file: File,
        hint: Option<u32>,
        size: fn() -> io::Result<(u16, u16)>,
        counted: u64,
    ) -> io::Result<Self> {
        #[cfg(all(test, target_os = "linux"))]
        crate::startup_audit::check("input listener");
        let hardware = MonitoredWait::detect(hint);
        let wake = UiWake::new()?;
        let rule = hardware.map(|hardware| hardware.instructions().power_rule());
        // Spawned after the wake owner, so its result notification reaches
        // this session. The UI never waits on it: the kernel wait stands in.
        let power = rule.filter(|rule| !rule.permits(None)).map(|_| {
            WorkerJob::spawn("Power state", |permit| {
                crate::wake::read_power_state(permit)
                    .ok_or_else(|| "power state unknown".to_owned())
            })
        });
        let clock = crate::tui::LAUNCHED
            .get()
            .copied()
            .unwrap_or_else(Instant::now);
        let (producer, consumer) = ring::split(Arc::clone(&wake.notifier.lines));
        let (control_reader, control_writer) = socket_pair()?;
        let signals = SignalPipe::new()?;
        let control = Arc::new(Control {
            notifier: Arc::clone(&wake.notifier),
            writer: control_writer,
            stopped: AtomicBool::new(false),
            error: AtomicI32::new(0),
            observe: cfg!(test) || crate::frontend::active().is_some(),
            fence_target: AtomicU64::new(0),
            fence_request: AtomicU64::new(0),
            fence_receipt: AtomicU64::new(0),
            fence_published: AtomicU64::new(0),
            published_bytes: AtomicU64::new(0),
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
            /// The listener's one exit, on every return of `run` and on
            /// unwind: publish what `run` wrote to the ring, then store
            /// `stopped` (Release) after the ring tail and the error code.
            struct Finished {
                control: Arc<Control>,
                producer: ring::Producer,
                clock: Instant,
            }
            impl Drop for Finished {
                fn drop(&mut self) {
                    self.producer.publish(|| elapsed_ns(self.clock));
                    self.control.stopped.store(true, Ordering::Release);
                    self.control.notifier.notify_input();
                }
            }
            let mut finished = Finished {
                control: Arc::clone(&service),
                producer,
                clock,
            };
            let work = || {
                run(
                    &service,
                    &mut finished.producer,
                    TerminalReads {
                        file,
                        control_reader,
                        signals: &signals,
                        counted,
                    },
                    clock,
                    permit,
                )
            };
            #[cfg(not(test))]
            let result = work();
            #[cfg(test)]
            let result = {
                let (result, allocations) = crate::alloc_count::count_allocations(work);
                service.allocations.store(allocations, Ordering::Release);
                result
            };
            result.map_err(|error| {
                let code = error.raw_os_error().filter(|&code| code != 0);
                service
                    .error
                    .store(code.unwrap_or(libc::EIO), Ordering::Relaxed);
                error.to_string()
            })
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
            // Without a hardware wait the window is never armed or read.
            activity: Arc::new(super::ActivityWindow::new(
                clock,
                hardware.map_or(Duration::ZERO, |hardware| {
                    hardware.instructions().window(None)
                }),
            )),
            waits: Cell::new(crate::event_trace::InputWait::default()),
            hardware,
            // Open without a hardware wait too, so such a host never polls.
            power_permits: Cell::new(rule.is_none_or(|rule| rule.permits(None))),
            power: RefCell::new(power),
            notification_generation: Cell::new(0),
            collecting_generation: Cell::new(0),
            collection_mask: Cell::new(0),
            collection_pending: Cell::new(false),
            collected_generation: Cell::new(0),
            publication_generation: Cell::new(0),
            failure: RefCell::new(None),
            #[cfg(test)]
            before_stop_check: RefCell::new(None),
            ingress_progress: RefCell::new(None),
            epoch: RefCell::new(crate::frontend::discriminator("i").into()),
        };
        listener.wait_ack(RUN);
        Ok(listener)
    }
    /// Exercise the real wake owner without opening a terminal.
    #[cfg(test)]
    pub(super) fn headless() -> io::Result<(Self, UnixStream)> {
        let (reader, writer) = socket_pair()?;
        let file = File::from(std::os::fd::OwnedFd::from(reader));
        Ok((Self::start_file(file, Some(0), || Ok((100, 30)))?, writer))
    }

    #[cfg(test)]
    pub(super) fn wait_scripted(&self, timeout: Duration) -> io::Result<bool> {
        self.wake.poll(timeout)?;
        Ok(self.worker_ready())
    }

    /// The detected hardware wait, whether or not power permits it now.
    pub(super) fn hardware_wait(&self) -> Option<MonitoredWait> {
        self.hardware
    }
    /// Take the startup power answer once it has arrived. Never waits.
    fn poll_power(&self) {
        let answer = self.power.borrow().as_ref().and_then(WorkerJob::poll);
        if let Some(answer) = answer {
            *self.power.borrow_mut() = None;
            let answer = answer.ok();
            if let Some(hardware) = self.hardware {
                let instructions = hardware.instructions();
                self.activity.set_length(instructions.window(answer));
                self.power_permits
                    .set(instructions.power_rule().permits(answer));
            }
        }
    }
    /// The decoder's handle to the activity window, decided once at
    /// installation: only a host whose monitored wait was detected at startup
    /// gets one, so input on any other host does no arming work.
    pub(super) fn activity_sink(&self) -> Option<Arc<super::ActivityWindow>> {
        self.hardware.map(|_| Arc::clone(&self.activity))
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
        crate::platform::notify_socket(&self.control.writer);
        self.wait_ack(command);
    }
    /// Request publication through a terminal byte prefix without waiting on UI.
    pub(super) fn fence(&self, through: u64) -> Option<u64> {
        if !self.control.observe {
            return None;
        }
        let generation = self
            .control
            .fence_request
            .load(Ordering::Relaxed)
            .checked_add(1)?;
        self.control.fence_target.store(through, Ordering::Relaxed);
        self.control
            .fence_request
            .store(generation, Ordering::Release);
        crate::platform::notify_socket(&self.control.writer);
        Some(generation)
    }

    pub(super) fn fence_receipt(&self, generation: u64) -> Option<u64> {
        (self.control.fence_receipt.load(Ordering::Acquire) == generation)
            .then(|| self.control.fence_published.load(Ordering::Relaxed))
    }
    pub(super) fn published_bytes(&self) -> u64 {
        self.control.published_bytes.load(Ordering::Acquire)
    }
    pub(super) fn live(&self) -> bool {
        !self.control.stopped.load(Ordering::Acquire) && !self.job.result_ready()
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
                *self.epoch.borrow_mut() = crate::frontend::discriminator("i").into();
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
    /// Arm the window directly, as decoded keyboard input would.
    #[cfg(test)]
    pub(super) fn activity(&self, ready_at: Instant) {
        self.activity.extend(ready_at);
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
        let mut stop_seen = false;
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
            #[cfg(test)]
            if let Some(hook) = self.before_stop_check.borrow_mut().take() {
                hook();
            }
            if self.control.stopped.load(Ordering::Acquire) {
                // The listener published its last bytes, end record and error
                // code before it stored `stopped` (Release), so they are
                // visible now. The empty read above may predate them: read
                // once more and end the input only when the ring is still
                // empty, with the listener's error when it had one.
                if stop_seen {
                    return Err(match self.control.error.load(Ordering::Relaxed) {
                        0 => InputEnded::TerminalLost.into(),
                        code => io::Error::from_raw_os_error(code),
                    });
                }
                stop_seen = true;
                continue;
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
                if !self.power_permits.get() {
                    self.poll_power();
                }
                let permitted = self.hardware.filter(|_| self.power_permits.get());
                if let Some((hardware, slice)) = permitted.and_then(|hardware| {
                    Self::active_slice(
                        Instant::now(),
                        self.activity.until(),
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
                false if !self.power_permits.get() => (
                    crate::event_trace::InputWaitPath::PowerState,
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
        crate::platform::notify_socket(&self.control.writer);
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
fn elapsed_ns(clock: Instant) -> u64 {
    clock.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}
fn flush(producer: &mut ring::Producer, notifier: &UiNotifier, clock: Instant) {
    if producer.publish(|| elapsed_ns(clock)) {
        notifier.notify_input();
    }
}
struct TerminalReads<'a> {
    file: File,
    control_reader: UnixStream,
    signals: &'a SignalPipe,
    /// The byte position the input count starts from.
    counted: u64,
}
/// Every return, error or not, leaves through the `Finished` guard in the
/// service closure, which publishes what was written to the ring.
fn run(
    control: &Control,
    producer: &mut ring::Producer,
    input: TerminalReads<'_>,
    clock: Instant,
    permit: &WorkerPermit,
) -> io::Result<()> {
    let TerminalReads {
        mut file,
        control_reader,
        signals,
        counted,
    } = input;
    let lines = &control.notifier.lines;
    let mut acknowledged = u64::MAX;
    let mut resize = None;
    let mut byte_position = counted;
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
            if let Some((flags, at)) = resize
                && producer.status(ring::RESIZE, flags, 0, at)
            {
                resize = None;
            }
            for _ in 0..4 {
                match producer.read(|bytes| file.read(bytes), || elapsed_ns(clock)) {
                    Ok(Some(0)) => return Ok(()),
                    Ok(Some(len)) => {
                        if control.observe {
                            byte_position = byte_position
                                .checked_add(len as u64)
                                .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
                        }
                        if len < ring::READ_SIZE {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
                    Err(error) => return Err(error),
                }
            }
        }
        if control.observe {
            control
                .published_bytes
                .store(byte_position, Ordering::Release);
        }
        flush(producer, &control.notifier, clock);
        let request = if control.observe {
            control.fence_request.load(Ordering::Acquire)
        } else {
            0
        };
        if request != 0
            && request != control.fence_receipt.load(Ordering::Relaxed)
            && active
            && byte_position >= control.fence_target.load(Ordering::Relaxed)
        {
            control
                .fence_published
                .store(byte_position, Ordering::Relaxed);
            control.fence_receipt.store(request, Ordering::Release);
            control.notifier.notify_input();
        }
        if lines.control.command.load(Ordering::Acquire) != command {
            continue;
        }
        let full = active && !producer.has_space();
        let mut descriptors = [
            crate::platform::poll::Slot::new(Some(control_reader.as_fd()), libc::POLLIN),
            crate::platform::poll::Slot::new(Some(signals.reader.as_fd()), libc::POLLIN),
            crate::platform::poll::Slot::new(
                if active && !full {
                    Some(file.as_fd())
                } else {
                    None
                },
                libc::POLLIN,
            ),
        ];
        if let Err(error) = crate::platform::poll::poll(&mut descriptors, if full { 1 } else { -1 })
        {
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if descriptors[0].revents != 0 {
            drain(&mut &control_reader)?;
        }
        if descriptors[1].revents != 0 {
            drain(&mut &signals.reader)?;
            let transport = crate::wake::take_terminal_transport();
            let flags = u8::from(transport);
            resize = Some((flags, elapsed_ns(clock)));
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
                    .activity
                    .set_until(Instant::now() - Duration::from_millis(1));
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
#[path = "input_listener/tests.rs"]
mod tests;
