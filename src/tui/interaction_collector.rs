//! Background-owned trace aggregation and explicitly requested frozen reports.
//! The UI only publishes bounded trace batches and requests; it never formats charts.
use super::interaction_statistics::{Kind, Outcome, Snapshot, Statistics};
use crate::event_trace::{self, Context, Origin, Reader, Record};
use crate::worker::{WorkerJob, WorkerPermit};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
const TRACE_CAPACITY: usize = super::config::Telemetry::DEFAULT.span_capacity;
const MATCH_CAPACITY: usize = 512;
const CANCEL_POLL: Duration = Duration::from_millis(100);
/// Shared periodic memory interval. The collector already wakes every
/// [`CANCEL_POLL`] while parked, so sampling adds no wakeup of its own.
const MEMORY_INTERVAL: Duration = Duration::from_millis(500);

pub(super) enum Reply {
    Snapshot(Snapshot),
    Error(String),
}

enum RequestKind {
    Snapshot(usize),
    Dump(super::interaction_dump::Transaction),
}

struct Request {
    kind: RequestKind,
    /// The requesting session's mode catalog, which names resources in the
    /// details and dumps this request formats.
    catalog: Arc<crate::mode::Catalog>,
    context: Option<Context>,
    notification: crate::wake::NotificationContext,
    #[cfg(test)]
    observer: Option<Arc<super::interaction_statistics::SnapshotObserver>>,
    #[cfg(test)]
    reply_gate: Option<ReplyGate>,
}

#[cfg(test)]
struct ReplyGate {
    reached: mpsc::Sender<()>,
    release: Receiver<()>,
    published: mpsc::Sender<()>,
}

struct Service {
    request: SyncSender<Request>,
    reply: crate::worker::UiReceiver<Reply>,
    job: WorkerJob<()>,
    /// Idle resident-memory sampling, switched by the UI's named commands
    /// and read by the collector only while it is parked.
    memory_sampling: Arc<AtomicBool>,
}

struct Replies {
    send: crate::worker::UiSender<Reply>,
}
impl Replies {
    fn new(send: crate::worker::UiSender<Reply>) -> Self {
        Self { send }
    }
    fn publish(&mut self, value: Reply) -> bool {
        self.send.try_publish(value).is_ok()
    }
}

/// Disabled fixtures own no worker. Production installs exactly one trace reader.
#[derive(Default)]
pub(super) struct Collector {
    service: Option<Service>,
    pending: bool,
    #[cfg(test)]
    reply_gate: Option<ReplyGate>,
}

impl Collector {
    pub(super) fn start(
        reader: Reader,
        settings: super::config::Telemetry,
        affinity: Option<crate::worker::UiAffinity>,
        full_usage: bool,
    ) -> (Self, Option<String>) {
        let (request, receive_request) = mpsc::sync_channel(1);
        let (send_reply, reply) = crate::worker::ui_sync_channel(1, crate::wake::COLLECTOR_RESULTS);
        let replies = Replies::new(send_reply);
        // The collector must neither create its own worker event nor trace its
        // aggregation, which would recursively generate more collector work.
        let _suppressed = event_trace::suppress();
        let memory_sampling = Arc::new(AtomicBool::new(false));
        let sampling = Arc::clone(&memory_sampling);
        // A startup-only acknowledgement reports placement failures before the
        // first frame. The collector acknowledges before any aggregation work.
        let (started, startup) = if affinity.is_some() {
            let (send, receive) = crate::worker::ui_sync_channel(1, crate::wake::COLLECTOR_RESULTS);
            (Some(send), Some(receive))
        } else {
            (None, None)
        };
        let job = WorkerJob::spawn_service("Interaction trace collector", move |permit| {
            let placement = affinity
                .as_ref()
                .map_or(Ok(()), |plan| {
                    plan.collector.apply_or_restore(&plan.inherited)
                })
                .map_err(|error| format!("Collector CPU affinity: {error}"));
            if let Some(started) = started {
                let _ = started.publish(placement.clone());
            }

            let _suppressed = event_trace::suppress();
            collect(
                reader,
                receive_request,
                replies,
                settings,
                &sampling,
                full_usage,
                permit,
            )
        });
        let warning = startup.and_then(|startup| {
            startup
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_else(|error| {
                    Err(format!("Collector CPU affinity acknowledgement: {error}"))
                })
                .err()
        });
        (
            Self {
                service: Some(Service {
                    request,
                    reply,
                    job,
                    memory_sampling,
                }),
                pending: false,
                #[cfg(test)]
                reply_gate: None,
            },
            warning,
        )
    }

    pub(super) fn capture(&mut self, width: usize, catalog: Arc<crate::mode::Catalog>) -> bool {
        self.request(RequestKind::Snapshot(width), catalog)
    }

    pub(super) fn dump_sender(&self, catalog: Arc<crate::mode::Catalog>) -> Option<DumpSender> {
        if self.pending {
            return None;
        }
        Some(DumpSender {
            catalog,
            sender: self.service.as_ref()?.request.clone(),
            context: event_trace::current(),
            notification: crate::wake::NotificationContext::capture(),
        })
    }

    fn request(&mut self, kind: RequestKind, catalog: Arc<crate::mode::Catalog>) -> bool {
        if self.pending {
            return false;
        }
        let Some(service) = self.service.as_ref() else {
            return false;
        };
        let request = Request {
            kind,
            catalog,
            context: event_trace::current(),
            notification: crate::wake::NotificationContext::capture(),
            #[cfg(test)]
            observer: None,
            #[cfg(test)]
            reply_gate: self.reply_gate.take(),
        };
        self.pending = service.request.try_send(request).is_ok();
        if self.pending {
            event_trace::notify_collector();
        }
        self.pending
    }

    /// Switch idle resident-memory sampling. Returns the previous state, or
    /// `None` when no collector runs.
    pub(super) fn set_memory_sampling(&self, on: bool) -> Option<bool> {
        let service = self.service.as_ref()?;
        Some(service.memory_sampling.swap(on, Ordering::Relaxed))
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending
    }

    pub(super) fn poll(&mut self) -> Option<Reply> {
        let service = self.service.as_mut()?;
        match service.reply.try_recv() {
            Ok(reply) => {
                crate::event_trace::record_work(
                    crate::event_trace::WorkKind::Collected,
                    crate::wake::COLLECTOR_RESULTS,
                );
                self.pending = false;
                Some(reply)
            }
            Err(TryRecvError::Empty) => {
                if let Some(result) = service.job.poll() {
                    let was_pending = std::mem::take(&mut self.pending);
                    if was_pending {
                        return Some(Reply::Error(result.err().unwrap_or_else(|| {
                            "Interaction trace collector stopped".to_owned()
                        })));
                    }
                }
                None
            }
            Err(TryRecvError::Disconnected) => std::mem::take(&mut self.pending)
                .then(|| Reply::Error("Interaction trace collector stopped".to_owned())),
        }
    }
}

pub(super) struct DumpSender {
    catalog: Arc<crate::mode::Catalog>,
    sender: SyncSender<Request>,
    context: Option<Context>,
    notification: crate::wake::NotificationContext,
}

