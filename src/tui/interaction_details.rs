//! Explicit, collector-owned explanations over bounded retained trace records.
//! Intervals describe observed wall time, never CPU usage or a critical path.
use super::interaction_statistics::{Kind, Outcome};
use crate::event_trace::{AttributeValue, Context, EventId, Milestone, Phase, Record};
use crate::org_node::{OrgBlock, OrgNode, OrgText};
use crate::worker::WorkerPermit;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Exact event ownership only: record loss remains Unknown in grouped reports.
pub(super) fn command_names(
    trace: &VecDeque<Record>,
    permit: &WorkerPermit,
) -> Result<HashMap<EventId, String>, String> {
    let mut names = HashMap::new();
    for (index, record) in trace.iter().enumerate() {
        if index % 256 == 0 {
            permit.check()?;
        }
        if let Record::Command {
            context,
            namespace,
            mode,
            name,
        } = record
        {
            names.insert(context.event_id, command_label(namespace, *mode, name));
        }
    }
    Ok(names)
}

pub(super) fn resource_label(original_len: u64, bytes: &[u8; 64], truncated: bool) -> String {
    let bytes = &bytes[..original_len.min(64) as usize];
    let display = match std::str::from_utf8(bytes) {
        Ok(text) => ov_text::sanitize_label(text).into_owned(),
        Err(_) => bytes
            .iter()
            .flat_map(|byte| std::ascii::escape_default(*byte))
            .map(char::from)
            .collect(),
    };
    if truncated {
        format!(
            "…{display} [suffix: {} of {original_len} bytes]",
            bytes.len()
        )
    } else {
        display
    }
}

fn resource_context(records: &[&Record], permit: &WorkerPermit) -> Result<OrgNode, String> {
    let mut section = OrgNode::new(None, "Resource evidence");
    let mut retained = 0;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Resource {
            role,
            original_len,
            bytes,
            truncated,
            ..
        } = **record
        {
            retained += 1;
            if retained <= 8 {
                let role = match role {
                    crate::event_trace::ResourceRole::OwnerAtDispatch => "Owner at dispatch",
                    crate::event_trace::ResourceRole::RequestedDestination => {
                        "Requested destination"
                    }
                    crate::event_trace::ResourceRole::Destination => "Adopted destination",
                };
                section.body.push(OrgBlock::Paragraph(vec![format!(
                    "{role}: {}",
                    resource_label(original_len, &bytes, truncated)
                )
                .into()]));
            }
        }
    }
    if retained == 0 {
        section.body.push(OrgBlock::Paragraph(vec![
            "Resource context unavailable (not recorded or no longer retained).".into(),
        ]));
    } else {
        section.body.push(OrgBlock::Paragraph(vec!["Resource snapshots belong to this event, separately from its command identity; they do not assert an atomic command/path pairing.".into()]));
        if retained > 8 {
            section.body.push(OrgBlock::Paragraph(vec![format!(
                "{} additional resource snapshots retained.",
                retained - 8
            )
            .into()]));
        }
    }
    Ok(section)
}

const MAX_EVENTS: usize = 8;
const MAX_LINKS: usize = 8;
const MAX_TASKS: usize = 4;
const PHASES: [(Phase, &str); 8] = [
    (Phase::Queue, "Queue"),
    (Phase::Dispatch, "Dispatch"),
    (Phase::Task, "Task / wait"),
    (Phase::RenderReady, "Render ready"),
    (Phase::FpsWait, "Frame pacing"),
    (Phase::Composite, "Composite"),
    (Phase::Encode, "Encode"),
    (Phase::Write, "Write / flush"),
];

#[derive(Clone, Copy, Debug)]
pub(super) struct RecentEvent {
    pub(super) event_id: Option<EventId>,
    pub(super) ordinal: u64,
    pub(super) kind: Kind,
    pub(super) outcome: Outcome,
    pub(super) elapsed_us: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Retention {
    pub(super) transport_dropped: u64,
    pub(super) records_evicted: u64,
    pub(super) unmatched_starts_evicted: u64,
    pub(super) unmatched_ends_evicted: u64,
}

struct TraceIndex<'a> {
    events: HashMap<EventId, Vec<&'a Record>>,
    links: HashMap<EventId, Vec<&'a Record>>,
    bounds: HashMap<EventId, Interval>,
    starts: HashSet<EventId>,
    interactions: HashSet<EventId>,
    excluded: HashSet<EventId>,
    first_ui: HashMap<EventId, (Instant, Phase)>,
}

