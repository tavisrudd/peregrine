//! Wake the idle event loop from another thread.
//!
//! Listener sessions publish raw tail and named worker bits to one doorbell.
//! Producers without that scoped transport, and signal-safe callbacks, retain
//! the SIGWINCH wake watched by native crossterm. WASIX uses its event descriptor.
//! The original same-size resize envelope is transport, never new input.

use crate::event_trace::{self, Context, EventId, Origin, Outcome, Record};
use crossterm::event::Event;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Shared with C903's UI dirty word. Bit zero belongs to UI source demand.
pub(crate) const SOURCE_RESULTS: u64 = 1 << 1;
pub(crate) const WORKER_RESULTS: u64 = 1 << 2;
pub(crate) const EXTERNAL_NOTICES: u64 = 1 << 3;
pub(crate) const FILE_RESULTS: u64 = 1 << 4;
pub(crate) const MODE_RESULTS: u64 = 1 << 5;
pub(crate) const COLLECTOR_RESULTS: u64 = 1 << 6;
pub(crate) const CONTROLLER_RESULTS: u64 = 1 << 7;
pub(crate) const PANIC_NOTICES: u64 = 1 << 8;
pub(crate) const LOG_RESULTS: u64 = 1 << 9;
pub(crate) const TERMINAL_CAUSE: u64 = 1 << 31;

/// Names are data shared by cold interaction and slow-frame reports.
pub(crate) const WORKER_BIT_NAMES: &[(u64, &str)] = &[
    (SOURCE_RESULTS, "source results"),
    (WORKER_RESULTS, "worker results"),
    (EXTERNAL_NOTICES, "external notices"),
    (FILE_RESULTS, "file results"),
    (MODE_RESULTS, "mode results"),
    (COLLECTOR_RESULTS, "collector results"),
    (CONTROLLER_RESULTS, "controller results"),
    (PANIC_NOTICES, "panic notices"),
    (LOG_RESULTS, "log results"),
    (TERMINAL_CAUSE, "terminal wake"),
];

#[repr(C, align(128))]
pub(crate) struct Doorbell {
    pub(crate) tail: AtomicU64,
    pub(crate) worker_bits: AtomicU64,
    padding: [u8; 112],
}
#[repr(C, align(128))]
pub(crate) struct HeadLine {
    pub(crate) value: AtomicU64,
    padding: [u8; 120],
}
#[repr(C, align(128))]
pub(crate) struct ControlLine {
    pub(crate) command: AtomicU64,
    pub(crate) acknowledgement: AtomicU64,
    padding: [u8; 112],
}
/// Arc's reference counts precede this aligned object, outside the doorbell's
/// granule. Each cursor has one writer; cold control fields have distinct writers.
#[repr(C, align(128))]
pub(crate) struct UiLines {
    pub(crate) doorbell: Doorbell,
    pub(crate) head: HeadLine,
    pub(crate) control: ControlLine,
}
impl UiLines {
    pub(crate) const fn new() -> Self {
        Self {
            doorbell: Doorbell {
                tail: AtomicU64::new(0),
                worker_bits: AtomicU64::new(0),
                padding: [0; 112],
            },
            head: HeadLine {
                value: AtomicU64::new(0),
                padding: [0; 120],
            },
            control: ControlLine {
                command: AtomicU64::new(0),
                acknowledgement: AtomicU64::new(0),
                padding: [0; 112],
            },
        }
    }
}
const _: () = {
    let mut index = 0;
    while index < WORKER_BIT_NAMES.len() {
        assert!(WORKER_BIT_NAMES[index].0 <= u32::MAX as u64);
        index += 1;
    }
    assert!(std::mem::size_of::<Doorbell>() == 128);
    assert!(std::mem::align_of::<Doorbell>() == 128);
    assert!(std::mem::offset_of!(Doorbell, tail) == 0);
    assert!(std::mem::offset_of!(Doorbell, worker_bits) == 8);
    assert!(std::mem::size_of::<HeadLine>() == 128);
    assert!(std::mem::align_of::<HeadLine>() == 128);
    assert!(std::mem::size_of::<ControlLine>() == 128);
    assert!(std::mem::align_of::<ControlLine>() == 128);
    assert!(std::mem::offset_of!(ControlLine, command) == 0);
    assert!(std::mem::offset_of!(ControlLine, acknowledgement) == 8);
    assert!(std::mem::size_of::<UiLines>() == 384);
    assert!(std::mem::align_of::<UiLines>() == 128);
    assert!(std::mem::offset_of!(UiLines, doorbell) == 0);
    assert!(std::mem::offset_of!(UiLines, head) == 128);
    assert!(std::mem::offset_of!(UiLines, control) == 256);
};

static REQUESTED: AtomicBool = AtomicBool::new(false);
// Signal transport outlives collection readiness: a late same-size envelope
// must still be recognized after UI acknowledged and collected the result.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
static TERMINAL_REQUESTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TASK_NAME: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Static publication identity follows a worker scope, including its existing
/// waking callback. It carries no user payload and cannot cross threads.
pub(crate) struct TaskContext {
    previous: Option<&'static str>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub(crate) fn task_context(name: &'static str) -> TaskContext {
    TaskContext {
        previous: TASK_NAME.with(|slot| slot.replace(Some(name))),
        _thread: std::marker::PhantomData,
    }
}

impl Drop for TaskContext {
    fn drop(&mut self) {
        TASK_NAME.with(|slot| slot.set(self.previous));
    }
}

