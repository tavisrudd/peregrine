//! Typed logical window layout, independent of document/source projections.
use super::mark_ring::MarkSnapshot;
use super::{current_line::CurrentLineHighlight, fold_state::FoldCoordinate};
use crate::folds::Folds;
use crate::worker::WorkerPermit;

#[derive(Clone)]
pub(super) enum Viewport<P> {
    PointOffset(usize),
    /// Source anchor and point offset to retain if it has no projected row.
    Source(P, usize),
}
impl<P: Clone> Viewport<P> {
    pub(super) fn matches(&self, other: &Self, same: impl Fn(P, P) -> bool) -> bool {
        match (self, other) {
            (Self::Source(left, _), Self::Source(right, _)) => same(left.clone(), right.clone()),
            (Self::PointOffset(left), Self::PointOffset(right)) => left == right,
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
    pub point: P,
    pub viewport: Viewport<P>,
    pub scope: Option<usize>,
    pub companion: Companion<P>,
    pub highlight: CurrentLineHighlight,
}
impl<P: Clone + PartialEq> Layout<P> {
    pub(super) fn still_current(
        &self,
        current: &Self,
        geometry: bool,
        viewport_geometry: bool,
        companion_acceptance: bool,
        same_position: impl Fn(&P, &P) -> bool,
    ) -> bool {
        let same = |left: &P, right: &P, exact| {
            if exact {
                left == right
            } else {
                same_position(left, right)
            }
        };
        same(&self.point, &current.point, geometry)
            && self.viewport.matches(&current.viewport, |left, right| {
                same(&left, &right, viewport_geometry && geometry)
            })
            && self.scope == current.scope
            && self.companion.shown == current.companion.shown
            && self.companion.focused == current.companion.focused
            && self
                .companion
                .selection
                .map(|(node, offset)| (node, geometry.then_some(offset)))
                == current
                    .companion
                    .selection
                    .map(|(node, offset)| (node, geometry.then_some(offset)))
            && self.companion.origin == current.companion.origin
            && (!companion_acceptance
                || (self.companion.accepting == current.companion.accepting
                    && self.companion.hide_after_accept == current.companion.hide_after_accept))
    }
}
impl<P: Clone> Layout<P> {
    pub(super) fn mapped(
        &self,
        mut position: impl FnMut(P) -> Result<P, String>,
        node: impl Fn(usize) -> Option<usize>,
        scope: impl Fn(usize) -> Option<usize>,
    ) -> Result<Self, String> {
        Ok(Self {
            point: position(self.point.clone())?,
            viewport: match self.viewport.clone() {
                Viewport::Source(point, offset) => Viewport::Source(position(point)?, offset),
                Viewport::PointOffset(offset) => Viewport::PointOffset(offset),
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
        fallback: usize,
    ) -> (usize, usize) {
        let cursor = row(self.point.clone()).unwrap_or(fallback);
        let top = match self.viewport.clone() {
            Viewport::PointOffset(offset) => cursor.saturating_sub(offset),
            Viewport::Source(point, offset) => {
                row(point).unwrap_or_else(|| cursor.saturating_sub(offset))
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
        if let Some(selected) = self.selected.and_then(row)
            && let Ok(index) = search.matches.binary_search(&selected)
        {
            search.selected = index;
        }
    }
}

/// An immutable capture; the installed interpretation remains the authority.
#[derive(Clone)]
pub(super) struct BufferLayout<F, P> {
    pub folds: F,
    pub marks: MarkSnapshot<P>,
}
pub(super) fn mapped_folds<K: FoldCoordinate, I: IntoIterator<Item = K>>(
    folds: &Folds<K>,
    mut key: impl FnMut(K) -> I,
    permit: &WorkerPermit,
) -> Result<Folds<K>, String> {
    let mut mapped = Folds::default();
    folds.try_visit(|old, value| {
        permit.check()?;
        for key in key(old) {
            mapped.set(key, Some(value));
        }
        Ok::<(), String>(())
    })?;
    Ok(mapped)
}

#[cfg(test)]
mod tests;