impl<'a> TraceIndex<'a> {
    fn new(trace: &'a VecDeque<Record>, permit: &WorkerPermit) -> Result<Self, String> {
        let mut index = Self {
            events: HashMap::new(),
            links: HashMap::new(),
            bounds: HashMap::new(),
            starts: HashSet::new(),
            interactions: HashSet::new(),
            excluded: HashSet::new(),
            first_ui: HashMap::new(),
        };
        for (position, record) in trace.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Command {
                context,
                namespace,
                mode,
                name,
            } = *record
            {
                if super::interaction_context::is_statistics_name(namespace, mode, name) {
                    index.excluded.insert(context.event_id);
                }
            }
            let id = match *record {
                Record::EventStarted { id, .. }
                | Record::EventEnded { id, .. }
                | Record::Span { id, .. }
                | Record::Milestone { id, .. }
                | Record::Presentation { id, .. }
                | Record::Resource { id, .. } => id,
                Record::Attribute { context, .. } | Record::Command { context, .. } => {
                    context.event_id
                }
                Record::Link { context, target } => {
                    index
                        .links
                        .entry(context.event_id)
                        .or_default()
                        .push(record);
                    if context.event_id != target.event_id {
                        index.links.entry(target.event_id).or_default().push(record);
                    }
                    context.event_id
                }
            };
            if let Record::EventEnded { started, ended, .. } = *record {
                if started <= ended {
                    index.bounds.insert(id, (started, ended));
                }
            }
            if let Record::EventStarted { origin, .. } = *record {
                index.starts.insert(id);
                // Only explicit timer lifecycles can be autonomous animations.
                if origin != crate::event_trace::Origin::Timer {
                    index.interactions.insert(id);
                }
            }
            if let Record::EventEnded { class, .. } = *record {
                if class == crate::event_trace::EventClass::Interaction {
                    index.interactions.insert(id);
                } else {
                    index.excluded.insert(id);
                }
            }
            index.events.entry(id).or_default().push(record);
        }
        index.interactions.retain(|id| !index.excluded.contains(id));
        for (position, record) in trace.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Span {
                id,
                phase,
                parent,
                start,
                end,
                ..
            } = *record
            {
                if phase == Phase::WorkerTask
                    || parent != Some(Context::root(id).span_id)
                    || start > end
                {
                    continue;
                }
                let Some(bounds) = index.bounds.get(&id).copied() else {
                    continue;
                };
                let Some((start, _)) = clipped((start, end), bounds) else {
                    continue;
                };
                index
                    .first_ui
                    .entry(id)
                    .and_modify(|first| {
                        if start < first.0 {
                            *first = (start, phase);
                        }
                    })
                    .or_insert((start, phase));
            }
        }
        Ok(index)
    }

    fn records(&self, id: EventId) -> &[&'a Record] {
        self.events.get(&id).map_or(&[], Vec::as_slice)
    }
}

type Interval = (Instant, Instant);

fn clipped(interval: Interval, bounds: Interval) -> Option<Interval> {
    let start = interval.0.max(bounds.0);
    let end = interval.1.min(bounds.1);
    (start <= end).then_some((start, end))
}

fn union(intervals: &mut [Interval]) -> Duration {
    intervals.sort_unstable();
    let Some(&(mut start, mut end)) = intervals.first() else {
        return Duration::ZERO;
    };
    let mut total = Duration::ZERO;
    for &(next_start, next_end) in &intervals[1..] {
        if next_start <= end {
            end = end.max(next_end);
        } else {
            total = total.saturating_add(end.saturating_duration_since(start));
            start = next_start;
            end = next_end;
        }
    }
    total.saturating_add(end.saturating_duration_since(start))
}

fn elapsed(duration: Duration) -> String {
    super::interaction_statistics::format_us(duration.as_micros().min(u64::MAX as u128) as u64)
}

fn table_row(label: &str, value: impl Into<OrgText>) -> Vec<OrgText> {
    vec![label.into(), value.into()]
}

pub(super) fn command_label(namespace: &[&str], mode: Option<&str>, name: &str) -> String {
    let local = mode
        .filter(|stem| !stem.is_empty())
        .map_or_else(|| name.to_owned(), |stem| format!("{stem}-{name}"));
    format!("{}/{local}", namespace.join("/"))
}

fn command(records: &[&Record], permit: &WorkerPermit) -> Result<Option<String>, String> {
    let mut latest = None;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Command {
            namespace,
            mode,
            name,
            ..
        } = **record
        {
            latest = Some((namespace, mode, name));
        }
    }
    let Some((namespace, mode, name)) = latest else {
        return Ok(None);
    };
    Ok(Some(command_label(namespace, mode, name)))
}

fn tasks(
    records: &[&Record],
    bounds: Option<Interval>,
    relationship: &str,
    permit: &WorkerPermit,
) -> Result<Vec<String>, String> {
    let mut labels = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context,
            key: "ov.task.name",
            value: AttributeValue::Text(label),
        } = **record
        {
            labels.insert(context.span_id, label);
        }
    }
    let mut spans = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Span {
            id,
            span,
            phase: Phase::WorkerTask,
            start,
            end,
            ..
        } = **record
        {
            if start > end {
                continue;
            }
            let interval = bounds.and_then(|bounds| clipped((start, end), bounds));
            let duration = interval.map(|(start, end)| end.saturating_duration_since(start));
            let no_overlap = bounds.is_some() && interval.is_none();
            spans.push((duration, no_overlap, id, span));
        }
    }
    spans.sort_unstable_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.3 .0.cmp(&right.3 .0))
    });
    let omitted = spans.len().saturating_sub(MAX_TASKS);
    let mut lines: Vec<String> = spans
        .into_iter()
        .take(MAX_TASKS)
        .map(|(duration, no_overlap, id, span)| {
            let label = labels
                .get(&span)
                .copied()
                .unwrap_or("task name not retained");
            let duration = if no_overlap {
                "no overlap with event lifetime".to_owned()
            } else {
                duration.map_or_else(|| "interval unknown".to_owned(), elapsed)
            };
            format!(
                "{relationship} task: {label}; {duration}; event {}, span {}.",
                id.0, span.0
            )
        })
        .collect();
    if omitted != 0 {
        lines.push(format!(
            "{omitted} additional {relationship} task spans omitted."
        ));
    }
    Ok(lines)
}

