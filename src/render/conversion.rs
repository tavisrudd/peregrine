//! Width-independent operations emitted by the existing inline converters.
//! Copied bytes remain source ranges; only converted values and decorations
//! occupy the value arena. No operation retains a rendered byte position.

use crate::provenance::Role;
use crate::provenance::{self, Kind, Run};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
};

/// Preserve the producer's correspondence occurrences when packing converted
/// glyph slices. A hidden start or replacement prevents joining the preceding
/// copy; otherwise adjacent copies share one placement without changing replay.
pub(super) fn push_emission_slice(output: &mut Vec<Run>, copy: Run, proof: &[Run]) {
    let merge = !copy.rendered.is_empty()
        && !proof.iter().any(|run| {
            run.kind == Kind::Replacement
                || run.kind == Kind::Hidden && run.rendered.start == copy.rendered.start
        });
    if merge {
        provenance::push(output, copy);
    } else {
        output.push(copy);
    }
}

#[cfg(test)]
mod positions;
#[cfg(test)]
pub(super) use positions::RawBoundary;
#[cfg(test)]
pub(super) use positions::{RowAuthority, SourceBoundary};

fn appearance_only(mut text: &str) -> bool {
    while !text.is_empty() {
        let Some(rest) = text.strip_prefix("\x1b[") else {
            return false;
        };
        let Some(end) = rest.find('m') else {
            return false;
        };
        if !rest[..end]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
        {
            return false;
        }
        text = &rest[end + 1..];
    }
    true
}

/// A paragraph separator follows an already admitted physical fragment.
#[derive(Clone, Copy)]
pub(super) struct ParagraphJoin {
    pub previous_source_end: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Copy(Range<usize>),
    Converted {
        source: Range<usize>,
        value: Range<usize>,
    },
    Hidden(Range<usize>),
    Decoration(Range<usize>),
    Appearance(Range<usize>),
}

#[cfg(test)]
mod tests;

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Conversion {
    operations: Vec<Operation>,
    starts: Vec<usize>,
    bytes: usize,
    values: String,
    rejected: bool,
}

impl Conversion {
    fn shifted(&self, base: usize) -> Self {
        let mut result = self.clone();
        for operation in &mut result.operations {
            match operation {
                Operation::Copy(source)
                | Operation::Hidden(source)
                | Operation::Converted { source, .. } => {
                    source.start += base;
                    source.end += base;
                }
                Operation::Decoration(_) | Operation::Appearance(_) => {}
            }
        }
        result
    }
    fn same_shift(&self, other: &Self, base: usize) -> bool {
        self.values == other.values
            && self.starts == other.starts
            && self.operations.len() == other.operations.len()
            && self
                .operations
                .iter()
                .zip(&other.operations)
                .all(|(left, right)| {
                    let same = |left: &Range<usize>, right: &Range<usize>| {
                        left.start == right.start + base && left.end == right.end + base
                    };
                    match (left, right) {
                        (Operation::Copy(left), Operation::Copy(right))
                        | (Operation::Hidden(left), Operation::Hidden(right)) => same(left, right),
                        (
                            Operation::Converted {
                                source: left,
                                value: a,
                            },
                            Operation::Converted {
                                source: right,
                                value: b,
                            },
                        ) => same(left, right) && a == b,
                        (Operation::Decoration(left), Operation::Decoration(right))
                        | (Operation::Appearance(left), Operation::Appearance(right)) => {
                            left == right
                        }
                        _ => false,
                    }
                })
    }
    pub(super) fn clear(&mut self) {
        self.operations.clear();
        self.starts.clear();
        self.bytes = 0;
        self.values.clear();
        self.rejected = false;
    }

    /// A legacy fragment failed coverage. Suppress the accumulator's authority
    /// until reset so later accepted fragments cannot slide over rejected bytes.
    pub(super) fn reject(&mut self) {
        self.clear();
        self.rejected = true;
    }

    fn push(&mut self, operation: Operation) {
        self.starts.push(self.bytes);
        self.bytes += match &operation {
            Operation::Copy(source) => source.len(),
            Operation::Converted { value, .. }
            | Operation::Decoration(value)
            | Operation::Appearance(value) => value.len(),
            Operation::Hidden(_) => 0,
        };
        self.operations.push(operation);
    }

    fn value(&mut self, text: &str) -> Range<usize> {
        let start = self.values.len();
        self.values.push_str(text);
        start..self.values.len()
    }

    pub(super) fn decoration(&mut self, text: &str) {
        if !text.is_empty() {
            let value = self.value(text);
            self.push(Operation::Decoration(value));
        }
    }

