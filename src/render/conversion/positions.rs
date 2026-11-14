//! Cold reference indexes over admitted placement occurrences. Geometry and
//! source ranges are derived from their owners, never retained as another map.

use super::{Kind, Layout, Operation};
use crate::document::Affinity;
use std::ops::Range;

#[derive(Clone, Copy)]
struct Occurrence {
    placement: usize,
    row: usize,
    first: usize,
    last: usize,
}

#[derive(Clone, Copy)]
struct Visible {
    occurrence: usize,
    // An explicit copied empty anchor needs no nonempty plain segment.
    segment: usize,
}
const BLANK: usize = usize::MAX;

struct Resolved {
    kind: Kind,
    source: Range<usize>,
    rendered: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) struct RawBoundary {
    pub kind: Kind,
    pub source: usize,
    pub rendered: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) struct SourceBoundary {
    pub byte: usize,
    pub affinity: Affinity,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) enum RowAuthority {
    Unavailable,
    SourceFree,
    HiddenOnly,
    Visible,
}

#[derive(Clone, Default)]
pub(super) struct Index {
    ready: bool,
    occurrences: Vec<Occurrence>,
    rows: Vec<Range<usize>>,
    raw_ends: Vec<usize>,
    source_order: Vec<usize>,
    visible: Vec<Visible>,
    boundaries: Vec<usize>,
    copies: Vec<(usize, usize)>,
    replacements: Vec<usize>,
    row_visible: Vec<Option<(usize, usize)>>,
    row_has_visible: Vec<bool>,
    row_replacement_ranges: Vec<Range<usize>>,
    row_replacements_start: Vec<usize>,
    row_replacements_end: Vec<usize>,
    #[cfg(test)]
    enumerated: usize,
}

impl Index {
    pub(super) fn invalidate(&mut self) {
        self.ready = false;
    }

    pub(super) fn share_capacity(&mut self, other: &mut Self) {
        fn share<T>(a: &mut Vec<T>, b: &mut Vec<T>) {
            let capacity = a.capacity().max(b.capacity());
            a.reserve_exact(capacity.saturating_sub(a.len()));
            b.reserve_exact(capacity.saturating_sub(b.len()));
        }
        share(&mut self.occurrences, &mut other.occurrences);
        share(&mut self.rows, &mut other.rows);
        share(&mut self.raw_ends, &mut other.raw_ends);
        share(&mut self.source_order, &mut other.source_order);
        share(&mut self.visible, &mut other.visible);
        share(&mut self.boundaries, &mut other.boundaries);
        share(&mut self.copies, &mut other.copies);
        share(&mut self.replacements, &mut other.replacements);
        share(&mut self.row_visible, &mut other.row_visible);
        share(&mut self.row_has_visible, &mut other.row_has_visible);
        share(
            &mut self.row_replacement_ranges,
            &mut other.row_replacement_ranges,
        );
        share(
            &mut self.row_replacements_start,
            &mut other.row_replacements_start,
        );
        share(
            &mut self.row_replacements_end,
            &mut other.row_replacements_end,
        );
    }

    fn row_for_occurrence(&self, occurrence: usize) -> usize {
        self.occurrences[occurrence].row
    }

    fn resolve(&self, layout: &Layout, index: usize) -> Resolved {
        let reference = self.occurrences[index];
        let piece = &layout.placements[reference.placement];
        let row = &layout.rows[self.row_for_occurrence(index)];
        let raw_start = piece.rendered.start.max(row.rendered.start);
        let raw_end = piece.rendered.end.min(row.rendered.end);
        let converted = if piece.kind == Kind::Replacement {
            piece.converted.clone()
        } else {
            piece.converted.start + raw_start - piece.rendered.start
                ..piece.converted.start + raw_end - piece.rendered.start
        };
        let first_at = piece.segment.starts[reference.first];
        let last_at = piece.segment.starts[reference.last];
        let endpoint = |operation: &Operation, at: usize, end: bool| match operation {
            Operation::Copy(source) => {
                source.start
                    + if end {
                        converted.end.min(at + source.len()) - at
                    } else {
                        converted.start.max(at) - at
                    }
            }
            Operation::Converted { source, .. } | Operation::Hidden(source) => {
                if end {
                    source.end
                } else {
                    source.start
                }
            }
            Operation::Decoration(_) | Operation::Appearance(_) => unreachable!("source reference"),
        };
        if piece.kind == Kind::Replacement {
            return Resolved {
                kind: Kind::Replacement,
                source: endpoint(&piece.segment.operations[reference.first], first_at, false)
                    ..endpoint(&piece.segment.operations[reference.last], last_at, true),
                rendered: raw_start..raw_end,
            };
        }
        let (kind, source, length) = match &piece.segment.operations[reference.first] {
            Operation::Copy(source) => (Kind::Copied, source, source.len()),
            Operation::Converted { source, value } => (Kind::Replacement, source, value.len()),
            Operation::Hidden(source) => (Kind::Hidden, source, 0),
            Operation::Decoration(_) | Operation::Appearance(_) => unreachable!("source reference"),
        };
        let start = converted.start.max(first_at);
        let end = converted.end.min(first_at + length);
        Resolved {
            kind,
            source: if kind == Kind::Copied {
                source.start + start - first_at..source.start + end - first_at
            } else {
                source.clone()
            },
            rendered: raw_start + start - converted.start..raw_start + end - converted.start,
        }
    }

