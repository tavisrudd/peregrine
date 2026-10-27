//! Sample-owned semantic evidence and UI phase spans, independent of the
//! higher-volume span ring.
//! Capture uses fixed Copy fields; only explicit cold reports rebuild records.
use crate::command_name::Name;
use crate::event_trace::{
    AttributeValue, Context, EventClass, EventId, InputDispositionKind, Origin, Outcome, Phase,
    PointerRegion, Record, ResourceRole, SpanId, SpanKind, Status, UsageCapture,
};
use crossterm::event::{KeyEvent, MouseEvent};
use std::{collections::VecDeque, time::Instant};

#[derive(Clone, Copy, Debug)]
struct Command {
    context: Context,
    namespace: &'static [&'static str],
    mode: Option<&'static str>,
    name: &'static str,
}
#[derive(Clone, Copy, Debug)]
struct Resource {
    original_len: u64,
    bytes: [u8; 64],
    truncated: bool,
}
#[derive(Clone, Copy, Debug)]
struct Pointer {
    frame: u64,
    window: Option<(u32, u32)>,
    serial: u64,
    region: PointerRegion,
    point_byte: Option<u64>,
    action: Option<u32>,
}
#[derive(Clone, Copy, Debug)]
struct Sequence {
    offset: u8,
    len: u8,
    total: u32,
    keys: [KeyEvent; 4],
}
#[derive(Clone, Copy, Debug)]
struct End {
    class: EventClass,
    origin: Origin,
    outcome: Outcome,
    started: Instant,
    ended: Instant,
    first_response: Option<Instant>,
}

/// UI phase spans kept per event. An ordinary key interaction emits about a
/// dozen; contiguous spans of one phase merge once the slots are full.
pub(super) const PHASE_SPANS: usize = 24;

/// The event's own UI phase spans (Queue through Write, children of its root
/// span), so phase timing lives as long as the sample instead of the raw span
/// ring. Offsets are nanoseconds from the first retained span's start.
#[derive(Clone, Copy, Debug)]
struct PhaseSpans {
    anchor: Option<Instant>,
    thread: u32,
    len: u8,
    phases: [Phase; PHASE_SPANS],
    span_offsets: [u32; PHASE_SPANS],
    starts: [u32; PHASE_SPANS],
    ends: [u32; PHASE_SPANS],
    omitted: u32,
    omitted_ns: u64,
}

impl Default for PhaseSpans {
    fn default() -> Self {
        Self {
            anchor: None,
            thread: 0,
            len: 0,
            phases: [Phase::Queue; PHASE_SPANS],
            span_offsets: [0; PHASE_SPANS],
            starts: [0; PHASE_SPANS],
            ends: [0; PHASE_SPANS],
            omitted: 0,
            omitted_ns: 0,
        }
    }
}

/// The interaction timer's phases tile an event from origin to end on one thread.
pub(super) fn is_ui_phase(phase: Phase) -> bool {
    !matches!(phase, Phase::WorkerTask | Phase::Stage)
}

/// Attribute keys naming UI phase spans the sample could not keep.
pub(super) const OMITTED_PHASE_SPANS: &str = "ov.phase.omitted_spans";
pub(super) const OMITTED_PHASE_NS: &str = "ov.phase.omitted_ns";

impl PhaseSpans {
    fn observe(
        &mut self,
        id: EventId,
        span: SpanId,
        phase: Phase,
        start: Instant,
        end: Instant,
        thread: u32,
    ) {
        let anchor = *self.anchor.get_or_insert(start);
        if self.len == 0 {
            self.thread = thread;
        }
        let offset = |at: Instant| {
            at.checked_duration_since(anchor)
                .and_then(|elapsed| u32::try_from(elapsed.as_nanos()).ok())
        };
        let retained = match (offset(start), offset(end), span.0.checked_sub(id.0)) {
            (Some(start), Some(end), Some(delta)) if start <= end => {
                u32::try_from(delta).ok().map(|delta| (start, end, delta))
            }
            _ => None,
        };
        let len = usize::from(self.len);
        if let Some((start, end, delta)) = retained {
            if len < PHASE_SPANS {
                self.phases[len] = phase;
                self.span_offsets[len] = delta;
                self.starts[len] = start;
                self.ends[len] = end;
                self.len += 1;
                return;
            }
            let last = PHASE_SPANS - 1;
            if self.phases[last] == phase && self.ends[last] == start {
                self.ends[last] = end;
                return;
            }
        }
        self.omitted = self.omitted.saturating_add(1);
        self.omitted_ns = self.omitted_ns.saturating_add(
            u64::try_from(end.saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX),
        );
    }

