//! `Folds`: a buffer's fold state, one entry per folded heading, keyed by
//! the heading's byte offset in the buffer's text. Folds belong to the
//! buffer (see "User decisions" in the window plan): every view of the
//! buffer renders with them, and they are a key of its render cache.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::ops::Range;

/// What a fold on a heading hides. A heading with no entry is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fold {
    /// The heading line shows; its body and every heading below it are
    /// hidden. Drawn with ` ⤷` after the heading.
    Subtree,
    /// The heading line and its child headings show; its own body, the
    /// text before its first child heading, is hidden. Drawn with ` …`.
    /// Org's `content` view and `showNlevels` start headings this way.
    Body,
}

impl Fold {
    /// The fold `#+STARTUP: showNlevels` gives a heading of `level` (1 is
    /// the top) when levels 1 to `shown` show: a heading above level
    /// `shown` hides its own body, and a heading at or below it folds its
    /// subtree. `overview` is one level shown.
    pub(crate) fn at_depth(level: usize, shown: usize) -> Fold {
        if level < shown {
            Fold::Body
        } else {
            Fold::Subtree
        }
    }
}

/// The fold of each folded heading. Fixed hash keys, so instruction counts
/// repeat from run to run (see `StableHashMap` in the renderer).
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct Folds(HashMap<usize, Fold, BuildHasherDefault<DefaultHasher>>);

impl Folds {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, offset: usize) -> Option<Fold> {
        self.0.get(&offset).copied()
    }

    /// Whether the heading at `offset` hides anything: a subtree or a body
    /// fold.
    pub(crate) fn contains(&self, offset: &usize) -> bool {
        self.0.contains_key(offset)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Fold the heading's whole subtree; whether that changed anything.
    pub(crate) fn insert(&mut self, offset: usize) -> bool {
        self.set(offset, Some(Fold::Subtree))
    }

    /// Open the heading, whatever its fold; whether it had one.
    pub(crate) fn remove(&mut self, offset: &usize) -> bool {
        self.0.remove(offset).is_some()
    }

    /// Set the heading's fold, `None` to open it; whether that changed it.
    pub(crate) fn set(&mut self, offset: usize, fold: Option<Fold>) -> bool {
        let old = match fold {
            Some(fold) => self.0.insert(offset, fold),
            None => self.0.remove(&offset),
        };
        old != fold
    }

    /// The folds that show exactly levels 1 to `shown` of `headings`, each
    /// an offset and a level (1 is the top): [`Fold::at_depth`] for every
    /// heading. `shown` below 1 counts as 1.
    pub(crate) fn to_depth(
        headings: impl IntoIterator<Item = (usize, usize)>,
        shown: usize,
    ) -> Self {
        Self(
            headings
                .into_iter()
                .map(|(offset, level)| (offset, Fold::at_depth(level, shown.max(1))))
                .collect(),
        )
    }

    /// The deepest level a heading shows at among `headings` (offsets and
    /// levels, in order): a heading below a subtree-folded heading is
    /// hidden and does not count. 0 without headings.
    pub(crate) fn shown_depth(&self, headings: impl IntoIterator<Item = (usize, usize)>) -> usize {
        let mut hiding: Option<usize> = None;
        let mut deepest = 0;
        for (offset, level) in headings {
            if hiding.is_some_and(|folded| level > folded) {
                continue;
            }
            hiding = None;
            deepest = deepest.max(level);
            if self.get(offset) == Some(Fold::Subtree) {
                hiding = Some(level);
            }
        }
        deepest
    }

    /// `RET`, `Left` and `Right` on a heading: `Some(true)` folds its
    /// subtree, `Some(false)` opens it, and `None` toggles: a heading with
    /// either fold opens, an open one folds its subtree. A body fold counts
    /// as folded, as Emacs's `org-cycle` reads a heading whose body is
    /// hidden. Whether the folds changed.
    pub(crate) fn toggle(&mut self, offset: usize, fold: Option<bool>) -> bool {
        let fold = fold.unwrap_or(!self.contains(&offset));
        self.set(offset, fold.then_some(Fold::Subtree))
    }

    /// Show a heading line and, when `own_body`, the heading's own body:
    /// what it takes to reveal a match in the heading's body (`own_body`)
    /// or in a heading below it. Only a subtree fold hides the headings
    /// below, and only the innermost heading's body holds the match.
    /// Whether the folds changed.
    pub(crate) fn reveal(&mut self, offset: usize, own_body: bool) -> bool {
        match self.get(offset) {
            Some(Fold::Subtree) => self.remove(&offset),
            Some(Fold::Body) if own_body => self.remove(&offset),
            _ => false,
        }
    }

    /// The folded headings' offsets and folds, in no particular order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, Fold)> + '_ {
        self.0.iter().map(|(offset, fold)| (*offset, *fold))
    }

    /// The folds with each offset moved by `map`; a `None` drops the fold.
    pub(crate) fn rebased(&self, mut map: impl FnMut(usize) -> Option<usize>) -> Self {
        Self(
            self.0
                .iter()
                .filter_map(|(offset, fold)| map(*offset).map(|offset| (offset, *fold)))
                .collect(),
        )
    }

    /// The folds of headings inside `range`, with offsets relative to its
    /// start: the folds of a slice of the text.
    pub(crate) fn window(&self, range: Range<usize>) -> Self {
        let start = range.start;
        self.rebased(|offset| range.contains(&offset).then(|| offset - start))
    }

    /// Add `other`'s folds of the headings `keep` accepts.
    pub(crate) fn merge(&mut self, other: &Self, mut keep: impl FnMut(usize) -> bool) {
        self.0
            .extend(other.iter().filter(|(offset, _)| keep(*offset)));
    }

    /// A heading whose fold `self` closes compared with `before` (it was
    /// open, or only its body was hidden, and now its subtree is folded).
    pub(crate) fn newly_folded(&self, before: &Self) -> Option<usize> {
        self.iter()
            .find(|(offset, fold)| *fold == Fold::Subtree && before.get(*offset) != Some(*fold))
            .map(|(offset, _)| offset)
    }

    /// A heading that `before` folded and `self` opens.
    pub(crate) fn newly_opened(&self, before: &Self) -> Option<usize> {
        before
            .iter()
            .find(|(offset, _)| !self.contains(offset))
            .map(|(offset, _)| offset)
    }
}

