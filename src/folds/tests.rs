use super::{Cycle, CycleEntry, DepthText, Fold, Folds, GlobalCycle};
#[test]
fn shared_snapshots_are_cheap_and_mutations_stay_independent() {
    let original = super::Folds::from([3, 19]);
    let (mut snapshot, allocations) = crate::alloc_count::count_allocations(|| original.clone());
    assert_eq!(allocations, 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        snapshot.merge(&super::Folds::<usize>::new(), |_| true);
        snapshot.extend(std::iter::empty());
    });
    assert_eq!(allocations, 0);
    assert_eq!(snapshot, original);
    snapshot.remove(&3);
    assert!(original.contains(&3));
    assert!(!snapshot.contains(&3));
    assert!(snapshot.contains(&19));
    let (_, allocations) = crate::alloc_count::count_allocations(super::Folds::<usize>::new);
    assert_eq!(allocations, 0);
    assert_eq!(super::Folds::<usize>::new(), super::Folds::default());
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
    assert_eq!(Folds::<usize>::new().shown_depth([]), 0);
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