pub(super) fn event_report(
    trace: &VecDeque<Record>,
    sample: RecentEvent,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let index = TraceIndex::new(trace, permit)?;
    event_details(sample, &index, permit)
}

fn event_details(
    sample: RecentEvent,
    index: &TraceIndex<'_>,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let mut node = OrgNode::new(
        None,
        format!(
            "Record {} · {}",
            sample.ordinal,
            elapsed(Duration::from_micros(sample.elapsed_us))
        ),
    );
    node.body.push(OrgBlock::Paragraph(vec![format!(
        "{} event; ordinal {}.",
        sample.kind.name(),
        sample.ordinal
    )
    .into()]));
    let Some(id) = sample.event_id else {
        node.body.push(OrgBlock::Paragraph(vec![
            "Event ID unavailable; phase and task correlation are unknown.".into(),
        ]));
        return Ok(node);
    };
    let context = Context::root(id);
    node.body.push(OrgBlock::Paragraph(vec![format!(
        "Event {}; trace {:032x}; root span {}.",
        id.0, context.trace_id.0, context.span_id.0
    )
    .into()]));
    let records = index.records(id);
    let mut attempts = 0u64;
    let mut changed = 0u64;
    let mut rows = 0u64;
    let mut bytes = 0u64;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Presentation {
            changed: visible,
            rows: written_rows,
            bytes: written_bytes,
            ..
        } = **record
        {
            attempts += 1;
            changed += u64::from(visible);
            rows = rows.saturating_add(written_rows);
            bytes = bytes.saturating_add(written_bytes);
        }
    }
    if attempts != 0 {
        node.body.push(OrgBlock::Paragraph(vec![format!("Shared presentation attempts: {attempts}; changed frames: {changed}; rows: {rows}; bytes: {bytes}. Frame work can serve several events." ).into()]));
    }
    let mut causes = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context,
            key,
            value: AttributeValue::Text(value),
        } = **record
        {
            if context.span_id == Context::root(id).span_id
                && matches!(key, "ov.timer.reason" | "ov.event.reason" | "ov.task.name")
                && !causes.contains(&value)
                && causes.len() < MAX_TASKS
            {
                causes.push(value);
            }
        }
    }
    if !causes.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![format!(
            "Cause: {}.",
            causes.join(", ")
        )
        .into()]));
    }
    node.body
        .push(OrgBlock::Paragraph(vec![command(records, permit)?
            .map_or_else(
                || {
                    if matches!(
                        sample.kind,
                        Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste | Kind::Socket
                    ) {
                        "Command: unknown (not retained or not recorded).".to_owned()
                    } else {
                        "This event is not an interactive command.".to_owned()
                    }
                },
                |name| format!("Command: {name}."),
            )
            .into()]));
    node.children.push(resource_context(records, permit)?);
    let bounds = index.bounds.get(&id).copied();
    let mut phases: Vec<Vec<Interval>> = PHASES.iter().map(|_| Vec::new()).collect();
    if let Some(bounds) = bounds {
        for (position, record) in records.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Span {
                phase,
                parent,
                start,
                end,
                ..
            } = **record
            {
                if parent != Some(context.span_id) || start > end {
                    continue;
                }
                if let Some(position) = PHASES.iter().position(|(candidate, _)| *candidate == phase)
                {
                    if let Some(interval) = clipped((start, end), bounds) {
                        phases[position].push(interval);
                    }
                }
            }
        }
    }
    let mut all_intervals = Vec::new();
    let mut table = vec![table_row("Phase", "Retained wall time")];
    let admission = bounds.and_then(|(start, _)| {
        index
            .first_ui
            .get(&id)
            .filter(|(_, phase)| *phase == Phase::Queue && index.starts.contains(&id))
            .map(|(first, _)| first.saturating_duration_since(start))
    });
    if let Some(wait) = admission {
        table.push(table_row("Before UI admission", elapsed(wait)));
    }
    let mut dominant: Option<(&str, Duration)> = None;
    for ((_, label), intervals) in PHASES.iter().zip(&mut phases) {
        let value = if intervals.is_empty() {
            "unknown".to_owned()
        } else {
            all_intervals.extend_from_slice(intervals);
            let duration = union(intervals);
            if dominant.is_none_or(|(_, previous)| duration > previous) {
                dominant = Some((label, duration));
            }
            elapsed(duration)
        };
        table.push(table_row(label, value));
    }
    if let Some((label, duration)) = dominant {
        node.body.push(OrgBlock::Paragraph(vec![format!(
            "Largest retained UI phase: {label} ({}).",
            elapsed(duration)
        )
        .into()]));
    }
    table.push(table_row(
        "UI phase coverage",
        match bounds {
            Some((start, end)) if all_intervals.is_empty() => format!(
                "No intervals retained / {}",
                elapsed(end.saturating_duration_since(start))
            ),
            Some((start, end)) => format!(
                "{} / {}",
                elapsed(union(&mut all_intervals)),
                elapsed(end.saturating_duration_since(start))
            ),
            None => "unknown (event end not retained)".to_owned(),
        },
    ));
    if let Some((start, end)) = bounds {
        if let Some(wait) = admission {
            all_intervals.push((start, start + wait));
        } else {
            table.push(table_row(
                "Before UI admission",
                "unknown (queue not retained)",
            ));
        }
        let accounted = union(&mut all_intervals);
        table.push(table_row(
            "Unattributed time",
            elapsed(
                end.saturating_duration_since(start)
                    .saturating_sub(accounted),
            ),
        ));
    }
    node.body.push(OrgBlock::Table(table));
    if admission.is_some_and(|wait| !wait.is_zero()) {
        node.body.push(OrgBlock::Paragraph(vec!["Before UI admission is the observed origin-to-first-queue-span gap. It is separate from retained UI phases and does not imply trace loss.".into()]));
    }
    if let Some((start, end)) = bounds {
        let mut milestones = vec![table_row("Milestone", "From event start")];
        for (position, record) in records.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Milestone { name, at, .. } = **record {
                if at < start || at > end {
                    continue;
                }
                let label = match name {
                    Milestone::TaskComplete => "Task ready",
                    Milestone::RenderStateReady => "Render ready",
                    Milestone::CompositeDone => "Composite done",
                    Milestone::ScreenUpdateReady => "Output encoded",
                    Milestone::Flushed => "Flushed",
                    Milestone::FirstResponse => continue,
                };
                milestones.push(table_row(
                    label,
                    elapsed(at.saturating_duration_since(start)),
                ));
            }
        }
        if milestones.len() > 1 {
            node.body.push(OrgBlock::Table(milestones));
        }
    }
    let mut work = tasks(records, bounds, "Direct", permit)?;
    let links = index.links.get(&id).map_or(&[][..], Vec::as_slice);
    let mut linked = Vec::new();
    for (position, record) in links.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let Record::Link { context, target } = **record else {
            continue;
        };
        let other = if context.event_id == id {
            target.event_id
        } else {
            context.event_id
        };
        if index.interactions.contains(&other)
            && !linked.contains(&other)
            && linked.len() < MAX_LINKS
        {
            linked.push(other);
            work.push(format!(
                "Explicit link: event {}, span {} → event {}, span {}.",
                context.event_id.0, context.span_id.0, target.event_id.0, target.span_id.0
            ));
            if other != id {
                work.extend(tasks(index.records(other), bounds, "Linked", permit)?);
            }
        }
    }
    if links.len() > MAX_LINKS {
        work.push("Additional retained links omitted.".to_owned());
    }
    if work.is_empty() {
        work.push(
            "No worker task or link records retained; this does not prove no work ran.".to_owned(),
        );
    }
    node.body.push(OrgBlock::List(
        work.into_iter().map(OrgText::from).collect(),
    ));
    node.body.push(OrgBlock::Paragraph(vec!["Retained intervals may be partial and are clipped to this event's lifetime. Worker spans can overlap each other and UI waits; they are not added to phase totals. Links show recorded correlation, not a proven critical path.".into()]));
    Ok(node)
}