impl DumpSender {
    pub(super) fn send(
        self,
        transaction: super::interaction_dump::Transaction,
    ) -> Result<(), String> {
        self.sender
            .try_send(Request {
                kind: RequestKind::Dump(transaction),
                catalog: self.catalog,
                context: self.context,
                notification: self.notification,
                #[cfg(test)]
                observer: None,
                #[cfg(test)]
                reply_gate: None,
            })
            .map_err(|_| "Interaction statistics request is already pending".to_owned())?;
        event_trace::notify_collector();
        Ok(())
    }
}

struct DumpCheck<'a> {
    permit: &'a WorkerPermit,
    cancelled: &'a super::interaction_dump::RequestCancellation,
    /// The requesting session's catalog, which names dumped resources.
    catalog: &'a crate::mode::Catalog,
}
impl DumpCheck<'_> {
    fn check(&self) -> Result<(), String> {
        self.cancelled.check(self.permit)
    }
}

/// Platform memory, sampled on the collector thread with no
/// allocation, so it can run for every completed interaction record. On
/// Linux each sample is one `pread` at offset 0 of `/proc/self/statm`,
/// opened once, into a fixed stack buffer; on Darwin it is one
/// `proc_pidinfo` task-info call. WASIX reads shared guest linear-memory pages.
/// Other platforms have no source.
pub(super) struct ProcessMemory {
    #[cfg(target_os = "linux")]
    file: std::fs::File,
    #[cfg(target_os = "linux")]
    page_kib: u64,
    #[cfg(target_os = "macos")]
    pid: libc::c_int,
}

/// Where [`ProcessMemory`] reads from on this platform, for the dump and
/// the statistics buffer; `None` where no source exists.
pub(super) const MEMORY_SOURCE: Option<&str> = if cfg!(target_os = "linux") {
    Some("/proc/self/statm resident pages")
} else if cfg!(target_os = "macos") {
    Some("proc_pidinfo PROC_PIDTASKINFO resident size")
} else if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
    Some("WebAssembly memory.size (64 KiB pages)")
} else {
    None
};

pub(super) const MEMORY_LABEL: &str = if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
    "Wasm linear memory"
} else {
    "Resident memory"
};

pub(super) const MEMORY_IDLE_LABEL: &str =
    if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
        "Idle Wasm linear memory · wall time"
    } else {
        "Idle resident memory · wall time"
    };

pub(super) const MEMORY_METRIC: &str = if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
    "wasm_linear_memory"
} else {
    "resident_set"
};

pub(super) const MEMORY_AXIS: &str = if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
    "Linear"
} else {
    "RSS"
};

pub(super) const MEMORY_SCOPE: &str = if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
    "linear memory capacity of this guest and its threads; excludes live allocation counts, physical residency, Wasmer runtime, browser DOM and other guest processes; periodic collector samples by default, per interaction with full usage capture"
} else {
    "periodic collector samples by default, per interaction with full usage capture; includes freed heap the allocator retains"
};

#[cfg(any(all(target_os = "wasi", target_vendor = "wasmer"), test))]
fn wasm_pages_kib(pages: usize) -> u32 {
    u32::try_from(pages.saturating_mul(64)).unwrap_or(u32::MAX)
}

#[cfg(target_os = "linux")]
pub(super) fn page_size() -> usize {
    rustix::param::page_size()
}