    fn visible(&self, layout: &Layout, index: usize, plain: &[(usize, usize, usize)]) -> Resolved {
        let reference = self.visible[index];
        let mut value = self.resolve(layout, reference.occurrence);
        if reference.segment != BLANK {
            let (start, end, _) = plain[reference.segment];
            let from = value.rendered.start.max(start);
            let to = value.rendered.end.min(end);
            if value.kind == Kind::Copied {
                value.source = value.source.start + from - value.rendered.start
                    ..value.source.start + to - value.rendered.start;
            }
            value.rendered = from..to;
        }
        value
    }

    fn build(
        &mut self,
        layout: &Layout,
        plain: &[(usize, usize, usize)],
        raw_rows: &[(usize, usize)],
        raw_len: usize,
    ) {
        self.ready = false;
        self.occurrences.clear();
        self.rows.clear();
        self.raw_ends.clear();
        self.source_order.clear();
        self.visible.clear();
        self.boundaries.clear();
        self.copies.clear();
        self.replacements.clear();
        self.row_visible.clear();
        self.row_has_visible.clear();
        self.row_replacement_ranges.clear();
        self.row_replacements_start.clear();
        self.row_replacements_end.clear();
        #[cfg(test)]
        {
            self.enumerated = 0;
        }
        for (row_index, row) in layout.rows.iter().enumerate() {
            let raw = raw_rows.partition_point(|(start, _)| *start < row.rendered.start);
            let Some(&(start, end)) = raw_rows.get(raw) else {
                return;
            };
            let expected_end = raw_rows.get(raw + 1).map_or(raw_len, |(start, _)| *start);
            if start != row.rendered.start || expected_end != row.rendered.end || end > expected_end
            {
                return;
            }
            self.raw_ends.push(end);
            let row_first = self.occurrences.len();
            for placement in row.placements.clone() {
                let piece = &layout.placements[placement];
                let raw_start = piece.rendered.start.max(row.rendered.start);
                let raw_end = piece.rendered.end.min(row.rendered.end);
                if raw_start > raw_end {
                    continue;
                }
                let window = if piece.kind == Kind::Replacement {
                    piece.converted.clone()
                } else {
                    piece.converted.start + raw_start - piece.rendered.start
                        ..piece.converted.start + raw_end - piece.rendered.start
                };
                let first = piece
                    .segment
                    .starts
                    .partition_point(|at| *at < window.start)
                    .saturating_sub(1);
                let mut replacement = None;
                for operation in first..piece.segment.operations.len() {
                    let at = piece.segment.starts[operation];
                    if at > window.end {
                        break;
                    }
                    #[cfg(test)]
                    {
                        self.enumerated += 1;
                    }
                    let (length, source) = match &piece.segment.operations[operation] {
                        Operation::Copy(source) => (source.len(), true),
                        Operation::Converted { value, .. } => (value.len(), true),
                        Operation::Hidden(source) => {
                            if piece.kind != Kind::Replacement
                                && !source.is_empty()
                                && window.start <= at
                                && at <= window.end
                                && piece.hidden_edges.admits(at, &piece.converted)
                            {
                                self.occurrences.push(Occurrence {
                                    placement,
                                    row: row_index,
                                    first: operation,
                                    last: operation,
                                });
                            }
                            continue;
                        }
                        Operation::Decoration(value) | Operation::Appearance(value) => {
                            (value.len(), false)
                        }
                    };
                    let from = at.max(window.start);
                    let to = (at + length).min(window.end);
                    let blank = source
                        && length == 0
                        && window.start <= at
                        && at <= window.end
                        && matches!(piece.segment.operations[operation], Operation::Copy(_));
                    if !source || (from >= to && !blank) {
                        continue;
                    }
                    if piece.kind == Kind::Replacement {
                        if from < to {
                            replacement =
                                Some(replacement.map_or((operation, operation), |(first, _)| {
                                    (first, operation)
                                }));
                        }
                    } else {
                        self.occurrences.push(Occurrence {
                            placement,
                            row: row_index,
                            first: operation,
                            last: operation,
                        });
                    }
                }
                if let Some((first, last)) = replacement {
                    if raw_start < raw_end {
                        self.occurrences.push(Occurrence {
                            placement,
                            row: row_index,
                            first,
                            last,
                        });
                    }
                }
            }
            self.rows.push(row_first..self.occurrences.len());
        }
        for row in 0..self.rows.len() {
            let mut endpoints = None;
            let visible_first = self.visible.len();
            let replacement_start = self.row_replacements_start.len();
            for occurrence in self.rows[row].clone() {
                self.source_order.push(occurrence);
                let value = self.resolve(layout, occurrence);
                if value.kind == Kind::Hidden {
                    continue;
                }
                if value.kind == Kind::Replacement {
                    self.row_replacements_start.push(occurrence);
                    self.row_replacements_end.push(occurrence);
                }
                if value.kind == Kind::Copied
                    && value.source.is_empty()
                    && value.rendered.is_empty()
                {
                    let index = self.visible.len();
                    self.visible.push(Visible {
                        occurrence,
                        segment: BLANK,
                    });
                    if self.raw_ends[row] == layout.rows[row].rendered.start
                        && value.rendered.start == layout.rows[row].rendered.start
                        && endpoints.is_none()
                    {
                        endpoints = Some((index, index));
                    }
                    continue;
                }
                let first = plain.partition_point(|(_, end, _)| *end <= value.rendered.start);
                for (segment, &(start, _, _)) in plain.iter().enumerate().skip(first) {
                    if start >= value.rendered.end {
                        break;
                    }
                    let index = self.visible.len();
                    self.visible.push(Visible {
                        occurrence,
                        segment,
                    });
                    endpoints = Some(endpoints.map_or((index, index), |(first, _)| (first, index)));
                }
            }
            self.row_visible.push(endpoints);
            self.row_has_visible
                .push(visible_first < self.visible.len());
            self.row_replacement_ranges
                .push(replacement_start..self.row_replacements_start.len());
        }
        let mut starts = std::mem::take(&mut self.row_replacements_start);
        let mut ends = std::mem::take(&mut self.row_replacements_end);
        for range in &self.row_replacement_ranges {
            starts[range.clone()].sort_unstable_by_key(|index| {
                let value = self.resolve(layout, *index);
                (value.source.start, value.rendered.start)
            });
            ends[range.clone()].sort_unstable_by_key(|index| {
                let value = self.resolve(layout, *index);
                (value.source.end, value.rendered.start)
            });
        }
        self.row_replacements_start = starts;
        self.row_replacements_end = ends;
        // Move scalar ordering buffers out temporarily so comparisons can
        // borrow the occurrence owner without borrowing an active mutation.
        let mut order = std::mem::take(&mut self.source_order);
        order.sort_unstable_by_key(|index| {
            let value = self.resolve(layout, *index);
            (value.source.end, value.rendered.end, value.rendered.start)
        });
        self.source_order = order;
        for index in 0..self.visible.len() {
            self.boundaries.extend([index * 2, index * 2 + 1]);
            match self.visible(layout, index, plain).kind {
                Kind::Copied => self.copies.push((index, index)),
                Kind::Replacement => self.replacements.push(index),
                _ => unreachable!("visible source reference"),
            }
        }
        let mut boundaries = std::mem::take(&mut self.boundaries);
        boundaries.sort_unstable_by_key(|encoded| {
            let value = self.visible(layout, encoded / 2, plain);
            (
                if encoded.is_multiple_of(2) {
                    value.source.start
                } else {
                    value.source.end
                },
                encoded % 2,
            )
        });
        self.boundaries = boundaries;
        let mut copies = std::mem::take(&mut self.copies);
        copies.sort_unstable_by_key(|(index, _)| self.visible(layout, *index, plain).source.start);
        let mut longest = None;
        for (index, prefix) in &mut copies {
            let previous = longest.unwrap_or(*index);
            let next = if self.visible(layout, *index, plain).source.end
                >= self.visible(layout, previous, plain).source.end
            {
                *index
            } else {
                previous
            };
            *prefix = next;
            longest = Some(next);
        }
        self.copies = copies;
        let mut replacements = std::mem::take(&mut self.replacements);
        replacements.sort_unstable_by_key(|index| self.visible(layout, *index, plain).source.end);
        self.replacements = replacements;
        self.ready = true;
    }
}