fn phase_name(phase: Phase) -> &'static str {
    PHASES
        .iter()
        .find(|(candidate, _)| *candidate == phase)
        .map_or("Worker task", |(_, name)| *name)
}

fn longest_phases(
    trace: &VecDeque<Record>,
    index: &TraceIndex<'_>,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let mut selected = Vec::with_capacity(MAX_EVENTS + 1);
    for (position, record) in trace.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let Record::Span {
            id,
            span,
            phase,
            start,
            end,
            ..
        } = *record
        else {
            continue;
        };
        if !index.interactions.contains(&id) || start > end {
            continue;
        }
        let bounds = index.bounds.get(&id).copied();
        if bounds.is_some_and(|bounds| clipped((start, end), bounds).is_none()) {
            continue;
        }
        let duration = bounds.map_or_else(
            || end.saturating_duration_since(start),
            |bounds| {
                clipped((start, end), bounds).map_or(Duration::ZERO, |(start, end)| {
                    end.saturating_duration_since(start)
                })
            },
        );
        let position = selected.partition_point(
            |previous: &(Duration, EventId, crate::event_trace::SpanId, Phase, bool)| {
                previous.0 >= duration
            },
        );
        selected.insert(position, (duration, id, span, phase, bounds.is_some()));
        selected.truncate(MAX_EVENTS);
    }
    let mut node = OrgNode::new(None, "Longest retained phases");
    node.body.push(OrgBlock::Paragraph(vec!["Individual retained wall-time spans, including overlapping worker tasks. Root bounds clip spans when retained; otherwise the original span interval is shown explicitly as unclipped. These durations must not be added together. Autonomous animations, statistics commands and spans without retained interaction classification are omitted.".into()]));
    let mut lines = Vec::new();
    for (duration, id, span, phase, bounded) in selected {
        permit.check()?;
        let records = index.records(id);
        let description = if phase == Phase::WorkerTask {
            let mut label = None;
            for (position, record) in records.iter().enumerate() {
                if position % 256 == 0 {
                    permit.check()?;
                }
                if let Record::Attribute {
                    context,
                    key: "ov.task.name",
                    value: AttributeValue::Text(name),
                } = **record
                {
                    if context.span_id == span {
                        label = Some(name);
                        break;
                    }
                }
            }
            label.unwrap_or("task name not retained").to_owned()
        } else {
            command(records, permit)?
                .unwrap_or_else(|| "command not retained or not recorded".to_owned())
        };
        lines.push(
            format!(
                "{} · {} · {description}; event {}, span {}{}.",
                elapsed(duration),
                phase_name(phase),
                id.0,
                span.0,
                if bounded {
                    ""
                } else {
                    "; unclipped: event bounds not retained"
                }
            )
            .into(),
        );
    }
    if lines.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![
            "No valid phase spans retained.".into()
        ]));
    } else {
        node.body.push(OrgBlock::List(lines));
    }
    Ok(node)
}