    /// Reject missing, overlapping or malformed producer coverage before mutation.
    /// Styling is explicit evidence, not a license to infer decoration from gaps.
    fn covered(text: &str, runs: &[Run], slice: &Range<usize>, source: &str, base: usize) -> bool {
        if slice.start > slice.end
            || !text.is_char_boundary(slice.start)
            || !text.is_char_boundary(slice.end)
        {
            return false;
        }
        let mut at = slice.start;
        for run in runs {
            if run.kind.has_source() {
                let Some(start) = run.source.start.checked_sub(base) else {
                    return false;
                };
                let Some(end) = run.source.end.checked_sub(base) else {
                    return false;
                };
                let Some(original) = source.get(start..end) else {
                    return false;
                };
                if run.kind == Kind::Copied && text.get(run.rendered.clone()) != Some(original) {
                    return false;
                }
            }
            if run.rendered.start > run.rendered.end
                || !text.is_char_boundary(run.rendered.start)
                || !text.is_char_boundary(run.rendered.end)
            {
                return false;
            }
            if run.kind == Kind::Appearance && !appearance_only(&text[run.rendered.clone()]) {
                return false;
            }
            if run.kind == Kind::Hidden || run.rendered.is_empty() {
                if !run.rendered.is_empty() {
                    return false;
                }
                continue;
            }
            let start = run.rendered.start.max(slice.start);
            let end = run.rendered.end.min(slice.end);
            if start >= end {
                continue;
            }
            if start != at {
                return false;
            }
            if run.kind == Kind::Copied && run.rendered.len() != run.source.len() {
                return false;
            }
            at = end;
        }
        at == slice.end
    }

    /// Validate emission in its source byte domain without retaining operations.
    pub(super) fn validates(text: &str, runs: &[Run], source: &str, base: usize) -> bool {
        Self::covered(text, runs, &(0..text.len()), source, base)
    }

    pub(super) fn validates_window(
        text: &str,
        runs: &[Run],
        window: Range<usize>,
        source: &str,
        base: usize,
    ) -> bool {
        Self::covered(text, runs, &window, source, base)
    }

    /// Grant row authority only after its complete emission proof validates.
    /// Rejection preserves output bytes and previously admitted rows.
    pub(super) fn admit_row(
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        source: &str,
        base: usize,
    ) -> bool {
        if Self::validates_window(text, &runs[first_run..], window, source, base) {
            true
        } else {
            runs.truncate(first_run);
            false
        }
    }

    /// Full emission proof is required for either output form. Production
    /// retains only source authority after admission; audits can keep all proof.
    pub(super) fn publish_row<const KEEP_CLASSIFIED: bool>(
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        source: &str,
        base: usize,
    ) -> bool {
        if !Self::admit_row(text, runs, window, first_run, source, base) {
            return false;
        }
        if !KEEP_CLASSIFIED {
            // Compact only this row. A whole-output retain per row would
            // revisit earlier proof and make preparation quadratic.
            let mut written = first_run;
            for index in first_run..runs.len() {
                if runs[index].kind.has_source() {
                    if written != index {
                        runs.swap(written, index);
                    }
                    written += 1;
                }
            }
            runs.truncate(written);
        }
        true
    }

    /// Admit completely classified converter output. Failure leaves no operations.
    pub(super) fn append(
        &mut self,
        text: &str,
        runs: &[Run],
        slice: Range<usize>,
        source: &str,
        base: usize,
    ) -> Option<Range<usize>> {
        if self.rejected || !Self::covered(text, runs, &slice, source, base) {
            return None;
        }
        Some(self.append_covered(text, runs, slice))
    }

    fn append_covered(&mut self, text: &str, runs: &[Run], slice: Range<usize>) -> Range<usize> {
        let first = self.operations.len();
        for run in runs {
            if run.kind == Kind::Hidden {
                if slice.start <= run.rendered.start && run.rendered.start <= slice.end {
                    self.push(Operation::Hidden(run.source.clone()));
                }
                continue;
            }
            let start = run.rendered.start.max(slice.start);
            let end = run.rendered.end.min(slice.end);
            if start > end
                || (start == end
                    && !(run.kind == Kind::Copied
                        && run.rendered.is_empty()
                        && slice.start <= run.rendered.start
                        && run.rendered.start <= slice.end))
            {
                continue;
            }
            match run.kind {
                Kind::Copied => self.push(Operation::Copy(run.source_slice(start..end))),
                Kind::Replacement => {
                    let value = self.value(&text[start..end]);
                    self.push(Operation::Converted {
                        source: run.source.clone(),
                        value,
                    });
                }
                Kind::Decoration(_) | Kind::Appearance => {
                    let value = self.value(&text[start..end]);
                    self.push(if run.kind == Kind::Appearance {
                        Operation::Appearance(value)
                    } else {
                        Operation::Decoration(value)
                    });
                }
                Kind::Hidden => unreachable!(),
            }
        }
        first..self.operations.len()
    }

    pub(super) fn append_paragraph(
        &mut self,
        text: &str,
        runs: &[Run],
        slice: Range<usize>,
        source: &str,
        base: usize,
        join: Option<ParagraphJoin>,
    ) -> Option<(Range<usize>, Option<Range<usize>>)> {
        if self.rejected || !Self::covered(text, runs, &slice, source, base) {
            return None;
        }
        let mut proved_gap = None;
        if let Some(join) = join {
            let next = runs
                .iter()
                .filter(|run| run.kind.has_source())
                .map(|run| run.source.start)
                .min();
            let gap = join.previous_source_end.zip(next).and_then(|(from, to)| {
                let start = from.checked_sub(base)?;
                let end = to.checked_sub(base)?;
                let whitespace = source.get(start..end)?;
                // Bound this preparation-local proof. Oversized or unsupported
                // gaps retain the existing unaddressable separator policy until
                // cancelable layout facts can prove them.
                (!whitespace.is_empty()
                    && whitespace.len() <= 4096
                    && whitespace.chars().all(char::is_whitespace))
                .then_some(from..to)
            });
            if let Some(source) = gap {
                proved_gap = Some(source.clone());
                let value = self.value(" ");
                self.push(Operation::Converted { source, value });
            } else {
                self.decoration(" ");
            }
        }
        // The caller already emitted the separator. Replay only the fragment,
        // while retaining the separator in the same conversion operation stream.
        let first = self.operations.len();
        self.hidden_edge(runs, 0..slice.start, true);
        self.append_covered(text, runs, slice.clone());
        self.hidden_edge(runs, slice.end..text.len(), false);
        Some((first..self.operations.len(), proved_gap))
    }

