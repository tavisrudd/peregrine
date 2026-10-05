//! Typed logical window layout, independent of document/source projections.
use super::{current_line::CurrentLineHighlight, fold_state::FoldSnapshot};
use crate::worker::WorkerPermit;

#[derive(Clone)]
pub(super) enum Point<P> {
    Source(P),
    Leading(usize),
}
#[derive(Clone)]
pub(super) enum Viewport<P> {
    PointOffset(usize),
    /// Source anchor and point offset to retain if it has no projected row.
    Source(P, usize),
    /// Leading row and point offset to retain if that row disappears.
    Leading(usize, usize),
}
impl<P: Clone> Viewport<P> {
    pub(super) fn matches(&self, other: &Self, same: impl Fn(P, P) -> bool) -> bool {
        match (self, other) {
            (Self::Source(left, _), Self::Source(right, _)) => same(left.clone(), right.clone()),
            (Self::Leading(left, _), Self::Leading(right, _))
            | (Self::PointOffset(left), Self::PointOffset(right)) => left == right,
            _ => false,
        }
    }
}
#[derive(Clone)]
pub(super) struct Companion<P> {
    pub shown: bool,
    pub focused: bool,
    pub selection: Option<(usize, usize)>,
    pub origin: Option<P>,
    pub accepting: bool,
    pub hide_after_accept: bool,
}
#[derive(Clone)]
pub(super) struct Layout<P> {
    pub point: Point<P>,
    pub viewport: Viewport<P>,
    pub scope: Option<usize>,
    pub companion: Companion<P>,
    pub highlight: CurrentLineHighlight,
}
impl<P: Clone> Layout<P> {
    pub(super) fn mapped(
        &self,
        mut position: impl FnMut(P) -> Result<P, String>,
        node: impl Fn(usize) -> Option<usize>,
        scope: impl Fn(usize) -> Option<usize>,
    ) -> Result<Self, String> {
        Ok(Self {
            point: match self.point.clone() {
                Point::Source(point) => Point::Source(position(point)?),
                Point::Leading(row) => Point::Leading(row),
            },
            viewport: match self.viewport.clone() {
                Viewport::Source(point, offset) => Viewport::Source(position(point)?, offset),
                Viewport::PointOffset(offset) => Viewport::PointOffset(offset),
                Viewport::Leading(row, offset) => Viewport::Leading(row, offset),
            },
            scope: self.scope.and_then(scope),
            companion: Companion {
                shown: self.companion.shown,
                focused: self.companion.focused,
                selection: self
                    .companion
                    .selection
                    .and_then(|(key, screen)| node(key).map(|key| (key, screen))),
                origin: self
                    .companion
                    .origin
                    .clone()
                    .map(&mut position)
                    .transpose()?,
                accepting: self.companion.accepting,
                hide_after_accept: self.companion.hide_after_accept,
            },
            highlight: self.highlight.clone(),
        })
    }
    /// Row reconstruction is the adapter's question; point and viewport policy
    /// remain common. A wheel anchor is independent of the point's screen offset.
    pub(super) fn rows(
        &self,
        mut row: impl FnMut(P) -> Option<usize>,
        leading: usize,
        fallback: usize,
    ) -> (usize, usize) {
        let cursor = match self.point.clone() {
            Point::Source(point) => row(point).unwrap_or(fallback),
            Point::Leading(index) => {
                if index < leading {
                    index
                } else {
                    fallback
                }
            }
        };
        let top = match self.viewport.clone() {
            Viewport::PointOffset(offset) => cursor.saturating_sub(offset),
            Viewport::Source(point, offset) => {
                row(point).unwrap_or_else(|| cursor.saturating_sub(offset))
            }
            Viewport::Leading(index, offset) => {
                if index < leading {
                    index
                } else {
                    cursor.saturating_sub(offset)
                }
            }
        };
        (cursor, top)
    }
}
/// Tree search positions name outline nodes, independently of the current row.
#[derive(Clone)]
pub(super) struct TreeSearchCapture {
    pub native: super::outline_tree::TreeSearch,
    origin: Option<usize>,
    top: Option<usize>,
    selected: Option<usize>,
    match_count: usize,
}
impl TreeSearchCapture {
    pub(super) fn new(
        native: &super::outline_tree::TreeSearch,
        key: impl Fn(usize) -> Option<usize>,
    ) -> Self {
        Self {
            native: super::outline_tree::TreeSearch {
                query: native.query.clone(),
                input_cursor: native.input_cursor,
                matches: Vec::new(),
                selected: native.selected,
                origin_cursor: native.origin_cursor,
                origin_top: native.origin_top,
                direction: native.direction,
            },
            match_count: native.matches.len(),
            origin: key(native.origin_cursor),
            top: key(native.origin_top),
            selected: native
                .matches
                .get(native.selected)
                .and_then(|row| key(*row)),
        }
    }
    pub(super) fn still_current(
        &self,
        current: &super::outline_tree::TreeSearch,
        key: impl Fn(usize) -> Option<usize>,
    ) -> bool {
        let old = &self.native;
        old.query == current.query
            && old.input_cursor == current.input_cursor
            && old.selected == current.selected
            && old.origin_cursor == current.origin_cursor
            && old.origin_top == current.origin_top
            && old.direction == current.direction
            && self.match_count == current.matches.len()
            && self.selected
                == current
                    .matches
                    .get(current.selected)
                    .and_then(|row| key(*row))
    }
    pub(super) fn restored(
        &self,
        row: impl Fn(usize) -> Option<usize>,
    ) -> super::outline_tree::TreeSearch {
        let mut search = self.native.clone();
        search.matches.clear();
        search.origin_cursor = self.origin.and_then(&row).unwrap_or(0);
        search.origin_top = self.top.and_then(row).unwrap_or(search.origin_cursor);
        search.selected = 0;
        search
    }
    pub(super) fn select(
        &self,
        search: &mut super::outline_tree::TreeSearch,
        row: impl Fn(usize) -> Option<usize>,
    ) {
        if let Some(selected) = self.selected.and_then(row) {
            if let Ok(index) = search.matches.binary_search(&selected) {
                search.selected = index;
            }
        }
    }
}

