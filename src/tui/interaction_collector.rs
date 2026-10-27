//! Background-owned trace aggregation and explicitly requested frozen reports.
//! The UI only publishes bounded trace batches and requests; it never formats charts.
use super::interaction_statistics::{Kind, Outcome, Snapshot, Statistics};
use crate::event_trace::{self, Context, Origin, Reader, Record};
use crate::worker::{WorkerJob, WorkerPermit};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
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
    Dump(String),
    Error(String),
}

enum RequestKind {
    Snapshot(usize),
    Dump,
}

struct Request {
    kind: RequestKind,
    context: Option<Context>,
    notification: crate::wake::NotificationContext,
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
            },
            warning,
        )
    }

    pub(super) fn capture(&mut self, width: usize) -> bool {
        self.request(RequestKind::Snapshot(width))
    }

    pub(super) fn dump(&mut self) -> bool {
        self.request(RequestKind::Dump)
    }

    fn request(&mut self, kind: RequestKind) -> bool {
        if self.pending {
            return false;
        }
        let Some(service) = self.service.as_ref() else {
            return false;
        };
        let request = Request {
            kind,
            context: event_trace::current(),
            notification: crate::wake::NotificationContext::capture(),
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
            // SAFETY: getpid has no preconditions.
            pid: unsafe { libc::getpid() },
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
        // SAFETY: sysconf reads a process-constant configuration value and
        // has no memory-safety preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_kib = u64::try_from(page / 1024).ok().filter(|kib| *kib > 0)?;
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
    /// records and spans are serialized lazily, so peak heap is the output
    /// buffer plus a compact span patch index.
    fn dump(
        &self,
        epoch: Instant,
        unix_epoch: SystemTime,
        dropped: u64,
        permit: &WorkerPermit,
    ) -> Result<String, String> {
        let mut out = Vec::with_capacity(DUMP_INITIAL_BYTES);
        let result = self.write_dump(&mut out, epoch, unix_epoch, dropped, permit);
        // A cancelled permit surfaces as a serializer error; report its own message.
        permit.check()?;
        result.map_err(|error| error.to_string())?;
        String::from_utf8(out).map_err(|error| error.to_string())
    }

    fn write_dump(
        &self,
        out: &mut Vec<u8>,
        epoch: Instant,
        unix_epoch: SystemTime,
        dropped: u64,
        permit: &WorkerPermit,
    ) -> serde_json::Result<()> {
        // The statistics object opens the document; the report's own fields
        // follow it inside the same object.
        let statistics = self.statistics.dump_json();
        let open = statistics
            .strip_suffix('}')
            .expect("statistics dump is a nonempty JSON object");
        out.extend_from_slice(open.as_bytes());
        let contexts = self
            .statistics
            .context_records(permit)
            .map_err(serde::ser::Error::custom)?;
        let patches = self
            .span_patches(permit)
            .map_err(serde::ser::Error::custom)?;
        let field = |out: &mut Vec<u8>, key: &str, value: &dyn ErasedSerialize| {
            out.push(b',');
            serde_json::to_writer(&mut *out, key)?;
            out.push(b':');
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
        out.push(b'}');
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
    fn span_patches(&self, permit: &WorkerPermit) -> Result<Vec<(usize, usize)>, String> {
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
const DUMP_INITIAL_BYTES: usize = 1 << 20;

/// Object-safe view of `Serialize` so one helper can write differently typed fields.
trait ErasedSerialize {
    fn write(&self, out: &mut Vec<u8>) -> serde_json::Result<()>;
}

impl<T: Serialize> ErasedSerialize for T {
    fn write(&self, out: &mut Vec<u8>) -> serde_json::Result<()> {
        serde_json::to_writer(out, self)
    }
}

fn cancel_check<E: serde::ser::Error>(index: usize, permit: &WorkerPermit) -> Result<(), E> {
    if index.is_multiple_of(256) {
        permit.check().map_err(E::custom)?;
    }
    Ok(())
}

/// Trace-style records serialized one value at a time.
struct Records<'a, C> {
    records: &'a C,
    epoch: Instant,
    permit: &'a WorkerPermit,
}

impl<'a, C> Serialize for Records<'a, C>
where
    &'a C: IntoIterator<Item = &'a Record>,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for (index, record) in self.records.into_iter().enumerate() {
            cancel_check(index, self.permit)?;
            seq.serialize_element(&record_json(*record, self.epoch))?;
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
    permit: &'a WorkerPermit,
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
                map.serialize_entry("scope", &json!({"name": "org-view.event_trace"}))?;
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
                    &json!({"attributes": [{"key": "service.name", "value": {"stringValue": "org-view"}}]}),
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
    permit: &'a WorkerPermit,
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
                apply_patch(&mut span, trace[at], self.epoch, self.unix_epoch);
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
                "attributes": [{"key": "ov.event_id", "value": {"intValue": id.0.to_string()}},
                    {"key": "ov.event.class", "value": {"stringValue": serde_json::to_value(class).unwrap()}},
                    {"key": "ov.origin", "value": {"stringValue": serde_json::to_value(origin).unwrap()}},
                    {"key": "ov.outcome", "value": {"stringValue": serde_json::to_value(outcome).unwrap()}}],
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
            "attributes": [{"key": "ov.event_id", "value": {"intValue": id.0.to_string()}},
                {"key": "thread.id", "value": {"intValue": thread.to_string()}}],
            "events": [], "links": [], "status": {"code": status_code(status)},
        })),
        _ => None,
    }
}

/// Adds the attribute, event or link a record carries to its (already
/// resolved) span value. A command record replaces any earlier command
/// attribute and moves it to the end.
fn apply_patch(span: &mut Value, record: Record, epoch: Instant, unix_epoch: SystemTime) {
    let unix_ns = |at: Instant| unix_ns(epoch, unix_epoch, at);
    if let Record::Command {
        namespace,
        mode,
        name,
        ..
    } = record
    {
        let attributes = span["attributes"].as_array_mut().expect("span attributes");
        attributes.retain(|value| value["key"] != "ov.command");
        attributes.push(json!({"key":"ov.command", "value": {"stringValue": super::interaction_details::command_label(namespace, mode, name)}}));
        return;
    }
    let (collection, value) = match record {
        Record::StartupRequest { target, .. } => (
            "attributes",
            json!({"key":"ov.startup.request","value":{"stringValue":super::interaction_details::startup_label(target)}}),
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
                {"key":"ov.resource.role","value":{"stringValue":serde_json::to_value(role).unwrap()}},
                {"key":"ov.resource.snapshot","value":{"stringValue":super::interaction_details::resource_label(original_len,&bytes,truncated)}},
                {"key":"ov.resource.truncated","value":{"boolValue":truncated}},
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
                    {"key": "ov.presentation.frame", "value": {"intValue": frame.to_string()}},
                    {"key": "ov.presentation.serial", "value": {"intValue": serial.to_string()}},
                    {"key": "ov.presentation.changed", "value": {"boolValue": changed}},
                    {"key": "ov.presentation.rows", "value": {"intValue": rows.to_string()}},
                    {"key": "ov.presentation.bytes", "value": {"intValue": bytes.to_string()}},
                    {"key": "ov.presentation.kept_body_rows", "value": {"boolValue": kept_body_rows}},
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
                            Some(std::sync::Arc::new(
                                super::interaction_chart_selection::FrozenDetails {
                                    trace: report_trace,
                                    samples: aggregate.statistics.recent_events(),
                                },
                            )),
                        );
                        snapshot_version = snapshot_version.saturating_add(1);
                        snapshot.version = snapshot_version;
                        Reply::Snapshot(snapshot)
                    }
                    RequestKind::Dump => {
                        match aggregate.dump(epoch, unix_epoch, counters.dropped_count(), permit) {
                            Ok(json) => Reply::Dump(json),
                            Err(error) => Reply::Error(error),
                        }
                    }
                };
                if !replies.publish(reply) {
                    return Ok(());
                }
                crate::wake::result_ready_for(crate::wake::COLLECTOR_RESULTS);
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