impl ProcessMemory {
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    pub(super) fn open() -> Option<Self> {
        Some(Self {})
    }

    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    pub(super) fn sample_kib(&self) -> Option<u32> {
        Some(wasm_pages_kib(core::arch::wasm32::memory_size(0)))
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        all(target_os = "wasi", target_vendor = "wasmer")
    )))]
    pub(super) fn open() -> Option<Self> {
        None
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        all(target_os = "wasi", target_vendor = "wasmer")
    )))]
    pub(super) fn sample_kib(&self) -> Option<u32> {
        None
    }

    #[cfg(target_os = "macos")]
    pub(super) fn open() -> Option<Self> {
        let memory = Self {
            pid: std::process::id() as libc::pid_t,
        };
        memory.sample_kib().map(|_| memory)
    }

    /// Resident set size in KiB, or `None` when the call fails.
    #[cfg(target_os = "macos")]
    pub(super) fn sample_kib(&self) -> Option<u32> {
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: the buffer is a proc_taskinfo of exactly `size` bytes, and
        // the call writes at most that many.
        let written = unsafe {
            libc::proc_pidinfo(
                self.pid,
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // SAFETY: the call filled the whole struct, which was zeroed first.
        let bytes = unsafe { info.assume_init() }.pti_resident_size;
        Some(u32::try_from(bytes / 1024).unwrap_or(u32::MAX))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn open() -> Option<Self> {
        let file = std::fs::File::open("/proc/self/statm").ok()?;
        let page_kib = u64::try_from(page_size() / 1024)
            .ok()
            .filter(|kib| *kib > 0)?;
        Some(Self { file, page_kib })
    }

    /// Resident set size in KiB, or `None` when the read or parse fails.
    #[cfg(target_os = "linux")]
    pub(super) fn sample_kib(&self) -> Option<u32> {
        // statm holds seven decimal page counts; 160 bytes covers 20 digits each.
        let mut buffer = [0u8; 160];
        let length = std::os::unix::fs::FileExt::read_at(&self.file, &mut buffer, 0).ok()?;
        let pages = statm_resident_pages(&buffer[..length])?;
        Some(u32::try_from(pages.saturating_mul(self.page_kib)).unwrap_or(u32::MAX))
    }
}

/// The second field of `/proc/self/statm`: resident pages.
#[cfg(any(target_os = "linux", test))]
fn statm_resident_pages(text: &[u8]) -> Option<u64> {
    let mut fields = text.split(|byte| *byte == b' ');
    fields.next()?;
    let field = fields.next()?;
    if field.is_empty() {
        return None;
    }
    field.iter().try_fold(0u64, |value, byte| {
        byte.is_ascii_digit().then(|| {
            value
                .saturating_mul(10)
                .saturating_add(u64::from(byte - b'0'))
        })
    })
}

/// One collector-owned periodic sample shared by busy records and idle sampling.
#[derive(Default)]
struct MemorySamples {
    last_attempt: Option<Instant>,
    latest: Option<(Instant, u32)>,
}

impl MemorySamples {
    fn refresh(&mut self, now: Instant, force: bool, read: impl FnOnce() -> Option<u32>) -> bool {
        if !force
            && self
                .last_attempt
                .is_some_and(|last| now.saturating_duration_since(last) < MEMORY_INTERVAL)
        {
            return false;
        }
        // Failed reads are rate-limited too; retain any older successful sample.
        self.last_attempt = Some(now);
        let Some(kib) = read() else {
            return false;
        };
        self.latest = Some((now, kib));
        true
    }

    fn latest(&self, now: Instant) -> Option<(u32, u32, Instant)> {
        self.latest.map(|(at, kib)| {
            (
                kib,
                u32::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(u32::MAX),
                at,
            )
        })
    }
}

struct Aggregate {
    settings: super::config::Telemetry,
    /// Collector-only platform memory source; `None` when unavailable or in fixtures.
    memory: Option<ProcessMemory>,
    memory_samples: MemorySamples,
    full_usage: bool,
    statistics: Statistics,
    pending_contexts: super::interaction_event_context::PendingContexts,
    trace: VecDeque<Record>,
    trace_capacity: usize,
    records: u64,
    retained_total: u64,
    starts: HashMap<event_trace::EventId, Instant>,
    start_order: VecDeque<event_trace::EventId>,
    pending_ends: HashMap<event_trace::EventId, Record>,
    end_order: VecDeque<event_trace::EventId>,
    pending_presentations:
        HashMap<event_trace::EventId, super::interaction_statistics::Presentation>,
    presentation_order: VecDeque<event_trace::EventId>,
    starts_evicted: u64,
    ends_evicted: u64,
}

impl Default for Aggregate {
    fn default() -> Self {
        Self::with_settings(super::config::Telemetry::default())
    }
}

impl Aggregate {
    fn with_settings(settings: super::config::Telemetry) -> Self {
        assert!(settings.span_capacity > 0, "trace retention is nonempty");
        Self {
            settings,
            memory: None,
            memory_samples: MemorySamples::default(),
            full_usage: false,
            statistics: Statistics::with_capacity(settings.recent_capacity),
            pending_contexts: super::interaction_event_context::PendingContexts::with_capacity(
                MATCH_CAPACITY,
            ),
            trace: VecDeque::with_capacity(settings.span_capacity),
            trace_capacity: settings.span_capacity,
            records: 0,
            retained_total: 0,
            starts: HashMap::with_capacity(MATCH_CAPACITY),
            start_order: VecDeque::with_capacity(MATCH_CAPACITY),
            pending_ends: HashMap::with_capacity(MATCH_CAPACITY),
            end_order: VecDeque::with_capacity(MATCH_CAPACITY),
            pending_presentations: HashMap::with_capacity(MATCH_CAPACITY),
            presentation_order: VecDeque::with_capacity(MATCH_CAPACITY),
            starts_evicted: 0,
            ends_evicted: 0,
        }
    }

    fn record(&mut self, record: Record) {
        if !self.full_usage && self.memory.is_some() {
            self.refresh_memory(Instant::now(), false);
        }
        self.records = self.records.saturating_add(1);
        if let Some(id) = super::interaction_event_context::record_event_id(record) {
            if !self.statistics.observe_context(id, record) {
                self.pending_contexts.observe(id, record);
            }
        }
        if let Record::Presentation {
            id,
            rows,
            kept_body_rows,
            ..
        } = record
        {
            let presentation = super::interaction_statistics::Presentation {
                rows_written: rows,
                kept_body_rows,
            };
            if !self.statistics.observe_presentation(id, presentation) {
                if !self.pending_presentations.contains_key(&id) {
                    if self.presentation_order.len() == MATCH_CAPACITY {
                        let pending = &self.pending_presentations;
                        self.presentation_order
                            .retain(|id| pending.contains_key(id));
                    }
                    if self.presentation_order.len() == MATCH_CAPACITY {
                        let old = self.presentation_order.pop_front().unwrap();
                        self.pending_presentations.remove(&old);
                    }
                    self.presentation_order.push_back(id);
                }
                self.pending_presentations.insert(id, presentation);
            }
        }
        match record {
            Record::EventStarted { id, at, .. } => {
                self.push_trace(record);
                if let Some(end) = self.pending_ends.remove(&id) {
                    self.complete(end, at);
                } else if let Some(start) = self.starts.get_mut(&id) {
                    *start = (*start).min(at);
                } else {
                    if self.start_order.len() == MATCH_CAPACITY {
                        // Completed IDs are tombstones, not outstanding starts.
                        // Compact only at the fixed bound on the collector thread.
                        let starts = &self.starts;
                        self.start_order.retain(|id| starts.contains_key(id));
                    }
                    if self.start_order.len() == MATCH_CAPACITY {
                        if let Some(old) = self.start_order.pop_front() {
                            if self.starts.remove(&old).is_some() {
                                self.starts_evicted = self.starts_evicted.saturating_add(1);
                            }
                        }
                    }
                    self.start_order.push_back(id);
                    self.starts.insert(id, at);
                }
            }
            Record::EventEnded { id, .. } => {
                if let Some(start) = self.starts.remove(&id) {
                    self.complete(record, start);
                } else {
                    if self.end_order.len() == MATCH_CAPACITY {
                        let ends = &self.pending_ends;
                        self.end_order.retain(|id| ends.contains_key(id));
                    }
                    if self.end_order.len() == MATCH_CAPACITY {
                        if let Some(old) = self.end_order.pop_front() {
                            if self.pending_ends.remove(&old).is_some() {
                                self.ends_evicted = self.ends_evicted.saturating_add(1);
                            }
                        }
                    }
                    self.end_order.push_back(id);
                    self.pending_ends.insert(id, record);
                }
            }
            _ => self.push_trace(record),
        }
    }

    fn complete(&mut self, mut record: Record, start: Instant) {
        if let Record::EventEnded {
            id,
            class,
            origin,
            outcome,
            started,
            ended,
            first_response,
            ..
        } = &mut record
        {
            *started = start;
            let presentation = self.pending_presentations.remove(id);
            if *class == event_trace::EventClass::Interaction {
                let mut context = self.pending_contexts.take(*id).unwrap_or_default();
                context.observe(Record::EventEnded {
                    id: *id,
                    class: *class,
                    origin: *origin,
                    outcome: *outcome,
                    started: *started,
                    ended: *ended,
                    first_response: *first_response,
                });
                self.statistics.record_event_with_context(
                    Some(*id),
                    kind(*origin),
                    outcome_kind(*outcome),
                    ended.saturating_duration_since(start),
                    first_response.map(|at| at.saturating_duration_since(start)),
                    context,
                );
                if let Some(presentation) = presentation {
                    self.statistics.observe_presentation(*id, presentation);
                }
                let now = Instant::now();
                let refreshed = self.full_usage && self.refresh_memory(now, true);
                if !self.full_usage || refreshed {
                    if let Some((kib, age_ms, sampled_at)) = self.memory_samples.latest(now) {
                        self.statistics.record_memory(kib, age_ms, sampled_at);
                    }
                }
            } else {
                self.pending_contexts.take(*id);
            }
        }
        self.push_trace(record);
    }

    fn refresh_memory(&mut self, now: Instant, force: bool) -> bool {
        let memory = &self.memory;
        self.memory_samples.refresh(now, force, || {
            memory.as_ref().and_then(ProcessMemory::sample_kib)
        })
    }

    /// An idle sample goes to its own ring on a wall-time axis. It is never an
    /// interaction record: no ordinal, no trace record, no latency statistics.
    fn idle_memory_sample(&mut self, now: Instant, since_epoch: Duration) {
        if self.refresh_memory(now, false) {
            if let Some((kib, _, sampled_at)) = self.memory_samples.latest(now) {
                let at_ms = u32::try_from(since_epoch.as_millis()).unwrap_or(u32::MAX);
                self.statistics.record_idle_memory(at_ms, kib, sampled_at);
            }
        }
    }

    fn push_trace(&mut self, record: Record) {
        if self.trace.len() == self.trace_capacity {
            self.trace.pop_front();
        }
        self.trace.push_back(record);
        self.retained_total = self.retained_total.saturating_add(1);
    }

    /// Writes the report as one JSON object, field order fixed. Only one
    /// record's value tree exists at a time: the trace, retained context
    /// records and spans are serialized lazily. A compact span patch index
    /// and retained-context preparation remain proportional to retained data.
    #[cfg(test)]
    fn dump(
        &self,
        epoch: Instant,
        unix_epoch: SystemTime,
        dropped: u64,
        permit: &WorkerPermit,
    ) -> Result<String, String> {
        let mut out = Vec::with_capacity(DUMP_INITIAL_BYTES);
        let cancelled = super::interaction_dump::RequestCancellation::default();
        let catalog = crate::mode::Catalog::default();
        let check = DumpCheck {
            permit,
            cancelled: &cancelled,
            catalog: &catalog,
        };
        let result = self.write_dump(&mut out, epoch, unix_epoch, dropped, &check);
        // A cancelled permit surfaces as a serializer error; report its own message.
        permit.check()?;
        result.map_err(|error| error.to_string())?;
        String::from_utf8(out).map_err(|error| error.to_string())
    }

    fn write_dump(
        &self,
        out: &mut dyn Write,
        epoch: Instant,
        unix_epoch: SystemTime,
        dropped: u64,
        permit: &DumpCheck<'_>,
    ) -> serde_json::Result<()> {
        // The statistics object opens the document; the report's own fields
        // follow it inside the same object.
        let statistics = self
            .statistics
            .dump_json_checked(&mut || permit.check())
            .map_err(serde::ser::Error::custom)?;
        let open = statistics
            .strip_suffix('}')
            .expect("statistics dump is a nonempty JSON object");
        out.write_all(open.as_bytes())
            .map_err(serde_json::Error::io)?;
        let contexts = self
            .statistics
            .context_records_checked(&mut || permit.check())
            .map_err(serde::ser::Error::custom)?;
        let patches = self
            .span_patches(permit)
            .map_err(serde::ser::Error::custom)?;
        let field = |out: &mut dyn Write, key: &str, value: &dyn ErasedSerialize| {
            out.write_all(b",").map_err(serde_json::Error::io)?;
            serde_json::to_writer(&mut *out, key)?;
            out.write_all(b":").map_err(serde_json::Error::io)?;
            value.write(out)
        };
        field(out, "memory_budget", &self.memory_budget())?;
        field(
            out,
            "retained_event_contexts",
            &RetainedContexts {
                recent_capacity: self.settings.recent_capacity,
                records: Records {
                    records: &contexts,
                    epoch,
                    permit,
                },
            },
        )?;
        field(
            out,
            "interaction_population",
            &json!({
                "included_class": "interaction",
                "excluded_classes": ["animation", "diagnostic"],
                "raw_trace_includes_animations": true,
            }),
        )?;
        field(
            out,
            "trace",
            &TraceSection {
                aggregate: self,
                dropped,
                epoch,
                permit,
            },
        )?;
        field(
            out,
            "resourceSpans",
            &ResourceSpans(Spans {
                aggregate: self,
                patches: &patches,
                epoch,
                unix_epoch,
                permit,
            }),
        )?;
        field(
            out,
            "trace_format",
            &json!({
                "semantics": "OpenTelemetry-compatible trace/span/event/link model; custom JSON report, not an OTLP wire envelope",
                "incomplete_retention": "root spans without retained event ends are omitted; parents, events and links may be missing after bounded retention or transport loss",
            }),
        )?;
        out.write_all(b"}").map_err(serde_json::Error::io)?;
        Ok(())
    }

    fn memory_budget(&self) -> Value {
        json!({
            "record_bytes": event_trace::RECORD_BYTES,
            "batch_bytes": event_trace::BATCH_BYTES,
            "capture_per_thread": {
                "effective_record_capacity": self.settings.capture_capacity,
                "fixed_record_capacity": event_trace::RECORDS_PER_BATCH,
                "fixed_batch_bytes": event_trace::BATCH_BYTES,
                "fixed_capture_bytes": event_trace::CAPTURE_BYTES,
            },
            "queued_batches": {
                "configured_capacity": self.settings.queued_batches,
                "payload_budget_bytes": self.settings.queued_batches * event_trace::BATCH_BYTES,
            },
            "retained_trace": {
                "configured_record_capacity": self.trace_capacity,
                "allocated_record_capacity": self.trace.capacity(),
                "configured_payload_bytes": self.trace_capacity * event_trace::RECORD_BYTES,
                "allocated_payload_bytes": self.trace.capacity() * event_trace::RECORD_BYTES,
            },
            "recent_samples": self.statistics.memory_capacity_report(),
            "pending_event_contexts": {
                "configured_event_capacity": self.pending_contexts.capacity(),
                "allocated_payload_bytes": self.pending_contexts.allocated_bytes(),
                "events_evicted": self.pending_contexts.evictions(),
            },
            "scope": "platform payload sizes; capture is per participating thread; excludes allocator/channel bookkeeping, correlation maps, fixed statistics, and explicit dump serialization",
        })
    }

    /// Pairs of (span ordinal, trace index) for every record that adds an
    /// attribute, event or link to a retained span, in trace order. Spans are
    /// numbered by their position among span-producing records; when two
    /// records share a span id the later one owns the patches, as before.
    fn span_patches(&self, permit: &DumpCheck<'_>) -> Result<Vec<(usize, usize)>, String> {
        let mut ordinals = HashMap::new();
        let mut count = 0usize;
        for (index, record) in self.trace.iter().enumerate() {
            if index.is_multiple_of(256) {
                permit.check()?;
            }
            if let Some(span) = span_owner_id(record) {
                ordinals.insert(span, count);
                count += 1;
            }
        }
        let mut patches = Vec::new();
        for (index, record) in self.trace.iter().enumerate() {
            if index.is_multiple_of(256) {
                permit.check()?;
            }
            if let Some(ordinal) = patch_owner(record).and_then(|owner| ordinals.get(&owner)) {
                patches.push((*ordinal, index));
            }
        }
        // Stable: records for one span stay in trace order.
        patches.sort_by_key(|(ordinal, _)| *ordinal);
        Ok(patches)
    }
}

/// Initial dump buffer; typical dumps are a few MB, and growth is amortized.
#[cfg(test)]
const DUMP_INITIAL_BYTES: usize = 1 << 20;

/// Object-safe view of `Serialize` so one helper can write differently typed fields.
trait ErasedSerialize {
    fn write(&self, out: &mut dyn Write) -> serde_json::Result<()>;
}

impl<T: Serialize> ErasedSerialize for T {
    fn write(&self, out: &mut dyn Write) -> serde_json::Result<()> {
        serde_json::to_writer(out, self)
    }
}

fn cancel_check<E: serde::ser::Error>(index: usize, permit: &DumpCheck<'_>) -> Result<(), E> {
    if index.is_multiple_of(256) {
        permit.check().map_err(E::custom)?;
    }
    Ok(())
}

/// Trace-style records serialized one value at a time.
struct Records<'a, C> {
    records: &'a C,
    epoch: Instant,
    permit: &'a DumpCheck<'a>,
}

impl<'a, C> Serialize for Records<'a, C>
where
    &'a C: IntoIterator<Item = &'a Record>,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for (index, record) in self.records.into_iter().enumerate() {
            cancel_check(index, self.permit)?;
            seq.serialize_element(&record_json(*record, self.epoch, self.permit.catalog))?;
        }
        seq.end()
    }
}

