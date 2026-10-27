//! Allocation-free interaction accounting and cold, frozen Org statistics.
use super::faces::{self, FaceId};
use super::interaction_event_context::{EventContext, FixedIndex};
use crate::document::Projection;
use crate::mode::SourceFace;
use crate::org_node::{write_document, OrgBlock, OrgNode, OrgText, Spacing, StyledLine};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
const RECENT_CAPACITY: usize = super::config::Telemetry::DEFAULT.recent_capacity;
const BUCKETS: usize = 65;
/// Idle platform-memory samples retained: 30 minutes at the 500 ms interval.
const IDLE_MEMORY_CAPACITY: usize = 3600;
/// The named commands the statistics buttons run (`keymap` tests check them).
pub(super) const START_MEMORY_SAMPLING: &str = "core/interaction-stats-memory-sampling-start";
pub(super) const STOP_MEMORY_SAMPLING: &str = "core/interaction-stats-memory-sampling-stop";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    AsyncPreview,
    Startup,
    Key,
    Mouse,
    Wheel,
    Resize,
    Paste,
    Focus,
    Timer,
    File,
    Socket,
    Worker,
}

impl Kind {
    const ALL: [Self; 12] = [
        Self::AsyncPreview,
        Self::Startup,
        Self::Key,
        Self::Mouse,
        Self::Wheel,
        Self::Resize,
        Self::Paste,
        Self::Focus,
        Self::Timer,
        Self::File,
        Self::Socket,
        Self::Worker,
    ];

    fn in_all_interactions(self) -> bool {
        !matches!(self, Self::Startup | Self::AsyncPreview)
    }

    fn face(self) -> FaceId {
        match self {
            Self::AsyncPreview => faces::STATS_ASYNC_PREVIEW,
            Self::Startup => faces::STATS_TABLE_COMMAND,
            Self::Key => faces::STATS_KEY,
            Self::Mouse => faces::STATS_MOUSE,
            Self::Wheel => faces::STATS_WHEEL,
            Self::Resize => faces::STATS_RESIZE,
            Self::Focus => faces::STATS_FOCUS,
            Self::Paste => faces::STATS_PASTE,
            Self::Timer => faces::STATS_TIMER,
            Self::File => faces::STATS_FILE,
            Self::Socket => faces::STATS_SOCKET,
            Self::Worker => faces::STATS_WORKER,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::AsyncPreview => "Asynchronous previews",
            Self::Startup => "Startup",
            Self::Key => "Key",
            Self::Mouse => "Mouse",
            Self::Wheel => "Wheel",
            Self::Resize => "Resize",
            Self::Paste => "Paste",
            Self::Focus => "Focus",
            Self::Timer => "Timer",
            Self::File => "File",
            Self::Socket => "Socket",
            Self::Worker => "Worker",
        }
    }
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

impl Outcome {
    const ALL: [Self; 7] = [
        Self::Presented,
        Self::Coalesced,
        Self::Cancelled,
        Self::NoChange,
        Self::Failed,
        Self::Dropped,
        Self::InputDropped,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Presented => "Presented",
            Self::Coalesced => "Coalesced",
            Self::Cancelled => "Cancelled",
            Self::NoChange => "No change",
            Self::Failed => "Failed",
            Self::Dropped => "Telemetry dropped",
            Self::InputDropped => "Input dropped",
        }
    }
}

/// The last successful presentation observed for one interaction. Missing
/// evidence stays unknown rather than implying a zero-row full repaint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Presentation {
    pub rows_written: u64,
    pub kept_body_rows: bool,
}

#[derive(Clone, Copy)]
struct Sample {
    event_id: Option<crate::event_trace::EventId>,
    context: EventContext,
    kind: Kind,
    elapsed_us: u64,
    first_response_us: Option<u64>,
    outcome: Outcome,
    /// Latest collector memory sample in KiB; zero when unavailable.
    memory_kib: u32,
    memory_age_ms: u32,
    memory_fresh: bool,
    presentation: Option<Presentation>,
}

pub(crate) struct Statistics {
    version: u64,
    counts: [[u64; Outcome::ALL.len()]; Kind::ALL.len()],
    presented: [u64; BUCKETS],
    first_response: [u64; BUCKETS],
    feedback_counts: [[u64; Outcome::ALL.len()]; Kind::ALL.len()],
    recent: VecDeque<Sample>,
    recent_capacity: usize,
    recent_index: FixedIndex,
    /// The most recent platform-memory sample of any kind, in KiB.
    latest_memory_kib: u32,
    latest_memory_at: Option<Instant>,
    last_record_memory_at: Option<Instant>,
    /// Idle platform-memory samples on a wall-time axis, separate from the
    /// interaction records: allocated on the first sample, then bounded.
    idle_memory: VecDeque<IdleMemory>,
}

/// One idle platform-memory sample: milliseconds since main entry and KiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdleMemory {
    at_ms: u32,
    memory_kib: u32,
}

impl Default for Statistics {
    fn default() -> Self {
        Self::with_capacity(super::config::Telemetry::DEFAULT.recent_capacity)
    }
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub version: u64,
    pub projection: Projection<'static>,
}

/// Zero has its own bucket; positive buckets contain [2^(n-1), 2^n) µs.
fn bucket(us: u64) -> usize {
    (u64::BITS - us.leading_zeros()) as usize
}

impl Statistics {
    fn plot_overflow(&self) -> usize {
        self.recent
            .iter()
            .filter(|sample| {
                sample.outcome == Outcome::Presented && sample.elapsed_us > TIMELINE_CEILING_US
            })
            .count()
    }

    /// Payload storage only; allocator and container bookkeeping are excluded.
    pub(super) fn memory_capacity_report(&self) -> serde_json::Value {
        let sample_bytes = std::mem::size_of::<Sample>();
        serde_json::json!({
            "sample_bytes": sample_bytes,
            "configured_samples": self.recent_capacity,
            "allocated_sample_capacity": self.recent.capacity(),
            "configured_payload_bytes": self.recent_capacity * sample_bytes,
            "allocated_payload_bytes": self.recent.capacity() * sample_bytes,
            "context_bytes_per_sample": std::mem::size_of::<EventContext>(),
            "event_index_bytes": self.recent_index.allocated_bytes(),
        })
    }

    pub(crate) fn with_capacity(recent_capacity: usize) -> Self {
        assert!(recent_capacity > 0, "recent sample retention is nonempty");
        Self {
            version: 0,
            counts: [[0; Outcome::ALL.len()]; Kind::ALL.len()],
            presented: [0; BUCKETS],
            first_response: [0; BUCKETS],
            feedback_counts: [[0; Outcome::ALL.len()]; Kind::ALL.len()],
            recent: VecDeque::with_capacity(recent_capacity),
            recent_capacity,
            recent_index: FixedIndex::with_capacity(recent_capacity),
            latest_memory_kib: 0,
            latest_memory_at: None,
            last_record_memory_at: None,
            idle_memory: VecDeque::new(),
        }
    }

    /// A terminal lifecycle outcome, recorded once by the interaction owner.
    /// Dropped denotes lost telemetry, never a cancelled user interaction.
    #[cfg(test)]
    pub(crate) fn record(&mut self, kind: Kind, outcome: Outcome, elapsed: Duration) {
        self.record_with_feedback(kind, outcome, elapsed, None);
    }

    #[cfg(test)]
    pub(crate) fn record_with_feedback(
        &mut self,
        kind: Kind,
        outcome: Outcome,
        elapsed: Duration,
        first_response: Option<Duration>,
    ) {
        self.record_event_with_feedback(None, kind, outcome, elapsed, first_response);
    }

    /// Pair the terminal outcome with its event identity and visible response.
    /// Collection order is not event order, so the ordinal cannot replace the ID.
    #[cfg(test)]
    pub(crate) fn record_event_with_feedback(
        &mut self,
        event_id: Option<crate::event_trace::EventId>,
        kind: Kind,
        outcome: Outcome,
        elapsed: Duration,
        first_response: Option<Duration>,
    ) {
        self.record_event_with_context(
            event_id,
            kind,
            outcome,
            elapsed,
            first_response,
            EventContext::default(),
        );
    }

    pub(super) fn record_event_with_context(
        &mut self,
        event_id: Option<crate::event_trace::EventId>,
        kind: Kind,
        outcome: Outcome,
        elapsed: Duration,
        first_response: Option<Duration>,
        context: EventContext,
    ) {
        let elapsed_us = elapsed.as_micros().min(u64::MAX as u128) as u64;
        let first_response_us =
            first_response.map(|elapsed| elapsed.as_micros().min(u64::MAX as u128) as u64);
        self.version = self.version.saturating_add(1);
        let count = &mut self.counts[kind as usize][outcome as usize];
        *count = count.saturating_add(1);
        if outcome == Outcome::Presented && kind != Kind::AsyncPreview {
            let count = &mut self.presented[bucket(elapsed_us)];
            *count = count.saturating_add(1);
        }
        if let Some(us) = first_response_us.filter(|_| kind != Kind::AsyncPreview) {
            let count = &mut self.first_response[bucket(us)];
            *count = count.saturating_add(1);
            let count = &mut self.feedback_counts[kind as usize][outcome as usize];
            *count = count.saturating_add(1);
        }
        if self.recent.len() == self.recent_capacity {
            if let Some(id) = self.recent.pop_front().and_then(|sample| sample.event_id) {
                self.recent_index.remove(id);
            }
        }
        if let Some(id) = event_id {
            self.recent_index.insert(id, self.version);
        }
        self.recent.push_back(Sample {
            event_id,
            context,
            kind,
            elapsed_us,
            first_response_us,
            outcome,
            memory_kib: 0,
            memory_age_ms: 0,
            memory_fresh: false,
            presentation: None,
        });
    }

    /// Attach the collector's platform-memory sample to the record just
    /// added. Fixed-size and allocation-free, like the record itself.
    pub(super) fn record_memory(&mut self, memory_kib: u32, age_ms: u32, sampled_at: Instant) {
        if let Some(sample) = self.recent.back_mut() {
            sample.memory_kib = memory_kib;
            sample.memory_age_ms = age_ms;
            sample.memory_fresh = self.last_record_memory_at != Some(sampled_at);
        }
        if memory_kib != 0 {
            self.latest_memory_kib = memory_kib;
            self.latest_memory_at = Some(sampled_at);
            self.last_record_memory_at = Some(sampled_at);
        }
    }

    /// An idle sample from the parked collector. It takes no record ordinal
    /// and never enters latency statistics, percentiles or the timeline.
    pub(super) fn record_idle_memory(&mut self, at_ms: u32, memory_kib: u32, sampled_at: Instant) {
        if self.idle_memory.capacity() == 0 {
            self.idle_memory.reserve_exact(IDLE_MEMORY_CAPACITY);
        }
        if self.idle_memory.len() == IDLE_MEMORY_CAPACITY {
            self.idle_memory.pop_front();
        }
        self.idle_memory.push_back(IdleMemory { at_ms, memory_kib });
        self.latest_memory_kib = memory_kib;
        self.latest_memory_at = Some(sampled_at);
    }

    /// Latest, minimum and maximum platform memory over retained records and
    /// idle samples.
    fn memory_range(&self) -> Option<(u32, u32, u32)> {
        let (minimum, maximum) = self
            .recent
            .iter()
            .map(|sample| sample.memory_kib)
            .chain(self.idle_memory.iter().map(|sample| sample.memory_kib))
            .filter(|kib| *kib != 0)
            .fold(None, |range: Option<(u32, u32)>, kib| {
                Some(range.map_or((kib, kib), |(low, high)| (low.min(kib), high.max(kib))))
            })?;
        Some((self.latest_memory_kib, minimum, maximum))
    }

    /// The same owner controls sample and identity lifetime. A late record can
    /// update only the exact still-retained event, never a reused ring slot.
    pub(super) fn observe_context(
        &mut self,
        id: crate::event_trace::EventId,
        record: crate::event_trace::Record,
    ) -> bool {
        let Some(sample) = self.sample_mut(id) else {
            return false;
        };
        sample.context.observe(record);
        true
    }

    pub(super) fn observe_presentation(
        &mut self,
        id: crate::event_trace::EventId,
        presentation: Presentation,
    ) -> bool {
        let Some(sample) = self.sample_mut(id) else {
            return false;
        };
        sample.presentation = Some(presentation);
        true
    }

    fn sample_mut(&mut self, id: crate::event_trace::EventId) -> Option<&mut Sample> {
        let ordinal = self.recent_index.get(id)?;
        let first = self.version.saturating_sub(self.recent.len() as u64) + 1;
        let offset = usize::try_from(ordinal - first).expect("retained completion ordinal");
        let sample = &mut self.recent[offset];
        assert_eq!(
            sample.event_id,
            Some(id),
            "context index matches its owning sample"
        );
        Some(sample)
    }

    /// Explicit cold projection: identity survives independently of raw phases.
    pub(super) fn context_records(
        &self,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<VecDeque<crate::event_trace::Record>, String> {
        let mut records = VecDeque::new();
        for (position, sample) in self.recent.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Some(id) = sample.event_id {
                sample.context.append_records(id, &mut records);
            }
        }
        Ok(records)
    }

    pub(super) fn report_trace(
        &self,
        raw: &VecDeque<crate::event_trace::Record>,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<VecDeque<crate::event_trace::Record>, String> {
        let mut records = VecDeque::with_capacity(raw.len());
        for (position, record) in raw.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            let replaced = super::interaction_event_context::record_event_id(*record)
                .is_some_and(|id| self.recent_index.get(id).is_some());
            if !replaced {
                records.push_back(*record);
            }
        }
        records.extend(self.context_records(permit)?);
        Ok(records)
    }

