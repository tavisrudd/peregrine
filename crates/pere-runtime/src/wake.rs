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
pub const SOURCE_RESULTS: u64 = 1 << 1;
pub const WORKER_RESULTS: u64 = 1 << 2;
pub const EXTERNAL_NOTICES: u64 = 1 << 3;
pub const FILE_RESULTS: u64 = 1 << 4;
pub const MODE_RESULTS: u64 = 1 << 5;
pub const COLLECTOR_RESULTS: u64 = 1 << 6;
pub const CONTROLLER_RESULTS: u64 = 1 << 7;
pub const PANIC_NOTICES: u64 = 1 << 8;
pub const LOG_RESULTS: u64 = 1 << 9;
pub const TERMINAL_CAUSE: u64 = 1 << 31;

/// Names are data shared by cold interaction and slow-frame reports.
pub const WORKER_BIT_NAMES: &[(u64, &str)] = &[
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
pub struct Doorbell {
    pub tail: AtomicU64,
    pub worker_bits: AtomicU64,
    padding: [u8; 112],
}
impl Doorbell {
    pub(crate) const fn new() -> Self {
        Self {
            tail: AtomicU64::new(0),
            worker_bits: AtomicU64::new(0),
            padding: [0; 112],
        }
    }
}
#[repr(C, align(128))]
pub struct HeadLine {
    pub value: AtomicU64,
    padding: [u8; 120],
}
#[repr(C, align(128))]
pub struct ControlLine {
    pub command: AtomicU64,
    pub acknowledgement: AtomicU64,
    padding: [u8; 112],
}
/// Arc's reference counts precede this aligned object, outside the doorbell's
/// granule. Each cursor has one writer; cold control fields have distinct writers.
#[repr(C, align(128))]
pub struct UiLines {
    pub doorbell: Doorbell,
    pub head: HeadLine,
    pub control: ControlLine,
}
impl Default for UiLines {
    fn default() -> Self {
        Self::new()
    }
}
impl UiLines {
    pub const fn new() -> Self {
        Self {
            doorbell: Doorbell::new(),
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
pub struct TaskContext {
    previous: Option<&'static str>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub fn task_context(name: &'static str) -> TaskContext {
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
pub struct OriginEvents<'a> {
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
pub fn record_origin(origin: Origin) -> Option<EventId> {
    if !event_trace::enabled() {
        return None;
    }
    let id = event_trace::new_event_id();
    let at = Instant::now();
    event_trace::emit(Record::EventStarted { id, origin, at });
    if let Some(name) = TASK_NAME.with(std::cell::Cell::get) {
        event_trace::emit(Record::Attribute {
            context: Context::root(id),
            key: "pere.task.name",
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
pub fn take_origin_events() -> OriginEvents<'static> {
    PENDING_ORIGINS.take()
}

/// A result delivery is transport for an existing causal event, never fresh
/// interaction ingress. Its task spans retain the initiating event identity.
pub fn result_ready() {
    event_trace::flush();
    published();
}

/// Publication precedes this boundary. Flush trace capture before signalling,
/// so a persistent producer never retains an event's start until its shutdown.
pub fn request_origin(origin: Origin) {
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
pub fn result_ready_for(bit: u64) {
    event_trace::flush();
    published_for(bit);
}

fn published_for(bit: u64) {
    NotificationContext::capture().publish(bit);
}

/// Notify an owner whose bounded queue carries its own causal envelope.
pub fn signal_only() {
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
    {
        #[cfg(any(test, feature = "test-support"))]
        if !test_signals::deliver() {
            return;
        }
        // Both backends call only getpid and kill, which are signal-safe.
        let _ = rustix::process::kill_process(
            rustix::process::getpid(),
            rustix::process::Signal::WINCH,
        );
    }
}

/// Marks this process as the viewer, which raises its own SIGWINCH fallback.
/// Builds with test hooks (the `test-support` feature, which a test build of
/// the application unifies into the `pere` binary it runs) otherwise withhold
/// it; in every other build this does nothing.
pub fn deliver_own_signals() {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    test_signals::deliver_in_this_process();
}

/// Parallel tests share one process, and every live `UiWake` and input
/// listener answers any SIGWINCH. A fallback in one test would therefore wake
/// every other test's owner. Builds with test hooks withhold the process
/// signal and count it on the sending thread; only a child process running
/// one test alone (`run_isolated`, or a child that opts in) and the viewer
/// itself ([`deliver_own_signals`]) deliver it. The request flags above are
/// still set, exactly as in production.
#[cfg(any(test, feature = "test-support"))]
pub mod test_signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    static DELIVER: AtomicBool = AtomicBool::new(false);
    thread_local! {
        // Const-initialized with no destructor: safe to touch from the
        // fatal-signal callbacks that also reach `signal_only`.
        static WITHHELD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// Only for a process that runs one test alone.
    pub fn deliver_in_this_process() {
        DELIVER.store(true, Ordering::Release);
    }

    pub(super) fn deliver() -> bool {
        if DELIVER.load(Ordering::Acquire) {
            return true;
        }
        WITHHELD.with(|count| count.set(count.get() + 1));
        false
    }

    /// Fallback signals this thread withheld.
    pub fn withheld() -> u64 {
        WITHHELD.with(std::cell::Cell::get)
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
pub fn requested() -> bool {
    REQUESTED.load(Ordering::Acquire)
}

/// Whether `input` is the resize a wake produced: a wake is pending and the
/// terminal size has not changed. A real resize to a new size is never
/// taken for a wake. Every resize clears the request, so a wake that
/// crossterm merged into a real resize cannot swallow a later one.
pub fn is_wake(input: &Event, width: usize, height: usize) -> bool {
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    if matches!(input, Event::Resize(..)) {
        let _ = take_terminal_transport();
    }
    take_wake(&REQUESTED, input, width, height)
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub fn take_terminal_transport() -> bool {
    TERMINAL_REQUESTED.swap(false, Ordering::AcqRel)
}

/// Acknowledge before result collection, so a later publication stays ready
/// for the following pass. Channel owners retain their own publication order.
pub fn begin_collection() {
    REQUESTED.store(false, Ordering::Relaxed);
}

/// Forget a pending wake whose resize a burst of resize events absorbed:
/// the loop runs its pass for that burst anyway.
pub fn clear() {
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
pub fn wait_hint(value: Option<&std::ffi::OsStr>) -> Option<u32> {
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
pub struct MonitoredWait {
    hint: u32,
    ticks_per_second: u64,
    instructions: Instructions,
}

/// Which hardware wait a detected backend executes. Plain data on every
/// platform, so window length and power policy are testable on any host; only
/// the instructions themselves are platform-gated.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instructions {
    /// AMD MONITORX and MWAITX with the TSC-relative timer.
    // Constructed only by x86-64 detection; other hosts build it in tests.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    Mwaitx,
    /// Apple Silicon: an exclusive pair load of the doorbell, then WFE (or
    /// WFET with the slice deadline when `wfxt`), looped to the deadline.
    // Constructed only by Apple aarch64 detection; other hosts build it in
    // tests of the window and power policy.
    #[cfg_attr(
        not(all(target_arch = "aarch64", target_vendor = "apple")),
        allow(dead_code)
    )]
    Wfe { wfxt: bool },
}

/// Whether a backend may run before the platform's power state is known.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerRule {
    /// The wait is used whenever it was detected.
    Always,
    /// The wait is used on mains and on battery, but not in Low Power Mode;
    /// until the startup read answers, the kernel wait stands in.
    OutsideLowPower,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl PowerRule {
    /// Whether the hardware wait may run given the startup power answer,
    /// `None` while it is pending or when it failed.
    pub fn permits(self, answer: Option<PowerState>) -> bool {
        match self {
            Self::Always => true,
            Self::OutsideLowPower => answer.is_some_and(PowerState::permits_hardware_wait),
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl Instructions {
    /// How long keyboard or mouse input keeps the monitored wait in use,
    /// given the startup power answer (`None` while pending or failed).
    /// WFE holds the performance cluster at its top clock, so its window is
    /// shorter: one second on mains, 500 ms on battery (window plan,
    /// `decision-darwin-wait`). This is the one place the lengths live.
    pub fn window(self, answer: Option<PowerState>) -> std::time::Duration {
        match self {
            Self::Mwaitx => std::time::Duration::from_secs(3),
            Self::Wfe { .. } => match answer {
                Some(state) if state.source == PowerSource::Battery => {
                    std::time::Duration::from_millis(500)
                }
                _ => std::time::Duration::from_secs(1),
            },
        }
    }
    pub fn power_rule(self) -> PowerRule {
        match self {
            Self::Mwaitx => PowerRule::Always,
            Self::Wfe { .. } => PowerRule::OutsideLowPower,
        }
    }
    /// The startup description of the input wait on this host.
    pub fn description(self) -> &'static str {
        match self {
            Self::Mwaitx => "Input wait: unpinned MWAITX; 3 s active window, 250 us maximum slices",
            Self::Wfe { wfxt: false } => {
                "Input wait: WFE outside Low Power Mode; 1 s active window on mains, 500 ms on battery, 250 us maximum slices"
            }
            Self::Wfe { wfxt: true } => {
                "Input wait: WFET outside Low Power Mode; 1 s active window on mains, 500 ms on battery, 250 us maximum slices"
            }
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
mod darwin;
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub use darwin::{PowerSource, PowerState, read_power_state};

/// A backend's wait reads the whole doorbell: the tail and the worker word
/// share its line, so a store to either ends the wait.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
trait WaitBackend {
    fn arm(&mut self, doorbell: &Doorbell);
    fn sleep(&mut self, ticks: u32, hint: u32);
}

/// Predicate checks after arming close publication on either side of MONITORX.
/// A return is only a reason to recheck; it is never an input event or a claim
/// about the hardware's exit cause. The fake backend exercises both race edges.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitoredEnd {
    Recheck,
    Store,
    Timeout,
    Spurious,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn monitored_step(
    doorbell: &Doorbell,
    observed: u64,
    mut ready: impl FnMut() -> std::io::Result<bool>,
    backend: &mut impl WaitBackend,
    ticks: u32,
    hint: u32,
) -> std::io::Result<bool> {
    let epoch = &doorbell.tail;
    if epoch.load(Ordering::Acquire) != observed {
        return Ok(false);
    }
    backend.arm(doorbell);
    if ready()? || epoch.load(Ordering::Acquire) != observed {
        return Ok(false);
    }
    backend.sleep(ticks, hint);
    Ok(true)
}

/// Counts monitored waits for [`UiNotifier::waits_entered`]. The count lands
/// between the post-arm recheck and the sleep; a store to the armed line after
/// it still ends the sleep at once.
#[cfg(all(
    any(test, feature = "test-support"),
    not(all(target_os = "wasi", target_vendor = "wasmer"))
))]
mod test_waits {
    use super::WaitBackend;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) struct Entered<'a, B> {
        pub(super) backend: B,
        pub(super) entered: &'a AtomicU64,
    }

    impl<B: WaitBackend> WaitBackend for Entered<'_, B> {
        fn arm(&mut self, doorbell: &super::Doorbell) {
            self.backend.arm(doorbell);
        }
        fn sleep(&mut self, ticks: u32, hint: u32) {
            self.entered.fetch_add(1, Ordering::Release);
            self.backend.sleep(ticks, hint);
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl MonitoredWait {
    pub fn detect(hint: Option<u32>) -> Option<Self> {
        #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
        crate::startup_audit::check("MWAITX detection");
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
                instructions: Instructions::Mwaitx,
            })
        }
        // The hint has no hardware meaning on ARM; it only enables the wait.
        #[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
        {
            let ticks_per_second = darwin::counter_frequency();
            if !(1_000_000..=20_000_000_000).contains(&ticks_per_second) {
                return None;
            }
            Some(Self {
                hint,
                ticks_per_second,
                instructions: Instructions::Wfe {
                    wfxt: darwin::wfxt(),
                },
            })
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_vendor = "apple")
        )))]
        {
            let _ = hint;
            None
        }
    }

    /// The per-wait backend: the detected instructions themselves on AMD, a
    /// doorbell snapshot plus WFE or WFET on Apple Silicon.
    #[cfg(not(all(target_arch = "aarch64", target_vendor = "apple")))]
    fn backend(self) -> Self {
        self
    }
    #[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
    fn backend(self) -> darwin::Wfe {
        darwin::Wfe::new(matches!(
            self.instructions,
            Instructions::Wfe { wfxt: true }
        ))
    }

    #[cfg(any(target_arch = "x86_64", test, feature = "test-support"))]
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

    #[cfg(any(target_arch = "x86_64", test, feature = "test-support"))]
    fn monitor_geometry(minimum: u32, maximum: u32) -> bool {
        minimum == maximum && minimum.is_power_of_two() && (16..=128).contains(&minimum)
    }

    pub fn instructions(self) -> Instructions {
        self.instructions
    }

    fn ticks(self, duration: std::time::Duration) -> u32 {
        (duration
            .as_nanos()
            .saturating_mul(u128::from(self.ticks_per_second))
            / 1_000_000_000)
            .clamp(1, u128::from(u32::MAX)) as u32
    }
}

#[cfg(not(any(
    all(target_os = "wasi", target_vendor = "wasmer"),
    all(target_arch = "aarch64", target_vendor = "apple")
)))]
impl WaitBackend for MonitoredWait {
    fn arm(&mut self, doorbell: &Doorbell) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: instances are created only after CPUID advertises MONITORX.
        // The borrowed doorbell has stable storage through the wait. No nomem:
        // publication loads must not move across the monitor/recheck boundary.
        unsafe {
            std::arch::asm!("monitorx", in("rax") doorbell as *const Doorbell,
            in("rcx") 0u64, in("rdx") 0u64, options(nostack, preserves_flags));
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = doorbell;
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
pub struct NotificationContext {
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
    pub fn for_worker(mut self, bit: u64) -> Self {
        self.worker_bit = bit;
        self
    }
    pub fn capture() -> Self {
        NOTIFICATION.with(|slot| {
            let mut context = slot.borrow_mut();
            context
                .session
                .get_or_insert_with(|| std::sync::Arc::new(NotificationSession::new()));
            context.clone()
        })
    }
    pub fn publish(&self, bit: u64) {
        REQUESTED.store(true, Ordering::Release);
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            let resolved = self.session.as_ref().and_then(|session| {
                if session.generation.load(Ordering::Acquire) == self.generation
                    && let Some(notifier) = &self.notifier
                {
                    return Some(std::sync::Arc::clone(notifier));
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
    pub fn drained(&self) -> bool {
        if let Some(session) = &self.session
            && session.ui == std::thread::current().id()
        {
            session.retry.store(true, Ordering::Release);
            return true;
        }
        false
    }
    pub fn install(self) -> NotificationScope {
        NotificationScope(NOTIFICATION.with(|slot| slot.replace(self)))
    }
}
pub fn drain_requested() -> bool {
    NOTIFICATION.with(|slot| {
        slot.borrow()
            .session
            .as_ref()
            .is_some_and(|s| s.retry.load(Ordering::Acquire))
    })
}
pub fn begin_drain() -> bool {
    NOTIFICATION.with(|slot| {
        slot.borrow()
            .session
            .as_ref()
            .is_some_and(|s| s.retry.swap(false, Ordering::AcqRel))
    })
}
pub struct NotificationScope(NotificationContext);
impl NotificationScope {
    /// Rebind this producer's transport while retaining the scope's original
    /// restoration point. A request can arrive after terminal startup even
    /// when the persistent producer started before a session existed.
    pub fn update(&mut self, context: NotificationContext) {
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
pub struct UiWake {
    pub notifier: std::sync::Arc<UiNotifier>,
    signal: signal_hook::SigId,
    _scope: NotificationScope,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub struct UiNotifier {
    pub lines: std::sync::Arc<UiLines>,
    writer: std::os::unix::net::UnixStream,
    // Retain the read end through any in-flight signal callback as well.
    reader: std::os::unix::net::UnixStream,
    /// Waits this owner has entered, for tests that must publish only once
    /// the UI is blocked: counted after a monitored wait is armed and
    /// rechecked, and just before each kernel poll, so a publication made
    /// after an observed increment ends that same wait.
    #[cfg(any(test, feature = "test-support"))]
    pub waits_entered: AtomicU64,
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl UiNotifier {
    /// Low 32 bits name owners, high 32 bits count publications until the
    /// single per-wake swap. A zero owner bit still leaves the word ready.
    /// The socket latch also preserves readiness across count wrap and queries.
    /// Called after publication. Only atomics and a nonblocking write, including
    /// when invoked by the registered signal handler. No terminal decoder lock.
    pub fn notify_for(&self, bit: u64) {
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
    pub fn notify_input(&self) {
        crate::platform::notify_socket(&self.writer);
    }

    pub fn tail(&self) -> u64 {
        self.lines.doorbell.tail.load(Ordering::Acquire)
    }
    pub fn worker_word(&self) -> u64 {
        self.lines.doorbell.worker_bits.load(Ordering::Acquire)
    }
    pub fn worker_bits(&self) -> u64 {
        self.worker_word() & u64::from(u32::MAX)
    }
    pub fn publications(&self) -> u64 {
        self.worker_word() >> 32
    }
    pub fn take_worker_word(&self) -> u64 {
        self.lines.doorbell.worker_bits.swap(0, Ordering::AcqRel)
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_worker_bits(&self) -> u64 {
        self.take_worker_word() & u64::from(u32::MAX)
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl UiWake {
    pub fn new() -> std::io::Result<Self> {
        let context = NotificationContext::capture();
        let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        crate::platform::prepare_notification_socket(&writer)?;
        let notifier = std::sync::Arc::new(UiNotifier {
            lines: std::sync::Arc::new(UiLines::new()),
            writer,
            reader,
            #[cfg(any(test, feature = "test-support"))]
            waits_entered: AtomicU64::new(0),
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

    pub fn monitored_wait(
        &self,
        observed: u64,
        timeout: std::time::Duration,
        hardware: MonitoredWait,
        ready: impl FnMut() -> std::io::Result<bool>,
    ) -> std::io::Result<(MonitoredEnd, Instant)> {
        let ticks = hardware.ticks(timeout);
        let hint = hardware.hint;
        #[cfg(not(any(test, feature = "test-support")))]
        let mut backend = hardware.backend();
        #[cfg(any(test, feature = "test-support"))]
        let mut backend = test_waits::Entered {
            backend: hardware.backend(),
            entered: &self.notifier.waits_entered,
        };
        let deadline = Instant::now() + timeout;
        let publications = self.notifier.publications();
        let slept = monitored_step(
            &self.notifier.lines.doorbell,
            observed,
            ready,
            &mut backend,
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

    pub fn poll(&self, timeout: std::time::Duration) -> std::io::Result<bool> {
        use std::os::fd::AsFd;
        let started = Instant::now();
        loop {
            let left = timeout.saturating_sub(started.elapsed());
            let millis = left.as_nanos().div_ceil(1_000_000);
            let mut fd = [crate::platform::poll::Slot::new(
                Some(self.notifier.reader.as_fd()),
                libc::POLLIN,
            )];
            #[cfg(any(test, feature = "test-support"))]
            self.notifier.waits_entered.fetch_add(1, Ordering::Release);
            let error =
                match crate::platform::poll::poll(&mut fd, millis.min(i32::MAX as u128) as i32) {
                    Ok(result) => return Ok(result > 0),
                    Err(error) => error,
                };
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
    pub fn consume(&self) -> std::io::Result<bool> {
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
mod tests;