struct RetainedContexts<'a> {
    recent_capacity: usize,
    records: Records<'a, VecDeque<Record>>,
}

impl Serialize for RetainedContexts<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry(
            "scope",
            "latest semantic context owned by each retained interaction; independent of raw span retention",
        )?;
        map.serialize_entry("event_capacity", &self.recent_capacity)?;
        map.serialize_entry("records", &self.records)?;
        map.end()
    }
}

struct TraceSection<'a> {
    aggregate: &'a Aggregate,
    dropped: u64,
    epoch: Instant,
    permit: &'a DumpCheck<'a>,
}

impl Serialize for TraceSection<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let aggregate = self.aggregate;
        let epoch = self.epoch;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("time_unit", "nanoseconds since program main entry")?;
        map.serialize_entry("record_capacity", &aggregate.trace_capacity)?;
        map.serialize_entry("total_records_received", &aggregate.records)?;
        map.serialize_entry(
            "old_records_evicted",
            &aggregate
                .retained_total
                .saturating_sub(aggregate.trace.len() as u64),
        )?;
        map.serialize_entry("transport_records_dropped", &self.dropped)?;
        map.serialize_entry("unmatched_start_capacity", &MATCH_CAPACITY)?;
        map.serialize_entry("unmatched_starts_retained", &aggregate.starts.len())?;
        map.serialize_entry("unmatched_starts_evicted", &aggregate.starts_evicted)?;
        map.serialize_entry("ends_missing_start_evicted", &aggregate.ends_evicted)?;
        map.serialize_entry("ends_waiting_for_start", &PendingEnds { aggregate, epoch })?;
        map.serialize_entry(
            "snapshot_cutoff",
            "bounded accepted batch prefix; concurrent publications may be included or deferred; unpublished TLS records are excluded",
        )?;
        map.serialize_entry(
            "correlation",
            "event_id joins event start/end, spans and milestones; parent_span_id joins nested spans; thread_id identifies span execution",
        )?;
        map.serialize_entry(
            "records",
            &Records {
                records: &aggregate.trace,
                epoch,
                permit: self.permit,
            },
        )?;
        map.end()
    }
}

