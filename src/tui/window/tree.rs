//! A frame's split tree of content windows and its generational window arena.
//! Layout walks only the visible leaves; minima are cached per node.

use std::num::NonZeroUsize;

use super::{Rect, WindowId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) enum Axis {
    Rows,
    Columns,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Leaf(WindowId),
    Split {
        axis: Axis,
        first_numer: usize,
        first_denom: NonZeroUsize,
        first: usize,
        second: usize,
    },
    /// A node index returned to the free list by a deletion.
    Free,
}

/// A window slot's current generation, and its leaf node while it is live.
/// Deletion bumps the generation, so a stale handle never names a new window.
#[derive(Clone, Copy, Debug)]
struct Slot {
    generation: u32,
    node: Option<usize>,
}

pub(in crate::tui) struct WindowTree {
    nodes: Vec<Node>,
    /// Parallel, index-addressed tree metadata. Geometry reads minima directly.
    parents: Vec<Option<usize>>,
    minima: Vec<(usize, usize)>,
    free_nodes: Vec<usize>,
    slots: Vec<Slot>,
    root: usize,
    leaf_minimum: (usize, usize),
}

impl WindowTree {
    /// One leaf for `first`; `leaf_minimum` is a window's (columns, rows).
    pub(in crate::tui) fn new(first: WindowId, leaf_minimum: (usize, usize)) -> Self {
        let mut slots = vec![
            Slot {
                generation: 0,
                node: None,
            };
            first.slot() + 1
        ];
        slots[first.slot()] = Slot {
            generation: first.generation(),
            node: Some(0),
        };
        Self {
            nodes: vec![Node::Leaf(first)],
            parents: vec![None],
            minima: vec![leaf_minimum],
            free_nodes: Vec::new(),
            slots,
            root: 0,
            leaf_minimum,
        }
    }

    /// Whether `window` names a live window of this tree, generation included.
    pub(in crate::tui) fn contains(&self, window: WindowId) -> bool {
        self.leaf_node(window).is_some()
    }

    fn leaf_node(&self, window: WindowId) -> Option<usize> {
        self.slots
            .get(window.slot())
            .filter(|slot| slot.generation == window.generation())
            .and_then(|slot| slot.node)
    }

