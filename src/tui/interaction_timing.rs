//! Frame-owned causal lifecycles. Capture stays bounded and allocation-free;
//! aggregation, chart preparation and export belong to the background collector.
use super::interaction_collector::Collector;
use super::interaction_input::{InputEvent, Stamp};
use super::interaction_statistics::{Kind, Outcome, Snapshot};
use crate::event_trace::{
    self as trace, Context, EventId, Milestone, Phase, Record, SpanId, SpanKind, Status,
    UsageCapture,
};
use crossterm::event::{Event, MouseEventKind};
use std::collections::HashMap;
use std::time::Instant;

pub(super) struct FrozenStatistics {
    pub version: u64,
    pub projection: std::sync::Arc<crate::document::Projection<'static>>,
}

/// One shared preview request, independent of the host tracker's completion.
/// Its owner is supplied before request admission; completion never queries focus.
pub(super) struct PreviewEvent {
    pub(super) context: Context,
    pub(super) owner: super::window::WindowRef,
    pub(super) generation: u64,
    started: Instant,
    cause: trace::DeferredOwner,
    finished: bool,
    prefetch_hit: Option<bool>,
}
impl PreviewEvent {
    pub(super) fn begin(
        owner: super::window::WindowRef,
        generation: u64,
        cause: trace::DeferredOwner,
    ) -> Option<Self> {
        if !trace::enabled() {
            return None;
        }
        // Restore the captured cause before creating/entering the preview root.
        let _cause = cause.enter();
        let initiating = trace::current();
        let command = trace::current_command();
        let context = Context::root(trace::new_event_id());
        let started = Instant::now();
        trace::emit(Record::EventStarted {
            id: context.event_id,
            origin: trace::Origin::AsyncPreview,
            at: started,
        });
        trace::emit(Record::PreviewOwner {
            id: context.event_id,
            frame: owner.frame.0 as u64,
            window: (owner.window.slot() as u32, owner.window.generation()),
        });
        if let Some(initiating) = initiating {
            trace::emit(Record::PreviewCause {
                id: context.event_id,
                initiating,
                command,
            });
        }
        Some(Self {
            context,
            owner,
            generation,
            started,
            cause,
            finished: false,
            prefetch_hit: None,
        })
    }
    pub(super) fn set_prefetch_hit(&mut self, hit: bool) {
        self.prefetch_hit = Some(hit);
    }
    pub(super) fn enter(&self) -> trace::OwnerGuard {
        // Retain the initiating UI command in existing worker-cause facts.
        // Entering this derived root emits no named-command execution record.
        self.cause.derived(self.context).enter()
    }
    /// Called only after the shared preview owner validates the staged request.
    pub(super) fn presented(&mut self, serial: u64, at: Instant) {
        if self.finished {
            return;
        }
        if let Some(hit) = self.prefetch_hit {
            trace::emit(Record::Attribute {
                context: self.context,
                key: "pere.preview.prefetch_hit",
                value: trace::AttributeValue::Bool(hit),
            });
        }
        trace::emit(Record::ResultPublication {
            context: self.context,
            stage: trace::PublicationStage::Preview,
            reason: trace::PublicationReason::Selection,
            generation: self.generation,
            frame: self.owner.frame.0 as u64,
            serial,
            at,
        });
        trace::emit(Record::Milestone {
            id: self.context.event_id,
            name: Milestone::Flushed,
            at,
        });
        self.finish(trace::Outcome::Presented, at);
    }
    pub(super) fn finish(&mut self, outcome: trace::Outcome, at: Instant) {
        if self.finished {
            return;
        }
        self.finished = true;
        trace::emit(Record::EventEnded {
            id: self.context.event_id,
            class: trace::EventClass::Interaction,
            origin: trace::Origin::AsyncPreview,
            outcome,
            started: self.started,
            ended: at,
            first_response: None,
        });
    }
}
impl Drop for PreviewEvent {
    fn drop(&mut self) {
        if !self.finished {
            self.finish(trace::Outcome::Cancelled, Instant::now());
        }
    }
}

const CAPACITY: usize = 512;
// Notification cohorts plus bounded independent controller commands.
const GROUPS: usize = 32;
const STARTUP_GROUP: usize = 9;

#[derive(Clone, Copy)]
struct Observation {
    id: u64,
    started: Instant,
    kind: Kind,
    group: usize,
    first_response: Option<Instant>,
    phase: Phase,
    phase_since: Instant,
    task_done: bool,
    render_ready: bool,
    started_recorded: bool,
    class: trace::EventClass,
    /// The UI thread's usage when the event was admitted.
    usage: Option<ThreadUsage>,
    usage_enabled_at_admission: bool,
    pending_recorded: bool,
    wait: Option<trace::InputWait>,
}

