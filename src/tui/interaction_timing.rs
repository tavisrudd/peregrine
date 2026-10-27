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

/// One shared preview request, independent of the host tracker's completion.
/// Its owner is supplied before request admission; completion never queries focus.
pub(super) struct PreviewEvent {
    pub(super) context: Context,
    pub(super) owner: super::window::WindowRef,
    pub(super) generation: u64,
    started: Instant,
    cause: trace::DeferredOwner,
    finished: bool,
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
        })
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
        // SAFETY: sched_getcpu takes no arguments and only reads. On this
        // platform libc uses rseq or the vDSO; no CPU-time syscall is needed.
        u32::try_from(unsafe { libc::sched_getcpu() }).unwrap_or(u32::MAX)
    }

    #[cfg(not(target_os = "linux"))]
    fn current_cpu() -> u32 {
        u32::MAX
    }

    #[cfg(target_os = "linux")]
    fn read_full() -> Option<(u64, u64, u64)> {
        // getrusage's CPU estimates are too coarse for short interactions.
        let mut clock = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the pointer is valid for the duration of the call.
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut clock) } != 0 {
            return None;
        }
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
    pub snapshot: Option<Snapshot>,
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
    pub(super) fn start(
        &mut self,
        settings: super::config::Telemetry,
        affinity: Option<crate::worker::UiAffinity>,
    ) -> Result<Option<String>, String> {
        // Resolve diagnostic policy once, before any interaction is admitted.
        self.full_usage =
            std::env::var_os("OV_INTERACTION_USAGE").is_some_and(|setting| setting == "full");
        let (collector, warning) = Collector::start(
            trace::start_session(
                settings.capture_capacity,
                settings.queued_batches,
                super::LAUNCHED.get().copied().unwrap_or_else(Instant::now),
            )?,
            settings,
            affinity,
            self.full_usage,
        );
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
            key: "ov.timer.reason",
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

    pub(super) fn capture(&mut self, width: usize) -> bool {
        trace::flush();
        let accepted = self.collector.capture(width);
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
            self.snapshot = Some(snapshot);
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
                    key: "ov.event.id",
                    value: trace::AttributeValue::U64(id),
                });
                trace::emit(Record::Attribute {
                    context,
                    key: "ov.event.origin",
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
                    key: "ov.event.user_input",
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
mod lifecycle_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Duration;

    fn key(id: u64, started: Instant) -> InputEvent {
        InputEvent::with_stamp(
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(Stamp {
                id,
                started,
                kind: Kind::Key,
            }),
        )
    }

    #[test]
    fn preview_lifecycle_capture_enter_and_completion_allocate_nothing() {
        if !crate::test_fixtures::run_isolated(
            "tui::interaction_timing::lifecycle_tests::preview_lifecycle_capture_enter_and_completion_allocate_nothing", |_| {}) { return; }
        let _reader = trace::start_session(256, 64, Instant::now()).unwrap();
        let initiating = Context::root(trace::new_event_id());
        let _context = trace::context_guard(initiating);
        let _command = trace::command_guard(Some(trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "menu-next",
        }));
        let cause = trace::DeferredOwner::current();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for generation in 0..16 {
                let mut event = PreviewEvent::begin(
                    super::super::window::WindowRef::PRIMARY,
                    generation,
                    cause,
                )
                .unwrap();
                {
                    let _preview = event.enter();
                    assert_eq!(trace::current(), Some(event.context));
                    assert_eq!(
                        trace::current_command(),
                        Some(trace::CommandIdentity {
                            namespace: &["core"],
                            mode: None,
                            name: "menu-next",
                        })
                    );
                }
                assert_eq!(trace::current(), Some(initiating));
                event.presented(generation, Instant::now());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn resident_observations_admit_only_real_events_without_growing() {
        let mut tracker = Tracker::default();
        assert!(tracker.observed.is_empty());
        assert!(tracker.pending.iter().all(Option::is_none));
        assert!(tracker.current_context().is_none());
        let capacity = tracker.observed.capacity();
        let now = Instant::now();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            // Reuse the placeholder IDs as real input, then churn well past
            // the live-observation bound without growing its allocation.
            for id in 0..(CAPACITY * 4) as u64 {
                tracker.enter(key(id, now), now);
                tracker.feedback(now, true);
                tracker.complete(now, true, false);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(tracker.observed.capacity(), capacity);
        assert!(tracker.observed.is_empty());
        assert_eq!(
            tracker.statistics.count(Kind::Key, Outcome::Presented),
            (CAPACITY * 4) as u64
        );
    }

    #[test]
    fn diagnostic_admission_excludes_only_its_own_lifecycle_without_allocating() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(trace::new_event_id().0, now), now);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            tracker.exclude_statistics_command();
            tracker.feedback(now, true);
            tracker.complete(now, true, false);
        });
        assert_eq!(allocations, 0);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 0);
        tracker.enter(key(trace::new_event_id().0, now), now);
        tracker.feedback(now, true);
        tracker.complete(now, true, false);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
    }

    #[test]
    fn animations_preserve_user_and_functional_timer_results_without_allocating() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.enter(key(trace::new_event_id().0, start), start);
        tracker.settle(start);
        tracker.timer(start, "functional-timeout");
        let timer = tracker.pending[3];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            tracker.animation(start, "landing-pulse");
            assert!(tracker.pending[0].is_some());
            assert_eq!(tracker.pending[3], timer);
            tracker.feedback(start, true);
            tracker.complete(start, true, false);
            // Cosmetic cleanup cannot extend or replace either completed sample.
            for _ in 0..100 {
                tracker.animation(start, "link-pulse-expired");
                tracker.feedback(start, true);
                tracker.complete(start, true, false);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
        assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Presented), 1);
        assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Coalesced), 0);
        assert_eq!(trace::RECORD_BYTES, 96);
    }

    #[test]
    fn default_usage_never_reads_cpu_clock_or_switches_and_allocates_nothing() {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for id in 0..512 {
                let start =
                    ThreadUsage::read_with(false, || panic!("default called full reader")).unwrap();
                let end =
                    ThreadUsage::read_with(false, || panic!("default called full reader")).unwrap();
                let record = usage_record(
                    Some(start),
                    Some(end),
                    false,
                    EventId(id),
                    start.at,
                    end.at,
                    true,
                );
                assert!(matches!(
                    record,
                    Record::ThreadUsage {
                        capture: UsageCapture::NotCaptured,
                        ..
                    }
                ));
                std::hint::black_box(record);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn full_usage_reads_both_endpoints_and_failure_is_unavailable() {
        let start = ThreadUsage::read_with(true, || Some((100, 2, 3))).unwrap();
        let end = ThreadUsage::read_with(true, || Some((600, 4, 8))).unwrap();
        assert!(matches!(
            usage_record(
                Some(start),
                Some(end),
                true,
                EventId(1),
                start.at,
                end.at,
                true
            ),
            Record::ThreadUsage {
                capture: UsageCapture::Full,
                cpu_ns: 500,
                involuntary: 2,
                voluntary: 5,
                ..
            }
        ));
        let failed = ThreadUsage::read_with(true, || None);
        assert!(matches!(
            usage_record(
                Some(start),
                failed,
                true,
                EventId(2),
                start.at,
                end.at,
                true
            ),
            Record::ThreadUsage {
                capture: UsageCapture::Unavailable,
                ..
            }
        ));
    }

    #[test]
    fn partial_usage_keeps_known_core_and_tracing_off_admission_is_not_captured() {
        let since = Instant::now();
        let start = ThreadUsage {
            at: since + std::time::Duration::from_millis(1),
            cpu_ns: 100,
            involuntary: 0,
            voluntary: 0,
            cpu: 7,
        };
        let until = since + std::time::Duration::from_millis(2);
        let record = usage_record(Some(start), None, true, EventId(1), since, until, true);
        assert!(matches!(record, Record::ThreadUsage {
            capture: UsageCapture::Unavailable,
            since: at,
            cpu_start: 7,
            cpu_end: u32::MAX,
            ..
        } if at == start.at));
        assert!(matches!(
            usage_record(None, None, true, EventId(2), since, until, false),
            Record::ThreadUsage {
                capture: UsageCapture::NotCaptured,
                ..
            }
        ));
        assert!(matches!(
            usage_record(None, None, true, EventId(3), since, until, true),
            Record::ThreadUsage {
                capture: UsageCapture::Unavailable,
                ..
            }
        ));
        let end = ThreadUsage::read_at(false, until, || panic!("default full read")).unwrap();
        assert_eq!(end.at, until);
    }

    #[test]
    fn thread_usage_reports_the_delta_since_admission() {
        let start = Instant::now();
        let admitted = ThreadUsage {
            at: start,
            cpu_ns: 1_000,
            involuntary: 4,
            voluntary: 9,
            cpu: 2,
        };
        let ended = ThreadUsage {
            at: start + Duration::from_millis(5),
            cpu_ns: 201_000,
            involuntary: 7,
            voluntary: 9,
            cpu: 5,
        };
        assert!(matches!(
            ended.record_since(admitted, EventId(3), UsageCapture::Full),
            Record::ThreadUsage { id: EventId(3), capture: UsageCapture::Full, since, until, cpu_ns: 200_000, involuntary: 3, voluntary: 0, cpu_start: 2, cpu_end: 5 }
                if since == start && until == start + Duration::from_millis(5)
        ));
        #[cfg(target_os = "linux")]
        {
            let first = ThreadUsage::read(true).unwrap();
            let second = ThreadUsage::read(true).unwrap();
            assert!(second.cpu_ns >= first.cpu_ns && second.at >= first.at);
        }
    }

    #[test]
    fn a_lone_esc_starts_with_its_decoder_wait_as_its_own_phase() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let waited = start + Duration::from_millis(10);
        let dispatch = waited + Duration::from_micros(5);
        tracker.enter(key(1, start).after_escape_wait(waited), dispatch);
        assert_eq!(
            tracker.closed_phases,
            vec![
                (Phase::EscapeWait, start, waited),
                (Phase::Queue, waited, dispatch)
            ]
        );
        tracker.enter(key(2, dispatch), dispatch);
        assert!(!tracker.closed_phases[2..]
            .iter()
            .any(|(phase, ..)| *phase == Phase::EscapeWait));
    }

    #[test]
    fn final_phase_closes_at_terminal_outcome_and_retained_input_reenters_queue() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.enter(key(1, start), start);
        let held = tracker.retain(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
        assert_eq!(tracker.observed[&1].phase, Phase::Queue);
        assert_eq!(held.stamp.as_ref().unwrap().started, start);
        let dispatch = Instant::now();
        tracker.enter(held, dispatch);
        tracker.settle(dispatch);
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(1))));
        let write = dispatch + Duration::from_millis(1);
        let finish = dispatch + Duration::from_millis(2);
        tracker.phase(Phase::Write, write);
        tracker.complete(finish, false, false);
        assert!(
            matches!(tracker.last_terminal_phase, Some(Record::Span {phase: Phase::Write, start, end, ..}) if start == write && end == finish)
        );
        assert!(tracker.current_context().is_none());
        assert!(tracker.observed.is_empty());
    }

    #[test]
    fn intermediate_flush_ends_write_before_later_task_wait() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.enter(key(42, start), start);
        tracker.settle(start);
        tracker.phase(Phase::Write, start + Duration::from_micros(10));
        let flushed = start + Duration::from_micros(20);
        tracker.flushed(flushed, true);
        assert_eq!(tracker.observed[&42].phase, Phase::Task);
        assert_eq!(tracker.observed[&42].phase_since, flushed);
        tracker.presentation(
            flushed,
            true,
            super::super::window::FrameId(0),
            1,
            super::super::presenter::Written { rows: 1, bytes: 32 },
            false,
        );
        let finish = start + Duration::from_secs(1);
        tracker.complete(finish, false, false);
        assert!(matches!(tracker.last_terminal_phase,
            Some(Record::Span { phase: Phase::Task, start, end, .. })
            if start == flushed && end == finish));
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
    }

    #[test]
    fn new_user_input_supersedes_notification_without_borrowing_its_future_work() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.external(EventId(40), Kind::Resize, start, false);
        tracker.external(EventId(41), Kind::Worker, start, false);
        tracker.external_command(EventId(43), start);
        tracker.feedback(start + Duration::from_millis(1), true);
        tracker.enter(
            key(42, start + Duration::from_millis(2)),
            start + Duration::from_millis(2),
        );
        assert_eq!(
            tracker.statistics.count(Kind::Resize, Outcome::Coalesced),
            1
        );
        assert_eq!(
            tracker.statistics.count(Kind::Worker, Outcome::Coalesced),
            1
        );
        assert!(!tracker.observed.contains_key(&40));
        assert!(!tracker.observed.contains_key(&41));
        assert!(
            tracker.observed.contains_key(&43),
            "independent controller request survives"
        );
        tracker.settle(start + Duration::from_millis(3));
        // Replaying that same input is a continuation, not a new request.
        tracker.external(
            EventId(44),
            Kind::Worker,
            start + Duration::from_millis(4),
            false,
        );
        tracker.enter(
            key(42, start + Duration::from_millis(2)),
            start + Duration::from_millis(5),
        );
        assert!(tracker.observed.contains_key(&44));
    }

    #[test]
    fn ignored_inline_pointer_does_not_supersede_pending_notification() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.external(EventId(41), Kind::Worker, now, false);
        tracker.enter(
            InputEvent::with_stamp(
                Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
                Some(Stamp {
                    id: 42,
                    started: now,
                    kind: Kind::Mouse,
                }),
            ),
            now,
        );
        assert!(tracker.observed.contains_key(&41));
        assert_eq!(
            tracker.statistics.count(Kind::Worker, Outcome::Coalesced),
            0
        );
    }

    #[test]
    fn external_duplicate_keeps_original_phase_feedback_and_authoritative_start() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let id = EventId(42);
        tracker.external(id, Kind::Worker, start, true);
        tracker.feedback(start + Duration::from_millis(1), true);
        tracker.phase(Phase::Write, start + Duration::from_millis(2));
        tracker.external(id, Kind::Worker, start + Duration::from_secs(1), true);
        let kept = tracker.observed[&id.0];
        assert_eq!(kept.started, start);
        assert_eq!(kept.phase, Phase::Write);
        assert_eq!(kept.first_response, Some(start + Duration::from_millis(1)));
        assert_eq!(tracker.observed.len(), 1);
        let stamp = Stamp {
            id: 500,
            started: start,
            kind: Kind::Worker,
        };
        assert!(overflow_records(&stamp, true, start)[0].is_none());
        assert!(matches!(
            overflow_records(&stamp, false, start)[0],
            Some(Record::EventStarted { .. })
        ));
        assert!(matches!(
            overflow_records(&stamp, true, start)[1],
            Some(Record::EventEnded {
                outcome: trace::Outcome::Dropped,
                ..
            })
        ));
    }

    #[test]
    fn proved_noop_does_not_inherit_an_autonomous_timer_frame() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        tracker.enter(key(trace::new_event_id().0, start), start);
        tracker.timer(start, "test-deadline");
        tracker.no_change_foreground(start);
        tracker.feedback(start + Duration::from_millis(1), true);
        tracker.complete(start + Duration::from_millis(1), true, false);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 1);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 0);
        assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Presented), 1);
    }

    #[test]
    fn startup_preserves_main_entry_and_survives_notification_and_input_cohorts() {
        use std::time::Duration;
        let mut tracker = Tracker::default();
        let started = Instant::now() - Duration::from_millis(20);
        let context = Context::root(EventId(10));
        tracker.startup(context, started);
        assert_eq!(tracker.startup_context(), Some(context));
        assert_eq!(tracker.observed[&10].started, started);
        assert_eq!(tracker.observed[&10].phase, Phase::Task);
        assert_eq!(tracker.observed[&10].phase_since, started);
        tracker.no_change_foreground(Instant::now());
        tracker.complete(Instant::now(), false, false);
        assert_eq!(tracker.startup_context(), Some(context));
        let now = Instant::now();
        for (index, kind) in [Kind::File, Kind::Resize, Kind::Worker, Kind::Socket]
            .into_iter()
            .enumerate()
        {
            tracker.external(EventId(100 + index as u64), kind, now, false);
        }
        tracker.external_command(EventId(1000), now);
        tracker.enter(key(2000, now), now);
        tracker.settle(now);
        assert_eq!(tracker.startup_context(), Some(context));
        tracker.feedback(now, true);
        assert_eq!(tracker.observed[&10].first_response, Some(now));
        tracker.ready(now, false, false, false);
        assert_eq!(
            tracker.statistics.count(Kind::Startup, Outcome::Presented),
            0
        );
        let flushed = now + Duration::from_millis(5);
        tracker.ready(flushed, true, true, false);
        tracker.complete(flushed, true, false);
        assert_eq!(tracker.startup_context(), Some(context));
        tracker.complete_startup(flushed);
        assert_eq!(
            tracker.statistics.count(Kind::Startup, Outcome::Presented),
            1
        );
        assert!(tracker.startup_context().is_none());
        assert!(tracker.observed.is_empty());
        tracker.external(EventId(3000), Kind::File, flushed, false);
        tracker.complete(flushed, true, false);
        assert_eq!(
            tracker.statistics.count(Kind::Startup, Outcome::Presented),
            1
        );
    }

    #[test]
    fn startup_registration_and_completion_reuse_preallocated_storage() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            tracker.startup(Context::root(EventId(4000)), now);
            tracker.ready(now, true, true, false);
            tracker.complete(now, true, false);
            tracker.complete_startup(now);
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            tracker.statistics.count(Kind::Startup, Outcome::Presented),
            1
        );
    }

    #[test]
    fn lifecycle_recording_and_noop_completion_allocate_nothing_after_initialization() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for id in 1..=4096 {
                tracker.enter(key(id, start), start);
                tracker.settle(start);
                tracker.no_change_foreground(start);
                tracker.complete(start, false, false);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 4096);
        assert!(tracker.observed.is_empty());
    }

    #[test]
    fn controller_requests_are_independent_of_latest_socket_notifications() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        for id in 100..104 {
            tracker.external_command(EventId(id), now);
        }
        tracker.external(EventId(200), Kind::Socket, now, true);
        tracker.external(EventId(201), Kind::Socket, now, true);
        assert_eq!(
            tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
            1
        );
        assert_eq!(tracker.observed.len(), 5);
        for id in 100..104 {
            assert!(tracker.observed.contains_key(&id));
        }
        tracker.enter(key(300, now), now);
        tracker.complete_event(EventId(101), Outcome::Failed, now);
        tracker.complete_event(EventId(101), Outcome::Failed, now);
        assert_eq!(tracker.current, Some(300));
        assert_eq!(tracker.observed.len(), 4);
        assert!(!tracker.observed.contains_key(&101));
        assert!(!tracker.observed.contains_key(&201));
        assert_eq!(
            tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
            2
        );
        tracker.complete(now, false, false);
        assert!(tracker.observed.is_empty());
        assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::Failed), 1);
        assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 3);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 1);
    }

    fn snapshot(version: u64) -> Snapshot {
        let mut statistics = super::super::interaction_statistics::Statistics::default();
        statistics.record(Kind::Key, Outcome::NoChange, Duration::ZERO);
        let mut snapshot = statistics.snapshot(80);
        snapshot.version = version;
        snapshot
    }

    #[test]
    fn diagnostics_wait_only_for_their_own_completion() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(1, now), now);
        tracker.exclude_statistics_command();
        tracker.settle(now);
        tracker.external(EventId(2), Kind::Worker, now, false);
        tracker.ready(now, true, true, true);
        assert!(!tracker.observed[&1].task_done);
        assert!(tracker.observed[&2].task_done);
        tracker.complete(now, false, true);
        assert!(tracker.observed.contains_key(&1));
        assert!(!tracker.observed.contains_key(&2));
        tracker.ready(now, true, true, false);
        tracker.complete(now, false, false);
        assert!(tracker.observed.is_empty());
    }

    #[test]
    fn new_input_and_control_g_revoke_pending_and_ready_snapshots() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(1, now), now);
        tracker.snapshot_request = Some(1);
        tracker.enter(key(2, now), now);
        assert!(!tracker.accept_snapshot(snapshot(1)));
        assert!(!tracker.snapshot_ready);
        tracker.snapshot_request = Some(2);
        assert!(tracker.accept_snapshot(snapshot(2)));
        assert!(tracker.snapshot_ready);
        let cancel = InputEvent::with_stamp(
            Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            Some(Stamp {
                id: 3,
                started: now,
                kind: Kind::Key,
            }),
        );
        tracker.enter(cancel, now);
        assert!(!tracker.snapshot_ready);
        assert!(tracker.snapshot_request.is_none());
        // The old frozen contents may remain, but cannot schedule an open.
        assert_eq!(tracker.snapshot.as_ref().unwrap().version, 2);
        tracker.snapshot_request = Some(3);
        tracker.complete_event(EventId(3), Outcome::Cancelled, now);
        assert!(!tracker.accept_snapshot(snapshot(3)));
    }

    #[test]
    fn synthetic_replay_preserves_snapshot_owner_and_explicit_cancel_is_idempotent() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(1, now), now);
        tracker.snapshot_request = Some(1);
        tracker.enter(
            InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
            now,
        );
        assert!(tracker.accept_snapshot(snapshot(1)));
        assert!(tracker.cancel_snapshot());
        assert!(!tracker.cancel_snapshot());
        tracker.snapshot_request = Some(1);
        assert!(!tracker.cancel_snapshot());
        assert!(tracker.snapshot_request.is_none());
        assert!(!tracker.capture(80));
        assert!(tracker.snapshot_request.is_none());
    }

    #[test]
    fn full_controller_cohort_and_queued_inputs_record_without_allocating() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.startup(Context::root(EventId(8)), now);
        for id in STARTUP_GROUP + 1..GROUPS {
            tracker.external_command(EventId(id as u64), now);
        }
        for id in 100..109 {
            assert!(tracker.observe(&key(id, now)));
        }
        assert_eq!(tracker.observed.len(), 32);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                tracker.ready(now, true, true, false);
                tracker.phase(Phase::Composite, now);
                tracker.phase(Phase::Write, now);
                tracker.feedback(now, true);
            }
            tracker.finish(Outcome::Cancelled, now);
        });
        assert_eq!(allocations, 0);
        assert!(tracker.observed.is_empty());
        assert!(tracker.pending.iter().all(Option::is_none));
        assert_eq!(
            tracker.statistics.count(Kind::Socket, Outcome::Cancelled),
            (GROUPS - STARTUP_GROUP - 1) as u64
        );
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Cancelled), 9);
        assert_eq!(
            tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
            0
        );
    }

    #[test]
    fn controller_continuation_owns_synthetic_dispatch_and_statistics_capture() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(1, now), now);
        tracker.settle(now);
        tracker.external_command(EventId(2), now);
        tracker.external_command(EventId(3), now);
        tracker.continue_event(EventId(2));
        tracker.enter(
            InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
            now,
        );
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
        // Seed the accepted background capture, without installing global tracing.
        tracker.snapshot_request = tracker.current_context().map(|context| context.event_id.0);
        assert!(tracker.accept_snapshot(snapshot(2)));
        tracker.complete_event(EventId(3), Outcome::NoChange, now);
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
        tracker.complete_event(EventId(2), Outcome::NoChange, now);
        assert!(tracker.continuation.is_none());
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(1))));
        tracker.continue_event(EventId(999));
        assert!(tracker.continuation.is_none());
    }

    #[test]
    fn controller_continuation_is_bounded_and_new_user_input_revokes_it() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.external_command(EventId(2), now);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                tracker.continue_event(EventId(2));
                assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
                tracker.enter(
                    InputEvent::synthetic(Event::Key(KeyEvent::new(
                        KeyCode::Null,
                        KeyModifiers::NONE,
                    ))),
                    now,
                );
            }
            tracker.enter(key(4, now), now);
        });
        assert_eq!(allocations, 0);
        assert!(tracker.continuation.is_none());
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(4))));
        tracker.continue_event(EventId(2));
        // A real current input has precedence over a continuation.
        assert_eq!(tracker.current_context(), Some(Context::root(EventId(4))));
        tracker.finish(Outcome::Cancelled, now);
        assert!(tracker.continuation.is_none());
        assert!(tracker.current_context().is_none());
    }

    #[test]
    fn synthetic_controller_noop_finishes_only_its_explicit_foreground_owner() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.enter(key(1, now), now);
        tracker.settle(now);
        tracker.external_command(EventId(2), now);
        tracker.continue_event(EventId(2));
        tracker.enter(
            InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
            now,
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            tracker.no_change_foreground(now);
        });
        assert_eq!(allocations, 0);
        assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 1);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 0);
        assert_eq!(tracker.pending[0], Some(1));
        assert!(tracker.observed.contains_key(&1));
        assert!(!tracker.observed.contains_key(&2));
        assert!(!tracker.pending.contains(&Some(2)));
        assert!(tracker.continuation.is_none());
        tracker.feedback(now, true);
        tracker.complete(now, true, false);
        assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
    }

    #[test]
    fn foreground_noop_keeps_a_controller_owner_with_visible_feedback() {
        let mut tracker = Tracker::default();
        let now = Instant::now();
        tracker.external_command(EventId(2), now);
        tracker.continue_event(EventId(2));
        tracker.feedback(now, true);
        tracker.no_change_foreground(now);
        assert!(tracker.observed.contains_key(&2));
        tracker.complete(now, false, false);
        assert_eq!(
            tracker.statistics.count(Kind::Socket, Outcome::Presented),
            1
        );
        assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 0);
    }
}