    /// The number of live windows.
    pub(in crate::tui) fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.node.is_some()).count()
    }

    /// The columns a window keeps beside another.
    pub(in crate::tui) fn leaf_columns(&self) -> usize {
        self.leaf_minimum.0
    }

    /// The minimum (columns, rows) of the whole tree.
    #[cfg_attr(not(test), allow(dead_code))] // used by the tests and the spike
    pub(in crate::tui) fn root_minimum(&self) -> (usize, usize) {
        self.minima[self.root]
    }

    fn allocate_node(&mut self, node: Node, parent: Option<usize>) -> usize {
        if let Some(index) = self.free_nodes.pop() {
            self.nodes[index] = node;
            self.parents[index] = parent;
            self.minima[index] = self.leaf_minimum;
            index
        } else {
            self.nodes.push(node);
            self.parents.push(parent);
            self.minima.push(self.leaf_minimum);
            self.nodes.len() - 1
        }
    }

    fn allocate_window(&mut self, node: usize) -> WindowId {
        if let Some(slot) = self.slots.iter().position(|slot| slot.node.is_none()) {
            self.slots[slot].node = Some(node);
            return WindowId::new(slot, self.slots[slot].generation);
        }
        self.slots.push(Slot {
            generation: 0,
            node: Some(node),
        });
        WindowId::new(self.slots.len() - 1, 0)
    }

    /// Split `window` in half along `axis`; it stays first, and the new
    /// window is returned. Space checks belong to the caller's layout policy.
    pub(in crate::tui) fn split(&mut self, window: WindowId, axis: Axis) -> Option<WindowId> {
        let leaf = self.leaf_node(window)?;
        let first = self.allocate_node(Node::Leaf(window), Some(leaf));
        let second = self.allocate_node(Node::Free, Some(leaf));
        let other = self.allocate_window(second);
        self.nodes[second] = Node::Leaf(other);
        self.slots[window.slot()].node = Some(first);
        self.nodes[leaf] = Node::Split {
            axis,
            first_numer: 1,
            first_denom: NonZeroUsize::new(2).unwrap(),
            first,
            second,
        };
        self.refresh_minima_from(leaf);
        Some(other)
    }

    /// Delete `window`, collapsing its parent onto the remaining sibling,
    /// which keeps its window IDs. The sole window cannot be deleted.
    pub(in crate::tui) fn delete(&mut self, window: WindowId) -> bool {
        let Some(leaf) = self.leaf_node(window) else {
            return false;
        };
        let Some(parent) = self.parents[leaf] else {
            return false;
        };
        let Node::Split { first, second, .. } = self.nodes[parent] else {
            unreachable!("a parent is a split");
        };
        let sibling = if first == leaf { second } else { first };
        // The sibling's subtree moves up into the parent's index.
        self.nodes[parent] = self.nodes[sibling];
        self.minima[parent] = self.minima[sibling];
        match self.nodes[parent] {
            Node::Leaf(id) => self.slots[id.slot()].node = Some(parent),
            Node::Split { first, second, .. } => {
                self.parents[first] = Some(parent);
                self.parents[second] = Some(parent);
            }
            Node::Free => unreachable!("a live sibling is not free"),
        }
        for index in [leaf, sibling] {
            self.nodes[index] = Node::Free;
            self.parents[index] = None;
            self.free_nodes.push(index);
        }
        let slot = &mut self.slots[window.slot()];
        slot.node = None;
        slot.generation = slot.generation.wrapping_add(1);
        if let Some(grandparent) = self.parents[parent] {
            self.refresh_minima_from(grandparent);
        }
        true
    }

    /// Keep only `window`, deleting every other window.
    pub(in crate::tui) fn delete_others(&mut self, window: WindowId) -> bool {
        if !self.contains(window) {
            return false;
        }
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.node.is_some() && index != window.slot() {
                slot.node = None;
                slot.generation = slot.generation.wrapping_add(1);
            }
        }
        self.nodes.clear();
        self.parents.clear();
        self.minima.clear();
        self.free_nodes.clear();
        self.nodes.push(Node::Leaf(window));
        self.parents.push(None);
        self.minima.push(self.leaf_minimum);
        self.root = 0;
        self.slots[window.slot()].node = Some(0);
        true
    }

    /// Every live window in tree order: left to right, top to bottom.
    pub(in crate::tui) fn windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        let mut stack = vec![self.root];
        std::iter::from_fn(move || {
            while let Some(node) = stack.pop() {
                match self.nodes[node] {
                    Node::Leaf(id) => return Some(id),
                    Node::Split { first, second, .. } => {
                        stack.push(second);
                        stack.push(first);
                    }
                    Node::Free => {}
                }
            }
            None
        })
    }

    /// The window after `window` in tree order, wrapping to the first.
    pub(in crate::tui) fn next(&self, window: WindowId) -> Option<WindowId> {
        if !self.contains(window) {
            return None;
        }
        let mut windows = self.windows();
        let first = windows.next()?;
        if first == window {
            return windows.next().or(Some(first));
        }
        let mut windows = self.windows().skip_while(|id| *id != window).skip(1);
        windows.next().or(Some(first))
    }

    fn refresh_minima_from(&mut self, start: usize) {
        let mut node = Some(start);
        while let Some(index) = node {
            let minimum = match self.nodes[index] {
                Node::Leaf(_) | Node::Free => self.leaf_minimum,
                Node::Split {
                    axis: Axis::Rows,
                    first,
                    second,
                    ..
                } => {
                    let (a_width, a_height) = self.minima[first];
                    let (b_width, b_height) = self.minima[second];
                    (a_width.max(b_width), a_height + b_height)
                }
                Node::Split {
                    axis: Axis::Columns,
                    first,
                    second,
                    ..
                } => {
                    let (a_width, a_height) = self.minima[first];
                    let (b_width, b_height) = self.minima[second];
                    (a_width + b_width + 1, a_height.max(b_height))
                }
            };
            if self.minima[index] == minimum && index != start {
                break;
            }
            self.minima[index] = minimum;
            node = self.parents[index];
        }
    }

    fn split_rects(&self, node: usize, rect: Rect) -> Option<(Rect, Rect)> {
        let Node::Split {
            axis,
            first_numer,
            first_denom,
            first,
            second,
        } = self.nodes[node]
        else {
            return None;
        };
        let first_minimum = self.minima[first];
        let second_minimum = self.minima[second];
        let (available, first_minimum, second_minimum, separator) = match axis {
            Axis::Rows => (rect.height, first_minimum.1, second_minimum.1, 0),
            Axis::Columns => (rect.width, first_minimum.0, second_minimum.0, 1),
        };
        if available < first_minimum + second_minimum + separator {
            return None;
        }
        let available = available - separator;
        let first_size = ((available as u128 * first_numer as u128) / first_denom.get() as u128)
            .min(available as u128) as usize;
        let first_size = first_size.clamp(first_minimum, available - second_minimum);
        let second_size = available - first_size;
        Some(match axis {
            Axis::Rows => (
                Rect {
                    height: first_size,
                    ..rect
                },
                Rect {
                    y: rect.y + first_size,
                    height: second_size,
                    ..rect
                },
            ),
            Axis::Columns => (
                Rect {
                    width: first_size,
                    ..rect
                },
                Rect {
                    x: rect.x + first_size + separator,
                    width: second_size,
                    ..rect
                },
            ),
        })
    }

    /// Positive delta grows `selected` against its nearest split on this axis.
    /// Parent metadata and rectangle lookup reuse the tree's existing storage.
    pub(in crate::tui) fn resize(
        &mut self,
        root: Rect,
        selected: WindowId,
        axis: Axis,
        delta_cells: isize,
    ) -> bool {
        let Some(mut child) = self.leaf_node(selected) else {
            return false;
        };
        // Suspended splits must not acquire new ratios from their expanded
        // fallback leaf rectangle.
        if self.node_rect(root, child).is_none() {
            return false;
        }
        while let Some(parent) = self.parents[child] {
            let Node::Split {
                axis: split_axis,
                first,
                ..
            } = self.nodes[parent]
            else {
                return false;
            };
            if split_axis == axis {
                let Some(rect) = self.node_rect(root, parent) else {
                    return false;
                };
                let Some(first_size) = self.first_size(parent, rect) else {
                    return false;
                };
                let shift = if first == child {
                    delta_cells
                } else {
                    delta_cells.saturating_neg()
                };
                let size = first_size.saturating_add_signed(shift);
                return self.set_first_size(parent, rect, size);
            }
            child = parent;
        }
        false
    }

    /// Move the divider on `window`'s trailing edge (its right edge for
    /// columns) to frame `position`, as dragging it with the mouse does,
    /// stopping where either side would go below its minimum. The split keeps
    /// the new ratio for later layouts. False when nothing moved.
    pub(in crate::tui) fn set_trailing_edge(
        &mut self,
        root: Rect,
        window: WindowId,
        axis: Axis,
        position: usize,
    ) -> bool {
        let Some(mut child) = self.leaf_node(window) else {
            return false;
        };
        // The nearest split along `axis` that `window` enters through its
        // first child: every split below it was entered through its second,
        // so its divider is the window's trailing edge.
        let node = loop {
            let Some(parent) = self.parents[child] else {
                return false;
            };
            if matches!(self.nodes[parent], Node::Split { axis: split, first, .. }
                if split == axis && first == child)
            {
                break parent;
            }
            child = parent;
        };
        let Some(rect) = self.node_rect(root, node) else {
            return false;
        };
        let start = match axis {
            Axis::Rows => rect.y,
            Axis::Columns => rect.x,
        };
        self.set_first_size(node, rect, position.saturating_sub(start))
    }

    /// Where `target` is laid out in `root`, walking down from the root
    /// without allocating; `None` when a split on the way does not fit.
    fn node_rect(&self, root: Rect, target: usize) -> Option<Rect> {
        let (mut node, mut rect) = (self.root, root);
        while node != target {
            let mut child = target;
            while self.parents[child]? != node {
                child = self.parents[child]?;
            }
            let Node::Split { first, .. } = self.nodes[node] else {
                return None;
            };
            let (a, b) = self.split_rects(node, rect)?;
            rect = if child == first { a } else { b };
            node = child;
        }
        Some(rect)
    }

    /// The size along its axis of split `node`'s first child in `rect`.
    fn first_size(&self, node: usize, rect: Rect) -> Option<usize> {
        let Node::Split { axis, .. } = self.nodes[node] else {
            return None;
        };
        let (first, _) = self.split_rects(node, rect)?;
        Some(match axis {
            Axis::Rows => first.height,
            Axis::Columns => first.width,
        })
    }

    /// Give split `node`, laid out in `rect`, a first child of `size` cells,
    /// clamped to both children's minima, and keep that as its exact ratio.
    /// False when the split does not fit or its first child keeps its size.
    fn set_first_size(&mut self, node: usize, rect: Rect, size: usize) -> bool {
        let Some(current) = self.first_size(node, rect) else {
            return false;
        };
        let Node::Split {
            axis,
            first,
            second,
            ..
        } = self.nodes[node]
        else {
            return false;
        };
        let (span, first_minimum, second_minimum, separator) = match axis {
            Axis::Rows => (rect.height, self.minima[first].1, self.minima[second].1, 0),
            Axis::Columns => (rect.width, self.minima[first].0, self.minima[second].0, 1),
        };
        let available = span - separator;
        let size = size.clamp(first_minimum, available - second_minimum);
        if size == current {
            return false;
        }
        let Node::Split {
            first_numer,
            first_denom,
            ..
        } = &mut self.nodes[node]
        else {
            return false;
        };
        *first_numer = size;
        *first_denom = NonZeroUsize::new(available).expect("a visible split has positive span");
        true
    }

    /// Give every split a share proportional to the windows on each side, so
    /// equal windows get equal space, as Emacs's `balance-windows`. Windows
    /// and their buffers are untouched.
    pub(in crate::tui) fn balance(&mut self) {
        self.balance_node(self.root);
    }

    /// Balances the subtree at `node`; returns its leaf count.
    fn balance_node(&mut self, node: usize) -> usize {
        let Node::Split { first, second, .. } = self.nodes[node] else {
            return 1;
        };
        let first_leaves = self.balance_node(first);
        let second_leaves = self.balance_node(second);
        let total = first_leaves + second_leaves;
        if let Node::Split {
            first_numer,
            first_denom,
            ..
        } = &mut self.nodes[node]
        {
            *first_numer = first_leaves;
            *first_denom = NonZeroUsize::new(total).expect("a split has two leaves");
        }
        total
    }

    /// Visible leaf rectangles in tree order, with dividers between columns.
    /// A split that cannot fit its minima shows only the subtree holding
    /// `selected` (or its first leaf); hidden windows keep their state.
    /// Warm calls reuse both buffers and allocate nothing.
    pub(in crate::tui) fn layout_into(
        &self,
        root: Rect,
        selected: WindowId,
        visible: &mut Vec<(WindowId, Rect)>,
        dividers: &mut Vec<Rect>,
        stack: &mut Vec<(usize, Rect)>,
    ) {
        visible.clear();
        dividers.clear();
        stack.clear();
        stack.push((self.root, root));
        while let Some((node, rect)) = stack.pop() {
            match self.nodes[node] {
                Node::Leaf(id) => {
                    if rect.height != 0 && rect.width != 0 {
                        visible.push((id, rect));
                    }
                }
                Node::Split {
                    axis,
                    first,
                    second,
                    ..
                } => {
                    if let Some((a, b)) = self.split_rects(node, rect) {
                        if axis == Axis::Columns {
                            dividers.push(Rect {
                                x: a.x + a.width,
                                width: 1,
                                ..rect
                            });
                        }
                        stack.push((second, b));
                        stack.push((first, a));
                    } else {
                        stack.push((self.shown_leaf_node(node, selected), rect));
                    }
                }
                Node::Free => {}
            }
        }
    }

    fn shown_leaf_node(&self, node: usize, selected: WindowId) -> usize {
        if let Some(leaf) = self.leaf_node(selected) {
            let mut ancestor = Some(leaf);
            while let Some(index) = ancestor {
                if index == node {
                    return leaf;
                }
                ancestor = self.parents[index];
            }
        }
        let mut cursor = node;
        while let Node::Split { first, .. } = self.nodes[cursor] {
            cursor = first;
        }
        cursor
    }
}

#[cfg(test)]
mod tests {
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

    fn layout(
        tree: &WindowTree,
        rect: Rect,
        selected: WindowId,
    ) -> (Vec<(WindowId, Rect)>, Vec<Rect>) {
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
}
