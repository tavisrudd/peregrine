//! Allocation-free interaction accounting and cold, frozen Org statistics.
use super::faces::{self, FaceId};
use super::interaction_event_context::{EventContext, FixedIndex};
use crate::document::Projection;
use crate::mode::SourceFace;
use crate::org_node::{OrgBlock, OrgNode, OrgText, Spacing, StyledLine, write_document};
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

#[cfg(test)]
pub(super) use tests::SnapshotObserver;

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub version: u64,
    pub projection: Projection<'static>,
}

/// Zero has its own bucket; positive buckets contain [2^(n-1), 2^n) µs.
fn bucket(us: u64) -> usize {
    (u64::BITS - us.leading_zeros()) as usize
}

fn checked_memory_range(
    samples: impl IntoIterator<Item = Option<u32>>,
    permit: &crate::worker::WorkerPermit,
) -> Result<Option<(u32, u32)>, String> {
    let mut range: Option<(u32, u32)> = None;
    for (position, kib) in samples.into_iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Some(kib) = kib.filter(|kib| *kib != 0) {
            range = Some(range.map_or((kib, kib), |(low, high)| (low.min(kib), high.max(kib))));
        }
    }
    Ok(range)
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
    fn memory_range(
        &self,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<(u32, u32, u32)>, String> {
        let samples = self
            .recent
            .iter()
            .map(|sample| Some(sample.memory_kib))
            .chain(
                self.idle_memory
                    .iter()
                    .map(|sample| Some(sample.memory_kib)),
            );
        Ok(checked_memory_range(samples, permit)?
            .map(|(minimum, maximum)| (self.latest_memory_kib, minimum, maximum)))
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
        self.context_records_checked(&mut || permit.check())
    }

    pub(super) fn context_records_checked<E>(
        &self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<VecDeque<crate::event_trace::Record>, E> {
        let mut records = VecDeque::new();
        for (position, sample) in self.recent.iter().enumerate() {
            if position % 256 == 0 {
                check()?;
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
    #[cfg(test)]
    pub(crate) fn dump_json(&self) -> String {
        self.dump_json_checked(&mut || Ok::<(), std::convert::Infallible>(()))
            .unwrap()
    }

    pub(super) fn dump_json_checked<E>(
        &self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<String, E> {
        let first_ordinal = self.version.saturating_sub(self.recent.len() as u64) + 1;
        let samples: Vec<_> = self.recent.iter().enumerate().map(|(offset, sample)| {
            if offset.is_multiple_of(256) { check()?; }
            Ok(json!({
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
        })) }).collect::<Result<_, E>>()?;
        let kinds: Vec<_> = Kind::ALL.iter().map(|kind| json!({
            "kind": kind,
            "outcomes": Outcome::ALL.iter().map(|outcome| json!({
                "outcome": outcome,
                "count": self.counts[*kind as usize][*outcome as usize],
                "with_first_response": self.feedback_counts[*kind as usize][*outcome as usize],
            })).collect::<Vec<_>>(),
        })).collect();
        check()?;
        let value = json!({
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
        });
        struct CheckedWriter<'a, E, F> {
            out: Vec<u8>,
            check: &'a mut F,
            error: Option<E>,
            writes: usize,
        }
        impl<E, F: FnMut() -> Result<(), E>> std::io::Write for CheckedWriter<'_, E, F> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.writes.is_multiple_of(256) {
                    if let Err(error) = (self.check)() {
                        self.error = Some(error);
                        return Err(std::io::Error::other("cancelled"));
                    }
                }
                self.writes += 1;
                self.out.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = CheckedWriter {
            out: Vec::new(),
            check,
            error: None,
            writes: 0,
        };
        if serde_json::to_writer(&mut writer, &value).is_err() {
            return Err(writer
                .error
                .expect("only cancellation can fail this writer"));
        }
        Ok(String::from_utf8(writer.out).expect("JSON is UTF-8"))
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
        self.snapshot_details(
            width,
            false,
            Vec::new(),
            &HashMap::new(),
            std::sync::Arc::new(super::interaction_chart_selection::FrozenDetails {
                trace: VecDeque::new(),
                samples: self.recent_events(),
                catalog: Default::default(),
            }),
            &crate::worker::WorkerPermit::for_test(),
            None,
        )
        .unwrap()
    }

    /// Formatting is explicit and cold. The resulting buffer never refreshes itself.
    // The extra test-only observer never changes the production interface.
    #[cfg_attr(test, allow(clippy::too_many_arguments))]
    pub(super) fn snapshot_details(
        &self,
        width: usize,
        memory_sampling: bool,
        details: Vec<OrgNode>,
        commands: &HashMap<crate::event_trace::EventId, String>,
        frozen: std::sync::Arc<super::interaction_chart_selection::FrozenDetails>,
        permit: &crate::worker::WorkerPermit,
        #[cfg(test)] observer: Option<&SnapshotObserver>,
    ) -> Result<Snapshot, String> {
        permit.check()?;
        let mut actions = super::interaction_chart_selection::Builder::new(frozen);
        let groups = distribution_groups(&self.recent, commands, permit)?;
        let mut overview = OrgNode::new(None, "Interaction latency");
        overview.body.push(OrgBlock::Paragraph(vec![
            format!(
                "Recent interactions · {} presented / {} records · Snapshot #{} · origin → flush.",
                groups[0].values.len(),
                self.recent.len(),
                self.version
            )
            .into(),
        ]));
        overview.body.push(OrgBlock::Paragraph(vec![
            format!("Process ID {}", std::process::id()).into(),
        ]));
        if let Some((current, minimum, maximum)) = self.memory_range(permit)? {
            overview.body.push(OrgBlock::Paragraph(vec![
                format!(
                    "{} · latest {} · sample age {} ms at snapshot · min {} · max {}.",
                    super::interaction_collector::MEMORY_LABEL,
                    format_kib(current),
                    self.latest_memory_at
                        .map_or(0, |at| at.elapsed().as_millis()),
                    format_kib(minimum),
                    format_kib(maximum)
                )
                .into(),
            ]));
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
            permit,
        )?));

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
        for (index, group) in chart_groups(&groups, permit)?.iter().enumerate() {
            permit.check()?;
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
                permit,
            )?);
            let block = OrgBlock::StyledLiteral(lines);
            if index == 0 {
                overview.body.push(block);
            } else {
                distributions.body.push(block);
            }
        }

        let mut recent = OrgNode::new(None, "Recent events");
        recent.body.push(OrgBlock::Paragraph(vec![
            format!(
                "Event color · rolling percentile bands · Above 50 ms: {} (clamped).",
                self.plot_overflow()
            )
            .into(),
        ]));
        let plot = TimelinePlot::new(
            &self.recent,
            self.version,
            width.saturating_sub(16).max(1),
            permit,
            #[cfg(test)]
            observer,
        )?;
        permit.check()?;
        recent.body.push(OrgBlock::Paragraph(vec![
            if memory_sampling {
                "Idle memory sampling is on: about every 500 ms while the collector is idle."
            } else {
                "Idle memory sampling is off."
            }
            .into(),
        ]));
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
                plot.styled_lines_with_actions(Some(&mut actions), permit)?,
            ));
        } else {
            recent.body.push(OrgBlock::Example(vec![
                "No recent presented interactions.".to_owned(),
            ]));
        }
        if !self.idle_memory.is_empty() {
            recent.body.push(OrgBlock::StyledLiteral(idle_memory_strip(
                &self.idle_memory,
                width.saturating_sub(16 + IDLE_SCALE_WIDTH).max(1),
            )));
        }
        permit.check()?;
        #[cfg(test)]
        if let Some(observer) = observer {
            observer
                .row_groups
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let mut caveats = OrgNode::new(None, "Details");
        caveats.body.push(OrgBlock::Paragraph(vec![format!(
            "Frozen snapshot; {} lifetime records. Asynchronous previews have their own distribution and initiating command details; All interactions, command distributions and rolling percentiles exclude them. All interactions and rolling percentiles also exclude startup; its grey timeline point and separate distributions retain it. Other summaries and distributions use the retained presented results. Coalesced, cancelled, unchanged and failed events remain separate. Command attribution requires retained metadata for that exact event. Unknown denotes unavailable interactive-input command metadata. Independent File, Timer, Focus and Resize events have no UI command; worker publications without a proven cause are Unattributed worker. All named groups appear in the summary. Charts show the twelve slowest named command groups by p99; Other commands retains the remainder. Unnamed categories always remain separate. Hardware keypress, display paint and SSH arrival are excluded. Timeline: x positions are presented events in record order; other outcomes take none; latency is log-scaled from 10 µs to 50 ms, with values outside that range clamped. A mixed-color cell contains tied event types.", self.version
        ).into()]));
        let mut command_names = OrgNode::new(None, "Command names");
        for (index, group) in groups.iter().filter(|group| group.command).enumerate() {
            permit.check()?;
            command_names.body.push(OrgBlock::Paragraph(vec![
                format!("C{} {}", index + 1, group.name).into(),
            ]));
        }
        caveats.children = vec![counts, origins, command_names];
        overview.children.push(recent);
        let mut nodes = vec![overview, distributions, caveats];
        nodes.extend(details);
        permit.check()?;
        let mut projection = write_document("", nodes, 8192, Spacing::Blank);
        shade_duration_units(&mut projection);
        projection.actions.provider = Some(actions.finish());
        permit.check()?;
        Ok(Snapshot {
            version: self.version,
            projection,
        })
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
    permit: &crate::worker::WorkerPermit,
) -> Result<Vec<Distribution>, String> {
    let make = |name, kind, command, unnamed, members: Vec<usize>| {
        let mut values = Vec::with_capacity(members.len());
        for (position, index) in members.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            values.push(samples[*index].elapsed_us);
        }
        values.sort_unstable();
        Ok::<_, String>(Distribution {
            startup: kind == Some(Kind::Startup),
            name,
            kind,
            command,
            unnamed,
            values,
            members,
        })
    };
    let mut presented = Vec::new();
    for (index, sample) in samples.iter().enumerate() {
        if index % 256 == 0 {
            permit.check()?;
        }
        if sample.outcome == Outcome::Presented {
            presented.push(index);
        }
    }
    let mut all = Vec::new();
    for (position, index) in presented.iter().copied().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if samples[index].kind.in_all_interactions() {
            all.push(index);
        }
    }
    let mut groups = vec![make("All interactions".into(), None, false, false, all)?];
    for kind in Kind::ALL {
        let mut members = Vec::new();
        for (position, index) in presented.iter().copied().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if samples[index].kind == kind {
                members.push(index);
            }
        }
        if !members.is_empty() {
            groups.push(make(kind.name().into(), Some(kind), false, false, members)?);
        }
    }
    let mut by_command = BTreeMap::<CommandCategory, Vec<usize>>::new();
    for (position, index) in presented
        .into_iter()
        .filter(|index| samples[*index].kind != Kind::AsyncPreview)
        .enumerate()
    {
        if position % 256 == 0 {
            permit.check()?;
        }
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
            permit.check()?;
            let unnamed = !matches!(category, CommandCategory::Named(_));
            let startup = matches!(category, CommandCategory::Startup);
            let mut group = make(category.label(), None, true, unnamed, members)?;
            group.startup = startup;
            Ok(group)
        })
        .collect::<Result<_, String>>()?;
    permit.check()?;
    named.sort_by(|left, right| {
        quantile(&right.values, 99, 100)
            .cmp(&quantile(&left.values, 99, 100))
            .then_with(|| left.name.cmp(&right.name))
    });
    groups.extend(named);
    Ok(groups)
}