const ORIGINS: [Origin; 12] = [
    Origin::Startup,
    Origin::Key,
    Origin::Mouse,
    Origin::Wheel,
    Origin::Resize,
    Origin::Focus,
    Origin::Paste,
    Origin::Timer,
    Origin::File,
    Origin::Socket,
    Origin::Worker,
    Origin::AsyncPreview,
];

struct PendingOrigins([AtomicU64; ORIGINS.len()]);
impl PendingOrigins {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; ORIGINS.len()])
    }
    fn replace(&self, origin: Origin, id: EventId) -> Option<EventId> {
        let index = match origin {
            Origin::Startup => 0,
            Origin::Key => 1,
            Origin::Mouse => 2,
            Origin::Wheel => 3,
            Origin::Resize => 4,
            Origin::Focus => 5,
            Origin::Paste => 6,
            Origin::Timer => 7,
            Origin::File => 8,
            Origin::Socket => 9,
            Origin::Worker => 10,
            Origin::AsyncPreview => 11,
        };
        let previous = self.0[index].swap(id.0, Ordering::AcqRel);
        (previous != 0).then_some(EventId(previous))
    }
    fn take(&self) -> OriginEvents<'_> {
        OriginEvents {
            pending: self,
            index: 0,
        }
    }
}
static PENDING_ORIGINS: PendingOrigins = PendingOrigins::new();

fn worker_cause(id: EventId, origin: Origin) -> Option<Record> {
    if origin != Origin::Worker || TASK_NAME.with(std::cell::Cell::get).is_none() {
        return None;
    }
    Some(Record::WorkerCause {
        id,
        initiating: event_trace::current()?,
        command: event_trace::current_command(),
    })
}

/// One latest root per origin; iteration is bounded and borrows only atomics.
pub(crate) struct OriginEvents<'a> {
    pending: &'a PendingOrigins,
    index: usize,
}
impl Iterator for OriginEvents<'_> {
    type Item = (EventId, Origin);
    fn next(&mut self) -> Option<Self::Item> {
        while self.index < ORIGINS.len() {
            let index = self.index;
            self.index += 1;
            let slot = &self.pending.0[index];
            // Most passes have no independent cause. Avoid taking exclusive
            // ownership of an empty slot. A publication racing this load stays
            // queued for the next pass, just as one racing the old empty swap.
            if slot.load(Ordering::Acquire) == 0 {
                continue;
            }
            let id = slot.swap(0, Ordering::AcqRel);
            if id != 0 {
                return Some((EventId(id), ORIGINS[index]));
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(ORIGINS.len() - self.index))
    }
}
impl std::iter::FusedIterator for OriginEvents<'_> {}

/// Capture completion without changing the owner's existing non-waking policy.
/// A coalesced event's original timestamp is retained by its EventStarted record.
pub(crate) fn record_origin(origin: Origin) -> Option<EventId> {
    if !event_trace::enabled() {
        return None;
    }
    let id = event_trace::new_event_id();
    let at = Instant::now();
    event_trace::emit(Record::EventStarted { id, origin, at });
    if let Some(name) = TASK_NAME.with(std::cell::Cell::get) {
        event_trace::emit(Record::Attribute {
            context: Context::root(id),
            key: "ov.task.name",
            value: event_trace::AttributeValue::Text(name),
        });
    }
    if let Some(parent) = event_trace::current() {
        if let Some(cause) = worker_cause(id, origin) {
            event_trace::emit(cause);
        }
        event_trace::emit(Record::Link {
            context: Context::root(id),
            target: parent,
        });
    }
    if let Some(previous) = PENDING_ORIGINS.replace(origin, id) {
        event_trace::emit(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: previous,
            origin,
            outcome: Outcome::Coalesced,
            started: at,
            ended: at,
            first_response: None,
        });
    }
    Some(id)
}

/// Take typed causes independently of the synthetic SIGWINCH resize envelope.
pub(crate) fn take_origin_events() -> OriginEvents<'static> {
    PENDING_ORIGINS.take()
}

/// A result delivery is transport for an existing causal event, never fresh
/// interaction ingress. Its task spans retain the initiating event identity.
pub(crate) fn result_ready() {
    event_trace::flush();
    published();
}

/// Publication precedes this boundary. Flush trace capture before signalling,
/// so a persistent producer never retains an event's start until its shutdown.
pub(crate) fn request_origin(origin: Origin) {
    let _ = record_origin(origin);
    event_trace::flush();
    let bit = match origin {
        Origin::File => FILE_RESULTS,
        Origin::Socket => CONTROLLER_RESULTS,
        _ => WORKER_RESULTS,
    };
    published_for(bit);
}

/// A named collection owner publishing an ordinary result, never a new root.
pub(crate) fn result_ready_for(bit: u64) {
    event_trace::flush();
    published_for(bit);
}

fn published_for(bit: u64) {
    NotificationContext::capture().publish(bit);
}

/// Notify an owner whose bounded queue carries its own causal envelope.
pub(crate) fn signal_only() {
    REQUESTED.store(true, Ordering::Release);
    signal_transport();
}

fn signal_transport() {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    TERMINAL_REQUESTED.store(true, Ordering::Release);
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    // WASIX signals are observed after a blocking poll returns. A shared event
    // descriptor makes the poll itself readable, without periodic wakeups.
    let _ = crossterm::event::wake();
    #[cfg(unix)]
    // SAFETY: `kill` on this process's own id with a standard signal touches
    // no memory; SIGWINCH is handled by crossterm or ignored before setup.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGWINCH);
    }
}