/// One wall/core observation; CPU time and switches are populated only in full mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThreadUsage {
    at: Instant,
    cpu_ns: u64,
    involuntary: u64,
    voluntary: u64,
    /// `sched_getcpu`; `u32::MAX` when unknown.
    cpu: u32,
}

impl ThreadUsage {
    /// Core and wall time by default; exact CPU and switches only in full mode.
    /// None when full capture is unavailable or tracing is off.
    fn now(full: bool) -> Option<Self> {
        if !trace::enabled() {
            return None;
        }
        Self::read(full)
    }

    fn read(full: bool) -> Option<Self> {
        Self::read_with(full, Self::read_full)
    }

    fn read_with(full: bool, read_full: impl FnOnce() -> Option<(u64, u64, u64)>) -> Option<Self> {
        Self::read_at(full, Instant::now(), read_full)
    }

    fn read_at(
        full: bool,
        at: Instant,
        read_full: impl FnOnce() -> Option<(u64, u64, u64)>,
    ) -> Option<Self> {
        let (cpu_ns, involuntary, voluntary) = if full { read_full()? } else { (0, 0, 0) };
        Some(Self {
            at,
            cpu_ns,
            involuntary,
            voluntary,
            cpu: Self::current_cpu(),
        })
    }

    #[cfg(target_os = "linux")]
    fn current_cpu() -> u32 {
        // SAFETY: sched_getcpu takes no arguments and only reads. libc uses
        // rseq or the vDSO where available, avoiding per-event syscalls.
        u32::try_from(unsafe { libc::sched_getcpu() }).unwrap_or(u32::MAX)
    }

    #[cfg(not(target_os = "linux"))]
    fn current_cpu() -> u32 {
        u32::MAX
    }

    #[cfg(target_os = "linux")]
    fn read_full() -> Option<(u64, u64, u64)> {
        // getrusage's CPU estimates are too coarse for short interactions.
        let clock = rustix::time::clock_gettime_dynamic(rustix::time::DynamicClockId::Known(
            rustix::time::ClockId::ThreadCPUTime,
        ))
        .ok()?;
        // SAFETY: rusage is plain data; getrusage fills it or fails.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: the pointer is valid for the duration of the call.
        if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) } != 0 {
            return None;
        }
        Some((
            (clock.tv_sec.max(0) as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(clock.tv_nsec.max(0) as u64),
            usage.ru_nivcsw.max(0) as u64,
            usage.ru_nvcsw.max(0) as u64,
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn read_full() -> Option<(u64, u64, u64)> {
        None
    }

    fn record_since(self, start: Self, id: EventId, capture: UsageCapture) -> Record {
        Record::ThreadUsage {
            id,
            capture,
            since: start.at,
            until: self.at,
            cpu_ns: self.cpu_ns.saturating_sub(start.cpu_ns),
            involuntary: u32::try_from(self.involuntary.saturating_sub(start.involuntary))
                .unwrap_or(u32::MAX),
            voluntary: u32::try_from(self.voluntary.saturating_sub(start.voluntary))
                .unwrap_or(u32::MAX),
            cpu_start: start.cpu,
            cpu_end: self.cpu,
        }
    }
}

fn usage_record(
    start: Option<ThreadUsage>,
    end: Option<ThreadUsage>,
    full: bool,
    id: EventId,
    since: Instant,
    until: Instant,
    enabled_at_admission: bool,
) -> Record {
    match (start, end) {
        (Some(start), Some(end)) => end.record_since(
            start,
            id,
            if full {
                UsageCapture::Full
            } else {
                UsageCapture::NotCaptured
            },
        ),
        _ => Record::ThreadUsage {
            id,
            capture: if enabled_at_admission {
                UsageCapture::Unavailable
            } else {
                UsageCapture::NotCaptured
            },
            since: start.map_or(since, |usage| usage.at),
            until,
            cpu_ns: 0,
            involuntary: 0,
            voluntary: 0,
            cpu_start: start.map_or(u32::MAX, |usage| usage.cpu),
            cpu_end: u32::MAX,
        },
    }
}

pub(super) struct Tracker {
    pub collector: Collector,
    pub snapshot: Option<super::entry_view::Retired<FrozenStatistics>>,
    pub(super) statistics_generation: crate::mode::Generation,
    pub snapshot_ready: bool,
    snapshot_request: Option<u64>,
    full_usage: bool,
    current: Option<u64>,
    continuation: Option<EventId>,
    pending: [Option<u64>; GROUPS],
    observed: HashMap<u64, Observation>,
    #[cfg(test)]
    pub statistics: super::interaction_statistics::Statistics,
    #[cfg(test)]
    last_terminal_phase: Option<Record>,
    #[cfg(test)]
    pub(super) last_presentation: Option<Record>,
    #[cfg(test)]
    closed_phases: Vec<(Phase, Instant, Instant)>,
}

pub(crate) fn full_usage_requested() -> bool {
    std::env::var_os("PERE_INTERACTION_USAGE").is_some_and(|setting| setting == "full")
}

/// Populate the reserved payload before admitting input. Reserving a hash table
/// initializes its control bytes but can leave observation pages untouched.
/// Placeholder entries never pass through the tracker or emit trace records.
fn resident_observations() -> HashMap<u64, Observation> {
    let mut observed = HashMap::with_capacity(CAPACITY);
    let now = Instant::now();
    let placeholder = Observation {
        id: 0,
        started: now,
        kind: Kind::Key,
        group: 0,
        first_response: None,
        phase: Phase::Queue,
        phase_since: now,
        task_done: false,
        render_ready: false,
        started_recorded: false,
        class: trace::EventClass::Interaction,
        usage: None,
        usage_enabled_at_admission: false,
        pending_recorded: false,
        wait: None,
    };
    // Use the allocation's actual capacity, including its hash-table slack.
    for id in 0..observed.capacity() as u64 {
        observed.insert(id, Observation { id, ..placeholder });
    }
    // Keep the payload writes observable before the placeholders are removed.
    std::hint::black_box(&observed);
    observed.clear();
    observed
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            collector: Collector::default(),
            snapshot: None,
            statistics_generation: Default::default(),
            snapshot_ready: false,
            snapshot_request: None,
            full_usage: false,
            current: None,
            continuation: None,
            pending: [None; GROUPS],
            observed: resident_observations(),
            #[cfg(test)]
            statistics: super::interaction_statistics::Statistics::default(),
            #[cfg(test)]
            last_terminal_phase: None,
            #[cfg(test)]
            last_presentation: None,
            // Preallocated and capped so allocation regressions stay exact.
            #[cfg(test)]
            closed_phases: Vec::with_capacity(16),
        }
    }
}