    fn hidden_edge(&mut self, runs: &[Run], edge: Range<usize>, leading: bool) {
        for run in runs {
            if run.kind == Kind::Hidden {
                let at = run.rendered.start;
                if (leading && edge.start <= at && at < edge.end)
                    || (!leading && edge.start < at && at <= edge.end)
                {
                    self.push(Operation::Hidden(run.source.clone()));
                }
            } else if run.kind.has_source() {
                let start = run.rendered.start.max(edge.start);
                let end = run.rendered.end.min(edge.end);
                if start < end {
                    self.push(Operation::Hidden(run.source_slice(start..end)));
                }
            }
        }
    }

    /// Emit converted bytes from source-aware operations, without rescanning
    /// the source syntax or retaining copies of its literal text.
    pub(super) fn write(&self, source: &str, operations: Range<usize>, output: &mut String) {
        self.write_at(source, 0, operations, output);
    }

    pub(super) fn write_at(
        &self,
        source: &str,
        base: usize,
        operations: Range<usize>,
        output: &mut String,
    ) {
        for operation in &self.operations[operations] {
            match operation {
                Operation::Copy(range) => {
                    output.push_str(&source[range.start - base..range.end - base])
                }
                Operation::Converted { value, .. }
                | Operation::Decoration(value)
                | Operation::Appearance(value) => {
                    output.push_str(&self.values[value.clone()]);
                }
                Operation::Hidden(_) => {}
            }
        }
    }

    /// Replay only an addressed pre-layout byte slice. The index belongs to
    /// converted values, not to any window width or final rendered rows.
    #[cfg(test)]
    pub(super) fn positions_window(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.positions_window_with::<false>(window, destination, output);
    }

    fn positions_window_with<const CLASSIFIED: bool>(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.positions_window_edges::<CLASSIFIED>(
            window.clone(),
            destination,
            output,
            &window,
            HiddenEdges::BOTH,
        );
    }

    fn positions_window_edges<const CLASSIFIED: bool>(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
        original: &Range<usize>,
        edges: HiddenEdges,
    ) {
        let first = self
            .starts
            .partition_point(|start| *start < window.start)
            .saturating_sub(1);
        for index in first..self.operations.len() {
            let at = self.starts[index];
            if at > window.end {
                break;
            }
            let (kind, source, length) = match &self.operations[index] {
                Operation::Copy(source) => (Kind::Copied, source, source.len()),
                Operation::Converted { source, value } => (Kind::Replacement, source, value.len()),
                Operation::Hidden(source) => (Kind::Hidden, source, 0),
                Operation::Decoration(value) if CLASSIFIED => {
                    (Kind::Decoration(Role::None), &(0..0), value.len())
                }
                Operation::Appearance(value) if CLASSIFIED => {
                    (Kind::Appearance, &(0..0), value.len())
                }
                Operation::Decoration(_) | Operation::Appearance(_) => continue,
            };
            if kind == Kind::Hidden {
                if window.start <= at && at <= window.end && edges.admits(at, original) {
                    provenance::hidden_if::<true>(
                        output,
                        destination + at - window.start,
                        source.clone(),
                    );
                }
                continue;
            }
            let start = at.max(window.start);
            let end = (at + length).min(window.end);
            if start > end
                || (start == end
                    && !(kind == Kind::Copied
                        && length == 0
                        && window.start <= at
                        && at <= window.end))
            {
                continue;
            }
            let source = if kind == Kind::Copied {
                source.start + start - at..source.start + end - at
            } else {
                source.clone()
            };
            provenance::push(
                output,
                Run {
                    kind,
                    rendered: destination + start - window.start..destination + end - window.start,
                    source,
                },
            );
        }
    }

    /// Empty slices can retain hidden syntax or an explicit blank anchor, but
    /// clipping a nonempty operation at its endpoint supplies no visible stop.
    fn has_boundary_proof(&self, boundary: usize, edges: HiddenEdges) -> bool {
        let first = self.starts.partition_point(|start| *start < boundary);
        self.operations[first..]
            .iter()
            .zip(&self.starts[first..])
            .take_while(|(_, start)| **start == boundary)
            .any(|(operation, _)| match operation {
                Operation::Hidden(source) => {
                    !source.is_empty() && edges.admits(boundary, &(boundary..boundary))
                }
                Operation::Copy(source) => source.is_empty(),
                _ => false,
            })
    }