impl Layout {
    /// Temporary audit against the retained producer proof until C307 supplies
    /// explicit complete coverage. Overlap remains unsupported: source-end
    /// selection can depend on copied partition shape when intervals overlap.
    pub(in crate::render) fn covers_source_rows(&self, runs: &[super::Run], base: usize) -> bool {
        let index = &self.positions;
        if !index.ready {
            return false;
        }
        let mut previous_end = None;
        for reference in &index.source_order {
            let value = index.resolve(self, *reference);
            if previous_end.is_some_and(|end| value.source.start < end) {
                return false;
            }
            previous_end = Some(value.source.end);
        }
        if runs
            .iter()
            .any(|run| run.kind == Kind::Copied && run.source.len() != run.rendered.len())
        {
            return false;
        }
        let mut old = runs.iter().filter(|run| run.kind.has_source());
        let mut current = old.next();
        let mut consumed = 0;
        for reference in 0..index.occurrences.len() {
            let value = index.resolve(self, reference);
            let row = &self.rows[index.occurrences[reference].row];
            if value.rendered.start < row.rendered.start || value.rendered.end > row.rendered.end {
                return false;
            }
            if value.kind != Kind::Copied || value.rendered.is_empty() {
                let Some(run) = current else {
                    return false;
                };
                if consumed != 0
                    || run.kind != value.kind
                    || run.rendered != value.rendered
                    || run.source.start.checked_add(base) != Some(value.source.start)
                    || run.source.end.checked_add(base) != Some(value.source.end)
                {
                    return false;
                }
                current = old.next();
                continue;
            }
            let mut raw = value.rendered.start;
            let mut source = value.source.start;
            while raw < value.rendered.end {
                let Some(run) = current else {
                    return false;
                };
                if run.kind != Kind::Copied
                    || run.rendered.is_empty()
                    || run.rendered.start.checked_add(consumed) != Some(raw)
                    || run
                        .source
                        .start
                        .checked_add(base)
                        .and_then(|at| at.checked_add(consumed))
                        != Some(source)
                {
                    return false;
                }
                let length = (run.rendered.len() - consumed).min(value.rendered.end - raw);
                raw += length;
                source += length;
                consumed += length;
                if consumed == run.rendered.len() {
                    current = old.next();
                    consumed = 0;
                }
            }
            if source != value.source.end {
                return false;
            }
        }
        current.is_none()
    }