/// An immutable capture; the installed interpretation remains the authority.
#[derive(Clone)]
pub(super) struct BufferLayout<F, P> {
    pub folds: F,
    pub marks: Vec<P>,
}
pub(super) fn mapped_folds<F: FoldSnapshot + Default>(
    folds: &F,
    mut key: impl FnMut(usize) -> Option<usize>,
    permit: &WorkerPermit,
) -> Result<F, String> {
    let mut mapped = F::default();
    folds.try_visit(|old, value| {
        permit.check()?;
        if let Some(key) = key(old) {
            mapped.assign(key, Some(value));
        }
        Ok::<(), String>(())
    })?;
    Ok(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::current_line::CurrentLineOptions;

    #[test]
    fn layout_transfer_reconstructs_independent_anchors_without_allocating() {
        let layout = Layout {
            point: Point::Source(40usize),
            viewport: Viewport::Source(12, 3),
            scope: Some(3),
            companion: Companion {
                shown: true,
                focused: false,
                selection: Some((4, 2)),
                origin: Some(7),
                accepting: false,
                hide_after_accept: true,
            },
            highlight: CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT),
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let mapped = layout.mapped(|point| Ok(point + 1), Some, Some).unwrap();
                assert_eq!(mapped.rows(Some, 0, 0), (41, 13));
                let leading = Layout {
                    point: Point::Leading(1),
                    viewport: Viewport::Leading(0, 4),
                    ..mapped
                };
                assert_eq!(leading.rows(Some, 2, 9), (1, 0));
                let missing = Layout {
                    point: Point::Source(20),
                    ..leading
                };
                assert_eq!(missing.rows(Some, 0, 9), (20, 16));
                let missing = Layout {
                    viewport: Viewport::Source(12, 4),
                    ..missing
                };
                assert_eq!(
                    missing.rows(|point| (point == 20).then_some(20), 0, 9),
                    (20, 16)
                );
            }
        });
        assert_eq!(allocations, 0);
    }
}