    /// Endpoints represented by a wholly source-backed converted byte slice.
    fn represented_source(&self, window: Range<usize>) -> Option<Range<usize>> {
        if window.is_empty() {
            return None;
        }
        let first = self
            .starts
            .partition_point(|start| *start <= window.start)
            .saturating_sub(1);
        let mut at = window.start;
        let mut represented: Option<Range<usize>> = None;
        for index in first..self.operations.len() {
            let start = self.starts[index];
            if start >= window.end {
                break;
            }
            let (source, length, copied) = match &self.operations[index] {
                Operation::Copy(source) => (source, source.len(), true),
                Operation::Converted { source, value } => (source, value.len(), false),
                Operation::Hidden(_) => continue,
                Operation::Decoration(value) | Operation::Appearance(value) => {
                    if start + value.len() > at {
                        return None;
                    } else {
                        continue;
                    }
                }
            };
            let from = start.max(window.start);
            let to = (start + length).min(window.end);
            if from >= to {
                continue;
            }
            if from != at {
                return None;
            }
            let source = if copied {
                source.start + from - start..source.start + to - start
            } else {
                source.clone()
            };
            if let Some(previous) = represented.as_mut() {
                if source.start < previous.end {
                    return None;
                }
                previous.end = source.end;
            } else {
                represented = Some(source);
            }
            at = to;
        }
        (at == window.end).then_some(represented).flatten()
    }

    fn compose_run(&self, copy: &Run, output: &mut Vec<Run>) {
        self.compose_run_with::<false>(copy, output);
    }