impl Tracker {
    pub(super) fn full_usage(&self) -> bool {
        self.full_usage
    }

    pub(super) fn start(
        &mut self,
        settings: super::config::Telemetry,
        affinity: Option<crate::worker::UiAffinity>,
        full_usage: Option<bool>,
    ) -> Result<Option<String>, String> {
        // Resolve diagnostic policy once, before any interaction is admitted.
        self.full_usage = full_usage.unwrap_or_else(full_usage_requested);
        let reader = trace::start_session(
            settings.capture_capacity,
            settings.queued_batches,
            super::LAUNCHED.get().copied().unwrap_or_else(Instant::now),
        )?;
        if self.full_usage {
            reader.enable_startup_diagnostics();
        }
        let (collector, warning) = Collector::start(reader, settings, affinity, self.full_usage);
        self.collector = collector;
        Ok(warning)
    }

    /// Register the launch retrospectively, preserving its main-entry timestamp.
    /// Collector construction and an early worker completion cannot move it.
    pub(super) fn startup(&mut self, context: Context, started: Instant) {
        let stamp = Stamp {
            id: context.event_id.0,
            started,
            kind: Kind::Startup,
        };
        if self.insert(&stamp, STARTUP_GROUP, false) {
            self.ensure_start(stamp.id);
            let value = self.observed.get_mut(&stamp.id).unwrap();
            value.phase = Phase::Task;
            self.pending[STARTUP_GROUP] = Some(stamp.id);
        }
    }

    pub(super) fn startup_context(&self) -> Option<Context> {
        self.pending[STARTUP_GROUP].map(|id| Context::root(EventId(id)))
    }

    pub(super) fn observe(&mut self, input: &InputEvent) -> bool {
        let Some(stamp) = input.stamp.as_ref() else {
            return false;
        };
        if self.observed.contains_key(&stamp.id) {
            return true;
        }
        if let Event::Key(key) = input.event {
            if stamp.kind == Kind::Key {
                trace::emit(Record::InputKey {
                    id: EventId(stamp.id),
                    key,
                });
            }
        }
        if let Event::Mouse(mouse) = input.event {
            trace::emit(Record::InputMouse {
                id: EventId(stamp.id),
                mouse,
            });
        }
        let inserted = self.insert(stamp, event_group(&input.event, stamp.kind), false);
        if let Some(mut wait) = input.wait {
            if let Some(observed) = self.observed.get_mut(&stamp.id) {
                wait.cpu = observed
                    .usage
                    .and_then(|usage| (usage.cpu != u32::MAX).then_some(usage.cpu));
                observed.wait = Some(wait);
            }
        }
        if let Some(until) = input.escape_wait.filter(|until| *until >= stamp.started) {
            if let Some(value) = self.observed.get_mut(&stamp.id) {
                value.phase = Phase::EscapeWait;
            }
            self.transition(stamp.id, Phase::Queue, until);
        }
        inserted
    }