    fn append_records(&self, id: EventId, out: &mut VecDeque<Record>) {
        let root = Context::root(id);
        if let Some(anchor) = self.anchor {
            for slot in 0..usize::from(self.len) {
                let at = |offset: u32| anchor + std::time::Duration::from_nanos(u64::from(offset));
                out.push_back(Record::Span {
                    id,
                    span: SpanId(id.0 + u64::from(self.span_offsets[slot])),
                    trace_id: root.trace_id,
                    kind: SpanKind::Internal,
                    // The event outcome carries failure; spans keep only timing.
                    status: Status::Unset,
                    parent: Some(root.span_id),
                    phase: self.phases[slot],
                    start: at(self.starts[slot]),
                    end: at(self.ends[slot]),
                    thread: self.thread,
                });
            }
        }
        if self.omitted != 0 {
            out.push_back(Record::Attribute {
                context: root,
                key: OMITTED_PHASE_SPANS,
                value: AttributeValue::U64(u64::from(self.omitted)),
            });
            out.push_back(Record::Attribute {
                context: root,
                key: OMITTED_PHASE_NS,
                value: AttributeValue::U64(self.omitted_ns),
            });
        }
    }
}

/// Owned by one exact event's retained sample, never reconstructed from neighbors.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EventContext {
    event_id: Option<EventId>,
    start: Option<(Origin, Instant)>,
    end: Option<End>,
    key: Option<KeyEvent>,
    mouse: Option<MouseEvent>,
    command: Option<Command>,
    trigger: Option<(Context, crate::event_trace::CommandIdentity)>,
    implementation: Option<(Context, Name)>,
    disposition: Option<(InputDispositionKind, Option<&'static str>)>,
    mode: Option<Name>,
    map: Option<(&'static str, Option<Name>, u32)>,
    sequence: [Option<Sequence>; 2],
    pointer: Option<Pointer>,
    resources: [Option<Resource>; 4],
    startup: Option<crate::event_trace::StartupTarget>,
    worker_cause: Option<(Context, Option<crate::event_trace::CommandIdentity>)>,
    preview_cause: bool,
    preview_owner: Option<(u64, (u32, u32))>,
    root_task: Option<(crate::event_trace::TraceId, &'static str)>,
    phases: PhaseSpans,
    usage: Option<Usage>,
    wait: Option<crate::event_trace::InputWait>,
    work: Option<crate::event_trace::ProcessingBits>,
}

#[derive(Clone, Copy, Debug)]
struct Usage {
    capture: UsageCapture,
    since: Instant,
    until: Instant,
    cpu_ns: u64,
    involuntary: u32,
    voluntary: u32,
    cpu_start: u32,
    cpu_end: u32,
}

fn resource_index(role: ResourceRole) -> usize {
    match role {
        ResourceRole::OwnerAtDispatch => 0,
        ResourceRole::RequestedDestination => 1,
        ResourceRole::Destination => 2,
        ResourceRole::PointerTarget => 3,
    }
}

/// Only records whose compact semantic fields are retained with a sample.
pub(super) fn record_event_id(record: Record) -> Option<EventId> {
    match record {
        Record::EventStarted { id, .. }
        | Record::EventEnded { id, .. }
        | Record::WorkBits { id, .. }
        | Record::InputDelivery { id, .. }
        | Record::InputWaitState { id, .. }
        | Record::InputWait { id, .. }
        | Record::InputKey { id, .. }
        | Record::InputMouse { id, .. }
        | Record::InputDisposition { id, .. }
        | Record::StartupRequest { id, .. }
        | Record::OwnerMode { id, .. }
        | Record::Keymap { id, .. }
        | Record::KeySequence { id, .. }
        | Record::PointerTarget { id, .. }
        | Record::Resource { id, .. }
        | Record::ThreadUsage { id, .. }
        | Record::WorkerCause { id, .. }
        | Record::PreviewCause { id, .. }
        | Record::PreviewOwner { id, .. } => Some(id),
        Record::Span {
            id, phase, parent, ..
        } if is_ui_phase(phase) && parent == Some(SpanId(id.0)) => Some(id),
        Record::Command { context, .. }
        | Record::CommandTrigger { context, .. }
        | Record::CommandImplementation { context, .. } => Some(context.event_id),
        Record::Attribute {
            context,
            key: "ov.task.name",
            value: AttributeValue::Text(_),
        } if context.span_id == SpanId(context.event_id.0) => Some(context.event_id),
        _ => None,
    }
}

impl EventContext {
    pub(super) fn usage_capture(&self) -> UsageCapture {
        self.usage
            .map_or(UsageCapture::Unavailable, |usage| usage.capture)
    }

    /// The collector routes exact event IDs before calling this method.
    pub(super) fn observe(&mut self, record: Record) {
        let Some(id) = record_event_id(record) else {
            return;
        };
        if let Some(owner) = self.event_id {
            assert_eq!(owner, id, "semantic context belongs to one event");
        } else {
            self.event_id = Some(id);
        }
        match record {
            Record::WorkBits { kind, mask, .. } => self
                .work
                .get_or_insert_with(crate::event_trace::ProcessingBits::default)
                .observe(kind, mask),
            record @ (Record::InputWait { .. }
            | Record::InputDelivery { .. }
            | Record::InputWaitState { .. }) => self
                .wait
                .get_or_insert_with(crate::event_trace::InputWait::default)
                .observe(record),
            Record::Attribute {
                context,
                key: "ov.task.name",
                value: AttributeValue::Text(task),
            } => self.root_task = Some((context.trace_id, task)),
            Record::Span {
                id,
                span,
                phase,
                start,
                end,
                thread,
                ..
            } => self.phases.observe(id, span, phase, start, end, thread),
            Record::StartupRequest { target, .. } => self.startup = Some(target),
            Record::ThreadUsage {
                capture,
                since,
                until,
                cpu_ns,
                involuntary,
                voluntary,
                cpu_start,
                cpu_end,
                ..
            } => {
                self.usage = Some(Usage {
                    capture,
                    since,
                    until,
                    cpu_ns,
                    involuntary,
                    voluntary,
                    cpu_start,
                    cpu_end,
                })
            }
            Record::EventStarted { origin, at, .. } => {
                if self.start.is_none_or(|(_, previous)| at < previous) {
                    self.start = Some((origin, at));
                }
            }
            Record::EventEnded {
                class,
                origin,
                outcome,
                started,
                ended,
                first_response,
                ..
            } => {
                self.end = Some(End {
                    class,
                    origin,
                    outcome,
                    started,
                    ended,
                    first_response,
                });
            }
            Record::PreviewOwner { frame, window, .. } => {
                self.preview_owner = Some((frame, window));
            }
            Record::PreviewCause {
                initiating,
                command,
                ..
            } => {
                self.preview_cause = true;
                self.worker_cause = Some((initiating, command));
            }
            Record::WorkerCause {
                initiating,
                command,
                ..
            } => self.worker_cause = Some((initiating, command)),
            Record::CommandTrigger { context, identity } => {
                self.trigger.get_or_insert((context, identity));
            }
            Record::CommandImplementation { context, owner } => {
                self.implementation = Some((context, owner));
            }
            Record::InputKey { key, .. } => self.key = Some(key),
            Record::InputMouse { mouse, .. } => self.mouse = Some(mouse),
            Record::InputDisposition {
                status, handler, ..
            } => self.disposition = Some((status, handler)),
            Record::OwnerMode { mode, .. } => self.mode = Some(mode),
            Record::Command {
                context,
                namespace,
                mode,
                name,
            } => {
                self.command = Some(Command {
                    context,
                    namespace,
                    mode,
                    name,
                });
            }
            Record::Keymap {
                kind,
                mode,
                sequence_len,
                ..
            } => {
                self.map = Some((kind, mode, sequence_len));
                self.sequence = [None; 2];
            }
            Record::KeySequence {
                offset,
                len,
                total,
                keys,
                ..
            } => {
                let slot = usize::from(offset) / 4;
                if offset == 0
                    || self
                        .sequence
                        .iter()
                        .flatten()
                        .any(|chunk| chunk.total != total)
                {
                    self.sequence = [None; 2];
                }
                // Capture emits aligned chunks; malformed offsets cannot claim other cells.
                if offset % 4 == 0 && slot < self.sequence.len() {
                    self.sequence[slot] = Some(Sequence {
                        offset,
                        len: len.min(4),
                        total,
                        keys,
                    });
                }
            }
            Record::PointerTarget {
                frame,
                window,
                serial,
                region,
                point_byte,
                action,
                ..
            } => {
                self.pointer = Some(Pointer {
                    frame,
                    window,
                    serial,
                    region,
                    point_byte,
                    action,
                });
            }
            Record::Resource {
                role,
                original_len,
                bytes,
                truncated,
                ..
            } => {
                self.resources[resource_index(role)] = Some(Resource {
                    original_len,
                    bytes,
                    truncated,
                });
            }
            _ => {}
        }
    }

    /// Cold reports combine these authoritative identities and UI phase spans
    /// with whatever raw records the span ring still holds (worker tasks,
    /// milestones, presentations). Callers exclude raw copies of the variants
    /// [`record_event_id`] routes here before appending this projection.
    pub(super) fn append_records(&self, id: EventId, out: &mut VecDeque<Record>) {
        if let Some(owner) = self.event_id {
            assert_eq!(owner, id, "semantic projection preserves its event owner");
        }
        if let Some((origin, at)) = self.start {
            out.push_back(Record::EventStarted { id, origin, at });
        }
        if let Some(work) = self.work {
            for (kind, mask) in [
                (crate::event_trace::WorkKind::Pending, work.pending),
                (crate::event_trace::WorkKind::Armed, work.armed),
                (crate::event_trace::WorkKind::Collected, work.collected),
            ] {
                if mask != 0 || kind == crate::event_trace::WorkKind::Pending {
                    out.push_back(Record::WorkBits { id, kind, mask });
                }
            }
        }
        if let Some(wait) = self.wait {
            out.extend(wait.records(id));
        }
        if let Some(key) = self.key {
            out.push_back(Record::InputKey { id, key });
        }
        if let Some(mouse) = self.mouse {
            out.push_back(Record::InputMouse { id, mouse });
        }
        if let Some((status, handler)) = self.disposition {
            out.push_back(Record::InputDisposition {
                id,
                status,
                handler,
            });
        }
        if let Some(mode) = self.mode {
            out.push_back(Record::OwnerMode { id, mode });
        }
        if let Some((kind, mode, sequence_len)) = self.map {
            out.push_back(Record::Keymap {
                id,
                kind,
                mode,
                sequence_len,
            });
        }
        for chunk in self.sequence.iter().flatten() {
            out.push_back(Record::KeySequence {
                id,
                offset: chunk.offset,
                len: chunk.len,
                total: chunk.total,
                keys: chunk.keys,
            });
        }
        if let Some(target) = self.startup {
            out.push_back(Record::StartupRequest { id, target });
        }
        if let Some((context, identity)) = self.trigger {
            out.push_back(Record::CommandTrigger { context, identity });
        }
        if let Some((context, owner)) = self.implementation {
            out.push_back(Record::CommandImplementation { context, owner });
        }
        if let Some(command) = self.command {
            out.push_back(Record::Command {
                context: command.context,
                namespace: command.namespace,
                mode: command.mode,
                name: command.name,
            });
        }
        if let Some(pointer) = self.pointer {
            out.push_back(Record::PointerTarget {
                id,
                frame: pointer.frame,
                window: pointer.window,
                serial: pointer.serial,
                region: pointer.region,
                point_byte: pointer.point_byte,
                action: pointer.action,
            });
        }
        for role in [
            ResourceRole::OwnerAtDispatch,
            ResourceRole::RequestedDestination,
            ResourceRole::Destination,
            ResourceRole::PointerTarget,
        ] {
            if let Some(resource) = self.resources[resource_index(role)] {
                out.push_back(Record::Resource {
                    id,
                    role,
                    original_len: resource.original_len,
                    bytes: resource.bytes,
                    truncated: resource.truncated,
                });
            }
        }
        if let Some((frame, window)) = self.preview_owner {
            out.push_back(Record::PreviewOwner { id, frame, window });
        }
        if let Some((initiating, command)) = self.worker_cause {
            out.push_back(if self.preview_cause {
                Record::PreviewCause {
                    id,
                    initiating,
                    command,
                }
            } else {
                Record::WorkerCause {
                    id,
                    initiating,
                    command,
                }
            });
        }
        if let Some((trace_id, task)) = self.root_task {
            out.push_back(Record::Attribute {
                // Only root-span attributes enter this slot; event and span
                // identities are already retained by the owning sample.
                context: Context {
                    event_id: id,
                    trace_id,
                    span_id: SpanId(id.0),
                },
                key: "ov.task.name",
                value: AttributeValue::Text(task),
            });
        }
        self.phases.append_records(id, out);
        if let Some(usage) = self.usage {
            out.push_back(Record::ThreadUsage {
                id,
                capture: usage.capture,
                since: usage.since,
                until: usage.until,
                cpu_ns: usage.cpu_ns,
                involuntary: usage.involuntary,
                voluntary: usage.voluntary,
                cpu_start: usage.cpu_start,
                cpu_end: usage.cpu_end,
            });
        }
        if let Some(end) = self.end {
            out.push_back(Record::EventEnded {
                id,
                class: end.class,
                origin: end.origin,
                outcome: end.outcome,
                started: end.started,
                ended: end.ended,
                first_response: end.first_response,
            });
        }
    }
}

/// Preallocated exact-ID lookup with bounded occupancy and no deletion tombstones.
/// Values are owner-defined ordinals or slot indices, never borrowed pointers.
pub(super) struct FixedIndex {
    slots: Vec<Option<(EventId, u64)>>,
    max_entries: usize,
    len: usize,
}

impl FixedIndex {
    pub(super) fn with_capacity(max_entries: usize) -> Self {
        assert!(max_entries > 0, "event index capacity is nonempty");
        let slots = max_entries
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .expect("bounded event index capacity");
        Self {
            slots: vec![None; slots],
            max_entries,
            len: 0,
        }
    }

    fn home(&self, id: EventId) -> usize {
        // SplitMix64 finalizer: neighboring and sparse process-global IDs both
        // distribute across the power-of-two table rather than sharing low bits.
        let mut mixed = id.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((mixed ^ (mixed >> 31)) as usize) & (self.slots.len() - 1)
    }

    fn find(&self, id: EventId) -> usize {
        let mask = self.slots.len() - 1;
        let mut index = self.home(id);
        while self.slots[index].is_some_and(|(key, _)| key != id) {
            index = (index + 1) & mask;
        }
        index
    }

    pub(super) fn get(&self, id: EventId) -> Option<u64> {
        self.slots[self.find(id)].map(|(_, value)| value)
    }

    /// Updating a retained key is legal at capacity; admitting a new key is not.
    /// The owning ring must remove its evicted event before installing another.
    pub(super) fn insert(&mut self, id: EventId, value: u64) -> Option<u64> {
        let index = self.find(id);
        let previous = self.slots[index];
        if previous.is_none() {
            assert!(
                self.len < self.max_entries,
                "event index owner exceeded its fixed capacity"
            );
            self.len += 1;
        }
        self.slots[index] = Some((id, value));
        previous.map(|(_, value)| value)
    }

    pub(super) fn remove(&mut self, id: EventId) -> Option<u64> {
        let mut hole = self.find(id);
        let (_, value) = self.slots[hole].take()?;
        self.len -= 1;
        let mask = self.slots.len() - 1;
        let mut scan = (hole + 1) & mask;
        while let Some((key, _)) = self.slots[scan] {
            let home = self.home(key);
            // Move an entry only when its probe path crosses the current hole.
            // Wrapping distances also cover clusters crossing the table edge.
            if scan.wrapping_sub(home) & mask >= hole.wrapping_sub(home) & mask {
                self.slots[hole] = self.slots[scan].take();
                hole = scan;
            }
            scan = (scan + 1) & mask;
        }
        Some(value)
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<Option<(EventId, u64)>>()
    }
}

/// Semantic evidence awaiting a completed sample. Free holes are reused before
/// the oldest outstanding event is evicted; late records never grow the pool.
pub(super) struct PendingContexts {
    slots: Vec<Option<(EventId, EventContext)>>,
    free: Vec<usize>,
    order: VecDeque<EventId>,
    index: FixedIndex,
    evicted: u64,
}

impl PendingContexts {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0, "pending context capacity is nonempty");
        Self {
            slots: vec![None; capacity],
            free: (0..capacity).rev().collect(),
            order: VecDeque::with_capacity(capacity),
            index: FixedIndex::with_capacity(capacity),
            evicted: 0,
        }
    }

    pub(super) fn observe(&mut self, id: EventId, record: Record) {
        if let Some(slot) = self.index.get(id) {
            self.slots[slot as usize]
                .as_mut()
                .expect("indexed context is live")
                .1
                .observe(record);
            return;
        }
        if self.free.is_empty() {
            let oldest = self
                .order
                .pop_front()
                .expect("full context pool has an oldest event");
            self.take(oldest).expect("oldest context is live");
            self.evicted = self.evicted.saturating_add(1);
        }
        if self.order.len() == self.slots.len() {
            let index = &self.index;
            self.order.retain(|id| index.get(*id).is_some());
        }
        // Removal can leave a tombstone at the front even below the bound.
        // Strip it before any later full-pool eviction relies on FIFO order.
        while self
            .order
            .front()
            .is_some_and(|id| self.index.get(*id).is_none())
        {
            self.order.pop_front();
        }
        let slot = self.free.pop().expect("new context has a free slot");
        let mut context = EventContext::default();
        context.observe(record);
        self.slots[slot] = Some((id, context));
        self.index.insert(id, slot as u64);
        self.order.push_back(id);
    }

    pub(super) fn take(&mut self, id: EventId) -> Option<EventContext> {
        let slot = self.index.remove(id)? as usize;
        let (retained, context) = self.slots[slot].take().expect("indexed context is live");
        debug_assert_eq!(retained, id);
        self.free.push(slot);
        // IDs can reappear after completion when a worker publishes late
        // evidence. Remove their old FIFO entry before that ID is reusable;
        // an ID-only tombstone would otherwise revive in its former position.
        self.order.retain(|queued| *queued != id);
        Some(context)
    }

    pub(super) fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn evictions(&self) -> u64 {
        self.evicted
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<Option<(EventId, EventContext)>>()
            + self.free.capacity() * std::mem::size_of::<usize>()
            + self.order.capacity() * std::mem::size_of::<EventId>()
            + self.index.allocated_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn task(context: Context, name: &'static str) -> Record {
        Record::Attribute {
            context,
            key: "ov.task.name",
            value: AttributeValue::Text(name),
        }
    }

    #[test]
    fn task_label_keeps_exact_root_context_and_ignores_nested_attributes() {
        let root = Context {
            trace_id: crate::event_trace::TraceId(0x1234),
            ..Context::root(EventId(4))
        };
        let nested = Context {
            span_id: SpanId(40),
            ..root
        };
        let mut context = EventContext::default();
        context.observe(task(root, "startup-scan"));
        context.observe(task(nested, "nested-task"));
        assert_eq!(record_event_id(task(nested, "nested-task")), None);
        assert_eq!(
            record_event_id(Record::Attribute {
                context: root,
                key: "ov.task.name",
                value: AttributeValue::U64(5),
            }),
            None
        );
        let mut records = VecDeque::new();
        context.append_records(root.event_id, &mut records);
        assert_eq!(records.len(), 1);
        assert!(matches!(records[0], Record::Attribute {
            context: retained, key: "ov.task.name", value: AttributeValue::Text("startup-scan"),
        } if retained == root));
    }

    #[test]
    #[should_panic(expected = "semantic context belongs to one event")]
    fn task_label_cannot_cross_event_ownership() {
        let mut context = EventContext::default();
        context.observe(task(Context::root(EventId(4)), "first"));
        context.observe(task(Context::root(EventId(6)), "second"));
    }

    #[test]
    fn root_task_retention_reuses_pending_slots_without_allocating() {
        let mut pending = PendingContexts::with_capacity(4);
        let mut records = VecDeque::with_capacity(1);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for id in 0..1024 {
                let root = Context::root(EventId(id));
                pending.observe(root.event_id, task(root, "startup-scan"));
                pending.observe(
                    root.event_id,
                    task(
                        Context {
                            span_id: SpanId(20_000 + id),
                            ..root
                        },
                        "nested",
                    ),
                );
                // Ingestion routes only semantic records into this pool.
                let context = pending.take(root.event_id).unwrap();
                records.clear();
                context.append_records(root.event_id, &mut records);
                assert!(matches!(
                    records[0],
                    Record::Attribute {
                        context: retained,
                        value: AttributeValue::Text("startup-scan"),
                        ..
                    } if retained == root
                ));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(pending.evictions(), 0);
        assert_eq!(crate::event_trace::RECORD_BYTES, 96);
    }

    #[test]
    fn delegated_command_and_implementation_survive_raw_trace_eviction() {
        let context = Context::root(EventId(7));
        let identity = crate::event_trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "menu-accept",
        };
        let owner = Name::core("command-palette-mode");
        let mut evidence = EventContext::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                evidence.observe(Record::CommandTrigger { context, identity });
                evidence.observe(Record::CommandImplementation { context, owner });
                evidence.observe(Record::Command {
                    context,
                    namespace: &["core"],
                    mode: None,
                    name: "split-window-right",
                });
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(crate::event_trace::RECORD_BYTES, 96);
        let mut retained = VecDeque::new();
        evidence.append_records(context.event_id, &mut retained);
        assert_eq!(retained.len(), 3);
        assert!(
            matches!(retained[0], Record::CommandTrigger { identity: trigger, .. } if trigger == identity)
        );
        assert!(
            matches!(retained[1], Record::CommandImplementation { owner: observed, .. } if observed == owner)
        );
        assert!(matches!(
            retained[2],
            Record::Command {
                name: "split-window-right",
                ..
            }
        ));
    }

    #[test]
    #[should_panic(expected = "semantic context belongs to one event")]
    fn context_cannot_accept_another_events_evidence() {
        let mut context = EventContext::default();
        context.observe(Record::InputKey {
            id: EventId(1),
            key: KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        });
        context.observe(Record::InputKey {
            id: EventId(2),
            key: KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        });
    }

    #[test]
    fn wait_and_three_masks_survive_raw_trace_eviction_without_allocating() {
        let id = EventId(27);
        let wait = crate::event_trace::InputWait {
            event: id.0,
            path: crate::event_trace::InputWaitPath::Query,
            kernel_query: 1,
            worker_bits: crate::wake::MODE_RESULTS,
            notification_generation: 7,
            ..Default::default()
        };
        let mut evidence = EventContext::default();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for record in wait.records(id) {
                evidence.observe(record);
            }
            for (kind, mask) in [
                (
                    crate::event_trace::WorkKind::Pending,
                    crate::wake::MODE_RESULTS,
                ),
                (crate::event_trace::WorkKind::Armed, 1),
                (
                    crate::event_trace::WorkKind::Collected,
                    crate::wake::COLLECTOR_RESULTS,
                ),
            ] {
                evidence.observe(Record::WorkBits { id, kind, mask });
            }
        });
        assert_eq!(allocations, 0);
        let mut records = VecDeque::new();
        evidence.append_records(id, &mut records);
        let mut retained = crate::event_trace::InputWait::default();
        for record in &records {
            retained.observe(*record);
        }
        assert_eq!(retained, wait);
        assert!(records.iter().any(|record| matches!(record, Record::WorkBits { kind: crate::event_trace::WorkKind::Collected, mask, .. } if *mask == crate::wake::COLLECTOR_RESULTS)));
    }

    #[test]
    fn semantic_context_is_fixed_and_observation_allocates_nothing() {
        let id = EventId(9);
        let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        let mut evidence = EventContext::default();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                evidence.observe(Record::InputKey { id, key });
                evidence.observe(Record::OwnerMode {
                    id,
                    mode: Name::core("markdown-mode"),
                });
                evidence.observe(Record::Resource {
                    id,
                    role: ResourceRole::OwnerAtDispatch,
                    original_len: 64,
                    bytes: [b'a'; 64],
                    truncated: false,
                });
            }
        });
        assert_eq!(allocations, 0);
        assert!(
            // Fixed trigger and owner snapshots preserve exact span context.
            // Slots remain preallocated and reused; no variable routing stack.
            // The UI phase spans add about 350 bytes per retained sample and
            // the UI thread usage about 50. Wait delivery and processing facts
            // add 200 bounded bytes; they survive raw trace eviction.
            std::mem::size_of::<EventContext>() <= 1792,
            "context stride: {}",
            std::mem::size_of::<EventContext>()
        );
        let mut records = VecDeque::new();
        evidence.append_records(id, &mut records);
        assert_eq!(records.len(), 3);
        assert!(records
            .iter()
            .all(|record| record_event_id(*record) == Some(id)));
    }

    #[test]
    fn newest_command_is_atomic_and_replayed_map_resets_sequence() {
        let id = EventId(2);
        let mut evidence = EventContext::default();
        evidence.observe(Record::Command {
            context: Context::root(id),
            namespace: &["old"],
            mode: Some("old-mode"),
            name: "old",
        });
        evidence.observe(Record::Command {
            context: Context::root(id),
            namespace: &["new"],
            mode: None,
            name: "new",
        });
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        evidence.observe(Record::KeySequence {
            id,
            offset: 0,
            len: 1,
            total: 1,
            keys: [key; 4],
        });
        evidence.observe(Record::Keymap {
            id,
            kind: "global",
            mode: None,
            sequence_len: 1,
        });
        let mut records = VecDeque::new();
        evidence.append_records(id, &mut records);
        assert!(!records
            .iter()
            .any(|record| matches!(record, Record::KeySequence { .. })));
        assert!(records.iter().any(|record| matches!(
            record,
            Record::Command {
                namespace: &["new"],
                mode: None,
                name: "new",
                ..
            }
        )));
    }
    #[test]
    fn index_removes_collisions_including_wrapped_clusters() {
        let mut index = FixedIndex::with_capacity(4);
        let home = index.slots.len() - 1;
        let ids: Vec<_> = (0..1000)
            .map(EventId)
            .filter(|id| index.home(*id) == home)
            .take(4)
            .collect();
        assert_eq!(ids.len(), 4);
        for (value, id) in ids.iter().enumerate() {
            assert_eq!(index.insert(*id, value as u64), None);
        }
        assert_eq!(index.insert(ids[2], 22), Some(2));
        assert_eq!(index.remove(ids[1]), Some(1));
        assert_eq!(index.remove(ids[1]), None);
        assert_eq!(index.get(ids[0]), Some(0));
        assert_eq!(index.get(ids[2]), Some(22));
        assert_eq!(index.get(ids[3]), Some(3));
        assert_eq!(index.remove(ids[0]), Some(0));
        assert_eq!(index.get(ids[2]), Some(22));
        assert_eq!(index.get(ids[3]), Some(3));
        assert_eq!(index.insert(ids[1], 11), None);
        assert_eq!(index.get(ids[1]), Some(11));
    }

    #[test]
    fn index_sparse_id_churn_never_allocates_or_loses_survivors() {
        let mut index = FixedIndex::with_capacity(64);
        let bytes = index.allocated_bytes();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for cycle in 0..1000u64 {
                let base = cycle * 64;
                for offset in 0..64u64 {
                    let id = EventId((base + offset).wrapping_mul(0x100000001));
                    assert_eq!(index.insert(id, base + offset), None);
                }
                for offset in (0..64u64).step_by(2) {
                    let id = EventId((base + offset).wrapping_mul(0x100000001));
                    assert_eq!(index.remove(id), Some(base + offset));
                }
                for offset in (1..64u64).step_by(2) {
                    let id = EventId((base + offset).wrapping_mul(0x100000001));
                    assert_eq!(index.get(id), Some(base + offset));
                    assert_eq!(index.remove(id), Some(base + offset));
                }
                assert_eq!(index.len, 0);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(index.allocated_bytes(), bytes);
    }

    #[test]
    #[should_panic(expected = "event index owner exceeded its fixed capacity")]
    fn index_rejects_owner_overflow() {
        let mut index = FixedIndex::with_capacity(1);
        index.insert(EventId(1), 1);
        index.insert(EventId(2), 2);
    }
    #[test]
    fn pending_contexts_reuse_holes_and_evict_only_oldest_live() {
        let mut pending = PendingContexts::with_capacity(3);
        let record = |id| Record::OwnerMode {
            id: EventId(id),
            mode: Name::core("markdown-mode"),
        };
        for id in 1..=3 {
            pending.observe(EventId(id), record(id));
        }
        assert!(pending.take(EventId(1)).is_some());
        pending.observe(EventId(4), record(4));
        assert_eq!(pending.evictions(), 0);
        pending.observe(EventId(5), record(5));
        assert_eq!(pending.evictions(), 1);
        assert!(pending.take(EventId(2)).is_none());
        assert!(pending.take(EventId(3)).is_some());
        assert!(pending.take(EventId(4)).is_some());
        assert!(pending.take(EventId(5)).is_some());
    }

    #[test]
    fn pending_context_churn_and_updates_allocate_nothing() {
        let mut pending = PendingContexts::with_capacity(8);
        let bytes = pending.allocated_bytes();
        let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for cycle in 0..1000u64 {
                let base = cycle * 16;
                for offset in 0..8 {
                    let id = EventId(base + offset);
                    pending.observe(id, Record::InputKey { id, key });
                }
                for offset in (0..8).step_by(2) {
                    assert!(pending.take(EventId(base + offset)).is_some());
                }
                for offset in 8..12 {
                    let id = EventId(base + offset);
                    pending.observe(
                        id,
                        Record::OwnerMode {
                            id,
                            mode: Name::core("rust-mode"),
                        },
                    );
                    pending.observe(id, Record::InputKey { id, key });
                }
                // Evict two oldest live entries, then remove all survivors.
                for offset in 12..14 {
                    let id = EventId(base + offset);
                    pending.observe(id, Record::InputKey { id, key });
                }
                for offset in 0..14 {
                    pending.take(EventId(base + offset));
                }
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(pending.allocated_bytes(), bytes);
        assert_eq!(pending.evictions(), 2000);
    }
    #[test]
    fn pending_late_metadata_does_not_revive_an_old_fifo_position() {
        let mut pending = PendingContexts::with_capacity(2);
        let record = |id| Record::OwnerMode {
            id: EventId(id),
            mode: Name::core("markdown-mode"),
        };
        pending.observe(EventId(1), record(1));
        pending.observe(EventId(2), record(2));
        pending.take(EventId(1));
        pending.observe(EventId(1), record(1));
        pending.observe(EventId(3), record(3));
        assert!(pending.take(EventId(2)).is_none());
        assert!(pending.take(EventId(1)).is_some());
        assert!(pending.take(EventId(3)).is_some());
    }
    #[test]
    fn context_roundtrip_keeps_partial_sequences_bounds_and_each_resource_role() {
        let id = EventId(7);
        let mut context = EventContext::default();
        let now = Instant::now();
        context.observe(Record::EventStarted {
            id,
            origin: Origin::Key,
            at: now,
        });
        context.observe(Record::EventStarted {
            id,
            origin: Origin::Key,
            at: now + std::time::Duration::from_millis(1),
        });
        context.observe(Record::EventEnded {
            id,
            class: EventClass::Interaction,
            origin: Origin::Key,
            outcome: Outcome::Presented,
            started: now,
            ended: now + std::time::Duration::from_millis(2),
            first_response: Some(now),
        });
        let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        context.observe(Record::Keymap {
            id,
            kind: "global",
            mode: None,
            sequence_len: 8,
        });
        context.observe(Record::KeySequence {
            id,
            offset: 4,
            len: 4,
            total: 8,
            keys: [key; 4],
        });
        for role in [
            ResourceRole::OwnerAtDispatch,
            ResourceRole::RequestedDestination,
            ResourceRole::Destination,
            ResourceRole::PointerTarget,
        ] {
            context.observe(Record::Resource {
                id,
                role,
                original_len: 65,
                bytes: [b'x'; 64],
                truncated: true,
            });
        }
        let mut records = VecDeque::new();
        context.append_records(id, &mut records);
        assert!(matches!(records.front(), Some(Record::EventStarted { at, .. }) if *at == now));
        assert!(
            matches!(records.back(), Some(Record::EventEnded { ended, .. }) if *ended == now + std::time::Duration::from_millis(2))
        );
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record, Record::Resource { .. }))
                .count(),
            4
        );
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record, Record::KeySequence { .. }))
                .count(),
            1
        );
        assert!(records.iter().any(|record| matches!(
            record,
            Record::KeySequence {
                offset: 4,
                total: 8,
                ..
            }
        )));
    }
}