/// Ordinary producer publication can wake the monitored UI directly. Keep
/// signal_only separate: fatal and hangup callbacks must not access Rust TLS.
fn published() {
    let context = NotificationContext::capture();
    context.publish(context.worker_bit);
}

/// Readiness for the listener-backed UI kernel wait. Taking the synthetic
/// resize still clears this through the existing is_wake admission.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) fn requested() -> bool {
    REQUESTED.load(Ordering::Acquire)
}

/// Whether `input` is the resize a wake produced: a wake is pending and the
/// terminal size has not changed. A real resize to a new size is never
/// taken for a wake. Every resize clears the request, so a wake that
/// crossterm merged into a real resize cannot swallow a later one.
pub(crate) fn is_wake(input: &Event, width: usize, height: usize) -> bool {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    if matches!(input, Event::Resize(..)) {
        let _ = take_terminal_transport();
    }
    take_wake(&REQUESTED, input, width, height)
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) fn take_terminal_transport() -> bool {
    TERMINAL_REQUESTED.swap(false, Ordering::AcqRel)
}

/// Acknowledge before result collection, so a later publication stays ready
/// for the following pass. Channel owners retain their own publication order.
pub(crate) fn begin_collection() {
    REQUESTED.store(false, Ordering::Relaxed);
}

/// Forget a pending wake whose resize a burst of resize events absorbed:
/// the loop runs its pass for that burst anyway.
pub(crate) fn clear() {
    REQUESTED.store(false, Ordering::Release);
}

fn take_wake(requested: &AtomicBool, input: &Event, width: usize, height: usize) -> bool {
    let Event::Resize(w, h) = input else {
        return false;
    };
    requested.swap(false, Ordering::AcqRel) && (*w as usize, *h as usize) == (width, height)
}

/// Requested EAX encoding, captured once. Invalid encodings disable hardware
/// waiting; the terminal listener and ordinary kernel wait remain available.
pub(crate) fn wait_hint(value: Option<&std::ffi::OsStr>) -> Option<u32> {
    let Some(value) = value else {
        return Some(0);
    };
    let value = value.to_str()?;
    if let Some(hex) = value.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).ok()
    } else {
        value.parse().ok()
    }
}