pub(super) fn slow_interactions(
    trace: &VecDeque<Record>,
    recent: &[RecentEvent],
    retention: Retention,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    permit.check()?;
    let index = TraceIndex::new(trace, permit)?;
    let mut selected = Vec::with_capacity(MAX_EVENTS + 1);
    let mut presented = 0usize;
    let mut explained = 0usize;
    let mut missing_max = 0u64;
    let mut first_ordinal = u64::MAX;
    let mut last_ordinal = 0;
    for (position, sample) in recent.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if sample.outcome != Outcome::Presented {
            continue;
        }
        presented += 1;
        if !sample
            .event_id
            .is_some_and(|id| index.bounds.contains_key(&id) && index.first_ui.contains_key(&id))
        {
            missing_max = missing_max.max(sample.elapsed_us);
            continue;
        }
        explained += 1;
        first_ordinal = first_ordinal.min(sample.ordinal);
        last_ordinal = last_ordinal.max(sample.ordinal);
        let position = selected.partition_point(|previous: &RecentEvent| {
            (previous.elapsed_us, previous.ordinal) >= (sample.elapsed_us, sample.ordinal)
        });
        selected.insert(position, *sample);
        selected.truncate(MAX_EVENTS);
    }
    let mut section = OrgNode::new(None, "Slowest interaction spans");
    section.body.push(OrgBlock::Paragraph(vec![
        "Detailed events are the slowest recent presented results with retained event bounds and UI phase evidence. Charts and lifetime counts can cover a longer history than the bounded trace. Timings are observed wall time, not CPU time.".into(),
        format!("Trace loss: {} transport records; {} retained records evicted; {} unmatched starts and {} unmatched ends evicted.", retention.transport_dropped, retention.records_evicted, retention.unmatched_starts_evicted, retention.unmatched_ends_evicted).into(),
    ]));
    let mut horizon = vec![
        table_row("Recent presented", presented.to_string()),
        table_row("With phase evidence", explained.to_string()),
        table_row("Without evidence", (presented - explained).to_string()),
    ];
    if explained != 0 {
        horizon.push(table_row(
            "Evidence ordinals",
            format!("{first_ordinal}–{last_ordinal}"),
        ));
    }
    if presented != explained {
        horizon.push(table_row(
            "Slowest missing",
            elapsed(Duration::from_micros(missing_max)),
        ));
    }
    section.body.push(OrgBlock::Table(horizon));
    if presented != explained {
        section.body.push(OrgBlock::Paragraph(vec!["Results without enough retained evidence remain in the latency charts and counts. They are omitted from detailed ranking; no phase explanation is invented.".into()]));
    }
    section
        .children
        .push(longest_phases(trace, &index, permit)?);
    if selected.is_empty() {
        section
            .body
            .push(OrgBlock::Paragraph(vec![if presented == 0 {
                "No recent presented results."
            } else {
                "No recent presented results have enough retained phase evidence."
            }
            .into()]));
        return Ok(section);
    }
    for sample in selected {
        permit.check()?;
        section
            .children
            .push(event_details(sample, &index, permit)?);
    }
    Ok(section)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_trace::{Origin, SpanId, SpanKind, Status};
    use crate::org_node::{write_document, Spacing};

    fn sample(id: u64, ordinal: u64, elapsed_us: u64) -> RecentEvent {
        RecentEvent {
            event_id: Some(EventId(id)),
            ordinal,
            kind: Kind::Key,
            outcome: Outcome::Presented,
            elapsed_us,
        }
    }

    fn span(
        id: u64,
        number: u64,
        phase: Phase,
        epoch: Instant,
        start_ms: u64,
        end_ms: u64,
    ) -> Record {
        let context = Context::root(EventId(id));
        Record::Span {
            id: context.event_id,
            span: SpanId(number),
            trace_id: context.trace_id,
            kind: SpanKind::Internal,
            status: Status::Ok,
            parent: Some(context.span_id),
            phase,
            start: epoch + Duration::from_millis(start_ms),
            end: epoch + Duration::from_millis(end_ms),
            thread: 1,
        }
    }

    fn end(id: u64, epoch: Instant) -> Record {
        Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(id),
            origin: Origin::Key,
            outcome: crate::event_trace::Outcome::Presented,
            started: epoch,
            ended: epoch + Duration::from_millis(100),
            first_response: None,
        }
    }

    fn attribute(context: Context, key: &'static str, value: AttributeValue) -> Record {
        Record::Attribute {
            context,
            key,
            value,
        }
    }

    fn render(trace: Vec<Record>, recent: &[RecentEvent]) -> String {
        let section = slow_interactions(
            &trace.into(),
            recent,
            Retention::default(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        write_document("", [section], 8192, Spacing::Blank).to_string()
    }

    fn render_event(trace: Vec<Record>, recent: RecentEvent) -> String {
        let trace = trace.into();
        let permit = WorkerPermit::for_test();
        let index = TraceIndex::new(&trace, &permit).unwrap();
        let details = event_details(recent, &index, &permit).unwrap();
        write_document("", [details], 8192, Spacing::Blank).to_string()
    }

    #[test]
    fn out_of_order_records_keep_qualified_commands_and_named_tasks() {
        let epoch = Instant::now();
        let root = Context::root(EventId(1));
        let task = Context {
            span_id: SpanId(200),
            ..root
        };
        let text = render(
            vec![
                attribute(task, "ov.task.name", AttributeValue::Text("Read source")),
                end(1, epoch),
                span(1, 200, Phase::WorkerTask, epoch, 10, 90),
                span(1, 201, Phase::Task, epoch, 0, 100),
                Record::Command {
                    context: root,
                    namespace: &["ext", "nested"],
                    mode: Some("source"),
                    name: "next-line",
                },
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Key,
                    at: epoch,
                },
            ],
            &[sample(1, 42, 100_000)],
        );
        assert!(text.contains("ext/nested/source-next-line"));
        assert!(text.contains("Read source; 80.00 ms"));
        assert!(text.contains("ordinal 42"));
        assert!(text.contains("event 1, span 200"));
        assert!(!text.contains("first_response"));
    }

    #[test]
    fn overlapping_ui_intervals_use_union_and_workers_are_not_added() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 101, Phase::Queue, epoch, 0, 30),
                span(1, 102, Phase::Queue, epoch, 10, 40),
                span(1, 103, Phase::Write, epoch, 20, 80),
                span(1, 200, Phase::WorkerTask, epoch, 0, 100),
                span(1, 201, Phase::WorkerTask, epoch, 50, 120),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("40.00 ms"));
        assert!(text.contains("80.00 ms / 100.00 ms"));
        assert!(text.contains("Largest retained UI phase: Write / flush (60.00 ms)"));
        assert!(text.contains("100.00 ms; event 1, span 200"));
        assert!(text.contains("50.00 ms; event 1, span 201"));
        assert!(!text.contains("150.00 ms"));
    }

    #[test]
    fn unknown_records_are_distinct_from_observed_zero_duration() {
        let epoch = Instant::now();
        let missing = render_event(vec![], sample(1, 1, 100_000));
        assert!(missing.contains("unknown (event end not retained)"));
        assert!(missing.contains("Command: unknown"));
        let zero = render(
            vec![end(1, epoch), span(1, 100, Phase::Encode, epoch, 50, 50)],
            &[sample(1, 1, 100_000)],
        );
        assert!(zero.contains("0 µs"));
        assert!(zero.contains("unknown"));
        let mut no_id = sample(1, 2, 100_000);
        no_id.event_id = None;
        assert!(render_event(vec![], no_id).contains("Event ID unavailable"));
    }

    #[test]
    fn autonomous_animation_spans_never_enter_slowest_rankings() {
        let epoch = Instant::now();
        let mut animation = end(2, epoch);
        if let Record::EventEnded { class, origin, .. } = &mut animation {
            *class = crate::event_trace::EventClass::Animation;
            *origin = crate::event_trace::Origin::Timer;
        }
        let text = render(
            vec![
                end(1, epoch),
                animation,
                span(1, 100, Phase::Write, epoch, 0, 1),
                span(2, 200, Phase::Write, epoch, 0, 99),
                // An orphan timer span lacks the terminal classification witness.
                Record::EventStarted {
                    id: EventId(3),
                    origin: crate::event_trace::Origin::Timer,
                    at: epoch,
                },
                span(3, 300, Phase::Write, epoch, 0, 98),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("1.00 ms"));
        assert!(!text.contains("event 2, span 200"));
        assert!(!text.contains("event 3, span 300"));
    }

    #[test]
    fn diagnostic_classification_excludes_ranked_spans_after_reordering() {
        let epoch = Instant::now();
        let mut diagnostic = end(2, epoch);
        if let Record::EventEnded { class, .. } = &mut diagnostic {
            *class = crate::event_trace::EventClass::Diagnostic;
        }
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 0, 1),
                diagnostic,
                Record::EventStarted {
                    id: EventId(2),
                    origin: Origin::Key,
                    at: epoch,
                },
                span(2, 200, Phase::Write, epoch, 0, 99),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 1, span 100"));
        assert!(!text.contains("event 2, span 200"));
    }

    #[test]
    fn pending_statistics_command_is_not_ranked_before_its_terminal_classification() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 0, 1),
                Record::EventStarted {
                    id: EventId(2),
                    origin: Origin::Key,
                    at: epoch,
                },
                Record::Command {
                    context: Context::root(EventId(2)),
                    namespace: &["core"],
                    mode: None,
                    name: "interaction-stats",
                },
                span(2, 200, Phase::Dispatch, epoch, 0, 99),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 1, span 100"));
        assert!(!text.contains("event 2, span 200"));
    }

    #[test]
    fn resource_evidence_never_borrows_another_events_path_or_invents_missing_context() {
        let path = std::path::Path::new("/retained/project/target.rs");
        let other = super::super::interaction_context::resource_record(
            EventId(2),
            crate::event_trace::ResourceRole::Destination,
            path,
        );
        let text = render_event(vec![other], sample(1, 1, 100_000));
        assert!(text.contains("Resource context unavailable"));
        assert!(!text.contains("/retained/project/target.rs"));
        let own = super::super::interaction_context::resource_record(
            EventId(1),
            crate::event_trace::ResourceRole::Destination,
            path,
        );
        let text = render_event(vec![own], sample(1, 1, 100_000));
        assert!(text.contains("Adopted destination: /retained/project/target.rs"));
        assert!(text.contains("separately from its command identity"));
        let requested = super::super::interaction_context::resource_record(
            EventId(1),
            crate::event_trace::ResourceRole::RequestedDestination,
            path,
        );
        let text = render_event(vec![requested], sample(1, 1, 100_000));
        assert!(text.contains("Requested destination: /retained/project/target.rs"));
        assert!(!text.contains("Adopted destination:"));
    }

    #[test]
    fn distribution_commands_keep_exact_event_identity_and_latest_atomic_name() {
        let trace = VecDeque::from([
            Record::Command {
                context: Context::root(EventId(9)),
                namespace: &["ext"],
                mode: Some("source"),
                name: "old",
            },
            Record::Command {
                context: Context::root(EventId(2)),
                namespace: &["core"],
                mode: Some("org-mode"),
                name: "follow-link",
            },
            Record::Command {
                context: Context::root(EventId(9)),
                namespace: &["core"],
                mode: None,
                name: "forward-char",
            },
        ]);
        let names = command_names(&trace, &WorkerPermit::for_test()).unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names.get(&EventId(9)).unwrap(), "core/forward-char");
        assert_eq!(names.get(&EventId(2)).unwrap(), "core/org-mode-follow-link");
        assert!(!names.contains_key(&EventId(8)));
    }

    #[test]
    fn latest_atomic_command_does_not_inherit_an_earlier_mode_or_partial_attributes() {
        let epoch = Instant::now();
        let context = Context::root(EventId(1));
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Task, epoch, 0, 100),
                Record::Command {
                    context,
                    namespace: &["ext"],
                    mode: Some("source"),
                    name: "old",
                },
                attribute(context, "ov.command.mode", AttributeValue::Text("stale")),
                Record::Command {
                    context,
                    namespace: &["core"],
                    mode: None,
                    name: "forward-char",
                },
                attribute(context, "ov.command.name", AttributeValue::Text("partial")),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("Command: core/forward-char."));
        assert!(!text.contains("source-forward-char"));
        assert!(!text.contains("stale-forward-char"));
        assert!(!text.contains("core/partial"));
    }

    #[test]
    fn missing_phase_intervals_and_nonoverlapping_workers_are_not_zero_cost() {
        let epoch = Instant::now();
        let text = render_event(
            vec![
                end(1, epoch),
                span(1, 200, Phase::WorkerTask, epoch, 200, 300),
            ],
            sample(1, 1, 100_000),
        );
        assert!(text.contains("No intervals retained / 100.00 ms"));
        assert!(text.contains("no overlap with event lifetime"));
        assert!(!text.contains("0 µs"));
        assert!(!text.contains("task name not retained; 0.00 ms"));
    }

    #[test]
    fn direct_links_expose_correlation_and_clip_linked_worker_intervals() {
        let epoch = Instant::now();
        let source = Context::root(EventId(1));
        let completion = Context::root(EventId(2));
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Task, epoch, 0, 100),
                Record::Link {
                    context: completion,
                    target: source,
                },
                Record::EventStarted {
                    id: EventId(2),
                    origin: crate::event_trace::Origin::Worker,
                    at: epoch + Duration::from_millis(90),
                },
                span(2, 200, Phase::WorkerTask, epoch, 90, 150),
                attribute(
                    Context {
                        span_id: SpanId(200),
                        ..completion
                    },
                    "ov.task.name",
                    AttributeValue::Text("Linked work"),
                ),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 2, span 2 → event 1, span 1"));
        assert!(text.contains("Linked task: Linked work; 10.00 ms"));
        assert!(text.contains("not a proven critical path"));
    }

    #[test]
    fn report_caps_events_links_and_tasks_and_names_retention_loss() {
        let epoch = Instant::now();
        let recent: Vec<_> = (1..=20).map(|id| sample(id, id, id * 1000)).collect();
        let mut trace = VecDeque::new();
        for id in 1..=20 {
            trace.push_back(end(id, epoch));
            trace.push_back(span(id, 1000 + id, Phase::Task, epoch, 0, 100));
        }
        for id in 30..50 {
            trace.push_back(Record::Link {
                context: Context::root(EventId(id)),
                target: Context::root(EventId(20)),
            });
        }
        for number in 100..120 {
            trace.push_back(span(20, number, Phase::WorkerTask, epoch, 0, 10));
        }
        let report = slow_interactions(
            &trace,
            &recent,
            Retention {
                transport_dropped: 7,
                records_evicted: 100,
                unmatched_starts_evicted: 3,
                unmatched_ends_evicted: 4,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(report.children.len(), MAX_EVENTS + 1);
        let text = write_document("", [report], 8192, Spacing::Blank).to_string();
        assert!(text.contains("Record 20"));
        assert!(!text.contains("* Record 12"));
        assert!(text.contains("16 additional Direct task spans omitted"));
        assert!(text.contains("Additional retained links omitted"));
        assert!(text.contains("7 transport records; 100 retained records evicted"));
    }

    #[test]
    fn cancelled_and_coalesced_outcomes_do_not_rank_as_presented() {
        let mut recent = [sample(1, 1, 999_999), sample(2, 2, 999_999)];
        recent[0].outcome = Outcome::Cancelled;
        recent[1].outcome = Outcome::Coalesced;
        let text = render(vec![], &recent);
        assert!(text.contains("No recent presented results"));
        assert!(!text.contains("* Record"));
    }

    #[test]
    fn longest_span_ranking_clips_known_roots_and_marks_missing_bounds() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 90, 500),
                Record::EventStarted {
                    id: EventId(2),
                    origin: crate::event_trace::Origin::Worker,
                    at: epoch,
                },
                span(2, 200, Phase::WorkerTask, epoch, 0, 50),
                Record::Milestone {
                    id: EventId(1),
                    name: Milestone::TaskComplete,
                    at: epoch + Duration::from_millis(20),
                },
                Record::Milestone {
                    id: EventId(1),
                    name: Milestone::FirstResponse,
                    at: epoch + Duration::from_millis(5),
                },
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("Longest retained phases"));
        let worker = text.find("50.00 ms · Worker task").unwrap();
        let write = text.find("10.00 ms · Write / flush").unwrap();
        assert!(worker < write);
        assert!(text.contains("unclipped: event bounds not retained"));
        assert!(text.contains("Task ready"));
        assert!(!text.contains("First response"));
        assert!(!text.contains("410.00 ms"));
    }

    #[test]
    fn slow_event_ranking_uses_explainable_horizon_and_summarizes_missing_history() {
        let epoch = Instant::now();
        let report = slow_interactions(
            &[end(2, epoch), span(2, 200, Phase::Task, epoch, 0, 100)].into(),
            &[sample(1, 1, 2_000_000), sample(2, 2, 100_000)],
            Retention {
                records_evicted: 99,
                ..Default::default()
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(report.children.len(), 2);
        let text = write_document("", [report], 8192, Spacing::Blank).to_string();
        assert!(text.contains("Record 2"));
        assert!(!text.contains("* Record 1"));
        assert!(text.contains("Without evidence"));
        assert!(text.contains("2.00 s"));
        assert!(text.contains("omitted from detailed ranking"));
    }

    #[test]
    fn origin_to_queue_gap_is_reported_separately_from_ui_phase_coverage() {
        let epoch = Instant::now();
        let mut recent = sample(1, 1, 100_000);
        recent.kind = Kind::Worker;
        let text = render_event(
            vec![
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Worker,
                    at: epoch,
                },
                end(1, epoch),
                span(1, 100, Phase::Queue, epoch, 20, 30),
                span(1, 101, Phase::Task, epoch, 30, 100),
                attribute(
                    Context::root(EventId(1)),
                    "ov.task.name",
                    AttributeValue::Text("Read source"),
                ),
                Record::Presentation {
                    id: EventId(1),
                    frame: 1,
                    serial: 1,
                    at: epoch + Duration::from_millis(40),
                    changed: false,
                    rows: 0,
                    bytes: 20,
                },
                Record::Presentation {
                    id: EventId(1),
                    frame: 1,
                    serial: 2,
                    at: epoch + Duration::from_millis(100),
                    changed: true,
                    rows: 2,
                    bytes: 80,
                },
            ],
            recent,
        );
        assert!(text.contains("Before UI admission"));
        assert!(text.contains("20.00 ms"));
        assert!(text.contains("80.00 ms / 100.00 ms"));
        assert!(text.contains("Unattributed time"));
        assert!(text.contains("Cause: Read source"));
        assert!(text.contains("This event is not an interactive command"));
        assert!(text.contains("presentation attempts: 2; changed frames: 1; rows: 2; bytes: 100"));
    }
}