    fn insert(&mut self, stamp: &Stamp, group: usize, prestarted: bool) -> bool {
        self.insert_class(stamp, group, prestarted, trace::EventClass::Interaction)
    }

    fn insert_class(
        &mut self,
        stamp: &Stamp,
        group: usize,
        prestarted: bool,
        class: trace::EventClass,
    ) -> bool {
        if self.observed.len() == CAPACITY {
            for record in overflow_records_class(stamp, prestarted, Instant::now(), class)
                .into_iter()
                .flatten()
            {
                trace::emit(record);
            }
            return false;
        }
        self.observed.insert(
            stamp.id,
            Observation {
                id: stamp.id,
                started: stamp.started,
                kind: stamp.kind,
                group,
                first_response: None,
                phase: Phase::Queue,
                phase_since: stamp.started,
                task_done: false,
                render_ready: false,
                started_recorded: prestarted,
                class,
                usage: ThreadUsage::now(self.full_usage),
                wait: None,
                usage_enabled_at_admission: trace::enabled(),
                pending_recorded: false,
            },
        );
        true
    }

    pub(super) fn enter(&mut self, input: InputEvent, now: Instant) -> Event {
        self.settle(now);
        if input.stamp.as_ref().is_some_and(|stamp| {
            matches!(
                stamp.kind,
                Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste
            )
        }) {
            self.cancel_snapshot();
            self.continuation = None;
        }
        // A new intentional interaction takes ownership of the next result.
        // Earlier notification cohorts are explicitly superseded; their
        // lifetime must not inherit queries started by this newer input.
        // Replay keeps its original cohort and independent controller requests
        // retain their separately admitted lifetimes.
        if let Some(stamp) = input.stamp.as_ref() {
            let intentional = matches!(&input.event, Event::Key(key)
                    if stamp.kind == Kind::Key
                        && key.kind != crossterm::event::KeyEventKind::Release
                        && key.code != crossterm::event::KeyCode::Null)
                || matches!(&input.event, Event::Paste(_))
                || matches!(&input.event, Event::Mouse(mouse)
                    if matches!(mouse.kind, MouseEventKind::Down(_) | MouseEventKind::Drag(_)
                        | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight));
            if intentional && !self.pending.contains(&Some(stamp.id)) {
                for group in 1..=6 {
                    if let Some(id) = self.pending[group].take() {
                        self.record(id, Outcome::Coalesced, now);
                    }
                }
            }
        }
        let registered = self.observe(&input);
        let (event, stamp) = input.into_parts();
        self.current = stamp.filter(|_| registered).map(|stamp| stamp.id);
        if let Some(id) = self.current {
            if let Some(observation) = self.observed.get_mut(&id) {
                if !observation.pending_recorded {
                    observation.pending_recorded = true;
                    trace::record_work_for(
                        EventId(id),
                        trace::WorkKind::Pending,
                        super::key_input::pending_worker_bits(),
                    );
                    if let Some(wait) = observation.wait {
                        trace::record_work_for(
                            EventId(id),
                            trace::WorkKind::Armed,
                            u64::from(super::input_orchestration::source_results_dirty(
                                wait.worker_bits,
                                false,
                            )),
                        );
                    }
                }

                if let Some(wait) = observation.wait.as_mut() {
                    if let Some(epoch) = crate::tui::LAUNCHED.get() {
                        wait.read_ns = Some(
                            observation
                                .started
                                .saturating_duration_since(*epoch)
                                .as_nanos()
                                .min(u128::from(u64::MAX)) as u64,
                        );
                        wait.admission_ns = Some(
                            now.saturating_duration_since(*epoch)
                                .as_nanos()
                                .min(u128::from(u64::MAX)) as u64,
                        );
                    }
                    for record in wait.records(EventId(id)) {
                        trace::emit(record);
                    }
                }
            }
            self.transition(id, Phase::Dispatch, now);
        }
        event
    }

    pub(super) fn current_wait(&self) -> Option<trace::InputWait> {
        let id = self.current_context()?.event_id;
        self.observed.get(&id.0)?.wait
    }

    pub(super) fn current_context(&self) -> Option<Context> {
        self.current
            .or(self
                .continuation
                .filter(|id| self.observed.contains_key(&id.0))
                .map(|id| id.0))
            .or(self.pending[0])
            .or(self.pending[STARTUP_GROUP])
            .map(|id| Context::root(EventId(id)))
    }