struct PendingEnds<'a> {
    aggregate: &'a Aggregate,
    epoch: Instant,
}

impl Serialize for PendingEnds<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let epoch = self.epoch;
        serializer.collect_seq(self.aggregate.pending_ends.values().map(|record| match *record {
            Record::EventEnded {id, class, origin, outcome, ended, first_response, ..} => json!({
                "event_id": id.0, "class": class, "origin": kind(origin), "outcome": outcome_kind(outcome),
                "start_ns": null,
                "end_ns": ended.saturating_duration_since(epoch).as_nanos().to_string(),
                "first_response_ns": first_response.map(|at| at.saturating_duration_since(epoch).as_nanos().to_string()),
            }),
            _ => unreachable!("pending end map contains only event ends"),
        }))
    }
}

/// `[{resource, scopeSpans: [{scope, spans}]}]` around the lazy span list.
struct ResourceSpans<'a>(Spans<'a>);

impl Serialize for ResourceSpans<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Scope<'a, 'b>(&'b Spans<'a>);
        impl Serialize for Scope<'_, '_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("scope", &json!({"name": "peregrine.event_trace"}))?;
                map.serialize_entry("spans", self.0)?;
                map.end()
            }
        }
        struct Resource<'a, 'b>(&'b Spans<'a>);
        impl Serialize for Resource<'_, '_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry(
                    "resource",
                    &json!({"attributes": [{"key": "service.name", "value": {"stringValue": "peregrine"}}]}),
                )?;
                map.serialize_entry("scopeSpans", &[Scope(self.0)])?;
                map.end()
            }
        }
        serializer.collect_seq([Resource(&self.0)])
    }
}

/// Spans in trace order, each with its attributes, events and links applied
/// from the compact patch index just before it is written.
struct Spans<'a> {
    aggregate: &'a Aggregate,
    patches: &'a [(usize, usize)],
    epoch: Instant,
    unix_epoch: SystemTime,
    permit: &'a DumpCheck<'a>,
}

impl Serialize for Spans<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let trace = &self.aggregate.trace;
        let mut seq = serializer.serialize_seq(None)?;
        let mut ordinal = 0usize;
        let mut cursor = 0usize;
        for (index, record) in trace.iter().enumerate() {
            cancel_check(index, self.permit)?;
            let Some(mut span) = span_value(*record, self.epoch, self.unix_epoch) else {
                continue;
            };
            while let Some(&(owner, at)) = self.patches.get(cursor) {
                if owner != ordinal {
                    break;
                }
                apply_patch(
                    &mut span,
                    trace[at],
                    (self.epoch, self.unix_epoch),
                    self.permit.catalog,
                );
                cursor += 1;
            }
            seq.serialize_element(&span)?;
            ordinal += 1;
        }
        seq.end()
    }
}

fn unix_ns(epoch: Instant, unix_epoch: SystemTime, at: Instant) -> String {
    unix_epoch
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .saturating_add(at.saturating_duration_since(epoch).as_nanos())
        .to_string()
}

/// Span id of a record that produces a span.
fn span_owner_id(record: &Record) -> Option<event_trace::SpanId> {
    match *record {
        Record::EventEnded { id, .. } => Some(Context::root(id).span_id),
        Record::Span { span, .. } => Some(span),
        _ => None,
    }
}

/// Span id a record adds an attribute, event or link to.
fn patch_owner(record: &Record) -> Option<event_trace::SpanId> {
    match *record {
        Record::Command { context, .. }
        | Record::Link { context, .. }
        | Record::Attribute { context, .. } => Some(context.span_id),
        Record::StartupRequest { id, .. }
        | Record::Resource { id, .. }
        | Record::Presentation { id, .. }
        | Record::Milestone { id, .. } => Some(Context::root(id).span_id),
        _ => None,
    }
}

