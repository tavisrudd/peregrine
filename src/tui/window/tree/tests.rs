use super::*;

const MINIMUM: (usize, usize) = (12, 3);

fn root(width: usize, height: usize) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

fn layout(tree: &WindowTree, rect: Rect, selected: WindowId) -> (Vec<(WindowId, Rect)>, Vec<Rect>) {
    let (mut visible, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    tree.layout_into(rect, selected, &mut visible, &mut dividers, &mut stack);
    (visible, dividers)
}

#[test]
fn row_splits_share_boundary_without_consuming_an_extra_separator() {
    let first = WindowId::FIRST;
    let mut tree = WindowTree::new(first, MINIMUM);
    let lower = tree.split(first, Axis::Rows).unwrap();
    let (visible, dividers) = layout(&tree, root(54, 6), first);
    assert_eq!(
        visible,
        vec![
            (first, root(54, 3)),
            (
                lower,
                Rect {
                    y: 3,
                    ..root(54, 3)
                }
            )
        ]
    );
    assert!(dividers.is_empty());
    let (hidden, _) = layout(&tree, root(54, 5), lower);
    assert_eq!(hidden, vec![(lower, root(54, 5))]);
    assert!(tree.set_trailing_edge(root(54, 20), first, Axis::Rows, 2));
    let (clamped, _) = layout(&tree, root(54, 20), first);
    assert_eq!(clamped[0].1.height, 3);
    assert_eq!(clamped[1].1.height, 17);
}

#[test]
fn split_delete_and_collapse_keep_the_survivor_and_reject_stale_handles() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, MINIMUM);
    assert!(!tree.delete(first), "the sole window stays");
    let right = tree.split(first, Axis::Columns).unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree.windows().collect::<Vec<_>>(), vec![first, right]);
    assert_eq!(tree.next(first), Some(right));
    assert_eq!(tree.next(right), Some(first));
    let (visible, dividers) = layout(&tree, root(81, 10), first);
    assert_eq!(
        visible,
        vec![
            (
                first,
                Rect {
                    x: 0,
                    y: 0,
                    width: 40,
                    height: 10
                }
            ),
            (
                right,
                Rect {
                    x: 41,
                    y: 0,
                    width: 40,
                    height: 10
                }
            ),
        ]
    );
    assert_eq!(
        dividers,
        vec![Rect {
            x: 40,
            y: 0,
            width: 1,
            height: 10
        }]
    );
    assert!(tree.delete(right));
    assert!(!tree.contains(right));
    assert!(!tree.delete(right), "a deleted handle is stale");
    assert_eq!(tree.next(right), None);
    assert_eq!(tree.len(), 1);
    assert_eq!(
        layout(&tree, root(81, 10), first).0,
        vec![(first, root(81, 10))]
    );
    // The slot is reused under a new generation, never as the old handle.
    let again = tree.split(first, Axis::Columns).unwrap();
    assert_eq!(again.slot(), right.slot());
    assert_ne!(again, right);
    assert!(!tree.contains(right) && tree.contains(again));
    // Deleting the first window collapses onto the right one, keeping its ID.
    assert!(tree.delete(first));
    assert_eq!(tree.windows().collect::<Vec<_>>(), vec![again]);
    assert_eq!(tree.root_minimum(), MINIMUM);
    assert_eq!(
        layout(&tree, root(81, 10), again).0,
        vec![(again, root(81, 10))]
    );
}

#[test]
fn delete_others_keeps_one_window_and_invalidates_the_rest() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, MINIMUM);
    let right = tree.split(first, Axis::Columns).unwrap();
    let lower = tree.split(right, Axis::Rows).unwrap();
    assert_eq!(tree.len(), 3);
    assert!(tree.delete_others(right));
    assert_eq!(tree.windows().collect::<Vec<_>>(), vec![right]);
    assert!(!tree.contains(first) && !tree.contains(lower));
    assert_eq!(
        layout(&tree, root(50, 9), right).0,
        vec![(right, root(50, 9))]
    );
}

#[test]
fn a_split_that_does_not_fit_shows_only_the_selected_window() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, (40, 3));
    let right = tree.split(first, Axis::Columns).unwrap();
    for (width, shown) in [
        (80, vec![right]),
        (54, vec![right]),
        (81, vec![first, right]),
    ] {
        let ids: Vec<_> = layout(&tree, root(width, 10), right)
            .0
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, shown, "width {width}");
    }
    let (visible, dividers) = layout(&tree, root(54, 10), first);
    assert_eq!(visible, vec![(first, root(54, 10))]);
    assert!(dividers.is_empty());
    assert!(tree.contains(right), "a hidden window keeps its identity");
}