    /// Terminal classification survives command metadata eviction and reordering.
    pub(super) fn exclude_statistics_command(&mut self) {
        if let Some(context) = self.current_context() {
            if let Some(observation) = self.observed.get_mut(&context.event_id.0) {
                observation.class = trace::EventClass::Diagnostic;
            }
        }
    }

    /// Retain the explicit cause of an accepted controller command across its
    /// synthetic dispatch, without borrowing another pending notification.
    pub(super) fn continue_event(&mut self, id: EventId) {
        self.continuation = self.observed.contains_key(&id.0).then_some(id);
    }

    pub(super) fn retain(&mut self, event: Event) -> InputEvent {
        if let Some(id) = self.current {
            self.transition(id, Phase::Queue, Instant::now());
        }
        InputEvent::with_stamp(
            event,
            self.current
                .take()
                .and_then(|id| self.observed.get(&id))
                .map(|value| Stamp {
                    id: value.id,
                    started: value.started,
                    kind: value.kind,
                }),
        )
    }

    pub(super) fn forget_input(&mut self, input: &InputEvent) {
        if let Some(stamp) = input.stamp.as_ref() {
            self.observed.remove(&stamp.id);
        }
    }

    /// A transport wake's resize placeholder is not another external resize.
    pub(super) fn forget_current(&mut self) {
        if let Some(id) = self.current.take() {
            self.observed.remove(&id);
        }
    }

    pub(super) fn settle(&mut self, now: Instant) {
        if let Some(id) = self.current.take() {
            self.ensure_start(id);
            self.transition(id, Phase::Task, now);
            let group = self.observed[&id].group;
            self.replace_pending(group, id, now);
        }
    }

    fn replace_pending(&mut self, group: usize, id: u64, now: Instant) {
        if let Some(old) = self.pending[group].replace(id) {
            if old != id {
                trace::emit(Record::Link {
                    context: Context::root(EventId(id)),
                    target: Context::root(EventId(old)),
                });
                self.record(old, Outcome::Coalesced, now);
            }
        }
    }

    pub(super) fn external(&mut self, id: EventId, kind: Kind, at: Instant, prestarted: bool) {
        self.external_class(id, kind, at, prestarted, trace::EventClass::Interaction);
    }

    fn external_class(
        &mut self,
        id: EventId,
        kind: Kind,
        at: Instant,
        prestarted: bool,
        class: trace::EventClass,
    ) {
        if self.observed.contains_key(&id.0) {
            return;
        }
        let stamp = Stamp {
            id: id.0,
            started: at,
            kind,
        };
        // Cosmetic deadlines cannot supersede a functional timer's result.
        let group = if class == trace::EventClass::Animation {
            7
        } else {
            group(kind)
        };
        if self.insert_class(&stamp, group, prestarted, class) {
            self.ensure_start(id.0);
            self.replace_pending(group, id.0, Instant::now());
        }
    }

    /// Controller commands are independent requests, rather than latest-only notifications.
    pub(super) fn external_command(&mut self, id: EventId, at: Instant) {
        if self.observed.contains_key(&id.0) {
            return;
        }
        let stamp = Stamp {
            id: id.0,
            started: at,
            kind: Kind::Socket,
        };
        let Some(group) = (STARTUP_GROUP + 1..GROUPS).find(|group| self.pending[*group].is_none())
        else {
            for record in overflow_records(&stamp, true, Instant::now())
                .into_iter()
                .flatten()
            {
                trace::emit(record);
            }
            return;
        };
        if self.insert(&stamp, group, true) {
            self.pending[group] = Some(id.0);
        }
    }

    pub(super) fn complete_event(&mut self, id: EventId, outcome: Outcome, at: Instant) {
        if matches!(outcome, Outcome::Presented | Outcome::NoChange)
            && self
                .observed
                .get(&id.0)
                .is_some_and(|value| value.kind == Kind::Startup)
        {
            return;
        }
        for slot in &mut self.pending {
            if *slot == Some(id.0) {
                *slot = None;
            }
        }
        if self.current == Some(id.0) {
            self.current = None;
        }
        self.record(id.0, outcome, at);
    }

    pub(super) fn timer(&mut self, due: Instant, reason: &'static str) {
        self.timer_class(due, reason, trace::EventClass::Interaction);
    }

    pub(super) fn animation(&mut self, due: Instant, reason: &'static str) {
        self.timer_class(due, reason, trace::EventClass::Animation);
    }

    fn timer_class(&mut self, due: Instant, reason: &'static str, class: trace::EventClass) {
        let id = trace::new_event_id();
        self.external_class(id, Kind::Timer, due, false, class);
        trace::emit(Record::Attribute {
            context: Context::root(id),
            key: "pere.timer.reason",
            value: trace::AttributeValue::Text(reason),
        });
    }

    pub(super) fn absorb(&mut self, input: InputEvent, now: Instant) {
        self.enter(input, now);
        self.settle(now);
        trace::post_event();
    }