fn record_json(record: Record, epoch: Instant) -> Value {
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
            "display":super::interaction_details::resource_label(original_len,&bytes,truncated),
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
mod tests {
    use super::*;
    use crate::event_trace::{AttributeValue, EventId, Milestone, Phase, SpanId, SpanKind, Status};

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn a_collector_started_before_input_publishes_to_the_requesting_session() {
        const CASE: &str = "OV_TEST_COLLECTOR_REQUEST_NOTIFIER";
        if std::env::var_os(CASE).is_none() {
            use std::os::unix::process::CommandExt;
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "tui::interaction_collector::tests::a_collector_started_before_input_publishes_to_the_requesting_session", "--nocapture"])
                .env(CASE, "1");
            // SAFETY: the isolated process and all its threads inherit blocked
            // SIGWINCH. Only async-signal-safe operations run before exec.
            unsafe {
                child.pre_exec(|| {
                    let mut blocked = std::mem::zeroed();
                    libc::sigemptyset(&mut blocked);
                    libc::sigaddset(&mut blocked, libc::SIGWINCH);
                    if libc::sigprocmask(libc::SIG_BLOCK, &blocked, std::ptr::null_mut()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let reader = event_trace::start_session(
            event_trace::DEFAULT_CAPTURE_CAPACITY,
            event_trace::DEFAULT_QUEUED_BATCHES,
            Instant::now(),
        )
        .unwrap();
        let (mut collector, warning) = Collector::start(reader, Default::default(), None, false);
        assert!(warning.is_none());
        let wake = crate::wake::UiWake::new().unwrap();
        for width in [100, 54] {
            assert!(collector.capture(width));
            let deadline = Instant::now() + Duration::from_secs(5);
            while wake.notifier.worker_bits() & crate::wake::COLLECTOR_RESULTS == 0
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_ne!(
                wake.notifier.take_worker_bits() & crate::wake::COLLECTOR_RESULTS,
                0,
                "collector reply used no direct session notification"
            );
            assert!(matches!(collector.poll(), Some(Reply::Snapshot(_))));
        }
        let service = collector.service.take().unwrap();
        drop(service.request);
        service.job.wait_result().unwrap();
    }

    #[test]
    fn first_explicit_report_includes_deferred_batches_without_another_frame() {
        let at = Instant::now();
        let id = EventId(42);
        let before_frame = [
            Record::EventStarted {
                id,
                origin: Origin::Key,
                at,
            },
            Record::Command {
                context: Context::root(id),
                namespace: &["core"],
                mode: None,
                name: "backward-char",
            },
        ];
        let after_frame = [
            Record::Presentation {
                id,
                frame: 1,
                serial: 1,
                at,
                changed: true,
                rows: 0,
                bytes: 20,
                kept_body_rows: true,
            },
            Record::EventEnded {
                id,
                class: event_trace::EventClass::Interaction,
                origin: Origin::Key,
                outcome: event_trace::Outcome::Presented,
                started: at,
                ended: at + Duration::from_micros(261),
                first_response: None,
            },
        ];
        // No frame notification has occurred. A request must drain both accepted
        // batches now, rather than showing an incomplete interaction until input.
        for kind in [RequestKind::Snapshot(100), RequestKind::Dump] {
            let reader = event_trace::reader_with_deferred_batches(&[&before_frame, &after_frame]);
            let (request, requests) = mpsc::channel();
            let (replies, reply) =
                crate::worker::ui_sync_channel(1, crate::wake::COLLECTOR_RESULTS);
            request
                .send(Request {
                    kind,
                    context: None,
                    notification: crate::wake::NotificationContext::capture(),
                })
                .unwrap();
            drop(request);
            let _suppressed = event_trace::suppress();
            collect(
                reader,
                requests,
                Replies::new(replies),
                Default::default(),
                &AtomicBool::new(false),
                false,
                &WorkerPermit::for_test(),
            )
            .unwrap();
            match reply.try_recv().unwrap() {
                Reply::Snapshot(snapshot) => assert!(snapshot.projection.contains("backward-char")),
                Reply::Dump(text) => {
                    let dump: Value = serde_json::from_str(&text).unwrap();
                    let samples = dump["recent_samples"].as_array().unwrap();
                    assert_eq!(samples.len(), 1);
                    assert_eq!(samples[0]["event_id"], 42);
                    assert_eq!(samples[0]["outcome"], "presented");
                    assert_eq!(samples[0]["rows_written"], 0);
                    assert_eq!(samples[0]["kept_body_rows"], true);
                }
                Reply::Error(error) => panic!("{error}"),
            }
        }
    }

    fn retained_right(aggregate: &mut Aggregate, id: u64, at: Instant) {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let id = EventId(id);
        let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        aggregate.record(Record::EventStarted {
            id,
            origin: Origin::Key,
            at,
        });
        aggregate.record(Record::InputKey { id, key });
        aggregate.record(Record::OwnerMode {
            id,
            mode: crate::command_name::Name::core("markdown-mode"),
        });
        aggregate.record(Record::Keymap {
            id,
            kind: "global",
            mode: None,
            sequence_len: 1,
        });
        aggregate.record(Record::KeySequence {
            id,
            offset: 0,
            len: 1,
            total: 1,
            keys: [key; 4],
        });
        aggregate.record(Record::Command {
            context: Context::root(id),
            namespace: &["core"],
            mode: None,
            name: "forward-char",
        });
        let mut bytes = [0; 64];
        bytes[..9].copy_from_slice(b"README.md");
        aggregate.record(Record::Resource {
            id,
            role: event_trace::ResourceRole::OwnerAtDispatch,
            original_len: 9,
            bytes,
            truncated: false,
        });
        aggregate.record(Record::EventEnded {
            id,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: at + Duration::from_micros(261),
            first_response: None,
        });
    }

    #[test]
    fn periodic_memory_reads_are_shared_and_age_is_explicit() {
        let now = Instant::now();
        let mut samples = MemorySamples::default();
        let mut reads = 0;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for ms in 0..1000 {
                samples.refresh(now + Duration::from_millis(ms), false, || {
                    reads += 1;
                    Some(40_000 + reads)
                });
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(reads, 2);
        assert_eq!(
            samples.latest(now + Duration::from_millis(999)),
            Some((40_002, 499, now + MEMORY_INTERVAL))
        );
        assert!(samples.refresh(now + MEMORY_INTERVAL * 2, false, || Some(50_000)));
        assert_eq!(
            samples.latest(now + MEMORY_INTERVAL * 2),
            Some((50_000, 0, now + MEMORY_INTERVAL * 2))
        );
    }

    #[test]
    fn full_memory_reads_each_record_and_failed_periodic_reads_are_rate_limited() {
        let now = Instant::now();
        let mut samples = MemorySamples::default();
        let mut reads = 0;
        for _ in 0..20 {
            assert!(samples.refresh(now, true, || {
                reads += 1;
                Some(30_000)
            }));
        }
        assert_eq!(reads, 20);
        assert!(!samples.refresh(now + MEMORY_INTERVAL, false, || None));
        assert!(!samples.refresh(
            now + MEMORY_INTERVAL + Duration::from_millis(1),
            false,
            || panic!("failed sample retried before 500 ms")
        ));
        assert_eq!(
            samples.latest(now + MEMORY_INTERVAL + Duration::from_millis(1)),
            Some((30_000, 501, now))
        );
    }

    #[test]
    fn usage_status_export_never_invents_zero_cpu_or_switch_counts() {
        let now = Instant::now();
        for capture in [
            event_trace::UsageCapture::NotCaptured,
            event_trace::UsageCapture::Full,
            event_trace::UsageCapture::Unavailable,
        ] {
            let record = Record::ThreadUsage {
                id: EventId(1),
                capture,
                since: now,
                until: now,
                cpu_ns: 123,
                involuntary: 3,
                voluntary: 4,
                cpu_start: 1,
                cpu_end: 2,
            };
            let output = record_json(record, now);
            assert_eq!(output["capture"], serde_json::to_value(capture).unwrap());
            if capture == event_trace::UsageCapture::Full {
                assert_eq!(output["cpu_ns"], 123);
                assert_eq!(output["involuntary_context_switches"], 3);
                assert_eq!(output["voluntary_context_switches"], 4);
            } else {
                assert!(output["cpu_ns"].is_null());
                assert!(output["involuntary_context_switches"].is_null());
                assert!(output["voluntary_context_switches"].is_null());
            }
        }
    }

    #[test]
    fn memory_age_survives_export_and_record_details() {
        let mut aggregate = Aggregate::default();
        let now = Instant::now();
        retained_right(&mut aggregate, 1, now);
        aggregate
            .statistics
            .record_memory(44_339, 325, now - Duration::from_millis(325));
        let dump: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
        assert_eq!(dump["recent_samples"][0]["memory_age_ms"], 325);
        assert!(detail_text(&aggregate, 0).contains("sample age 325 ms"));
    }

    #[test]
    fn wasm_memory_pages_use_kib_and_saturate_without_allocating() {
        assert_eq!(wasm_pages_kib(1), 64);
        assert_eq!(wasm_pages_kib(65536), 4 * 1024 * 1024);
        assert_eq!(wasm_pages_kib(usize::MAX), u32::MAX);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for pages in 1..1000 {
                std::hint::black_box(wasm_pages_kib(std::hint::black_box(pages)));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn retained_worker_task_label_survives_raw_ring_eviction() {
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 8,
            recent_capacity: 2,
            ..Default::default()
        });
        let root = Context::root(EventId(4));
        let at = Instant::now();
        aggregate.record(Record::EventStarted {
            id: root.event_id,
            origin: Origin::Worker,
            at,
        });
        aggregate.record(Record::Attribute {
            context: root,
            key: "ov.task.name",
            value: event_trace::AttributeValue::Text("startup-scan"),
        });
        aggregate.record(Record::EventEnded {
            id: root.event_id,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Worker,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: at + Duration::from_millis(10),
            first_response: None,
        });
        for _ in 0..16 {
            aggregate.record(Record::Milestone {
                id: EventId(999),
                name: Milestone::Flushed,
                at,
            });
        }
        let nested = Context {
            span_id: event_trace::SpanId(40),
            ..root
        };
        aggregate.record(Record::Attribute {
            context: nested,
            key: "ov.task.name",
            value: event_trace::AttributeValue::Text("inner-worker"),
        });
        assert!(!aggregate.trace.iter().any(|record| matches!(record,
            Record::Attribute { context, key: "ov.task.name", .. } if *context == root
        )));
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        assert!(
            report.iter().any(|record| matches!(record,
                Record::Attribute { context, key: "ov.task.name", .. } if *context == nested
            )),
            "nested attributes keep their independent raw retention"
        );
        let detail = super::super::interaction_details::event_report(
            &report,
            aggregate.statistics.recent_events()[0],
            &permit,
        )
        .unwrap();
        let text =
            crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact)
                .text;
        assert!(text.contains("Cause: startup-scan."));
        assert!(!text.contains("Cause: inner-worker."));
    }

    #[test]
    fn worker_attribution_survives_parent_eviction_without_following_generic_links() {
        for origin in [Origin::Worker, Origin::AsyncPreview] {
            let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
                span_capacity: 16,
                recent_capacity: 2,
                ..Default::default()
            });
            let at = Instant::now();
            retained_right(&mut aggregate, 1, at);
            for id in [2, 3] {
                aggregate.record(Record::EventStarted {
                    id: EventId(id),
                    origin,
                    at,
                });
                aggregate.record(Record::Link {
                    context: Context::root(EventId(id)),
                    target: Context::root(EventId(1)),
                });
                aggregate.record(Record::EventEnded {
                    id: EventId(id),
                    class: event_trace::EventClass::Interaction,
                    origin,
                    outcome: event_trace::Outcome::Presented,
                    started: at,
                    ended: at + Duration::from_micros(10),
                    first_response: None,
                });
            }
            // This typed cause arrives after completion and after the initiating
            // command has left both the sample population and raw trace.
            for _ in 0..16 {
                aggregate.record(Record::Milestone {
                    id: EventId(999),
                    name: Milestone::Flushed,
                    at,
                });
            }
            let command = Some(event_trace::CommandIdentity {
                namespace: &["core"],
                mode: None,
                name: "forward-char",
            });
            let initiating = Context::root(EventId(1));
            aggregate.record(if origin == Origin::AsyncPreview {
                Record::PreviewCause {
                    id: EventId(2),
                    initiating,
                    command,
                }
            } else {
                Record::WorkerCause {
                    id: EventId(2),
                    initiating,
                    command,
                }
            });
            if origin == Origin::AsyncPreview {
                aggregate.record(Record::PreviewOwner {
                    id: EventId(2),
                    frame: 7,
                    window: (2, 3),
                });
            }
            // Retained semantic context survives eviction of the cause itself too.
            for _ in 0..16 {
                aggregate.record(Record::Milestone {
                    id: EventId(999),
                    name: Milestone::Flushed,
                    at,
                });
            }
            let permit = WorkerPermit::for_test();
            let report = aggregate
                .statistics
                .report_trace(&aggregate.trace, &permit)
                .unwrap();
            let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
            assert_eq!(
                names.get(&EventId(2)).map(String::as_str),
                Some("core/forward-char")
            );
            assert!(
                !names.contains_key(&EventId(3)),
                "a generic link cannot establish a command cause"
            );
            assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
            assert_eq!(
                aggregate.statistics.count(kind(origin), Outcome::Presented),
                2
            );
            let detail = super::super::interaction_details::event_report(
                &report,
                aggregate.statistics.recent_events()[0],
                &permit,
            )
            .unwrap();
            let text = crate::org_node::write_document(
                "",
                [detail],
                4096,
                crate::org_node::Spacing::Compact,
            )
            .text;
            assert!(text.contains("UI command: core/forward-char"), "{text}");
            assert!(!text.contains("key unavailable"), "{text}");
            if origin == Origin::AsyncPreview {
                assert!(text.contains("Host: frame 7, window 2:3"), "{text}");
                let missing = super::super::interaction_details::event_report(
                    &report,
                    aggregate.statistics.recent_events()[1],
                    &permit,
                )
                .unwrap();
                let missing = crate::org_node::write_document(
                    "",
                    [missing],
                    4096,
                    crate::org_node::Spacing::Compact,
                )
                .text;
                assert!(
                    missing.contains("Initiating event: unavailable"),
                    "{missing}"
                );
                let dumped: Value = serde_json::from_str(
                    &aggregate.dump(at, SystemTime::now(), 0, &permit).unwrap(),
                )
                .unwrap();
                assert!(
                    dumped["retained_event_contexts"]
                        .to_string()
                        .contains("preview_cause"),
                    "{dumped}"
                );
                assert!(
                    dumped["retained_event_contexts"]
                        .to_string()
                        .contains("preview_owner"),
                    "{dumped}"
                );
            }
            aggregate.record(Record::Command {
                context: Context::root(EventId(2)),
                namespace: &["core"],
                mode: None,
                name: "actual-dispatch",
            });
            let report = aggregate
                .statistics
                .report_trace(&aggregate.trace, &permit)
                .unwrap();
            let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
            assert_eq!(names[&EventId(2)], "core/actual-dispatch");
        }
    }

    #[test]
    fn sample_owned_identity_survives_complete_raw_trace_eviction() {
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 256,
            recent_capacity: 64,
            ..Default::default()
        });
        let at = Instant::now();
        for id in 1..=64 {
            retained_right(&mut aggregate, id, at);
        }
        for _ in 0..256 {
            aggregate.record(Record::Milestone {
                id: EventId(9999),
                name: Milestone::Flushed,
                at,
            });
        }
        assert!(!aggregate
            .trace
            .iter()
            .any(|record| matches!(record, Record::Command { .. })));
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
        assert_eq!(names.len(), 64);
        assert!(names.values().all(|name| name == "core/forward-char"));
        let contributors =
            super::super::interaction_details::contributor_contexts(&report, &permit).unwrap();
        for id in 1..=64 {
            let contributor = &contributors[&EventId(id)];
            assert_eq!(contributor.key, "<right>");
            assert_eq!(contributor.mode, "core/markdown-mode");
        }
        let sample = aggregate.statistics.recent_events()[0];
        let detail =
            super::super::interaction_details::event_report(&report, sample, &permit).unwrap();
        let text =
            crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact)
                .text;
        for expected in [
            "<right>",
            "core/forward-char",
            "core/markdown-mode",
            "Map: global",
            "README.md",
            "No intervals retained",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("event end not retained"));
        assert_eq!(
            aggregate.statistics.count(Kind::Key, Outcome::Presented),
            64
        );
        let dump: Value =
            serde_json::from_str(&aggregate.dump(at, UNIX_EPOCH, 0, &permit).unwrap()).unwrap();
        assert_eq!(dump["recent_samples"].as_array().unwrap().len(), 64);
        assert_eq!(
            dump["retained_event_contexts"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|record| record["type"] == "command")
                .count(),
            64
        );
    }

    #[test]
    fn reordered_and_late_context_updates_only_its_still_retained_sample() {
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 16,
            recent_capacity: 2,
            ..Default::default()
        });
        let at = Instant::now();
        aggregate.record(Record::EventEnded {
            id: EventId(1),
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at + Duration::from_micros(2),
            ended: at + Duration::from_micros(10),
            first_response: None,
        });
        aggregate.record(Record::EventStarted {
            id: EventId(1),
            origin: Origin::Key,
            at,
        });
        let command = |id, name| Record::Command {
            context: Context::root(EventId(id)),
            namespace: &["core"],
            mode: None,
            name,
        };
        aggregate.record(command(1, "late-before-eviction"));
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        assert!(report.iter().any(|record| matches!(record, Record::EventEnded { id: EventId(1), started, .. } if *started == at)));
        retained_right(&mut aggregate, 2, at);
        retained_right(&mut aggregate, 3, at);
        aggregate.record(command(1, "late-after-eviction"));
        let contexts = aggregate.statistics.context_records(&permit).unwrap();
        assert!(!contexts.iter().any(|record| {
            super::super::interaction_event_context::record_event_id(*record) == Some(EventId(1))
        }));
        assert_eq!(
            aggregate
                .statistics
                .recent_events()
                .iter()
                .map(|sample| sample.event_id.unwrap().0)
                .collect::<Vec<_>>(),
            [2, 3]
        );
        let names = super::super::interaction_details::command_names(&contexts, &permit).unwrap();
        assert_eq!(names[&EventId(2)], "core/forward-char");
        assert_eq!(names[&EventId(3)], "core/forward-char");
        assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 3);
    }

    #[test]
    fn late_selected_preview_publication_stays_with_its_completed_interaction() {
        use crate::event_trace::{PublicationReason, PublicationStage};
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 64,
            recent_capacity: 8,
            ..Default::default()
        });
        let at = Instant::now();
        let id = EventId(1);
        let publication = |stage, reason, serial, elapsed| Record::ResultPublication {
            context: Context::root(id),
            stage,
            reason,
            generation: 1,
            frame: 0,
            serial,
            at: at + Duration::from_millis(elapsed),
        };
        aggregate.record(Record::EventStarted {
            id,
            origin: Origin::Key,
            at,
        });
        aggregate.record(publication(
            PublicationStage::InitialContent,
            PublicationReason::Open,
            1,
            2,
        ));
        aggregate.record(Record::EventEnded {
            id,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: at + Duration::from_millis(2),
            first_response: None,
        });
        // The asynchronous preview publishes after its command completed.
        aggregate.record(publication(
            PublicationStage::Preview,
            PublicationReason::Selection,
            2,
            15,
        ));
        let events = aggregate.statistics.recent_events();
        assert_eq!(events.len(), 1, "no phantom interaction");
        assert_eq!(events[0].event_id, Some(id));
        assert_eq!(events[0].elapsed_us, 2_000);
        assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        assert!(report.iter().any(|record| matches!(
            record,
            Record::ResultPublication {
                context,
                stage: PublicationStage::Preview,
                serial: 2,
                ..
            } if context.event_id == id
        )));
    }

    #[test]
    fn full_semantic_ingestion_and_repeated_ring_reuse_allocate_nothing() {
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 256,
            recent_capacity: 64,
            ..Default::default()
        });
        let at = Instant::now();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for id in 1..=4096 {
                retained_right(&mut aggregate, id, at);
                let preview = EventId(id + 4096);
                let start = Record::EventStarted {
                    id: preview,
                    origin: Origin::AsyncPreview,
                    at,
                };
                let end = Record::EventEnded {
                    id: preview,
                    class: event_trace::EventClass::Interaction,
                    origin: Origin::AsyncPreview,
                    outcome: event_trace::Outcome::Presented,
                    started: at,
                    ended: at + Duration::from_micros(10),
                    first_response: None,
                };
                for record in if id % 2 == 0 {
                    [end, start]
                } else {
                    [start, end]
                } {
                    aggregate.record(record);
                }
                aggregate.record(Record::PreviewOwner {
                    id: preview,
                    frame: 1,
                    window: (2, 3),
                });
                aggregate.record(Record::PreviewCause {
                    id: preview,
                    initiating: Context::root(EventId(id)),
                    command: Some(event_trace::CommandIdentity {
                        namespace: &["core"],
                        mode: None,
                        name: "menu-next",
                    }),
                });
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(aggregate.statistics.recent_events().len(), 64);
        assert_eq!(aggregate.pending_contexts.evictions(), 0);
    }

    #[test]
    fn excluded_classes_remain_raw_but_never_enter_interaction_statistics() {
        for reordered in [false, true] {
            let epoch = Instant::now();
            let mut aggregate = Aggregate::default();
            for (id, origin, class) in [
                (1, Origin::Timer, event_trace::EventClass::Animation),
                (2, Origin::Timer, event_trace::EventClass::Interaction),
                (3, Origin::Key, event_trace::EventClass::Interaction),
                (4, Origin::Key, event_trace::EventClass::Diagnostic),
            ] {
                let start = Record::EventStarted {
                    id: EventId(id),
                    origin,
                    at: epoch,
                };
                let end = Record::EventEnded {
                    id: EventId(id),
                    class,
                    origin,
                    outcome: event_trace::Outcome::Presented,
                    started: epoch,
                    ended: epoch + Duration::from_millis(id),
                    first_response: Some(epoch + Duration::from_micros(100)),
                };
                if class == event_trace::EventClass::Diagnostic {
                    aggregate.record(Record::Command {
                        context: Context::root(EventId(id)),
                        namespace: &["core"],
                        mode: None,
                        name: "interaction-stats",
                    });
                }
                if reordered {
                    aggregate.record(end);
                    aggregate.record(start);
                } else {
                    aggregate.record(start);
                    aggregate.record(end);
                }
            }
            assert_eq!(
                aggregate.statistics.count(Kind::Timer, Outcome::Presented),
                1
            );
            assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
            assert_eq!(aggregate.statistics.recent_events().len(), 2);
            assert!(aggregate.trace.iter().any(|record| matches!(
                record,
                Record::Command {
                    name: "interaction-stats",
                    ..
                }
            )));
            assert!(aggregate.trace.iter().any(|record| matches!(
                record,
                Record::EventEnded {
                    class: event_trace::EventClass::Animation,
                    ..
                }
            )));
            let exported = aggregate
                .dump(epoch, SystemTime::now(), 0, &WorkerPermit::for_test())
                .unwrap();
            let exported: Value = serde_json::from_str(&exported).unwrap();
            assert_eq!(
                exported["interaction_population"]["excluded_classes"],
                json!(["animation", "diagnostic"])
            );
            assert!(exported["trace"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|record| record["type"] == "event_ended" && record["class"] == "animation"));
        }
    }

    #[test]
    fn pending_presentation_evidence_has_a_fixed_bound() {
        let at = Instant::now();
        let mut aggregate = Aggregate::default();
        for id in 0..=MATCH_CAPACITY as u64 {
            aggregate.record(Record::Presentation {
                id: EventId(id),
                frame: 0,
                serial: id,
                at,
                changed: true,
                rows: id,
                bytes: 0,
                kept_body_rows: true,
            });
        }
        assert_eq!(aggregate.pending_presentations.len(), MATCH_CAPACITY);
        assert_eq!(aggregate.presentation_order.len(), MATCH_CAPACITY);
        assert!(!aggregate.pending_presentations.contains_key(&EventId(0)));
        assert!(aggregate
            .pending_presentations
            .contains_key(&EventId(MATCH_CAPACITY as u64)));
    }

    #[test]
    fn last_presentation_fields_are_retained_and_unknown_stays_unknown() {
        let epoch = Instant::now();
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 1,
            ..super::super::config::Telemetry::default()
        });
        for (id, rows, kept) in [(1, 0, true), (2, 30, false), (3, 0, false)] {
            aggregate.record(Record::EventStarted {
                id: EventId(id),
                origin: Origin::Key,
                at: epoch,
            });
            if id != 3 {
                aggregate.record(Record::Presentation {
                    id: EventId(id),
                    frame: 0,
                    serial: id,
                    at: epoch,
                    changed: true,
                    rows,
                    bytes: 100,
                    kept_body_rows: kept,
                });
            }
            aggregate.record(Record::EventEnded {
                id: EventId(id),
                class: event_trace::EventClass::Interaction,
                origin: Origin::Key,
                outcome: event_trace::Outcome::Presented,
                started: epoch,
                ended: epoch + Duration::from_micros(10),
                first_response: None,
            });
        }
        let mut exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
        let records = exported["recent_samples"].as_array().unwrap();
        assert_eq!(records[0]["rows_written"], 0);
        assert_eq!(records[0]["kept_body_rows"], true);
        assert_eq!(records[1]["rows_written"], 30);
        assert_eq!(records[1]["kept_body_rows"], false);
        assert!(records[2]["rows_written"].is_null());
        assert!(records[2]["kept_body_rows"].is_null());
        assert!(!aggregate
            .trace
            .iter()
            .any(|record| matches!(record, Record::Presentation { .. })));
        // Late presentation evidence updates the exact retained event only.
        aggregate.record(Record::Presentation {
            id: EventId(1),
            frame: 0,
            serial: 4,
            at: epoch,
            changed: true,
            rows: 2,
            bytes: 100,
            kept_body_rows: false,
        });
        exported = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
        assert_eq!(exported["recent_samples"][0]["rows_written"], 2);
        assert_eq!(exported["recent_samples"][0]["kept_body_rows"], false);
        assert_eq!(exported["recent_samples"][1]["rows_written"], 30);
        assert!(aggregate.pending_presentations.is_empty());
    }

    #[test]
    fn presentation_export_preserves_changed_flag_and_shared_output_counts() {
        let epoch = Instant::now();
        let mut aggregate = Aggregate::default();
        aggregate.record(Record::EventStarted {
            id: EventId(1),
            origin: Origin::Key,
            at: epoch,
        });
        aggregate.record(Record::Presentation {
            id: EventId(1),
            frame: 7,
            serial: 42,
            at: epoch + Duration::from_micros(10),
            changed: false,
            rows: 0,
            bytes: 20,
            kept_body_rows: true,
        });
        aggregate.record(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(1),
            origin: Origin::Key,
            outcome: event_trace::Outcome::NoChange,
            started: epoch,
            ended: epoch + Duration::from_micros(10),
            first_response: None,
        });
        let exported: Value = serde_json::from_str(
            &aggregate
                .dump(epoch, UNIX_EPOCH, 0, &WorkerPermit::for_test())
                .unwrap(),
        )
        .unwrap();
        let record = exported["trace"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["type"] == "presentation")
            .unwrap();
        assert_eq!(record["changed"], false);
        assert_eq!(record["frame"], 7);
        assert_eq!(record["serial"], 42);
        assert_eq!(record["rows"], 0);
        assert_eq!(record["bytes"], 20);
        assert_eq!(record["kept_body_rows"], true);
        let spans = exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap();
        let event = spans[0]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["name"] == "presentation")
            .unwrap();
        assert!(event["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| attribute["key"] == "ov.presentation.changed"
                && attribute["value"]["boolValue"] == false));
        for (key, value) in [
            ("ov.presentation.frame", "7"),
            ("ov.presentation.serial", "42"),
        ] {
            assert!(event["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |attribute| attribute["key"] == key && attribute["value"]["intValue"] == value
                ));
        }
    }

    #[test]
    fn configured_trace_and_recent_rings_wrap_without_warm_allocations() {
        let settings = super::super::config::Telemetry {
            span_capacity: 256,
            recent_capacity: 64,
            ..Default::default()
        };
        let mut aggregate = Aggregate::with_settings(settings);
        let epoch = Instant::now();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for id in 1..=768 {
                aggregate.record(Record::EventStarted {
                    id: EventId(id),
                    origin: Origin::Worker,
                    at: epoch,
                });
                aggregate.record(Record::EventEnded {
                    class: crate::event_trace::EventClass::Interaction,
                    id: EventId(id),
                    origin: Origin::Worker,
                    outcome: event_trace::Outcome::NoChange,
                    started: epoch,
                    ended: epoch + Duration::from_micros(1),
                    first_response: None,
                });
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(aggregate.trace.len(), 256);
        assert_eq!(
            aggregate.statistics.count(Kind::Worker, Outcome::NoChange),
            768
        );
        let output: Value = serde_json::from_str(
            &aggregate
                .dump(epoch, SystemTime::now(), 0, &WorkerPermit::for_test())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(output["trace"]["record_capacity"], 256);
        assert_eq!(output["recent_capacity"], 64);
        assert_eq!(output["recent_samples"].as_array().unwrap().len(), 64);
        let memory = &output["memory_budget"];
        assert_eq!(memory["record_bytes"], std::mem::size_of::<Record>());
        assert_eq!(
            memory["capture_per_thread"]["effective_record_capacity"],
            settings.capture_capacity
        );
        assert_eq!(
            memory["queued_batches"]["payload_budget_bytes"],
            settings.queued_batches * event_trace::BATCH_BYTES
        );
        assert_eq!(
            memory["retained_trace"]["configured_payload_bytes"],
            256 * event_trace::RECORD_BYTES
        );
        assert_eq!(memory["recent_samples"]["configured_samples"], 64);
        println!("Telemetry platform memory budget: {memory}");
    }

    #[test]
    fn aggregation_retains_bounded_correlated_records_without_allocations() {
        let mut aggregate = Aggregate::default();
        let now = Instant::now();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for index in 0..TRACE_CAPACITY * 2 {
                aggregate.record(Record::EventStarted {
                    id: EventId(index as u64 + 1),
                    origin: Origin::Worker,
                    at: now,
                });
                aggregate.record(Record::EventEnded {
                    class: crate::event_trace::EventClass::Interaction,
                    id: EventId(index as u64 + 1),
                    origin: Origin::Worker,
                    outcome: event_trace::Outcome::NoChange,
                    started: now,
                    ended: now + Duration::from_micros(1),
                    first_response: None,
                });
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(aggregate.trace.len(), TRACE_CAPACITY);
        assert_eq!(aggregate.records, (TRACE_CAPACITY * 4) as u64);
        assert_eq!(
            aggregate.statistics.count(Kind::Worker, Outcome::NoChange),
            (TRACE_CAPACITY * 2) as u64
        );
        assert!(
            matches!(aggregate.trace.front().unwrap(), Record::EventStarted {id: EventId(id), ..} if *id == (TRACE_CAPACITY * 3 / 2) as u64 + 1)
        );
    }

    #[test]
    fn export_correlates_roots_children_events_links_and_typed_attributes() {
        let mut aggregate = Aggregate::default();
        let epoch = Instant::now();
        let root = Context::root(EventId(2));
        let child = Context {
            span_id: SpanId(3),
            ..root
        };
        let target = Context::root(EventId(77));
        aggregate.record(Record::EventStarted {
            id: root.event_id,
            origin: Origin::Key,
            at: epoch,
        });
        aggregate.record(Record::Span {
            id: root.event_id,
            span: child.span_id,
            trace_id: root.trace_id,
            kind: SpanKind::Internal,
            status: Status::Ok,
            parent: Some(root.span_id),
            phase: Phase::Task,
            start: epoch + Duration::from_millis(10),
            end: epoch + Duration::from_millis(20),
            thread: 8,
        });
        aggregate.record(Record::Milestone {
            id: root.event_id,
            name: Milestone::Flushed,
            at: epoch + Duration::from_millis(21),
        });
        aggregate.record(Record::Attribute {
            context: child,
            key: "ov.rows",
            value: AttributeValue::U64(42),
        });
        aggregate.record(Record::Link {
            context: root,
            target,
        });
        aggregate.record(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: root.event_id,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Coalesced,
            started: epoch,
            ended: epoch + Duration::from_millis(22),
            first_response: Some(epoch + Duration::from_millis(15)),
        });
        let json = aggregate
            .dump(
                epoch,
                UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                7,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let output: Value = serde_json::from_str(&json).unwrap();
        let spans = output["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap();
        assert_eq!(spans.len(), 2);
        let root_span = spans
            .iter()
            .find(|span| span["spanId"] == span_id(root))
            .unwrap();
        let child_span = spans
            .iter()
            .find(|span| span["spanId"] == span_id(child))
            .unwrap();
        assert_eq!(root_span["traceId"].as_str().unwrap().len(), 32);
        assert_eq!(root_span["spanId"].as_str().unwrap().len(), 16);
        assert_eq!(root_span["status"]["code"], "UNSET");
        assert_eq!(root_span["startTimeUnixNano"], "1700000000000000000");
        assert_eq!(root_span["endTimeUnixNano"], "1700000000022000000");
        assert_eq!(root_span["events"][0]["name"], "flushed");
        assert_eq!(root_span["links"][0]["traceId"], trace_id(target));
        assert_eq!(child_span["parentSpanId"], span_id(root));
        assert_eq!(child_span["traceId"], root_span["traceId"]);
        assert!(child_span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |attribute| attribute["key"] == "ov.rows" && attribute["value"]["intValue"] == "42"
            ));
        assert_eq!(output["recent_samples"][0]["first_response_us"], 15_000);
        assert!(output["recent_samples"][0]["completed_result_us"].is_null());
        assert_eq!(output["trace"]["transport_records_dropped"], 7);
    }

    #[test]
    fn disabled_fixture_collector_is_idle_and_allocation_free() {
        let mut collector = Collector::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!collector.capture(54));
                assert!(!collector.dump());
                assert!(!collector.waiting());
                assert!(collector.poll().is_none());
                assert!(collector.set_memory_sampling(true).is_none());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn reordered_end_waits_for_authoritative_start_without_fabricating_zero_latency() {
        let mut aggregate = Aggregate::default();
        let epoch = Instant::now();
        aggregate.record(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(9),
            origin: Origin::Worker,
            outcome: event_trace::Outcome::Presented,
            started: epoch + Duration::from_millis(20),
            ended: epoch + Duration::from_millis(20),
            first_response: Some(epoch + Duration::from_millis(15)),
        });
        assert_eq!(
            aggregate.statistics.count(Kind::Worker, Outcome::Presented),
            0
        );
        assert_eq!(aggregate.pending_ends.len(), 1);
        aggregate.record(Record::EventStarted {
            id: EventId(9),
            origin: Origin::Worker,
            at: epoch,
        });
        assert_eq!(aggregate.pending_ends.len(), 0);
        assert_eq!(
            aggregate.statistics.count(Kind::Worker, Outcome::Presented),
            1
        );
        let exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
        assert_eq!(exported["recent_samples"][0]["completed_result_us"], 20_000);
        assert_eq!(exported["recent_samples"][0]["first_response_us"], 15_000);
        assert!(
            matches!(aggregate.trace.back().unwrap(), Record::EventEnded {started, ..} if *started == epoch)
        );
    }

    #[test]
    fn completed_short_events_cannot_evict_an_outstanding_start_or_end() {
        let epoch = Instant::now();
        let started = |id| Record::EventStarted {
            id: EventId(id),
            origin: Origin::Worker,
            at: epoch,
        };
        let ended = |id, outcome, duration| Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(id),
            origin: Origin::Worker,
            outcome,
            started: epoch,
            ended: epoch + duration,
            first_response: None,
        };
        for reordered in [false, true] {
            let mut aggregate = Aggregate::default();
            aggregate.record(if reordered {
                ended(1, event_trace::Outcome::Presented, Duration::from_secs(2))
            } else {
                started(1)
            });
            for id in 2..(MATCH_CAPACITY * 3) as u64 {
                let start = started(id);
                let end = ended(id, event_trace::Outcome::NoChange, Duration::from_micros(1));
                if reordered {
                    aggregate.record(end);
                    aggregate.record(start);
                } else {
                    aggregate.record(start);
                    aggregate.record(end);
                }
            }
            assert_eq!(aggregate.starts_evicted, 0);
            assert_eq!(aggregate.ends_evicted, 0);
            if reordered {
                assert!(aggregate.pending_ends.contains_key(&EventId(1)));
                aggregate.record(started(1));
            } else {
                assert!(aggregate.starts.contains_key(&EventId(1)));
                aggregate.record(ended(
                    1,
                    event_trace::Outcome::Presented,
                    Duration::from_secs(2),
                ));
            }
            assert_eq!(
                aggregate.statistics.count(Kind::Worker, Outcome::Presented),
                1
            );
            let exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
            assert_eq!(
                exported["recent_samples"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["completed_result_us"],
                2_000_000
            );
            assert!(aggregate.starts.is_empty());
            assert!(aggregate.pending_ends.is_empty());
        }
    }

    #[test]
    fn missing_start_retention_is_bounded_and_explicitly_counted() {
        let mut aggregate = Aggregate::default();
        let epoch = Instant::now();
        for index in 0..MATCH_CAPACITY + 1 {
            aggregate.record(Record::EventEnded {
                class: crate::event_trace::EventClass::Interaction,
                id: EventId(index as u64 + 1),
                origin: Origin::Socket,
                outcome: event_trace::Outcome::NoChange,
                started: epoch,
                ended: epoch,
                first_response: None,
            });
        }
        assert_eq!(aggregate.pending_ends.len(), MATCH_CAPACITY);
        assert_eq!(aggregate.ends_evicted, 1);
        assert_eq!(
            aggregate.statistics.count(Kind::Socket, Outcome::NoChange),
            0
        );
        let exported: Value = serde_json::from_str(
            &aggregate
                .dump(epoch, UNIX_EPOCH, 0, &WorkerPermit::for_test())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(exported["trace"]["ends_missing_start_evicted"], 1);
        assert_eq!(
            exported["trace"]["ends_waiting_for_start"]
                .as_array()
                .unwrap()
                .len(),
            MATCH_CAPACITY
        );
        assert!(exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn statm_parse_reads_the_resident_field_only() {
        assert_eq!(
            statm_resident_pages(b"5120 1234 300 10 0 900 0\n"),
            Some(1234)
        );
        assert_eq!(statm_resident_pages(b"5120"), None);
        assert_eq!(statm_resident_pages(b"5120  7"), None);
        assert_eq!(statm_resident_pages(b"5120 12x 3"), None);
    }

    /// The per-record sample makes no allocation, takes a few microseconds,
    /// and follows real resident growth.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn resident_memory_samples_without_allocating_and_follows_growth() {
        if !crate::test_fixtures::run_isolated(
            "tui::interaction_collector::tests::resident_memory_samples_without_allocating_and_follows_growth",
            |_| {},
        ) {
            return;
        }
        let memory = ProcessMemory::open().expect("resident memory source");
        let before = memory.sample_kib().expect("resident sample");
        // The regression peer releases its pages only after this sample.
        // IPC stays outside the per-record allocation and timing assertions.
        if let Some(path) = std::env::var_os("OV_TEST_RSS_PEER") {
            use std::io::{Read, Write};
            let mut peer = std::os::unix::net::UnixStream::connect(path).unwrap();
            peer.write_all(&[1]).unwrap();
            peer.read_exact(&mut [0]).unwrap();
        }
        assert!(before > 0);
        let rounds = 2000;
        let started = Instant::now();
        let (total, allocations) = crate::alloc_count::count_allocations(|| {
            (0..rounds)
                .map(|_| u64::from(memory.sample_kib().unwrap()))
                .sum::<u64>()
        });
        let per_sample = started.elapsed() / rounds;
        assert_eq!(allocations, 0);
        assert!(total > 0);
        println!("Resident memory sample: {per_sample:?} per record");
        // Generous bound for loaded debug runs; the gate is under 10 µs.
        assert!(per_sample < Duration::from_micros(200), "{per_sample:?}");
        let grown = ResidentPages::new(64 << 20);
        let after = memory.sample_kib().unwrap();
        drop(grown);
        assert!(
            after >= before + (32 << 10),
            "64 MiB of touched pages: {before} → {after} KiB"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    struct ResidentPages {
        address: *mut libc::c_void,
        length: usize,
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl ResidentPages {
        fn new(length: usize) -> Self {
            // Fresh kernel pages cannot reuse the allocator's resident heap.
            // SAFETY: the checked private mapping is owned until Drop.
            let address = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            assert_ne!(address, libc::MAP_FAILED);
            for offset in (0..length).step_by(4096) {
                // SAFETY: every offset is within this mapping.
                unsafe { address.cast::<u8>().add(offset).write_volatile(1) };
            }
            Self { address, length }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl Drop for ResidentPages {
        fn drop(&mut self) {
            // SAFETY: this uniquely owns exactly the mapping made above.
            assert_eq!(unsafe { libc::munmap(self.address, self.length) }, 0);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn resident_memory_growth_ignores_neighbor_unmapping() {
        use std::io::{Read, Write};
        let directory = tempfile::tempdir().unwrap();
        if !crate::test_fixtures::run_isolated(
            "tui::interaction_collector::tests::resident_memory_growth_ignores_neighbor_unmapping",
            |command| {
                command.env("OV_TEST_RSS_PEER", directory.path().join("peer"));
            },
        ) {
            return;
        }
        let path = std::env::var_os("OV_TEST_RSS_PEER").unwrap();
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        let (ready, receive) = std::sync::mpsc::channel();
        let neighbor = std::thread::spawn(move || {
            let pages = ResidentPages::new(128 << 20);
            ready.send(()).unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            peer.read_exact(&mut [0]).unwrap();
            drop(pages);
            peer.write_all(&[1]).unwrap();
        });
        receive.recv().unwrap();
        resident_memory_samples_without_allocating_and_follows_growth();
        neighbor.join().unwrap();
    }

    #[test]
    fn interaction_records_carry_resident_memory_into_details_and_dump() {
        let mut aggregate = Aggregate {
            memory: ProcessMemory::open(),
            ..Aggregate::default()
        };
        let at = Instant::now();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for id in 1..=200 {
                aggregate.record(Record::EventStarted {
                    id: EventId(id),
                    origin: Origin::Key,
                    at,
                });
                aggregate.record(Record::EventEnded {
                    class: event_trace::EventClass::Interaction,
                    id: EventId(id),
                    origin: Origin::Key,
                    outcome: event_trace::Outcome::Presented,
                    started: at,
                    ended: at + Duration::from_micros(300),
                    first_response: None,
                });
            }
        });
        assert_eq!(allocations, 0, "sampling stays allocation-free per record");
        let events = aggregate.statistics.recent_events();
        assert!(events.iter().all(|event| event.memory_kib > 0));
        let permit = WorkerPermit::for_test();
        let output: Value =
            serde_json::from_str(&aggregate.dump(at, SystemTime::now(), 0, &permit).unwrap())
                .unwrap();
        assert!(output["recent_samples"][0]["memory_kib"].as_u64().unwrap() > 0);
        assert!(output["memory"]["latest_kib"].as_u64().unwrap() > 0);
        assert_eq!(output["memory"]["metric"], "resident_set");
        let snapshot = aggregate.statistics.snapshot(100).projection;
        assert!(snapshot.contains("Resident memory · latest"));
        assert!(snapshot.contains("ms at snapshot"));
        assert!(snapshot.contains(&format!("Process ID {}", std::process::id())));
        assert!(snapshot.contains("● Resident memory"));
    }

    #[test]
    fn idle_memory_samples_take_no_record_or_trace_position() {
        let mut aggregate = Aggregate {
            memory: ProcessMemory::open(),
            ..Aggregate::default()
        };
        retained_right(&mut aggregate, 1, Instant::now());
        let (records, trace, version) = (
            aggregate.records,
            aggregate.trace.len(),
            aggregate.statistics.recent_events().len(),
        );
        let at = Instant::now() + MEMORY_INTERVAL;
        for tick in 0..10 {
            aggregate.idle_memory_sample(
                at + Duration::from_millis(500 * tick),
                Duration::from_millis(500 * tick),
            );
        }
        assert_eq!(aggregate.records, records);
        assert_eq!(aggregate.trace.len(), trace);
        assert_eq!(aggregate.statistics.recent_events().len(), version);
        let output: Value = serde_json::from_str(
            &aggregate
                .dump(
                    Instant::now(),
                    SystemTime::now(),
                    0,
                    &WorkerPermit::for_test(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            output["memory"]["idle_samples"].as_array().unwrap().len(),
            10
        );
    }

    // Oracle: the pre-streaming implementation, building the whole document as
    // one `Value`, kept to prove the streamed dump is byte-identical.
    impl Aggregate {
        fn legacy_dump(
            &self,
            epoch: Instant,
            unix_epoch: SystemTime,
            dropped: u64,
            permit: &WorkerPermit,
        ) -> Result<String, String> {
            let mut output: Value = serde_json::from_str(&self.statistics.dump_json())
                .map_err(|error| error.to_string())?;
            output["memory_budget"] = json!({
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
            });
            let mut records = Vec::with_capacity(self.trace.len());
            for (index, record) in self.trace.iter().enumerate() {
                if index.is_multiple_of(256) {
                    permit.check()?;
                }
                records.push(record_json(*record, epoch));
            }
            let contexts = self.statistics.context_records(permit)?;
            output["retained_event_contexts"] = json!({
                "scope": "latest semantic context owned by each retained interaction; independent of raw span retention",
                "event_capacity": self.settings.recent_capacity,
                "records": contexts.into_iter().map(|record| record_json(record, epoch)).collect::<Vec<_>>(),
            });
            output["interaction_population"] = json!({
                "included_class": "interaction",
                "excluded_classes": ["animation", "diagnostic"],
                "raw_trace_includes_animations": true,
            });
            output["trace"] = json!({
                "time_unit": "nanoseconds since program main entry",
                "record_capacity": self.trace_capacity,
                "total_records_received": self.records,
                "old_records_evicted": self.retained_total.saturating_sub(self.trace.len() as u64),
                "transport_records_dropped": dropped,
                "unmatched_start_capacity": MATCH_CAPACITY,
                "unmatched_starts_retained": self.starts.len(),
                "unmatched_starts_evicted": self.starts_evicted,
                "ends_missing_start_evicted": self.ends_evicted,
                "ends_waiting_for_start": self.pending_ends.values().map(|record| match *record {
                    Record::EventEnded {id, class, origin, outcome, ended, first_response, ..} => json!({
                        "event_id": id.0, "class": class, "origin": kind(origin), "outcome": outcome_kind(outcome),
                        "start_ns": null,
                        "end_ns": ended.saturating_duration_since(epoch).as_nanos().to_string(),
                        "first_response_ns": first_response.map(|at| at.saturating_duration_since(epoch).as_nanos().to_string()),
                    }),
                    _ => unreachable!("pending end map contains only event ends"),
                }).collect::<Vec<_>>(),
                "snapshot_cutoff": "bounded accepted batch prefix; concurrent publications may be included or deferred; unpublished TLS records are excluded",
                "correlation": "event_id joins event start/end, spans and milestones; parent_span_id joins nested spans; thread_id identifies span execution",
                "records": records,
            });
            output["resourceSpans"] = json!([{
                "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "org-view"}}]},
                "scopeSpans": [{"scope": {"name": "org-view.event_trace"},
                    "spans": self.legacy_otel_spans(epoch, unix_epoch, permit)?}],
            }]);
            output["trace_format"] = json!({
                "semantics": "OpenTelemetry-compatible trace/span/event/link model; custom JSON report, not an OTLP wire envelope",
                "incomplete_retention": "root spans without retained event ends are omitted; parents, events and links may be missing after bounded retention or transport loss",
            });
            permit.check()?;
            Ok(output.to_string())
        }

        fn legacy_otel_spans(
            &self,
            epoch: Instant,
            unix_epoch: SystemTime,
            permit: &WorkerPermit,
        ) -> Result<Vec<Value>, String> {
            let unix_ns = |at: Instant| {
                unix_epoch
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .saturating_add(at.saturating_duration_since(epoch).as_nanos())
                    .to_string()
            };
            let mut spans = Vec::new();
            let mut indices = HashMap::new();
            for (index, record) in self.trace.iter().enumerate() {
                if index.is_multiple_of(256) {
                    permit.check()?;
                }
                let (span_id, value) = match *record {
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
                        (
                            context.span_id,
                            json!({
                                "traceId": trace_id(context), "spanId": span_id(context),
                                "name": format!("event.{origin:?}"), "kind": "INTERNAL",
                                "startTimeUnixNano": unix_ns(started), "endTimeUnixNano": unix_ns(ended),
                                "attributes": [{"key": "ov.event_id", "value": {"intValue": id.0.to_string()}},
                                    {"key": "ov.event.class", "value": {"stringValue": serde_json::to_value(class).unwrap()}},
                                    {"key": "ov.origin", "value": {"stringValue": serde_json::to_value(origin).unwrap()}},
                                    {"key": "ov.outcome", "value": {"stringValue": serde_json::to_value(outcome).unwrap()}}],
                                "events": [], "links": [], "status": {"code": status_code(status)},
                            }),
                        )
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
                    } => (
                        span,
                        json!({
                            "traceId": format!("{:032x}", trace_id.0), "spanId": format!("{:016x}", span.0),
                            "parentSpanId": parent.map(|id| format!("{:016x}", id.0)),
                            "name": serde_json::to_value(phase).unwrap(), "kind": "INTERNAL",
                            "startTimeUnixNano": unix_ns(start), "endTimeUnixNano": unix_ns(end),
                            "attributes": [{"key": "ov.event_id", "value": {"intValue": id.0.to_string()}},
                                {"key": "thread.id", "value": {"intValue": thread.to_string()}}],
                            "events": [], "links": [], "status": {"code": status_code(status)},
                        }),
                    ),
                    _ => continue,
                };
                indices.insert(span_id, spans.len());
                spans.push(value);
            }
            for (index, record) in self.trace.iter().enumerate() {
                if index.is_multiple_of(256) {
                    permit.check()?;
                }
                if let Record::Command {
                    context,
                    namespace,
                    mode,
                    name,
                } = *record
                {
                    if let Some(index) = indices.get(&context.span_id) {
                        let attributes = spans[*index]["attributes"]
                            .as_array_mut()
                            .expect("span attributes");
                        attributes.retain(|value| value["key"] != "ov.command");
                        attributes.push(json!({"key":"ov.command", "value": {"stringValue": super::super::interaction_details::command_label(namespace, mode, name)}}));
                    }
                    continue;
                }
                let (owner, collection, value) = match *record {
                    Record::StartupRequest { id, target } => (
                        Context::root(id).span_id,
                        "attributes",
                        json!({"key":"ov.startup.request","value":{"stringValue":super::super::interaction_details::startup_label(target)}}),
                    ),
                    Record::Resource {
                        id,
                        role,
                        original_len,
                        bytes,
                        truncated,
                    } => (
                        Context::root(id).span_id,
                        "events",
                        json!({"name":"resource evidence", "attributes":[
                            {"key":"ov.resource.role","value":{"stringValue":serde_json::to_value(role).unwrap()}},
                            {"key":"ov.resource.snapshot","value":{"stringValue":super::super::interaction_details::resource_label(original_len,&bytes,truncated)}},
                            {"key":"ov.resource.truncated","value":{"boolValue":truncated}},
                        ]}),
                    ),
                    Record::Presentation {
                        id,
                        frame,
                        serial,
                        at,
                        changed,
                        rows,
                        bytes,
                        kept_body_rows,
                    } => (
                        Context::root(id).span_id,
                        "events",
                        json!({
                            "name": "presentation", "timeUnixNano": unix_ns(at),
                            "attributes": [
                                {"key": "ov.presentation.frame", "value": {"intValue": frame.to_string()}},
                                {"key": "ov.presentation.serial", "value": {"intValue": serial.to_string()}},
                                {"key": "ov.presentation.changed", "value": {"boolValue": changed}},
                                {"key": "ov.presentation.rows", "value": {"intValue": rows.to_string()}},
                                {"key": "ov.presentation.bytes", "value": {"intValue": bytes.to_string()}},
                                {"key": "ov.presentation.kept_body_rows", "value": {"boolValue": kept_body_rows}},
                            ],
                        }),
                    ),
                    Record::Milestone { id, name, at } => (
                        Context::root(id).span_id,
                        "events",
                        json!({
                            "name": serde_json::to_value(name).unwrap(), "timeUnixNano": unix_ns(at), "attributes": [],
                        }),
                    ),
                    Record::Link { context, target } => (
                        context.span_id,
                        "links",
                        json!({
                            "traceId": trace_id(target), "spanId": span_id(target), "attributes": [],
                        }),
                    ),
                    Record::Attribute {
                        context,
                        key,
                        value,
                    } => (
                        context.span_id,
                        "attributes",
                        json!({
                            "key": key, "value": attribute_value(value),
                        }),
                    ),
                    _ => continue,
                };
                if let Some(index) = indices.get(&owner) {
                    spans[*index][collection]
                        .as_array_mut()
                        .expect("span collection is an array")
                        .push(value);
                }
            }
            Ok(spans)
        }
    }

    fn without_capture_time(json: &str) -> String {
        let start = json.find("\"captured_at_unix_ms\":").expect("capture time");
        let end = start + json[start..].find(',').expect("field end");
        format!("{}{}", &json[..start], &json[end..])
    }

    fn rich_aggregate(epoch: Instant) -> Aggregate {
        let mut aggregate = Aggregate::default();
        for id in 1..=3 {
            retained_right(&mut aggregate, id, epoch + Duration::from_millis(id * 40));
        }
        let root = Context::root(EventId(2));
        let child = Context {
            span_id: SpanId(0xabc),
            ..root
        };
        let at = epoch + Duration::from_millis(100);
        for (span, start) in [(child.span_id, 1), (child.span_id, 2), (SpanId(0xdef), 3)] {
            aggregate.record(Record::Span {
                id: root.event_id,
                span,
                trace_id: root.trace_id,
                kind: SpanKind::Internal,
                status: Status::Ok,
                parent: (start != 3).then_some(root.span_id),
                phase: Phase::Task,
                start: at + Duration::from_millis(start),
                end: at + Duration::from_millis(start + 5),
                thread: 8,
            });
        }
        let other = Context {
            span_id: SpanId(0xdef),
            ..root
        };
        for context in [child, other, Context::root(EventId(999))] {
            aggregate.record(Record::Attribute {
                context,
                key: "ov.command",
                value: AttributeValue::Text("injected"),
            });
            aggregate.record(Record::Command {
                context,
                namespace: &["core"],
                mode: Some("org-mode"),
                name: "next-line",
            });
            aggregate.record(Record::Attribute {
                context,
                key: "ov.rows",
                value: AttributeValue::U64(7),
            });
            aggregate.record(Record::Attribute {
                context,
                key: "ov.flag",
                value: AttributeValue::Bool(true),
            });
            aggregate.record(Record::Link {
                context,
                target: Context::root(EventId(1)),
            });
        }
        aggregate.record(Record::Milestone {
            id: root.event_id,
            name: Milestone::Flushed,
            at,
        });
        aggregate.record(Record::Presentation {
            id: root.event_id,
            frame: 4,
            serial: 5,
            at,
            changed: true,
            rows: 24,
            bytes: 900,
            kept_body_rows: false,
        });
        // An end whose start never arrived waits in the pending map.
        aggregate.record(Record::EventEnded {
            id: EventId(4242),
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Failed,
            started: epoch,
            ended: at,
            first_response: Some(at),
        });
        assert!(!aggregate.pending_ends.is_empty());
        aggregate
    }

    #[test]
    fn streamed_dump_is_byte_identical_to_the_value_tree_it_replaced() {
        let epoch = Instant::now();
        let unix_epoch = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let aggregate = rich_aggregate(epoch);
        let permit = WorkerPermit::for_test();
        let streamed = aggregate.dump(epoch, unix_epoch, 3, &permit).unwrap();
        let tree = aggregate
            .legacy_dump(epoch, unix_epoch, 3, &permit)
            .unwrap();
        assert!(tree.contains("injected") && tree.contains("ends_waiting_for_start"));
        assert_eq!(without_capture_time(&streamed), without_capture_time(&tree));
        // An empty aggregate takes the same path.
        let empty = Aggregate::default();
        assert_eq!(
            without_capture_time(&empty.dump(epoch, unix_epoch, 0, &permit).unwrap()),
            without_capture_time(&empty.legacy_dump(epoch, unix_epoch, 0, &permit).unwrap()),
        );
    }

    #[test]
    fn cancelled_dump_reports_the_cancellation() {
        let epoch = Instant::now();
        let aggregate = rich_aggregate(epoch);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (result_tx, result_rx) = mpsc::channel();
        let job = WorkerJob::spawn("Cancelled dump", move |permit| {
            ready_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            result_tx
                .send(aggregate.dump(epoch, UNIX_EPOCH, 0, permit))
                .unwrap();
            Ok(())
        });
        ready_rx.recv().unwrap();
        drop(job);
        go_tx.send(()).unwrap();
        assert_eq!(result_rx.recv().unwrap().unwrap_err(), "cancelled");
    }

    /// Run under massif to compare dump peaks: `OV_DUMP_PROBE=none|streamed|tree
    /// valgrind --tool=massif <test binary> dump_peak_heap_probe --ignored --nocapture`.
    #[test]
    #[ignore = "heap probe for valgrind massif"]
    fn dump_peak_heap_probe() {
        let epoch = Instant::now();
        let mut aggregate = Aggregate::default();
        for id in 1..=2048u64 {
            let at = epoch + Duration::from_micros(id * 50);
            retained_right(&mut aggregate, id, at);
            for span in 0..2 {
                aggregate.record(Record::Span {
                    id: EventId(id),
                    span: SpanId(id * 8 + span),
                    trace_id: Context::root(EventId(id)).trace_id,
                    kind: SpanKind::Internal,
                    status: Status::Ok,
                    parent: Some(Context::root(EventId(id)).span_id),
                    phase: Phase::Task,
                    start: at,
                    end: at + Duration::from_micros(20),
                    thread: 3,
                });
            }
        }
        let permit = WorkerPermit::for_test();
        let mode = std::env::var("OV_DUMP_PROBE").unwrap_or_default();
        let bytes = match mode.as_str() {
            "streamed" => aggregate.dump(epoch, UNIX_EPOCH, 0, &permit).unwrap().len(),
            "tree" => aggregate
                .legacy_dump(epoch, UNIX_EPOCH, 0, &permit)
                .unwrap()
                .len(),
            _ => 0,
        };
        eprintln!("probe {mode}: output bytes {bytes}");
    }

    /// One key interaction as the interaction timer emits it: semantic
    /// context, then contiguous UI phase spans tiling origin to end.
    fn phased_key(
        aggregate: &mut Aggregate,
        id: u64,
        at: Instant,
        keys: &[crossterm::event::KeyEvent],
        name: &'static str,
    ) {
        phased_key_with(aggregate, id, at, keys, name, &KEY_PHASES);
    }

    const KEY_PHASES: [(Phase, u64); 8] = [
        (Phase::Queue, 2),
        (Phase::Dispatch, 5000),
        (Phase::Task, 30),
        (Phase::RenderReady, 1),
        (Phase::Composite, 80),
        (Phase::Encode, 20),
        (Phase::Write, 9),
        (Phase::Task, 0),
    ];

    fn phased_key_with(
        aggregate: &mut Aggregate,
        id: u64,
        at: Instant,
        keys: &[crossterm::event::KeyEvent],
        name: &'static str,
        phases: &[(Phase, u64)],
    ) {
        let event = EventId(id);
        let root = Context::root(event);
        let last = *keys.last().unwrap();
        let mut chord = [last; 4];
        chord[..keys.len()].copy_from_slice(keys);
        aggregate.record(Record::InputKey {
            id: event,
            key: last,
        });
        aggregate.record(Record::OwnerMode {
            id: event,
            mode: crate::command_name::Name::core("interaction-stats-mode"),
        });
        aggregate.record(Record::Keymap {
            id: event,
            kind: "global",
            mode: None,
            sequence_len: keys.len() as u32,
        });
        aggregate.record(Record::KeySequence {
            id: event,
            offset: 0,
            len: keys.len() as u8,
            total: keys.len() as u32,
            keys: chord,
        });
        aggregate.record(Record::Command {
            context: root,
            namespace: &["core"],
            mode: None,
            name,
        });
        aggregate.record(Record::EventStarted {
            id: event,
            origin: Origin::Key,
            at,
        });
        aggregate.record(Record::Attribute {
            context: root,
            key: "ov.event.id",
            value: AttributeValue::U64(id),
        });
        let mut since = at;
        for (offset, &(phase, micros)) in phases.iter().enumerate() {
            let end = since + Duration::from_micros(micros);
            aggregate.record(Record::Span {
                id: event,
                span: SpanId(id + 1 + offset as u64),
                trace_id: root.trace_id,
                kind: SpanKind::Internal,
                status: Status::Unset,
                parent: Some(root.span_id),
                phase,
                start: since,
                end,
                thread: 1,
            });
            since = end;
        }
        aggregate.record(Record::Milestone {
            id: event,
            name: Milestone::Flushed,
            at: since,
        });
        aggregate.record(Record::EventEnded {
            id: event,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: since,
            first_response: Some(since),
        });
    }

    fn detail_text(aggregate: &Aggregate, ordinal: usize) -> String {
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        let detail = super::super::interaction_details::event_report(
            &report,
            aggregate.statistics.recent_events()[ordinal],
            &permit,
        )
        .unwrap();
        crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact)
            .text
            .into_owned()
    }

    #[test]
    fn phase_spans_outlive_the_raw_trace_ring_for_prefix_and_plain_keys() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 32,
            recent_capacity: 64,
            ..Default::default()
        });
        let at = Instant::now();
        let f7 = KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE);
        let m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        phased_key(&mut aggregate, 100, at, &[f7, m], "consult-buffers");
        phased_key(
            &mut aggregate,
            200,
            at + Duration::from_millis(10),
            &[left],
            "backward-char",
        );
        let fresh = detail_text(&aggregate, 1);
        assert!(fresh.contains("Command: core/backward-char."), "{fresh}");
        assert!(!fresh.contains("raw trace has expired"), "{fresh}");
        assert!(fresh.contains("| Frame pacing | not entered |"), "{fresh}");
        // Later interactions push both events' raw records out of the ring.
        for id in 0..8 {
            phased_key(
                &mut aggregate,
                1000 + id * 100,
                at + Duration::from_millis(20 + id * 10),
                &[left],
                "backward-char",
            );
        }
        assert!(!aggregate.trace.iter().any(|record| matches!(record,
            Record::Span { id, .. } | Record::Milestone { id, .. } if id.0 == 100 || id.0 == 200
        )));
        for (ordinal, keys, command) in [
            (0, "<f7> m", "core/consult-buffers"),
            (1, "<left>", "core/backward-char"),
        ] {
            let text = detail_text(&aggregate, ordinal);
            assert!(text.contains(keys), "{text}");
            assert!(text.contains(&format!("Command: {command}.")), "{text}");
            for row in [
                "| Before UI admission | 0 µs |",
                "| Queue | 2 µs |",
                "| Dispatch | 5.00 ms |",
                "| Task / wait | 30 µs |",
                "| Render ready | 1 µs |",
                "| Frame pacing | not entered |",
                "| Composite | 80 µs |",
                "| Encode | 20 µs |",
                "| Write / flush | 9 µs |",
                "| Unattributed time | 0 µs |",
            ] {
                assert!(text.contains(row), "missing {row:?} in {text}");
            }
            assert!(!text.contains("unknown"), "{text}");
            assert!(
                text.contains("raw trace has expired from the span ring"),
                "{text}"
            );
        }
    }

    #[test]
    fn phase_spans_beyond_the_sample_slots_are_merged_or_counted() {
        use super::super::interaction_event_context::PHASE_SPANS;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut aggregate = Aggregate::default();
        let at = Instant::now();
        let id = EventId(7);
        let root = Context::root(id);
        let key = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        aggregate.record(Record::InputKey { id, key });
        aggregate.record(Record::EventStarted {
            id,
            origin: Origin::Key,
            at,
        });
        let mut since = at;
        // Alternating phases cannot merge into the last slot, so the overflow
        // is counted instead of silently dropped.
        let phases = (0..PHASE_SPANS + 3)
            .map(|index| {
                if index % 2 == 0 {
                    Phase::Task
                } else {
                    Phase::RenderReady
                }
            })
            .collect::<Vec<_>>();
        for (index, phase) in phases.into_iter().enumerate() {
            let end = since + Duration::from_micros(10);
            aggregate.record(Record::Span {
                id,
                span: SpanId(8 + index as u64),
                trace_id: root.trace_id,
                kind: SpanKind::Internal,
                status: Status::Unset,
                parent: Some(root.span_id),
                phase,
                start: since,
                end,
                thread: 1,
            });
            since = end;
        }
        aggregate.record(Record::EventEnded {
            id,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: since,
            first_response: None,
        });
        let text = detail_text(&aggregate, 0);
        assert!(
            text.contains("| Phase spans not retained | 3 (30 µs) |"),
            "{text}"
        );
        assert!(text.contains("| Unattributed time | 30 µs |"), "{text}");
        assert!(text.contains("| Frame pacing | unknown |"), "{text}");
    }

    #[test]
    fn a_lone_esc_detail_names_its_decoder_wait() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut aggregate = Aggregate::default();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut phases = vec![(Phase::EscapeWait, 10_000)];
        phases.extend_from_slice(&KEY_PHASES);
        phased_key_with(
            &mut aggregate,
            5,
            Instant::now(),
            &[esc],
            "menu-cancel",
            &phases,
        );
        let text = detail_text(&aggregate, 0);
        assert!(text.contains("| Esc wait | 10.00 ms |"), "{text}");
        assert!(text.contains("| Queue | 2 µs |"), "{text}");
        assert!(text.contains("| Before UI admission | 0 µs |"), "{text}");
        assert!(text.contains("| Unattributed time | 0 µs |"), "{text}");
        phased_key(&mut aggregate, 50, Instant::now(), &[esc], "menu-cancel");
        assert!(!detail_text(&aggregate, 1).contains("Esc wait"));
    }

    #[test]
    fn ui_thread_usage_separates_work_from_descheduled_time() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 32,
            recent_capacity: 64,
            ..Default::default()
        });
        let at = Instant::now();
        let m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        // The usage record precedes the end, as the interaction timer emits it.
        aggregate.record(Record::ThreadUsage {
            id: EventId(100),
            capture: event_trace::UsageCapture::Full,
            since: at + Duration::from_micros(2),
            until: at + Duration::from_micros(5142),
            cpu_ns: 200_000,
            involuntary: 3,
            voluntary: 0,
            cpu_start: 4,
            cpu_end: 3,
        });
        phased_key(&mut aggregate, 100, at, &[m], "consult-buffers");
        let dump: Value = serde_json::from_str(
            &aggregate
                .dump(at, UNIX_EPOCH, 0, &WorkerPermit::for_test())
                .unwrap(),
        )
        .unwrap();
        let usage = dump["trace"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["type"] == "ui_thread_usage")
            .expect("raw usage record in the dump");
        assert_eq!(usage["cpu_ns"], 200_000);
        assert_eq!(usage["involuntary_context_switches"], 3);
        assert_eq!(usage["cpu_start"], 4);
        assert_eq!(usage["cpu_end"], 3);
        for id in 0..4 {
            phased_key(
                &mut aggregate,
                1000 + id * 100,
                at + Duration::from_millis(10 + id * 10),
                &[m],
                "consult-buffers",
            );
        }
        // Kept with the sample after the raw ring has dropped it.
        let text = detail_text(&aggregate, 0);
        assert!(
            text.contains("| UI thread on CPU | 200 µs of 5.14 ms from admission |"),
            "{text}"
        );
        assert!(
            text.contains("| UI thread off CPU | 4.94 ms; preempted 3, blocked 0 |"),
            "{text}"
        );
        // The frequency class depends on the host; the CPU numbers do not.
        let core = text
            .lines()
            .find(|line| line.starts_with("| UI thread core | 3"))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(core.contains(", moved from 4"), "{core}");
        assert!(!detail_text(&aggregate, 1).contains("UI thread on CPU"));
    }
}