    /// Serialize process-memory observations only when explicitly requested.
    /// Formatting and the export's clock read never run during ordinary recording.
    pub(crate) fn dump_json(&self) -> String {
        let first_ordinal = self.version.saturating_sub(self.recent.len() as u64) + 1;
        let samples: Vec<_> = self.recent.iter().enumerate().map(|(offset, sample)| json!({
            "record_ordinal": first_ordinal.saturating_add(offset as u64),
            "event_id": sample.event_id.map(|id| id.0),
            "kind": sample.kind,
            "outcome": sample.outcome,
            "outcome_elapsed_us": sample.elapsed_us,
            "completed_result_us": (sample.outcome == Outcome::Presented).then_some(sample.elapsed_us),
            "first_response_us": sample.first_response_us,
            "memory_kib": (sample.memory_kib != 0).then_some(sample.memory_kib),
            "memory_age_ms": (sample.memory_kib != 0).then_some(sample.memory_age_ms),
            "memory_sample_fresh": sample.memory_kib != 0 && sample.memory_fresh,
            "usage_capture": sample.context.usage_capture(),
            "rows_written": sample.presentation.map(|value| value.rows_written),
            "kept_body_rows": sample.presentation.map(|value| value.kept_body_rows),
        })).collect();
        let kinds: Vec<_> = Kind::ALL.iter().map(|kind| json!({
            "kind": kind,
            "outcomes": Outcome::ALL.iter().map(|outcome| json!({
                "outcome": outcome,
                "count": self.counts[*kind as usize][*outcome as usize],
                "with_first_response": self.feedback_counts[*kind as usize][*outcome as usize],
            })).collect::<Vec<_>>(),
        })).collect();
        json!({
            "schema_version": 2,
            "process_id": std::process::id(),
            "captured_at_unix_ms": SystemTime::now().duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_millis().min(u64::MAX as u128) as u64),
            "scope": "current process memory only",
            "units": "microseconds",
            "boundaries": {
                "start": "application-observed event origin; decoder ingress for terminal input",
                "first_response_us": "first changed successful frame flush; may be provisional feedback",
                "completed_result_us": "completed-result frame flush; only presented outcomes",
                "outcome_elapsed_us": "terminal lifecycle outcome; not necessarily a presentation",
                "excluded": ["hardware keypress", "display paint", "SSH arrival"],
            },
            "histogram": {
                "bucket_encoding": "index 0 contains 0; index n in 1..=64 contains [2^(n-1), 2^n) microseconds",
                "completed_result_counts": self.presented.as_slice(),
                "first_response_counts": self.first_response.as_slice(),
            },
            "lifetime_records": self.version,
            "lifetime_counts": kinds,
            "recent_capacity": self.recent_capacity,
            "recent_plot": {
                "floor_us": TIMELINE_FLOOR_US,
                "ceiling_us": TIMELINE_CEILING_US,
                "presented_above_ceiling": self.plot_overflow(),
            },
            "recent_samples": samples,
            "memory": {
                "metric": super::interaction_collector::MEMORY_METRIC,
                "unit": "KiB",
                "idle_interval_ms": 500,
                "idle_capacity": IDLE_MEMORY_CAPACITY,
                "idle_samples": self.idle_memory.iter().map(|sample| json!({
                    "at_ms": sample.at_ms,
                    "memory_kib": sample.memory_kib,
                })).collect::<Vec<_>>(),
                "idle_scope": "sampled about every 500 ms while the collector is parked and sampling is on; never interaction records",
                "source": super::interaction_collector::MEMORY_SOURCE,
                "source_scope": super::interaction_collector::MEMORY_SCOPE,
                "latest_kib": (self.latest_memory_kib != 0).then_some(self.latest_memory_kib),
                "sample_age_ms": self.latest_memory_at.map(|at| at.elapsed().as_millis()),
            },
        }).to_string()
    }

    #[cfg(test)]
    pub(super) fn count(&self, kind: Kind, outcome: Outcome) -> u64 {
        self.counts[kind as usize][outcome as usize]
    }

    pub(super) fn recent_events(&self) -> Vec<super::interaction_details::RecentEvent> {
        let first = self.version.saturating_sub(self.recent.len() as u64) + 1;
        self.recent
            .iter()
            .enumerate()
            .map(|(index, sample)| super::interaction_details::RecentEvent {
                event_id: sample.event_id,
                ordinal: first.saturating_add(index as u64),
                kind: sample.kind,
                outcome: sample.outcome,
                elapsed_us: sample.elapsed_us,
                memory_kib: sample.memory_kib,
                memory_age_ms: sample.memory_age_ms,
                presentation: sample.presentation,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self, width: usize) -> Snapshot {
        self.snapshot_details(width, false, Vec::new(), &HashMap::new(), None)
    }

    /// Formatting is explicit and cold. The resulting buffer never refreshes itself.
    pub(super) fn snapshot_details(
        &self,
        width: usize,
        memory_sampling: bool,
        details: Vec<OrgNode>,
        commands: &HashMap<crate::event_trace::EventId, String>,
        frozen: Option<std::sync::Arc<super::interaction_chart_selection::FrozenDetails>>,
    ) -> Snapshot {
        let frozen = frozen.unwrap_or_else(|| {
            std::sync::Arc::new(super::interaction_chart_selection::FrozenDetails {
                trace: VecDeque::new(),
                samples: self.recent_events(),
            })
        });
        let mut actions = super::interaction_chart_selection::Builder::new(frozen);
        let groups = distribution_groups(&self.recent, commands);
        let mut overview = OrgNode::new(None, "Interaction latency");
        overview.body.push(OrgBlock::Paragraph(vec![format!(
            "Recent interactions · {} presented / {} records · Snapshot #{} · origin → flush.",
            groups[0].values.len(),
            self.recent.len(),
            self.version
        )
        .into()]));
        overview.body.push(OrgBlock::Paragraph(vec![format!(
            "Process ID {}",
            std::process::id()
        )
        .into()]));
        if let Some((current, minimum, maximum)) = self.memory_range() {
            overview.body.push(OrgBlock::Paragraph(vec![format!(
                "{} · latest {} · sample age {} ms at snapshot · min {} · max {}.",
                super::interaction_collector::MEMORY_LABEL,
                format_kib(current),
                self.latest_memory_at
                    .map_or(0, |at| at.elapsed().as_millis()),
                format_kib(minimum),
                format_kib(maximum)
            )
            .into()]));
        } else {
            overview.body.push(OrgBlock::Paragraph(vec![
                if super::interaction_collector::MEMORY_SOURCE.is_some() {
                    format!(
                        "{} · no samples yet.",
                        super::interaction_collector::MEMORY_LABEL
                    )
                } else {
                    format!(
                        "{} · unavailable on this platform.",
                        super::interaction_collector::MEMORY_LABEL
                    )
                }
                .into(),
            ]));
        }
        overview.body.push(OrgBlock::StyledLiteral(summary_rows(
            &groups,
            width.saturating_sub(6),
        )));

        let mut counts = OrgNode::new(None, "Lifetime outcomes");
        let mut table: Vec<Vec<OrgText>> = vec![vec!["Outcome".into(), "Count".into()]];
        for outcome in Outcome::ALL {
            let total = self
                .counts
                .iter()
                .map(|counts| counts[outcome as usize])
                .fold(0u64, u64::saturating_add);
            table.push(vec![outcome.name().into(), total.to_string().into()]);
        }
        counts.body.push(OrgBlock::Table(table));

        let mut origins = OrgNode::new(None, "Lifetime origins");
        let mut table: Vec<Vec<OrgText>> = vec![vec!["Origin".into(), "Count".into()]];
        for kind in Kind::ALL {
            let total = self.counts[kind as usize]
                .into_iter()
                .fold(0u64, u64::saturating_add);
            table.push(vec![kind.name().into(), total.to_string().into()]);
        }
        origins.body.push(OrgBlock::Table(table));

        let mut distributions = OrgNode::new(None, "Latency breakdowns");
        let minimum = DISTRIBUTION_FLOOR_US;
        let maximum = groups[0].values.last().copied().unwrap_or(1);
        for (index, group) in chart_groups(&groups).iter().enumerate() {
            if group.values.is_empty() {
                continue;
            }
            // Startup has its own population and may exceed All interactions.
            // Give each chart enough range without stretching the All axis.
            let maximum = maximum.max(group.values.last().copied().unwrap_or(1));
            let maximum = if maximum >= 33_333 {
                maximum
            } else if maximum >= TIMELINE_FRAME_US {
                35_000
            } else {
                17_500
            };
            let mut lines = vec![chart_line(group.name.clone(), faces::STATS_MIXED, &[])];
            lines.extend(distribution_lines(
                group,
                width.saturating_sub(12).max(1),
                minimum,
                maximum,
                Some(&mut actions),
            ));
            let block = OrgBlock::StyledLiteral(lines);
            if index == 0 {
                overview.body.push(block);
            } else {
                distributions.body.push(block);
            }
        }

        let mut recent = OrgNode::new(None, "Recent events");
        recent.body.push(OrgBlock::Paragraph(vec![format!(
            "Event color · rolling percentile bands · Above 50 ms: {} (clamped).",
            self.plot_overflow()
        )
        .into()]));
        let plot = TimelinePlot::new(&self.recent, self.version, width.saturating_sub(16).max(1));
        recent
            .body
            .push(OrgBlock::Paragraph(vec![if memory_sampling {
                "Idle memory sampling is on: about every 500 ms while the collector is idle."
            } else {
                "Idle memory sampling is off."
            }
            .into()]));
        recent.body.push(OrgBlock::StyledLiteral(vec![memory_button(
            memory_sampling,
            &mut actions,
        )]));
        recent
            .body
            .push(OrgBlock::StyledLiteral(origin_legend(&self.recent, &plot)));
        if self
            .recent
            .iter()
            .any(|sample| sample.outcome == Outcome::Presented)
        {
            recent.body.push(OrgBlock::StyledLiteral(
                plot.styled_lines_with_actions(Some(&mut actions)),
            ));
        } else {
            recent.body.push(OrgBlock::Example(vec![
                "No recent presented interactions.".to_owned()
            ]));
        }
        if !self.idle_memory.is_empty() {
            recent.body.push(OrgBlock::StyledLiteral(idle_memory_strip(
                &self.idle_memory,
                width.saturating_sub(16 + IDLE_SCALE_WIDTH).max(1),
            )));
        }
        let mut caveats = OrgNode::new(None, "Details");
        caveats.body.push(OrgBlock::Paragraph(vec![format!(
            "Frozen snapshot; {} lifetime records. Asynchronous previews have their own distribution and initiating command details; All interactions, command distributions and rolling percentiles exclude them. All interactions and rolling percentiles also exclude startup; its grey timeline point and separate distributions retain it. Other summaries and distributions use the retained presented results. Coalesced, cancelled, unchanged and failed events remain separate. Command attribution requires retained metadata for that exact event. Unknown denotes unavailable interactive-input command metadata. Independent File, Timer, Focus and Resize events have no UI command; worker publications without a proven cause are Unattributed worker. All named groups appear in the summary. Charts show the twelve slowest named command groups by p99; Other commands retains the remainder. Unnamed categories always remain separate. Hardware keypress, display paint and SSH arrival are excluded. Timeline: x positions are presented events in record order; other outcomes take none; latency is log-scaled from 10 µs to 50 ms, with values outside that range clamped. A mixed-color cell contains tied event types.", self.version
        ).into()]));
        let mut command_names = OrgNode::new(None, "Command names");
        for (index, group) in groups.iter().filter(|group| group.command).enumerate() {
            command_names.body.push(OrgBlock::Paragraph(vec![format!(
                "C{} {}",
                index + 1,
                group.name
            )
            .into()]));
        }
        caveats.children = vec![counts, origins, command_names];
        overview.children.push(recent);
        let mut nodes = vec![overview, distributions, caveats];
        nodes.extend(details);
        let mut projection = write_document("", nodes, 8192, Spacing::Blank);
        shade_duration_units(&mut projection);
        projection.actions.provider = Some(actions.finish());
        Snapshot {
            version: self.version,
            projection,
        }
    }
}

/// Use the summary table's existing unit faces throughout the frozen view,
/// including prose and detail tables supplied by the trace collector.
fn duration_unit_face(unit: &str) -> FaceId {
    if unit == "µs" {
        faces::STATS_TABLE_MICROSECONDS
    } else {
        faces::STATS_SUMMARY
    }
}

pub(super) fn shade_duration_units(projection: &mut Projection<'_>) {
    let units: Vec<_> = projection
        .char_indices()
        .filter_map(|(start, _)| {
            let tail = &projection[start..];
            let unit = if tail.starts_with("µs") {
                "µs"
            } else if tail.starts_with("ms") {
                "ms"
            } else {
                return None;
            };
            let end = start + unit.len();
            let follows_number = projection[..start]
                .trim_end_matches(' ')
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_digit());
            let ends_word = !projection[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'));
            (follows_number && ends_word).then_some((start, end, duration_unit_face(unit)))
        })
        .collect();
    let original = std::mem::take(&mut projection.appearance);
    let mut spans: Vec<SourceFace> = Vec::new();
    let (mut appearance, mut unit) = (0, 0);
    // A cold snapshot pass merges disjoint UTF-8 spans while retaining every
    // existing background, numeric face and prepared action coordinate.
    for (offset, c) in projection.char_indices() {
        while appearance < original.len() && original[appearance].end <= offset {
            appearance += 1;
        }
        while unit < units.len() && units[unit].1 <= offset {
            unit += 1;
        }
        let base = original.get(appearance).filter(|span| span.start <= offset);
        let suffix = units.get(unit).filter(|span| span.0 <= offset);
        let Some(face) = suffix
            .map(|span| span.2)
            .or_else(|| base.map(|span| span.face))
        else {
            continue;
        };
        let background = base.and_then(|span| span.background);
        let end = offset + c.len_utf8();
        if let Some(previous) = spans
            .last_mut()
            .filter(|span| span.end == offset && span.face == face && span.background == background)
        {
            previous.end = end;
        } else {
            spans.push(SourceFace {
                start: offset,
                end,
                face,
                background,
            });
        }
    }
    projection.appearance = spans;
}

fn quantile(sorted: &[u64], numerator: usize, denominator: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = sorted
        .len()
        .saturating_mul(numerator)
        .div_ceil(denominator)
        .max(1);
    sorted.get(rank.saturating_sub(1)).copied()
}

/// Platform memory for prose: mebibytes with one decimal.
pub(super) fn format_kib(kib: u32) -> String {
    format!("{:.1} MiB", f64::from(kib) / 1024.0)
}

/// Platform memory for plot scale labels, at most five columns.
fn compact_kib(kib: u32) -> String {
    let mib = f64::from(kib) / 1024.0;
    if mib < 99.95 {
        format!("{mib:.1}M")
    } else if mib < 999.5 {
        format!("{mib:.0}M")
    } else {
        format!("{:.2}G", mib / 1024.0)
    }
}

pub(super) fn format_us(us: u64) -> String {
    if us < 1000 {
        format!("{us} µs")
    } else if us < 1_000_000 {
        format!("{:.2} ms", us as f64 / 1000.0)
    } else {
        format!("{:.2} s", us as f64 / 1_000_000.0)
    }
}

struct Distribution {
    startup: bool,
    name: String,
    kind: Option<Kind>,
    command: bool,
    unnamed: bool,
    values: Vec<u64>,
    members: Vec<usize>,
}

/// A command partition is independent of event origin. Known non-command
/// origins are not evidence that interactive dispatch metadata was lost.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum CommandCategory {
    Named(String),
    Startup,
    FileEvent,
    TimerEvent,
    FocusEvent,
    ResizeEvent,
    UnattributedWorker,
    UnknownInput,
}

impl CommandCategory {
    fn for_sample(sample: &Sample, command: Option<&String>) -> Self {
        if let Some(command) = command {
            return Self::Named(command.clone());
        }
        match sample.kind {
            Kind::AsyncPreview => unreachable!("previews have no command distribution"),
            Kind::Startup => Self::Startup,
            Kind::File => Self::FileEvent,
            Kind::Timer => Self::TimerEvent,
            Kind::Focus => Self::FocusEvent,
            Kind::Resize => Self::ResizeEvent,
            Kind::Worker => Self::UnattributedWorker,
            Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste | Kind::Socket => {
                Self::UnknownInput
            }
        }
    }

    fn label(self) -> String {
        match self {
            Self::Named(name) => name,
            Self::Startup => "Startup".into(),
            Self::FileEvent => "No UI command · File".into(),
            Self::TimerEvent => "No UI command · Timer".into(),
            Self::FocusEvent => "No UI command · Focus".into(),
            Self::ResizeEvent => "No UI command · Resize".into(),
            Self::UnattributedWorker => "Unattributed worker".into(),
            Self::UnknownInput => "Unknown".into(),
        }
    }
}

fn distribution_groups(
    samples: &VecDeque<Sample>,
    commands: &HashMap<crate::event_trace::EventId, String>,
) -> Vec<Distribution> {
    let make = |name, kind, command, unnamed, members: Vec<usize>| {
        let mut values: Vec<_> = members
            .iter()
            .map(|index| samples[*index].elapsed_us)
            .collect();
        values.sort_unstable();
        Distribution {
            startup: kind == Some(Kind::Startup),
            name,
            kind,
            command,
            unnamed,
            values,
            members,
        }
    };
    let presented: Vec<_> = samples
        .iter()
        .enumerate()
        .filter(|(_, sample)| sample.outcome == Outcome::Presented)
        .map(|(index, _)| index)
        .collect();
    let mut groups = vec![make(
        "All interactions".into(),
        None,
        false,
        false,
        presented
            .iter()
            .copied()
            .filter(|index| samples[*index].kind.in_all_interactions())
            .collect(),
    )];
    for kind in Kind::ALL {
        let members: Vec<_> = presented
            .iter()
            .copied()
            .filter(|index| samples[*index].kind == kind)
            .collect();
        if !members.is_empty() {
            groups.push(make(kind.name().into(), Some(kind), false, false, members));
        }
    }
    let mut by_command = BTreeMap::<CommandCategory, Vec<usize>>::new();
    for index in presented
        .into_iter()
        .filter(|index| samples[*index].kind != Kind::AsyncPreview)
    {
        by_command
            .entry(CommandCategory::for_sample(
                &samples[index],
                samples[index].event_id.and_then(|id| commands.get(&id)),
            ))
            .or_default()
            .push(index);
    }
    let mut named: Vec<_> = by_command
        .into_iter()
        .map(|(category, members)| {
            let unnamed = !matches!(category, CommandCategory::Named(_));
            let startup = matches!(category, CommandCategory::Startup);
            let mut group = make(category.label(), None, true, unnamed, members);
            group.startup = startup;
            group
        })
        .collect();
    named.sort_by(|left, right| {
        quantile(&right.values, 99, 100)
            .cmp(&quantile(&left.values, 99, 100))
            .then_with(|| left.name.cmp(&right.name))
    });
    groups.extend(named);
    groups
}

fn chart_groups(groups: &[Distribution]) -> Vec<Distribution> {
    let mut charts = Vec::new();
    let mut named = 0;
    let mut others = Vec::new();
    let mut other_members = Vec::new();
    for group in groups {
        if !group.command || group.unnamed || named < 12 {
            if group.command && !group.unnamed {
                named += 1;
            }
            charts.push(Distribution {
                startup: group.startup,
                name: group.name.clone(),
                kind: group.kind,
                command: group.command,
                unnamed: group.unnamed,
                values: group.values.clone(),
                members: group.members.clone(),
            });
        } else {
            others.extend_from_slice(&group.values);
            other_members.extend_from_slice(&group.members);
        }
    }
    if !others.is_empty() {
        others.sort_unstable();
        charts.push(Distribution {
            startup: false,
            name: "Other commands".into(),
            kind: None,
            command: true,
            unnamed: false,
            values: others,
            members: other_members,
        });
    }
    charts
}

fn compact_us(us: u64) -> String {
    if us < 1000 {
        format!("{us}µs")
    } else if us < 9_950 {
        format!("{:.1}ms", us as f64 / 1000.0)
    } else if us < 1_000_000 {
        format!("{}ms", us / 1000)
    } else if us < 10_000_000 {
        format!("{:.1}s", us as f64 / 1_000_000.0)
    } else if us < 10_000_000_000 {
        format!("{}s", us / 1_000_000)
    } else {
        format!("{:.0e}s", us as f64 / 1_000_000.0)
    }
}

