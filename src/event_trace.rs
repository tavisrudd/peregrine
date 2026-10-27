//! Process-local causal capture. Event handling only appends Copy records to
//! fixed TLS storage; explicit boundary flushes submit bounded batches without
//! waiting for channel capacity. Aggregation and retention belong to the reader owner.
use serde::Serialize;
use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
    ops::{Deref, DerefMut},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex, OnceLock,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

// All admitted origin groups can contribute several phases in one frame.
// Keep that ordinary bounded cohort within one post-frame TLS publication.
pub(crate) const RECORDS_PER_BATCH: usize = 256;
pub(crate) const MIN_CAPTURE_CAPACITY: usize = 32;
pub(crate) const DEFAULT_CAPTURE_CAPACITY: usize = 256;
pub(crate) const DEFAULT_QUEUED_BATCHES: usize = 64;
pub(crate) const MAX_QUEUED_BATCHES: usize = 1024;
pub(crate) const RECORD_BYTES: usize = std::mem::size_of::<Record>();
// New metadata must fit the existing fixed capture and retained-ring stride.
const _: () = assert!(RECORD_BYTES == 96);
pub(crate) const BATCH_BYTES: usize = std::mem::size_of::<Batch>();
pub(crate) const CAPTURE_BYTES: usize = std::mem::size_of::<Capture>();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct TraceId(pub u128);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct EventId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct SpanId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    AsyncPreview,
    Startup,
    Key,
    Mouse,
    Wheel,
    Resize,
    Focus,
    Paste,
    Timer,
    File,
    Socket,
    Worker,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Presented,
    Coalesced,
    Cancelled,
    NoChange,
    Failed,
    #[serde(rename = "telemetry_dropped")]
    Dropped,
    InputDropped,
}
/// Whether this interaction has exact CPU and switch deltas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UsageCapture {
    NotCaptured,
    Full,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    /// A lone Esc waiting out the decoder's window for the rest of an Alt
    /// key, before the event reaches the UI queue.
    EscapeWait,
    Queue,
    Dispatch,
    Task,
    RenderReady,
    FpsWait,
    Composite,
    Encode,
    Write,
    WorkerTask,
    /// A named step inside other work, such as one part of opening a file;
    /// its name is the `ov.stage.name` attribute.
    Stage,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Milestone {
    TaskComplete,
    RenderStateReady,
    CompositeDone,
    ScreenUpdateReady,
    Flushed,
    FirstResponse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Context {
    pub event_id: EventId,
    pub trace_id: TraceId,
    pub span_id: SpanId,
}
impl Context {
    pub(crate) fn root(event_id: EventId) -> Self {
        Self {
            event_id,
            trace_id: TraceId((u128::from(process_nonce()) << 64) | u128::from(event_id.0)),
            span_id: SpanId(event_id.0),
        }
    }
}
/// Static admitted command identity, copied across worker boundaries without
/// looking up another event or retaining user input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandIdentity {
    pub namespace: &'static [&'static str],
    pub mode: Option<&'static str>,
    pub name: &'static str,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Unset,
    Ok,
    Error,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SpanKind {
    Internal,
}
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum AttributeValue {
    Bool(bool),
    U64(u64),
    Text(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceRole {
    OwnerAtDispatch,
    RequestedDestination,
    Destination,
    PointerTarget,
}

/// A bounded resource snapshot. Long names keep their suffix so the target
/// filename remains visible.
pub(crate) fn resource_record(id: EventId, role: ResourceRole, source: &[u8]) -> Record {
    let kept = source.len().min(64);
    let mut bytes = [0; 64];
    bytes[..kept].copy_from_slice(&source[source.len() - kept..]);
    Record::Resource {
        id,
        role,
        original_len: source.len() as u64,
        bytes,
        truncated: kept < source.len(),
    }
}

/// Bounded unresolved startup intent; it grants no source-position authority.
/// Numeric locations and UTF-8 queries share storage. Keeping this record below
/// the existing event stride avoids enlarging every telemetry ring entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StartupTargetKind {
    File,
    Line,
    SourcePosition,
    Heading,
    Anchor,
    OrgId,
    Search,
}
impl StartupTargetKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Line => "line",
            Self::SourcePosition => "source-position",
            Self::Heading => "heading",
            Self::Anchor => "anchor",
            Self::OrgId => "org-id",
            Self::Search => "search",
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct StartupTarget {
    pub value: [u8; 64],
    pub original_len: u32,
    pub kind: StartupTargetKind,
    pub zoom: bool,
    pub stored_len: u8,
}
impl StartupTarget {
    pub(crate) fn line(self) -> Option<u64> {
        matches!(
            self.kind,
            StartupTargetKind::Line | StartupTargetKind::SourcePosition
        )
        .then(|| u64::from_le_bytes(self.value[..8].try_into().unwrap()))
    }
    pub(crate) fn column(self) -> Option<u64> {
        (self.kind == StartupTargetKind::SourcePosition)
            .then(|| u64::from_le_bytes(self.value[8..16].try_into().unwrap()))
    }
    pub(crate) fn query(&self) -> &str {
        std::str::from_utf8(&self.value[..usize::from(self.stored_len)])
            .expect("startup intent has captured UTF-8 boundaries")
    }
}

/// Autonomous visual transitions remain traceable but are not interactions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventClass {
    Interaction,
    Animation,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PublicationStage {
    InitialContent,
    UpdatedContent,
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PublicationReason {
    Open,
    Query,
    Projection,
    Discovery,
    Refresh,
    Selection,
}

/// Resolution/consumption evidence is independent of command execution/outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputDispositionKind {
    ResolvedCommand,
    Prefix,
    UndefinedSequence,
    Unbound,
    HandledByLegacyHandler,
    Deferred,
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PointerRegion {
    Frame,
    Contents,
    Header,
    Modeline,
    Companion,
    Preview,
    VerticalDivider,
    HorizontalDivider,
    CompanionDivider,
    Link,
    Anchor,
    PreparedAction,
    DirectoryRow,
    Popup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ProcessingBits {
    pub pending: u64,
    pub armed: u64,
    pub collected: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkKind {
    Pending,
    Armed,
    Collected,
}
impl ProcessingBits {
    pub(crate) fn observe(&mut self, kind: WorkKind, mask: u64) {
        let target = match kind {
            WorkKind::Pending => &mut self.pending,
            WorkKind::Armed => &mut self.armed,
            WorkKind::Collected => &mut self.collected,
        };
        *target |= mask;
    }
}

/// UI-owned idle accounting, copied once at admission into the existing trace.
/// Counts are observed exits, not an architectural MWAITX exit-status register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct InputWait {
    pub path: InputWaitPath,
    pub ended: WaitEnd,
    pub cpu: Option<u32>,
    pub placement: &'static str,
    pub event: u64,
    pub worker_bits: u64,
    pub notification_generation: u64,
    pub read_ns: Option<u64>,
    pub publish_ns: Option<u64>,
    pub wake_ns: Option<u64>,
    pub admission_ns: Option<u64>,
    pub monitored: u32,
    pub store: u32,
    pub timeout: u32,
    pub spurious: u32,
    pub recheck: u32,
    pub kernel_expired: u32,
    pub kernel_query: u32,
    pub kernel_unavailable: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct WaitCounts {
    pub path: InputWaitPath,
    pub ended: WaitEnd,
    pub monitored: u32,
    pub store: u32,
    pub timeout: u32,
    pub spurious: u32,
    pub recheck: u32,
    pub kernel_expired: u32,
    pub kernel_query: u32,
    pub kernel_unavailable: u32,
}
impl InputWait {
    pub(crate) fn records(self, id: EventId) -> [Record; 3] {
        [
            Record::InputWait {
                id,
                wait: WaitCounts {
                    path: self.path,
                    ended: self.ended,
                    monitored: self.monitored,
                    store: self.store,
                    timeout: self.timeout,
                    spurious: self.spurious,
                    recheck: self.recheck,
                    kernel_expired: self.kernel_expired,
                    kernel_query: self.kernel_query,
                    kernel_unavailable: self.kernel_unavailable,
                },
            },
            Record::InputDelivery {
                id,
                read_ns: self.read_ns,
                publish_ns: self.publish_ns,
                wake_ns: self.wake_ns,
                admission_ns: self.admission_ns,
            },
            Record::InputWaitState {
                id,
                cpu: self.cpu,
                placement: self.placement,
                worker_bits: self.worker_bits,
                notification_generation: self.notification_generation,
            },
        ]
    }
    pub(crate) fn observe(&mut self, record: Record) {
        match record {
            Record::InputWait { id, wait } => {
                self.event = id.0;
                self.path = wait.path;
                self.ended = wait.ended;
                self.monitored = wait.monitored;
                self.store = wait.store;
                self.timeout = wait.timeout;
                self.spurious = wait.spurious;
                self.recheck = wait.recheck;
                self.kernel_expired = wait.kernel_expired;
                self.kernel_query = wait.kernel_query;
                self.kernel_unavailable = wait.kernel_unavailable;
            }
            Record::InputDelivery {
                read_ns,
                publish_ns,
                wake_ns,
                admission_ns,
                ..
            } => {
                self.read_ns = read_ns;
                self.publish_ns = publish_ns;
                self.wake_ns = wake_ns;
                self.admission_ns = admission_ns;
            }
            Record::InputWaitState {
                cpu,
                placement,
                worker_bits,
                notification_generation,
                ..
            } => {
                self.cpu = cpu;
                self.placement = placement;
                self.worker_bits = worker_bits;
                self.notification_generation = notification_generation;
            }
            _ => (),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitEnd {
    #[default]
    None,
    Store,
    SliceTimeout,
    Spurious,
    Recheck,
    KernelWake,
    KernelTimeout,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputWaitPath {
    #[default]
    Queued,
    Direct,
    Monitored,
    Recheck,
    Expired,
    Query,
    Unavailable,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Record {
    EventStarted {
        id: EventId,
        origin: Origin,
        at: Instant,
    },
    Span {
        id: EventId,
        span: SpanId,
        trace_id: TraceId,
        kind: SpanKind,
        status: Status,
        parent: Option<SpanId>,
        phase: Phase,
        start: Instant,
        end: Instant,
        thread: u32,
    },
    Milestone {
        id: EventId,
        name: Milestone,
        at: Instant,
    },
    /// Evidence for one successful terminal transaction, including unchanged
    /// attempts. This is separate from an interaction's final completion.
    Presentation {
        id: EventId,
        frame: u64,
        serial: u64,
        at: Instant,
        changed: bool,
        rows: u64,
        bytes: u64,
        kept_body_rows: bool,
    },
    Link {
        context: Context,
        target: Context,
    },
    /// A task-scoped publication's proven initiating context and command.
    /// Unlike Link, this never represents pending-event coalescing.
    WorkerCause {
        id: EventId,
        initiating: Context,
        command: Option<CommandIdentity>,
    },
    /// Accepted preview request cause, distinct from worker delivery or coalescing.
    /// Absent ownership emits no cause; the request owner is a separate fixed record.
    PreviewCause {
        id: EventId,
        initiating: Context,
        command: Option<CommandIdentity>,
    },
    PreviewOwner {
        id: EventId,
        frame: u64,
        window: (u32, u32),
    },
    Attribute {
        context: Context,
        key: &'static str,
        value: AttributeValue,
    },
    /// Producer evidence committed with a successful shared frame transaction.
    /// Its causal root may already have completed; this is not another input.
    ResultPublication {
        context: Context,
        stage: PublicationStage,
        reason: PublicationReason,
        generation: u64,
        frame: u64,
        serial: u64,
        at: Instant,
    },
    InputDisposition {
        id: EventId,
        status: InputDispositionKind,
        handler: Option<&'static str>,
    },
    InputMouse {
        id: EventId,
        mouse: crossterm::event::MouseEvent,
    },
    /// An accepted hit against a retained presentation; raw coordinates alone
    /// never prove a semantic target. Window identity includes its generation.
    PointerTarget {
        id: EventId,
        frame: u64,
        window: Option<(u32, u32)>,
        serial: u64,
        region: PointerRegion,
        point_byte: Option<u64>,
        action: Option<u32>,
    },
    /// Decoded terminal input before dispatch rewrites or deferred replay.
    WorkBits {
        id: EventId,
        kind: WorkKind,
        mask: u64,
    },
    InputWait {
        id: EventId,
        wait: WaitCounts,
    },
    InputDelivery {
        id: EventId,
        read_ns: Option<u64>,
        publish_ns: Option<u64>,
        wake_ns: Option<u64>,
        admission_ns: Option<u64>,
    },
    InputWaitState {
        id: EventId,
        cpu: Option<u32>,
        placement: &'static str,
        worker_bits: u64,
        notification_generation: u64,
    },
    InputKey {
        id: EventId,
        key: crossterm::event::KeyEvent,
    },
    /// Bounded chunks of the actual completed binding sequence. Missing chunks
    /// cannot be filled from another event's input or current prefix state.
    KeySequence {
        id: EventId,
        offset: u8,
        len: u8,
        total: u32,
        keys: [crossterm::event::KeyEvent; 4],
    },
    /// The owning buffer mode at dispatch, independently of command naming.
    StartupRequest {
        id: EventId,
        target: StartupTarget,
    },
    OwnerMode {
        id: EventId,
        mode: crate::command_name::Name,
    },
    /// Winning lookup evidence, never inferred by reverse command lookup.
    Keymap {
        id: EventId,
        kind: &'static str,
        mode: Option<crate::command_name::Name>,
        sequence_len: u32,
    },
    /// One indivisible identity: retaining or dropping part of a command must
    /// never combine fields from different admissions on the same event.
    Command {
        context: Context,
        namespace: &'static [&'static str],
        mode: Option<&'static str>,
        name: &'static str,
    },
    /// The original command when execution delegates to a different command.
    CommandTrigger {
        context: Context,
        identity: CommandIdentity,
    },
    /// Authoritative implementation owner supplied by the executing handler.
    CommandImplementation {
        context: Context,
        owner: crate::command_name::Name,
    },
    /// An independent retained resource snapshot, not an atomic Command field.
    /// Long paths keep their suffix so the target filename remains visible.
    Resource {
        id: EventId,
        role: ResourceRole,
        original_len: u64,
        bytes: [u8; 64],
        truncated: bool,
    },
    /// The UI thread's wall/core observations and explicit capture status.
    /// Only Full supplies CPU and switch deltas. Its wall time beyond CPU
    /// time is time the thread was descheduled or blocked, not work.
    ThreadUsage {
        id: EventId,
        capture: UsageCapture,
        since: Instant,
        until: Instant,
        cpu_ns: u64,
        involuntary: u32,
        voluntary: u32,
        /// The CPU the thread ran on at admission and at the end
        /// (`u32::MAX` when unknown); different values mean it migrated.
        cpu_start: u32,
        cpu_end: u32,
    },
    EventEnded {
        id: EventId,
        class: EventClass,
        origin: Origin,
        outcome: Outcome,
        started: Instant,
        ended: Instant,
        first_response: Option<Instant>,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Batch {
    pub records: [Option<Record>; RECORDS_PER_BATCH],
    pub len: usize,
}
impl Batch {
    const EMPTY: Self = Self {
        records: [None; RECORDS_PER_BATCH],
        len: 0,
    };
}
/// Only this small lease travels through the transport. The fixed TLS
/// array stays in place; publication copies its live prefix into a pooled box.
pub(crate) struct PublishedBatch {
    batch: Option<Box<Batch>>,
    recycle: SyncSender<Box<Batch>>,
}
impl Deref for PublishedBatch {
    type Target = Batch;

    fn deref(&self) -> &Batch {
        self.batch
            .as_deref()
            .expect("a live publication owns its box")
    }
}
impl Drop for PublishedBatch {
    fn drop(&mut self) {
        if let Some(mut batch) = self.batch.take() {
            // Records are Copy and own no resources. The next live prefix
            // overwrites them without clearing the unused tail.
            batch.len = 0;
            let _ = self.recycle.try_send(batch);
        }
    }
}
struct Shared {
    #[cfg(test)]
    published: AtomicU64,
    #[cfg(test)]
    notifications: AtomicU64,
    data_pending: AtomicBool,
    queued_publications: AtomicUsize,
    dropped: AtomicU64,
    active: AtomicBool,
    epoch: Instant,
    unix_epoch: SystemTime,
    waker: OnceLock<std::thread::Thread>,
}
impl Shared {
    fn notify(&self) {
        if let Some(thread) = self.waker.get() {
            #[cfg(test)]
            self.notifications.fetch_add(1, Ordering::Relaxed);
            thread.unpark();
        }
    }

    fn notify_pending(&self) {
        if self.data_pending.swap(false, Ordering::AcqRel) {
            self.notify();
        }
    }
}
struct Recorder {
    sender: SyncSender<PublishedBatch>,
    recycled: Mutex<Receiver<Box<Batch>>>,
    recycle: SyncSender<Box<Batch>>,
    capture_capacity: usize,
    queue_wake_threshold: usize,
    shared: Arc<Shared>,
}
#[derive(Clone)]
pub(crate) struct Counters {
    shared: Arc<Shared>,
}
impl Counters {
    #[cfg(test)]
    pub(crate) fn published_count(&self) -> u64 {
        self.shared.published.load(Ordering::Acquire)
    }
    pub(crate) fn dropped_count(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }
}
pub(crate) struct Reader {
    receiver: Receiver<PublishedBatch>,
    shared: Arc<Shared>,
    #[cfg(test)]
    received: u64,
}
impl Reader {
    pub(crate) fn counter_handle(&self) -> Counters {
        Counters {
            shared: Arc::clone(&self.shared),
        }
    }
    pub(crate) fn set_current_thread_waker(&self) {
        let _ = self.shared.waker.set(std::thread::current());
    }
    pub(crate) fn unix_epoch(&self) -> SystemTime {
        self.shared.unix_epoch
    }
    pub(crate) fn epoch(&self) -> Instant {
        self.shared.epoch
    }
    #[cfg(test)]
    pub(crate) fn received_count(&self) -> u64 {
        self.received
    }
    pub(crate) fn try_recv(&mut self) -> Result<PublishedBatch, TryRecvError> {
        let batch = self.receiver.try_recv()?;
        self.shared
            .queued_publications
            .fetch_sub(1, Ordering::AcqRel);
        #[cfg(test)]
        {
            self.received += 1;
        }
        Ok(batch)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Release);
    }
}

/// The producer's trace storage also retains bounded integer summaries for a
/// slow report before its batches reach the collector. These facts travel as
/// WorkBits records; they are never a scheduler or readiness side channel.
struct Capture {
    batch: Batch,
    processing: [(u64, ProcessingBits); 128],
    collected_in_pass: Option<u64>,
}
impl Capture {
    const EMPTY: Self = Self {
        batch: Batch::EMPTY,
        collected_in_pass: None,
        processing: [(
            0,
            ProcessingBits {
                pending: 0,
                armed: 0,
                collected: 0,
            },
        ); 128],
    };
}
impl Deref for Capture {
    type Target = Batch;
    fn deref(&self) -> &Batch {
        &self.batch
    }
}
impl DerefMut for Capture {
    fn deref_mut(&mut self) -> &mut Batch {
        &mut self.batch
    }
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESS_NONCE: OnceLock<u64> = OnceLock::new();
static NEXT_THREAD: AtomicU32 = AtomicU32::new(1);
thread_local! {
    static BUFFER: RefCell<Capture> = const { RefCell::new(Capture::EMPTY) };
    static CONTEXT: Cell<Option<Context>> = const { Cell::new(None) };
    static COMMAND: Cell<Option<(EventId, CommandIdentity)>> = const { Cell::new(None) };
    static SUPPRESSED: Cell<bool> = const { Cell::new(false) };
    static THREAD: Cell<u32> = const { Cell::new(0) };
}

#[cfg(test)]
fn transport(capture_capacity: usize, queued_batches: usize) -> (Recorder, Reader) {
    transport_at(capture_capacity, queued_batches, Instant::now())
}

#[cfg(test)]
pub(crate) fn reader_with_deferred_batches(batches: &[&[Record]]) -> Reader {
    let (recorder, reader) = transport(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES);
    BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
    for records in batches {
        for record in *records {
            emit_to(&recorder, *record);
        }
        publish_to(&recorder);
    }
    assert_eq!(recorder.shared.dropped.load(Ordering::Relaxed), 0);
    reader
}

fn transport_at(
    capture_capacity: usize,
    queued_batches: usize,
    epoch: Instant,
) -> (Recorder, Reader) {
    let (sender, receiver) = mpsc::sync_channel(queued_batches);
    // A full accepted queue, one batch being aggregated and one being filled.
    // This pool is allocated once, not on a producer's flush path.
    let pool_capacity = queued_batches + 2;
    let (recycle, recycled) = mpsc::sync_channel(pool_capacity);
    for _ in 0..pool_capacity {
        recycle
            .try_send(Box::new(Batch::EMPTY))
            .expect("the initial pool fits its channel");
    }
    let installed = Instant::now();
    let unix_epoch = SystemTime::now()
        .checked_sub(installed.saturating_duration_since(epoch))
        .unwrap_or(UNIX_EPOCH);
    let shared = Arc::new(Shared {
        #[cfg(test)]
        published: AtomicU64::new(0),
        #[cfg(test)]
        notifications: AtomicU64::new(0),
        data_pending: AtomicBool::new(false),
        queued_publications: AtomicUsize::new(0),
        dropped: AtomicU64::new(0),
        active: AtomicBool::new(true),
        epoch,
        unix_epoch,
        waker: OnceLock::new(),
    });
    (
        Recorder {
            sender,
            recycled: Mutex::new(recycled),
            recycle,
            capture_capacity,
            queue_wake_threshold: queued_batches / 2 + 1,
            shared: Arc::clone(&shared),
        },
        Reader {
            receiver,
            shared,
            #[cfg(test)]
            received: 0,
        },
    )
}
fn validate_capacities(capture_capacity: usize, queued_batches: usize) -> Result<(), &'static str> {
    if !(MIN_CAPTURE_CAPACITY..=RECORDS_PER_BATCH).contains(&capture_capacity) {
        return Err("trace capture capacity must be from 32 through 256 records per thread");
    }
    if !(1..=MAX_QUEUED_BATCHES).contains(&queued_batches) {
        return Err("trace transport capacity must be from 1 through 1024 batches");
    }
    Ok(())
}

/// Install once at process startup. No collector means all capture is disabled.
pub(crate) fn start_session(
    capture_capacity: usize,
    queued_batches: usize,
    epoch: Instant,
) -> Result<Reader, &'static str> {
    validate_capacities(capture_capacity, queued_batches)?;
    if RECORDER.get().is_some() {
        return Err("event tracing is already installed");
    }
    process_nonce();
    let (recorder, reader) = transport_at(capture_capacity, queued_batches, epoch);
    RECORDER
        .set(recorder)
        .map_err(|_| "event tracing is already installed")?;
    Ok(reader)
}
fn process_nonce() -> u64 {
    *PROCESS_NONCE.get_or_init(|| {
        let clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        (clock as u64)
            ^ ((clock >> 64) as u64).rotate_left(17)
            ^ u64::from(std::process::id()).rotate_left(32)
    })
}
pub(crate) fn notify_collector() {
    if let Some(recorder) = RECORDER.get() {
        // Explicit requests drain the accepted prefix even without a frame.
        recorder.shared.data_pending.store(false, Ordering::Release);
        recorder.shared.notify();
    }
}
pub(crate) fn new_event_id() -> EventId {
    EventId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}
pub(crate) fn new_span_id() -> SpanId {
    SpanId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}
pub(crate) fn is_suppressed() -> bool {
    SUPPRESSED.get()
}
pub(crate) fn current() -> Option<Context> {
    if SUPPRESSED.get() {
        None
    } else {
        CONTEXT.get()
    }
}
/// A previous dispatch's identity cannot leak into a different event's work.
pub(crate) fn current_command() -> Option<CommandIdentity> {
    let context = current()?;
    COMMAND
        .get()
        .and_then(|(id, command)| (id == context.event_id).then_some(command))
}

pub(crate) fn work_bits(id: EventId) -> Option<ProcessingBits> {
    BUFFER.with_borrow(|capture| {
        let (owner, bits) = capture.processing[id.0 as usize % 128];
        (owner == id.0).then_some(bits)
    })
}
pub(crate) fn record_work_for(id: EventId, kind: WorkKind, mask: u64) {
    if mask == 0 && kind != WorkKind::Pending {
        return;
    }
    BUFFER.with_borrow_mut(|capture| {
        let (owner, bits) = &mut capture.processing[id.0 as usize % 128];
        if *owner != id.0 {
            *owner = id.0;
            *bits = ProcessingBits::default();
        }
        bits.observe(kind, mask);
    });
    emit(Record::WorkBits { id, kind, mask });
}
pub(crate) fn record_work(kind: WorkKind, mask: u64) {
    if kind == WorkKind::Collected {
        BUFFER.with_borrow_mut(|capture| {
            if let Some(collected) = capture.collected_in_pass.as_mut() {
                *collected |= mask;
            }
        });
    }
    if let Some(context) = current() {
        record_work_for(context.event_id, kind, mask);
    }
}

/// Diagnostic capture for one existing UI collection pass. It carries only
/// drained-result facts to the subsequent admission, never readiness or policy.
/// Drop also closes passes that return before admitting an input.
pub(crate) struct WorkPass {
    previous: Option<u64>,
    active: bool,
    _thread_bound: PhantomData<Rc<()>>,
}
impl WorkPass {
    pub(crate) fn begin() -> Self {
        Self {
            previous: BUFFER.with_borrow_mut(|capture| capture.collected_in_pass.replace(0)),
            active: true,
            _thread_bound: PhantomData,
        }
    }
    pub(crate) fn finish(mut self) -> u64 {
        self.active = false;
        BUFFER.with_borrow_mut(|capture| {
            std::mem::replace(&mut capture.collected_in_pass, self.previous).unwrap_or(0)
        })
    }
}
impl Drop for WorkPass {
    fn drop(&mut self) {
        if self.active {
            BUFFER.with_borrow_mut(|capture| capture.collected_in_pass = self.previous);
        }
    }
}

pub(crate) fn set_command(command: CommandIdentity) {
    if let Some(context) = current() {
        COMMAND.set(Some((context.event_id, command)));
    }
}

pub(crate) struct CommandGuard {
    previous: Option<(EventId, CommandIdentity)>,
    _thread_bound: PhantomData<Rc<()>>,
}

pub(crate) fn command_guard(command: Option<CommandIdentity>) -> CommandGuard {
    CommandGuard {
        previous: COMMAND.replace(
            current()
                .zip(command)
                .map(|(context, command)| (context.event_id, command)),
        ),
        _thread_bound: PhantomData,
    }
}

impl Drop for CommandGuard {
    fn drop(&mut self) {
        COMMAND.set(self.previous);
    }
}
/// Attach static metadata to the active span without formatting or ownership
/// changes. Suppressed and disabled capture contributes no records.
pub(crate) fn attribute(key: &'static str, value: AttributeValue) {
    if !enabled() {
        return;
    }
    if let Some(context) = current() {
        emit(Record::Attribute {
            context,
            key,
            value,
        });
    }
}
/// The cause of work that a later UI turn submits for an earlier event: its
/// context and admitted command. Copy-only, so capture and installation
/// allocate nothing whether or not tracing is enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeferredOwner {
    context: Option<Context>,
    command: Option<CommandIdentity>,
}
impl DeferredOwner {
    /// A derived root retains this captured command solely as a worker cause.
    /// Unlike retarget, this never borrows a command from the ambient event.
    pub(crate) fn derived(self, context: Context) -> Self {
        Self {
            context: Some(context),
            command: self.command,
        }
    }
    /// The ambient event and its admitted command.
    pub(crate) fn current() -> Self {
        Self::of(current())
    }
    /// `context` as owner, with the ambient command only when it is that event's.
    pub(crate) fn of(context: Option<Context>) -> Self {
        Self::default().retarget(context)
    }
    /// `context` as owner. The ambient command wins when it belongs to that
    /// event; otherwise this owner keeps its command if the event is unchanged.
    pub(crate) fn retarget(self, context: Option<Context>) -> Self {
        let command = (context == current())
            .then(current_command)
            .flatten()
            .or_else(|| (context == self.context).then_some(self.command).flatten());
        Self { context, command }
    }
    pub(crate) fn context(self) -> Option<Context> {
        self.context
    }
    /// Install this owner for a deferred producer. An absent context clears
    /// the ambient one, so a poll turn's event never claims the work.
    pub(crate) fn enter(self) -> OwnerGuard {
        let context = self
            .context
            .map(context_guard)
            .unwrap_or_else(without_context);
        OwnerGuard {
            _command: command_guard(self.command),
            _context: context,
        }
    }
}
/// Restores the previous command, then the previous context.
pub(crate) struct OwnerGuard {
    _command: CommandGuard,
    _context: ContextGuard,
}
pub(crate) struct ContextGuard {
    previous: Option<Context>,
    _thread_bound: PhantomData<Rc<()>>,
}
pub(crate) fn context_guard(context: Context) -> ContextGuard {
    ContextGuard {
        previous: CONTEXT.replace(Some(context)),
        _thread_bound: PhantomData,
    }
}
pub(crate) fn without_context() -> ContextGuard {
    ContextGuard {
        previous: CONTEXT.replace(None),
        _thread_bound: PhantomData,
    }
}
impl Drop for ContextGuard {
    fn drop(&mut self) {
        CONTEXT.set(self.previous);
    }
}
pub(crate) struct SuppressionGuard {
    previous: bool,
    _thread_bound: PhantomData<Rc<()>>,
}
pub(crate) fn suppress() -> SuppressionGuard {
    SuppressionGuard {
        previous: SUPPRESSED.replace(true),
        _thread_bound: PhantomData,
    }
}
impl Drop for SuppressionGuard {
    fn drop(&mut self) {
        SUPPRESSED.set(self.previous);
    }
}

pub(crate) fn enabled() -> bool {
    RECORDER
        .get()
        .is_some_and(|recorder| recorder.shared.active.load(Ordering::Relaxed))
        && !SUPPRESSED.get()
}
pub(crate) fn emit(record: Record) {
    if let Some(recorder) = RECORDER
        .get()
        .filter(|recorder| recorder.shared.active.load(Ordering::Relaxed))
    {
        if !SUPPRESSED.get() {
            emit_to(recorder, record);
        }
    }
}
fn emit_to(recorder: &Recorder, record: Record) {
    BUFFER.with_borrow_mut(|batch| {
        if batch.len >= recorder.capture_capacity {
            recorder.shared.dropped.fetch_add(1, Ordering::Relaxed);
        } else {
            let index = batch.len;
            batch.records[index] = Some(record);
            batch.len += 1;
        }
    });
}
/// Publish at a producer boundary. Small batches defer notification until the
/// frame boundary or an explicit request; a half-full batch or queue wakes the reader.
pub(crate) fn flush() {
    if let Some(recorder) = RECORDER.get() {
        flush_to(recorder);
    }
}
/// Defer pre-frame notification unless transport pressure needs a drain.
pub(crate) fn flush_deferred() {
    if let Some(recorder) = RECORDER.get() {
        publish_to(recorder);
    }
}
/// The loop's completed frame/handling boundary. Wake once for any deferred
/// publications, including when this thread has no additional records.
pub(crate) fn flush_after_frame() {
    if let Some(recorder) = RECORDER.get() {
        flush_after_frame_to(recorder);
    }
}
/// A coalesced event is still a completed handling boundary. Publish only
/// at half capacity so a long burst need not wait for its final frame.
pub(crate) fn post_event() {
    if let Some(recorder) = RECORDER.get() {
        post_event_to(recorder);
    }
}
fn post_event_to(recorder: &Recorder) {
    if BUFFER.with_borrow(|batch| batch.len >= recorder.capture_capacity.div_ceil(2)) {
        flush_to(recorder);
    }
}

fn flush_to(recorder: &Recorder) {
    if publish_to(recorder) >= recorder.capture_capacity.div_ceil(2) {
        recorder.shared.notify_pending();
    }
}

fn flush_after_frame_to(recorder: &Recorder) {
    publish_to(recorder);
    recorder.shared.notify_pending();
}

fn publish_to(recorder: &Recorder) -> usize {
    let len = BUFFER.with_borrow(|buffer| buffer.len);
    if len == 0 {
        return 0;
    }
    // The guard covers only nonblocking try_recv, never copying or sending.
    // Recover a poisoned guard: the free channel itself remains valid.
    let pooled = recorder
        .shared
        .active
        .load(Ordering::Relaxed)
        .then(|| {
            recorder
                .recycled
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .try_recv()
                .ok()
        })
        .flatten();
    let Some(mut batch) = pooled else {
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        recorder
            .shared
            .dropped
            .fetch_add(len as u64, Ordering::Relaxed);
        return len;
    };
    BUFFER.with_borrow_mut(|buffer| {
        batch.records[..len].copy_from_slice(&buffer.records[..len]);
        batch.len = len;
        buffer.len = 0;
    });
    let publication = PublishedBatch {
        batch: Some(batch),
        recycle: recorder.recycle.clone(),
    };
    // Reserve before sending: a concurrent reader may receive immediately.
    // In-flight producers can overestimate queue depth, which only wakes early.
    recorder
        .shared
        .queued_publications
        .fetch_add(1, Ordering::AcqRel);
    if recorder.sender.try_send(publication).is_ok() {
        recorder.shared.data_pending.store(true, Ordering::Release);
        #[cfg(test)]
        recorder.shared.published.fetch_add(1, Ordering::Release);
        if recorder.shared.queued_publications.load(Ordering::Acquire)
            >= recorder.queue_wake_threshold
        {
            recorder.shared.notify_pending();
        }
    } else {
        recorder
            .shared
            .queued_publications
            .fetch_sub(1, Ordering::AcqRel);
        recorder
            .shared
            .dropped
            .fetch_add(len as u64, Ordering::Relaxed);
    }
    len
}

pub(crate) fn thread_tag() -> u32 {
    THREAD.with(|tag| {
        if tag.get() == 0 {
            tag.set(NEXT_THREAD.fetch_add(1, Ordering::Relaxed));
        }
        tag.get()
    })
}

/// A span over one named step of the current work, such as building a
/// view during startup. It records nothing when tracing is off or no
/// interaction context is current, so steps can stay marked in every build.
pub(crate) fn stage(name: &'static str) -> Option<SpanGuard> {
    stage_in(current().filter(|_| enabled())?, name)
}
fn stage_in(context: Context, name: &'static str) -> Option<SpanGuard> {
    let span = SpanGuard::begin(context, Phase::Stage, true);
    // The span's own context is current now, so the name attaches to it.
    attribute("ov.stage.name", AttributeValue::Text(name));
    Some(span)
}

pub(crate) struct SpanGuard {
    context: Context,
    phase: Phase,
    span: Option<SpanId>,
    started: Option<Instant>,
    thread: u32,
    status: Status,
    guard: Option<ContextGuard>,
}
impl SpanGuard {
    pub(crate) fn new(context: Context, phase: Phase) -> Self {
        Self::begin(context, phase, enabled())
    }
    fn begin(context: Context, phase: Phase, active: bool) -> Self {
        let span = active.then(new_span_id);
        let started = active.then(Instant::now);
        let thread = if active { thread_tag() } else { 0 };
        let guard = span.map(|span| {
            context_guard(Context {
                event_id: context.event_id,
                trace_id: context.trace_id,
                span_id: span,
            })
        });
        Self {
            context,
            phase,
            span,
            started,
            thread,
            status: Status::Unset,
            guard,
        }
    }
    #[cfg(test)]
    pub(crate) fn context(&self) -> Context {
        Context {
            event_id: self.context.event_id,
            trace_id: self.context.trace_id,
            span_id: self.span.unwrap_or(self.context.span_id),
        }
    }
    pub(crate) fn set_status(&mut self, status: Status) {
        self.status = status;
    }
    #[cfg(test)]
    pub(crate) fn span_id(&self) -> Option<SpanId> {
        self.span
    }
}
impl SpanGuard {
    fn completed_record(&self, end: Instant) -> Option<Record> {
        Some(Record::Span {
            id: self.context.event_id,
            span: self.span?,
            trace_id: self.context.trace_id,
            kind: SpanKind::Internal,
            status: self.status,
            parent: Some(self.context.span_id),
            phase: self.phase,
            start: self.started?,
            end,
            thread: self.thread,
        })
    }
}
impl Drop for SpanGuard {
    fn drop(&mut self) {
        if self.started.is_some() {
            if let Some(record) = self.completed_record(Instant::now()) {
                emit(record);
            }
        }
        self.guard.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_identity_is_event_local_nested_suppressed_and_zero_alloc() {
        let first = Context::root(new_event_id());
        let second = Context::root(new_event_id());
        let identity = CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "next-line",
        };
        let _context = context_guard(first);
        let _command = command_guard(Some(identity));
        assert_eq!(current_command(), Some(identity));
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            let _other = context_guard(second);
            assert_eq!(current_command(), None);
            {
                let _task = command_guard(Some(identity));
                assert_eq!(current_command(), Some(identity));
                let _suppressed = suppress();
                assert_eq!(current_command(), None);
            }
            assert_eq!(current_command(), None);
        });
        assert_eq!(allocations, 0);
        assert_eq!(current_command(), Some(identity));
        assert_eq!(RECORD_BYTES, 96);
    }
    #[test]
    fn deferred_owner_restores_its_event_and_command_without_allocating() {
        let cause = Context::root(new_event_id());
        let unrelated = Context::root(new_event_id());
        let identity = CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "next-line",
        };
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            let owner = {
                let _context = context_guard(cause);
                let _command = command_guard(Some(identity));
                DeferredOwner::of(current())
            };
            assert_eq!(owner.context(), Some(cause));
            let _ambient = context_guard(unrelated);
            {
                let _owner = owner.enter();
                assert_eq!(current(), Some(cause));
                assert_eq!(current_command(), Some(identity));
            }
            assert_eq!(current(), Some(unrelated));
            assert_eq!(current_command(), None);
            {
                let _none = DeferredOwner::default().enter();
                assert_eq!(current(), None);
            }
            assert_eq!(owner.retarget(Some(cause)), owner);
            assert_eq!(owner.retarget(Some(unrelated)).context(), Some(unrelated));
            {
                // Another event's command is never adopted for `cause`.
                let _command = command_guard(Some(identity));
                let _owner = DeferredOwner::of(Some(cause)).enter();
                assert_eq!(current_command(), None);
            }
        });
        assert_eq!(allocations, 0);
    }
    fn record() -> Record {
        Record::EventStarted {
            id: EventId(1),
            origin: Origin::Key,
            at: Instant::now(),
        }
    }
    #[test]
    fn an_empty_flush_sends_nothing_and_leaves_the_tls_array_in_place() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        emit_to(&recorder, record());
        flush_to(&recorder);
        drop(reader.try_recv().unwrap());
        let counters = reader.counter_handle();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                flush_to(&recorder);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(counters.published_count(), 1);
        assert_eq!(counters.dropped_count(), 0);
        assert!(matches!(reader.try_recv(), Err(TryRecvError::Empty)));
        // Neither nonempty publication nor empty flushing clears the array.
        BUFFER.with_borrow(|buffer| {
            assert_eq!(buffer.len, 0);
            assert!(matches!(
                buffer.records[0],
                Some(Record::EventStarted { .. })
            ));
        });
    }

    #[test]
    fn many_live_prefix_publications_recycle_without_loss_or_allocation() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for id in 0..4096 {
                for offset in 0..3 {
                    emit_to(
                        &recorder,
                        Record::EventStarted {
                            id: EventId(id * 3 + offset),
                            origin: Origin::Key,
                            at: Instant::now(),
                        },
                    );
                }
                flush_to(&recorder);
                let batch = reader.try_recv().unwrap();
                assert_eq!(batch.len, 3);
                for (offset, record) in batch.records[..batch.len].iter().enumerate() {
                    assert!(
                        matches!(record, Some(Record::EventStarted { id: observed, .. })
                        if observed.0 == id * 3 + offset as u64)
                    );
                }
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(reader.counter_handle().published_count(), 4096);
        assert_eq!(reader.counter_handle().dropped_count(), 0);
        assert!(std::mem::size_of::<PublishedBatch>() <= 4 * std::mem::size_of::<usize>());
    }

    #[test]
    fn rejected_publications_return_their_boxes_for_later_frames() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        emit_to(&recorder, record());
        flush_to(&recorder);
        for _ in 0..128 {
            emit_to(&recorder, record());
            flush_to(&recorder);
        }
        assert_eq!(reader.counter_handle().dropped_count(), 128);
        drop(reader.try_recv().unwrap());
        for _ in 0..128 {
            emit_to(&recorder, record());
            flush_to(&recorder);
            assert_eq!(reader.try_recv().unwrap().len, 1);
        }
        assert_eq!(reader.counter_handle().published_count(), 129);
    }

    #[test]
    fn small_publications_wake_once_at_the_completed_frame_boundary() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 4);
        reader.set_current_thread_waker();
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for frame in 1..=1024 {
                emit_to(&recorder, record());
                publish_to(&recorder); // The top-of-loop boundary.
                flush_to(&recorder); // An empty worker/handling boundary.
                assert_eq!(
                    recorder.shared.notifications.load(Ordering::Relaxed),
                    frame - 1
                );
                emit_to(&recorder, record()); // The terminal write has completed.
                flush_after_frame_to(&recorder);
                assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), frame);
                assert_eq!(reader.try_recv().unwrap().len, 1);
                assert_eq!(reader.try_recv().unwrap().len, 1);
                flush_after_frame_to(&recorder);
                assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), frame);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(reader.counter_handle().dropped_count(), 0);
    }

    #[test]
    fn an_empty_frame_boundary_wakes_previously_published_records() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
        reader.set_current_thread_waker();
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        emit_to(&recorder, record());
        publish_to(&recorder);
        assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 0);
        flush_after_frame_to(&recorder);
        assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
        assert_eq!(reader.try_recv().unwrap().len, 1);
    }

    #[test]
    fn half_full_handling_boundaries_wake_without_waiting_for_a_frame() {
        for capacity in [MIN_CAPTURE_CAPACITY, 97, DEFAULT_CAPTURE_CAPACITY] {
            let (recorder, mut reader) = transport(capacity, 2);
            reader.set_current_thread_waker();
            BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
            for _ in 0..capacity.div_ceil(2) - 1 {
                emit_to(&recorder, record());
            }
            post_event_to(&recorder);
            assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 0);
            emit_to(&recorder, record());
            post_event_to(&recorder);
            assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
            assert_eq!(reader.try_recv().unwrap().len, capacity.div_ceil(2));
            flush_after_frame_to(&recorder);
            assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn small_publications_wake_a_drain_without_any_frame() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES);
        reader.set_current_thread_waker();
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        let mut notifications = 0;
        let mut received = 0;
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..DEFAULT_QUEUED_BATCHES * 8 {
                emit_to(&recorder, record());
                publish_to(&recorder);
                let current = recorder.shared.notifications.load(Ordering::Relaxed);
                if current != notifications {
                    // The parked collector drains only in response to a wake.
                    while let Ok(batch) = reader.try_recv() {
                        received += batch.len;
                    }
                    notifications = current;
                }
            }
            recorder.shared.notify_pending();
            while let Ok(batch) = reader.try_recv() {
                received += batch.len;
            }
        });
        assert_eq!(allocations, 0);
        assert!(notifications > 0);
        assert_eq!(received, DEFAULT_QUEUED_BATCHES * 8);
        assert_eq!(reader.counter_handle().dropped_count(), 0);
        assert_eq!(
            recorder.shared.queued_publications.load(Ordering::Relaxed),
            0
        );
    }

    #[test]
    fn concurrent_producers_recover_a_poisoned_free_pool_without_losing_batches() {
        use std::sync::Barrier;
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
        std::thread::scope(|scope| {
            let recorder = &recorder;
            assert!(scope
                .spawn(move || {
                    let _guard = recorder.recycled.lock().unwrap();
                    panic!("test poison while the free channel is still valid");
                })
                .join()
                .is_err());
        });
        let begin = Barrier::new(3);
        let finished = Barrier::new(3);
        let mut complete = true;
        std::thread::scope(|scope| {
            for producer in 0..2 {
                let (recorder, begin, finished) = (&recorder, &begin, &finished);
                scope.spawn(move || {
                    for round in 0..1024 {
                        begin.wait();
                        emit_to(
                            recorder,
                            Record::EventStarted {
                                id: EventId(round * 2 + producer),
                                origin: Origin::Key,
                                at: Instant::now(),
                            },
                        );
                        publish_to(recorder);
                        finished.wait();
                    }
                });
            }
            for round in 0..1024 {
                begin.wait();
                finished.wait();
                let mut seen = [false; 2];
                while let Ok(batch) = reader.try_recv() {
                    complete &= batch.len == 1;
                    let Some(Record::EventStarted { id, .. }) = batch.records[0] else {
                        complete = false;
                        continue;
                    };
                    if let Some(seen) =
                        id.0.checked_sub(round * 2)
                            .and_then(|producer| seen.get_mut(producer as usize))
                    {
                        complete &= !*seen;
                        *seen = true;
                    } else {
                        complete = false;
                    }
                }
                complete &= seen == [true; 2];
            }
        });
        // Check after joining so even a failing transport cannot strand a
        // producer at the next barrier and turn an assertion into a hang.
        assert!(complete);
        assert_eq!(reader.counter_handle().dropped_count(), 0);
        assert_eq!(reader.counter_handle().published_count(), 2048);
    }

    #[test]
    fn coalesced_event_boundaries_publish_before_capture_overflows_without_allocating() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..256 {
                for _ in 0..9 {
                    emit_to(&recorder, record());
                }
                post_event_to(&recorder);
            }
            flush_to(&recorder);
        });
        assert_eq!(allocations, 0);
        assert_eq!(recorder.shared.dropped.load(Ordering::Relaxed), 0);
        let mut received = 0;
        while let Ok(batch) = reader.try_recv() {
            received += batch.len;
        }
        assert_eq!(received, 256 * 9);
    }

    #[test]
    fn isolated_batches_count_overflow_and_accepted_batches() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        let counters = reader.counter_handle();
        for _ in 0..RECORDS_PER_BATCH + 2 {
            emit_to(&recorder, record());
        }
        flush_to(&recorder);
        assert_eq!(counters.published_count(), 1);
        assert_eq!(counters.dropped_count(), 2);
        emit_to(&recorder, record());
        flush_to(&recorder);
        assert_eq!(counters.published_count(), 1);
        assert_eq!(counters.dropped_count(), 3);
        let batch = reader.try_recv().unwrap();
        assert_eq!(batch.len, RECORDS_PER_BATCH);
        assert_eq!(reader.received_count(), counters.published_count());
        assert!(matches!(reader.try_recv(), Err(TryRecvError::Empty)));
    }
    #[test]
    fn context_and_nested_spans_restore_the_calling_thread() {
        let previous = current();
        let parent = Context::root(new_event_id());
        let outer = context_guard(parent);
        assert_eq!(current(), Some(parent));
        let span = SpanGuard::begin(parent, Phase::Dispatch, true);
        let child = span.context();
        assert_eq!(current(), Some(child));
        assert!(span.span_id().is_some());
        let nested = SpanGuard::begin(child, Phase::Task, true);
        assert_eq!(current(), Some(nested.context()));
        drop(nested);
        assert_eq!(current(), Some(child));
        drop(span);
        assert_eq!(current(), Some(parent));
        {
            let _guard = suppress();
            assert_eq!(current(), None);
        }
        assert_eq!(current(), Some(parent));
        drop(outer);
        assert_eq!(current(), previous);
    }
    #[test]
    fn wait_and_processing_evidence_capture_allocates_nothing() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        reader.set_current_thread_waker();
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        let id = EventId(95);
        let wait = InputWait {
            event: id.0,
            path: InputWaitPath::Monitored,
            ended: WaitEnd::Store,
            monitored: 1,
            store: 1,
            cpu: Some(3),
            placement: "unpinned",
            read_ns: Some(10),
            publish_ns: Some(20),
            wake_ns: Some(30),
            admission_ns: Some(40),
            ..Default::default()
        };
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..4 {
                for record in wait.records(id) {
                    emit_to(&recorder, record);
                }
                record_work_for(id, WorkKind::Pending, crate::wake::MODE_RESULTS);
                record_work_for(id, WorkKind::Armed, 1);
                record_work_for(id, WorkKind::Collected, crate::wake::SOURCE_RESULTS);
            }
            flush_to(&recorder);
            assert!(reader.try_recv().is_ok());
            assert_eq!(
                work_bits(id).unwrap(),
                ProcessingBits {
                    pending: crate::wake::MODE_RESULTS,
                    armed: 1,
                    collected: crate::wake::SOURCE_RESULTS,
                }
            );
        });
        assert_eq!(allocations, 0);
        assert_eq!(RECORD_BYTES, 96);
        record_work_for(EventId(id.0 + 128), WorkKind::Pending, 0);
        assert!(
            work_bits(id).is_none(),
            "evicted integer facts must be unknown"
        );
    }

    #[test]
    fn collection_pass_keeps_actual_drains_without_an_ambient_event() {
        let _context = without_context();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            let pass = WorkPass::begin();
            record_work(WorkKind::Collected, crate::wake::MODE_RESULTS);
            record_work(WorkKind::Collected, crate::wake::SOURCE_RESULTS);
            record_work(WorkKind::Armed, 1);
            assert_eq!(
                pass.finish(),
                crate::wake::MODE_RESULTS | crate::wake::SOURCE_RESULTS
            );
            assert_eq!(WorkPass::begin().finish(), 0);
            {
                let _abandoned = WorkPass::begin();
                record_work(WorkKind::Collected, crate::wake::FILE_RESULTS);
            }
            assert_eq!(WorkPass::begin().finish(), 0);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn first_and_warm_capture_and_flush_allocate_nothing() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        reader.set_current_thread_waker();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..4 {
                emit_to(&recorder, record());
                flush_to(&recorder);
                assert_eq!(reader.try_recv().unwrap().len, 1);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn a_late_collector_keeps_the_main_entry_epoch() {
        let main = Instant::now() - std::time::Duration::from_millis(50);
        let before_installation = SystemTime::now();
        let (_, reader) = transport_at(DEFAULT_CAPTURE_CAPACITY, 1, main);
        assert_eq!(reader.epoch(), main);
        assert!(reader.unix_epoch() < before_installation);
    }

    #[test]
    fn atomic_command_identity_keeps_record_size_and_capture_allocation_free() {
        let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        let context = Context::root(new_event_id());
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            emit_to(
                &recorder,
                Record::Command {
                    context,
                    namespace: &["extension", "nested"],
                    mode: None,
                    name: "move",
                },
            );
            flush_to(&recorder);
        });
        assert_eq!(allocations, 0);
        let batch = reader.try_recv().unwrap();
        assert_eq!(batch.len, 1);
        assert!(matches!(batch.records[0], Some(Record::Command {
            context: observed,
            namespace: &["extension", "nested"],
            mode: None,
            name: "move",
        }) if observed == context));
        assert_eq!(RECORD_BYTES, 96);
    }

    #[test]
    fn capture_overflow_drops_a_whole_command_and_next_global_has_no_stale_mode() {
        let (recorder, mut reader) = transport(MIN_CAPTURE_CAPACITY, 1);
        BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
        let context = Context::root(new_event_id());
        for _ in 0..MIN_CAPTURE_CAPACITY - 1 {
            emit_to(&recorder, record());
        }
        emit_to(
            &recorder,
            Record::Command {
                context,
                namespace: &["core"],
                mode: Some("directory-search"),
                name: "self-insert",
            },
        );
        let global = Record::Command {
            context,
            namespace: &["core"],
            mode: None,
            name: "forward-char",
        };
        emit_to(&recorder, global);
        flush_to(&recorder);
        assert_eq!(recorder.shared.dropped.load(Ordering::Relaxed), 1);
        let batch = reader.try_recv().unwrap();
        assert!(matches!(
            batch.records[MIN_CAPTURE_CAPACITY - 1],
            Some(Record::Command {
                mode: Some("directory-search"),
                name: "self-insert",
                ..
            })
        ));
        emit_to(&recorder, global);
        flush_to(&recorder);
        let next = reader.try_recv().unwrap();
        assert_eq!(next.len, 1);
        assert!(matches!(
            next.records[0],
            Some(Record::Command {
                mode: None,
                name: "forward-char",
                namespace: &["core"],
                ..
            })
        ));
    }
    #[test]
    fn a_stage_is_a_named_child_span_of_the_current_work() {
        // No recorder is installed in unit tests, so nothing is current to trace.
        assert!(stage("idle").is_none());
        let root = Context::root(new_event_id());
        let _guard = context_guard(root);
        assert!(stage("tracing off").is_none());
        let span = stage_in(root, "source layout").unwrap();
        assert_eq!(current(), Some(span.context()));
        match span.completed_record(Instant::now()).unwrap() {
            Record::Span { phase, parent, .. } => {
                assert_eq!(phase, Phase::Stage);
                assert_eq!(parent, Some(root.span_id));
            }
            _ => panic!("completed span"),
        }
        drop(span);
        assert_eq!(current(), Some(root));
    }
    #[test]
    fn a_transferred_context_preserves_trace_and_parent_without_ending_it() {
        let root = Context::root(new_event_id());
        let guard = context_guard(root);
        let task = SpanGuard::begin(root, Phase::Task, true);
        let parent = task.context();
        let child = std::thread::spawn(move || {
            assert_eq!(current(), None);
            let mut span = SpanGuard::begin(parent, Phase::WorkerTask, true);
            span.set_status(Status::Error);
            let context = span.context();
            match span.completed_record(Instant::now()).unwrap() {
                Record::Span {
                    trace_id,
                    parent: span_parent,
                    status,
                    thread,
                    ..
                } => {
                    assert_eq!(trace_id, parent.trace_id);
                    assert_eq!(span_parent, Some(parent.span_id));
                    assert_eq!(status, Status::Error);
                    assert_ne!(thread, 0);
                }
                _ => panic!("completed span"),
            }
            drop(span);
            assert_eq!(current(), None);
            context
        })
        .join()
        .unwrap();
        assert_eq!(child.trace_id, parent.trace_id);
        assert_ne!(child.span_id, parent.span_id);
        assert_eq!(current(), Some(parent));
        drop(task);
        assert_eq!(current(), Some(root));
        drop(guard);
    }

    #[test]
    fn configured_capture_limits_remain_bounded_and_allocation_free() {
        for capacity in [MIN_CAPTURE_CAPACITY, 97, DEFAULT_CAPTURE_CAPACITY] {
            let (recorder, mut reader) = transport(capacity, 1);
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..capacity + 3 {
                    emit_to(&recorder, record());
                }
                flush_to(&recorder);
                assert_eq!(reader.try_recv().unwrap().len, capacity);
            });
            assert_eq!(allocations, 0);
            assert_eq!(reader.counter_handle().dropped_count(), 3);
        }
        for (capture, batches) in [(0, 64), (31, 64), (257, 64), (256, 0), (256, 1025)] {
            assert!(validate_capacities(capture, batches).is_err());
        }
        assert!(validate_capacities(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES).is_ok());
        assert!(validate_capacities(RECORDS_PER_BATCH, MAX_QUEUED_BATCHES).is_ok());
        assert_eq!(RECORD_BYTES, std::mem::size_of::<Record>());
        assert_eq!(BATCH_BYTES, std::mem::size_of::<Batch>());
    }

    #[test]
    fn trace_roots_and_child_spans_have_distinct_typed_identity() {
        let first = Context::root(new_event_id());
        let second = Context::root(new_event_id());
        assert_ne!(first.trace_id, second.trace_id);
        assert_eq!(first.span_id.0, first.event_id.0);
        let mut span = SpanGuard::begin(first, Phase::Task, true);
        assert_eq!(span.context().trace_id, first.trace_id);
        assert_ne!(span.context().span_id, first.span_id);
        assert_ne!(span.context().span_id, second.span_id);
        span.set_status(Status::Ok);
    }
}
