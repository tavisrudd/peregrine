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
    /// The heading line and its own body show; its child headings and
    /// everything under them are hidden (Emacs's `outline-hide-subtree`
    /// then `outline-show-entry`). Drawn with ` ↴`. The fold depth
    /// commands (`f <n>`) fold the headings of the deepest shown level
    /// this way.
    Children,
}

/// What a fold depth shows of the headings above its deepest level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DepthText {
    /// Headings only: `#+STARTUP: showNlevels` and `overview`, as in Org.
    /// A shown heading hides its body, and a heading of the deepest shown
    /// level folds its subtree.
    Hidden,
    /// Headings with their text: `f <n>`. A shown heading is open, and a
    /// heading of the deepest shown level hides only its child headings.
    Shown,
}

impl Fold {
    /// The fold a heading of `level` (1 is the top) gets when levels 1 to
    /// `shown` show, `text` saying whether their text shows too;
    /// `children` is whether headings sit below it. A heading deeper than
    /// `shown` folds its subtree, so opening its parent shows it folded.
    /// `None` leaves the heading open.
    pub(crate) fn at_depth(
        level: usize,
        shown: usize,
        text: DepthText,
        children: bool,
    ) -> Option<Fold> {
        match text {
            DepthText::Hidden if level < shown => Some(Fold::Body),
            DepthText::Hidden => Some(Fold::Subtree),
            DepthText::Shown if level < shown => None,
            DepthText::Shown if level == shown => children.then_some(Fold::Children),
            DepthText::Shown => Some(Fold::Subtree),
        }
    }

    /// Whether the fold hides the headings below its heading.
    pub(crate) fn hides_headings(self) -> bool {
        matches!(self, Fold::Subtree | Fold::Children)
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

    /// Whether the heading at `offset` has a fold of any kind.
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
    /// an offset and a level (1 is the top), in document order:
    /// [`Fold::at_depth`] for every heading. `shown` below 1 counts as 1.
    pub(crate) fn to_depth(
        headings: impl IntoIterator<Item = (usize, usize)>,
        shown: usize,
        text: DepthText,
    ) -> Self {
        let shown = shown.max(1);
        let mut headings = headings.into_iter().peekable();
        let mut folds = Self::new();
        while let Some((offset, level)) = headings.next() {
            let children = headings.peek().is_some_and(|(_, next)| *next > level);
            if let Some(fold) = Fold::at_depth(level, shown, text, children) {
                folds.0.insert(offset, fold);
            }
        }
        folds
    }

    /// The deepest level a heading shows at among `headings` (offsets and
    /// levels, in order): a heading below a subtree or children fold is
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
            if self.get(offset).is_some_and(Fold::hides_headings) {
                hiding = Some(level);
            }
        }
        deepest
    }

    /// `RET`, `Left` and `Right` on a heading: `Some(true)` folds its
    /// subtree, `Some(false)` opens it, and `None` toggles: a heading with
    /// any fold opens fully, an open one folds its subtree. A body or
    /// children fold counts as folded, as Emacs's `org-cycle` reads a
    /// heading with anything hidden. Whether the folds changed.
    pub(crate) fn toggle(&mut self, offset: usize, fold: Option<bool>) -> bool {
        let fold = fold.unwrap_or(!self.contains(&offset));
        self.set(offset, fold.then_some(Fold::Subtree))
    }

    /// Show a heading line and, when `own_body`, the heading's own body:
    /// what it takes to reveal a match in the heading's body (`own_body`)
    /// or in a heading below it. A subtree fold hides both, a children fold
    /// only the headings below, and a body fold only the body. Whether the
    /// folds changed.
    pub(crate) fn reveal(&mut self, offset: usize, own_body: bool) -> bool {
        match self.get(offset) {
            Some(Fold::Subtree) => self.remove(&offset),
            Some(Fold::Body) if own_body => self.remove(&offset),
            Some(Fold::Children) if !own_body => self.remove(&offset),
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
    use super::{DepthText, Fold, Folds};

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
        let folds = Folds::to_depth(headings, 2, DepthText::Hidden);
        assert_eq!(folds.get(0), Some(Fold::Body));
        assert_eq!(folds.get(10), Some(Fold::Subtree));
        assert_eq!(folds.get(20), Some(Fold::Subtree));
        assert_eq!(folds.get(30), Some(Fold::Body));
        // 0 and 1 both show the top level only.
        let hidden = |shown| Folds::to_depth(headings, shown, DepthText::Hidden);
        assert_eq!(hidden(0), hidden(1));
        assert_eq!(hidden(1).get(0), Some(Fold::Subtree));
    }

    #[test]
    fn to_depth_with_text_opens_levels_above_and_hides_children_at_it() {
        let headings = [(0, 1), (10, 2), (20, 3), (30, 1), (40, 2)];
        let shown = |shown| Folds::to_depth(headings, shown, DepthText::Shown);
        let folds = shown(2);
        assert_eq!(folds.get(0), None);
        assert_eq!(folds.get(10), Some(Fold::Children));
        assert_eq!(folds.get(20), Some(Fold::Subtree));
        assert_eq!(folds.get(30), None);
        // A heading without children at the level has nothing to hide.
        assert_eq!(folds.get(40), None);
        assert_eq!(shown(1).get(0), Some(Fold::Children));
        assert_eq!(shown(1).get(30), Some(Fold::Children));
        // The deepest level shows everything.
        assert!(shown(3).is_empty());
    }

    #[test]
    fn shown_depth_skips_headings_under_a_subtree_fold() {
        let headings = [(0, 1), (10, 2), (20, 3), (30, 1)];
        let depth = |shown, text| Folds::to_depth(headings, shown, text).shown_depth(headings);
        assert_eq!(Folds::new().shown_depth(headings), 3);
        assert_eq!(depth(2, DepthText::Hidden), 2);
        assert_eq!(depth(1, DepthText::Hidden), 1);
        assert_eq!(depth(2, DepthText::Shown), 2);
        assert_eq!(depth(1, DepthText::Shown), 1);
        // A body fold hides no heading.
        assert_eq!(Folds::from([10]).shown_depth(headings), 2);
        assert_eq!(Folds::new().shown_depth([]), 0);
    }

    #[test]
    fn a_children_fold_opens_on_toggle_and_for_a_match_below_it() {
        let mut folds = Folds::new();
        folds.set(4, Some(Fold::Children));
        assert!(folds.toggle(4, None));
        assert!(folds.is_empty());
        folds.set(4, Some(Fold::Children));
        // A match in its own body is already shown.
        assert!(!folds.reveal(4, true));
        assert!(folds.reveal(4, false));
        assert!(folds.is_empty());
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