    fn compose_run_with<const CLASSIFIED: bool>(&self, copy: &Run, output: &mut Vec<Run>) {
        match copy.kind {
            Kind::Copied => self.positions_window_with::<CLASSIFIED>(
                copy.source.clone(),
                copy.rendered.start,
                output,
            ),
            Kind::Decoration(_) | Kind::Appearance if CLASSIFIED => {
                provenance::push(output, copy.clone())
            }
            Kind::Replacement => {
                if let Some(source) = self.represented_source(copy.source.clone()) {
                    provenance::push(
                        output,
                        Run {
                            kind: Kind::Replacement,
                            rendered: copy.rendered.clone(),
                            source,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn compose(&self, copies: &[Run], output: &mut Vec<Run>) {
        for copy in copies {
            self.compose_run(copy, output);
        }
    }

    #[cfg(test)]
    pub(super) fn compose_window(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.compose_window_with::<false>(copies, window, destination, output);
    }

    pub(super) fn compose_window_classified(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.compose_window_with::<true>(copies, window, destination, output);
    }

    fn compose_window_with<const CLASSIFIED: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        let first = copies.partition_point(|run| run.rendered.end <= window.start);
        for copy in copies[first..]
            .iter()
            .take_while(|run| run.rendered.start < window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end {
                self.compose_run_with::<CLASSIFIED>(
                    &Run {
                        kind: copy.kind,
                        rendered: destination + start - window.start
                            ..destination + end - window.start,
                        source: copy.source_slice(start..end),
                    },
                    output,
                );
            }
        }
    }
}

/// Applicability of converter values while style bytes use the current bridge.
/// This is separate from immutable grammar facts and from window-width layout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) theme: u64,
    pub(crate) plain: bool,
    pub(crate) color: bool,
    pub(crate) markers: bool,
}

#[derive(Default)]
struct Segments {
    policy: Option<Policy>,
    entries: HashMap<(usize, usize), Arc<Conversion>>,
}

/// Canonical prepared-document cache. It owns no revision or document handle.
/// Preparation takes immutable segment leases; drawing only reads those leases.
#[derive(Default)]
pub(crate) struct Facts {
    segments: Mutex<Segments>,
}
impl Facts {
    fn intern(&self, conversion: &Conversion, base: usize, policy: Policy) -> Arc<Conversion> {
        let span = conversion
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::Copy(source)
                | Operation::Hidden(source)
                | Operation::Converted { source, .. } => {
                    Some(source.start + base..source.end + base)
                }
                Operation::Decoration(_) | Operation::Appearance(_) => None,
            })
            .fold(None, |span: Option<Range<usize>>, next| {
                Some(span.map_or(next.clone(), |span| {
                    span.start.min(next.start)..span.end.max(next.end)
                }))
            });
        let mut segments = self
            .segments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if segments.policy != Some(policy) {
            segments.entries.clear();
            segments.policy = Some(policy);
        }
        if let Some(span) = span {
            let key = (span.start, span.end);
            if let Some(existing) = segments
                .entries
                .get(&key)
                .filter(|existing| existing.same_shift(conversion, base))
            {
                return existing.clone();
            }
            let candidate = Arc::new(conversion.shifted(base));
            segments.entries.insert(key, candidate.clone());
            candidate
        } else {
            Arc::new(conversion.shifted(base))
        }
    }
}

/// Preparation-local joining decisions reference canonical conversion values.
/// They do not copy the source operation stream into each window.
#[derive(Default)]
pub(super) struct Joined {
    scratch: Conversion,
    segments: Vec<(usize, Arc<Conversion>)>,
    decorations: Vec<Range<usize>>,
    cache: Option<Arc<Facts>>,
    base: usize,
    policy: Option<Policy>,
}

/// Hidden endpoint occurrence policy; visible operations are unaffected.
#[derive(Clone, Copy)]
pub(super) struct HiddenEdges(u8);
impl HiddenEdges {
    pub(super) const BOTH: Self = Self(3);
    pub(super) const NEITHER: Self = Self(0);
    pub(super) const START: Self = Self(1);
    pub(super) const END: Self = Self(2);
    fn admits(self, at: usize, window: &Range<usize>) -> bool {
        (at != window.start || self.0 & Self::START.0 != 0)
            && (at != window.end || self.0 & Self::END.0 != 0)
    }
    fn clipped(self, original: &Range<usize>, piece: &Range<usize>) -> Self {
        Self(
            (if piece.start == original.start {
                self.0 & Self::START.0
            } else {
                1
            }) | (if piece.end == original.end {
                self.0 & Self::END.0
            } else {
                2
            }),
        )
    }
}

#[derive(Clone)]
struct Placement {
    kind: Kind,
    hidden_edges: HiddenEdges,
    rendered: Range<usize>,
    converted: Range<usize>,
    segment: Arc<Conversion>,
    base: usize,
}

/// Width-dependent copies of immutable converter slices. Source operations
/// remain in the canonical owner; a row replay reads no parser or cache lock.
#[derive(Clone, Copy)]
pub(super) struct Checkpoint {
    placements: usize,
    rows: usize,
}

#[derive(Clone)]
struct RowRecipe {
    rendered: Range<usize>,
    placements: Range<usize>,
}

#[derive(Clone, Default)]
pub(super) struct Layout {
    #[cfg(test)]
    positions: positions::Index,
    placements: Vec<Placement>,
    // Only rows emitted through canonical leases are registered. Missing rows
    // remain unproved; the complete producer map is still the production owner.
    rows: Vec<RowRecipe>,
}
impl Layout {
    pub(super) fn share_capacity(&mut self, other: &mut Self) {
        #[cfg(test)]
        self.positions.share_capacity(&mut other.positions);
        let placements = self.placements.capacity().max(other.placements.capacity());
        self.placements
            .reserve_exact(placements.saturating_sub(self.placements.len()));
        other
            .placements
            .reserve_exact(placements.saturating_sub(other.placements.len()));
        let rows = self.rows.capacity().max(other.rows.capacity());
        self.rows
            .reserve_exact(rows.saturating_sub(self.rows.len()));
        other
            .rows
            .reserve_exact(rows.saturating_sub(other.rows.len()));
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            placements: self.placements.len(),
            rows: self.rows.len(),
        }
    }

    pub(super) fn rollback(&mut self, checkpoint: Checkpoint) {
        #[cfg(test)]
        self.positions.invalidate();
        self.placements.truncate(checkpoint.placements);
        self.rows.truncate(checkpoint.rows);
    }

    pub(super) fn register_row(&mut self, window: Range<usize>, first: usize) -> usize {
        #[cfg(test)]
        self.positions.invalidate();
        let index = self.rows.len();
        self.rows.push(RowRecipe {
            rendered: window,
            placements: first..self.placements.len(),
        });
        index
    }

    /// Register a locally validated row without admitting source-bearing rows
    /// whose producer did not acquire a canonical lease.
    pub(super) fn register_since(
        &mut self,
        window: Range<usize>,
        checkpoint: Checkpoint,
        source_bearing: bool,
    ) {
        if self.placements.len() > checkpoint.placements || !source_bearing {
            self.register_row(window, checkpoint.placements);
        }
    }

    /// Transfer exactly one admitted local row. Zero-width anchors belong to
    /// its recorded placement range, rather than a neighboring byte window.
    pub(super) fn transfer_window(
        &mut self,
        local: &Self,
        window: Range<usize>,
        destination: usize,
    ) -> bool {
        #[cfg(test)]
        self.positions.invalidate();
        let index = local
            .rows
            .partition_point(|row| row.rendered.start < window.start);
        let Some(row) = local.rows.get(index).filter(|row| row.rendered == window) else {
            return false;
        };
        for piece in &local.placements[row.placements.clone()] {
            self.placements.push(Placement {
                kind: piece.kind,
                hidden_edges: piece.hidden_edges,
                rendered: destination + piece.rendered.start - window.start
                    ..destination + piece.rendered.end - window.start,
                converted: piece.converted.clone(),
                segment: piece.segment.clone(),
                base: piece.base,
            });
        }
        true
    }

    /// Address an actual producer row range. Missing ranges (including title
    /// insertion and unsupported producers) never borrow a neighboring recipe.
    #[cfg(test)]
    pub(super) fn replay_window(&self, window: Range<usize>, output: &mut Vec<Run>) -> bool {
        let row = self
            .rows
            .partition_point(|row| row.rendered.start < window.start);
        let Some(recipe) = self.rows.get(row).filter(|row| row.rendered == window) else {
            return false;
        };
        self.replay(&self.placements[recipe.placements.clone()], window, output);
        true
    }

    #[cfg(test)]
    pub(super) fn has_disjoint_rows(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.rendered.start < row.rendered.end)
            && self
                .rows
                .windows(2)
                .all(|rows| rows[0].rendered.end <= rows[1].rendered.start)
    }

    #[cfg(test)]
    pub(super) fn replay_row(&self, row: usize, output: &mut Vec<Run>) {
        let recipe = &self.rows[row];
        self.replay(
            &self.placements[recipe.placements.clone()],
            recipe.rendered.clone(),
            output,
        );
    }