fn span_value(record: Record, epoch: Instant, unix_epoch: SystemTime) -> Option<Value> {
    let unix_ns = |at: Instant| unix_ns(epoch, unix_epoch, at);
    match record {
        Record::EventEnded {
            id,
            class,
            origin,
            outcome,
            started,
            ended,
            ..
        } => {
            let context = Context::root(id);
            let status = match outcome {
                event_trace::Outcome::Presented | event_trace::Outcome::NoChange => {
                    event_trace::Status::Ok
                }
                event_trace::Outcome::Failed => event_trace::Status::Error,
                _ => event_trace::Status::Unset,
            };
            Some(json!({
                "traceId": trace_id(context), "spanId": span_id(context),
                "name": format!("event.{origin:?}"), "kind": "INTERNAL",
                "startTimeUnixNano": unix_ns(started), "endTimeUnixNano": unix_ns(ended),
                "attributes": [{"key": "pere.event_id", "value": {"intValue": id.0.to_string()}},
                    {"key": "pere.event.class", "value": {"stringValue": serde_json::to_value(class).unwrap()}},
                    {"key": "pere.origin", "value": {"stringValue": serde_json::to_value(origin).unwrap()}},
                    {"key": "pere.outcome", "value": {"stringValue": serde_json::to_value(outcome).unwrap()}}],
                "events": [], "links": [], "status": {"code": status_code(status)},
            }))
        }
        Record::Span {
            id,
            span,
            trace_id,
            parent,
            phase,
            start,
            end,
            thread,
            status,
            ..
        } => Some(json!({
            "traceId": format!("{:032x}", trace_id.0), "spanId": format!("{:016x}", span.0),
            "parentSpanId": parent.map(|id| format!("{:016x}", id.0)),
            "name": serde_json::to_value(phase).unwrap(), "kind": "INTERNAL",
            "startTimeUnixNano": unix_ns(start), "endTimeUnixNano": unix_ns(end),
            "attributes": [{"key": "pere.event_id", "value": {"intValue": id.0.to_string()}},
                {"key": "thread.id", "value": {"intValue": thread.to_string()}}],
            "events": [], "links": [], "status": {"code": status_code(status)},
        })),
        _ => None,
    }
}

/// Adds the attribute, event or link a record carries to its (already
/// resolved) span value. A command record replaces any earlier command
/// attribute and moves it to the end.
fn apply_patch(
    span: &mut Value,
    record: Record,
    (epoch, unix_epoch): (Instant, SystemTime),
    catalog: &crate::mode::Catalog,
) {
    let unix_ns = |at: Instant| unix_ns(epoch, unix_epoch, at);
    if let Record::Command {
        namespace,
        mode,
        name,
        ..
    } = record
    {
        let attributes = span["attributes"].as_array_mut().expect("span attributes");
        attributes.retain(|value| value["key"] != "pere.command");
        attributes.push(json!({"key":"pere.command", "value": {"stringValue": super::interaction_details::command_label(namespace, mode, name)}}));
        return;
    }
    let (collection, value) = match record {
        Record::StartupRequest { target, .. } => (
            "attributes",
            json!({"key":"pere.startup.request","value":{"stringValue":super::interaction_details::startup_label(target)}}),
        ),
        Record::Resource {
            role,
            original_len,
            bytes,
            truncated,
            ..
        } => (
            "events",
            json!({"name":"resource evidence", "attributes":[
                {"key":"pere.resource.role","value":{"stringValue":serde_json::to_value(role).unwrap()}},
                {"key":"pere.resource.snapshot","value":{"stringValue":super::interaction_details::resource_label(catalog,original_len,&bytes,truncated)}},
                {"key":"pere.resource.truncated","value":{"boolValue":truncated}},
            ]}),
        ),
        Record::Presentation {
            frame,
            serial,
            at,
            changed,
            rows,
            bytes,
            kept_body_rows,
            ..
        } => (
            "events",
            json!({
                "name": "presentation", "timeUnixNano": unix_ns(at),
                "attributes": [
                    {"key": "pere.presentation.frame", "value": {"intValue": frame.to_string()}},
                    {"key": "pere.presentation.serial", "value": {"intValue": serial.to_string()}},
                    {"key": "pere.presentation.changed", "value": {"boolValue": changed}},
                    {"key": "pere.presentation.rows", "value": {"intValue": rows.to_string()}},
                    {"key": "pere.presentation.bytes", "value": {"intValue": bytes.to_string()}},
                    {"key": "pere.presentation.kept_body_rows", "value": {"boolValue": kept_body_rows}},
                ],
            }),
        ),
        Record::Milestone { name, at, .. } => (
            "events",
            json!({
                "name": serde_json::to_value(name).unwrap(), "timeUnixNano": unix_ns(at), "attributes": [],
            }),
        ),
        Record::Link { target, .. } => (
            "links",
            json!({
                "traceId": trace_id(target), "spanId": span_id(target), "attributes": [],
            }),
        ),
        Record::Attribute { key, value, .. } => (
            "attributes",
            json!({
                "key": key, "value": attribute_value(value),
            }),
        ),
        _ => return,
    };
    span[collection]
        .as_array_mut()
        .expect("span collection is an array")
        .push(value);
}

