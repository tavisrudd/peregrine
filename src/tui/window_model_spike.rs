//! Executable design spike for source positions and Emacs-style window layout.
//! This is deliberately not wired into the live TUI yet.

use std::ops::Range;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BufferId(u32);

impl BufferId {
    /// A real, non-file buffer gives an otherwise empty window a valid view.
    const LAUNCHER: Self = Self(0);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Affinity {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SourcePos {
    buffer: BufferId,
    byte: usize,
    affinity: Affinity,
}

impl SourcePos {
    fn start(buffer: BufferId) -> Self {
        Self {
            buffer,
            byte: 0,
            affinity: Affinity::Before,
        }
    }

    fn at(buffer: BufferId, text: &str, byte: usize) -> Option<Self> {
        (byte <= text.len() && text.is_char_boundary(byte)).then_some(Self {
            buffer,
            byte,
            affinity: Affinity::Before,
        })
    }
}

#[derive(Clone, Debug)]
enum RowRun {
    Source {
        columns: Range<usize>,
        bytes: Range<usize>,
    },
    Inserted {
        columns: Range<usize>,
        anchor: SourcePos,
    },
}

impl RowRun {
    fn columns(&self) -> &Range<usize> {
        match self {
            Self::Source { columns, .. } | Self::Inserted { columns, .. } => columns,
        }
    }
}

/// A visible row's source map. Only visible rows need one of these maps.
struct RowMap<'a> {
    buffer: BufferId,
    source: &'a str,
    runs: Vec<RowRun>,
}

impl RowMap<'_> {
    fn hit(&self, column: usize) -> Option<SourcePos> {
        let run = self
            .runs
            .iter()
            .find(|run| run.columns().contains(&column))
            .or_else(|| self.runs.last().filter(|run| column == run.columns().end))?;
        match run {
            RowRun::Inserted { columns, anchor } => Some(SourcePos {
                affinity: if column - columns.start < (columns.end - columns.start).div_ceil(2) {
                    Affinity::Before
                } else {
                    Affinity::After
                },
                ..*anchor
            }),
            RowRun::Source { columns, bytes } => {
                let text = self.source.get(bytes.clone())?;
                let mut cell = columns.start;
                for (relative_byte, ch) in text.char_indices() {
                    let width = ch.width().unwrap_or(0);
                    if width == 0 {
                        continue;
                    }
                    let next = cell + width;
                    if column < next {
                        let after = width > 1 && column - cell >= width / 2;
                        return Some(SourcePos {
                            buffer: self.buffer,
                            byte: bytes.start
                                + relative_byte
                                + if after { ch.len_utf8() } else { 0 },
                            affinity: if after {
                                Affinity::After
                            } else {
                                Affinity::Before
                            },
                        });
                    }
                    cell = next;
                }
                Some(SourcePos {
                    buffer: self.buffer,
                    byte: bytes.end,
                    affinity: Affinity::After,
                })
            }
        }
    }

