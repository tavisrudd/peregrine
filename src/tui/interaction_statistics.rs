//! Allocation-free interaction accounting and cold, frozen Org statistics.
use super::faces::{self, FaceId};
use crate::document::Projection;
use crate::mode::SourceFace;
use crate::org_node::{write_document, OrgBlock, OrgNode, OrgText, Spacing, StyledLine};
use serde::Serialize;
use serde_json::json;
use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(test)]
const RECENT_CAPACITY: usize = super::config::Telemetry::DEFAULT.recent_capacity;
const BUCKETS: usize = 65;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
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
    const ALL: [Self; 10] = [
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

    fn face(self) -> FaceId {
        match self {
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

#[derive(Clone, Copy)]
struct Sample {
    event_id: Option<crate::event_trace::EventId>,
    kind: Kind,
    elapsed_us: u64,
    first_response_us: Option<u64>,
    outcome: Outcome,
}

pub(crate) struct Statistics {
    version: u64,
    counts: [[u64; 7]; 10],
    presented: [u64; BUCKETS],
    first_response: [u64; BUCKETS],
    feedback_counts: [[u64; 7]; 10],
    recent: VecDeque<Sample>,
    recent_capacity: usize,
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
        })
    }

    pub(crate) fn with_capacity(recent_capacity: usize) -> Self {
        assert!(recent_capacity > 0, "recent sample retention is nonempty");
        Self {
            version: 0,
            counts: [[0; 7]; 10],
            presented: [0; BUCKETS],
            first_response: [0; BUCKETS],
            feedback_counts: [[0; 7]; 10],
            recent: VecDeque::with_capacity(recent_capacity),
            recent_capacity,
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
    pub(crate) fn record_event_with_feedback(
        &mut self,
        event_id: Option<crate::event_trace::EventId>,
        kind: Kind,
        outcome: Outcome,
        elapsed: Duration,
        first_response: Option<Duration>,
    ) {
        let elapsed_us = elapsed.as_micros().min(u64::MAX as u128) as u64;
        let first_response_us =
            first_response.map(|elapsed| elapsed.as_micros().min(u64::MAX as u128) as u64);
        self.version = self.version.saturating_add(1);
        let count = &mut self.counts[kind as usize][outcome as usize];
        *count = count.saturating_add(1);
        if outcome == Outcome::Presented {
            let count = &mut self.presented[bucket(elapsed_us)];
            *count = count.saturating_add(1);
        }
        if let Some(us) = first_response_us {
            let count = &mut self.first_response[bucket(us)];
            *count = count.saturating_add(1);
            let count = &mut self.feedback_counts[kind as usize][outcome as usize];
            *count = count.saturating_add(1);
        }
        if self.recent.len() == self.recent_capacity {
            self.recent.pop_front();
        }
        self.recent.push_back(Sample {
            event_id,
            kind,
            elapsed_us,
            first_response_us,
            outcome,
        });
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
            "schema_version": 1,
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
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self, width: usize) -> Snapshot {
        self.snapshot_details(width, Vec::new())
    }

    /// Formatting is explicit and cold. The resulting buffer never refreshes itself.
    pub(super) fn snapshot_details(&self, width: usize, details: Vec<OrgNode>) -> Snapshot {
        let mut overview = OrgNode::new(None, "Interaction latency");
        overview.body.push(OrgBlock::Paragraph(vec![
            "Frozen snapshot. Start: application-observed event origin; end: completed-result frame flush. Hardware keypress, display paint and SSH arrival are excluded.".into(),
        ]));
        overview.body.push(OrgBlock::Paragraph(vec![format!(
            "Lifetime records: {}. Recent records: {}. Recent ordinals: {}–{}.",
            self.version,
            self.recent.len(),
            if self.recent.is_empty() {
                0
            } else {
                self.version - self.recent.len() as u64 + 1
            },
            self.version,
        )
        .into()]));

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

        let mut percentiles = OrgNode::new(None, "Recent presented timings");
        percentiles.body.push(OrgBlock::Paragraph(vec![
            "Exact nearest-rank percentiles over retained presented records. Other lifecycle outcomes are excluded.".into(),
        ]));
        let mut values: Vec<u64> = self
            .recent
            .iter()
            .filter(|sample| sample.outcome == Outcome::Presented)
            .map(|sample| sample.elapsed_us)
            .collect();
        values.sort_unstable();
        let mut table: Vec<Vec<OrgText>> = vec![vec!["Metric".into(), "Latency".into()]];
        for (name, numerator, denominator) in [
            ("Min", 0, 1),
            ("p50", 50, 100),
            ("p75", 75, 100),
            ("p95", 95, 100),
            ("p99", 99, 100),
            ("Max", 1, 1),
        ] {
            table.push(vec![
                name.into(),
                quantile(&values, numerator, denominator)
                    .map_or_else(|| "—".to_owned(), format_us)
                    .into(),
            ]);
        }
        percentiles.body.push(OrgBlock::Paragraph(vec![format!(
            "Presented records: {}.",
            values.len()
        )
        .into()]));
        percentiles.body.push(OrgBlock::Table(table));

        // Labels, the count suffix and the rendered example box consume cells
        // outside the bar. Derive their budget even for extreme lifetime values.
        let label_width = self
            .presented
            .iter()
            .enumerate()
            .filter(|(_, count)| **count != 0)
            .map(|(index, _)| {
                unicode_width::UnicodeWidthStr::width(histogram_label(index).as_str())
            })
            .max()
            .unwrap_or(0)
            .max(10);
        let count_width = self
            .presented
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .to_string()
            .len();
        let columns = width
            .saturating_sub(label_width + count_width + 12)
            .clamp(1, 100);
        let mut distribution = OrgNode::new(None, "Presented distribution");
        distribution.body.push(OrgBlock::Paragraph(vec![
            "Lifetime presented latency: doubling buckets; bar length log₂(count + 1). Reference intervals: 120 FPS ≈ 8.33 ms; 60 FPS ≈ 16.67 ms; 30 FPS ≈ 33.33 ms.".into(),
        ]));
        distribution
            .body
            .push(OrgBlock::Example(histogram(&self.presented, columns)));

        let mut recent = OrgNode::new(None, "Recent presented timeline");
        recent.body.push(OrgBlock::Paragraph(vec![format!(
            "Above 50 ms: {} recent presented results, pinned to the top row. Exact latencies remain in percentiles and event details when retained.", self.plot_overflow()
        ).into()]));
        recent.body.push(OrgBlock::Paragraph(vec![
            "Presented events by ordinal; gaps retain other outcomes. Height shows latency on a fixed log scale, 4 µs–50 ms (clamped). Color identifies event type. Each Braille cell uses its dominant type; equal leaders use Mixed. Dots retain density; green background shades show rolling p50/p75/p95 bands; ┄ marks 60 FPS.".into(),
        ]));
        let plot = TimelinePlot::new(
            &self.recent,
            self.version,
            width.saturating_sub(26).clamp(1, 100),
        );
        recent
            .body
            .push(OrgBlock::StyledExample(origin_legend(&self.recent, &plot)));
        if self
            .recent
            .iter()
            .any(|sample| sample.outcome == Outcome::Presented)
        {
            recent
                .body
                .push(OrgBlock::StyledExample(plot.styled_lines()));
        } else {
            recent.body.push(OrgBlock::Example(vec![
                "No recent presented interactions.".to_owned()
            ]));
        }
        Snapshot {
            version: self.version,
            projection: write_document(
                "",
                [overview, recent, counts, origins, percentiles, distribution]
                    .into_iter()
                    .chain(details),
                8192,
                Spacing::Blank,
            ),
        }
    }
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

pub(super) fn format_us(us: u64) -> String {
    if us < 1000 {
        format!("{us} µs")
    } else if us < 1_000_000 {
        format!("{:.2} ms", us as f64 / 1000.0)
    } else {
        format!("{:.2} s", us as f64 / 1_000_000.0)
    }
}

fn histogram_label(index: usize) -> String {
    if index == 0 {
        "0 µs".to_owned()
    } else {
        format_us(1u64 << (index - 1))
    }
}

fn histogram(counts: &[u64; BUCKETS], columns: usize) -> Vec<String> {
    let maximum = counts.iter().copied().max().unwrap_or(0);
    if maximum == 0 {
        return vec!["No presented interactions recorded.".to_owned()];
    }
    let scale = (maximum as f64 + 1.0).log2();
    counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count != 0)
        .map(|(index, count)| {
            let label = histogram_label(index);
            let length =
                (((*count as f64 + 1.0).log2() / scale * columns as f64).round() as usize).max(1);
            format!("{label:>10} │{} {count}", "█".repeat(length))
        })
        .collect()
}

const TIMELINE_ROWS: usize = 16;
const TIMELINE_FLOOR_US: u64 = 4;
const TIMELINE_CEILING_US: u64 = 50_000;
const TIMELINE_FRAME_US: u64 = 16_667;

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
    pub(super) origins: [u32; 10],
    pub(super) band: TimelineBand,
    pub(super) reference: bool,
}

/// Cold, renderer-independent geometry. Cell coordinates exclude axis labels.
/// Counts and bands remain typed so generated-content styling can color them.
pub(super) struct TimelinePlot {
    pub(super) columns: usize,
    pub(super) cells: Vec<TimelineCell>,
    first: u64,
    last: u64,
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
    fn new(samples: &VecDeque<Sample>, version: u64, columns: usize) -> Self {
        let columns = columns.max(1);
        let reference_row = timeline_row(TIMELINE_FRAME_US) / 4;
        let mut cells = vec![
            TimelineCell {
                dots: 0,
                count: 0,
                origins: [0; 10],
                band: TimelineBand::None,
                reference: false
            };
            TIMELINE_ROWS * columns
        ];
        for cell in &mut cells[reference_row * columns..(reference_row + 1) * columns] {
            cell.reference = true;
        }
        let mut column_samples = vec![Vec::new(); columns];
        const BITS: [[u8; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];
        for (ordinal, sample) in samples.iter().enumerate() {
            if sample.outcome != Outcome::Presented {
                continue;
            }
            let x = ordinal * (columns * 2 - 1) / samples.len().saturating_sub(1).max(1);
            let y = timeline_row(sample.elapsed_us);
            let cell = &mut cells[(y / 4) * columns + x / 2];
            cell.dots |= BITS[x % 2][y % 4];
            cell.count = cell.count.saturating_add(1);
            let origin = &mut cell.origins[sample.kind as usize];
            *origin = origin.saturating_add(1);
            column_samples[x / 2].push(sample.elapsed_us);
        }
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
            first: if samples.is_empty() {
                0
            } else {
                version - samples.len() as u64 + 1
            },
            last: version,
        }
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut labels = vec![String::new(); TIMELINE_ROWS];
        for (us, label) in [
            (4, "4 µs"),
            (10, "10 µs"),
            (50, "50 µs"),
            (100, "100 µs"),
            (1000, "1 ms"),
            (10_000, "10 ms"),
            (50_000, "50 ms"),
        ] {
            labels[timeline_row(us) / 4] = label.into();
        }

        labels[timeline_row(TIMELINE_FRAME_US) / 4] = "60fps".into();
        let mut lines = Vec::with_capacity(TIMELINE_ROWS + 2);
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
            lines.push(format!("{:>6} │{glyphs}", labels[row]));
        }
        lines.push(format!("       └{}", "─".repeat(self.columns)));
        lines.push(format!("{} → {}", self.first, self.last));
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
    fn styled_lines(&self) -> Vec<StyledLine> {
        self.lines()
            .into_iter()
            .enumerate()
            .map(|(row, text)| {
                let mut spans = Vec::new();
                if row < TIMELINE_ROWS {
                    let prefix = text.find('│').unwrap() + '│'.len_utf8();
                    for (column, (offset, character)) in text[prefix..].char_indices().enumerate() {
                        let cell = &self.cells[row * self.columns + column];
                        let face = if cell.count != 0 {
                            Some(cell.face())
                        } else if character == '┄' || cell.band != TimelineBand::None {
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
                StyledLine { text, faces: spans }
            })
            .collect()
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
        lines.push(StyledLine { text, faces: spans });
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
    lines.push(StyledLine { text, faces: spans });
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
        assert_eq!(stats.version, 70);
        assert_eq!(stats.counts, [[1; 7]; 10]);
        assert_eq!(stats.presented.iter().sum::<u64>(), 10);
        let snapshot = stats.snapshot(54);
        assert_eq!(snapshot.version, 70);
        assert!(snapshot.projection.contains("Telemetry dropped"));
        assert!(snapshot
            .projection
            .contains("application-observed event origin"));
        assert!(snapshot.projection.contains("120 FPS"));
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
        for width in [54, 100] {
            let snapshot = stats.snapshot(width);
            let rendered = crate::render::render(&snapshot.projection, width, false);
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
                    plain_rendered.lines().any(|line| line.contains(bar.trim())),
                    "histogram bar wrapped at {width} columns: {bar:?}"
                );
            }
            assert!(
                !plain_rendered.contains('↳'),
                "chart continuation at {width} columns: {plain_rendered}"
            );
            assert!(snapshot.projection.contains("Lifetime origins"));
            assert!(snapshot.projection.contains("Recent presented timings"));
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
        assert!(old
            .projection
            .contains("No presented interactions recorded"));
        assert!(!new
            .projection
            .contains("No presented interactions recorded"));
        assert_eq!(
            timeline(&stats.recent, stats.version, 1).len(),
            TIMELINE_ROWS + 2
        );
    }

    #[test]
    fn ordinal_plot_clamps_outliers_and_preserves_nonpresented_gaps() {
        assert_eq!(timeline_row(0), TIMELINE_ROWS * 4 - 1);
        assert_eq!(timeline_row(4), timeline_row(0));
        assert_eq!(timeline_row(u64::MAX), 0);
        assert_eq!(timeline_row(50_000), 0);
        let mut stats = Statistics::default();
        stats.record(Kind::Key, Outcome::Presented, Duration::ZERO);
        stats.record(Kind::Key, Outcome::Coalesced, Duration::from_millis(1));
        stats.record(Kind::Key, Outcome::Presented, Duration::from_secs(1));
        let plot = TimelinePlot::new(&stats.recent, stats.version, 5);
        assert_eq!(plot.cells.iter().map(|cell| cell.count).sum::<u32>(), 2);
        assert_eq!(plot.cells[(TIMELINE_ROWS - 1) * 5].count, 1);
        assert_eq!(plot.cells[4].count, 1);
        assert!(plot
            .cells
            .iter()
            .enumerate()
            .filter(|(index, _)| index % 5 == 2)
            .all(|(_, cell)| cell.count == 0));
        let reference = timeline_row(TIMELINE_FRAME_US) / 4;
        assert!(plot.lines()[reference].contains("60fps"));
        assert!(plot.lines()[reference].contains("┄┄┄┄┄"));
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
            snapshot
                .projection
                .find("Recent presented timeline")
                .unwrap()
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
        assert_eq!(exported["schema_version"], 1);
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
            vec![
                OrgNode::new(None, "Trace transport"),
                OrgNode::new(None, "Slowest interaction spans"),
            ],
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
                assert_eq!(line.faces[0].face, Kind::Key.face());
            }
        }
    }
}