/// The width of each visible window and the divider columns.
fn widths(tree: &WindowTree, width: usize, selected: WindowId) -> (Vec<usize>, Vec<usize>) {
    let (visible, dividers) = layout(tree, root(width, 10), selected);
    (
        visible.iter().map(|(_, rect)| rect.width).collect(),
        dividers.iter().map(|divider| divider.x).collect(),
    )
}

#[test]
fn dragging_the_trailing_edge_keeps_minima_and_the_ratio() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, (40, 3));
    let right = tree.split(first, Axis::Columns).unwrap();
    let frame = root(121, 10);
    assert_eq!(widths(&tree, 121, first), (vec![60, 60], vec![60]));
    // The divider follows the pointer, one column at a time.
    assert!(tree.set_trailing_edge(frame, first, Axis::Columns, 61));
    assert_eq!(widths(&tree, 121, first), (vec![61, 59], vec![61]));
    assert!(tree.set_trailing_edge(frame, first, Axis::Columns, 70));
    assert_eq!(widths(&tree, 121, first), (vec![70, 50], vec![70]));
    assert!(
        !tree.set_trailing_edge(frame, first, Axis::Columns, 70),
        "a press without motion changes nothing"
    );
    // Each window keeps 40 columns: the divider stops there.
    assert!(tree.set_trailing_edge(frame, first, Axis::Columns, 119));
    assert_eq!(widths(&tree, 121, first), (vec![80, 40], vec![80]));
    assert!(tree.set_trailing_edge(frame, first, Axis::Columns, 0));
    assert_eq!(widths(&tree, 121, first), (vec![40, 80], vec![40]));
    assert!(
        !tree.set_trailing_edge(frame, right, Axis::Columns, 60),
        "the right window has no divider on its right edge"
    );
    // The ratio scales with the frame and survives a narrow frame that
    // shows one window.
    tree.set_trailing_edge(frame, first, Axis::Columns, 90);
    assert_eq!(widths(&tree, 121, first), (vec![80, 40], vec![80]));
    tree.set_trailing_edge(frame, first, Axis::Columns, 75);
    assert_eq!(widths(&tree, 241, first), (vec![150, 90], vec![150]));
    assert_eq!(widths(&tree, 54, first), (vec![54], vec![]));
    assert_eq!(widths(&tree, 121, first), (vec![75, 45], vec![75]));
    assert_eq!(
        widths(&tree, 90, first),
        (vec![49, 40], vec![49]),
        "a smaller frame clamps to the minimum"
    );
    assert_eq!(widths(&tree, 121, first), (vec![75, 45], vec![75]));
}