    pub(in crate::render) fn positions_ready(&self) -> bool {
        self.positions.ready
    }
    /// Build only after final clipping, title placement and row geometry.
    pub(in crate::render) fn index_positions(
        &mut self,
        plain_segments: &[(usize, usize, usize)],
        raw_rows: &[(usize, usize)],
        raw_len: usize,
    ) {
        let mut index = std::mem::take(&mut self.positions);
        index.build(self, plain_segments, raw_rows, raw_len);
        self.positions = index;
    }
}

impl Index {
    fn selected(&self, layout: &Layout, byte: usize, affinity: Affinity) -> Option<usize> {
        if !self.ready {
            return None;
        }
        let at = self
            .source_order
            .partition_point(|index| self.resolve(layout, *index).source.end <= byte);
        let previous = at
            .checked_sub(1)
            .and_then(|at| self.source_order.get(at))
            .copied()
            .filter(|index| self.resolve(layout, *index).source.end == byte);
        let following = self
            .source_order
            .get(at)
            .copied()
            .filter(|index| self.resolve(layout, *index).source.contains(&byte));
        if affinity == Affinity::After {
            previous.or(following)
        } else {
            following.or(previous)
        }
    }

    fn boundary(&self, layout: &Layout, occurrence: usize, byte: usize) -> Option<RawBoundary> {
        let value = self.resolve(layout, occurrence);
        let rendered = match value.kind {
            Kind::Copied => value.rendered.start + byte - value.source.start,
            Kind::Hidden => value.rendered.start,
            Kind::Replacement if byte == value.source.start => value.rendered.start,
            Kind::Replacement if byte == value.source.end => value.rendered.end,
            _ => return None,
        };
        Some(RawBoundary {
            kind: value.kind,
            source: byte,
            rendered,
        })
    }

    #[cfg(test)]
    fn boundary_row(&self, layout: &Layout, rendered: usize, affinity: Affinity) -> Option<usize> {
        let row = self.raw_ends.partition_point(|end| {
            if affinity == Affinity::After {
                *end < rendered
            } else {
                *end <= rendered
            }
        });
        layout
            .rows
            .get(row)
            .filter(|value| value.rendered.start <= rendered && rendered <= self.raw_ends[row])
            .map(|_| row)
            .or_else(|| {
                row.checked_sub(1)
                    .filter(|previous| self.raw_ends[*previous] == rendered)
            })
    }

    fn row_index(&self, layout: &Layout, window: &Range<usize>) -> Option<usize> {
        if !self.ready {
            return None;
        }
        let at = layout
            .rows
            .partition_point(|row| row.rendered.start < window.start);
        layout
            .rows
            .get(at)
            .filter(|row| row.rendered == *window)
            .map(|_| at)
    }
}

impl Layout {
    pub(in crate::render) fn source_boundary(
        &self,
        byte: usize,
        affinity: Affinity,
    ) -> Option<RawBoundary> {
        self.positions
            .boundary(self, self.positions.selected(self, byte, affinity)?, byte)
    }

    #[cfg(test)]
    pub(in crate::render) fn boundary_on_row(
        &self,
        window: Range<usize>,
        byte: usize,
        affinity: Affinity,
    ) -> Option<RawBoundary> {
        let row = self.positions.row_index(self, &window)?;
        if let Some(occurrence) = self.positions.selected(self, byte, affinity) {
            if let Some(boundary) = self.positions.boundary(self, occurrence, byte) {
                if self
                    .positions
                    .boundary_row(self, boundary.rendered, affinity)
                    == Some(row)
                {
                    return Some(boundary);
                }
            }
        }
        self.replacement_boundary_on_row(window, byte, affinity)
    }