/// AMD's relative timeout counts TSC clocks, not current boost-frequency cycles.
/// Detection and conversion are startup state; the wait loop never reads env.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[derive(Clone, Copy)]
pub(crate) struct MonitoredWait {
    hint: u32,
    ticks_per_second: u64,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
trait WaitBackend {
    fn arm(&mut self, epoch: &AtomicU64);
    fn sleep(&mut self, ticks: u32, hint: u32);
}

/// Predicate checks after arming close publication on either side of MONITORX.
/// A return is only a reason to recheck; it is never an input event or a claim
/// about the hardware's exit cause. The fake backend exercises both race edges.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MonitoredEnd {
    Recheck,
    Store,
    Timeout,
    Spurious,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn monitored_step(
    epoch: &AtomicU64,
    observed: u64,
    mut ready: impl FnMut() -> std::io::Result<bool>,
    backend: &mut impl WaitBackend,
    ticks: u32,
    hint: u32,
) -> std::io::Result<bool> {
    if epoch.load(Ordering::Acquire) != observed {
        return Ok(false);
    }
    backend.arm(epoch);
    if ready()? || epoch.load(Ordering::Acquire) != observed {
        return Ok(false);
    }
    backend.sleep(ticks, hint);
    Ok(true)
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl MonitoredWait {
    pub(crate) fn detect(hint: Option<u32>) -> Option<Self> {
        #[cfg(all(test, target_os = "linux"))]
        crate::cli::startup_audit::check("MWAITX detection");
        let hint = hint?;
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{__cpuid, _mm_lfence, _rdtsc};
            // CPUID is a baseline x86-64 operation.
            let (basic, extended, vendor, features, power) = {
                let vendor = __cpuid(0);
                let extended = __cpuid(0x8000_0000).eax;
                if extended < 0x8000_0007 {
                    return None;
                }
                (
                    vendor.eax,
                    extended,
                    [vendor.ebx, vendor.edx, vendor.ecx],
                    __cpuid(0x8000_0001).ecx,
                    __cpuid(0x8000_0007).edx,
                )
            };
            if !Self::supported(extended, vendor, features, power) {
                return None;
            }
            if basic < 5 {
                return None;
            }
            let granule = __cpuid(5);
            if !Self::monitor_geometry(granule.eax & 0xffff, granule.ebx & 0xffff) {
                return None;
            }
            let enumerated = if basic >= 0x15 {
                let ratio = __cpuid(0x15);
                (ratio.eax != 0 && ratio.ebx != 0 && ratio.ecx != 0)
                    .then(|| u64::from(ratio.ecx) * u64::from(ratio.ebx) / u64::from(ratio.eax))
            } else {
                None
            };
            let ticks_per_second = enumerated.unwrap_or_else(|| {
                // A single sleeping sample replaces asg's busy calibration.
                // Instant brackets TSC, conservatively shortening the timer by
                // the clock-read overhead. Scheduling delay is in both clocks.
                let start = Instant::now();
                // SAFETY: LFENCE and RDTSC are baseline x86-64 instructions.
                let before = unsafe {
                    _mm_lfence();
                    _rdtsc()
                };
                std::thread::sleep(std::time::Duration::from_millis(1));
                // SAFETY: same baseline instructions, after the sleeping sample.
                let after = unsafe {
                    _mm_lfence();
                    _rdtsc()
                };
                let nanos = start.elapsed().as_nanos();
                (u128::from(after.saturating_sub(before)) * 1_000_000_000 / nanos.max(1))
                    .min(u128::from(u64::MAX)) as u64
            });
            if !(1_000_000..=20_000_000_000).contains(&ticks_per_second) {
                return None;
            }
            Some(Self {
                hint,
                ticks_per_second,
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = hint;
            None
        }
    }

    #[cfg(any(target_arch = "x86_64", test))]
    fn supported(extended: u32, vendor: [u32; 3], features: u32, power: u32) -> bool {
        extended >= 0x8000_0007
            && vendor
                == [
                    u32::from_le_bytes(*b"Auth"),
                    u32::from_le_bytes(*b"enti"),
                    u32::from_le_bytes(*b"cAMD"),
                ]
            && features & (1 << 29) != 0
            && power & (1 << 8) != 0
    }

    #[cfg(any(target_arch = "x86_64", test))]
    fn monitor_geometry(minimum: u32, maximum: u32) -> bool {
        minimum == maximum && minimum.is_power_of_two() && (16..=128).contains(&minimum)
    }

    fn ticks(self, duration: std::time::Duration) -> u32 {
        (duration
            .as_nanos()
            .saturating_mul(u128::from(self.ticks_per_second))
            / 1_000_000_000)
            .clamp(1, u128::from(u32::MAX)) as u32
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl WaitBackend for MonitoredWait {
    fn arm(&mut self, epoch: &AtomicU64) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: instances are created only after CPUID advertises MONITORX.
        // The borrowed epoch has stable storage through the wait. No nomem:
        // publication loads must not move across the monitor/recheck boundary.
        unsafe {
            std::arch::asm!("monitorx", in("rax") epoch as *const AtomicU64,
            in("rcx") 0u64, in("rdx") 0u64, options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = epoch;
            unreachable!("unsupported monitored wait");
        }
    }
    fn sleep(&mut self, ticks: u32, hint: u32) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: CPUID gates construction. ECX enables the bounded EBX timer;
        // xchg preserves LLVM's reserved RBX. All memory effects stay ordered.
        unsafe {
            std::arch::asm!("xchg rbx, {timer}", "mwaitx", "xchg rbx, {timer}",
            timer = inout(reg) u64::from(ticks) => _, in("rax") u64::from(hint),
            in("rcx") 2u64, options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (ticks, hint);
            unreachable!("unsupported monitored wait");
        }
    }
}

/// Notification ownership follows worker jobs, including nested jobs. This
/// thread-local scope is transport, never an interaction payload or command.
#[derive(Clone, Default)]
pub(crate) struct NotificationContext {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    notifier: Option<std::sync::Arc<UiNotifier>>,
    session: Option<std::sync::Arc<NotificationSession>>,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    generation: u64,
    worker_bit: u64,
}
struct NotificationSession {
    ui: std::thread::ThreadId,
    retry: AtomicBool,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    generation: AtomicU64,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    active: std::sync::Mutex<std::sync::Weak<UiNotifier>>,
}
impl NotificationSession {
    fn new() -> Self {
        Self {
            ui: std::thread::current().id(),
            retry: AtomicBool::new(false),
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            generation: AtomicU64::new(0),
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            active: std::sync::Mutex::new(std::sync::Weak::new()),
        }
    }
}
thread_local! {
    static NOTIFICATION: std::cell::RefCell<NotificationContext> =
        const { std::cell::RefCell::new(NotificationContext {
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            notifier: None,
            session: None,
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            generation: 0,
            worker_bit: WORKER_RESULTS,
        }) };
}
impl NotificationContext {
    pub(crate) fn for_worker(mut self, bit: u64) -> Self {
        self.worker_bit = bit;
        self
    }
    pub(crate) fn capture() -> Self {
        NOTIFICATION.with(|slot| {
            let mut context = slot.borrow_mut();
            context
                .session
                .get_or_insert_with(|| std::sync::Arc::new(NotificationSession::new()));
            context.clone()
        })
    }
    pub(crate) fn publish(&self, bit: u64) {
        REQUESTED.store(true, Ordering::Release);
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            let resolved = self.session.as_ref().and_then(|session| {
                if session.generation.load(Ordering::Acquire) == self.generation {
                    if let Some(notifier) = &self.notifier {
                        return Some(std::sync::Arc::clone(notifier));
                    }
                }
                session
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .upgrade()
            });
            if let Some(notifier) = resolved {
                notifier.notify_for(bit);
                return;
            }
        }
        let _ = bit;
        signal_transport();
    }
    pub(crate) fn drained(&self) -> bool {
        if let Some(session) = &self.session {
            if session.ui == std::thread::current().id() {
                session.retry.store(true, Ordering::Release);
                return true;
            }
        }
        false
    }
    pub(crate) fn install(self) -> NotificationScope {
        NotificationScope(NOTIFICATION.with(|slot| slot.replace(self)))
    }
}
pub(crate) fn drain_requested() -> bool {
    NOTIFICATION.with(|slot| {
        slot.borrow()
            .session
            .as_ref()
            .is_some_and(|s| s.retry.load(Ordering::Acquire))
    })
}
pub(crate) fn begin_drain() -> bool {
    NOTIFICATION.with(|slot| {
        slot.borrow()
            .session
            .as_ref()
            .is_some_and(|s| s.retry.swap(false, Ordering::AcqRel))
    })
}
pub(crate) struct NotificationScope(NotificationContext);
impl NotificationScope {
    /// Rebind this producer's transport while retaining the scope's original
    /// restoration point. A request can arrive after terminal startup even
    /// when the persistent producer started before a session existed.
    pub(crate) fn update(&mut self, context: NotificationContext) {
        NOTIFICATION.with(|slot| *slot.borrow_mut() = context);
    }
}
impl Drop for NotificationScope {
    fn drop(&mut self) {
        NOTIFICATION.with(|slot| {
            *slot.borrow_mut() = std::mem::take(&mut self.0);
        });
    }
}

/// Session-owned kernel notification and stable monitored lines for UI.
/// The signal callback writes the same transport as the input listener; worker
/// SIGWINCH notifications therefore reach UI without passing through input.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) struct UiWake {
    pub(crate) notifier: std::sync::Arc<UiNotifier>,
    signal: signal_hook::SigId,
    _scope: NotificationScope,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) struct UiNotifier {
    pub(crate) lines: std::sync::Arc<UiLines>,
    writer: std::os::unix::net::UnixStream,
    // Retain the read end through any in-flight signal callback as well.
    reader: std::os::unix::net::UnixStream,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl UiNotifier {
    /// Low 32 bits name owners, high 32 bits count publications until the
    /// single per-wake swap. A zero owner bit still leaves the word ready.
    /// The socket latch also preserves readiness across count wrap and queries.
    /// Called after publication. Only atomics and a nonblocking write, including
    /// when invoked by the registered signal handler. No terminal decoder lock.
    pub(crate) fn notify_for(&self, bit: u64) {
        debug_assert_eq!(bit >> 32, 0, "owner names occupy the low worker word");
        self.lines
            .doorbell
            .worker_bits
            .fetch_or(bit, Ordering::Release);
        self.lines
            .doorbell
            .worker_bits
            .fetch_add(1 << 32, Ordering::Release);
        self.notify_input();
    }
    /// Listener publication already stored tail. No input-side RMW.
    pub(crate) fn notify_input(&self) {
        use std::os::fd::AsRawFd;
        let byte = 1u8;
        loop {
            // SAFETY: the Arc retains this open nonblocking descriptor and the
            // one-byte source for the call. write(2) is async-signal-safe.
            if unsafe { libc::write(self.writer.as_raw_fd(), (&byte as *const u8).cast(), 1) } >= 0
            {
                break;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                // WouldBlock coalesces with the notification already readable.
                break;
            }
        }
    }

    pub(crate) fn tail(&self) -> u64 {
        self.lines.doorbell.tail.load(Ordering::Acquire)
    }
    pub(crate) fn worker_word(&self) -> u64 {
        self.lines.doorbell.worker_bits.load(Ordering::Acquire)
    }
    pub(crate) fn worker_bits(&self) -> u64 {
        self.worker_word() & u64::from(u32::MAX)
    }
    pub(crate) fn publications(&self) -> u64 {
        self.worker_word() >> 32
    }
    pub(crate) fn take_worker_word(&self) -> u64 {
        self.lines.doorbell.worker_bits.swap(0, Ordering::AcqRel)
    }
    #[cfg(test)]
    pub(crate) fn take_worker_bits(&self) -> u64 {
        self.take_worker_word() & u64::from(u32::MAX)
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl UiWake {
    pub(crate) fn new() -> std::io::Result<Self> {
        let context = NotificationContext::capture();
        let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let notifier = std::sync::Arc::new(UiNotifier {
            lines: std::sync::Arc::new(UiLines::new()),
            writer,
            reader,
        });
        let session = context
            .session
            .expect("capture establishes a session token");
        let generation = {
            let mut active = session
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *active = std::sync::Arc::downgrade(&notifier);
            session
                .generation
                .fetch_add(1, Ordering::Release)
                .wrapping_add(1)
        };
        let callback = std::sync::Arc::clone(&notifier);
        // SAFETY: callback only publishes atomic worker bits and writes to an
        // already-open nonblocking socket. Its Arc retains the descriptor.
        let signal = unsafe {
            signal_hook::low_level::register(libc::SIGWINCH, move || {
                if requested() || TERMINAL_REQUESTED.load(Ordering::Acquire) {
                    callback.notify_for(TERMINAL_CAUSE);
                }
            })?
        };
        let scope = NotificationContext {
            notifier: Some(std::sync::Arc::clone(&notifier)),
            session: Some(session),
            generation,
            worker_bit: WORKER_RESULTS,
        }
        .install();
        Ok(Self {
            notifier,
            signal,
            _scope: scope,
        })
    }

    pub(crate) fn monitored_wait(
        &self,
        observed: u64,
        timeout: std::time::Duration,
        mut hardware: MonitoredWait,
        ready: impl FnMut() -> std::io::Result<bool>,
    ) -> std::io::Result<(MonitoredEnd, Instant)> {
        let ticks = hardware.ticks(timeout);
        let hint = hardware.hint;
        let deadline = Instant::now() + timeout;
        let publications = self.notifier.publications();
        let slept = monitored_step(
            &self.notifier.lines.doorbell.tail,
            observed,
            ready,
            &mut hardware,
            ticks,
            hint,
        )?;
        let woke = Instant::now();
        let end = if !slept {
            MonitoredEnd::Recheck
        } else if self.notifier.tail() != observed || self.notifier.publications() != publications {
            MonitoredEnd::Store
        } else if woke >= deadline {
            MonitoredEnd::Timeout
        } else {
            MonitoredEnd::Spurious
        };
        Ok((end, woke))
    }

    pub(crate) fn poll(&self, timeout: std::time::Duration) -> std::io::Result<bool> {
        use std::os::fd::AsRawFd;
        let started = Instant::now();
        loop {
            let left = timeout.saturating_sub(started.elapsed());
            let millis = left.as_nanos().div_ceil(1_000_000);
            let mut fd = libc::pollfd {
                fd: self.notifier.reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid, owned poll descriptor for this call.
            let result = unsafe { libc::poll(&mut fd, 1, millis.min(i32::MAX as u128) as i32) };
            if result >= 0 {
                return Ok(result > 0);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
            if started.elapsed() >= timeout {
                return Ok(false);
            }
        }
    }

    /// Consume one bounded batch; surplus notifications remain ready. The
    /// queue is checked again afterward, closing publication/drain races.
    pub(crate) fn consume(&self) -> std::io::Result<bool> {
        use std::io::Read;
        let mut reader = &self.notifier.reader;
        let mut bytes = [0u8; 1024];
        match reader.read(&mut bytes) {
            Ok(count) => Ok(count != 0),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl Drop for UiWake {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_capture_defaults_to_c1_and_invalid_values_keep_kernel_wait() {
        use std::ffi::OsStr;
        assert_eq!(wait_hint(None), Some(0));
        for (text, expected) in [
            ("0x00", Some(0)),
            ("0xf0", Some(240)),
            ("240", Some(240)),
            ("0x01", Some(1)),
            ("-1", None),
            ("4294967296", None),
            ("oops", None),
        ] {
            assert_eq!(wait_hint(Some(OsStr::new(text))), expected);
        }
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn feature_gate_rejects_missing_instructions_and_noninvariant_tsc() {
        let amd = [
            u32::from_le_bytes(*b"Auth"),
            u32::from_le_bytes(*b"enti"),
            u32::from_le_bytes(*b"cAMD"),
        ];
        assert!(MonitoredWait::supported(0x8000_0007, amd, 1 << 29, 1 << 8));
        assert!(!MonitoredWait::supported(0x8000_0000, amd, 1 << 29, 1 << 8));
        assert!(!MonitoredWait::supported(0x8000_0007, amd, 0, 1 << 8));
        assert!(!MonitoredWait::supported(0x8000_0007, amd, 1 << 29, 0));
        assert!(!MonitoredWait::supported(
            0x8000_0007,
            [0; 3],
            1 << 29,
            1 << 8
        ));
        assert!(MonitoredWait::monitor_geometry(64, 64));
        assert!(MonitoredWait::monitor_geometry(128, 128));
        for (minimum, maximum) in [(0, 0), (8, 8), (64, 128), (256, 256), (48, 48)] {
            assert!(!MonitoredWait::monitor_geometry(minimum, maximum));
        }
        let wait = MonitoredWait {
            hint: 0,
            ticks_per_second: 2_000_000_000,
        };
        assert_eq!(wait.ticks(std::time::Duration::from_micros(250)), 500_000);
        assert_eq!(wait.ticks(std::time::Duration::from_nanos(1)), 2);
        assert_eq!(wait.ticks(std::time::Duration::from_secs(10)), u32::MAX);
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn publication_before_and_after_arming_never_enters_a_stale_wait() {
        struct Fake<'a> {
            publish_on_arm: bool,
            epoch: &'a AtomicU64,
            arms: usize,
            sleeps: usize,
        }
        impl WaitBackend for Fake<'_> {
            fn arm(&mut self, epoch: &AtomicU64) {
                assert!(std::ptr::eq(epoch, self.epoch));
                self.arms += 1;
                if self.publish_on_arm {
                    self.epoch.fetch_add(1, Ordering::Release);
                }
            }
            fn sleep(&mut self, ticks: u32, hint: u32) {
                assert_eq!((ticks, hint), (123, 0xf0));
                self.sleeps += 1;
            }
        }
        for stage in 0..5 {
            let epoch = AtomicU64::new(0);
            let observed = epoch.load(Ordering::Acquire);
            if stage == 0 {
                epoch.fetch_add(1, Ordering::Release);
            }
            let mut fake = Fake {
                publish_on_arm: stage == 1,
                epoch: &epoch,
                arms: 0,
                sleeps: 0,
            };
            monitored_step(
                &epoch,
                observed,
                || {
                    if stage == 2 {
                        epoch.fetch_add(1, Ordering::Release);
                    }
                    Ok(stage == 3)
                },
                &mut fake,
                123,
                0xf0,
            )
            .unwrap();
            assert_eq!(fake.arms, usize::from(stage != 0));
            assert_eq!(fake.sleeps, usize::from(stage == 4));
            if stage == 4 {
                assert_eq!(epoch.load(Ordering::Acquire), observed);
            }
        }
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn delayed_hint_clear_cannot_override_authoritative_post_arm_readiness() {
        struct DelayedClear<'a> {
            bits: &'a AtomicU64,
            committed: &'a AtomicBool,
            publish_on_arm: bool,
            slept: bool,
        }
        impl WaitBackend for DelayedClear<'_> {
            fn arm(&mut self, _: &AtomicU64) {
                if self.publish_on_arm {
                    self.committed.store(true, Ordering::Release);
                    self.bits.fetch_or(WORKER_RESULTS, Ordering::Release);
                }
                // Model an old collection clear delayed until after a new
                // publication. The transport word alone cannot prove empty.
                self.bits.store(0, Ordering::Relaxed);
            }
            fn sleep(&mut self, _: u32, _: u32) {
                self.slept = true;
            }
        }
        for during_arm in [false, true] {
            let tail = AtomicU64::new(0);
            let bits = AtomicU64::new(0);
            let committed = AtomicBool::new(false);
            if !during_arm {
                committed.store(true, Ordering::Release);
                bits.fetch_or(WORKER_RESULTS, Ordering::Release);
            }
            let mut backend = DelayedClear {
                bits: &bits,
                committed: &committed,
                publish_on_arm: during_arm,
                slept: false,
            };
            monitored_step(
                &tail,
                0,
                || Ok(committed.load(Ordering::Acquire)),
                &mut backend,
                1,
                0,
            )
            .unwrap();
            assert_eq!(bits.load(Ordering::Acquire), 0);
            assert!(!backend.slept);
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        not(all(target_os = "wasi", target_vendor = "wasmer"))
    ))]
    #[test]
    fn native_wait_returns_on_publication_and_bounded_timeout() {
        let Some(mut hardware) = MonitoredWait::detect(Some(0)) else {
            return;
        };
        let epoch = std::sync::Arc::new(AtomicU64::new(0));
        let go = std::sync::Arc::new(AtomicBool::new(false));
        let value = std::sync::Arc::new(AtomicU64::new(0));
        // A timeout is a recheck, with no fabricated publication.
        monitored_step(&epoch, 0, || Ok(false), &mut hardware, 1, 0).unwrap();
        assert_eq!(epoch.load(Ordering::Acquire), 0);
        let (sender_epoch, sender_go, sender_value) = (epoch.clone(), go.clone(), value.clone());
        let job = crate::worker::WorkerJob::spawn("Native wait publication", move |permit| {
            while !sender_go.load(Ordering::Acquire) {
                if permit.cancelled() {
                    return Err("cancelled".into());
                }
                std::thread::yield_now();
            }
            sender_value.store(42, Ordering::Relaxed);
            sender_epoch.fetch_add(1, Ordering::Release);
            Ok(())
        });
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while epoch.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "publication did not reach monitored consumer"
            );
            monitored_step(
                &epoch,
                0,
                || {
                    go.store(true, Ordering::Release);
                    Ok(false)
                },
                &mut hardware,
                100_000,
                0,
            )
            .unwrap();
        }
        assert_eq!(value.load(Ordering::Relaxed), 42);
        job.wait_result().unwrap();
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn warm_monitor_rechecks_and_returns_allocate_nothing() {
        struct Fake;
        impl WaitBackend for Fake {
            fn arm(&mut self, _: &AtomicU64) {}
            fn sleep(&mut self, _: u32, _: u32) {}
        }
        let epoch = AtomicU64::new(0);
        let mut backend = Fake;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                monitored_step(&epoch, 0, || Ok(false), &mut backend, 1, 0).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn worker_and_nested_worker_publish_directly_to_the_session_doorbell() {
        let wake = UiWake::new().unwrap();
        let expected = std::sync::Arc::clone(&wake.notifier);
        let before = expected.worker_bits();
        let job = crate::worker::WorkerJob::spawn("Epoch parent", move |_| {
            let capture = NotificationContext::capture();
            assert!(std::sync::Arc::ptr_eq(
                capture.notifier.as_ref().unwrap(),
                &expected
            ));
            let child = crate::worker::WorkerJob::spawn("Epoch child", move |_| {
                let capture = NotificationContext::capture();
                assert!(std::sync::Arc::ptr_eq(
                    capture.notifier.as_ref().unwrap(),
                    &expected
                ));
                // No SIGWINCH or listener is involved in this publication.
                published();
                Ok(())
            });
            child.wait_result()
        });
        job.wait_result().unwrap();
        assert!(wake.notifier.worker_bits() > before);
        assert!(wake.poll(std::time::Duration::ZERO).unwrap());
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn session_notification_retains_publication_and_isolates_monitored_line() {
        use std::time::Duration;
        let wake = UiWake::new().unwrap();
        assert_eq!(std::mem::size_of::<UiLines>(), 384);
        let epoch_line = std::ptr::addr_of!(wake.notifier.lines.doorbell) as usize / 128;
        assert_ne!(
            epoch_line,
            std::ptr::addr_of!(wake.notifier.writer) as usize / 128
        );
        assert_ne!(
            epoch_line,
            std::ptr::addr_of!(wake.notifier.reader) as usize / 128
        );
        let before = wake.notifier.worker_bits();
        wake.notifier.notify_for(WORKER_RESULTS);
        assert!(wake.poll(Duration::ZERO).unwrap());
        assert!(wake.notifier.worker_bits() > before);
        wake.consume().unwrap();
        // Another publication after drain must retain a kernel wake as well.
        wake.notifier.notify_for(WORKER_RESULTS);
        assert!(wake.poll(Duration::ZERO).unwrap());
    }

    #[test]
    fn only_task_scoped_worker_publication_has_command_cause_without_allocating() {
        let initiating = Context::root(event_trace::new_event_id());
        let _context = event_trace::context_guard(initiating);
        let command = event_trace::CommandIdentity {
            namespace: &["core"],
            mode: Some("directory"),
            name: "search-self-insert",
        };
        let _command = event_trace::command_guard(Some(command));
        let id = event_trace::new_event_id();
        assert!(worker_cause(id, Origin::Worker).is_none());
        let _task = task_context("entry-query");
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            assert!(
                matches!(worker_cause(id, Origin::Worker), Some(Record::WorkerCause {
                id: actual, initiating: parent, command: Some(actual_command)
            }) if actual == id && parent == initiating && actual_command == command)
            );
            assert!(worker_cause(id, Origin::File).is_none());
            let _independent = event_trace::without_context();
            assert!(worker_cause(id, Origin::Worker).is_none());
        });
        assert_eq!(allocations, 0);
        let _different = event_trace::context_guard(Context::root(event_trace::new_event_id()));
        assert!(matches!(
            worker_cause(id, Origin::Worker),
            Some(Record::WorkerCause { command: None, .. })
        ));
    }

    #[test]
    fn worker_publication_label_is_thread_local_nested_and_zero_alloc() {
        assert_eq!(TASK_NAME.with(std::cell::Cell::get), None);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            let _outer = task_context("query");
            assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("query"));
            {
                let _inner = task_context("projection");
                assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("projection"));
            }
            assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("query"));
        });
        assert_eq!(allocations, 0);
        assert_eq!(TASK_NAME.with(std::cell::Cell::get), None);
    }

    #[test]
    fn typed_origins_coalesce_independently_and_take_without_allocations() {
        let pending = PendingOrigins::new();
        pending.replace(Origin::Key, EventId(1));
        assert!(pending
            .take()
            .all(|(_, origin)| origin != Origin::AsyncPreview));
        assert_eq!(pending.replace(Origin::File, EventId(11)), None);
        assert_eq!(pending.replace(Origin::Socket, EventId(12)), None);
        assert_eq!(
            pending.replace(Origin::File, EventId(13)),
            Some(EventId(11))
        );
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            let mut events = pending.take();
            assert_eq!(events.next(), Some((EventId(13), Origin::File)));
            assert_eq!(events.next(), Some((EventId(12), Origin::Socket)));
            assert_eq!(events.next(), None);
            assert_eq!(events.next(), None);
            assert_eq!(pending.take().next(), None);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn concurrent_origin_publication_keeps_each_distinct_cause() {
        let pending = std::sync::Arc::new(PendingOrigins::new());
        std::thread::scope(|scope| {
            for (index, origin) in ORIGINS.into_iter().enumerate() {
                let pending = pending.clone();
                scope.spawn(move || {
                    pending.replace(origin, EventId(index as u64 + 1));
                });
            }
        });
        let mut events = pending.take();
        for (index, origin) in ORIGINS.into_iter().enumerate() {
            assert_eq!(events.next(), Some((EventId(index as u64 + 1), origin)));
        }
        assert_eq!(events.next(), None);
    }

    #[test]
    fn publication_after_an_empty_scan_remains_for_the_next_pass() {
        let pending = PendingOrigins::new();
        let mut empty = pending.take();
        assert_eq!(empty.next(), None);
        pending.replace(Origin::Worker, EventId(42));
        assert_eq!(empty.next(), None, "the completed iterator stays fused");
        assert_eq!(pending.take().next(), Some((EventId(42), Origin::Worker)));
        assert_eq!(pending.take().next(), None);
    }

    #[test]
    fn concurrent_scans_keep_each_producers_final_publication() {
        const PUBLICATIONS: u64 = 256;
        let pending = PendingOrigins::new();
        let done = std::sync::atomic::AtomicUsize::new(0);
        let mut seen = [0; ORIGINS.len()];
        std::thread::scope(|scope| {
            for (index, origin) in ORIGINS.into_iter().enumerate() {
                let pending = &pending;
                let done = &done;
                scope.spawn(move || {
                    for sequence in 1..=PUBLICATIONS {
                        pending.replace(origin, EventId(index as u64 * PUBLICATIONS + sequence));
                        std::thread::yield_now();
                    }
                    done.fetch_add(1, Ordering::AcqRel);
                });
            }
            loop {
                // Once every producer is done, this final fresh scan must find
                // any last publication missed while an earlier scan passed it.
                let finished = done.load(Ordering::Acquire) == ORIGINS.len();
                for (id, origin) in pending.take() {
                    let index = ORIGINS.iter().position(|value| *value == origin).unwrap();
                    seen[index] = seen[index].max(id.0);
                }
                if finished {
                    break;
                }
                std::thread::yield_now();
            }
        });
        for (index, id) in seen.into_iter().enumerate() {
            assert_eq!(id, (index as u64 + 1) * PUBLICATIONS);
        }
        assert_eq!(pending.take().next(), None);
    }

    #[test]
    fn only_a_same_size_resize_after_a_request_is_a_wake() {
        let requested = AtomicBool::new(false);
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(!take_wake(&requested, &Event::FocusGained, 80, 24));
        // A real resize that carried the wake clears it: the next resize at
        // the same size is a real one again.
        assert!(!take_wake(&requested, &Event::Resize(100, 24), 80, 24));
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        // One request wakes the loop once.
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
    }
}