    pub(super) fn trim(&mut self, end: usize) {
        #[cfg(test)]
        self.positions.invalidate();
        // Sparse directory entries do not own every valid partial placement.
        // Clip output bounds independently, preserving unproved-row suffixes.
        let retained = self
            .placements
            .partition_point(|piece| piece.rendered.start < end);
        self.placements.truncate(retained);
        for piece in &mut self.placements {
            if piece.rendered.end > end {
                piece.hidden_edges.0 |= 2;
            }
            piece.rendered.end = piece.rendered.end.min(end);
            if piece.kind == Kind::Copied {
                piece.converted.end = piece.converted.start + piece.rendered.len();
            }
        }
        self.rows.retain(|row| row.rendered.start < end);
        for row in &mut self.rows {
            row.rendered.end = row.rendered.end.min(end);
            row.placements.start = row.placements.start.min(retained);
            row.placements.end = row.placements.end.min(retained);
        }
    }

    #[cfg(test)]
    pub(super) fn admit_row(
        &mut self,
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        checkpoint: Checkpoint,
        source: &str,
    ) -> bool {
        self.publish_row::<true>(text, runs, window, first_run, checkpoint, source)
    }

    pub(super) fn publish_row<const KEEP_CLASSIFIED: bool>(
        &mut self,
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        checkpoint: Checkpoint,
        source: &str,
    ) -> bool {
        if Conversion::publish_row::<KEEP_CLASSIFIED>(
            text,
            runs,
            window.clone(),
            first_run,
            source,
            0,
        ) {
            if self.placements.len() > checkpoint.placements
                || !runs[first_run..].iter().any(|run| run.kind.has_source())
            {
                self.register_row(window, checkpoint.placements);
            }
            true
        } else {
            self.rollback(checkpoint);
            false
        }
    }
    #[cfg(test)]
    pub(super) fn shift(&mut self, bytes: usize) {
        #[cfg(test)]
        self.positions.invalidate();
        for row in &mut self.rows {
            row.rendered.start += bytes;
            row.rendered.end += bytes;
        }
        for piece in &mut self.placements {
            piece.rendered.start += bytes;
            piece.rendered.end += bytes;
        }
    }
    pub(super) fn clear(&mut self) {
        #[cfg(test)]
        self.positions.invalidate();
        self.placements.clear();
        self.rows.clear();
    }
    #[cfg(test)]
    pub(super) fn positions_window(&self, window: Range<usize>, output: &mut Vec<Run>) {
        self.positions_since(0, window, output);
    }
    pub(super) fn positions_since(
        &self,
        first: usize,
        window: Range<usize>,
        output: &mut Vec<Run>,
    ) {
        let first = first.max(
            self.placements
                .partition_point(|piece| piece.rendered.end < window.start),
        );
        self.replay(&self.placements[first..], window, output);
    }
    fn replay(&self, pieces: &[Placement], window: Range<usize>, output: &mut Vec<Run>) {
        for piece in pieces
            .iter()
            .take_while(|piece| piece.rendered.start <= window.end)
        {
            let start = piece.rendered.start.max(window.start);
            let end = piece.rendered.end.min(window.end);
            if start > end {
                continue;
            }
            let first = output.len();
            if piece.kind == Kind::Replacement {
                if start == end {
                    continue;
                }
                piece.segment.compose_run(
                    &Run {
                        kind: Kind::Replacement,
                        rendered: start..end,
                        source: piece.converted.clone(),
                    },
                    output,
                );
            } else {
                let from = piece.converted.start + start - piece.rendered.start;
                let to = piece.converted.start + end - piece.rendered.start;
                piece.segment.positions_window_edges::<false>(
                    from..to,
                    start,
                    output,
                    &piece.converted,
                    piece.hidden_edges,
                );
            }
            for run in &mut output[first..] {
                run.source.start -= piece.base;
                run.source.end -= piece.base;
            }
        }
    }
}
impl Joined {
    /// Layout emits indentation and row separators before converting content.
    /// Record that explicit chrome locally, never as canonical source facts.
    pub(super) fn decoration(&mut self, range: Range<usize>) {
        if self.enabled() && !range.is_empty() {
            self.decorations.push(range);
        }
    }

    /// Converted bytes need an admitted lease or explicitly emitted layout
    /// decoration. A rejected fragment's gap cannot become a proved recipe;
    /// decoration never supplies replacement source authority.
    pub(super) fn covers_window(&self, copies: &[Run], window: Range<usize>) -> bool {
        let first = copies.partition_point(|copy| copy.rendered.end < window.start);
        copies[first..]
            .iter()
            .take_while(|copy| copy.rendered.start <= window.end)
            .all(|copy| {
                if !copy.kind.has_source() {
                    return true;
                }
                let start = copy.rendered.start.max(window.start);
                let end = copy.rendered.end.min(window.end);
                if start > end || (start == end && !copy.rendered.is_empty()) {
                    return true;
                }
                let source = copy.source_slice(start..end);
                let first = self
                    .segments
                    .partition_point(|(start, segment)| *start + segment.bytes < source.start);
                if copy.kind == Kind::Replacement {
                    return self.segments[first..]
                        .iter()
                        .take_while(|(start, _)| *start <= source.start)
                        .any(|(start, segment)| {
                            source.end <= *start + segment.bytes
                                && segment
                                    .represented_source(source.start - start..source.end - start)
                                    .is_some()
                        });
                }
                let mut segment = first;
                let mut decoration = self
                    .decorations
                    .partition_point(|range| range.end < source.start);
                let mut covered = source.start;
                loop {
                    let mut next = covered;
                    while let Some((start, value)) = self
                        .segments
                        .get(segment)
                        .filter(|(start, _)| *start <= covered)
                    {
                        next = next.max(*start + value.bytes);
                        segment += 1;
                    }
                    while let Some(range) = self
                        .decorations
                        .get(decoration)
                        .filter(|range| range.start <= covered)
                    {
                        next = next.max(range.end);
                        decoration += 1;
                    }
                    if next >= source.end {
                        return next > covered || segment > first;
                    }
                    if next == covered {
                        return false;
                    }
                    covered = next;
                }
            })
    }