    pub(super) fn discard(&mut self, input: InputEvent, outcome: Outcome, now: Instant) {
        if self.observe(&input) {
            if let Some(stamp) = input.stamp {
                self.record(stamp.id, outcome, now);
            }
        }
        trace::post_event();
    }

    pub(super) fn cancel_current(&mut self, outcome: Outcome, now: Instant) {
        if let Some(id) = self.current.take() {
            self.record(id, outcome, now);
        }
    }

    /// Finish an owner-proved no-op before an unrelated frame can claim it.
    /// Feedback already shown for this cause retains ordinary completion.
    pub(super) fn no_change_foreground(&mut self, now: Instant) {
        let candidate = self.current_context().map(|context| context.event_id);
        if let Some(id) = candidate {
            if self
                .observed
                .get(&id.0)
                .is_some_and(|value| value.first_response.is_none())
            {
                self.complete_event(id, Outcome::NoChange, now);
            }
        }
    }

    pub(super) fn cancel_pending(&mut self, outcome: Outcome, now: Instant) {
        // Cancelling a deferred command concerns its user cause, not unrelated
        // file/socket/timer observations already admitted in this frame.
        if let Some(id) = self.pending[0].take() {
            self.record(id, outcome, now);
        }
    }

    pub(super) fn ready(
        &mut self,
        now: Instant,
        task_ready: bool,
        render_ready: bool,
        diagnostic_pending: bool,
    ) {
        for id in self.pending.into_iter().flatten() {
            let value = self
                .observed
                .get_mut(&id)
                .expect("pending observation belongs to frame");
            let diagnostic_wait =
                diagnostic_pending && value.class == trace::EventClass::Diagnostic;
            let task_ready = task_ready && !diagnostic_wait;
            let render_ready = render_ready && !diagnostic_wait;
            if task_ready && !value.task_done {
                value.task_done = true;
                trace::emit(Record::Milestone {
                    id: EventId(id),
                    name: Milestone::TaskComplete,
                    at: now,
                });
            }
            if render_ready && !value.render_ready {
                value.render_ready = true;
                trace::emit(Record::Milestone {
                    id: EventId(id),
                    name: Milestone::RenderStateReady,
                    at: now,
                });
            }
            self.transition(
                id,
                if render_ready {
                    Phase::RenderReady
                } else {
                    Phase::Task
                },
                now,
            );
        }
    }

    pub(super) fn phase(&mut self, phase: Phase, now: Instant) {
        for id in self.pending.into_iter().flatten() {
            self.transition(id, phase, now);
        }
    }

    pub(super) fn milestone(&self, name: Milestone, at: Instant) {
        for id in self.pending.into_iter().flatten() {
            trace::emit(Record::Milestone {
                id: EventId(id),
                name,
                at,
            });
        }
    }

    pub(super) fn feedback(&mut self, now: Instant, changed: bool) {
        if changed {
            for id in self.pending.into_iter().flatten() {
                if let Some(value) = self.observed.get_mut(&id) {
                    if value.first_response.is_none() {
                        value.first_response = Some(now);
                        trace::emit(Record::Milestone {
                            id: EventId(id),
                            name: Milestone::FirstResponse,
                            at: now,
                        });
                    }
                }
            }
        }
    }

    /// Close transport work at its actual boundary even when the event still
    /// awaits another result. Subsequent polling/deadlines belong to Task.
    pub(super) fn flushed(&mut self, now: Instant, changed: bool) {
        self.milestone(Milestone::Flushed, now);
        self.feedback(now, changed);
        self.phase(Phase::Task, now);
    }

    pub(super) fn presentation(
        &mut self,
        at: Instant,
        changed: bool,
        frame: super::window::FrameId,
        serial: u64,
        written: super::presenter::Written,
        kept_body_rows: bool,
    ) {
        for id in self.pending.into_iter().flatten() {
            let record = Record::Presentation {
                id: EventId(id),
                frame: frame.0 as u64,
                serial,
                at,
                changed,
                rows: written.rows as u64,
                bytes: written.bytes as u64,
                kept_body_rows,
            };
            #[cfg(test)]
            {
                self.last_presentation = Some(record);
            }
            trace::emit(record);
        }
    }

    pub(super) fn complete(&mut self, now: Instant, changed: bool, diagnostic_pending: bool) {
        self.settle(now);
        for group in 0..GROUPS {
            if group == STARTUP_GROUP
                || diagnostic_pending
                    && self.pending[group]
                        .and_then(|id| self.observed.get(&id))
                        .is_some_and(|value| value.class == trace::EventClass::Diagnostic)
            {
                continue;
            }
            if let Some(id) = self.pending[group].take() {
                let responded = self
                    .observed
                    .get(&id)
                    .is_some_and(|value| value.first_response.is_some());
                self.record(
                    id,
                    if changed || responded {
                        Outcome::Presented
                    } else {
                        Outcome::NoChange
                    },
                    now,
                );
            }
        }
    }

