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
pub(super) const OMITTED_PHASE_SPANS: &str = "pere.phase.omitted_spans";
pub(super) const OMITTED_PHASE_NS: &str = "pere.phase.omitted_ns";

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
            key: "pere.task.name",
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
                key: "pere.task.name",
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
                key: "pere.task.name",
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
mod tests;
