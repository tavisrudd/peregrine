//! `Folds`: a buffer's fold state, one entry per folded element (a
//! heading, a plain list item, a block or a drawer), keyed by the byte
//! offset of its first line in the buffer's text. Folds belong to the buffer (see "User
//! decisions" in the window plan): every view of the buffer renders with
//! them, and they are a key of its render cache.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::ops::Range;
use std::sync::Arc;

/// What a fold on a heading hides. A heading with no entry is open. A
/// plain list item folds only its subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fold {
    /// The heading line shows; its body and every heading below it are
    /// hidden. Drawn with ` ⤷` after the heading. On a list item, its
    /// first line shows and the rest of it, sub-items included, is hidden.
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
    /// A block, folded by `TAB` on its `#+begin_` line: that line shows
    /// and the rest, its `#+end_` line included, is hidden. Drawn with
    /// ` ⤷`. As in Org, blocks fold apart from the outline: cycling a
    /// heading or an item leaves them as they are, and S-TAB's SHOW ALL
    /// opens them.
    Block,
    /// A drawer, folded by `TAB` on its `:NAME:` line: that line shows and
    /// the rest, its `:END:` line included, is hidden. Drawn with ` ⤷`.
    /// Outline cycling and S-TAB leave it as it is; `d` (show or hide all
    /// drawers) drops every drawer fold.
    Drawer,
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

/// An outline element as `org-cycle` reads it, a heading or a plain list
/// item: its offset, its level (1 is the top, or the item cycled) and
/// whether it has text of its own: for a heading anything but blank lines
/// between its heading line and the next heading, for an item any text
/// below its first line outside its sub-items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CycleEntry {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) body: bool,
}

/// The state `org-cycle` (`TAB`) leaves a heading in, named as Org's echo
/// area names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cycle {
    /// Only the heading line shows.
    Folded,
    /// The heading, its text and its direct child headings, each folded.
    Children,
    /// The whole subtree with all its text.
    Subtree,
    /// Nothing to fold: no text and no child headings. Nothing changes.
    Empty,
}

impl Cycle {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Folded => "FOLDED",
            Self::Children => "CHILDREN",
            Self::Subtree => "SUBTREE",
            Self::Empty => "EMPTY ENTRY",
        }
    }
}

/// The views `org-shifttab` (`S-TAB`, Org's `org-global-cycle`) rotates the
/// buffer through, named as Org's echo area names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalCycle {
    /// The top-level headings only.
    Overview,
    /// Every heading, no text.
    Contents,
    /// Everything.
    ShowAll,
}

impl GlobalCycle {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Overview => "OVERVIEW",
            Self::Contents => "CONTENTS",
            Self::ShowAll => "SHOW ALL",
        }
    }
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

    /// Whether the fold belongs to the outline, a heading's or a list
    /// item's, which `org-cycle` on a heading or an item opens and folds;
    /// a block or drawer fold does not.
    pub(crate) fn is_outline(self) -> bool {
        matches!(self, Fold::Subtree | Fold::Body | Fold::Children)
    }

    /// The mark drawn after a folded element's first line.
    pub(crate) fn mark(self) -> &'static str {
        match self {
            Fold::Subtree | Fold::Block | Fold::Drawer => " ⤷",
            Fold::Body => " …",
            Fold::Children => " ↴",
        }
    }
}

/// The fold of each folded element. Fixed hash keys, so instruction counts
/// repeat from run to run (see `StableHashMap` in the renderer).
type FoldMap = HashMap<usize, Fold, BuildHasherDefault<DefaultHasher>>;
#[derive(Clone, Default, Debug)]
pub(crate) struct Folds(Option<Arc<FoldMap>>);

impl PartialEq for Folds {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right) || left == right,
            _ => self.is_empty() && other.is_empty(),
        }
    }
}
impl Eq for Folds {}