    fn cell_of(&self, pos: SourcePos) -> Option<usize> {
        if pos.buffer != self.buffer {
            return None;
        }
        self.runs.iter().find_map(|run| match run {
            RowRun::Source { columns, bytes } if (bytes.start..=bytes.end).contains(&pos.byte) => {
                let prefix = self.source.get(bytes.start..pos.byte)?;
                Some(
                    columns.start
                        + prefix
                            .chars()
                            .map(|ch| ch.width().unwrap_or(0))
                            .sum::<usize>(),
                )
            }
            RowRun::Inserted { columns, anchor } if anchor.byte == pos.byte => {
                Some(if pos.affinity == Affinity::After {
                    columns.end
                } else {
                    columns.start
                })
            }
            _ => None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowId(usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FrameId(usize);

/// A window ID is local to its frame; cross-frame commands use both IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowRef {
    frame: FrameId,
    window: WindowId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FocusTarget {
    Window(WindowRef),
    Minibuffer(FrameId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ModelineStyle {
    Active,
    Inactive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Axis {
    Rows,
    Columns,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Leaf(WindowId),
    Split {
        axis: Axis,
        first_share: u16,
        first: usize,
        second: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowRects {
    total: Rect,
    header: Rect,
    body: Rect,
    modeline: Rect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MapId(u32);

/// Map definitions are shared; each window owns its activation and prefix state.
#[derive(Clone, Debug, Eq, PartialEq)]
struct WindowKeymaps {
    major: MapId,
    minors: Vec<MapId>,
    contextual: Vec<MapId>,
    pending_prefix: Vec<u32>,
}

impl Default for WindowKeymaps {
    fn default() -> Self {
        Self {
            major: MapId(0),
            minors: Vec::new(),
            contextual: Vec::new(),
            pending_prefix: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct WindowState {
    buffer: BufferId,
    point: SourcePos,
    viewport: ViewportState,
    goal_column: usize,
    keymaps: WindowKeymaps,
    previous_views: Vec<SavedView>,
}

#[derive(Clone, Debug)]
struct SavedView {
    buffer: BufferId,
    point: SourcePos,
    viewport: ViewportState,
    goal_column: usize,
    keymaps: WindowKeymaps,
}

impl SavedView {
    fn at_start(buffer: BufferId) -> Self {
        let point = SourcePos::start(buffer);
        Self {
            buffer,
            point,
            viewport: ViewportState {
                start: point,
                horizontal_offset: 0,
                zoom_root: None,
            },
            goal_column: 0,
            keymaps: WindowKeymaps::default(),
        }
    }
}

impl WindowState {
    fn snapshot(&self) -> SavedView {
        SavedView {
            buffer: self.buffer,
            point: self.point,
            viewport: self.viewport,
            goal_column: self.goal_column,
            keymaps: self.keymaps.clone(),
        }
    }

    fn restore(&mut self, view: SavedView) {
        self.buffer = view.buffer;
        self.point = view.point;
        self.viewport = view.viewport;
        self.goal_column = view.goal_column;
        self.keymaps = view.keymaps;
    }

    fn show(&mut self, buffer: BufferId, point: SourcePos) {
        debug_assert_eq!(buffer, point.buffer);
        if self.buffer != buffer {
            self.previous_views.retain(|view| view.buffer != buffer);
            self.previous_views.insert(0, self.snapshot());
        }
        self.buffer = buffer;
        self.point = point;
        self.viewport.start = point;
        self.viewport.zoom_root = None;
        self.goal_column = 0;
        self.keymaps = WindowKeymaps::default();
    }

    fn show_saved(&mut self, buffer: BufferId) -> bool {
        let Some(index) = self
            .previous_views
            .iter()
            .position(|view| view.buffer == buffer)
        else {
            return false;
        };
        let view = self.previous_views.remove(index);
        self.previous_views.insert(0, self.snapshot());
        self.restore(view);
        true
    }
}

#[derive(Clone, Copy, Debug)]
struct ViewportState {
    start: SourcePos,
    horizontal_offset: usize,
    zoom_root: Option<SourcePos>,
}

struct FrameModel {
    id: FrameId,
    nodes: Vec<Node>,
    windows: Vec<WindowState>,
    root: usize,
    selected: WindowId,
    width: usize,
    height: usize,
    minibuffer_rows: usize,
    minibuffer_keymaps: WindowKeymaps,
}

impl FrameModel {
    const MIN_WIDTH: usize = 12;
    const MIN_HEIGHT: usize = 3; // header, one body row, modeline

    fn new(buffer: BufferId, point: SourcePos, width: usize, height: usize) -> Self {
        Self::new_with_id(FrameId(0), buffer, point, width, height)
    }

    fn new_with_id(
        id: FrameId,
        buffer: BufferId,
        point: SourcePos,
        width: usize,
        height: usize,
    ) -> Self {
        Self {
            id,
            nodes: vec![Node::Leaf(WindowId(0))],
            windows: vec![WindowState {
                buffer,
                point,
                viewport: ViewportState {
                    start: point,
                    horizontal_offset: 0,
                    zoom_root: None,
                },
                goal_column: 0,
                keymaps: WindowKeymaps::default(),
                previous_views: Vec::new(),
            }],
            root: 0,
            selected: WindowId(0),
            width,
            height,
            minibuffer_rows: 1,
            minibuffer_keymaps: WindowKeymaps::default(),
        }
    }

    fn selected_window(&self) -> WindowRef {
        WindowRef {
            frame: self.id,
            window: self.selected,
        }
    }

    fn select_window(&mut self, window: WindowId) -> bool {
        if !self
            .nodes
            .iter()
            .any(|node| matches!(node, Node::Leaf(id) if *id == window))
        {
            return false;
        }
        self.selected = window;
        true
    }

    fn split_selected(&mut self, axis: Axis) -> Option<WindowId> {
        let current = self
            .layout()
            .into_iter()
            .find(|(id, _)| *id == self.selected)?
            .1
            .total;
        let enough_space = match axis {
            Axis::Rows => current.height >= Self::MIN_HEIGHT * 2,
            Axis::Columns => current.width >= Self::MIN_WIDTH * 2 + 1,
        };
        if !enough_space {
            return None;
        }
        let leaf = self
            .nodes
            .iter()
            .position(|node| matches!(node, Node::Leaf(id) if *id == self.selected))
            .expect("selected window is live");
        let other = WindowId(self.windows.len());
        self.windows.push(self.windows[self.selected.0].clone());
        let first = self.nodes.len();
        self.nodes.push(Node::Leaf(self.selected));
        let second = self.nodes.len();
        self.nodes.push(Node::Leaf(other));
        self.nodes[leaf] = Node::Split {
            axis,
            first_share: 512,
            first,
            second,
        };
        Some(other)
    }

    fn path_to(&self, node: usize, window: WindowId, path: &mut Vec<usize>) -> bool {
        path.push(node);
        let found = match self.nodes[node] {
            Node::Leaf(id) => id == window,
            Node::Split { first, second, .. } => {
                self.path_to(first, window, path) || self.path_to(second, window, path)
            }
        };
        if !found {
            path.pop();
        }
        found
    }

    fn root_rect(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height.saturating_sub(self.minibuffer_rows),
        }
    }

    fn minimum(&self, node: usize) -> (usize, usize) {
        match self.nodes[node] {
            Node::Leaf(_) => (Self::MIN_WIDTH, Self::MIN_HEIGHT),
            Node::Split {
                axis: Axis::Rows,
                first,
                second,
                ..
            } => {
                let (a_width, a_height) = self.minimum(first);
                let (b_width, b_height) = self.minimum(second);
                (a_width.max(b_width), a_height + b_height)
            }
            Node::Split {
                axis: Axis::Columns,
                first,
                second,
                ..
            } => {
                let (a_width, a_height) = self.minimum(first);
                let (b_width, b_height) = self.minimum(second);
                (a_width + b_width + 1, a_height.max(b_height))
            }
        }
    }

    fn split_rects(&self, node: usize, rect: Rect) -> Option<(Rect, Rect)> {
        let Node::Split {
            axis,
            first_share,
            first,
            second,
        } = self.nodes[node]
        else {
            return None;
        };
        let first_minimum = self.minimum(first);
        let second_minimum = self.minimum(second);
        let (available, first_minimum, second_minimum, separator) = match axis {
            Axis::Rows => (rect.height, first_minimum.1, second_minimum.1, 0),
            Axis::Columns => (rect.width, first_minimum.0, second_minimum.0, 1),
        };
        if available < first_minimum + second_minimum + separator {
            return None;
        }
        let available = available - separator;
        let first_size = (available * usize::from(first_share) / 1024)
            .clamp(first_minimum, available - second_minimum);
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

    /// Positive delta grows the selected pane against its nearest split on this axis.
    fn resize_selected(&mut self, axis: Axis, delta_cells: isize) -> bool {
        let mut path = Vec::new();
        if !self.path_to(self.root, self.selected, &mut path) {
            return false;
        }
        let mut rect = self.root_rect();
        let mut target = None;
        for pair in path.windows(2) {
            let Node::Split {
                axis: current_axis,
                first,
                ..
            } = self.nodes[pair[0]]
            else {
                return false;
            };
            if current_axis == axis {
                target = Some((pair[0], rect, pair[1] == first));
            }
            let Some((a, b)) = self.split_rects(pair[0], rect) else {
                return false;
            };
            rect = if pair[1] == first { a } else { b };
        }
        let Some((node, rect, selected_first)) = target else {
            return false;
        };
        let Node::Split {
            first_share,
            first,
            second,
            ..
        } = self.nodes[node]
        else {
            return false;
        };
        let separator = usize::from(axis == Axis::Columns);
        let available = match axis {
            Axis::Rows => rect.height,
            Axis::Columns => rect.width,
        }
        .saturating_sub(separator);
        let first_minimum = self.minimum(first);
        let second_minimum = self.minimum(second);
        let (first_minimum, second_minimum) = match axis {
            Axis::Rows => (first_minimum.1, second_minimum.1),
            Axis::Columns => (first_minimum.0, second_minimum.0),
        };
        let first_size = available * usize::from(first_share) / 1024;
        let shift = if selected_first {
            delta_cells
        } else {
            -delta_cells
        };
        let new_first = (first_size as isize + shift).clamp(
            first_minimum as isize,
            (available - second_minimum) as isize,
        ) as usize;
        let Node::Split { first_share, .. } = &mut self.nodes[node] else {
            return false;
        };
        *first_share = (new_first * 1024 / available) as u16;
        true
    }

    fn minibuffer(&self) -> Rect {
        let height = self.minibuffer_rows.min(self.height);
        Rect {
            x: 0,
            y: self.height - height,
            width: self.width,
            height,
        }
    }

    fn layout_into(&self, visible: &mut Vec<(WindowId, WindowRects)>) {
        visible.clear();
        if visible.capacity() < self.windows.len() {
            visible.reserve(self.windows.len() - visible.capacity());
        }
        let root = self.root_rect();
        self.layout_node(self.root, root, visible);
    }

    fn layout(&self) -> Vec<(WindowId, WindowRects)> {
        let mut visible = Vec::new();
        self.layout_into(&mut visible);
        visible
    }

    fn contains_selected(&self, node: usize) -> bool {
        match self.nodes[node] {
            Node::Leaf(id) => id == self.selected,
            Node::Split { first, second, .. } => {
                self.contains_selected(first) || self.contains_selected(second)
            }
        }
    }

    fn selected_leaf_node(&self, node: usize) -> usize {
        match self.nodes[node] {
            Node::Leaf(_) => node,
            Node::Split { first, second, .. } => {
                self.selected_leaf_node(if self.contains_selected(first) {
                    first
                } else {
                    second
                })
            }
        }
    }

    fn layout_node(&self, node: usize, rect: Rect, visible: &mut Vec<(WindowId, WindowRects)>) {
        match self.nodes[node] {
            Node::Leaf(id) => {
                if rect.height < Self::MIN_HEIGHT || rect.width < Self::MIN_WIDTH {
                    return;
                }
                visible.push((
                    id,
                    WindowRects {
                        total: rect,
                        header: Rect { height: 1, ..rect },
                        body: Rect {
                            y: rect.y + 1,
                            height: rect.height - 2,
                            ..rect
                        },
                        modeline: Rect {
                            y: rect.y + rect.height - 1,
                            height: 1,
                            ..rect
                        },
                    },
                ));
            }
            Node::Split { first, second, .. } => {
                let Some((a, b)) = self.split_rects(node, rect) else {
                    self.layout_node(self.selected_leaf_node(node), rect, visible);
                    return;
                };
                self.layout_node(first, a, visible);
                self.layout_node(second, b, visible);
            }
        }
    }
}

/// Frame-local geometry and UI state; buffer IDs may be shared by all frames.
struct SessionModel {
    open_buffers: Vec<BufferId>,
    frames: Vec<FrameModel>,
    focus: FocusTarget,
}

impl SessionModel {
    fn new(buffer: BufferId, point: SourcePos, width: usize, height: usize) -> Self {
        Self {
            open_buffers: if buffer == BufferId::LAUNCHER {
                vec![BufferId::LAUNCHER]
            } else {
                vec![BufferId::LAUNCHER, buffer]
            },
            frames: vec![FrameModel::new_with_id(
                FrameId(0),
                buffer,
                point,
                width,
                height,
            )],
            focus: FocusTarget::Window(WindowRef {
                frame: FrameId(0),
                window: WindowId(0),
            }),
        }
    }

    fn create_frame(
        &mut self,
        buffer: BufferId,
        point: SourcePos,
        width: usize,
        height: usize,
    ) -> FrameId {
        if !self.open_buffers.contains(&buffer) {
            self.open_buffers.push(buffer);
        }
        let id = FrameId(self.frames.len());
        self.frames
            .push(FrameModel::new_with_id(id, buffer, point, width, height));
        id
    }

    fn selected_window(&self) -> WindowRef {
        self.frames[self.focused_frame().0].selected_window()
    }

    fn focused_frame(&self) -> FrameId {
        match self.focus {
            FocusTarget::Window(reference) => reference.frame,
            FocusTarget::Minibuffer(frame) => frame,
        }
    }

    fn clear_old_prefix(&mut self) {
        match self.focus {
            FocusTarget::Window(reference) => self.frames[reference.frame.0].windows
                [reference.window.0]
                .keymaps
                .pending_prefix
                .clear(),
            FocusTarget::Minibuffer(frame) => self.frames[frame.0]
                .minibuffer_keymaps
                .pending_prefix
                .clear(),
        }
    }

    fn focus_window(&mut self, reference: WindowRef) -> bool {
        let Some(frame) = self.frames.get(reference.frame.0) else {
            return false;
        };
        if !frame
            .nodes
            .iter()
            .any(|node| matches!(node, Node::Leaf(id) if *id == reference.window))
        {
            return false;
        }
        if self.focus != FocusTarget::Window(reference) {
            self.clear_old_prefix();
        }
        self.frames[reference.frame.0].select_window(reference.window);
        self.focus = FocusTarget::Window(reference);
        true
    }

    fn focus_minibuffer(&mut self, frame: FrameId) -> bool {
        if frame.0 >= self.frames.len() {
            return false;
        }
        if self.focus != FocusTarget::Minibuffer(frame) {
            self.clear_old_prefix();
        }
        self.focus = FocusTarget::Minibuffer(frame);
        true
    }

    fn select_frame(&mut self, frame: FrameId) -> bool {
        let Some(target) = self.frames.get(frame.0).map(FrameModel::selected_window) else {
            return false;
        };
        self.focus_window(target)
    }

    fn modeline_style(&self, reference: WindowRef) -> ModelineStyle {
        if self.focus == FocusTarget::Window(reference) {
            ModelineStyle::Active
        } else {
            ModelineStyle::Inactive
        }
    }

    fn window(&self, reference: WindowRef) -> Option<&WindowState> {
        let frame = self.frames.get(reference.frame.0)?;
        frame.windows.get(reference.window.0)
    }

    /// Bury affects only the selected window. Other windows may keep the buffer visible.
    fn bury_selected(&mut self) -> bool {
        let frame_id = self.focused_frame();
        let frame = &mut self.frames[frame_id.0];
        let window = &mut frame.windows[frame.selected.0];
        let buried = window.buffer;
        if buried == BufferId::LAUNCHER {
            return false;
        }
        let fallback = window
            .previous_views
            .iter()
            .cloned()
            .find(|view| view.buffer != buried && self.open_buffers.contains(&view.buffer))
            .unwrap_or_else(|| SavedView::at_start(BufferId::LAUNCHER));
        let old = window.snapshot();
        window
            .previous_views
            .retain(|view| view.buffer != fallback.buffer && view.buffer != buried);
        window.restore(fallback);
        window.previous_views.push(old);
        true
    }

    /// Full close removes a buffer from the session and replaces it in every frame.
    fn close_buffer(&mut self, closed: BufferId) -> bool {
        if closed == BufferId::LAUNCHER || !self.open_buffers.contains(&closed) {
            return false;
        }
        self.open_buffers.retain(|candidate| *candidate != closed);
        for frame in &mut self.frames {
            for window in &mut frame.windows {
                window.previous_views.retain(|view| view.buffer != closed);
                if window.buffer == closed {
                    let fallback = window
                        .previous_views
                        .iter()
                        .cloned()
                        .find(|view| self.open_buffers.contains(&view.buffer))
                        .unwrap_or_else(|| SavedView::at_start(BufferId::LAUNCHER));
                    window
                        .previous_views
                        .retain(|view| view.buffer != fallback.buffer);
                    window.restore(fallback);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_positions_reject_mid_codepoint_and_hit_wide_and_inserted_cells() {
        let source = "=A界=";
        let buffer = BufferId(7);
        assert!(SourcePos::at(buffer, source, 3).is_none());
        let row = RowMap {
            buffer,
            source,
            runs: vec![
                RowRun::Inserted {
                    columns: 0..1,
                    anchor: SourcePos::at(buffer, source, 1).unwrap(),
                },
                RowRun::Source {
                    columns: 1..4,
                    bytes: 1..5,
                },
            ],
        };
        assert_eq!(row.hit(0).unwrap().byte, 1);
        assert_eq!(row.hit(0).unwrap().affinity, Affinity::Before);
        assert_eq!(row.hit(1).unwrap().byte, 1);
        assert_eq!(row.hit(2).unwrap().byte, 2);
        assert_eq!(row.hit(3).unwrap().byte, 5);
        assert_eq!(row.hit(4).unwrap().byte, 5);
        assert_eq!(
            row.cell_of(SourcePos::at(buffer, source, 2).unwrap()),
            Some(2)
        );
        assert_eq!(
            row.cell_of(SourcePos::at(buffer, source, 5).unwrap()),
            Some(4)
        );
    }

    #[test]
    fn same_buffer_split_has_independent_point_and_per_window_chrome() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "0123456789", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 101, 31);
        let lower = frame.split_selected(Axis::Rows).unwrap();
        let right = frame.split_selected(Axis::Columns).unwrap();
        frame.windows[right.0].point.byte = 5;
        frame.windows[lower.0].viewport.start.byte = 8;
        frame.windows[right.0].goal_column = 9;
        frame.windows[right.0].viewport.horizontal_offset = 3;
        frame.windows[lower.0].viewport.zoom_root = Some(point);
        assert_eq!(frame.windows[0].point.byte, 0);
        assert_eq!(frame.windows[right.0].point.byte, 5);
        assert_eq!(frame.windows[lower.0].viewport.start.byte, 8);
        assert_eq!(frame.windows[0].viewport.start.byte, 0);
        assert_eq!(frame.windows[right.0].buffer, frame.windows[0].buffer);
        assert_eq!(frame.windows[right.0].goal_column, 9);
        assert_eq!(frame.windows[0].goal_column, 0);
        assert_eq!(frame.windows[right.0].viewport.horizontal_offset, 3);
        assert_eq!(frame.windows[0].viewport.horizontal_offset, 0);
        assert_eq!(frame.windows[lower.0].viewport.zoom_root, Some(point));
        assert_eq!(frame.windows[0].viewport.zoom_root, None);
        let panes = frame.layout();
        assert_eq!(panes.len(), 3);
        assert_eq!(
            panes
                .iter()
                .map(|(_, pane)| pane.body.height)
                .sum::<usize>(),
            39
        );
        for (_, pane) in panes {
            assert_eq!(pane.header.y, pane.total.y);
            assert_eq!(pane.modeline.y + 1, pane.total.y + pane.total.height);
            assert_eq!(pane.body.y, pane.header.y + 1);
            assert!(pane.modeline.y < frame.minibuffer().y);
        }
        assert_eq!(frame.minibuffer().y, 30);
        assert_eq!(frame.selected, WindowId(0));
    }

    #[test]
    fn narrow_terminal_suspends_a_split_without_destroying_window_state() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "abc", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 80, 24);
        let right = frame.split_selected(Axis::Columns).unwrap();
        frame.selected = right;
        frame.windows[right.0].point.byte = 2;
        frame.width = 20;
        assert_eq!(frame.layout().len(), 1);
        assert_eq!(frame.layout()[0].0, right);
        frame.width = 80;
        assert_eq!(frame.layout().len(), 2);
        assert_eq!(frame.windows[right.0].point.byte, 2);
        frame.minibuffer_rows = 4;
        assert_eq!(frame.minibuffer().y, 20);
    }

    #[test]
    fn nested_splits_resize_on_both_axes_without_moving_points() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "abc", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 100, 31);
        frame.split_selected(Axis::Rows).unwrap();
        frame.split_selected(Axis::Columns).unwrap();
        let before = frame.layout();
        let first = before.iter().find(|(id, _)| *id == WindowId(0)).unwrap().1;
        assert!(frame.resize_selected(Axis::Rows, 3));
        assert!(frame.resize_selected(Axis::Columns, 5));
        let after = frame.layout();
        let grown = after.iter().find(|(id, _)| *id == WindowId(0)).unwrap().1;
        assert!(grown.total.height >= first.total.height + 2);
        assert!(grown.total.width >= first.total.width + 4);
        assert!(after.iter().all(|(_, pane)| pane.body.height >= 1));
        assert!(after
            .iter()
            .all(|(_, pane)| pane.total.width >= FrameModel::MIN_WIDTH));
        assert_eq!(frame.windows[0].point, point);
    }

    #[test]
    fn resizing_a_nested_split_respects_the_whole_subtree_minimum() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "abc", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 80, 13);
        frame.split_selected(Axis::Rows).unwrap();
        frame.split_selected(Axis::Rows).unwrap();
        assert_eq!(frame.minimum(frame.root), (FrameModel::MIN_WIDTH, 9));
        assert_eq!(frame.layout().len(), 3);
        assert!(frame.resize_selected(Axis::Rows, -100));
        let panes = frame.layout();
        assert_eq!(panes.len(), 3);
        assert!(panes.iter().all(|(_, pane)| pane.body.height >= 1));
    }

    #[test]
    fn resizing_the_second_child_grows_it_and_keeps_the_first_visible() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "abc", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 80, 24);
        let right = frame.split_selected(Axis::Columns).unwrap();
        frame.selected = right;
        let before = frame
            .layout()
            .into_iter()
            .find(|(id, _)| *id == right)
            .unwrap()
            .1
            .total
            .width;
        assert!(frame.resize_selected(Axis::Columns, 5));
        let panes = frame.layout();
        let after = panes
            .iter()
            .find(|(id, _)| *id == right)
            .unwrap()
            .1
            .total
            .width;
        assert!(after >= before + 4);
        assert!(panes
            .iter()
            .all(|(_, pane)| pane.total.width >= FrameModel::MIN_WIDTH));
    }

    #[test]
    fn split_rejects_a_pane_that_cannot_show_two_headers_bodies_and_modelines() {
        let buffer = BufferId(1);
        let point = SourcePos::at(buffer, "abc", 0).unwrap();
        let mut frame = FrameModel::new(buffer, point, 20, 6);
        assert_eq!(frame.split_selected(Axis::Columns), None);
        assert_eq!(frame.split_selected(Axis::Rows), None);
        assert_eq!(frame.windows.len(), 1);
        assert_eq!(frame.layout().len(), 1);
    }

    #[test]
    fn frames_have_independent_trees_selection_geometry_and_minibuffers() {
        let buffer = BufferId(11);
        let source = "one two three";
        let origin = SourcePos::at(buffer, source, 0).unwrap();
        let later = SourcePos::at(buffer, source, 8).unwrap();
        let mut session = SessionModel::new(buffer, origin, 100, 30);
        let other = session.create_frame(buffer, later, 40, 14);
        assert_eq!(session.selected_window().frame, FrameId(0));
        assert_eq!(
            session.frames[0].split_selected(Axis::Columns),
            Some(WindowId(1))
        );
        session.frames[0].minibuffer_rows = 3;
        session.frames[other.0].minibuffer_rows = 2;
        session.frames[other.0].windows[0].viewport.start = later;
        assert_eq!(session.frames[0].layout().len(), 2);
        assert_eq!(session.frames[other.0].layout().len(), 1);
        assert_eq!(session.frames[0].minibuffer().y, 27);
        assert_eq!(session.frames[other.0].minibuffer().y, 12);
        assert_eq!(session.frames[0].windows[0].viewport.start, origin);
        assert!(session.select_frame(other));
        let selected = session.selected_window();
        assert_eq!(
            selected,
            WindowRef {
                frame: other,
                window: WindowId(0)
            }
        );
        assert_eq!(session.window(selected).unwrap().point, later);
        assert_eq!(session.window(selected).unwrap().buffer, buffer);
        assert_eq!(
            session
                .window(WindowRef {
                    frame: FrameId(0),
                    window: WindowId(0)
                })
                .unwrap()
                .point,
            origin
        );
    }

    #[test]
    fn bury_is_window_local_and_full_close_replaces_every_view_of_a_buffer() {
        let first = BufferId(1);
        let second = BufferId(2);
        let first_point = SourcePos::at(first, "abcdef", 3).unwrap();
        let first_start = SourcePos::at(first, "abcdef", 1).unwrap();
        let zoom_root = SourcePos::start(first);
        let mut session = SessionModel::new(first, first_point, 80, 24);
        let sibling = session.frames[0].split_selected(Axis::Columns).unwrap();
        let other_frame = session.create_frame(first, first_point, 40, 16);
        session.open_buffers.push(second);
        session.frames[other_frame.0].windows[0].show(second, SourcePos::start(second));
        session.frames[other_frame.0].windows[0].show(first, first_point);
        session.frames[0].windows[0].show(second, SourcePos::start(second));
        session.frames[0].windows[0].show(first, first_point);
        session.frames[0].windows[0].viewport.start = first_start;
        session.frames[0].windows[0].viewport.zoom_root = Some(zoom_root);
        session.frames[0].windows[0].viewport.horizontal_offset = 4;
        session.frames[0].windows[0].keymaps.major = MapId(10);
        session.frames[0].windows[0].keymaps.minors.push(MapId(20));

        assert!(session.bury_selected());
        assert_eq!(session.frames[0].windows[0].buffer, second);
        assert_eq!(session.frames[0].windows[0].viewport.zoom_root, None);
        assert_eq!(session.frames[0].windows[sibling.0].buffer, first);
        assert_eq!(session.frames[other_frame.0].windows[0].buffer, first);
        assert_eq!(
            session.frames[0].windows[sibling.0].viewport.zoom_root,
            None
        );
        assert!(session.open_buffers.contains(&first));

        assert!(session.frames[0].windows[0].show_saved(first));
        assert_eq!(session.frames[0].windows[0].point, first_point);
        assert_eq!(session.frames[0].windows[0].viewport.start, first_start);
        assert_eq!(
            session.frames[0].windows[0].viewport.zoom_root,
            Some(zoom_root)
        );
        assert_eq!(session.frames[0].windows[0].viewport.horizontal_offset, 4);
        assert_eq!(session.frames[0].windows[0].keymaps.major, MapId(10));
        assert_eq!(session.frames[0].windows[0].keymaps.minors, vec![MapId(20)]);
        assert_eq!(
            session.frames[0].windows[sibling.0].viewport.zoom_root,
            None
        );
        assert!(session.bury_selected());

        assert!(session.close_buffer(first));
        assert!(!session.open_buffers.contains(&first));
        assert_eq!(session.frames[0].windows[0].buffer, second);
        assert_eq!(
            session.frames[0].windows[sibling.0].buffer,
            BufferId::LAUNCHER
        );
        assert_eq!(session.frames[other_frame.0].windows[0].buffer, second);
        assert!(session
            .frames
            .iter()
            .flat_map(|frame| &frame.windows)
            .all(|window| window.buffer != first
                && window.point.buffer == window.buffer
                && !window
                    .previous_views
                    .iter()
                    .any(|view| view.buffer == first)));
        assert!(!session.close_buffer(first));
    }

    #[test]
    fn active_maps_and_prefixes_are_window_local() {
        let buffer = BufferId(1);
        let point = SourcePos::start(buffer);
        let mut session = SessionModel::new(buffer, point, 80, 24);
        let sibling = session.frames[0].split_selected(Axis::Columns).unwrap();
        let other_frame = session.create_frame(buffer, point, 40, 16);

        let first = &mut session.frames[0].windows[0].keymaps;
        first.major = MapId(1);
        first.minors.push(MapId(2));
        first.contextual.push(MapId(3));
        first.pending_prefix.push(u32::from('x'));
        let sibling_ref = WindowRef {
            frame: FrameId(0),
            window: sibling,
        };
        assert!(session.focus_window(sibling_ref));
        assert!(session.frames[0].windows[0]
            .keymaps
            .pending_prefix
            .is_empty());
        assert_eq!(session.frames[0].windows[0].keymaps.major, MapId(1));
        assert_eq!(session.frames[0].windows[0].keymaps.minors, vec![MapId(2)]);
        assert_eq!(session.frames[0].windows[sibling.0].keymaps.major, MapId(0));

        session.frames[0].windows[sibling.0].keymaps.major = MapId(4);
        session.frames[0].windows[sibling.0]
            .keymaps
            .pending_prefix
            .push(u32::from('g'));
        assert!(session.select_frame(other_frame));
        assert!(session.frames[0].windows[sibling.0]
            .keymaps
            .pending_prefix
            .is_empty());
        assert_eq!(
            session.frames[other_frame.0].windows[0].keymaps.major,
            MapId(0)
        );
        assert_eq!(session.frames[0].windows[sibling.0].keymaps.major, MapId(4));
        assert_eq!(
            session.frames[0].windows[0].keymaps.contextual,
            vec![MapId(3)]
        );
    }

    #[test]
    fn focus_controls_modeline_faces_and_minibuffer_keeps_window_selection() {
        let buffer = BufferId(1);
        let point = SourcePos::start(buffer);
        let mut session = SessionModel::new(buffer, point, 80, 24);
        let sibling = session.frames[0].split_selected(Axis::Columns).unwrap();
        let other_frame = session.create_frame(buffer, point, 40, 16);
        let first = WindowRef {
            frame: FrameId(0),
            window: WindowId(0),
        };
        let second = WindowRef {
            frame: FrameId(0),
            window: sibling,
        };
        let elsewhere = WindowRef {
            frame: other_frame,
            window: WindowId(0),
        };
        assert_eq!(session.modeline_style(first), ModelineStyle::Active);
        assert_eq!(session.modeline_style(second), ModelineStyle::Inactive);
        assert_eq!(session.modeline_style(elsewhere), ModelineStyle::Inactive);

        assert!(session.focus_window(second));
        assert_eq!(session.selected_window(), second);
        assert_eq!(session.modeline_style(first), ModelineStyle::Inactive);
        assert_eq!(session.modeline_style(second), ModelineStyle::Active);
        session.frames[0].windows[sibling.0]
            .keymaps
            .pending_prefix
            .push(u32::from('x'));
        assert!(session.focus_minibuffer(FrameId(0)));
        assert_eq!(session.focus, FocusTarget::Minibuffer(FrameId(0)));
        assert_eq!(session.selected_window(), second);
        assert_eq!(session.modeline_style(second), ModelineStyle::Inactive);
        assert!(session.frames[0].windows[sibling.0]
            .keymaps
            .pending_prefix
            .is_empty());
        session.frames[0]
            .minibuffer_keymaps
            .pending_prefix
            .push(u32::from('g'));
        assert!(session.focus_window(second));
        assert!(session.frames[0]
            .minibuffer_keymaps
            .pending_prefix
            .is_empty());
        assert_eq!(session.modeline_style(second), ModelineStyle::Active);

        assert!(session.focus_window(elsewhere));
        assert_eq!(session.modeline_style(second), ModelineStyle::Inactive);
        assert_eq!(session.modeline_style(elsewhere), ModelineStyle::Active);
        assert_eq!(session.frames[0].selected_window(), second);
    }
}