fn collect(
    mut reader: Reader,
    requests: Receiver<Request>,
    mut replies: Replies,
    settings: super::config::Telemetry,
    memory_sampling: &AtomicBool,
    full_usage: bool,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let mut aggregate = Aggregate::with_settings(settings);
    aggregate.memory = ProcessMemory::open();
    aggregate.full_usage = full_usage;
    reader.set_current_thread_waker();
    let epoch = reader.epoch();
    let unix_epoch = reader.unix_epoch();
    let counters = reader.counter_handle();
    let mut snapshot_version = 0u64;
    loop {
        permit.check()?;
        match requests.try_recv() {
            Ok(request) => {
                // The UI flushes before requesting a report. Drain a bounded
                // accepted prefix without imposing a publication lock or fence.
                for _ in 0..512 {
                    permit.check()?;
                    match reader.try_recv() {
                        Ok(batch) => {
                            for record in batch.records[..batch.len].iter().flatten() {
                                aggregate.record(*record);
                            }
                        }
                        Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                    }
                }
                let _context = request.context.map(event_trace::context_guard);
                // Source and directory startup can create the collector before
                // terminal ownership. Each request supplies its live session.
                let _notification = request.notification.install();
                let reply = match request.kind {
                    RequestKind::Snapshot(width) => {
                        #[cfg(test)]
                        if request.observer.is_some() {
                            for index in 0..65_536 {
                                aggregate.statistics.record(
                                    Kind::Key,
                                    Outcome::Presented,
                                    Duration::from_micros(index + 1),
                                );
                            }
                        }
                        let report_trace = aggregate
                            .statistics
                            .report_trace(&aggregate.trace, permit)?;
                        let details = super::interaction_details::slow_interactions(
                            &report_trace,
                            &aggregate.statistics.recent_events(),
                            super::interaction_details::Retention {
                                transport_dropped: counters.dropped_count(),
                                records_evicted: aggregate
                                    .retained_total
                                    .saturating_sub(aggregate.trace.len() as u64),
                                unmatched_starts_evicted: aggregate.starts_evicted,
                                unmatched_ends_evicted: aggregate.ends_evicted,
                            },
                            &request.catalog,
                            permit,
                        )?;
                        let mut transport = crate::org_node::OrgNode::new(None, "Trace transport");
                        transport
                            .body
                            .push(crate::org_node::OrgBlock::Paragraph(vec![format!(
                            "Lost trace records: {}. Trace retention: {} of {} received records.",
                            counters.dropped_count(), aggregate.trace.len(), aggregate.records,
                        )
                            .into()]));
                        let mut snapshot = aggregate.statistics.snapshot_details(
                            width,
                            memory_sampling.load(Ordering::Relaxed),
                            vec![transport, details],
                            &super::interaction_details::command_names(&report_trace, permit)?,
                            std::sync::Arc::new(
                                super::interaction_chart_selection::FrozenDetails {
                                    trace: report_trace,
                                    samples: aggregate.statistics.recent_events(),
                                    catalog: request.catalog.clone(),
                                },
                            ),
                            permit,
                            #[cfg(test)]
                            request.observer.as_deref(),
                        )?;
                        permit.check()?;
                        snapshot_version = snapshot_version.saturating_add(1);
                        snapshot.version = snapshot_version;
                        Reply::Snapshot(snapshot)
                    }
                    RequestKind::Dump(mut transaction) => {
                        let cancelled = transaction.cancellation();
                        let check = DumpCheck {
                            permit,
                            cancelled: &cancelled,
                            catalog: &request.catalog,
                        };
                        let result = aggregate
                            .write_dump(
                                transaction.writer(),
                                epoch,
                                unix_epoch,
                                counters.dropped_count(),
                                &check,
                            )
                            .map_err(|error| error.to_string());
                        transaction.finish(result, permit);
                        continue;
                    }
                };
                #[cfg(test)]
                if let Some(gate) = &request.reply_gate {
                    gate.reached.send(()).expect("reply gate receiver");
                    gate.release
                        .recv_timeout(Duration::from_secs(5))
                        .expect("reply gate release");
                }
                if !replies.publish(reply) {
                    return Ok(());
                }
                #[cfg(test)]
                if let Some(observer) = &request.observer {
                    observer.replies.fetch_add(1, Ordering::SeqCst);
                }
                crate::wake::result_ready_for(crate::wake::COLLECTOR_RESULTS);
                #[cfg(test)]
                if let Some(gate) = request.reply_gate {
                    let _ = gate.published.send(());
                }
            }
            Err(TryRecvError::Disconnected) => return Ok(()),
            Err(TryRecvError::Empty) => match reader.try_recv() {
                Ok(batch) => {
                    for record in batch.records[..batch.len].iter().flatten() {
                        aggregate.record(*record);
                    }
                }
                Err(TryRecvError::Empty) => {
                    // Off, this is one relaxed load per existing wakeup.
                    if memory_sampling.load(Ordering::Relaxed) {
                        let now = Instant::now();
                        aggregate.idle_memory_sample(now, now.saturating_duration_since(epoch));
                    }
                    std::thread::park_timeout(CANCEL_POLL)
                }
                Err(TryRecvError::Disconnected) => return Ok(()),
            },
        }
    }
}

fn kind(origin: Origin) -> Kind {
    match origin {
        Origin::AsyncPreview => Kind::AsyncPreview,
        Origin::Startup => Kind::Startup,
        Origin::Key => Kind::Key,
        Origin::Mouse => Kind::Mouse,
        Origin::Wheel => Kind::Wheel,
        Origin::Resize => Kind::Resize,
        Origin::Focus => Kind::Focus,
        Origin::Paste => Kind::Paste,
        Origin::Timer => Kind::Timer,
        Origin::File => Kind::File,
        Origin::Socket => Kind::Socket,
        Origin::Worker => Kind::Worker,
    }
}

fn outcome_kind(outcome: event_trace::Outcome) -> Outcome {
    match outcome {
        event_trace::Outcome::Presented => Outcome::Presented,
        event_trace::Outcome::Coalesced => Outcome::Coalesced,
        event_trace::Outcome::Cancelled => Outcome::Cancelled,
        event_trace::Outcome::NoChange => Outcome::NoChange,
        event_trace::Outcome::Failed => Outcome::Failed,
        event_trace::Outcome::Dropped => Outcome::Dropped,
        event_trace::Outcome::InputDropped => Outcome::InputDropped,
    }
}