/// Subtree folds of the headings at these offsets.
impl FromIterator<usize> for Folds {
    fn from_iter<I: IntoIterator<Item = usize>>(offsets: I) -> Self {
        Self(
            offsets
                .into_iter()
                .map(|offset| (offset, Fold::Subtree))
                .collect(),
        )
    }
}

impl<const N: usize> From<[usize; N]> for Folds {
    fn from(offsets: [usize; N]) -> Self {
        offsets.into_iter().collect()
    }
}

/// Fold the subtrees of the headings at these offsets.
impl Extend<usize> for Folds {
    fn extend<I: IntoIterator<Item = usize>>(&mut self, offsets: I) {
        self.0
            .extend(offsets.into_iter().map(|offset| (offset, Fold::Subtree)));
    }
}

#[cfg(test)]
mod tests {
    use super::{Fold, Folds};

    #[test]
    fn toggle_treats_a_body_fold_as_folded() {
        let mut folds = Folds::new();
        folds.set(4, Some(Fold::Body));
        assert!(folds.toggle(4, None));
        assert_eq!(folds.get(4), None);
        assert!(folds.toggle(4, None));
        assert_eq!(folds.get(4), Some(Fold::Subtree));
        folds.set(4, Some(Fold::Body));
        assert!(folds.toggle(4, Some(true)));
        assert_eq!(folds.get(4), Some(Fold::Subtree));
        assert!(!folds.toggle(4, Some(true)));
        assert!(folds.toggle(4, Some(false)));
        assert!(folds.is_empty());
    }

    #[test]
    fn reveal_opens_a_body_only_for_its_own_match() {
        let mut folds = Folds::new();
        folds.set(0, Some(Fold::Body));
        folds.set(9, Some(Fold::Subtree));
        assert!(!folds.reveal(0, false));
        assert!(folds.reveal(9, false));
        assert!(folds.reveal(0, true));
        assert!(folds.is_empty());
    }

    #[test]
    fn to_depth_folds_bodies_above_the_level_and_subtrees_from_it() {
        let headings = [(0, 1), (10, 2), (20, 3), (30, 1)];
        let folds = Folds::to_depth(headings, 2);
        assert_eq!(folds.get(0), Some(Fold::Body));
        assert_eq!(folds.get(10), Some(Fold::Subtree));
        assert_eq!(folds.get(20), Some(Fold::Subtree));
        assert_eq!(folds.get(30), Some(Fold::Body));
        // 0 and 1 both show the top level only.
        assert_eq!(Folds::to_depth(headings, 0), Folds::to_depth(headings, 1));
        assert_eq!(Folds::to_depth(headings, 1).get(0), Some(Fold::Subtree));
    }

    #[test]
    fn shown_depth_skips_headings_under_a_subtree_fold() {
        let headings = [(0, 1), (10, 2), (20, 3), (30, 1)];
        assert_eq!(Folds::new().shown_depth(headings), 3);
        assert_eq!(Folds::to_depth(headings, 2).shown_depth(headings), 2);
        assert_eq!(Folds::to_depth(headings, 1).shown_depth(headings), 1);
        // A body fold hides no heading.
        assert_eq!(Folds::from([10]).shown_depth(headings), 2);
        assert_eq!(Folds::new().shown_depth([]), 0);
    }

    #[test]
    fn fold_changes_name_the_heading() {
        let before = Folds::from([1]);
        let mut after = before.clone();
        after.set(2, Some(Fold::Body));
        assert_eq!(after.newly_folded(&before), None);
        after.insert(2);
        assert_eq!(after.newly_folded(&before), Some(2));
        after.remove(&1);
        assert_eq!(after.newly_opened(&before), Some(1));
        assert_eq!(after.window(2..3), Folds::from([0]));
    }
}