    pub(super) fn admit(&mut self, conversion: &Conversion, start: usize) -> Arc<Conversion> {
        let segment = self
            .cache
            .as_ref()
            .expect("canonical converter cache")
            .intern(
                conversion,
                self.base,
                self.policy.expect("converter policy"),
            );
        self.segments.push((start, segment.clone()));
        segment
    }
    pub(super) fn compose_window_classified(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        let first = copies.partition_point(|run| run.rendered.end <= window.start);
        for copy in copies[first..]
            .iter()
            .take_while(|run| run.rendered.start < window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start >= end {
                continue;
            }
            let clipped = Run {
                kind: copy.kind,
                rendered: destination + start - window.start..destination + end - window.start,
                source: copy.source_slice(start..end),
            };
            if !clipped.kind.has_source() {
                provenance::push(output, clipped);
                continue;
            }
            if clipped.kind == Kind::Replacement {
                // A transformed span must belong wholly to one immutable
                // lease. Its displayed extent need not equal its input bytes.
                let at = self
                    .segments
                    .partition_point(|(start, _)| *start <= clipped.source.start)
                    .saturating_sub(1);
                if let Some((offset, segment)) =
                    self.segments.get(at).filter(|(offset, segment)| {
                        *offset <= clipped.source.start
                            && clipped.source.end <= *offset + segment.bytes
                    })
                {
                    let first = output.len();
                    segment.compose_run_with::<true>(
                        &Run {
                            kind: Kind::Replacement,
                            rendered: clipped.rendered,
                            source: clipped.source.start - offset..clipped.source.end - offset,
                        },
                        output,
                    );
                    for run in &mut output[first..] {
                        if run.kind.has_source() {
                            run.source.start -= self.base;
                            run.source.end -= self.base;
                        }
                    }
                }
                continue;
            }
            let begin = self
                .segments
                .partition_point(|(start, segment)| *start + segment.bytes < clipped.source.start);
            for (offset, segment) in self.segments[begin..]
                .iter()
                .take_while(|(start, _)| *start <= clipped.source.end)
            {
                let from = clipped.source.start.max(*offset);
                let to = clipped.source.end.min(*offset + segment.bytes);
                if from > to {
                    continue;
                }
                let first = output.len();
                segment.compose_run_with::<true>(
                    &Run {
                        kind: clipped.kind,
                        rendered: clipped.rendered.start + from - clipped.source.start
                            ..clipped.rendered.start + to - clipped.source.start,
                        source: from - offset..to - offset,
                    },
                    output,
                );
                for run in &mut output[first..] {
                    if run.kind.has_source() {
                        run.source.start -= self.base;
                        run.source.end -= self.base;
                    }
                }
            }
        }
    }
    pub(super) fn capture_window(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
    ) -> usize {
        self.capture_window_with::<false>(copies, window, destination, layout)
    }