    /// Only the usable-result publication site closes startup. No-op input,
    /// placeholder feedback and background notification completion cannot do it.
    pub(super) fn complete_startup(&mut self, flushed_at: Instant) {
        if let Some(id) = self.pending[STARTUP_GROUP].take() {
            self.record(id, Outcome::Presented, flushed_at);
        }
    }

    pub(super) fn finish(&mut self, outcome: Outcome, now: Instant) {
        self.current = None;
        self.pending.fill(None);
        while let Some(id) = self.observed.keys().next().copied() {
            self.record(id, outcome, now);
        }
        trace::flush();
    }

    pub(super) fn capture(
        &mut self,
        width: usize,
        catalog: std::sync::Arc<crate::mode::Catalog>,
    ) -> bool {
        trace::flush();
        let accepted = self.collector.capture(width, catalog);
        if accepted {
            self.snapshot_request = self.current_context().map(|context| context.event_id.0);
        }
        accepted
    }

    pub(super) fn accept_snapshot(&mut self, snapshot: Snapshot) -> bool {
        let valid = self
            .snapshot_request
            .take()
            .is_some_and(|id| self.observed.contains_key(&id));
        if valid {
            self.snapshot = Some(super::entry_view::Retired::new(FrozenStatistics {
                version: snapshot.version,
                projection: std::sync::Arc::new(snapshot.projection),
            }));
            self.statistics_generation.advance();
            self.snapshot_ready = true;
        }
        valid
    }

    /// Revoke an outstanding capture and any accepted-but-undispatched reply.
    /// The caller uses the return value to remove its matching deferred command.
    pub(super) fn cancel_snapshot(&mut self) -> bool {
        self.snapshot_request = None;
        std::mem::take(&mut self.snapshot_ready)
    }

    fn ensure_start(&mut self, id: u64) {
        if let Some(value) = self.observed.get_mut(&id) {
            if !value.started_recorded {
                trace::emit(Record::EventStarted {
                    id: EventId(id),
                    origin: origin(value.kind),
                    at: value.started,
                });
                let context = Context::root(EventId(id));
                trace::emit(Record::Attribute {
                    context,
                    key: "pere.event.id",
                    value: trace::AttributeValue::U64(id),
                });
                trace::emit(Record::Attribute {
                    context,
                    key: "pere.event.origin",
                    value: trace::AttributeValue::Text(match value.kind {
                        Kind::AsyncPreview => "async_preview",
                        Kind::Startup => "startup",
                        Kind::Key => "key",
                        Kind::Mouse => "mouse",
                        Kind::Wheel => "wheel",
                        Kind::Resize => "resize",
                        Kind::Focus => "focus",
                        Kind::Paste => "paste",
                        Kind::Timer => "timer",
                        Kind::File => "file",
                        Kind::Socket => "socket",
                        Kind::Worker => "worker",
                    }),
                });
                trace::emit(Record::Attribute {
                    context,
                    key: "pere.event.user_input",
                    value: trace::AttributeValue::Bool(matches!(
                        value.kind,
                        Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste
                    )),
                });
                value.started_recorded = true;
            }
        }
    }

    fn transition(&mut self, id: u64, phase: Phase, now: Instant) {
        let Some(value) = self.observed.get_mut(&id) else {
            return;
        };
        if value.phase == phase {
            return;
        }
        #[cfg(test)]
        if self.closed_phases.len() < self.closed_phases.capacity() {
            self.closed_phases
                .push((value.phase, value.phase_since, now));
        }
        trace::emit(Record::Span {
            id: EventId(id),
            span: trace::new_span_id(),
            trace_id: Context::root(EventId(id)).trace_id,
            kind: SpanKind::Internal,
            status: Status::Unset,
            parent: Some(SpanId(id)),
            phase: value.phase,
            start: value.phase_since,
            end: now,
            thread: trace::thread_tag(),
        });
        value.phase = phase;
        value.phase_since = now;
    }