fn clipped_label(text: &str, width: usize) -> String {
    if unicode_width::UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut cells = 0;
    for c in text.chars() {
        let next = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if cells + next + 1 > width {
            break;
        }
        out.push(c);
        cells += next;
    }
    out.push('…');
    out
}

fn summary_rows(groups: &[Distribution], width: usize) -> Vec<StyledLine> {
    let count_width = groups
        .iter()
        .map(|group| group.values.len().to_string().len())
        .max()
        .unwrap_or(1)
        .max(5);
    let value_width = groups
        .iter()
        .flat_map(|group| {
            [(0, 1), (50, 100), (75, 100), (95, 100), (99, 100), (1, 1)]
                .into_iter()
                .filter_map(|(n, d)| quantile(&group.values, n, d))
        })
        .map(|value| compact_us(value).chars().count())
        .max()
        .unwrap_or(3)
        .max(5);
    let label_width = width
        .saturating_sub(count_width + 6 * value_width + 7)
        .clamp(1, 32);
    let padded_label = |label: &str| {
        format!(
            "{}{}",
            label,
            " ".repeat(label_width.saturating_sub(unicode_width::UnicodeWidthStr::width(label)))
        )
    };
    let header=format!("{} {:>count_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$}",padded_label("Group"),"Count","min","p50","p75","p95","p99","max");
    let mut rows = vec![StyledLine {
        actions: Vec::new(),
        faces: vec![SourceFace {
            start: 0,
            end: header.len(),
            face: faces::STATS_TABLE_HEADER,
            background: None,
        }],
        text: header,
    }];
    let mut command_index = 0;
    let mut origin_heading = false;
    let mut command_heading = false;
    for group in groups {
        let section = if group.command && !command_heading {
            command_heading = true;
            Some("By UI command (all origins)")
        } else if group.kind.is_some() && !origin_heading {
            origin_heading = true;
            Some("By event origin")
        } else {
            None
        };
        if let Some(section) = section {
            rows.push(StyledLine {
                actions: Vec::new(),
                faces: vec![SourceFace {
                    start: 0,
                    end: section.len(),
                    face: faces::STATS_TABLE_HEADER,
                    background: None,
                }],
                text: section.into(),
            });
        }
        let (label, face) = if group.command {
            command_index += 1;
            let id = format!("C{command_index}");
            let indent = 1.min(label_width.saturating_sub(id.len()));
            let remaining = label_width.saturating_sub(indent + id.len());
            let label = if remaining >= 2 {
                format!(
                    "{}{} {}",
                    " ".repeat(indent),
                    id,
                    clipped_label(&group.name, remaining - 1)
                )
            } else {
                format!("{}{}", " ".repeat(indent), id)
            };
            (label, faces::STATS_TABLE_COMMAND)
        } else if group.kind.is_some() {
            let indent = usize::from(label_width > 1);
            (
                format!(
                    "{}{}",
                    " ".repeat(indent),
                    clipped_label(&group.name, label_width - indent)
                ),
                faces::STATS_TABLE_EVENT,
            )
        } else {
            (
                clipped_label(&group.name, label_width),
                faces::STATS_TABLE_AGGREGATE,
            )
        };
        let mut text = format!(
            "{} {:>count_width$}",
            padded_label(&label),
            group.values.len()
        );
        let mut units = Vec::new();
        for (numerator, denominator) in [(0, 1), (50, 100), (75, 100), (95, 100), (99, 100), (1, 1)]
        {
            let elapsed = quantile(&group.values, numerator, denominator);
            let value = elapsed.map_or_else(|| "—".into(), compact_us);
            text.push(' ');
            text.push_str(&format!("{value:>value_width$}"));
            let unit = value
                .strip_suffix("µs")
                .map(|_| "µs")
                .or_else(|| value.strip_suffix("ms").map(|_| "ms"))
                .or_else(|| value.strip_suffix('s').map(|_| "s"));
            if let Some(unit) = unit {
                let number_face = if group.startup {
                    faces::STATS_TABLE_COMMAND
                } else {
                    elapsed.map_or(face, faces::stats_table_duration)
                };
                units.push((
                    text.len() - value.len(),
                    text.len() - unit.len(),
                    text.len(),
                    number_face,
                    duration_unit_face(unit),
                ));
            }
        }
        // Typed disjoint byte spans retain bright values and grey suffixes.
        let mut spans = Vec::new();
        let mut at = 0;
        for (number_start, unit_start, end, number_face, unit_face) in units {
            if at < number_start {
                spans.push(SourceFace {
                    start: at,
                    end: number_start,
                    face,
                    background: None,
                });
            }
            spans.push(SourceFace {
                start: number_start,
                end: unit_start,
                face: number_face,
                background: None,
            });
            spans.push(SourceFace {
                start: unit_start,
                end,
                face: unit_face,
                background: None,
            });
            at = end;
        }
        if at < text.len() {
            spans.push(SourceFace {
                start: at,
                end: text.len(),
                face,
                background: None,
            });
        }
        rows.push(StyledLine {
            actions: Vec::new(),
            text,
            faces: spans,
        });
    }
    rows
}

type MarkerRow = (Vec<char>, Vec<(usize, usize, FaceId)>);

fn chart_line(text: String, default: FaceId, overrides: &[(usize, usize, FaceId)]) -> StyledLine {
    let mut colors = vec![default; text.chars().count()];
    for (start, end, face) in overrides {
        let end = (*end).min(colors.len());
        let start = (*start).min(end);
        colors[start..end].fill(*face);
    }
    let mut spans: Vec<SourceFace> = Vec::new();
    for ((offset, c), face) in text.char_indices().zip(colors) {
        if let Some(previous) = spans.last_mut().filter(|span| span.face == face) {
            previous.end = offset + c.len_utf8();
        } else {
            spans.push(SourceFace {
                start: offset,
                end: offset + c.len_utf8(),
                face,
                background: None,
            });
        }
    }
    StyledLine {
        actions: Vec::new(),
        text,
        faces: spans,
    }
}