fn chart_groups(
    groups: &[Distribution],
    permit: &crate::worker::WorkerPermit,
) -> Result<Vec<Distribution>, String> {
    let mut charts = Vec::new();
    let mut named = 0;
    let mut others = Vec::new();
    let mut other_members = Vec::new();
    for group in groups {
        permit.check()?;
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
    Ok(charts)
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

fn summary_rows(
    groups: &[Distribution],
    width: usize,
    permit: &crate::worker::WorkerPermit,
) -> Result<Vec<StyledLine>, String> {
    permit.check()?;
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
    let header = format!(
        "{} {:>count_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$} {:>value_width$}",
        padded_label("Group"),
        "Count",
        "min",
        "p50",
        "p75",
        "p95",
        "p99",
        "max"
    );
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
        permit.check()?;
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
    Ok(rows)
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
    permit: &crate::worker::WorkerPermit,
) -> Result<Vec<StyledLine>, String> {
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
            permit.check()?;
            let mut members = Vec::new();
            for (position, index) in group.members.iter().copied().enumerate() {
                if position % 256 == 0 {
                    permit.check()?;
                }
                if builder.sample_us(index).is_some_and(|us| column(us) == x) {
                    members.push(index);
                }
            }
            *id = builder.styled_group(
                format!("{} · histogram bin {}", group.name, x + 1),
                members,
                crate::document::actions::SelectionAppearance::Foreground,
            );
        }
    }
    let mut buckets = vec![0u64; columns];
    for (position, value) in group.values.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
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
    Ok(output)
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
    fn new(
        samples: &VecDeque<Sample>,
        version: u64,
        columns: usize,
        permit: &crate::worker::WorkerPermit,
        #[cfg(test)] observer: Option<&SnapshotObserver>,
    ) -> Result<Self, String> {
        permit.check()?;
        let mut drawn = Vec::new();
        for (index, sample) in samples.iter().enumerate() {
            if index % 256 == 0 {
                permit.check()?;
            }
            if sample.outcome == Outcome::Presented {
                drawn.push(index);
            }
        }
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
            if rank % 256 == 0 {
                permit.check()?;
            }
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
        let memory_range = checked_memory_range(
            drawn.iter().map(|index| {
                let sample = &samples[*index];
                sample.memory_fresh.then_some(sample.memory_kib)
            }),
            permit,
        )?;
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
                if rank % 256 == 0 {
                    permit.check()?;
                }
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
            if rank % 256 == 0 {
                permit.check()?;
            }
            let cell = timeline_row(samples[index].elapsed_us) / 4 * columns + dot_x(rank) / 2;
            members[cursors[cell]] = index;
            cursors[cell] += 1;
        }
        let first_ordinal = version.saturating_sub(samples.len() as u64) + 1;
        let ordinal = |index: usize| first_ordinal + index as u64;
        let half_window = (columns / 12).max(2);
        let mut window = Vec::new();
        for column in 0..columns {
            permit.check()?;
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
            #[cfg(test)]
            if let Some(observer) = observer {
                observer.column(column);
            }
        }
        Ok(Self {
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
        })
    }

    /// Retained indices of the drawn events in one column: the members of
    /// every timeline cell in it and of the memory plot cells below it.
    fn column_members(&self, column: usize) -> &[usize] {
        &self.drawn[self.column_starts[column]..self.column_starts[column + 1]]
    }

    pub(super) fn lines(
        &self,
        permit: &crate::worker::WorkerPermit,
        #[cfg(test)] rows_built: Option<&std::sync::atomic::AtomicUsize>,
    ) -> Result<Vec<String>, String> {
        permit.check()?;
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
            permit.check()?;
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
            #[cfg(test)]
            if let Some(rows) = rows_built {
                rows.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // The memory plot shares the timeline's gutter and columns, so its
        // scale labels sit left of the axis and never shift the x origin.
        if let Some((low, high)) = self.memory_range {
            permit.check()?;
            lines.push(format!("       ├{}", "─".repeat(self.columns)));
            for (row, dots) in self.memory_dots.chunks(self.columns).enumerate() {
                permit.check()?;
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
        permit.check()?;
        lines.push(format!("       └{}", "─".repeat(self.columns)));
        lines.push(format!(
            "{} presented · #{} → #{}",
            self.drawn.len(),
            self.first,
            self.last
        ));
        Ok(lines)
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
        self.styled_lines_with_actions(None, &crate::worker::WorkerPermit::for_test())
            .unwrap()
    }
    fn styled_lines_with_actions(
        &self,
        mut builder: Option<&mut super::interaction_chart_selection::Builder>,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Vec<StyledLine>, String> {
        self.lines(
            permit,
            #[cfg(test)]
            None,
        )?
        .into_iter()
        .enumerate()
        .map(|(row, text)| {
            permit.check()?;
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
                    let (start, end) = (prefix + offset, prefix + offset + character.len_utf8());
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
                let reference = FRAME_REFERENCES
                    .iter()
                    .find(|reference| reference.timeline && timeline_row(reference.us) / 4 == row);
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
            Ok(StyledLine {
                actions,
                text,
                faces: spans,
            })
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
    TimelinePlot::new(
        samples,
        version,
        columns,
        &crate::worker::WorkerPermit::for_test(),
        None,
    )
    .unwrap()
    .lines(&crate::worker::WorkerPermit::for_test(), None)
    .unwrap()
}

#[cfg(test)]
mod tests;