#[test]
fn warm_layout_does_not_allocate() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, (40, 3));
    tree.split(first, Axis::Columns).unwrap();
    let (mut visible, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    tree.layout_into(
        root(200, 30),
        first,
        &mut visible,
        &mut dividers,
        &mut stack,
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [200, 54, 81, 160] {
            tree.layout_into(
                root(width, 30),
                first,
                &mut visible,
                &mut dividers,
                &mut stack,
            );
            std::hint::black_box(&visible);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn dragging_the_trailing_edge_does_not_allocate() {
    let first = WindowId::new(0, 0);
    let mut tree = WindowTree::new(first, (40, 3));
    let right = tree.split(first, Axis::Columns).unwrap();
    tree.split(right, Axis::Rows).unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for column in [61, 70, 119, 0, 60, 60] {
            std::hint::black_box(tree.set_trailing_edge(
                root(121, 30),
                first,
                Axis::Columns,
                column,
            ));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn nested_resize_uses_nearest_axis_parent_and_clamps_each_subtree() {
    let first = WindowId::FIRST;
    let mut tree = WindowTree::new(first, MINIMUM);
    let right = tree.split(first, Axis::Columns).unwrap();
    let lower = tree.split(first, Axis::Rows).unwrap();
    let lower_right = tree.split(lower, Axis::Columns).unwrap();
    let rect = root(101, 24);
    let before = layout(&tree, rect, lower).0;
    assert!(tree.resize(rect, lower, Axis::Columns, 3));
    let after = layout(&tree, rect, lower).0;
    assert_eq!(after[0], before[0], "upper sibling keeps its geometry");
    assert_eq!(after[3].0, right);
    assert_eq!(after[3], before[3], "outer column split stays fixed");
    assert_eq!(after[1].1.width, before[1].1.width + 3);
    assert_eq!(after[2].0, lower_right);
    assert_eq!(after[2].1.width, before[2].1.width - 3);
    assert!(tree.resize(rect, lower_right, Axis::Columns, isize::MAX));
    assert_eq!(layout(&tree, rect, lower).0[1].1.width, MINIMUM.0);
    assert!(!tree.resize(rect, lower_right, Axis::Columns, 1));
    assert!(!tree.resize(rect, lower_right, Axis::Columns, 0));
    assert!(tree.resize(rect, lower, Axis::Rows, isize::MIN));
    assert_eq!(layout(&tree, rect, lower).0[1].1.height, MINIMUM.1);
    assert!(!tree.resize(rect, lower, Axis::Rows, -1));
    assert!(tree.resize(rect, lower, Axis::Rows, 1));
    assert_eq!(layout(&tree, rect, lower).0[0].1.height, 20);
}

#[test]
fn row_drag_tracks_the_upper_subtree_edge_and_preserves_suspended_ratios() {
    let first = WindowId::FIRST;
    let mut tree = WindowTree::new(first, MINIMUM);
    let lower = tree.split(first, Axis::Rows).unwrap();
    let upper_right = tree.split(first, Axis::Columns).unwrap();
    let rect = root(101, 24);
    assert!(tree.set_trailing_edge(rect, upper_right, Axis::Rows, 17));
    let expected = layout(&tree, rect, first).0;
    assert_eq!(expected[0].1.height, 17);
    assert_eq!(expected[1].1.height, 17);
    assert_eq!(expected[2].0, lower);
    assert_eq!(expected[2].1.y, 17);
    assert!(!tree.set_trailing_edge(rect, lower, Axis::Rows, 8));
    assert!(!tree.resize(root(20, 24), first, Axis::Rows, 1));
    assert!(!tree.resize(root(101, 5), first, Axis::Rows, 1));
    assert_eq!(layout(&tree, rect, first).0, expected);
    assert!(tree.set_trailing_edge(rect, first, Axis::Rows, usize::MAX));
    assert_eq!(layout(&tree, rect, first).0[2].1.height, MINIMUM.1);
    assert!(!tree.set_trailing_edge(rect, first, Axis::Rows, usize::MAX));
    assert!(tree.set_trailing_edge(rect, first, Axis::Rows, 0));
    assert_eq!(layout(&tree, rect, first).0[0].1.height, MINIMUM.1);
}

#[test]
fn warm_nested_keyboard_resize_and_both_axis_drags_do_not_allocate() {
    let first = WindowId::FIRST;
    let mut tree = WindowTree::new(first, MINIMUM);
    tree.split(first, Axis::Rows).unwrap();
    tree.split(first, Axis::Columns).unwrap();
    let rect = root(101, 24);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            for axis in [Axis::Rows, Axis::Columns] {
                std::hint::black_box(tree.resize(rect, first, axis, 1));
                std::hint::black_box(tree.resize(rect, first, axis, -1));
                std::hint::black_box(tree.set_trailing_edge(rect, first, axis, 10));
                std::hint::black_box(tree.set_trailing_edge(rect, first, axis, 15));
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn deep_nested_splits_update_cached_minima_without_recursion() {
    fn reference_minimum(tree: &WindowTree, node: usize) -> (usize, usize) {
        match tree.nodes[node] {
            Node::Leaf(_) | Node::Free => MINIMUM,
            Node::Split {
                axis,
                first,
                second,
                ..
            } => {
                let a = reference_minimum(tree, first);
                let b = reference_minimum(tree, second);
                match axis {
                    Axis::Rows => (a.0.max(b.0), a.1 + b.1),
                    Axis::Columns => (a.0 + b.0 + 1, a.1.max(b.1)),
                }
            }
        }
    }
    let mut selected = WindowId::new(0, 0);
    let mut tree = WindowTree::new(selected, MINIMUM);
    let rect = root(1 << 20, 1 << 20);
    for depth in 0..12 {
        let axis = if depth % 2 == 0 {
            Axis::Columns
        } else {
            Axis::Rows
        };
        selected = tree.split(selected, axis).unwrap();
        for node in 0..tree.nodes.len() {
            assert_eq!(tree.minima[node], reference_minimum(&tree, node));
        }
        assert_eq!(layout(&tree, rect, selected).0.len(), depth + 2);
    }
    let before = tree.minima.clone();
    assert!(tree.resize(rect, selected, Axis::Columns, 1));
    assert!(tree.resize(rect, selected, Axis::Rows, -1));
    assert_eq!(
        tree.minima, before,
        "divider resize changes ratios, not constraints"
    );
    // Deleting back down keeps every cached minimum exact.
    while tree.len() > 1 {
        let last = tree.windows().last().unwrap();
        assert!(tree.delete(last));
        for node in 0..tree.nodes.len() {
            if !matches!(tree.nodes[node], Node::Free) {
                assert_eq!(tree.minima[node], reference_minimum(&tree, node));
            }
        }
    }
    assert_eq!(tree.root_minimum(), MINIMUM);
}