/// ASG's distribution layout: logarithmic count bars over logarithmic latency,
/// hanging frame wick, baseline percentile crosses and dropdown labels.
fn distribution_lines(
    group: &Distribution,
    columns: usize,
    minimum: u64,
    maximum: u64,
    mut actions: Option<&mut super::interaction_chart_selection::Builder>,
) -> Vec<StyledLine> {
    let columns = columns.max(1);
    let low = (minimum.max(1) as f64).log10();
    let range = ((maximum.max(minimum.saturating_add(1)) as f64).log10() - low).max(f64::EPSILON);
    let column = |us: u64| {
        (((us.max(1) as f64).log10() - low) / range * (columns - 1) as f64)
            .round()
            .clamp(0.0, (columns - 1) as f64) as usize
    };
    let mut action_ids = vec![None; columns];
    if let Some(builder) = actions.as_mut() {
        for (x, id) in action_ids.iter_mut().enumerate() {
            let members: Vec<_> = group
                .members
                .iter()
                .copied()
                .filter(|index| builder.sample_us(*index).is_some_and(|us| column(us) == x))
                .collect();
            *id = builder.styled_group(
                format!("{} · histogram bin {}", group.name, x + 1),
                members,
                crate::document::actions::SelectionAppearance::Foreground,
            );
        }
    }
    let mut buckets = vec![0u64; columns];
    for value in &group.values {
        buckets[column(*value)] += 1;
    }
    let decades = ((buckets.iter().copied().max().unwrap_or(0) as f64 + 1.0)
        .log10()
        .ceil() as usize)
        .max(2);
    let blocks = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut grid = vec![vec![' '; columns]; decades];
    for (x, count) in buckets.iter().enumerate() {
        let height = (*count as f64 + 1.0).log10();
        let full = height.floor() as usize;
        for y in 0..full.min(decades) {
            grid[decades - 1 - y][x] = '█';
        }
        if full < decades {
            grid[decades - 1 - full][x] = blocks[((height.fract() * 8.0).round() as usize).min(8)];
        }
    }
    let frames: Vec<_> = FRAME_REFERENCES
        .iter()
        .filter(|reference| reference.us <= maximum)
        .map(|reference| (column(reference.us), reference.label, reference.face))
        .collect();
    for (x, _, _) in &frames {
        for row in &mut grid {
            if row[*x] == ' ' {
                row[*x] = '┊';
            }
        }
    }
    let labels: Vec<_> = (1..=decades)
        .rev()
        .map(|power| {
            let count = 10u64.pow(power as u32);
            if count >= 1000 {
                format!("{}k", count / 1000)
            } else {
                count.to_string()
            }
        })
        .collect();
    let label_width = labels.iter().map(String::len).max().unwrap_or(1);
    let prefix = label_width + 2;
    let face = faces::STATS_DISTRIBUTION;
    let mut output = Vec::new();
    let summary = format!(
        "cnt:{} min:{} p50:{} p75:{} p95:{} p99:{} max:{}",
        group.values.len(),
        compact_us(group.values[0]),
        compact_us(quantile(&group.values, 50, 100).unwrap()),
        compact_us(quantile(&group.values, 75, 100).unwrap()),
        compact_us(quantile(&group.values, 95, 100).unwrap()),
        compact_us(quantile(&group.values, 99, 100).unwrap()),
        compact_us(*group.values.last().unwrap())
    );
    // Split only the small summary when necessary; never wrap the chart grid.
    let budget = columns + prefix;
    let mut line = String::new();
    for token in summary.split_whitespace() {
        if !line.is_empty() && line.chars().count() + token.chars().count() + 1 > budget {
            output.push(chart_line(
                std::mem::take(&mut line),
                faces::STATS_SUMMARY,
                &[],
            ));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(token);
    }
    if !line.is_empty() {
        output.push(chart_line(line, faces::STATS_SUMMARY, &[]));
    }
    let mut top_rows: Vec<MarkerRow> = Vec::new();
    for (x, label, face) in &frames {
        let length = label.len().min(columns);
        let start = (*x).min(columns - length);
        let target = top_rows
            .iter()
            .position(|(row, _)| {
                row[start.saturating_sub(1)..(start + length + 1).min(columns)]
                    .iter()
                    .all(|c| *c == ' ')
            })
            .unwrap_or_else(|| {
                top_rows.push((vec![' '; columns], Vec::new()));
                top_rows.len() - 1
            });
        for (i, c) in label.chars().take(length).enumerate() {
            top_rows[target].0[start + i] = c;
        }
        top_rows[target]
            .1
            .push((prefix + start, prefix + start + length, *face));
    }
    for (row, overrides) in top_rows {
        output.push(chart_line(
            format!(
                "{}{}",
                " ".repeat(prefix),
                row.iter().collect::<String>().trim_end()
            ),
            faces::STATS_AXIS,
            &overrides,
        ));
    }
    for (label, row) in labels.iter().zip(grid) {
        let mut overrides = Vec::new();
        for (x, c) in row.iter().enumerate() {
            let ink = if *c == '┊' {
                frames
                    .iter()
                    .find(|(col, _, _)| *col == x)
                    .map_or(faces::STATS_GUIDE, |(_, _, face)| *face)
            } else {
                face
            };
            if *c != ' ' {
                overrides.push((prefix + x, prefix + x + 1, ink));
            }
        }
        let mut line = chart_line(
            format!("{label:>label_width$} │{}", row.iter().collect::<String>()),
            faces::STATS_AXIS,
            &overrides,
        );
        let start = line.text.find('│').unwrap() + '│'.len_utf8();
        for (x, (offset, c)) in line.text[start..].char_indices().enumerate() {
            if c != ' ' && c != '┊' {
                if let Some(id) = action_ids[x] {
                    line.actions.push(crate::document::actions::SourceAction {
                        hover: false,
                        start: start + offset,
                        end: start + offset + c.len_utf8(),
                        id,
                    });
                }
            }
        }
        output.push(line);
    }
    let mut baseline = vec!['─'; columns];
    let mut ticks = vec![' '; columns];
    let mut occupied = vec![false; columns];
    let mut decade = 1u64;
    // The floor is labelled too, so the axis says where it starts.
    let mut floor = Some(minimum).filter(|floor| *floor >= 10 && *floor <= maximum);
    while decade <= maximum {
        for value in floor
            .take()
            .into_iter()
            .chain([decade, decade.saturating_mul(5)])
        {
            if value < minimum || value > maximum || value < 10 {
                continue;
            }
            let x = column(value);
            let label = if value < 1000 {
                format!("{value}µs")
            } else if value < 1_000_000 {
                format!("{}ms", value / 1000)
            } else {
                format!("{}s", value / 1_000_000)
            };
            let length = label.chars().count();
            baseline[x] = '┬';
            if x + length <= columns && !occupied[x..x + length].iter().any(|v| *v) {
                for (i, c) in label.chars().enumerate() {
                    ticks[x + i] = c;
                    occupied[x + i] = true;
                }
                if x + length < columns {
                    occupied[x + length] = true;
                }
            }
        }
        let Some(next) = decade.checked_mul(10) else {
            break;
        };
        decade = next;
    }
    let mut markers: Vec<(usize, &str, FaceId)> = Vec::new();
    for (numerator, label, face) in [
        (50, "p50", faces::STATS_P50_MARKER),
        (75, "p75", faces::STATS_P75_MARKER),
        (95, "p95", faces::STATS_P95_MARKER),
    ] {
        let x = column(quantile(&group.values, numerator, 100).unwrap());
        // ASG retains the first marker at each column; numerical summaries
        // keep every percentile even when their dropdowns coincide.
        if !markers.iter().any(|(column, _, _)| *column == x) {
            markers.push((x, label, face));
        }
    }
    let mut baseline_faces = Vec::new();
    let mut tick_faces = Vec::new();
    for (x, _, face) in &markers {
        baseline[*x] = '┼';
        baseline_faces.push((prefix + *x, prefix + *x + 1, *face));
        if ticks[*x] == ' ' {
            ticks[*x] = '┊';
            tick_faces.push((prefix + *x, prefix + *x + 1, *face));
        }
    }
    output.push(chart_line(
        format!(
            "{}└{}",
            " ".repeat(label_width + 1),
            baseline.iter().collect::<String>()
        ),
        faces::STATS_AXIS,
        &baseline_faces,
    ));
    output.push(chart_line(
        format!(
            "{}{}",
            " ".repeat(prefix),
            ticks.iter().collect::<String>().trim_end()
        ),
        faces::STATS_AXIS,
        &tick_faces,
    ));
    let mut marker_rows: Vec<MarkerRow> = Vec::new();
    for (x, label, face) in markers {
        let length = label.len().min(columns);
        let start = x.min(columns - length);
        let target = marker_rows
            .iter()
            .position(|(row, _)| {
                row[start.saturating_sub(1)..(start + length + 1).min(columns)]
                    .iter()
                    .all(|c| *c == ' ')
            })
            .unwrap_or_else(|| {
                marker_rows.push((vec![' '; columns], Vec::new()));
                marker_rows.len() - 1
            });
        for (i, c) in label.chars().take(length).enumerate() {
            marker_rows[target].0[start + i] = c;
        }
        marker_rows[target]
            .1
            .push((prefix + start, prefix + start + length, face));
    }
    for (row, overrides) in marker_rows {
        output.push(chart_line(
            format!(
                "{}{}",
                " ".repeat(prefix),
                row.iter().collect::<String>().trim_end()
            ),
            faces::STATS_AXIS,
            &overrides,
        ));
    }
    output
}

const TIMELINE_ROWS: usize = 16;
const TIMELINE_FLOOR_US: u64 = 10;
/// Where the latency distribution axes start. Faster results stay counted
/// in the first column.
const DISTRIBUTION_FLOOR_US: u64 = 10;
const TIMELINE_CEILING_US: u64 = 50_000;
const TIMELINE_FRAME_US: u64 = 16_667;

/// One source for frame durations, labels and faces in both chart builders.
/// The 30fps guide remains histogram-only; timeline guides also enter its legend.
struct FrameReference {
    us: u64,
    label: &'static str,
    face: FaceId,
    timeline: bool,
}
const FRAME_REFERENCES: &[FrameReference] = &[
    FrameReference {
        us: 8_333,
        label: "120fps",
        face: faces::STATS_120FPS,
        timeline: true,
    },
    FrameReference {
        us: TIMELINE_FRAME_US,
        label: "60fps",
        face: faces::STATS_GUIDE,
        timeline: true,
    },
    FrameReference {
        us: 33_333,
        label: "30fps",
        face: faces::STATS_30FPS,
        timeline: false,
    },
];
/// Columns right of the idle memory strip for its scale labels.
const IDLE_SCALE_WIDTH: usize = 6;
/// Scan-line glyphs from the bottom to the top quarter of a cell, so the
/// idle memory strip has four levels per row.
const MEMORY_GLYPHS: [char; 4] = ['⎽', '⎼', '⎻', '⎺'];
/// Rows of the platform-memory plot under the latency timeline.
const MEMORY_ROWS: usize = 4;
/// Braille dot bits by dot column within a cell and dot row within it.
const BRAILLE_BITS: [[u8; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimelineBand {
    None,
    P95,
    P75,
    P50,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TimelineCell {
    pub(super) dots: u8,
    pub(super) count: u32,
    pub(super) origins: [u32; Kind::ALL.len()],
    pub(super) band: TimelineBand,
    pub(super) reference: bool,
}

/// Cold, renderer-independent geometry. Cell coordinates exclude axis labels.
/// Counts and bands remain typed so generated-content styling can color them.
pub(super) struct TimelinePlot {
    pub(super) columns: usize,
    pub(super) cells: Vec<TimelineCell>,
    /// Retained indices of the presented events drawn on the axis, in
    /// record order, and the record ordinals of the first and last of them.
    drawn: Vec<usize>,
    first: u64,
    last: u64,
    members: Vec<usize>,
    member_ranges: Vec<std::ops::Range<usize>>,
    /// Where each column's drawn events start in `drawn`; one more entry
    /// than columns. Ranks map to columns monotonically, so column `c`
    /// holds `drawn[column_starts[c]..column_starts[c + 1]]`: the members
    /// of every timeline cell in that column, and of the memory plot below.
    column_starts: Vec<usize>,
    /// Braille dots of the platform-memory plot, `MEMORY_ROWS` rows of
    /// `columns` cells. Each drawn event with a sample has one dot at its
    /// timeline dot column, so both plots share one x mapping.
    memory_dots: Vec<u8>,
    /// Lowest and highest plotted platform memory: the memory plot's scale.
    memory_range: Option<(u32, u32)>,
}

fn timeline_row(us: u64) -> usize {
    let floor = (TIMELINE_FLOOR_US as f64).log10();
    let range = (TIMELINE_CEILING_US as f64).log10() - floor;
    let fraction =
        ((us.clamp(TIMELINE_FLOOR_US, TIMELINE_CEILING_US) as f64).log10() - floor) / range;
    let dot = ((fraction * (TIMELINE_ROWS * 4) as f64) as usize).min(TIMELINE_ROWS * 4 - 1);
    TIMELINE_ROWS * 4 - 1 - dot
}

impl TimelinePlot {
    /// Only presented samples are drawn, so only they take x positions: the
    /// axis is the sequence of drawn events, never record ordinals, and
    /// coalesced, cancelled, unchanged or failed records leave no blank
    /// columns. Fewer drawn events than columns get one column each and a
    /// narrower plot; more spread over every column, so each column holds at
    /// least one drawn event.
    fn new(samples: &VecDeque<Sample>, version: u64, columns: usize) -> Self {
        let drawn: Vec<usize> = samples
            .iter()
            .enumerate()
            .filter(|(_, sample)| sample.outcome == Outcome::Presented)
            .map(|(index, _)| index)
            .collect();
        let spread = drawn.len() > columns.max(1);
        let columns = if spread { columns } else { drawn.len().max(1) };
        let dot_x = |rank: usize| {
            if spread {
                rank * (columns * 2 - 1) / (drawn.len() - 1)
            } else {
                rank * 2
            }
        };
        let mut cells = vec![
            TimelineCell {
                dots: 0,
                count: 0,
                origins: [0; Kind::ALL.len()],
                band: TimelineBand::None,
                reference: false
            };
            TIMELINE_ROWS * columns
        ];
        for reference in FRAME_REFERENCES
            .iter()
            .filter(|reference| reference.timeline)
        {
            let row = timeline_row(reference.us) / 4;
            for cell in &mut cells[row * columns..(row + 1) * columns] {
                cell.reference = true;
            }
        }
        let mut column_samples = vec![Vec::new(); columns];
        let mut column_starts = vec![0; columns + 1];
        for (rank, sample) in drawn.iter().map(|index| &samples[*index]).enumerate() {
            let x = dot_x(rank);
            column_starts[x / 2 + 1] = rank + 1;
            let y = timeline_row(sample.elapsed_us);
            let cell = &mut cells[(y / 4) * columns + x / 2];
            cell.dots |= BRAILLE_BITS[x % 2][y % 4];
            cell.count = cell.count.saturating_add(1);
            let origin = &mut cell.origins[sample.kind as usize];
            *origin = origin.saturating_add(1);
            if sample.kind.in_all_interactions() {
                column_samples[x / 2].push(sample.elapsed_us);
            }
        }
        // Every column holds a drawn event, so each start follows the last.
        for column in 1..=columns {
            column_starts[column] = column_starts[column].max(column_starts[column - 1]);
        }
        let memory_range = drawn
            .iter()
            .filter(|index| samples[**index].memory_fresh)
            .map(|index| samples[*index].memory_kib)
            .filter(|kib| *kib != 0)
            .fold(None, |range: Option<(u32, u32)>, kib| {
                Some(range.map_or((kib, kib), |(low, high)| (low.min(kib), high.max(kib))))
            });
        let mut memory_dots = vec![
            0u8;
            if memory_range.is_some() {
                MEMORY_ROWS * columns
            } else {
                0
            }
        ];
        if let Some((low, high)) = memory_range {
            let levels = MEMORY_ROWS * 4 - 1;
            for (rank, sample) in drawn.iter().map(|index| &samples[*index]).enumerate() {
                if sample.memory_kib == 0 || !sample.memory_fresh {
                    continue;
                }
                let level = if high == low {
                    MEMORY_ROWS * 2
                } else {
                    (u64::from(sample.memory_kib - low) * levels as u64 / u64::from(high - low))
                        as usize
                };
                let x = dot_x(rank);
                let y = levels - level;
                memory_dots[(y / 4) * columns + x / 2] |= BRAILLE_BITS[x % 2][y % 4];
            }
        }
        let mut member_ranges = Vec::with_capacity(cells.len());
        let mut offset = 0;
        for cell in &cells {
            member_ranges.push(offset..offset + cell.count as usize);
            offset += cell.count as usize;
        }
        let mut members = vec![0; offset];
        let mut cursors: Vec<_> = member_ranges.iter().map(|range| range.start).collect();
        for (rank, index) in drawn.iter().copied().enumerate() {
            let cell = timeline_row(samples[index].elapsed_us) / 4 * columns + dot_x(rank) / 2;
            members[cursors[cell]] = index;
            cursors[cell] += 1;
        }
        let first_ordinal = version.saturating_sub(samples.len() as u64) + 1;
        let ordinal = |index: usize| first_ordinal + index as u64;
        let half_window = (columns / 12).max(2);
        let mut window = Vec::new();
        for column in 0..columns {
            window.clear();
            for values in &column_samples
                [column.saturating_sub(half_window)..(column + half_window + 1).min(columns)]
            {
                window.extend_from_slice(values);
            }
            if window.is_empty() {
                continue;
            }
            window.sort_unstable();
            let p50 = timeline_row(quantile(&window, 50, 100).unwrap()) / 4;
            let p75 = timeline_row(quantile(&window, 75, 100).unwrap()) / 4;
            let p95 = timeline_row(quantile(&window, 95, 100).unwrap()) / 4;
            for row in 0..TIMELINE_ROWS {
                cells[row * columns + column].band = if row >= p50 {
                    TimelineBand::P50
                } else if row >= p75 {
                    TimelineBand::P75
                } else if row >= p95 {
                    TimelineBand::P95
                } else {
                    TimelineBand::None
                };
            }
        }
        Self {
            columns,
            cells,
            members,
            member_ranges,
            column_starts,
            memory_dots,
            memory_range,
            first: drawn.first().map_or(0, |index| ordinal(*index)),
            last: drawn.last().map_or(0, |index| ordinal(*index)),
            drawn,
        }
    }

    /// Retained indices of the drawn events in one column: the members of
    /// every timeline cell in it and of the memory plot cells below it.
    fn column_members(&self, column: usize) -> &[usize] {
        &self.drawn[self.column_starts[column]..self.column_starts[column + 1]]
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut labels = vec![String::new(); TIMELINE_ROWS];
        let mut scale_ticks = [false; TIMELINE_ROWS];
        for (us, label) in [
            (TIMELINE_FLOOR_US, "10 µs"),
            (100, "100 µs"),
            (1000, "1 ms"),
            (10_000, "10 ms"),
            (50_000, "50 ms"),
        ] {
            let row = timeline_row(us) / 4;
            labels[row] = label.into();
            scale_ticks[row] = true;
        }

        // Frame labels take precedence when a logarithmic axis tick shares a row.
        for reference in FRAME_REFERENCES
            .iter()
            .filter(|reference| reference.timeline)
        {
            let row = timeline_row(reference.us) / 4;
            labels[row] = reference.label.into();
            scale_ticks[row] = false;
        }
        let mut lines = Vec::with_capacity(TIMELINE_ROWS + MEMORY_ROWS + 3);
        for (row, cells) in self.cells.chunks(self.columns).enumerate() {
            let glyphs: String = cells
                .iter()
                .map(|cell| {
                    if cell.count != 0 {
                        char::from_u32(0x2800 + u32::from(cell.dots)).unwrap()
                    } else if cell.reference {
                        '┄'
                    } else {
                        ' '
                    }
                })
                .collect();
            let axis = if scale_ticks[row] { '┤' } else { '│' };
            lines.push(format!("{:>6} {axis}{glyphs}", labels[row]));
        }
        // The memory plot shares the timeline's gutter and columns, so its
        // scale labels sit left of the axis and never shift the x origin.
        if let Some((low, high)) = self.memory_range {
            lines.push(format!("       ├{}", "─".repeat(self.columns)));
            for (row, dots) in self.memory_dots.chunks(self.columns).enumerate() {
                let label = if row == 0 {
                    compact_kib(high)
                } else if row == MEMORY_ROWS - 1 {
                    compact_kib(low)
                } else {
                    String::new()
                };
                let glyphs: String = dots
                    .iter()
                    .map(|dots| char::from_u32(0x2800 + u32::from(*dots)).unwrap())
                    .map(|glyph| if glyph == '⠀' { ' ' } else { glyph })
                    .collect();
                lines.push(format!("{label:>6} │{glyphs}"));
            }
        }
        lines.push(format!("       └{}", "─".repeat(self.columns)));
        lines.push(format!(
            "{} presented · #{} → #{}",
            self.drawn.len(),
            self.first,
            self.last
        ));
        lines
    }
}

impl TimelineCell {
    fn face(&self) -> FaceId {
        let maximum = self.origins.iter().copied().max().unwrap_or(0);
        let mut leaders = Kind::ALL
            .into_iter()
            .filter(|kind| self.origins[*kind as usize] == maximum);
        match (leaders.next(), leaders.next()) {
            (Some(kind), None) => kind.face(),
            _ => faces::STATS_MIXED,
        }
    }
}

impl TimelinePlot {
    #[cfg(test)]
    fn styled_lines(&self) -> Vec<StyledLine> {
        self.styled_lines_with_actions(None)
    }
    fn styled_lines_with_actions(
        &self,
        mut builder: Option<&mut super::interaction_chart_selection::Builder>,
    ) -> Vec<StyledLine> {
        self.lines()
            .into_iter()
            .enumerate()
            .map(|(row, text)| {
                let mut spans = Vec::new();
                let mut actions = Vec::new();
                let memory_row = row
                    .checked_sub(TIMELINE_ROWS + 1)
                    .filter(|row| self.memory_range.is_some() && *row < MEMORY_ROWS);
                if let Some(memory_row) = memory_row {
                    let prefix = text.find('│').unwrap();
                    if prefix > 0 {
                        spans.push(SourceFace {
                            start: 0,
                            end: prefix,
                            face: faces::STATS_MEMORY,
                            background: None,
                        });
                    }
                    let prefix = prefix + '│'.len_utf8();
                    for (column, (offset, character)) in text[prefix..].char_indices().enumerate() {
                        if self.memory_dots[memory_row * self.columns + column] == 0 {
                            continue;
                        }
                        let (start, end) =
                            (prefix + offset, prefix + offset + character.len_utf8());
                        spans.push(SourceFace {
                            start,
                            end,
                            face: faces::STATS_MEMORY,
                            background: None,
                        });
                        if let Some(builder) = builder.as_mut() {
                            if let Some(id) = builder.group(
                                "Timeline column contributors".into(),
                                self.column_members(column).iter().copied(),
                            ) {
                                actions.push(crate::document::actions::SourceAction {
                                    hover: false,
                                    start,
                                    end,
                                    id,
                                });
                            }
                        }
                    }
                }
                if row < TIMELINE_ROWS {
                    let (axis, glyph) = timeline_axis(&text).expect("timeline row has an axis");
                    let prefix = axis + glyph.len_utf8();
                    let reference = FRAME_REFERENCES.iter().find(|reference| {
                        reference.timeline && timeline_row(reference.us) / 4 == row
                    });
                    if let Some(reference) = reference {
                        spans.push(SourceFace {
                            start: 0,
                            end: prefix,
                            face: reference.face,
                            background: None,
                        });
                    }
                    for (column, (offset, character)) in text[prefix..].char_indices().enumerate() {
                        let cell_index = row * self.columns + column;
                        let cell = &self.cells[cell_index];
                        if cell.count != 0 {
                            if let Some(builder) = builder.as_mut() {
                                if let Some(id) = builder.group(
                                    "Timeline contributors".into(),
                                    self.members[self.member_ranges[cell_index].clone()]
                                        .iter()
                                        .copied(),
                                ) {
                                    actions.push(crate::document::actions::SourceAction {
                                        hover: false,
                                        start: prefix + offset,
                                        end: prefix + offset + character.len_utf8(),
                                        id,
                                    });
                                }
                            }
                        }
                        let face = if cell.count != 0 {
                            Some(cell.face())
                        } else if character == '┄' {
                            reference.map(|reference| reference.face)
                        } else if cell.band != TimelineBand::None {
                            Some(faces::STATS_GUIDE)
                        } else {
                            None
                        };
                        if let Some(face) = face {
                            spans.push(SourceFace {
                                start: prefix + offset,
                                end: prefix + offset + character.len_utf8(),
                                face,
                                background: band_face(cell.band),
                            });
                        }
                    }
                }
                StyledLine {
                    actions,
                    text,
                    faces: spans,
                }
            })
            .collect()
    }
}

fn timeline_axis(text: &str) -> Option<(usize, char)> {
    text.char_indices()
        .find(|(_, character)| matches!(*character, '│' | '┤'))
}

/// The one applicable idle-sampling button, as a prepared action that runs
/// its named command.
fn memory_button(
    sampling: bool,
    actions: &mut super::interaction_chart_selection::Builder,
) -> StyledLine {
    // A styled literal row does not wrap, so the button stands alone.
    let (label, command) = if sampling {
        ("[Stop memory sampling]", STOP_MEMORY_SAMPLING)
    } else {
        ("[Start memory sampling]", START_MEMORY_SAMPLING)
    };
    let id = actions.button(label.to_owned(), command);
    let text = label.to_owned();
    let start = 0;
    StyledLine {
        faces: vec![SourceFace {
            start,
            end: text.len(),
            face: faces::LINK,
            background: None,
        }],
        actions: vec![crate::document::actions::SourceAction {
            hover: true,
            start,
            end: text.len(),
            id,
        }],
        text,
    }
}

const IDLE_STRIP_ROWS: usize = 4;

/// Idle platform memory on a wall-time axis, below the ordinal timeline.
/// Each column shows its latest sample with the timeline's scan-line glyphs.
fn idle_memory_strip(samples: &VecDeque<IdleMemory>, columns: usize) -> Vec<StyledLine> {
    let first = samples.front().map_or(0, |sample| sample.at_ms);
    let last = samples.back().map_or(0, |sample| sample.at_ms);
    let span = u64::from(last.saturating_sub(first));
    let mut memory = vec![0u32; columns];
    for sample in samples {
        let column = (u64::from(sample.at_ms - first) * (columns as u64 - 1))
            .checked_div(span)
            .unwrap_or(0) as usize;
        memory[column] = sample.memory_kib;
    }
    let low = samples
        .iter()
        .map(|sample| sample.memory_kib)
        .min()
        .unwrap_or(0);
    let high = samples
        .iter()
        .map(|sample| sample.memory_kib)
        .max()
        .unwrap_or(0);
    let levels = IDLE_STRIP_ROWS * 4 - 1;
    let mut lines = vec![StyledLine {
        actions: Vec::new(),
        text: super::interaction_collector::MEMORY_IDLE_LABEL.to_owned(),
        faces: Vec::new(),
    }];
    for row in 0..IDLE_STRIP_ROWS {
        let label = match row {
            0 => super::interaction_collector::MEMORY_AXIS,
            _ => "",
        };
        let mut text = format!("{label:>6} │");
        let plot_start = text.len();
        for kib in &memory {
            let glyph = if *kib == 0 {
                ' '
            } else {
                let level = if high == low {
                    IDLE_STRIP_ROWS * 2
                } else {
                    (u64::from(kib - low) * levels as u64 / u64::from(high - low)) as usize
                };
                if IDLE_STRIP_ROWS - 1 - level / 4 == row {
                    MEMORY_GLYPHS[level % 4]
                } else {
                    ' '
                }
            };
            text.push(glyph);
        }
        let plot_end = text.len();
        if row == 0 {
            text.push_str(&format!(" {}", compact_kib(high)));
        } else if row == IDLE_STRIP_ROWS - 1 {
            text.push_str(&format!(" {}", compact_kib(low)));
        }
        let mut faces = vec![SourceFace {
            start: plot_start,
            end: plot_end,
            face: faces::STATS_MEMORY,
            background: None,
        }];
        if text.len() > plot_end {
            faces.push(SourceFace {
                start: plot_end,
                end: text.len(),
                face: faces::STATS_MEMORY,
                background: None,
            });
        }
        lines.push(StyledLine {
            actions: Vec::new(),
            text,
            faces,
        });
    }
    lines.push(StyledLine {
        actions: Vec::new(),
        text: format!("       └{}", "─".repeat(columns)),
        faces: Vec::new(),
    });
    lines.push(StyledLine {
        actions: Vec::new(),
        text: format!(
            "{} idle samples over {}",
            samples.len(),
            format_span_ms(u64::from(last - first))
        ),
        faces: Vec::new(),
    });
    lines
}

fn format_span_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{}.{} s", seconds, (ms % 1000) / 100)
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

fn band_face(band: TimelineBand) -> Option<FaceId> {
    match band {
        TimelineBand::None => None,
        TimelineBand::P50 => Some(faces::STATS_P50),
        TimelineBand::P75 => Some(faces::STATS_P75),
        TimelineBand::P95 => Some(faces::STATS_P95),
    }
}

fn origin_legend(samples: &VecDeque<Sample>, plot: &TimelinePlot) -> Vec<StyledLine> {
    let mut entries: Vec<_> = Kind::ALL
        .into_iter()
        .filter(|kind| {
            samples
                .iter()
                .any(|sample| sample.outcome == Outcome::Presented && sample.kind == *kind)
        })
        .map(|kind| (kind.name(), kind.face()))
        .collect();
    if plot
        .cells
        .iter()
        .any(|cell| cell.count != 0 && cell.face() == faces::STATS_MIXED)
    {
        entries.push(("Mixed", faces::STATS_MIXED));
    }
    if plot.memory_range.is_some() {
        entries.push((
            super::interaction_collector::MEMORY_LABEL,
            faces::STATS_MEMORY,
        ));
    }
    let mut lines = Vec::new();
    for group in entries.chunks(3) {
        let mut text = String::new();
        let mut spans = Vec::new();
        for (name, face) in group {
            if !text.is_empty() {
                text.push_str("  ");
            }
            let start = text.len();
            text.push_str("● ");
            text.push_str(name);
            spans.push(SourceFace {
                start,
                end: text.len(),
                face: *face,
                background: None,
            });
        }
        lines.push(StyledLine {
            actions: Vec::new(),
            text,
            faces: spans,
        });
    }
    let mut text = String::new();
    let mut spans = Vec::new();
    for (label, band) in [
        (" p50 ", TimelineBand::P50),
        (" p75 ", TimelineBand::P75),
        (" p95 ", TimelineBand::P95),
    ] {
        if !text.is_empty() {
            text.push_str("  ");
        }
        let start = text.len();
        text.push_str(label);
        spans.push(SourceFace {
            start,
            end: text.len(),
            face: faces::STATS_GUIDE,
            background: band_face(band),
        });
    }
    lines.push(StyledLine {
        actions: Vec::new(),
        text,
        faces: spans,
    });
    let mut text = String::new();
    let mut spans = Vec::new();
    for reference in FRAME_REFERENCES
        .iter()
        .filter(|reference| reference.timeline)
    {
        if !text.is_empty() {
            text.push_str("  ");
        }
        let start = text.len();
        text.push_str("┄ ");
        text.push_str(reference.label);
        spans.push(SourceFace {
            start,
            end: text.len(),
            face: reference.face,
            background: None,
        });
    }
    lines.push(StyledLine {
        actions: Vec::new(),
        text,
        faces: spans,
    });
    lines
}

#[cfg(test)]
fn timeline(samples: &VecDeque<Sample>, version: u64, columns: usize) -> Vec<String> {
    if !samples
        .iter()
        .any(|sample| sample.outcome == Outcome::Presented)
    {
        return vec!["No recent presented interactions.".to_owned()];
    }
    TimelinePlot::new(samples, version, columns).lines()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis_column(text: &str) -> usize {
        timeline_axis(text).expect("chart row has an axis").0
    }

    fn axis_display_column(text: &str) -> usize {
        unicode_width::UnicodeWidthStr::width(&text[..axis_column(text)])
    }

    #[test]
    fn configured_recent_rings_wrap_without_allocations_and_keep_lifetime_buckets() {
        for capacity in [64, 97] {
            let mut stats = Statistics::with_capacity(capacity);
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for index in 0..capacity * 3 {
                    stats.record(
                        Kind::Key,
                        Outcome::Presented,
                        Duration::from_micros(index as u64),
                    );
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(stats.recent.len(), capacity);
            assert_eq!(stats.presented.iter().sum::<u64>(), (capacity * 3) as u64);
            assert_eq!(
                stats.count(Kind::Key, Outcome::Presented),
                (capacity * 3) as u64
            );
            assert_eq!(
                stats.recent.front().unwrap().elapsed_us,
                (capacity * 2) as u64
            );
            let output: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
            assert_eq!(output["recent_capacity"], capacity);
        }
    }

    #[test]
    fn asynchronous_previews_have_only_their_own_distribution() {
        let preview = Kind::ALL
            .into_iter()
            .find(|kind| kind.name() == "Asynchronous previews")
            .expect("asynchronous previews need their own typed category");
        let mut stats = Statistics::default();
        stats.record_event_with_feedback(
            Some(crate::event_trace::EventId(1)),
            Kind::Key,
            Outcome::Presented,
            Duration::from_micros(100),
            None,
        );
        stats.record_event_with_feedback(
            Some(crate::event_trace::EventId(2)),
            preview,
            Outcome::Presented,
            Duration::from_millis(120),
            None,
        );
        stats.record(preview, Outcome::Cancelled, Duration::from_millis(150));
        stats.record(preview, Outcome::Failed, Duration::from_millis(200));
        let commands = HashMap::from([
            (crate::event_trace::EventId(1), "core/menu-next".to_owned()),
            (crate::event_trace::EventId(2), "core/menu-next".to_owned()),
        ]);
        let groups = distribution_groups(&stats.recent, &commands);
        assert_eq!(groups[0].values, [100]);
        let own = groups
            .iter()
            .find(|group| group.kind == Some(preview))
            .unwrap();
        assert_eq!(own.values, [120_000]);
        assert_eq!(own.members, [1]);
        let command = groups
            .iter()
            .find(|group| group.name == "core/menu-next")
            .unwrap();
        assert_eq!(command.values, [100]);
        assert_eq!(command.members, [0]);
        let plot = TimelinePlot::new(&stats.recent, stats.version, 24);
        let mut changed = stats.recent.clone();
        changed[1].elapsed_us = 40;
        let other = TimelinePlot::new(&changed, stats.version, 24);
        assert!(plot
            .cells
            .iter()
            .zip(&other.cells)
            .all(|(a, b)| a.band == b.band));
        let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(dump["recent_samples"][1]["kind"], "async_preview");
    }

    #[test]
    fn startup_is_grey_and_separate_from_interaction_percentiles_but_selectable() {
        for startup_us in [45, 12_000, 50_000] {
            let sample = |kind, elapsed_us| Sample {
                context: EventContext::default(),
                event_id: None,
                kind,
                elapsed_us,
                first_response_us: None,
                outcome: Outcome::Presented,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            };
            let samples = VecDeque::from([
                sample(Kind::Startup, startup_us),
                sample(Kind::Key, 100),
                sample(Kind::Mouse, 200),
            ]);
            let groups = distribution_groups(&samples, &HashMap::new());
            assert_eq!(groups[0].values, [100, 200]);
            assert_eq!(groups[0].members, [1, 2]);
            let startups: Vec<_> = groups.iter().filter(|group| group.startup).collect();
            assert_eq!(
                startups.len(),
                2,
                "origin and command-category startup rows"
            );
            for group in startups {
                assert_eq!(group.values, [startup_us]);
                assert_eq!(group.members, [0]);
            }
            for row in summary_rows(&groups, 120)
                .iter()
                .filter(|row| row.text.contains("Startup"))
            {
                let number_faces: Vec<_> = row
                    .faces
                    .iter()
                    .filter(|span| {
                        row.text[span.start..span.end]
                            .chars()
                            .any(|c| c.is_ascii_digit())
                    })
                    .collect();
                assert!(!number_faces.is_empty());
                assert!(number_faces
                    .iter()
                    .all(|span| span.face == faces::STATS_TABLE_COMMAND
                        || span.face == faces::STATS_TABLE_EVENT));
            }
            let plot = TimelinePlot::new(&samples, 3, 24);
            let cell = plot
                .member_ranges
                .iter()
                .position(|range| plot.members[range.clone()].contains(&0))
                .unwrap();
            assert_eq!(plot.cells[cell].count, 1);
            assert_eq!(plot.cells[cell].face(), faces::STATS_TABLE_COMMAND);
            // Undrawn records take no column, so compare against a startup at
            // another latency rather than removing it.
            let mut other_startup = samples.clone();
            other_startup[0].elapsed_us = if startup_us == 50_000 { 45 } else { 50_000 };
            let bands = TimelinePlot::new(&other_startup, 3, 24);
            assert!(
                plot.cells
                    .iter()
                    .zip(&bands.cells)
                    .all(|(left, right)| left.band == right.band),
                "startup must not influence rolling interaction percentiles"
            );
            let charts = chart_groups(&groups);
            assert_eq!(charts[0].members, [1, 2]);
            assert_eq!(charts.iter().filter(|group| group.startup).count(), 2);
        }
    }

    #[test]
    fn startup_only_and_slow_startup_snapshots_keep_independent_histogram_ranges() {
        for width in [54, 100] {
            for with_key in [false, true] {
                let mut stats = Statistics::default();
                stats.record(
                    Kind::Startup,
                    Outcome::Presented,
                    Duration::from_millis(120),
                );
                if with_key {
                    stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
                }
                let snapshot = stats.snapshot(width);
                let (overview, breakdowns) = snapshot
                    .projection
                    .split_once("Latency breakdowns")
                    .unwrap();
                assert!(
                    !overview.contains("30fps"),
                    "startup must not stretch All interactions"
                );
                assert!(
                    breakdowns.contains("30fps"),
                    "startup histograms need their own sufficient range"
                );
                assert_eq!(stats.count(Kind::Startup, Outcome::Presented), 1);
                let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
                assert_eq!(dump["recent_samples"][0]["kind"], "startup");
                assert_eq!(dump["recent_samples"][0]["completed_result_us"], 120_000);
            }
        }
    }

    #[test]
    fn grouped_distributions_share_retained_presented_population_and_exact_commands() {
        let samples = VecDeque::from([
            Sample {
                context: EventContext::default(),
                event_id: Some(crate::event_trace::EventId(1)),
                kind: Kind::Key,
                elapsed_us: 10,
                first_response_us: None,
                outcome: Outcome::Presented,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            },
            Sample {
                context: EventContext::default(),
                event_id: Some(crate::event_trace::EventId(2)),
                kind: Kind::Mouse,
                elapsed_us: 200,
                first_response_us: None,
                outcome: Outcome::Presented,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            },
            Sample {
                context: EventContext::default(),
                event_id: Some(crate::event_trace::EventId(3)),
                kind: Kind::Key,
                elapsed_us: 9000,
                first_response_us: None,
                outcome: Outcome::Coalesced,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            },
        ]);
        let commands = HashMap::from([
            (crate::event_trace::EventId(1), "core/forward-char".into()),
            (crate::event_trace::EventId(3), "core/unrelated".into()),
        ]);
        let groups = distribution_groups(&samples, &commands);
        assert_eq!(groups[0].values, vec![10, 200]);
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.kind.is_some())
                .map(|g| g.values.len())
                .sum::<usize>(),
            2
        );
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.command)
                .map(|g| g.values.len())
                .sum::<usize>(),
            2
        );
        assert_eq!(
            groups.iter().find(|g| g.name == "Unknown").unwrap().values,
            vec![200]
        );
        assert!(!groups.iter().any(|g| g.name == "core/unrelated"));
    }

    #[test]
    fn summary_separates_origin_and_command_partitions_without_implied_worker_parent() {
        let samples: VecDeque<_> = [Kind::Key, Kind::Key, Kind::Worker]
            .into_iter()
            .enumerate()
            .map(|(index, kind)| Sample {
                context: EventContext::default(),
                event_id: Some(crate::event_trace::EventId(index as u64 + 1)),
                kind,
                elapsed_us: 100,
                first_response_us: None,
                outcome: Outcome::Presented,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            })
            .collect();
        let commands = HashMap::from([(crate::event_trace::EventId(3), "core/test-worker".into())]);
        let groups = distribution_groups(&samples, &commands);
        let total = groups[0].values.len();
        let origin_total: usize = groups
            .iter()
            .filter(|group| group.kind.is_some())
            .map(|group| group.values.len())
            .sum();
        let command_total: usize = groups
            .iter()
            .filter(|group| group.command)
            .map(|group| group.values.len())
            .sum();
        assert_eq!((total, origin_total, command_total), (3, 3, 3));
        assert_eq!(
            groups
                .iter()
                .find(|group| group.kind == Some(Kind::Worker))
                .unwrap()
                .values
                .len(),
            1
        );
        assert_eq!(
            groups
                .iter()
                .find(|group| group.unnamed)
                .unwrap()
                .values
                .len(),
            2
        );
        let rows = summary_rows(&groups, 94);
        let origin = rows
            .iter()
            .position(|row| row.text == "By event origin")
            .unwrap();
        let worker = rows
            .iter()
            .position(|row| row.text.starts_with(" Worker"))
            .unwrap();
        let command = rows
            .iter()
            .position(|row| row.text == "By UI command (all origins)")
            .unwrap();
        let unknown = rows
            .iter()
            .position(|row| row.text.contains("Unknown"))
            .unwrap();
        assert!(origin < worker && worker < command && command < unknown);
        assert!(rows[unknown].text.starts_with(" C"));
        assert!(!rows[unknown].text.starts_with("  "));
        assert_eq!(rows[origin].faces[0].face, faces::STATS_TABLE_HEADER);
        assert_eq!(rows[command].faces[0].face, faces::STATS_TABLE_HEADER);
    }

    #[test]
    fn command_categories_separate_known_origins_from_missing_dispatch_and_survive_chart_cap() {
        let kinds = [
            Kind::Key,
            Kind::Mouse,
            Kind::Wheel,
            Kind::Paste,
            Kind::Socket,
            Kind::File,
            Kind::Timer,
            Kind::Focus,
            Kind::Resize,
            Kind::Worker,
            Kind::File,
        ];
        let samples: VecDeque<_> = kinds
            .into_iter()
            .chain(std::iter::repeat_n(Kind::Key, 15))
            .enumerate()
            .map(|(index, kind)| Sample {
                context: EventContext::default(),
                event_id: Some(crate::event_trace::EventId(index as u64 + 1)),
                kind,
                elapsed_us: 100 + index as u64,
                first_response_us: None,
                outcome: Outcome::Presented,
                memory_kib: 0,
                memory_age_ms: 0,
                memory_fresh: false,
                presentation: None,
            })
            .collect();
        let commands: HashMap<_, _> = (11..=26)
            .map(|id| {
                (
                    crate::event_trace::EventId(id),
                    format!("core/command-{id}"),
                )
            })
            .collect();
        let groups = distribution_groups(&samples, &commands);
        let unknown = groups.iter().find(|group| group.name == "Unknown").unwrap();
        assert_eq!(unknown.members, vec![0, 1, 2, 3, 4]);
        for (label, member) in [
            ("No UI command · File", 5),
            ("No UI command · Timer", 6),
            ("No UI command · Focus", 7),
            ("No UI command · Resize", 8),
            ("Unattributed worker", 9),
        ] {
            let group = groups.iter().find(|group| group.name == label).unwrap();
            assert!(group.command && group.unnamed);
            assert_eq!(group.members, vec![member]);
        }
        assert_eq!(
            groups
                .iter()
                .find(|group| group.name == "core/command-11")
                .unwrap()
                .members,
            vec![10]
        );
        for partition in [false, true] {
            let mut members: Vec<_> = groups
                .iter()
                .filter(|group| {
                    if partition {
                        group.command
                    } else {
                        group.kind.is_some()
                    }
                })
                .flat_map(|group| group.members.iter().copied())
                .collect();
            members.sort_unstable();
            assert_eq!(members, (0..samples.len()).collect::<Vec<_>>());
        }
        let charts = chart_groups(&groups);
        for group in groups.iter().filter(|group| group.command && group.unnamed) {
            assert!(charts
                .iter()
                .any(|chart| chart.name == group.name && chart.members == group.members));
        }
        assert_eq!(
            charts
                .iter()
                .filter(|group| group.command && !group.unnamed && group.name != "Other commands")
                .count(),
            12
        );
        assert_eq!(
            charts
                .iter()
                .find(|group| group.name == "Other commands")
                .unwrap()
                .values
                .len(),
            4
        );
        assert_eq!(
            charts
                .iter()
                .filter(|group| group.command)
                .map(|group| group.values.len())
                .sum::<usize>(),
            samples.len()
        );
    }

    #[test]
    fn rare_slow_command_keeps_chart_and_other_commands_preserves_population() {
        let mut groups = vec![Distribution {
            startup: false,
            members: Vec::new(),
            name: "All".into(),
            kind: None,
            command: false,
            unnamed: false,
            values: vec![1; 20],
        }];
        for i in 0..20 {
            groups.push(Distribution {
                startup: false,
                members: Vec::new(),
                name: format!("command-{i}"),
                kind: None,
                command: true,
                unnamed: false,
                values: vec![20 - i],
            });
        }
        groups.push(Distribution {
            startup: false,
            members: Vec::new(),
            name: "Unknown".into(),
            kind: None,
            command: true,
            unnamed: true,
            values: vec![4],
        });
        let charts = chart_groups(&groups);
        assert!(charts.iter().any(|g| g.name == "command-0"));
        assert!(charts.iter().any(|g| g.name == "Unknown"));
        assert_eq!(
            charts
                .iter()
                .filter(|g| g.command)
                .map(|g| g.values.len())
                .sum::<usize>(),
            21
        );
        assert_eq!(
            charts
                .iter()
                .find(|g| g.name == "Other commands")
                .unwrap()
                .values
                .len(),
            8
        );
        assert_eq!(summary_rows(&groups, 48).len(), groups.len() + 2);
    }

    #[test]
    fn frozen_view_shades_duration_units_in_charts_prose_and_detail_tables() {
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(17));
        stats.record(Kind::Key, Outcome::Presented, Duration::from_millis(5));
        let mut details = OrgNode::new(None, "Phase details");
        details.body.push(OrgBlock::Paragraph(vec![
            "Percentiles: p95 2.50 ms; delay 20 µs. Names: forms and core/10ms-command.".into(),
        ]));
        details.body.push(OrgBlock::Table(vec![
            vec!["Phase".into(), "Retained wall time".into()],
            vec!["Dispatch".into(), "100 µs / 2.50 ms".into()],
        ]));
        for width in [54, 100] {
            let frozen = stats
                .snapshot_details(width, false, vec![details.clone()], &HashMap::new(), None)
                .projection;
            crate::document::validate_appearance(&frozen, &frozen.appearance).unwrap();
            for (needle, unit) in [
                ("17µs", "µs"),
                ("5.0ms", "ms"),
                ("10µs", "µs"),
                ("10 µs", "µs"),
                ("50 ms", "ms"),
                ("p95 2.50 ms", "ms"),
                ("20 µs", "µs"),
                ("100 µs / 2.50 ms", "ms"),
            ] {
                let start = frozen
                    .find(needle)
                    .unwrap_or_else(|| panic!("missing {needle}"))
                    + needle.len()
                    - unit.len();
                let end = start + unit.len();
                assert!(
                    frozen.appearance.iter().any(|span| span.start <= start
                        && span.end >= end
                        && span.face == duration_unit_face(unit)),
                    "unshaded {needle}"
                );
            }
            let name = frozen.find("core/10ms-command").unwrap() + "core/10".len();
            assert!(!frozen.appearance.iter().any(|span| span.start <= name
                && span.end > name
                && span.face == faces::STATS_SUMMARY));
            frozen.actions.validate(&frozen).unwrap();
        }
    }

    #[test]
    fn duration_unit_shading_preserves_numeric_faces_and_backgrounds() {
        let mut projection = crate::org_node::write_blocks(
            &[OrgBlock::StyledLiteral(vec![StyledLine {
                text: "λ 17µs 2.50ms".into(),
                faces: vec![SourceFace {
                    start: 0,
                    end: "λ 17µs 2.50ms".len(),
                    face: faces::STATS_KEY,
                    background: Some(faces::STATS_P95),
                }],
                actions: Vec::new(),
            }])],
            100,
        );
        shade_duration_units(&mut projection);
        crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
        for (needle, face) in [
            ("17", faces::STATS_KEY),
            ("µs", faces::STATS_TABLE_MICROSECONDS),
            ("2.50", faces::STATS_KEY),
            ("ms", faces::STATS_SUMMARY),
        ] {
            let start = projection.find(needle).unwrap();
            let span = projection
                .appearance
                .iter()
                .find(|span| span.start <= start && span.end >= start + needle.len())
                .unwrap();
            assert_eq!(span.face, face);
            assert_eq!(span.background, Some(faces::STATS_P95));
        }
    }

    #[test]
    fn timeline_reference_labels_axes_and_dots_use_their_own_faces() {
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
        stats.record(Kind::Key, Outcome::Presented, Duration::from_millis(50));
        let plot = TimelinePlot::new(&stats.recent, stats.version, 2);
        let lines = plot.styled_lines();
        for (us, label, face) in [
            (8_333, "120fps", faces::STATS_120FPS),
            (16_667, "60fps", faces::STATS_GUIDE),
        ] {
            let reference = &lines[timeline_row(us) / 4];
            assert!(reference.text.contains(&format!("{label} │┄┄")));
            assert!(!reference.text.contains('\x1b'));
            for (start, character) in reference
                .text
                .char_indices()
                .filter(|(_, c)| !c.is_whitespace())
            {
                assert!(reference.faces.iter().any(|span| span.start <= start
                    && span.end >= start + character.len_utf8()
                    && span.face == face));
            }
        }
        let fast_row = timeline_row(8_333) / 4;
        assert_eq!(fast_row, timeline_row(10_000) / 4);
        assert!(!lines[fast_row].text.contains("10 ms"));
        let ordinary = &lines[0];
        assert!(ov_text::strip_ansi(&ordinary.text).contains("50 ms ┤"));
        let axis = axis_display_column(&ordinary.text);
        for label in ["50 ms", "1 ms", "100 µs", "10 µs"] {
            let line = lines.iter().find(|line| line.text.contains(label)).unwrap();
            let plain = ov_text::strip_ansi(&line.text);
            let (column, glyph) = timeline_axis(&plain).unwrap();
            assert_eq!(glyph, '┤', "missing tick for {label}");
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(&plain[..column]),
                axis,
                "scale tick shifted the plot for {label}"
            );
        }
        for line in &lines[..TIMELINE_ROWS] {
            let plain = ov_text::strip_ansi(&line.text);
            if plain.contains("60fps") || plain.contains("120fps") || plain.starts_with("       ") {
                let (column, glyph) = timeline_axis(&plain).unwrap();
                assert_eq!(glyph, '│', "reference or unlabelled row changed: {plain}");
                assert_eq!(
                    unicode_width::UnicodeWidthStr::width(&plain[..column]),
                    axis,
                    "reference or unlabelled row shifted"
                );
            }
        }
        assert!(!ordinary
            .faces
            .iter()
            .any(|span| span.start < axis_column(&ordinary.text) + '┤'.len_utf8()));
    }

    #[test]
    fn frame_reference_legend_is_colored_and_does_not_replace_event_faces() {
        let mut stats = Statistics::default();
        for us in [100, 8_333, 50_000] {
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
        }
        let plot = TimelinePlot::new(&stats.recent, stats.version, 3);
        let legend = origin_legend(&stats.recent, &plot);
        for (label, face) in [
            ("120fps", faces::STATS_120FPS),
            ("60fps", faces::STATS_GUIDE),
        ] {
            let line = legend
                .iter()
                .find(|line| line.text.contains(label))
                .unwrap();
            let start = line.text.find(label).unwrap();
            assert!(line.faces.iter().any(|span| span.start <= start
                && span.end >= start + label.len()
                && span.face == face));
        }
        assert!(legend.iter().all(|line| !line.text.contains('\x1b')
            && unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= 42));
        assert!(!legend.iter().any(|line| line.text.contains("30fps")));
        let lines = plot.styled_lines();
        let reference = &lines[timeline_row(8_333) / 4];
        let start =
            axis_column(&reference.text) + timeline_axis(&reference.text).unwrap().1.len_utf8();
        let (offset, character) = reference.text[start..].char_indices().nth(1).unwrap();
        assert!(reference
            .faces
            .iter()
            .any(|span| span.start == start + offset
                && span.end == start + offset + character.len_utf8()
                && span.face == faces::STATS_KEY));
    }

    #[test]
    fn summary_table_uses_compact_greyscale_values_and_separate_unicode_unit_faces() {
        let groups = [
            Distribution {
                startup: false,
                members: Vec::new(),
                name: "All interactions".into(),
                kind: None,
                command: false,
                unnamed: false,
                values: vec![10, 1000, 1_000_000],
            },
            Distribution {
                startup: false,
                members: Vec::new(),
                name: "Key".into(),
                kind: Some(Kind::Key),
                command: false,
                unnamed: false,
                values: vec![10, 1000, 1_000_000],
            },
            Distribution {
                startup: false,
                members: Vec::new(),
                name: "ext/δ-source-lookup".into(),
                kind: None,
                command: true,
                unnamed: false,
                values: vec![10, 1000, 1_000_000],
            },
        ];
        for width in [54usize, 100, 200] {
            let rows = summary_rows(&groups, width - 6);
            assert_eq!(rows[0].faces.len(), 1);
            assert_eq!(rows[0].faces[0].face, faces::STATS_TABLE_HEADER);
            assert!(rows
                .iter()
                .all(|row| unicode_width::UnicodeWidthStr::width(row.text.as_str()) <= width - 6));
            assert!(
                unicode_width::UnicodeWidthStr::width(rows[0].text.as_str()) <= 74,
                "wide tables must stay compact"
            );
            assert!(rows[1].text.starts_with("All"));
            assert_eq!(rows[2].text, "By event origin");
            assert!(rows[3].text.starts_with(" Key"));
            assert_eq!(rows[4].text, "By UI command (all origins)");
            assert!(rows[5].text.starts_with(" C1"));
            for (row, face) in [1, 3, 5].into_iter().map(|index| &rows[index]).zip([
                faces::STATS_TABLE_AGGREGATE,
                faces::STATS_TABLE_EVENT,
                faces::STATS_TABLE_COMMAND,
            ]) {
                let mut end = 0;
                for span in &row.faces {
                    assert_eq!(span.start, end);
                    assert!(
                        row.text.is_char_boundary(span.start)
                            && row.text.is_char_boundary(span.end)
                    );
                    let text = &row.text[span.start..span.end];
                    if span.face == faces::STATS_SUMMARY {
                        assert!(matches!(text, "ms" | "s"), "unexpected dim field {text:?}");
                    } else if span.face == faces::STATS_TABLE_MICROSECONDS {
                        assert_eq!(text, "µs");
                    } else if faces::is_stats_table_duration(span.face) {
                        assert!(text.parse::<f64>().is_ok(), "non-numeric duration {text:?}");
                    } else {
                        assert_eq!(span.face, face);
                    }
                    assert!(span.background.is_none());
                    end = span.end;
                }
                assert_eq!(end, row.text.len());
            }
            let projection = crate::org_node::write_blocks(&[OrgBlock::StyledLiteral(rows)], 100);
            crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
        }
    }

    #[test]
    fn chart_annotations_retain_exact_members_and_use_full_allocated_width() {
        let mut stats = Statistics::default();
        for us in [100, 100, 500, 20_000].repeat(100) {
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
        }
        for width in [54usize, 100, 200] {
            let plot = TimelinePlot::new(&stats.recent, stats.version, width - 16);
            assert_eq!(plot.columns, width - 16);
            let frozen =
                std::sync::Arc::new(super::super::interaction_chart_selection::FrozenDetails {
                    trace: VecDeque::new(),
                    samples: stats.recent_events(),
                });
            let mut builder = super::super::interaction_chart_selection::Builder::new(frozen);
            let rows = plot.styled_lines_with_actions(Some(&mut builder));
            let annotated = rows.iter().flat_map(|row| row.actions.iter());
            assert_eq!(
                annotated.count(),
                plot.cells.iter().filter(|cell| cell.count > 0).count()
            );
            for row in rows {
                crate::document::actions::validate_spans(&row.text, &row.actions).unwrap();
                for action in row.actions {
                    assert!(row.text[action.start..action.end]
                        .chars()
                        .all(|c| ('⠀'..='⣿').contains(&c)));
                }
            }
            let snapshot = stats.snapshot(width);
            assert!(snapshot.projection.actions.provider.is_some());
            assert!(!snapshot.projection.actions.spans.is_empty());
            snapshot
                .projection
                .actions
                .validate(&snapshot.projection.text)
                .unwrap();
        }
    }
    #[test]
    fn summary_table_colors_exact_budget_boundaries_and_keeps_units_grey() {
        let distinct: std::collections::HashSet<_> = (0..=33_000)
            .step_by(25)
            .map(faces::stats_table_duration)
            .collect();
        assert_eq!(
            distinct.len(),
            16 + 101,
            "latencies must use the green ramp and every blended step"
        );
        let between = |us: u64| {
            let face = faces::stats_table_duration(us);
            assert!(faces::STATS_TABLE_SLOW.contains(face), "{us} µs");
            face
        };
        for (us, expected) in [
            (0, faces::STATS_TABLE_FAST_00),
            (45, faces::STATS_TABLE_FAST_00),
            (7999, faces::STATS_TABLE_FAST_15),
            (8000, faces::STATS_TABLE_OVER_BUDGET),
            (8001, faces::STATS_TABLE_OVER_BUDGET),
            (8250, between(8250)),
            (12_000, faces::STATS_TABLE_SLOW_12MS),
            (16_999, between(16_750)),
            (17_000, faces::STATS_TABLE_SLOW_17MS),
            (21_000, between(21_000)),
            (25_000, faces::STATS_TABLE_SLOW_25MS),
            (32_999, between(32_750)),
            (33_000, faces::STATS_TABLE_OVER_FRAME),
            (1_000_000, faces::STATS_TABLE_OVER_FRAME),
        ] {
            let groups = [Distribution {
                startup: false,
                members: Vec::new(),
                name: "All interactions".into(),
                kind: None,
                command: false,
                unnamed: false,
                values: vec![us],
            }];
            let rows = summary_rows(&groups, 94);
            let row = &rows[1];
            let value = compact_us(us);
            let unit = if us < 1000 {
                "µs"
            } else if us < 1_000_000 {
                "ms"
            } else {
                "s"
            };
            for (start, _) in row.text.match_indices(&value) {
                let numeric = row.faces.iter().find(|span| span.start == start).unwrap();
                assert_eq!(numeric.face, expected, "{us} µs");
                let unit_start = start + value.len() - unit.len();
                let suffix = row
                    .faces
                    .iter()
                    .find(|span| span.start == unit_start)
                    .unwrap();
                assert_eq!(
                    suffix.face,
                    if unit == "µs" {
                        faces::STATS_TABLE_MICROSECONDS
                    } else {
                        faces::STATS_SUMMARY
                    }
                );
            }
            let projection = crate::org_node::write_blocks(&[OrgBlock::StyledLiteral(rows)], 100);
            crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
        }
    }

    #[test]
    fn distribution_axis_starts_at_its_floor_and_keeps_faster_results() {
        let group = Distribution {
            startup: false,
            members: Vec::new(),
            name: "All interactions".into(),
            kind: None,
            command: false,
            unnamed: false,
            values: vec![5, 9, 45, 804, 1_700, 13_000],
        };
        let lines = distribution_lines(&group, 100, DISTRIBUTION_FLOOR_US, 17_500, None);
        let text: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
        assert!(text[0].contains("cnt:6 min:5µs"), "{text:?}");
        let ticks = text
            .iter()
            .find(|line| line.contains("µs") && !line.contains("cnt:"))
            .unwrap();
        let start = ticks
            .find("10µs")
            .unwrap_or_else(|| panic!("floor tick: {text:#?}"));
        assert!(ticks[..start].trim().is_empty(), "{ticks}");
        // Both sub-10 µs results stay in the first column; 45 µs gets
        // its own bar a few columns in.
        let bars = text
            .iter()
            .find(|line| line.trim_start().starts_with("10 │"))
            .unwrap();
        let row: Vec<char> = bars.split('│').nth(1).unwrap().chars().collect();
        assert_eq!(row[0], '▄', "two results in the first column: {bars}");
        assert_eq!(row[20], '▂', "45 µs stays separate from the floor: {bars}");
    }

    #[test]
    fn distribution_matches_reference_axes_markers_and_responsive_widths() {
        let group = Distribution {
            startup: false,
            members: Vec::new(),
            name: "Key".into(),
            kind: Some(Kind::Key),
            command: false,
            unnamed: false,
            values: vec![0, 1, 10, 50, 100, 1000, 100_000],
        };
        for width in [54usize, 100, 200] {
            let lines = distribution_lines(&group, width - 12, 1, 100_000, None);
            let joined = lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            for marker in [
                "120fps",
                "60fps",
                "┊",
                "└",
                "┼",
                "p50",
                "p75",
                "p95",
                "cnt:7",
                "min:0µs",
                "max:100ms",
            ] {
                assert!(joined.contains(marker), "missing {marker}: {joined}");
            }
            assert!(lines
                .iter()
                .all(
                    |line| unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= width - 6
                ));
            assert!(lines
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.face == faces::STATS_DISTRIBUTION));
            assert!(!lines
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.face == faces::STATS_KEY));
            for (label, face) in [
                ("120fps", faces::STATS_120FPS),
                ("60fps", faces::STATS_GUIDE),
                ("30fps", faces::STATS_30FPS),
                ("p50", faces::STATS_P50_MARKER),
                ("p75", faces::STATS_P75_MARKER),
                ("p95", faces::STATS_P95_MARKER),
            ] {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.text.find(label).is_some_and(|start| line
                            .faces
                            .iter()
                            .any(|span| span.start <= start
                                && span.end >= start + label.len()
                                && span.face == face))),
                    "uncolored {label}"
                );
            }
            assert_eq!(joined.matches("120fps").count(), 1);
            if width == 54 {
                let fast = lines
                    .iter()
                    .position(|line| line.text.contains("120fps"))
                    .unwrap();
                let standard = lines
                    .iter()
                    .position(|line| line.text.contains("60fps"))
                    .unwrap();
                assert_ne!(fast, standard, "colliding labels need separate rows");
            }
            let column =
                ((8_333_f64.log10() / 100_000_f64.log10()) * (width - 13) as f64).round() as usize;
            assert!(
                lines.iter().any(|line| {
                    let Some((axis, glyph)) = timeline_axis(&line.text) else {
                        return false;
                    };
                    let grid = &line.text[axis + glyph.len_utf8()..];
                    let Some((offset, '┊')) = grid.char_indices().nth(column) else {
                        return false;
                    };
                    let start = axis + glyph.len_utf8() + offset;
                    line.faces.iter().any(|span| {
                        span.start <= start
                            && span.end >= start + '┊'.len_utf8()
                            && span.face == faces::STATS_120FPS
                    })
                }),
                "8,333 us guide missing or uncolored"
            );
            assert!(lines
                .iter()
                .any(
                    |line| unicode_width::UnicodeWidthStr::width(line.text.as_str()) >= width - 12
                ));
            assert!(!joined.contains('\x1b'));
        }
    }

    #[test]
    fn bucket_boundaries_cover_zero_and_duration_extremes() {
        for (us, expected) in [(0, 0), (1, 1), (2, 2), (3, 2), (4, 3), (u64::MAX, 64)] {
            assert_eq!(bucket(us), expected);
        }
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::MAX);
        assert_eq!(stats.presented[64], 1);
    }

    #[test]
    fn timeline_overflow_count_is_explicit_and_excludes_other_outcomes() {
        let mut stats = Statistics::default();
        for (outcome, us) in [
            (Outcome::Presented, 50_000),
            (Outcome::Presented, 50_001),
            (Outcome::Presented, 2_000_000),
            (Outcome::Cancelled, 3_000_000),
        ] {
            stats.record(Kind::Key, outcome, Duration::from_micros(us));
        }
        assert_eq!(stats.plot_overflow(), 2);
        assert!(stats.snapshot(54).projection.contains("Above 50 ms: 2"));
        let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(dump["recent_plot"]["presented_above_ceiling"], 2);
        assert_eq!(dump["recent_samples"][2]["completed_result_us"], 2_000_000);
    }

    #[test]
    fn quantiles_are_exact_recent_nearest_rank() {
        let values = [1, 10, 20, 100];
        assert_eq!(quantile(&[], 50, 100), None);
        assert_eq!(quantile(&values, 0, 1), Some(1));
        assert_eq!(quantile(&values, 50, 100), Some(10));
        assert_eq!(quantile(&values, 95, 100), Some(100));
        assert_eq!(quantile(&values, 1, 1), Some(100));
    }

    #[test]
    fn lifecycle_outcomes_remain_separate_from_success_histogram() {
        let mut stats = Statistics::default();
        for kind in Kind::ALL {
            for outcome in Outcome::ALL {
                stats.record(kind, outcome, Duration::from_micros(120));
            }
        }
        assert_eq!(stats.version, (Kind::ALL.len() * Outcome::ALL.len()) as u64);
        assert_eq!(stats.counts, [[1; Outcome::ALL.len()]; Kind::ALL.len()]);
        assert_eq!(
            stats.presented.iter().sum::<u64>(),
            Kind::ALL
                .iter()
                .filter(|kind| **kind != Kind::AsyncPreview)
                .count() as u64
        );
        let snapshot = stats.snapshot(54);
        assert_eq!(
            snapshot.version,
            (Kind::ALL.len() * Outcome::ALL.len()) as u64
        );
        assert!(snapshot.projection.contains("Telemetry dropped"));
        assert!(snapshot.projection.contains("origin → flush"));
        assert!(snapshot.projection.contains("60fps"));
        assert!(!snapshot.projection.contains('\x1b'));
    }

    #[test]
    fn frozen_charts_and_tables_fit_phone_and_desktop_widths() {
        let mut stats = Statistics::default();
        for kind in Kind::ALL {
            for outcome in Outcome::ALL {
                stats.record(kind, outcome, Duration::from_micros(20_000));
            }
        }
        // Exercise the longest count and latency labels as well as ordinary
        // samples; neither may force an example's bar onto another row.
        stats.presented[64] = u64::MAX;
        for width in [54, 100, 200] {
            let snapshot = stats.snapshot(width);
            let rendered = crate::render::render_view_with_layout(
                &snapshot.projection,
                width,
                false,
                &crate::folds::Folds::new(),
                false,
                crate::render::ParagraphLayout::for_mode(&crate::mode::INTERACTION_STATS_MODE),
                snapshot.projection.literal_view(),
            )
            .text;
            let plain_rendered = ov_text::strip_ansi(&rendered);
            for line in rendered.lines() {
                let plain = ov_text::strip_ansi(line);
                assert!(
                    unicode_width::UnicodeWidthStr::width(plain.as_str()) <= width,
                    "rendered line exceeds {width} columns: {plain:?}"
                );
            }
            for bar in snapshot
                .projection
                .lines()
                .filter(|line| line.contains('█'))
            {
                assert!(
                    plain_rendered.lines().any(|line| line.contains(
                        bar.replace(crate::document::MARKDOWN_PROSE_ESCAPE, "")
                            .trim()
                    )),
                    "histogram bar wrapped at {width} columns: {bar:?}\n{plain_rendered}"
                );
            }
            assert!(
                !plain_rendered.contains('↪'),
                "chart continuation at {width} columns: {plain_rendered}"
            );
            assert!(snapshot.projection.contains("Lifetime origins"));
            assert!(snapshot.projection.contains("Latency breakdowns"));
            let histogram = snapshot.projection.find("cnt:").unwrap();
            let timeline = snapshot.projection.find("Recent events").unwrap();
            let breakdowns = snapshot.projection.find("Latency breakdowns").unwrap();
            assert!(histogram < timeline && timeline < breakdowns);
            assert!(snapshot.projection.contains("Telemetry dropped"));
        }
    }

    #[test]
    fn warm_recording_wraps_without_allocating_or_losing_lifetime_counts() {
        let mut stats = Statistics::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for index in 0..RECENT_CAPACITY * 3 {
                stats.record(
                    Kind::Wheel,
                    Outcome::Presented,
                    Duration::from_micros(index as u64),
                );
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(stats.recent.len(), RECENT_CAPACITY);
        assert_eq!(
            stats.recent.front().unwrap().elapsed_us,
            (RECENT_CAPACITY * 2) as u64
        );
        assert_eq!(
            stats.counts[Kind::Wheel as usize][Outcome::Presented as usize],
            (RECENT_CAPACITY * 3) as u64
        );
        assert_eq!(
            stats.presented.iter().sum::<u64>(),
            (RECENT_CAPACITY * 3) as u64
        );
    }

    #[test]
    fn frozen_snapshots_and_narrow_plots_are_stable() {
        let mut stats = Statistics::default();
        let old = stats.snapshot(0);
        stats.record(Kind::Mouse, Outcome::Presented, Duration::ZERO);
        stats.record(Kind::Key, Outcome::Cancelled, Duration::from_secs(1));
        let new = stats.snapshot(1);
        assert_eq!(old.version, 0);
        assert_eq!(new.version, 2);
        assert!(old.projection.contains("No recent presented interactions."));
        assert!(!new.projection.contains("No recent presented interactions."));
        assert_eq!(
            timeline(&stats.recent, stats.version, 1).len(),
            TIMELINE_ROWS + 2
        );
    }

    #[test]
    fn ordinal_plot_clamps_outliers_and_gives_nonpresented_records_no_position() {
        assert_eq!(timeline_row(0), TIMELINE_ROWS * 4 - 1);
        assert_eq!(timeline_row(4), timeline_row(0));
        assert_eq!(timeline_row(10), timeline_row(0));
        assert!(timeline_row(45) < timeline_row(10));
        assert!(timeline_row(100) < timeline_row(45));
        assert_eq!(timeline_row(u64::MAX), 0);
        assert_eq!(timeline_row(50_000), 0);
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(17));
        stats.record(Kind::Key, Outcome::Coalesced, Duration::from_millis(1));
        stats.record(Kind::Key, Outcome::Presented, Duration::from_secs(1));
        let plot = TimelinePlot::new(&stats.recent, stats.version, 5);
        assert_eq!(plot.columns, 2, "one column per drawn event");
        assert_eq!(plot.cells.iter().map(|cell| cell.count).sum::<u32>(), 2);
        assert_eq!(plot.cells[(timeline_row(17) / 4) * 2].count, 1);
        assert_eq!(plot.cells[1].count, 1);
        assert_eq!(plot.lines().last().unwrap(), "2 presented · #1 → #3");
        let reference = timeline_row(TIMELINE_FRAME_US) / 4;
        assert!(plot.lines()[reference].contains("60fps"));
        assert!(plot.lines()[reference].contains("┄┄"));
        assert!(plot.lines()[TIMELINE_ROWS - 1].contains("10 µs"));
        let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(exported["recent_plot"]["floor_us"], 10);
        assert_eq!(exported["recent_samples"][0]["completed_result_us"], 17);
        assert_eq!(
            exported["recent_samples"][2]["completed_result_us"],
            1_000_000
        );
    }

    /// Every column belongs to a drawn event whatever mix of undrawn records
    /// surrounds the presented ones, and selection members stay exact.
    #[test]
    fn timeline_columns_all_hold_drawn_events_among_timer_and_undrawn_records() {
        for (columns, presented_runs) in [(84usize, 40usize), (84, 300), (38, 600), (1, 3)] {
            let mut stats = Statistics::default();
            let mut drawn = Vec::new();
            for run in 0..presented_runs {
                // A burst of undrawn records, then a key and a timer result.
                for outcome in [
                    Outcome::Coalesced,
                    Outcome::Coalesced,
                    Outcome::Cancelled,
                    Outcome::NoChange,
                    Outcome::Failed,
                ] {
                    stats.record(Kind::Wheel, outcome, Duration::from_micros(300));
                }
                stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(200));
                drawn.push(stats.recent.len() - 1);
                if run % 3 == 0 {
                    stats.record(Kind::Timer, Outcome::Presented, Duration::from_micros(900));
                    drawn.push(stats.recent.len() - 1);
                    stats.record(Kind::Timer, Outcome::NoChange, Duration::from_micros(40));
                }
            }
            let plot = TimelinePlot::new(&stats.recent, stats.version, columns);
            assert_eq!(plot.columns, columns.min(drawn.len()));
            for column in 0..plot.columns {
                assert!(
                    (0..TIMELINE_ROWS).any(|row| plot.cells[row * plot.columns + column].count > 0),
                    "empty column {column} of {}",
                    plot.columns
                );
            }
            let mut members = plot.members.clone();
            members.sort_unstable();
            assert_eq!(
                members, drawn,
                "every drawn event is selectable exactly once"
            );
            let first = stats.version - stats.recent.len() as u64 + 1;
            assert_eq!(
                plot.lines().last().unwrap(),
                &format!(
                    "{} presented · #{} → #{}",
                    drawn.len(),
                    first + drawn[0] as u64,
                    first + *drawn.last().unwrap() as u64
                )
            );
        }
    }

    #[test]
    fn cached_memory_plots_once_per_sample_and_overview_reports_age() {
        let mut stats = Statistics::default();
        let first = Instant::now() - Duration::from_secs(5);
        for index in 0..4 {
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
            let sampled_at = first + Duration::from_secs(index / 2);
            stats.record_memory(40_000, 0, sampled_at);
        }
        assert_eq!(
            stats
                .recent
                .iter()
                .map(|sample| sample.memory_fresh)
                .collect::<Vec<_>>(),
            [true, false, true, false]
        );
        let plot = TimelinePlot::new(&stats.recent, stats.version, 38);
        assert_eq!(
            plot.memory_dots
                .iter()
                .map(|dots| dots.count_ones())
                .sum::<u32>(),
            2
        );
        let overview = stats.snapshot(100).projection;
        assert!(overview.contains("latest 39.1 MiB · sample age"));
        assert!(overview.contains("ms at snapshot"));
        assert!(!overview.contains("current 39.1 MiB"));
        let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert!(dump["memory"]["sample_age_ms"].as_u64().unwrap() >= 4000);
        assert_eq!(dump["recent_samples"][1]["memory_sample_fresh"], false);
        assert_eq!(dump["recent_samples"][2]["memory_sample_fresh"], true);
    }

    /// Platform memory from a mix of drawn and undrawn records, with some
    /// drawn records unsampled.
    fn memory_mix() -> Statistics {
        let mut stats = Statistics::default();
        for index in 0..400u32 {
            let us = [80, 400, 2_000, 9_000][index as usize % 4];
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
            stats.record_memory(40_000 + index * 50, 0, Instant::now());
            stats.record(Kind::Wheel, Outcome::Coalesced, Duration::from_micros(us));
            stats.record_memory(30_000, 0, Instant::now());
            if index % 7 == 0 {
                stats.record(Kind::Timer, Outcome::Presented, Duration::from_micros(700));
            }
        }
        stats
    }

    /// The column of a styled plot row's character at a byte offset.
    fn plot_column(text: &str, start: usize) -> usize {
        let prefix = axis_column(text) + timeline_axis(text).unwrap().1.len_utf8();
        text[prefix..start].chars().count()
    }

    /// The timeline draws no memory marks and keeps its full width; the
    /// memory plot below uses the same gutter and the same events per
    /// column, with its own scale over drawn records only.
    #[test]
    fn memory_plot_shares_timeline_columns_and_timeline_has_no_memory_marks() {
        let stats = memory_mix();
        for width in [54usize, 100] {
            let plot = TimelinePlot::new(&stats.recent, stats.version, width - 16);
            assert_eq!(
                plot.columns,
                width - 16,
                "the timeline regains its scale columns"
            );
            let (low, high) = plot.memory_range.unwrap();
            assert!(
                (40_000..41_000).contains(&low),
                "undrawn samples set no scale: {low}"
            );
            assert_eq!(high, 40_000 + 399 * 50);
            let styled = plot.styled_lines();
            assert_eq!(styled.len(), TIMELINE_ROWS + MEMORY_ROWS + 3);
            let gutter = axis_display_column(&styled[0].text);
            for line in &styled[..TIMELINE_ROWS] {
                let prefix =
                    axis_column(&line.text) + timeline_axis(&line.text).unwrap().1.len_utf8();
                assert!(line.text[prefix..]
                    .chars()
                    .all(|c| c == ' ' || c == '┄' || ('⠁'..='⣿').contains(&c)));
                assert_eq!(line.text[prefix..].chars().count(), plot.columns);
                assert!(line
                    .faces
                    .iter()
                    .all(|span| span.face != faces::STATS_MEMORY));
            }
            assert_eq!(
                styled[TIMELINE_ROWS].text,
                format!("       ├{}", "─".repeat(plot.columns))
            );
            let memory = &styled[TIMELINE_ROWS + 1..TIMELINE_ROWS + 1 + MEMORY_ROWS];
            assert!(memory[0]
                .text
                .starts_with(&format!("{:>6} │", compact_kib(high))));
            assert!(memory[MEMORY_ROWS - 1]
                .text
                .starts_with(&format!("{:>6} │", compact_kib(low))));
            for line in memory {
                // Same x origin: the gutter is the timeline's.
                assert_eq!(axis_display_column(&line.text), gutter);
                let prefix = gutter + '│'.len_utf8();
                assert_eq!(line.text[prefix..].chars().count(), plot.columns);
                for span in line.faces.iter().filter(|span| span.start >= prefix) {
                    assert_eq!(span.face, faces::STATS_MEMORY);
                    assert_eq!(span.background, None);
                    assert!(('⠁'..='⣿').contains(&line.text[span.start..].chars().next().unwrap()));
                }
            }
            for column in 0..plot.columns {
                let mut timeline: Vec<_> = (0..TIMELINE_ROWS)
                    .flat_map(|row| {
                        plot.members[plot.member_ranges[row * plot.columns + column].clone()]
                            .iter()
                            .copied()
                    })
                    .collect();
                timeline.sort_unstable();
                assert!(!timeline.is_empty(), "column {column}");
                assert_eq!(timeline, plot.column_members(column), "column {column}");
                assert!(timeline
                    .iter()
                    .all(|index| stats.recent[*index].outcome == Outcome::Presented));
                let sampled = timeline
                    .iter()
                    .any(|index| stats.recent[*index].memory_kib != 0);
                let dotted =
                    (0..MEMORY_ROWS).any(|row| plot.memory_dots[row * plot.columns + column] != 0);
                assert_eq!(sampled, dotted, "column {column}");
            }
            let snapshot = stats.snapshot(width);
            let rendered = crate::render::render_view_with_layout(
                &snapshot.projection,
                width,
                false,
                &crate::folds::Folds::new(),
                false,
                crate::render::ParagraphLayout::for_mode(&crate::mode::INTERACTION_STATS_MODE),
                snapshot.projection.literal_view(),
            )
            .text;
            let rendered = ov_text::strip_ansi(&rendered);
            for line in rendered.lines() {
                assert!(
                    unicode_width::UnicodeWidthStr::width(line) <= width,
                    "{width}: {line:?}"
                );
            }
            // Both plots start at the same display column.
            let axis = |prefix: &str| {
                let line = rendered
                    .lines()
                    .find(|line| line.trim_start().starts_with(prefix))
                    .unwrap();
                unicode_width::UnicodeWidthStr::width(&line[..axis_column(line)])
            };
            assert_eq!(axis("50 ms"), axis(&compact_kib(high)));
            assert!(snapshot.projection.contains("latest 29.3 MiB · sample age"));
            assert!(snapshot.projection.contains("min 29.3 MiB · max 58.5 MiB"));
        }
        let mut unsampled = Statistics::default();
        unsampled.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
        let plot = TimelinePlot::new(&unsampled.recent, unsampled.version, 38);
        assert!(plot.memory_range.is_none());
        assert_eq!(plot.lines().len(), TIMELINE_ROWS + 2);
        assert!(plot.lines()[TIMELINE_ROWS].starts_with("       └"));
    }

    /// A memory cell selects through the shared chart selection exactly the
    /// events of the timeline column above it.
    #[test]
    fn memory_plot_cells_select_the_events_of_the_timeline_column_above() {
        let stats = memory_mix();
        let plot = TimelinePlot::new(&stats.recent, stats.version, 38);
        let frozen =
            std::sync::Arc::new(super::super::interaction_chart_selection::FrozenDetails {
                trace: VecDeque::new(),
                samples: stats.recent_events(),
            });
        let mut builder = super::super::interaction_chart_selection::Builder::new(frozen);
        let rows = plot.styled_lines_with_actions(Some(&mut builder));
        let mut timeline = Vec::new();
        let mut memory = Vec::new();
        for (row, line) in rows.iter().enumerate() {
            crate::document::actions::validate_spans(&line.text, &line.actions).unwrap();
            for action in &line.actions {
                let entry = (plot_column(&line.text, action.start), action.id);
                if row < TIMELINE_ROWS {
                    timeline.push(entry);
                } else {
                    assert!((TIMELINE_ROWS + 1..=TIMELINE_ROWS + MEMORY_ROWS).contains(&row));
                    assert!(!action.hover);
                    memory.push(entry);
                }
            }
        }
        let dotted = plot.memory_dots.iter().filter(|dots| **dots != 0).count();
        assert_eq!(memory.len(), dotted);
        assert!(memory.len() >= plot.columns);
        let counts: Vec<_> = (0..plot.columns)
            .map(|column| plot.column_members(column).len())
            .collect();
        let provider = builder.finish();
        crate::worker::WorkerJob::spawn("Memory column selection test", move |permit| {
            for (column, id) in &memory {
                let mut expected: Vec<_> = timeline
                    .iter()
                    .chain(memory.iter())
                    .filter(|(other, _)| other == column)
                    .map(|(_, id)| *id)
                    .collect();
                expected.sort_unstable_by_key(|id| id.0);
                assert_eq!(provider.related_actions(*id, permit)?, expected);
                let list = provider.prepare(*id, permit)?;
                assert!(list
                    .projection
                    .text
                    .contains(&format!("{} retained contributors", counts[*column])));
            }
            // A timeline cell links to the memory cells of its own column.
            for (column, id) in &timeline {
                let related = provider.related_actions(*id, permit)?;
                for (other, memory_id) in &memory {
                    assert_eq!(related.contains(memory_id), other == column);
                }
            }
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    /// Idle samples never become interaction records: the same input with
    /// sampling on and off yields identical ordinals, statistics and timeline.
    #[test]
    fn idle_memory_samples_leave_records_statistics_and_timeline_unchanged() {
        let mut off = Statistics::default();
        let mut on = Statistics::default();
        for index in 0..300u32 {
            let us = u64::from(50 + index * 37 % 9_000);
            let outcome = if index % 4 == 0 {
                Outcome::Coalesced
            } else {
                Outcome::Presented
            };
            for stats in [&mut off, &mut on] {
                stats.record(Kind::Key, outcome, Duration::from_micros(us));
                stats.record_memory(40_000 + index, 0, Instant::now());
            }
            for tick in 0..3 {
                on.record_idle_memory(
                    index * 1500 + tick * 500,
                    39_000 + index * 2,
                    Instant::now(),
                );
            }
        }
        assert_eq!(on.idle_memory.len(), 900);
        assert_eq!(on.version, off.version);
        assert_eq!(on.counts, off.counts);
        assert_eq!(on.presented, off.presented);
        let events = |stats: &Statistics| {
            stats
                .recent_events()
                .iter()
                .map(|event| (event.ordinal, event.kind, event.outcome, event.elapsed_us))
                .collect::<Vec<_>>()
        };
        assert_eq!(events(&on), events(&off));
        for columns in [38, 78] {
            let left = TimelinePlot::new(&on.recent, on.version, columns);
            let right = TimelinePlot::new(&off.recent, off.version, columns);
            assert_eq!(left.lines(), right.lines());
            assert_eq!(left.members, right.members);
        }
        let dump = |stats: &Statistics| {
            let value: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
            (
                value["recent_samples"].clone(),
                value["lifetime_counts"].clone(),
            )
        };
        assert_eq!(dump(&on), dump(&off));
        let exported: serde_json::Value = serde_json::from_str(&on.dump_json()).unwrap();
        let idle = exported["memory"]["idle_samples"].as_array().unwrap();
        assert_eq!(idle.len(), 900);
        assert_eq!(idle[1]["at_ms"], 500);
        assert_eq!(idle[1]["memory_kib"], 39_000);
        let snapshot = on.snapshot(100).projection;
        assert!(snapshot.contains("900 idle samples over 7 min 29 s"));
        assert!(!off.snapshot(100).projection.contains("idle samples"));
    }

    #[test]
    fn idle_memory_ring_is_bounded_and_warm_wrapping_allocates_nothing() {
        let mut stats = Statistics::default();
        stats.record_idle_memory(0, 1, Instant::now());
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for index in 1..(IDLE_MEMORY_CAPACITY as u32 * 2) {
                stats.record_idle_memory(index * 500, 1 + index, Instant::now());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(stats.idle_memory.len(), IDLE_MEMORY_CAPACITY);
        assert_eq!(stats.latest_memory_kib, IDLE_MEMORY_CAPACITY as u32 * 2);
        for width in [54usize, 100] {
            let lines = idle_memory_strip(&stats.idle_memory, width - 16 - IDLE_SCALE_WIDTH);
            for line in &lines {
                assert!(
                    unicode_width::UnicodeWidthStr::width(line.text.as_str()) <= width - 2,
                    "{line:?}"
                );
            }
            let plotted: usize = lines
                .iter()
                .map(|line| {
                    line.text
                        .chars()
                        .filter(|c| MEMORY_GLYPHS.contains(c))
                        .count()
                })
                .sum();
            assert_eq!(
                plotted,
                width - 16 - IDLE_SCALE_WIDTH,
                "one point per column"
            );
        }
    }

    /// Exactly one button shows; it runs its named command and opens no
    /// inspection preview.
    #[test]
    fn memory_sampling_button_names_the_applicable_command() {
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(300));
        for (sampling, label, command) in [
            (false, "[Start memory sampling]", START_MEMORY_SAMPLING),
            (true, "[Stop memory sampling]", STOP_MEMORY_SAMPLING),
        ] {
            let projection = stats
                .snapshot_details(100, sampling, Vec::new(), &HashMap::new(), None)
                .projection;
            assert!(projection.contains(label));
            assert!(!projection.contains(if sampling {
                "[Start memory sampling]"
            } else {
                "[Stop memory sampling]"
            }));
            let start = projection.text.find(label).unwrap();
            let id = projection.actions.at(start + 1).expect("button action");
            let provider = projection.actions.provider.as_ref().unwrap();
            assert_eq!(provider.button(id), Some(command));
            assert!(!provider.preview_on_point(id));
            assert!(provider
                .prepare(id, &crate::worker::WorkerPermit::for_test())
                .is_err());
        }
    }

    #[test]
    fn ordinal_plot_retains_density_and_nested_rolling_percentile_bands() {
        let mut stats = Statistics::default();
        for (us, count) in [(4, 50), (100, 25), (1000, 20), (50_000, 5)] {
            for _ in 0..count {
                stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
            }
        }
        let plot = TimelinePlot::new(&stats.recent, stats.version, 1);
        assert_eq!(plot.cells.iter().map(|cell| cell.count).sum::<u32>(), 100);
        assert_eq!(plot.cells[TIMELINE_ROWS - 1].count, 50);
        assert_eq!(plot.cells[timeline_row(4) / 4].band, TimelineBand::P50);
        assert_eq!(plot.cells[timeline_row(100) / 4].band, TimelineBand::P75);
        assert_eq!(plot.cells[timeline_row(1000) / 4].band, TimelineBand::P95);
        assert_eq!(plot.cells[0].band, TimelineBand::None);
        let snapshot = stats.snapshot(54);
        assert!(
            snapshot.projection.find("Recent events").unwrap()
                < snapshot.projection.find("Lifetime outcomes").unwrap()
        );
    }

    #[test]
    fn explicit_json_export_preserves_paired_observations_and_missing_feedback() {
        let mut stats = Statistics::default();
        stats.record_with_feedback(
            Kind::Key,
            Outcome::Presented,
            Duration::from_micros(20_000),
            Some(Duration::from_micros(5_000)),
        );
        stats.record(Kind::Wheel, Outcome::Cancelled, Duration::from_micros(30));
        stats.record_with_feedback(
            Kind::Mouse,
            Outcome::Coalesced,
            Duration::from_micros(120),
            Some(Duration::from_micros(80)),
        );
        stats.record(Kind::Paste, Outcome::InputDropped, Duration::ZERO);
        stats.record(Kind::Resize, Outcome::Dropped, Duration::ZERO);
        let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(exported["schema_version"], 2);
        assert_eq!(exported["lifetime_records"], 5);
        assert_eq!(exported["units"], "microseconds");
        assert_eq!(exported["process_id"], std::process::id());
        assert!(exported["captured_at_unix_ms"].is_u64());
        let pairs = exported["recent_samples"].as_array().unwrap();
        assert_eq!(pairs[0]["kind"], "key");
        assert_eq!(pairs[0]["completed_result_us"], 20_000);
        assert_eq!(pairs[0]["first_response_us"], 5_000);
        assert_eq!(pairs[1]["outcome"], "cancelled");
        assert_eq!(pairs[1]["outcome_elapsed_us"], 30);
        assert!(pairs[1]["completed_result_us"].is_null());
        assert!(pairs[1]["first_response_us"].is_null());
        assert_eq!(pairs[2]["first_response_us"], 80);
        assert!(pairs[2]["completed_result_us"].is_null());
        assert_eq!(pairs[3]["outcome"], "input_dropped");
        assert_eq!(pairs[4]["outcome"], "telemetry_dropped");
        let histogram = &exported["histogram"];
        assert_eq!(histogram["completed_result_counts"][bucket(20_000)], 1);
        assert_eq!(histogram["first_response_counts"][bucket(5_000)], 1);
        assert_eq!(histogram["first_response_counts"][bucket(80)], 1);
        assert_eq!(
            stats.feedback_counts[Kind::Wheel as usize][Outcome::Cancelled as usize],
            0
        );
        assert!(!stats.snapshot(100).projection.contains("first_response"));
        assert!(!stats.snapshot(100).projection.contains("First response"));
    }

    #[test]
    fn paired_recording_keeps_feedback_lifetime_counts_without_allocations() {
        let mut stats = Statistics::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for index in 0..RECENT_CAPACITY * 3 {
                stats.record_with_feedback(
                    Kind::Mouse,
                    Outcome::Presented,
                    Duration::from_micros(index as u64),
                    Some(Duration::from_micros(index as u64 / 2)),
                );
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(stats.recent.len(), RECENT_CAPACITY);
        assert_eq!(
            stats.first_response.iter().sum::<u64>(),
            (RECENT_CAPACITY * 3) as u64
        );
        assert_eq!(
            stats.feedback_counts[Kind::Mouse as usize][Outcome::Presented as usize],
            (RECENT_CAPACITY * 3) as u64
        );
        let exported: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(
            exported["recent_samples"][0]["record_ordinal"],
            RECENT_CAPACITY * 2 + 1
        );
        assert_eq!(
            exported["recent_samples"][0]["first_response_us"],
            RECENT_CAPACITY
        );
        assert_eq!(
            exported["recent_samples"][RECENT_CAPACITY - 1]["record_ordinal"],
            RECENT_CAPACITY * 3
        );
    }
    #[test]
    fn event_types_survive_shared_braille_cells_and_frozen_projection() {
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
        stats.record(Kind::Mouse, Outcome::Presented, Duration::from_micros(100));
        let plot = TimelinePlot::new(&stats.recent, stats.version, 1);
        let cell = &plot.cells[timeline_row(100) / 4];
        assert_eq!(cell.face(), faces::STATS_MIXED);
        assert!(origin_legend(&stats.recent, &plot)
            .iter()
            .any(|line| line.text.contains("Mixed")));
        stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(100));
        let plot = TimelinePlot::new(&stats.recent, stats.version, 1);
        assert_eq!(plot.cells[timeline_row(100) / 4].face(), Kind::Key.face());
        let frozen = stats.snapshot(54).projection;
        assert!(!frozen.appearance.is_empty());
        assert!(frozen
            .appearance
            .iter()
            .all(|span| frozen.text.is_char_boundary(span.start)
                && frozen.text.is_char_boundary(span.end)));
        let text = frozen.text.clone();
        stats.record(Kind::Worker, Outcome::Presented, Duration::from_millis(50));
        assert_eq!(
            frozen.text, text,
            "the displayed snapshot cannot consult live telemetry"
        );
    }

    #[test]
    fn event_identity_is_distinct_from_completion_ordinal_and_details_are_last() {
        let mut stats = Statistics::default();
        for id in [91, 7] {
            stats.record_event_with_feedback(
                Some(crate::event_trace::EventId(id)),
                Kind::Key,
                Outcome::Presented,
                Duration::from_millis(2),
                None,
            );
        }
        let events = stats.recent_events();
        assert_eq!(
            events
                .iter()
                .map(|sample| (sample.ordinal, sample.event_id.unwrap().0))
                .collect::<Vec<_>>(),
            vec![(1, 91), (2, 7)]
        );
        let dump: serde_json::Value = serde_json::from_str(&stats.dump_json()).unwrap();
        assert_eq!(dump["recent_samples"][0]["event_id"], 91);
        let report = stats.snapshot_details(
            54,
            false,
            vec![
                OrgNode::new(None, "Trace transport"),
                OrgNode::new(None, "Slowest interaction spans"),
            ],
            &HashMap::new(),
            None,
        );
        let last = report.projection.text.rsplit_once("\n* ").unwrap().1;
        assert!(last.starts_with("Slowest interaction spans\n"), "{last}");
    }
    #[test]
    fn percentiles_are_background_bands_and_event_color_is_independent_of_latency() {
        let mut stats = Statistics::default();
        for us in [10, 100, 1_000, 10_000] {
            stats.record(Kind::Key, Outcome::Presented, Duration::from_micros(us));
        }
        let plot = TimelinePlot::new(&stats.recent, stats.version, 1);
        let styled = plot.styled_lines();
        for face in [faces::STATS_P50, faces::STATS_P75, faces::STATS_P95] {
            assert!(styled
                .iter()
                .flat_map(|line| &line.faces)
                .any(|span| span.background == Some(face)));
        }
        for (row, line) in styled.iter().take(TIMELINE_ROWS).enumerate() {
            assert!(!line.text.chars().any(|ch| matches!(ch, '─' | '┈' | '╌')));
            if plot.cells[row].count != 0 {
                let start =
                    axis_column(&line.text) + timeline_axis(&line.text).unwrap().1.len_utf8();
                let end = start + line.text[start..].chars().next().unwrap().len_utf8();
                assert!(line.faces.iter().any(|span| span.start <= start
                    && span.end >= end
                    && span.face == Kind::Key.face()));
            }
        }
    }
}