    pub(in crate::render) fn replacement_boundary_on_row(
        &self,
        window: Range<usize>,
        byte: usize,
        affinity: Affinity,
    ) -> Option<RawBoundary> {
        let row = self.positions.row_index(self, &window)?;
        let range = self.positions.row_replacement_ranges[row].clone();
        let order = if affinity == Affinity::Before {
            &self.positions.row_replacements_start
        } else {
            &self.positions.row_replacements_end
        };
        let order = &order[range];
        let endpoint = |index| {
            let value = self.positions.resolve(self, index);
            if affinity == Affinity::Before {
                value.source.start
            } else {
                value.source.end
            }
        };
        let at = order.partition_point(|index| endpoint(*index) < byte);
        let occurrence = *order.get(at).filter(|index| endpoint(**index) == byte)?;
        self.positions.boundary(self, occurrence, byte)
    }

    #[cfg(test)]
    pub(in crate::render) fn contains_on_row(
        &self,
        window: Range<usize>,
        byte: usize,
        affinity: Affinity,
    ) -> bool {
        self.boundary_on_row(window, byte, affinity).is_some()
    }

    #[cfg(test)]
    pub(in crate::render) fn row_authority(&self, window: Range<usize>) -> RowAuthority {
        let Some(row) = self.positions.row_index(self, &window) else {
            return RowAuthority::Unavailable;
        };
        if self.positions.row_has_visible[row] {
            RowAuthority::Visible
        } else if self.positions.rows[row].is_empty() {
            RowAuthority::SourceFree
        } else {
            RowAuthority::HiddenOnly
        }
    }

    pub(in crate::render) fn nearest_visible(
        &self,
        byte: usize,
        affinity: Affinity,
        plain: &[(usize, usize, usize)],
    ) -> Option<SourceBoundary> {
        let index = &self.positions;
        if !index.ready {
            return None;
        }
        let at = index.copies.partition_point(|(reference, _)| {
            index.visible(self, *reference, plain).source.start <= byte
        });
        if let Some((_, longest)) = at.checked_sub(1).and_then(|at| index.copies.get(at)) {
            if byte <= index.visible(self, *longest, plain).source.end {
                return Some(SourceBoundary { byte, affinity });
            }
        }
        let at = index
            .replacements
            .partition_point(|reference| index.visible(self, *reference, plain).source.end <= byte);
        if let Some(reference) = index.replacements.get(at) {
            let value = index.visible(self, *reference, plain);
            if value.source.start < byte && byte < value.source.end {
                let before = byte - value.source.start;
                let after = value.source.end - byte;
                return Some(
                    if before < after || before == after && affinity == Affinity::Before {
                        SourceBoundary {
                            byte: value.source.start,
                            affinity: Affinity::Before,
                        }
                    } else {
                        SourceBoundary {
                            byte: value.source.end,
                            affinity: Affinity::After,
                        }
                    },
                );
            }
        }
        let endpoint = |encoded: usize| {
            let value = index.visible(self, encoded / 2, plain);
            if encoded.is_multiple_of(2) {
                value.source.start
            } else {
                value.source.end
            }
        };
        let at = index
            .boundaries
            .partition_point(|encoded| endpoint(*encoded) < byte);
        let following = index.boundaries.get(at).copied();
        let previous = at
            .checked_sub(1)
            .and_then(|at| index.boundaries.get(at))
            .copied();
        let encoded = match (previous, following) {
            (Some(before), Some(after)) => {
                let before_distance = byte.abs_diff(endpoint(before));
                let after_distance = byte.abs_diff(endpoint(after));
                if before_distance < after_distance
                    || before_distance == after_distance && affinity == Affinity::After
                {
                    before
                } else {
                    after
                }
            }
            (Some(before), None) => before,
            (None, Some(after)) => after,
            (None, None) => return None,
        };
        Some(SourceBoundary {
            byte: endpoint(encoded),
            affinity: if encoded.is_multiple_of(2) {
                Affinity::Before
            } else {
                Affinity::After
            },
        })
    }