fn record_json(record: Record, epoch: Instant, catalog: &crate::mode::Catalog) -> Value {
    let ns = |at: Instant| {
        at.saturating_duration_since(epoch)
            .as_nanos()
            .min(u64::MAX as u128) as u64
    };
    match record {
        Record::WorkBits { id, kind, mask } => json!({
            "type": "work_bits", "event_id": id.0, "kind": kind, "mask": mask,
        }),
        Record::InputDelivery {
            id,
            read_ns,
            publish_ns,
            wake_ns,
            admission_ns,
        } => json!({
            "type": "input_delivery", "event_id": id.0, "read_ns": read_ns, "publish_ns": publish_ns,
            "wake_ns": wake_ns, "admission_ns": admission_ns,
        }),
        Record::InputWaitState {
            id,
            cpu,
            placement,
            worker_bits,
            notification_generation,
        } => json!({
            "type": "input_wait_state", "event_id": id.0, "cpu": cpu, "placement": placement,
            "worker_bits": worker_bits, "notification_generation": notification_generation,
        }),
        Record::InputWait { id, wait } => json!({
            "type": "input_wait", "event_id": id.0, "wait": wait,
        }),
        Record::EventStarted { id, origin, at } => json!({
            "type": "event_started", "event_id": id.0, "origin": kind(origin), "at_ns": ns(at),
        }),
        Record::Span {
            id,
            span,
            parent,
            phase,
            start,
            end,
            thread,
            trace_id,
            kind,
            status,
        } => json!({
            "type": "span", "event_id": id.0, "span_id": span.0,
            "parent_span_id": parent.map(|id| id.0), "phase": format!("{phase:?}"),
            "start_ns": ns(start), "end_ns": ns(end), "thread_id": thread,
            "trace_id": format!("{:032x}", trace_id.0), "kind": kind, "status": status,
        }),
        Record::Milestone { id, name, at } => json!({
            "type": "milestone", "event_id": id.0, "name": format!("{name:?}"), "at_ns": ns(at),
        }),
        Record::Presentation {
            id,
            frame,
            serial,
            at,
            changed,
            rows,
            bytes,
            kept_body_rows,
        } => json!({
            "type": "presentation", "event_id": id.0, "at_ns": ns(at),
            "frame": frame, "serial": serial,
            "changed": changed, "rows": rows, "bytes": bytes,
            "kept_body_rows": kept_body_rows,
        }),
        Record::Link { context, target } => json!({
            "type": "link", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context),
            "target_trace_id": trace_id(target), "target_span_id": span_id(target),
        }),
        Record::ResultPublication {
            context,
            stage,
            reason,
            generation,
            frame,
            serial,
            at,
        } => json!({
            "type": "result_publication", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context),
            "stage": stage, "reason": reason, "generation": generation,
            "frame": frame, "serial": serial, "at_ns": ns(at),
        }),
        Record::PreviewOwner { id, frame, window } => json!({
            "type": "preview_owner", "event_id": id.0, "frame": frame, "window": window,
        }),
        Record::PreviewCause {
            id,
            initiating,
            command,
        } => json!({
            "type": "preview_cause", "event_id": id.0,
            "initiating_event_id": initiating.event_id.0,
            "initiating_trace_id": trace_id(initiating), "initiating_span_id": initiating.span_id.0,
            "command": command.map(|command| json!({"namespace": command.namespace, "mode": command.mode, "name": command.name})),
        }),
        Record::WorkerCause {
            id,
            initiating,
            command,
        } => json!({
            "type": "worker_cause", "event_id": id.0,
            "initiating_event_id": initiating.event_id.0,
            "initiating_trace_id": trace_id(initiating), "initiating_span_id": initiating.span_id.0,
            "command": command.map(|command| json!({"namespace": command.namespace, "mode": command.mode, "name": command.name})),
        }),
        Record::InputDisposition {
            id,
            status,
            handler,
        } => json!({
            "type": "input_disposition", "event_id": id.0, "status": status, "handler": handler,
        }),
        Record::InputMouse { id, mouse } => json!({
            "type": "input_mouse", "event_id": id.0,
            "gesture": super::keymap::mouse_label(mouse),
            "kind": format!("{:?}", mouse.kind), "modifier_bits": mouse.modifiers.bits(),
            "modifiers": format!("{:?}", mouse.modifiers),
            "column": mouse.column, "row": mouse.row, "coordinate_base": 0,
        }),
        Record::PointerTarget {
            id,
            frame,
            window,
            serial,
            region,
            point_byte,
            action,
        } => json!({
            "type": "pointer_target", "event_id": id.0, "frame": frame,
            "window": window.map(|(slot, generation)| json!({"slot":slot,"generation":generation})),
            "serial": serial, "region": region, "point_byte":point_byte, "action":action,
        }),
        Record::InputKey { id, key } => json!({
            "type": "input_key", "event_id": id.0,
            "key": super::keymap::key_label(key),
            "code": format!("{:?}", key.code),
            "modifiers": format!("{:?}", key.modifiers),
            "modifier_bits": key.modifiers.bits(),
            "kind": format!("{:?}", key.kind),
            "state_bits": key.state.bits(),
        }),
        Record::KeySequence {
            id,
            offset,
            len,
            total,
            keys,
        } => json!({
            "type": "key_sequence", "event_id": id.0,
            "offset": offset, "total": total,
            "keys": keys[..usize::from(len).min(keys.len())].iter()
                .map(|key| json!({"key":super::keymap::key_label(*key),
                    "code":format!("{:?}",key.code),"modifier_bits":key.modifiers.bits(),
                    "kind":format!("{:?}",key.kind),"state_bits":key.state.bits()})).collect::<Vec<_>>(),
        }),
        Record::StartupRequest { id, target } => json!({
            "type": "startup_request", "event_id": id.0, "target_kind": target.kind.name(),
            "line":target.line(), "column":target.column(), "zoom":target.zoom,
            "query":target.query(),
            "query_original_bytes":target.original_len,
        }),
        Record::OwnerMode { id, mode } => json!({
            "type": "owner_mode", "event_id": id.0,
            "namespace": mode.namespace.segments(), "name": mode.local,
        }),
        Record::Keymap {
            id,
            kind,
            mode,
            sequence_len,
        } => json!({
            "type": "keymap", "event_id": id.0, "kind": kind,
            "namespace": mode.map(|name| name.namespace.segments()),
            "name": mode.map(|name| name.local), "sequence_len": sequence_len,
        }),
        Record::Command {
            context,
            namespace,
            mode,
            name,
        } => json!({
            "type": "command", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context),
            "namespace": namespace, "mode": mode, "name": name,
        }),
        Record::CommandTrigger { context, identity } => json!({
            "type": "command_trigger", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context),
            "namespace": identity.namespace, "mode": identity.mode, "name": identity.name,
        }),
        Record::CommandImplementation { context, owner } => json!({
            "type": "command_implementation", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context),
            "namespace": owner.namespace.segments(), "name": owner.local,
        }),
        Record::Attribute {
            context,
            key,
            value,
        } => json!({
            "type": "attribute", "event_id": context.event_id.0,
            "trace_id": trace_id(context), "span_id": span_id(context), "key": key, "value": value,
        }),
        Record::Resource {
            id,
            role,
            original_len,
            bytes,
            truncated,
        } => json!({
            "type":"resource", "event_id":id.0,"role":role,
            "original_byte_length":original_len,"path_bytes":&bytes[..original_len.min(64) as usize],
            "truncated":truncated,"retained":"suffix",
            "display":super::interaction_details::resource_label(catalog,original_len,&bytes,truncated),
        }),
        Record::EventEnded {
            id,
            class,
            origin,
            outcome,
            started,
            ended,
            first_response,
        } => json!({
            "type": "event_ended", "event_id": id.0, "class": class, "origin": kind(origin),
            "outcome": outcome_kind(outcome), "start_ns": ns(started), "end_ns": ns(ended),
            "first_response_ns": first_response.map(ns),
        }),
        Record::ThreadUsage {
            id,
            capture,
            since,
            until,
            cpu_ns,
            involuntary,
            voluntary,
            cpu_start,
            cpu_end,
        } => json!({
            "type": "ui_thread_usage", "event_id": id.0, "capture": capture, "since_ns": ns(since),
            "until_ns": ns(until), "cpu_ns": (capture == event_trace::UsageCapture::Full).then_some(cpu_ns),
            "involuntary_context_switches": (capture == event_trace::UsageCapture::Full).then_some(involuntary),
            "voluntary_context_switches": (capture == event_trace::UsageCapture::Full).then_some(voluntary),
            "cpu_start": (cpu_start != u32::MAX).then_some(cpu_start),
            "cpu_end": (cpu_end != u32::MAX).then_some(cpu_end),
            "cpu_end_max_khz": super::interaction_details::cpu_max_khz(cpu_end),
        }),
    }
}

fn trace_id(context: Context) -> String {
    format!("{:032x}", context.trace_id.0)
}
fn span_id(context: Context) -> String {
    format!("{:016x}", context.span_id.0)
}
fn status_code(status: event_trace::Status) -> &'static str {
    match status {
        event_trace::Status::Unset => "UNSET",
        event_trace::Status::Ok => "OK",
        event_trace::Status::Error => "ERROR",
    }
}
fn attribute_value(value: event_trace::AttributeValue) -> Value {
    match value {
        event_trace::AttributeValue::Bool(value) => json!({"boolValue": value}),
        event_trace::AttributeValue::U64(value) => json!({"intValue": value.to_string()}),
        event_trace::AttributeValue::Text(value) => json!({"stringValue": value}),
    }
}

#[cfg(test)]
pub(super) mod tests;
