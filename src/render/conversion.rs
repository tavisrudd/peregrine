//! Width-independent operations emitted by the existing inline converters.
//! Copied bytes remain source ranges; only converted values and decorations
//! occupy the value arena. No operation retains a rendered byte position.

use super::provenance::{self, Kind, Run};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
};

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
mod tests {
    use super::*;
    use crate::{folds::Folds, render};

    #[test]
    fn canonical_segments_share_section_values_and_expire_old_policy() {
        let policy = Policy {
            theme: 1,
            plain: false,
            color: true,
            markers: false,
        };
        let facts = Facts::default();
        let mut section = Conversion::default();
        section.push(Operation::Copy(0..4));
        section.decoration("!");
        let from_section = facts.intern(&section, 12, policy);
        let whole = section.shifted(12);
        let from_whole = facts.intern(&whole, 0, policy);
        assert!(Arc::ptr_eq(&from_section, &from_whole));
        let mut text = String::new();
        from_section.write_at("word", 12, 0..2, &mut text);
        assert_eq!(text, "word!");
        let mut positions = Vec::new();
        from_section.positions_window(1..3, 0, &mut positions);
        assert_eq!(positions[0].source, 13..15);
        let old = Arc::downgrade(&from_section);
        let changed = facts.intern(&section, 12, Policy { theme: 2, ..policy });
        assert!(!Arc::ptr_eq(&from_section, &changed));
        assert_eq!(facts.segments.lock().unwrap().entries.len(), 1);
        drop(from_section);
        drop(from_whole);
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn generated_inline_classification_rejects_missing_producer_proof() {
        let fragments = [
            "plain 漢字 a\u{301}",
            "*bold /nested/*",
            "[[file:x][long *label*]]",
            "<<anchor>>",
            "\\alpha x_{12}",
            "\\(x\\label{math}\\)",
            "tab\there",
            "",
        ];
        for left in fragments {
            for right in fragments {
                let source = format!("prefix {left} middle {right} suffix");
                let structure = render::visible_source(&source, &Folds::new(), true);
                for color in [false, true] {
                    for hidden in [false, true] {
                        let mut markup = structure.markup();
                        markup.hide_markers = hidden;
                        let mut runs = Vec::new();
                        let text = render::inline_text_mapped::<true>(
                            &source,
                            0,
                            markup,
                            color,
                            &render::StableHashMap::default(),
                            "",
                            (&mut Vec::new(), &mut runs),
                        );
                        let mut conversion = Conversion::default();
                        let operations = conversion.append(&text, &runs, 0..text.len(), &source, 0)
                            .unwrap_or_else(|| panic!("unclassified output: {source:?}, color {color}, hidden {hidden}"));
                        let mut replay = String::new();
                        conversion.write(&source, operations, &mut replay);
                        assert_eq!(replay, text);
                        let before = conversion.clone();
                        for removed in 0..runs.len() {
                            if runs[removed].rendered.is_empty() {
                                continue;
                            }
                            let mut incomplete = runs.clone();
                            incomplete.remove(removed);
                            assert!(conversion
                                .append(&text, &incomplete, 0..text.len(), &source, 0)
                                .is_none());
                            assert!(conversion == before, "rejection must be transactional");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rejected_accumulator_cannot_shift_later_authority() {
        let source = "firstlast";
        let first = Run {
            kind: Kind::Copied,
            rendered: 0..5,
            source: 0..5,
        };
        let last = Run {
            kind: Kind::Copied,
            rendered: 0..4,
            source: 5..9,
        };
        let mut conversion = Conversion::default();
        assert!(conversion
            .append("first", &[first], 0..5, source, 0)
            .is_some());
        assert!(conversion.append("missing", &[], 0..7, source, 0).is_none());
        conversion.reject();
        assert!(conversion
            .append("last", std::slice::from_ref(&last), 0..4, source, 0)
            .is_none());
        let mut authority = Vec::new();
        conversion.positions_window(0..20, 0, &mut authority);
        assert!(authority.is_empty());
        conversion.clear();
        assert!(conversion
            .append("last", &[last], 0..4, source, 0)
            .is_some());
    }

    #[test]
    fn false_copy_or_appearance_classification_is_rejected() {
        let mut conversion = Conversion::default();
        for run in [
            Run {
                kind: Kind::Copied,
                rendered: 0..4,
                source: 0..4,
            },
            Run {
                kind: Kind::Appearance,
                rendered: 0..4,
                source: 0..0,
            },
            Run {
                kind: Kind::Replacement,
                rendered: 0..4,
                source: 1..99,
            },
        ] {
            assert!(conversion
                .append("text", &[run], 0..4, "other", 0)
                .is_none());
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!Conversion::covered("text", &[], &(0..4), "text", 0));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn converter_operations_preserve_bytes_and_slice_boundaries() {
        let source = "漢字 *marked* [[file:other.org][long label]] \\alpha and x_{12}.";
        let structure = render::visible_source(source, &Folds::new(), true);
        for color in [false, true] {
            for hidden in [false, true] {
                let mut markup = structure.markup();
                markup.hide_markers = hidden;
                let mut original_runs = Vec::new();
                let text = render::inline_text_mapped::<true>(
                    source,
                    0,
                    markup,
                    color,
                    &render::StableHashMap::default(),
                    "",
                    (&mut Vec::new(), &mut original_runs),
                );
                let mut conversion = Conversion::default();
                let operations = conversion
                    .append(&text, &original_runs, 0..text.len(), source, 0)
                    .expect("classified inline output");
                let mut replayed = String::new();
                conversion.write(source, operations, &mut replayed);
                assert_eq!(replayed, text);
                // Every legal byte boundary exercises sliced replacements,
                // omitted delimiters and copied Unicode without parsing again.
                for start in (0..=text.len()).filter(|at| text.is_char_boundary(*at)) {
                    let mut expected = Vec::new();
                    provenance::compose(
                        &mut expected,
                        &[Run {
                            kind: Kind::Copied,
                            rendered: 0..text.len() - start,
                            source: start..text.len(),
                        }],
                        &original_runs,
                    );
                    expected.retain(|run| run.kind.has_source());
                    let mut actual = Vec::new();
                    conversion.positions_window(start..text.len(), 0, &mut actual);
                    assert_eq!(
                        actual, expected,
                        "start {start}, hidden {hidden}, color {color}"
                    );
                }
            }
        }
    }
}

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
            if start >= end {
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
                Kind::Decoration | Kind::Appearance => {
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

    /// Paragraph whitespace is omitted presentation, with source authority
    /// supplied by the inline converter rather than recovered from text.
    pub(super) fn append_trimmed(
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
        let first = self.operations.len();
        self.hidden_edge(runs, 0..slice.start, true);
        self.append_covered(text, runs, slice.clone());
        self.hidden_edge(runs, slice.end..text.len(), false);
        Some(first..self.operations.len())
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
    pub(super) fn positions_window(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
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
                Operation::Decoration(_) | Operation::Appearance(_) => continue,
            };
            if kind == Kind::Hidden {
                if window.start <= at && at <= window.end {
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
            if start >= end {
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

    pub(super) fn compose(&self, copies: &[Run], output: &mut Vec<Run>) {
        for copy in copies {
            debug_assert_eq!(copy.kind, Kind::Copied);
            self.positions_window(copy.source.clone(), copy.rendered.start, output);
        }
    }

    pub(super) fn compose_window(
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
            debug_assert_eq!(copy.kind, Kind::Copied);
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end {
                self.positions_window(
                    copy.source_slice(start..end),
                    destination + start - window.start,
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
    cache: Option<Arc<Facts>>,
    base: usize,
    policy: Option<Policy>,
}

struct Placement {
    rendered: Range<usize>,
    converted: Range<usize>,
    segment: Arc<Conversion>,
    base: usize,
}

/// Width-dependent copies of immutable converter slices. Source operations
/// remain in the canonical owner; a row replay reads no parser or cache lock.
#[derive(Default)]
pub(super) struct Layout {
    placements: Vec<Placement>,
}
impl Layout {
    pub(super) fn shift(&mut self, bytes: usize) {
        for piece in &mut self.placements {
            piece.rendered.start += bytes;
            piece.rendered.end += bytes;
        }
    }
    pub(super) fn clear(&mut self) {
        self.placements.clear();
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
        for piece in self.placements[first..]
            .iter()
            .take_while(|piece| piece.rendered.start <= window.end)
        {
            let start = piece.rendered.start.max(window.start);
            let end = piece.rendered.end.min(window.end);
            if start > end {
                continue;
            }
            let from = piece.converted.start + start - piece.rendered.start;
            let to = piece.converted.start + end - piece.rendered.start;
            let first = output.len();
            piece.segment.positions_window(from..to, start, output);
            for run in &mut output[first..] {
                run.source.start -= piece.base;
                run.source.end -= piece.base;
            }
        }
    }
}
impl Joined {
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
    pub(super) fn capture_window(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
    ) -> usize {
        let first = layout.placements.len();
        let begin = copies.partition_point(|copy| copy.rendered.end <= window.start);
        for copy in copies[begin..]
            .iter()
            .take_while(|copy| copy.rendered.start < window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end {
                self.capture(
                    &[Run {
                        kind: Kind::Copied,
                        source: copy.source_slice(start..end),
                        rendered: destination + start - window.start
                            ..destination + end - window.start,
                    }],
                    layout,
                );
            }
        }
        first
    }
    pub(super) fn enabled(&self) -> bool {
        self.cache.is_some()
    }
    pub(super) fn capture(&self, copies: &[Run], layout: &mut Layout) -> usize {
        let first_placement = layout.placements.len();
        for copy in copies {
            debug_assert_eq!(copy.kind, Kind::Copied);
            let first = self
                .segments
                .partition_point(|(start, segment)| *start + segment.bytes < copy.source.start);
            for (start, segment) in self.segments[first..]
                .iter()
                .take_while(|(start, _)| *start <= copy.source.end)
            {
                let from = copy.source.start.max(*start);
                let to = copy.source.end.min(*start + segment.bytes);
                if from > to {
                    continue;
                }
                let destination = copy.rendered.start + from - copy.source.start;
                layout.placements.push(Placement {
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
    }
    pub(super) fn append(
        &mut self,
        text: &str,
        source: &str,
        runs: &[Run],
        slice: Range<usize>,
        output: &mut String,
    ) {
        self.scratch.clear();
        let Some(operations) = self
            .scratch
            .append_trimmed(text, runs, slice.clone(), source, 0)
        else {
            // Legacy producers remain visible, but cannot acquire canonical
            // conversion authority from incomplete classification.
            output.push_str(&text[slice]);
            return;
        };
        if let Some(cache) = &self.cache {
            let conversion = cache.intern(
                &self.scratch,
                self.base,
                self.policy.expect("configured converter policy"),
            );
            let start = output.len();
            conversion.write_at(source, self.base, operations, output);
            self.segments.push((start, conversion));
        } else {
            self.scratch.write(source, operations, output);
        }
    }
}