    /// Some producers compose touching wrapped-row endpoints inclusively.
    /// Endpoint-only slices replay hidden operations, never a nonempty copy or
    /// replacement as a new visible stop. Explicit empty copied proofs remain
    /// distinct and are retained by the default policy as well.
    pub(super) fn capture_window_with<const ENDPOINTS: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
    ) -> usize {
        self.capture_window_edges::<ENDPOINTS>(
            copies,
            window,
            destination,
            layout,
            HiddenEdges::BOTH,
        )
    }

    pub(super) fn capture_window_edges<const ENDPOINTS: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
        edges: HiddenEdges,
    ) -> usize {
        let first = layout.placements.len();
        let begin = copies.partition_point(|copy| copy.rendered.end < window.start);
        for copy in copies[begin..]
            .iter()
            .filter(|copy| matches!(copy.kind, Kind::Copied | Kind::Replacement))
            .take_while(|copy| copy.rendered.start <= window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end
                || (ENDPOINTS && copy.kind == Kind::Copied && start == end)
                || (copy.rendered.is_empty()
                    && start == end
                    && start >= window.start
                    && start <= window.end)
            {
                self.capture_edges(
                    &[Run {
                        kind: copy.kind,
                        source: copy.source_slice(start..end),
                        rendered: destination + start - window.start
                            ..destination + end - window.start,
                    }],
                    layout,
                    edges.clipped(&window, &(start..end)),
                );
            }
        }
        first
    }
    pub(super) fn enabled(&self) -> bool {
        self.cache.is_some()
    }
    pub(super) fn capture(&self, copies: &[Run], layout: &mut Layout) -> usize {
        self.capture_edges(copies, layout, HiddenEdges::BOTH)
    }
    pub(super) fn capture_edges(
        &self,
        copies: &[Run],
        layout: &mut Layout,
        edges: HiddenEdges,
    ) -> usize {
        #[cfg(test)]
        layout.positions.invalidate();
        let first_placement = layout.placements.len();
        for copy in copies
            .iter()
            .filter(|copy| matches!(copy.kind, Kind::Copied | Kind::Replacement))
        {
            if copy.kind == Kind::Replacement {
                let at = self
                    .segments
                    .partition_point(|(start, _)| *start <= copy.source.start)
                    .saturating_sub(1);
                if let Some((start, segment)) = self.segments.get(at).filter(|(start, segment)| {
                    *start <= copy.source.start && copy.source.end <= *start + segment.bytes
                }) {
                    let converted = copy.source.start - start..copy.source.end - start;
                    if segment.represented_source(converted.clone()).is_some() {
                        layout.placements.push(Placement {
                            kind: Kind::Replacement,
                            hidden_edges: edges,
                            rendered: copy.rendered.clone(),
                            converted,
                            segment: segment.clone(),
                            base: self.base,
                        });
                    }
                }
                continue;
            }
            let first = self
                .segments
                .partition_point(|(start, segment)| *start + segment.bytes < copy.source.start);
            for (start, segment) in self.segments[first..]
                .iter()
                .take_while(|(start, _)| *start <= copy.source.end)
            {
                let from = copy.source.start.max(*start);
                let to = copy.source.end.min(*start + segment.bytes);
                let piece_edges = edges.clipped(&copy.source, &(from..to));
                if from > to
                    || (from == to && !segment.has_boundary_proof(from - start, piece_edges))
                {
                    continue;
                }
                let destination = copy.rendered.start + from - copy.source.start;
                layout.placements.push(Placement {
                    kind: Kind::Copied,
                    hidden_edges: piece_edges,
                    rendered: destination..destination + to - from,
                    converted: from - start..to - start,
                    segment: segment.clone(),
                    base: self.base,
                });
            }
        }
        first_placement
    }
    pub(super) fn configure(&mut self, cache: Option<Arc<Facts>>, base: usize, policy: Policy) {
        self.cache = cache;
        self.base = base;
        self.policy = Some(policy);
    }
    pub(super) fn clear(&mut self) {
        self.scratch.clear();
        self.segments.clear();
        self.decorations.clear();
    }
    /// Admit producer proof in its pre-wrap byte domain. The caller has flushed
    /// paragraph scratch; known leading layout decoration is not lease identity.
    pub(super) fn admit_fragment(
        &mut self,
        text: &str,
        runs: &[Run],
        source: &str,
        prefix: usize,
    ) -> bool {
        self.admit_fragment_at(text, runs, source, 0, prefix)
    }

    /// Physical producer slices retain section-local source coordinates. The
    /// canonical section base is applied only by interning, not validation.
    pub(super) fn admit_fragment_at(
        &mut self,
        text: &str,
        runs: &[Run],
        source: &str,
        source_base: usize,
        prefix: usize,
    ) -> bool {
        self.clear();
        if !Conversion::validates(text, runs, source, source_base)
            || !text.is_char_boundary(prefix)
            || runs.iter().any(|run| {
                run.kind.has_source() && !run.rendered.is_empty() && run.rendered.start < prefix
            })
        {
            return false;
        }
        if !self.enabled() {
            return true;
        }
        self.scratch.hidden_edge(runs, 0..prefix, true);
        self.scratch.append_covered(text, runs, prefix..text.len());
        // Source-free chrome needs no immutable lease. The row publisher can
        // register its explicit decoration proof without allocating an empty
        // canonical conversion on every relayout.
        if self.scratch.operations.iter().all(|operation| {
            matches!(
                operation,
                Operation::Decoration(_) | Operation::Appearance(_)
            )
        }) {
            return true;
        }
        let segment = self.cache.as_ref().expect("enabled facts").intern(
            &self.scratch,
            self.base,
            self.policy.expect("converter policy"),
        );
        self.segments.push((prefix, segment));
        if prefix > 0 {
            self.decorations.push(0..prefix);
        }
        true
    }

    pub(super) fn append(
        &mut self,
        text: &str,
        source: &str,
        runs: &[Run],
        slice: Range<usize>,
        output: &mut String,
        join: Option<ParagraphJoin>,
    ) -> Option<Option<Range<usize>>> {
        self.scratch.clear();
        let Some((operations, gap)) =
            self.scratch
                .append_paragraph(text, runs, slice.clone(), source, 0, join)
        else {
            // Legacy producers remain visible, but cannot acquire canonical
            // conversion authority from incomplete classification.
            output.push_str(&text[slice]);
            return None;
        };
        if let Some(cache) = &self.cache {
            let conversion = cache.intern(
                &self.scratch,
                self.base,
                self.policy.expect("configured converter policy"),
            );
            let start = output.len() - usize::from(join.is_some());
            conversion.write_at(source, self.base, operations, output);
            self.segments.push((start, conversion));
        } else {
            self.scratch.write(source, operations, output);
        }
        Some(gap)
    }
}