impl Folds {
    /// Immutable snapshot identity, for bounded applicability checks.
    pub(crate) fn same_snapshot(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }
    fn from_map(map: FoldMap) -> Self {
        Self((!map.is_empty()).then(|| Arc::new(map)))
    }
    fn map_mut(&mut self) -> &mut FoldMap {
        Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(FoldMap::default())))
    }
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, offset: usize) -> Option<Fold> {
        self.0.as_ref()?.get(&offset).copied()
    }

    /// Whether the heading at `offset` has a fold of any kind.
    pub(crate) fn contains(&self, offset: &usize) -> bool {
        self.0.as_ref().is_some_and(|map| map.contains_key(offset))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(|map| map.is_empty())
    }

    /// Fold the heading's whole subtree; whether that changed anything.
    pub(crate) fn insert(&mut self, offset: usize) -> bool {
        self.set(offset, Some(Fold::Subtree))
    }

    /// Open the heading, whatever its fold; whether it had one.
    pub(crate) fn remove(&mut self, offset: &usize) -> bool {
        if !self.contains(offset) {
            return false;
        }
        self.map_mut().remove(offset).is_some()
    }

    /// Open every element whose first line starts in `range` and whose
    /// fold `opens` accepts; whether any was folded.
    pub(crate) fn open_within(
        &mut self,
        range: Range<usize>,
        opens: impl Fn(Fold) -> bool,
    ) -> bool {
        let before = self.0.as_ref().map_or(0, |map| map.len());
        if before == 0 {
            return false;
        }
        self.map_mut()
            .retain(|offset, fold| !(range.contains(offset) && opens(*fold)));
        self.0.as_ref().map_or(0, |map| map.len()) != before
    }

    /// Open every drawer: what `d` does to each drawer's own fold, as it
    /// shows or hides them all. Whether any was folded.
    pub(crate) fn open_drawers(&mut self) -> bool {
        self.open_within(0..usize::MAX, |fold| fold == Fold::Drawer)
    }

    /// Set the heading's fold, `None` to open it; whether that changed it.
    pub(crate) fn set(&mut self, offset: usize, fold: Option<Fold>) -> bool {
        if self.get(offset) == fold {
            return false;
        }
        let old = match fold {
            Some(fold) => self.map_mut().insert(offset, fold),
            None => self.map_mut().remove(&offset),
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
                folds.map_mut().insert(offset, fold);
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

    /// Whether nothing under `entry`'s heading line shows, whatever its
    /// fold: a subtree fold, a children fold over no text, or a body fold
    /// over no child headings (`children`). Org's test for FOLDED: the
    /// whole subtree is hidden in the heading's line.
    fn hides_all(&self, entry: &CycleEntry, children: bool) -> bool {
        match self.get(entry.offset) {
            Some(Fold::Subtree) => true,
            Some(Fold::Children) => !entry.body,
            Some(Fold::Body) => !children,
            Some(Fold::Block | Fold::Drawer) | None => false,
        }
    }

    /// `TAB` on a heading or a plain list item, as Org's `org-cycle`
    /// (`org-cycle-internal-local`): `subtree` is the element, then every
    /// element below it (headings under a heading, sub-items under an
    /// item), in order, and `end` where its subtree ends. An element with
    /// children rotates FOLDED → CHILDREN → SUBTREE → FOLDED;
    /// one without goes FOLDED → SUBTREE → FOLDED; one with neither text
    /// nor children stays as it is. The state now is read from the folds,
    /// where Org remembers its last command: a heading whose subtree is all
    /// hidden is FOLDED, one open with every direct child that has text or
    /// children all hidden (and at least one such child) is CHILDREN, and
    /// any other state counts as SUBTREE, so it folds next.
    /// CHILDREN opens the heading and any item folded in its own text,
    /// folds each direct child that has anything to hide and opens every
    /// deeper heading; SUBTREE opens the outline up to `end`, list items
    /// included, as Org shows the whole subtree; FOLDED folds the heading's
    /// subtree and keeps the folds below it. Blocks and drawers keep their
    /// folds, as Org's outline cycling leaves them. Returns the state
    /// reached.
    pub(crate) fn cycle(&mut self, subtree: &[CycleEntry], end: usize) -> Cycle {
        let Some((head, below)) = subtree.split_first() else {
            return Cycle::Empty;
        };
        let children = !below.is_empty();
        if !children && !head.body {
            return Cycle::Empty;
        }
        // Each heading below `head` with whether headings sit below it and
        // whether it is a direct child: no shallower heading comes between.
        let mut shallowest = usize::MAX;
        let entries: Vec<(&CycleEntry, bool, bool)> = below
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let has_children = below
                    .get(index + 1)
                    .is_some_and(|next| next.level > entry.level);
                let direct = entry.level <= shallowest;
                shallowest = shallowest.min(entry.level);
                (entry, has_children, direct)
            })
            .collect();
        let state = if self.hides_all(head, children) {
            if children {
                Cycle::Children
            } else {
                Cycle::Subtree
            }
        } else if !self.contains(&head.offset) && {
            // The direct children with anything to hide: when none has,
            // CHILDREN shows what SUBTREE shows, and the heading folds next.
            let mut hideable = entries
                .iter()
                .filter(|(entry, has_children, direct)| *direct && (entry.body || *has_children))
                .peekable();
            hideable.peek().is_some()
                && hideable.all(|(entry, has_children, _)| self.hides_all(entry, *has_children))
        } {
            Cycle::Subtree
        } else {
            Cycle::Folded
        };
        match state {
            Cycle::Folded => {
                self.insert(head.offset);
            }
            Cycle::Children => {
                let own_text_end = below.first().map_or(end, |child| child.offset);
                self.open_within(
                    head.offset..own_text_end.max(head.offset + 1),
                    Fold::is_outline,
                );
                for (entry, has_children, direct) in entries {
                    let hide = direct && (entry.body || has_children);
                    self.set(entry.offset, hide.then_some(Fold::Subtree));
                }
            }
            Cycle::Subtree => {
                self.open_within(head.offset..end.max(head.offset + 1), Fold::is_outline);
            }
            Cycle::Empty => {}
        }
        state
    }

    /// `S-TAB`, as Org's `org-global-cycle`, over `headings` (offsets and
    /// levels, 1 the top, in order), with `self` their folds: the folds of
    /// the view after the one `self` shows, and that view. OVERVIEW (the
    /// top level, [`Folds::to_depth`] 1 without text) goes to CONTENTS
    /// (every heading without text: the deepest level without text), and
    /// CONTENTS to SHOW ALL (no folds). Any other folds, SHOW ALL included,
    /// go to OVERVIEW, as Org starts there when its last command was not
    /// this one. Where OVERVIEW and CONTENTS are the same (one level of
    /// headings), it goes to SHOW ALL.
    pub(crate) fn global_cycle(&self, headings: &[(usize, usize)]) -> (Self, GlobalCycle) {
        let deepest = headings.iter().map(|(_, level)| *level).max().unwrap_or(1);
        let contents = Self::to_depth(headings.iter().copied(), deepest, DepthText::Hidden);
        if *self == contents {
            return (Self::new(), GlobalCycle::ShowAll);
        }
        let overview = Self::to_depth(headings.iter().copied(), 1, DepthText::Hidden);
        if *self == overview {
            (contents, GlobalCycle::Contents)
        } else {
            (overview, GlobalCycle::Overview)
        }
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
        self.0
            .iter()
            .flat_map(|map| map.iter())
            .map(|(offset, fold)| (*offset, *fold))
    }

    /// The folds with each offset moved by `map`; a `None` drops the fold.
    pub(crate) fn rebased(&self, mut map: impl FnMut(usize) -> Option<usize>) -> Self {
        Self::from_map(
            self.iter()
                .filter_map(|(offset, fold)| map(offset).map(|offset| (offset, fold)))
                .collect(),
        )
    }

    /// The folds of headings inside `range`, with offsets relative to its
    /// start: the folds of a slice of the text.
    pub(crate) fn window(&self, range: Range<usize>) -> Self {
        let start = range.start;
        if start == 0 && self.iter().all(|(offset, _)| range.contains(&offset)) {
            return self.clone();
        }
        self.rebased(|offset| range.contains(&offset).then(|| offset - start))
    }

    /// Add `other`'s folds of the headings `keep` accepts.
    pub(crate) fn merge(&mut self, other: &Self, mut keep: impl FnMut(usize) -> bool) {
        let mut changes = other.iter().filter(|(offset, _)| keep(*offset));
        let Some(first) = changes.next() else {
            return;
        };
        self.map_mut().extend(std::iter::once(first).chain(changes));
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
        Self::from_map(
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
        let mut offsets = offsets.into_iter();
        let Some(first) = offsets.next() else {
            return;
        };
        self.map_mut().extend(
            std::iter::once(first)
                .chain(offsets)
                .map(|offset| (offset, Fold::Subtree)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Cycle, CycleEntry, DepthText, Fold, Folds, GlobalCycle};
    #[test]
    fn shared_snapshots_are_cheap_and_mutations_stay_independent() {
        let original = super::Folds::from([3, 19]);
        let (mut snapshot, allocations) =
            crate::alloc_count::count_allocations(|| original.clone());
        assert_eq!(allocations, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            snapshot.merge(&super::Folds::new(), |_| true);
            snapshot.extend(std::iter::empty());
        });
        assert_eq!(allocations, 0);
        assert_eq!(snapshot, original);
        snapshot.remove(&3);
        assert!(original.contains(&3));
        assert!(!snapshot.contains(&3));
        assert!(snapshot.contains(&19));
        let (_, allocations) = crate::alloc_count::count_allocations(super::Folds::new);
        assert_eq!(allocations, 0);
        assert_eq!(super::Folds::new(), super::Folds::default());
    }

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

    /// Where the subtrees in these tests end: past every offset.
    const END: usize = 1000;

    fn entry(offset: usize, level: usize, body: bool) -> CycleEntry {
        CycleEntry {
            offset,
            level,
            body,
        }
    }

    #[test]
    fn cycle_rotates_folded_children_subtree() {
        // Top with text; Child with text and Grand below; Empty child with
        // neither.
        let subtree = [
            entry(0, 1, true),
            entry(10, 2, true),
            entry(20, 3, true),
            entry(30, 2, false),
        ];
        let mut folds = Folds::new();
        // Everything open is SUBTREE, so FOLDED comes next.
        assert_eq!(folds.cycle(&subtree, END), Cycle::Folded);
        assert_eq!(folds, Folds::from([0]));
        assert_eq!(folds.cycle(&subtree, END), Cycle::Children);
        // Each direct child with anything to hide folds; deeper opens.
        assert_eq!(folds, Folds::from([10]));
        assert_eq!(folds.cycle(&subtree, END), Cycle::Subtree);
        assert!(folds.is_empty());
        assert_eq!(folds.cycle(&subtree, END), Cycle::Folded);
        // Deeper folds stay under FOLDED; CHILDREN opens them.
        folds.insert(20);
        assert_eq!(folds.cycle(&subtree, END), Cycle::Children);
        assert_eq!(folds, Folds::from([10]));
    }

    #[test]
    fn cycle_reads_the_state_from_the_folds() {
        let subtree = [entry(0, 1, true), entry(10, 2, true), entry(20, 2, true)];
        // One child open is not CHILDREN: it folds.
        let mut folds = Folds::from([10]);
        assert_eq!(folds.cycle(&subtree, END), Cycle::Folded);
        // A body fold with children shows something: it folds too.
        let mut folds = Folds::new();
        folds.set(0, Some(Fold::Body));
        assert_eq!(folds.cycle(&subtree, END), Cycle::Folded);
        // A children fold over no text hides everything: FOLDED.
        let bare = [entry(0, 1, false), entry(10, 2, true)];
        let mut folds = Folds::new();
        folds.set(0, Some(Fold::Children));
        assert_eq!(folds.cycle(&bare, END), Cycle::Children);
        assert_eq!(folds, Folds::from([10]));
        // A body fold with no children hides everything: it opens.
        let leaf = [entry(0, 1, true)];
        let mut folds = Folds::new();
        folds.set(0, Some(Fold::Body));
        assert_eq!(folds.cycle(&leaf, END), Cycle::Subtree);
        assert!(folds.is_empty());
    }

    #[test]
    fn cycle_without_children_toggles_and_without_text_does_nothing() {
        let leaf = [entry(4, 2, true)];
        let mut folds = Folds::new();
        assert_eq!(folds.cycle(&leaf, END), Cycle::Folded);
        assert_eq!(folds.cycle(&leaf, END), Cycle::Subtree);
        assert!(folds.is_empty());
        let bare = [entry(4, 2, false)];
        assert_eq!(folds.cycle(&bare, END), Cycle::Empty);
        assert!(folds.is_empty());
        // Children with nothing to hide: CHILDREN shows all, so it toggles.
        let empty_children = [entry(0, 1, true), entry(10, 2, false)];
        assert_eq!(folds.cycle(&empty_children, END), Cycle::Folded);
        assert_eq!(folds.cycle(&empty_children, END), Cycle::Children);
        assert!(folds.is_empty());
        assert_eq!(folds.cycle(&empty_children, END), Cycle::Folded);
    }

    #[test]
    fn cycle_counts_a_skipped_level_heading_as_a_direct_child() {
        // `***` B right under `*` A is a direct child, as is `**` C; the
        // `***` D under C is not.
        let subtree = [
            entry(0, 1, true),
            entry(10, 3, true),
            entry(20, 2, true),
            entry(30, 3, true),
        ];
        let mut folds = Folds::from([0]);
        assert_eq!(folds.cycle(&subtree, END), Cycle::Children);
        assert_eq!(folds, Folds::from([10, 20]));
    }

    #[test]
    fn cycle_on_a_heading_opens_list_items_as_org_shows_them() {
        // An item folded at 5 in Top's own text, one at 15 in Child's.
        let subtree = [entry(0, 1, true), entry(10, 2, true)];
        let mut folds = Folds::from([0, 5, 15]);
        // CHILDREN shows Top's own text, items opened; Child folds whole.
        assert_eq!(folds.cycle(&subtree, 20), Cycle::Children);
        assert_eq!(folds, Folds::from([10, 15]));
        // SUBTREE opens everything to the subtree's end, and no further.
        folds.insert(25);
        assert_eq!(folds.cycle(&subtree, 20), Cycle::Subtree);
        assert_eq!(folds, Folds::from([25]));
    }

    #[test]
    fn cycle_rotates_a_list_item_like_a_heading() {
        // `- a` with text, its sub-items `- b` (with `- c` below it and no
        // text) and `- d` (one line).
        let items = [
            entry(0, 1, true),
            entry(10, 2, false),
            entry(20, 3, true),
            entry(30, 2, false),
        ];
        let mut folds = Folds::new();
        assert_eq!(folds.cycle(&items, 40), Cycle::Folded);
        assert_eq!(folds, Folds::from([0]));
        // CHILDREN folds `- b`, which has a sub-item; `- d` has nothing.
        assert_eq!(folds.cycle(&items, 40), Cycle::Children);
        assert_eq!(folds, Folds::from([10]));
        assert_eq!(folds.cycle(&items, 40), Cycle::Subtree);
        assert!(folds.is_empty());
        // One item of one line: nothing to fold.
        assert_eq!(folds.cycle(&[entry(30, 1, false)], 36), Cycle::Empty);
        // One with text but no sub-items toggles.
        let leaf = [entry(20, 1, true)];
        assert_eq!(folds.cycle(&leaf, 30), Cycle::Folded);
        assert_eq!(folds.cycle(&leaf, 30), Cycle::Subtree);
        assert!(folds.is_empty());
    }

    #[test]
    fn outline_cycling_keeps_block_and_drawer_folds_and_d_drops_drawers() {
        // A heading at 0 with a block at 5, a drawer at 7 and a child at 10.
        let subtree = [entry(0, 1, true), entry(10, 2, true)];
        let mut folds = Folds::from([0]);
        folds.set(5, Some(Fold::Block));
        folds.set(7, Some(Fold::Drawer));
        assert_eq!(folds.cycle(&subtree, 20), Cycle::Children);
        assert_eq!(folds.cycle(&subtree, 20), Cycle::Subtree);
        assert_eq!(folds.get(5), Some(Fold::Block));
        assert_eq!(folds.get(7), Some(Fold::Drawer));
        assert!(folds.open_drawers());
        assert_eq!(folds.get(7), None);
        assert_eq!(folds.get(5), Some(Fold::Block));
        assert!(!folds.open_drawers());
    }

    #[test]
    fn global_cycle_rotates_overview_contents_show_all() {
        let headings = [(0, 1), (10, 2), (20, 3), (30, 1)];
        let (overview, view) = Folds::new().global_cycle(&headings);
        assert_eq!(view, GlobalCycle::Overview);
        assert_eq!(overview, Folds::from([0, 10, 20, 30]));
        let (contents, view) = overview.global_cycle(&headings);
        assert_eq!(view, GlobalCycle::Contents);
        assert_eq!(
            contents,
            Folds::to_depth(headings, 3, DepthText::Hidden),
            "every heading shows, no text"
        );
        assert_eq!(contents.get(0), Some(Fold::Body));
        assert_eq!(contents.get(20), Some(Fold::Subtree));
        let (all, view) = contents.global_cycle(&headings);
        assert_eq!(view, GlobalCycle::ShowAll);
        assert!(all.is_empty());
        // Any other folds start again at OVERVIEW.
        assert_eq!(
            Folds::from([10]).global_cycle(&headings).1,
            GlobalCycle::Overview
        );
        // One level of headings: OVERVIEW is CONTENTS, so it goes to SHOW ALL.
        let flat = [(0, 1), (10, 1)];
        let (overview, _) = Folds::new().global_cycle(&flat);
        assert_eq!(overview.global_cycle(&flat).1, GlobalCycle::ShowAll);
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