    fn record(&mut self, id: u64, outcome: Outcome, now: Instant) {
        if self.continuation == Some(EventId(id)) {
            self.continuation = None;
        }
        self.ensure_start(id);
        if let Some(value) = self.observed.remove(&id) {
            let final_phase = Record::Span {
                id: EventId(id),
                span: trace::new_span_id(),
                trace_id: Context::root(EventId(id)).trace_id,
                kind: SpanKind::Internal,
                status: if outcome == Outcome::Failed {
                    Status::Error
                } else {
                    Status::Unset
                },
                parent: Some(SpanId(id)),
                phase: value.phase,
                start: value.phase_since,
                end: now,
                thread: trace::thread_tag(),
            };
            #[cfg(test)]
            {
                self.last_terminal_phase = Some(final_phase);
            }
            trace::emit(final_phase);
            if trace::enabled() {
                let end = value.usage.and_then(|_| {
                    ThreadUsage::read_at(self.full_usage, now, ThreadUsage::read_full)
                });
                let usage = usage_record(
                    value.usage,
                    end,
                    self.full_usage,
                    EventId(id),
                    value.started,
                    now,
                    value.usage_enabled_at_admission,
                );
                trace::emit(usage);
            }
            trace::emit(Record::EventEnded {
                class: value.class,
                id: EventId(id),
                origin: origin(value.kind),
                outcome: outcome_record(outcome),
                started: value.started,
                ended: now,
                first_response: value.first_response,
            });
            #[cfg(test)]
            if value.class == trace::EventClass::Interaction {
                self.statistics.record_with_feedback(
                    value.kind,
                    outcome,
                    now.saturating_duration_since(value.started),
                    value
                        .first_response
                        .map(|at| at.saturating_duration_since(value.started)),
                );
            }
        }
    }
}

fn overflow_records(stamp: &Stamp, prestarted: bool, now: Instant) -> [Option<Record>; 2] {
    overflow_records_class(stamp, prestarted, now, trace::EventClass::Interaction)
}

fn overflow_records_class(
    stamp: &Stamp,
    prestarted: bool,
    now: Instant,
    class: trace::EventClass,
) -> [Option<Record>; 2] {
    [
        (!prestarted).then_some(Record::EventStarted {
            id: EventId(stamp.id),
            origin: origin(stamp.kind),
            at: stamp.started,
        }),
        Some(Record::EventEnded {
            class,
            id: EventId(stamp.id),
            origin: origin(stamp.kind),
            outcome: trace::Outcome::Dropped,
            started: stamp.started,
            ended: now,
            first_response: None,
        }),
    ]
}

fn event_group(event: &Event, kind: Kind) -> usize {
    if matches!(event, Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved) {
        8
    } else {
        group(kind)
    }
}
fn group(kind: Kind) -> usize {
    match kind {
        Kind::AsyncPreview => unreachable!("preview lifecycles belong to PreviewEvent"),
        Kind::Startup => STARTUP_GROUP,
        Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste => 0,
        Kind::Resize => 1,
        Kind::Focus => 2,
        Kind::Timer => 3,
        Kind::File => 4,
        Kind::Socket => 5,
        Kind::Worker => 6,
    }
}
pub(super) fn origin(kind: Kind) -> trace::Origin {
    match kind {
        Kind::AsyncPreview => trace::Origin::AsyncPreview,
        Kind::Startup => trace::Origin::Startup,
        Kind::Key => trace::Origin::Key,
        Kind::Mouse => trace::Origin::Mouse,
        Kind::Wheel => trace::Origin::Wheel,
        Kind::Paste => trace::Origin::Paste,
        Kind::Resize => trace::Origin::Resize,
        Kind::Focus => trace::Origin::Focus,
        Kind::Timer => trace::Origin::Timer,
        Kind::File => trace::Origin::File,
        Kind::Socket => trace::Origin::Socket,
        Kind::Worker => trace::Origin::Worker,
    }
}
pub(super) fn kind(origin: trace::Origin) -> Kind {
    match origin {
        trace::Origin::AsyncPreview => Kind::AsyncPreview,
        trace::Origin::Startup => Kind::Startup,
        trace::Origin::Key => Kind::Key,
        trace::Origin::Mouse => Kind::Mouse,
        trace::Origin::Wheel => Kind::Wheel,
        trace::Origin::Paste => Kind::Paste,
        trace::Origin::Resize => Kind::Resize,
        trace::Origin::Focus => Kind::Focus,
        trace::Origin::Timer => Kind::Timer,
        trace::Origin::File => Kind::File,
        trace::Origin::Socket => Kind::Socket,
        trace::Origin::Worker => Kind::Worker,
    }
}
fn outcome_record(outcome: Outcome) -> trace::Outcome {
    match outcome {
        Outcome::Presented => trace::Outcome::Presented,
        Outcome::Coalesced => trace::Outcome::Coalesced,
        Outcome::Cancelled => trace::Outcome::Cancelled,
        Outcome::NoChange => trace::Outcome::NoChange,
        Outcome::Failed => trace::Outcome::Failed,
        Outcome::Dropped => trace::Outcome::Dropped,
        Outcome::InputDropped => trace::Outcome::InputDropped,
    }
}

#[cfg(test)]
mod lifecycle_tests;