    pub(in crate::render) fn row_endpoint(
        &self,
        window: Range<usize>,
        after: bool,
        plain: &[(usize, usize, usize)],
    ) -> Option<SourceBoundary> {
        let row = self.positions.row_index(self, &window)?;
        let (first, last) = self.positions.row_visible[row]?;
        let value = self
            .positions
            .visible(self, if after { last } else { first }, plain);
        Some(SourceBoundary {
            byte: if after {
                value.source.end
            } else {
                value.source.start
            },
            affinity: if after {
                Affinity::After
            } else {
                Affinity::Before
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Facts, HiddenEdges, Joined, Policy, RawBoundary, RowAuthority, Run, SourceBoundary,
    };
    use super::*;
    use std::sync::Arc;

    fn raw_geometry(layout: &Layout) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        for (index, row) in layout.rows.iter().enumerate() {
            rows.push((row.rendered.start, row.rendered.end - 1));
            if let Some(next) = layout.rows.get(index + 1) {
                if next.rendered.start > row.rendered.end {
                    rows.push((row.rendered.end, next.rendered.start - 1));
                }
            }
        }
        rows
    }

    fn prepare_joined(text: &str, source: &str, proof: &[Run], base: usize) -> Joined {
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            base,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        assert!(joined.admit_fragment(text, proof, source, 0));
        joined
    }

    fn copied(rendered: Range<usize>, source: Range<usize>) -> Run {
        Run {
            kind: Kind::Copied,
            rendered,
            source,
        }
    }

    #[test]
    fn reordered_and_repeated_occurrences_keep_canonical_affinity() {
        let joined = prepare_joined("ab", "ab", &[copied(0..2, 0..2)], 41);
        let mut layout = Layout::default();
        let first = joined.capture(&[copied(10..11, 1..2)], &mut layout);
        layout.register_row(10..12, first);
        let first = joined.capture(&[copied(20..21, 0..1)], &mut layout);
        layout.register_row(20..22, first);
        let first = joined.capture(
            &[Run {
                kind: Kind::Replacement,
                rendered: 30..31,
                source: 0..2,
            }],
            &mut layout,
        );
        layout.register_row(30..32, first);
        let first = joined.capture(
            &[Run {
                kind: Kind::Replacement,
                rendered: 40..41,
                source: 0..2,
            }],
            &mut layout,
        );
        layout.register_row(40..42, first);
        let plain = [(10, 11, 0), (20, 21, 1), (30, 31, 2), (40, 41, 3)];
        let raw_rows = raw_geometry(&layout);
        layout.index_positions(&plain, &raw_rows, layout.rows.last().unwrap().rendered.end);
        assert_eq!(
            layout.source_boundary(42, Affinity::Before),
            Some(RawBoundary {
                kind: Kind::Copied,
                source: 42,
                rendered: 10
            })
        );
        assert_eq!(
            layout.source_boundary(42, Affinity::After),
            Some(RawBoundary {
                kind: Kind::Copied,
                source: 42,
                rendered: 21
            })
        );
        assert_eq!(
            layout
                .boundary_on_row(30..32, 43, Affinity::After)
                .unwrap()
                .rendered,
            31
        );
        assert_eq!(
            layout
                .boundary_on_row(40..42, 41, Affinity::Before)
                .unwrap()
                .rendered,
            40
        );
        assert!(layout.contains_on_row(40..42, 43, Affinity::After));
        assert_eq!(
            layout.row_endpoint(10..12, false, &plain),
            Some(SourceBoundary {
                byte: 42,
                affinity: Affinity::Before
            })
        );
        assert_eq!(
            layout
                .nearest_visible(42, Affinity::Before, &plain)
                .unwrap()
                .byte,
            42
        );
    }

    #[test]
    fn hidden_edges_empty_anchors_and_source_free_rows_are_distinct() {
        let proof = [
            copied(0..1, 0..1),
            Run {
                kind: Kind::Hidden,
                rendered: 1..1,
                source: 1..3,
            },
            copied(1..2, 3..4),
        ];
        let joined = prepare_joined("ad", "abcd", &proof, 41);
        let mut layout = Layout::default();
        let first = joined.capture_edges(&[copied(0..1, 0..1)], &mut layout, HiddenEdges::NEITHER);
        joined.capture_edges(&[copied(1..1, 1..1)], &mut layout, HiddenEdges::BOTH);
        layout.register_row(0..2, first);
        let first = joined.capture_edges(&[copied(3..4, 1..2)], &mut layout, HiddenEdges::NEITHER);
        layout.register_row(3..5, first);
        layout.register_row(6..7, layout.placements.len());
        let blank = prepare_joined("", "", &[copied(0..0, 0..0)], 50);
        let first = blank.capture_edges(&[copied(8..8, 0..0)], &mut layout, HiddenEdges::NEITHER);
        layout.register_row(8..9, first);
        let plain = [(0, 1, 0), (3, 4, 1)];
        let raw_rows = raw_geometry(&layout);
        layout.index_positions(&plain, &raw_rows, layout.rows.last().unwrap().rendered.end);
        assert_eq!(
            layout.source_boundary(44, Affinity::Before),
            Some(RawBoundary {
                kind: Kind::Copied,
                source: 44,
                rendered: 3
            })
        );
        assert_eq!(
            layout.source_boundary(42, Affinity::Before),
            Some(RawBoundary {
                kind: Kind::Hidden,
                source: 42,
                rendered: 1
            })
        );
        assert_eq!(layout.row_authority(6..7), RowAuthority::SourceFree);
        assert_eq!(layout.row_authority(8..9), RowAuthority::Visible);
        assert_eq!(layout.row_authority(7..8), RowAuthority::Unavailable);
        assert_eq!(layout.row_endpoint(8..9, true, &plain).unwrap().byte, 50);
        assert_eq!(
            (0..layout.positions.occurrences.len())
                .filter(|index| layout.positions.resolve(&layout, *index).kind == Kind::Hidden)
                .count(),
            1
        );
        layout.shift(1);
        assert!(!layout.positions_ready());
        assert!(layout.source_boundary(42, Affinity::Before).is_none());
    }

    #[test]
    fn replacement_queries_do_not_rescan_long_fragments_and_warm_queries_allocate_nothing() {
        let source = "x".repeat(4096);
        let text = "y".repeat(4096);
        let proof: Vec<_> = (0..4096)
            .map(|at| Run {
                kind: Kind::Replacement,
                rendered: at..at + 1,
                source: at..at + 1,
            })
            .collect();
        let joined = prepare_joined(&text, &source, &proof, 41);
        let mut layout = Layout::default();
        let first = joined.capture(
            &[Run {
                kind: Kind::Replacement,
                rendered: 0..1,
                source: 0..4096,
            }],
            &mut layout,
        );
        layout.register_row(0..2, first);
        let plain = [(0, 1, 0)];
        let raw_rows = raw_geometry(&layout);
        layout.index_positions(&plain, &raw_rows, layout.rows.last().unwrap().rendered.end);
        assert_eq!(layout.positions.occurrences.len(), 1);
        assert!(layout.positions.enumerated <= 4096);
        assert_eq!(
            layout
                .source_boundary(4137, Affinity::After)
                .unwrap()
                .rendered,
            1
        );
        assert_eq!(
            layout
                .nearest_visible(2049, Affinity::Before, &plain)
                .unwrap()
                .byte,
            41
        );
        assert_eq!(layout.positions.boundaries.len(), 2);
        assert_eq!(
            std::mem::size_of::<Occurrence>(),
            4 * std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Visible>(),
            2 * std::mem::size_of::<usize>()
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                layout.index_positions(&plain, &raw_rows, 2);
            }
        });
        assert_eq!(
            allocations, 0,
            "warmed index construction must reuse its arenas"
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(layout.source_boundary(4137, Affinity::After).is_some());
                assert!(layout.boundary_on_row(0..2, 41, Affinity::Before).is_some());
                assert!(
                    layout
                        .nearest_visible(2049, Affinity::Before, &plain)
                        .is_some()
                );
                assert!(layout.row_endpoint(0..2, true, &plain).is_some());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn raw_boundary_row_can_differ_from_occurrence_owner() {
        let joined = prepare_joined("a\n", "a\n", &[copied(0..2, 0..2)], 41);
        let mut layout = Layout::default();
        let first = joined.capture(&[copied(0..2, 0..2)], &mut layout);
        layout.register_row(0..2, first);
        layout.register_row(2..4, layout.placements.len());
        let plain = [(0, 1, 0), (2, 3, 1)];
        layout.index_positions(&plain, &[(0, 1), (2, 3)], 4);
        for affinity in [Affinity::Before, Affinity::After] {
            assert!(layout.boundary_on_row(0..2, 43, affinity).is_none());
            assert_eq!(
                layout.boundary_on_row(2..4, 43, affinity).unwrap().rendered,
                2
            );
            assert!(layout.contains_on_row(2..4, 43, affinity));
        }
    }

    #[test]
    fn decorated_empty_anchors_do_not_supply_row_endpoints() {
        let blank = prepare_joined("", "", &[copied(0..0, 0..0)], 41);
        let word = prepare_joined("a", "a", &[copied(0..1, 0..1)], 50);
        let mut layout = Layout::default();
        let first = blank.capture(&[copied(1..1, 0..0)], &mut layout);
        word.capture(&[copied(3..4, 0..1)], &mut layout);
        layout.register_row(0..6, first);
        let first = blank.capture(&[copied(7..7, 0..0)], &mut layout);
        layout.register_row(6..10, first);
        let plain = [(0, 5, 0), (6, 9, 5)];
        layout.index_positions(&plain, &[(0, 5), (6, 9)], 10);
        assert_eq!(layout.row_endpoint(0..6, false, &plain).unwrap().byte, 50);
        assert!(layout.row_endpoint(6..10, false, &plain).is_none());
        assert_eq!(layout.row_authority(6..10), RowAuthority::Visible);
        assert_eq!(
            layout
                .nearest_visible(41, Affinity::Before, &plain)
                .unwrap()
                .byte,
            41
        );
    }

    #[test]
    fn blank_endpoints_require_first_anchor_at_exact_raw_start() {
        let first_blank = prepare_joined("", "", &[copied(0..0, 0..0)], 41);
        let second_blank = prepare_joined("", "", &[copied(0..0, 0..0)], 50);
        let mut layout = Layout::default();
        let first = first_blank.capture(&[copied(1..1, 0..0)], &mut layout);
        layout.register_row(0..1, first);
        let first = first_blank.capture(&[copied(2..2, 0..0)], &mut layout);
        second_blank.capture(&[copied(2..2, 0..0)], &mut layout);
        layout.register_row(2..3, first);
        layout.index_positions(&[], &[(0, 0), (1, 1), (2, 2)], 3);
        for after in [false, true] {
            assert!(layout.row_endpoint(0..1, after, &[]).is_none());
            assert_eq!(layout.row_endpoint(2..3, after, &[]).unwrap().byte, 41);
        }
        assert_eq!(layout.row_authority(0..1), RowAuthority::Visible);
    }

    #[test]
    fn mismatched_final_row_windows_reject_index_readiness() {
        for window in [0..4, 0..1] {
            let mut layout = Layout::default();
            layout.register_row(window, 0);
            layout.index_positions(&[], &[(0, 1), (2, 3)], 4);
            assert!(!layout.positions_ready());
            assert!(layout.source_boundary(0, Affinity::Before).is_none());
        }
        let mut layout = Layout::default();
        layout.register_row(0..1, 0);
        layout.index_positions(&[], &[(0, 1)], 1);
        assert!(layout.positions_ready()); // Unterminated final row.
        layout.index_positions(&[], &[(0, 1)], 2);
        assert!(!layout.positions_ready());
    }

    #[test]
    fn coverage_requires_exact_zero_width_proofs_and_disjoint_sources() {
        let joined = prepare_joined("abcd", "abcd", &[copied(0..4, 0..4)], 41);
        let mut layout = Layout::default();
        let first = joined.capture(&[copied(0..2, 0..2), copied(2..4, 2..4)], &mut layout);
        layout.register_row(0..5, first);
        layout.index_positions(&[(0, 4, 0)], &[(0, 4)], 5);
        assert!(layout.covers_source_rows(&[copied(0..4, 0..4)], 41));
        let old = [copied(0..4, 0..4)];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(layout.covers_source_rows(&old, 41));
            }
        });
        assert_eq!(allocations, 0);
        assert!(!layout.covers_source_rows(&[copied(0..4, 1..5)], 41));
        assert!(!layout.covers_source_rows(&[copied(0..4, 0..5)], 41));
        let first = joined.capture(&[copied(6..7, 1..2)], &mut layout);
        layout.register_row(6..8, first);
        layout.index_positions(&[(0, 4, 0), (6, 7, 4)], &[(0, 4), (5, 5), (6, 7)], 8);
        assert!(!layout.covers_source_rows(&[copied(0..4, 0..4), copied(6..7, 1..2)], 41));

        let proof = [
            copied(0..1, 0..1),
            Run {
                kind: Kind::Hidden,
                rendered: 1..1,
                source: 1..2,
            },
            copied(1..2, 2..3),
        ];
        let joined = prepare_joined("ac", "abc", &proof, 41);
        let mut layout = Layout::default();
        let first = joined.capture_edges(&[copied(0..1, 0..1)], &mut layout, HiddenEdges::NEITHER);
        layout.register_row(0..2, first);
        layout.index_positions(&[(0, 1, 0)], &[(0, 1)], 2);
        assert!(!layout.covers_source_rows(&proof[..2], 41));
        let mut layout = Layout::default();
        let first = joined.capture_edges(&[copied(0..1, 0..1)], &mut layout, HiddenEdges::BOTH);
        layout.register_row(0..2, first);
        layout.index_positions(&[(0, 1, 0)], &[(0, 1)], 2);
        assert!(layout.covers_source_rows(&proof[..2], 41));
        let duplicates = [proof[0].clone(), proof[1].clone(), proof[1].clone()];
        assert!(!layout.covers_source_rows(&duplicates, 41));
    }

    #[test]
    fn overlapping_source_intervals_use_indexed_queries() {
        let source = "x".repeat(2048);
        let joined = prepare_joined(&source, &source, &[copied(0..2048, 0..2048)], 41);
        let mut layout = Layout::default();
        let mut plain = Vec::new();
        let mut raw = 0;
        for length in 1..=2048 {
            let first = joined.capture(&[copied(raw..raw + length, 0..length)], &mut layout);
            layout.register_row(raw..raw + length + 1, first);
            plain.push((raw, raw + length, 0));
            raw += length + 1;
        }
        let raw_rows = raw_geometry(&layout);
        layout.index_positions(&plain, &raw_rows, layout.rows.last().unwrap().rendered.end);
        assert_eq!(
            layout.nearest_visible(1065, Affinity::Before, &plain),
            Some(SourceBoundary {
                byte: 1065,
                affinity: Affinity::Before
            })
        );
        assert_eq!(
            layout
                .source_boundary(1065, Affinity::Before)
                .unwrap()
                .source,
            1065
        );
        assert_eq!(layout.positions.copies.len(), 2048);
        assert_eq!(layout.positions.source_order.len(), 2048);
    }
}
