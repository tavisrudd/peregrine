//! Frame-owned geometry and focus, including the summoned outline companion.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use std::{io, time::Instant};

use super::{
    canvas::Canvas,
    faces,
    keymap::Command,
    motion::{Moved, OutlineMotion, PointMotion},
    outline_tree::Companion,
    Mark,
};

use super::{canvas::Rect, ScreenSize, HEADER_ROWS};

mod input_region;
pub(super) use input_region::InputRegion;

mod responsive;
mod tree;
pub(super) use responsive::{
    BodyMinimum, CandidateCapacity, DisplayRequirement, IconLabelRequest, LayoutRequest,
    LinkPreviewSpace, LocationScope, MarkContextRequest, MarkLocationBudgetRequest,
    MarkLocationFitRequest, MeasuredItems, ModalLayout, ModalRequest, PanelSpace, PrefixMenuFit,
    QueryPromptRequest, ResponsivePolicy, RightNoticeDecision, RightNoticeRequest,
};
pub(super) use tree::{Axis, WindowTree};

/// A window's typed memo for immutable geometry. Callers supply all policy
/// inputs and defer expensive header-boundary queries until a cache miss.
pub(super) struct LayoutCache<K: Copy> {
    cached: std::cell::RefCell<Option<(K, FrameLayout)>>,
}

impl<K: Copy> Default for LayoutCache<K> {
    fn default() -> Self {
        Self {
            cached: std::cell::RefCell::new(None),
        }
    }
}

impl<K: Copy + PartialEq> LayoutCache<K> {
    pub(super) fn get(&self, key: K, resolve: impl FnOnce() -> FrameLayout) -> FrameLayout {
        // Compare the key in place; copying the entire cached key/layout just
        // to test a hit defeats the prepared layout's purpose.
        if let Some((previous, layout)) = self.cached.borrow().as_ref() {
            if previous == &key {
                return *layout;
            }
        }
        let layout = resolve();
        *self.cached.borrow_mut() = Some((key, layout));
        layout
    }
}

/// Geometry depends on the viewport and producer/policy facts, not point.
/// Keep the header's point offset exclusively in its range-reuse decision.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LayoutKey {
    top: usize,
    projection: u64,
    outline: u64,
    folds: u64,
    narrowing: Option<(usize, usize)>,
    theme: u64,
    pending: bool,
    headerless: bool,
    // Compare the larger responsive request after the cheap facts above.
    geometry: LayoutInputs,
}

impl From<super::header_line::HeaderInputs> for LayoutKey {
    fn from(inputs: super::header_line::HeaderInputs) -> Self {
        let super::header_line::HeaderInputs {
            offset: _,
            top,
            projection,
            outline,
            folds,
            narrowing,
            theme,
            geometry,
            pending,
            headerless,
        } = inputs;
        Self {
            top,
            projection,
            outline,
            folds,
            narrowing,
            theme,
            pending,
            headerless,
            geometry,
        }
    }
}

/// Complete responsive request identity without resolving geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LayoutInputs {
    frame: FrameId,
    window: WindowId,
    surface: Rect,
    panel: PanelSpace,
    minimum_body: usize,
    companion: bool,
    link_preview: LinkPreviewSpace,
    link_preview_min_columns: usize,
    focus_tree: Option<bool>,
    tree_share: Option<TreeShare>,
}

impl From<LayoutRequest> for LayoutInputs {
    fn from(request: LayoutRequest) -> Self {
        // Exhaustive destructuring keeps new responsive inputs from silently
        // escaping the cache key when LayoutRequest grows.
        let LayoutRequest {
            frame,
            window,
            surface,
            panel,
            minimum_body,
            companion,
            link_preview,
            link_preview_min_columns,
            focus_tree,
            tree_share,
        } = request;
        Self {
            frame,
            window,
            surface,
            panel,
            minimum_body: minimum_body.0,
            companion,
            link_preview,
            link_preview_min_columns,
            focus_tree,
            tree_share,
        }
    }
}

/// Borrowed window input displayed in the frame minibuffer. The window
/// retains the query and cursor while a frame overlay temporarily owns input.
#[derive(Clone, Copy)]
pub(super) struct MinibufferPrompt<'a> {
    pub label: &'static str,
    pub query: &'a str,
    pub cursor_byte: usize,
    pub label_face: faces::FaceId,
    pub suppressed_attrs: u16,
}

/// A window-owned notice shown after the focused minibuffer query. The
/// placement and face are explicit so ordinary echo messages keep defaults.
#[derive(Clone, Copy)]
pub(super) struct MinibufferNotice<'a> {
    pub text: &'a str,
    pub query_gap: usize,
    pub face: faces::FaceId,
}

impl<'a> MinibufferNotice<'a> {
    pub(super) fn echo(text: &'a str) -> Self {
        Self {
            text,
            query_gap: 2,
            face: faces::SEARCH_RESULT,
        }
    }
}

pub(super) trait WindowInput {
    fn minibuffer_notice(&self) -> Option<MinibufferNotice<'_>> {
        None
    }
    fn minibuffer_prompt(&self) -> Option<MinibufferPrompt<'_>> {
        None
    }
}

/// A searchable entry surface and its independent buffer preview, inside
/// their owning window's body. Preview dimensions include its own chrome.
#[derive(Clone, Copy, Debug)]
pub(super) struct EntryPreviewLayout {
    pub entries: Rect,
    pub preview: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EntryPreviewPlacement {
    #[default]
    Responsive,
    Above,
}

impl ResponsivePolicy {
    pub(super) fn entry_preview(
        body: Rect,
        placement: EntryPreviewPlacement,
    ) -> EntryPreviewLayout {
        const SIDE_BY_SIDE_COLUMNS: usize = 80;
        const MIN_PREVIEW_ROWS: usize = 4;
        const MIN_ENTRY_ROWS: usize = 3;

        if placement == EntryPreviewPlacement::Responsive
            && body.width >= SIDE_BY_SIDE_COLUMNS
            && body.height >= MIN_PREVIEW_ROWS
        {
            // Multiply after dividing so even extreme rectangle dimensions
            // cannot overflow. The separator belongs to neither allocation.
            let entry_width = body.width / 5 * 2;
            return EntryPreviewLayout {
                entries: Rect {
                    width: entry_width,
                    ..body
                },
                preview: Rect {
                    x: body.x.saturating_add(entry_width).saturating_add(1),
                    width: body.width.saturating_sub(entry_width + 1),
                    ..body
                },
            };
        }
        let preview_height = if body.width > 0 && body.height >= MIN_PREVIEW_ROWS + MIN_ENTRY_ROWS {
            (body.height / 2)
                .max(MIN_PREVIEW_ROWS)
                .min(body.height.saturating_sub(MIN_ENTRY_ROWS))
        } else {
            0
        };
        EntryPreviewLayout {
            preview: Rect {
                height: preview_height,
                ..body
            },
            entries: Rect {
                y: body.y.saturating_add(preview_height),
                height: body.height.saturating_sub(preview_height),
                ..body
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct FrameId(pub usize);

/// A generational handle from the frame's window arena: deleting a window
/// bumps its slot's generation, so a stale handle never names a new window.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct WindowId {
    slot: u32,
    generation: u32,
}

impl WindowId {
    /// The first window of a frame.
    pub(super) const FIRST: Self = Self::new(0, 0);

    pub(super) const fn new(slot: usize, generation: u32) -> Self {
        Self {
            slot: slot as u32,
            generation,
        }
    }

    /// A first-generation handle for a slot, for fixtures that need distinct
    /// windows without an arena.
    #[cfg(test)]
    pub(super) const fn at(slot: usize) -> Self {
        Self::new(slot, 0)
    }

    pub(super) fn slot(self) -> usize {
        self.slot as usize
    }

    pub(super) fn generation(self) -> u32 {
        self.generation
    }

    /// The external form, which names the generation as `BufferId::wire` does.
    pub(super) fn wire(self) -> String {
        format!("w{}:{}", self.slot, self.generation)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct WindowRef {
    pub frame: FrameId,
    pub window: WindowId,
}
impl WindowRef {
    pub(super) const PRIMARY: Self = Self {
        frame: FrameId(0),
        window: WindowId::FIRST,
    };
}

/// Keyboard focus: a content window, or the outline companion it owns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FocusTarget {
    Window(WindowId),
    Companion(WindowId),
}

impl FocusTarget {
    pub(super) fn window(self) -> WindowId {
        match self {
            Self::Window(window) | Self::Companion(window) => window,
        }
    }
}

/// Selection is retained by the frame independently of its geometry and
/// buffer switches. Focus changes go through `select_window` only.
pub(super) struct Frame {
    id: FrameId,
    selected: WindowId,
    focus: FocusTarget,
    windows: WindowTree,
    /// Each window's dragged tree width; a window absent here uses the
    /// default companion width.
    tree_shares: Vec<(WindowId, TreeShare)>,
}

/// A content window's default minimum width beside another, as Emacs's
/// `window-min-width`; the `windows.min-width` setting changes it (window
/// plan, =decision-window-min-width=).
pub(super) const DEFAULT_MIN_WINDOW_COLUMNS: usize = 10;
/// The least the setting may be: header, modeline and echo stay drawable.
pub(super) const MIN_WINDOW_COLUMNS_FLOOR: usize = crate::render::MIN_WINDOW_COLUMNS_FLOOR;

/// The width Org and Markdown rows lay out to in a window `columns` wide:
/// one column is left for the cursor and scroll mark, and the renderer's
/// least is one below the window floor, so text wraps instead of being
/// clipped in a narrow window. Every layout call reads it here.
pub(super) fn render_width(columns: usize) -> usize {
    crate::render::render_width(columns)
}
/// A content window's header, body and modeline rows.
pub(super) const MIN_WINDOW_ROWS: usize = HEADER_ROWS + 2;

impl Frame {
    #[cfg(test)]
    pub(super) fn new(id: FrameId, selected: WindowId) -> Self {
        Self::with_min_columns(id, selected, DEFAULT_MIN_WINDOW_COLUMNS)
    }

    /// A frame whose windows keep at least `min_columns` beside another.
    pub(super) fn with_min_columns(id: FrameId, selected: WindowId, min_columns: usize) -> Self {
        Self {
            id,
            selected,
            focus: FocusTarget::Window(selected),
            windows: WindowTree::new(selected, (min_columns, MIN_WINDOW_ROWS)),
            tree_shares: Vec::with_capacity(4),
        }
    }

    /// The narrowest a window may be beside another.
    pub(super) fn min_columns(&self) -> usize {
        self.windows.leaf_columns()
    }

    /// Admission uses the same minimum dimensions as the split tree.
    pub(super) fn split_minimum(&self, axis: Axis) -> ScreenSize {
        match axis {
            Axis::Columns => ScreenSize {
                width: self.min_columns().saturating_mul(2).saturating_add(1),
                height: MIN_WINDOW_ROWS + 1,
            },
            Axis::Rows => ScreenSize {
                width: self.min_columns(),
                height: MIN_WINDOW_ROWS.saturating_mul(2).saturating_add(1),
            },
        }
    }

    #[cfg(test)]
    pub(super) fn can_split(&self, axis: Axis, surface: ScreenSize) -> bool {
        let minimum = self.split_minimum(axis);
        surface.width >= minimum.width && surface.height >= minimum.height
    }

    /// Admission within the selected leaf's allocated rectangle, after the
    /// frame has reserved its echo and panel rows.
    pub(super) fn can_split_rect(&self, axis: Axis, rect: Rect) -> bool {
        let minimum = self.split_minimum(axis);
        rect.width >= minimum.width && rect.height >= minimum.height.saturating_sub(1)
    }

    /// Resolve frame panel reservation and leaf fitting together, without
    /// fitting producers during the bounded geometry calculation.
    pub(super) fn layout_with_panel(
        &self,
        surface: ScreenSize,
        panel: FrameLayout,
        leaves: &mut Vec<(WindowId, Rect)>,
        dividers: &mut Vec<Rect>,
        stack: &mut Vec<(usize, Rect)>,
    ) -> ScreenSize {
        let mut reserved = 0;
        let mut fitted = surface;
        // Capacities are monotone and bounded by the fit height or an exact
        // count. Starting at zero reaches the least stable reservation.
        for _ in 0..=usize::BITS {
            self.windows.layout_into(
                Rect {
                    x: 0,
                    y: 0,
                    width: surface.width,
                    height: surface
                        .height
                        .saturating_sub(1 + reserved)
                        .max(usize::from(surface.height > 1)),
                },
                self.selected,
                leaves,
                dividers,
                stack,
            );
            if let Some((_, rect)) = leaves.iter().find(|(id, _)| *id == self.selected) {
                fitted = ScreenSize {
                    width: rect.width,
                    height: rect.height.saturating_add(1 + reserved),
                };
            }
            let next = panel
                .panel_rows_for_height(fitted.height)
                .min(surface.height.saturating_sub(2));
            if next == reserved {
                break;
            }
            reserved = next;
        }
        fitted
    }

    /// The tree width a divider drag gave `window`, if any.
    pub(super) fn tree_share(&self, window: WindowId) -> Option<TreeShare> {
        self.tree_shares
            .iter()
            .find(|(id, _)| *id == window)
            .map(|(_, share)| *share)
    }

    /// Keep `share` as `window`'s tree width. False when it already was.
    pub(super) fn set_tree_share(&mut self, window: WindowId, share: TreeShare) -> bool {
        match self.tree_shares.iter_mut().find(|(id, _)| *id == window) {
            Some((_, old)) if *old == share => false,
            Some((_, old)) => {
                *old = share;
                true
            }
            None => {
                self.tree_shares.push((window, share));
                true
            }
        }
    }

    /// Split the selected window; the original stays selected.
    pub(super) fn split_selected(&mut self, axis: Axis) -> Option<WindowId> {
        self.windows.split(self.selected, axis)
    }

    /// The frame's split tree of content windows.
    pub(super) fn windows(&self) -> &WindowTree {
        &self.windows
    }

    /// Resize the selected window against its nearest parent on `axis`.
    pub(super) fn resize_selected(&mut self, root: Rect, axis: Axis, delta: isize) -> bool {
        self.windows.resize(root, self.selected, axis, delta)
    }

    /// Move the selected boundary using the same split ratios and minimum
    /// dimensions as keyboard resizing.
    pub(super) fn drag_line(
        &mut self,
        root: Rect,
        window: WindowId,
        axis: Axis,
        position: usize,
    ) -> bool {
        self.windows.set_trailing_edge(root, window, axis, position)
    }

    /// Equal splits and every window's tree at its default width, keeping
    /// the selection and each window's place (`core/balance-windows`).
    pub(super) fn balance_windows(&mut self) {
        self.windows.balance();
        self.tree_shares.clear();
    }

    /// Delete a window other than the selected one.
    pub(super) fn delete_window(&mut self, window: WindowId) -> bool {
        let deleted = window != self.selected && self.windows.delete(window);
        if deleted {
            self.tree_shares.retain(|(id, _)| *id != window);
        }
        deleted
    }

    /// Keep only the selected window.
    pub(super) fn delete_other_windows(&mut self) -> bool {
        let selected = self.selected;
        self.tree_shares.retain(|(id, _)| *id == selected);
        self.windows.delete_others(selected)
    }

    pub(super) fn id(&self) -> FrameId {
        self.id
    }

    pub(super) fn selected(&self) -> WindowId {
        self.selected
    }

    pub(super) fn focused<T>(&self, modes: impl FnOnce(WindowId) -> T) -> T {
        modes(self.focus.window())
    }

    /// The caller clears transient input state when this returns true.
    /// A handle that names no live window of this frame changes nothing.
    pub(super) fn focus(&mut self, focus: FocusTarget) -> bool {
        if !self.windows.contains(focus.window()) {
            return false;
        }
        self.selected = focus.window();
        if self.focus == focus {
            return false;
        }
        self.focus = focus;
        true
    }

    pub(super) fn owns(&self, layout: FrameLayout) -> bool {
        self.id == layout.frame
    }
}

/// A content window, the outline companion owned by a window, the divider
/// on a window's right edge (Emacs's `vertical-line`, which belongs to the
/// window on its left), or the frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MouseTarget {
    Window(WindowId),
    Companion(WindowId),
    VerticalLine(WindowId),
    /// The modeline forming an upper window's bottom boundary.
    HorizontalLine(WindowId),
    /// The divider between a window's tree companion and its contents.
    CompanionLine(WindowId),
    Frame(FrameId),
}

impl MouseTarget {
    pub(super) fn focus(self) -> Option<FocusTarget> {
        match self {
            Self::Window(window) => Some(FocusTarget::Window(window)),
            Self::Companion(window) => Some(FocusTarget::Companion(window)),
            Self::VerticalLine(_)
            | Self::HorizontalLine(_)
            | Self::CompanionLine(_)
            | Self::Frame(_) => None,
        }
    }
}

/// The divider between two side-by-side windows under (`column`, `row`):
/// the window whose right edge it is. `dividers` and `leaves` are the
/// frame's laid-out divider columns and windows; `rows` supplies the caller's
/// admitted frame band, including modeline junctions for window separators.
pub(super) fn vertical_line_at(
    dividers: &[Rect],
    leaves: &[(WindowId, Rect)],
    rows: std::ops::Range<usize>,
    column: usize,
    row: usize,
) -> Option<MouseTarget> {
    if !rows.contains(&row) {
        return None;
    }
    let divider = dividers.iter().find(|divider| {
        divider.x == column && (divider.y..divider.y + divider.height).contains(&row)
    })?;
    leaves
        .iter()
        .find(|(_, rect)| {
            rect.x + rect.width == divider.x && (rect.y..rect.y + rect.height).contains(&row)
        })
        .map(|(window, _)| MouseTarget::VerticalLine(*window))
}

/// A modeline separating an upper leaf from a lower visible leaf. The
/// final frame modeline has no lower neighbor and cannot start a drag.
pub(super) fn horizontal_line_at(
    leaves: &[(WindowId, Rect)],
    column: usize,
    row: usize,
) -> Option<MouseTarget> {
    let below = row.checked_add(1)?;
    let (window, upper) = leaves.iter().find(|(_, rect)| {
        rect.height > 0
            && rect.y.saturating_add(rect.height) == below
            && (rect.x..rect.x.saturating_add(rect.width)).contains(&column)
    })?;
    leaves
        .iter()
        .any(|(_, rect)| {
            rect.y == below
                && rect.x < upper.x.saturating_add(upper.width)
                && upper.x < rect.x.saturating_add(rect.width)
        })
        .then_some(MouseTarget::HorizontalLine(*window))
}

/// Coordinates belong to the target's allocation, with the window header
/// at row zero. Frame panels keep frame-local coordinates, independently
/// of the buffer they preview. The single window shares its frame's origin.
#[derive(Clone, Copy, Debug)]
pub(super) struct RoutedMouse {
    pub target: MouseTarget,
    pub event: MouseEvent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowRects {
    pub total: Rect,
    pub header: Rect,
    pub body: Rect,
    pub modeline: Rect,
}

/// A panel may have a prompt and no candidates (tree search).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PanelRequest {
    pub active: bool,
    pub rows: usize,
}

/// The summoned tree uses the whole window when a companion cannot fit.
/// Keep the thresholds together so a later layout option can tune this rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CompanionLayout {
    Hidden,
    Whole,
    Beside { tree_width: usize },
}

#[cfg(test)]
pub(super) fn companion_layout(width: usize, body_rows: usize, summoned: bool) -> CompanionLayout {
    ResponsivePolicy::companion_layout(width, body_rows, summoned, None)
}

/// The width a divider drag gave a window's tree companion, as an exact
/// fraction of the window's width, so it scales with the window and comes
/// back after the tree is hidden (window plan, decision-tree-border-drag).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TreeShare {
    columns: usize,
    of: std::num::NonZeroUsize,
}

impl TreeShare {
    /// `columns` of a window `of` columns wide.
    pub(super) fn new(columns: usize, of: usize) -> Option<Self> {
        Some(Self {
            columns,
            of: std::num::NonZeroUsize::new(of)?,
        })
    }

    /// The tree's columns in a window `width` columns wide.
    pub(super) fn columns_in(self, width: usize) -> usize {
        (width as u128 * self.columns as u128 / self.of.get() as u128) as usize
    }
}

/// Menu geometry is independent of the buffer it previews. A future menu
/// command may request a side window; the layout policy can reserve columns
/// and return the same prompt/candidate rectangles, or adapt the bottom panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanelRects {
    pub prompt: Rect,
    pub candidates: Rect,
    pub modeline: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameLayout {
    pub frame: FrameId,
    pub window: WindowId,
    /// Whether this is the selected window, which draws the active modeline,
    /// the bright current line and the cursor.
    pub active: bool,
    /// Whether frame input remains with this window rather than an overlay.
    pub input_active: bool,
    pub rects: WindowRects,
    pub panel: PanelRects,
    panel_space: PanelSpace,
    pub echo: Rect,
    /// Successfully painted prefix choices cover these rows without changing
    /// the window's viewport or source correspondence.
    pub prefix_menu: Option<Rect>,
    pub companion: Option<WindowRects>,
    /// Passive preview inside the contents body, excluding origin chrome.
    pub link_preview: Option<Rect>,
    link_preview_space: LinkPreviewSpace,
    link_preview_min_columns: usize,
    pub divider: Option<Rect>,
    pub tree: bool,
    /// The first full-height viewport row at which the contents header
    /// shows (decision-header-bof).
    preamble_end: Option<usize>,
    /// Header rows the window shows from `preamble_end` on, whether or not
    /// this layout's top shows them; 0 while no header can show.
    boundary_header: usize,
    surface: Rect,
}

/// Where a window's own layout sits in its frame. A window lays itself out
/// in its allocated width as if alone; placing it shifts its rectangles to
/// its columns and widens the frame's prompt, candidate and echo rows to the
/// whole frame. One window is placed at column zero across its own width,
/// which changes nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Placement {
    pub x: usize,
    pub frame_width: usize,
}

impl FrameLayout {
    pub(super) fn preview_below(&self) -> bool {
        self.link_preview_space == LinkPreviewSpace::Below
    }

    pub(super) fn panel_rows_for_height(&self, height: usize) -> usize {
        ResponsivePolicy::candidate_rows(height, self.panel_space.capacity)
            .saturating_add(usize::from(self.panel_space.active))
    }

    /// A viewport whose top is above `end`, the row just past the opening
    /// line of the first node that is not front matter, has no contents
    /// header (decision-header-bof). From `end` on, the header covers the
    /// first logical viewport row instead of shifting text
    /// (decision-sticky-header). `end` is `None` where the window does not
    /// start at the beginning of the file (a narrowing), which keeps the
    /// ordinary header row.
    pub(super) fn with_initial_header(mut self, end: Option<usize>, top: usize) -> Self {
        if !self.tree {
            self.preamble_end = end.map(|end| end.max(1));
            self.boundary_header = self.rects.header.height;
            if self.preamble_end.is_some_and(|end| top < end) {
                self = self.without_header();
            }
        }
        self
    }

    /// An unresolved outline cannot supply a contents header yet. Its worker
    /// may finish after the first frame; do not hold visible text for it.
    pub(super) fn with_pending_header(mut self, pending: bool) -> Self {
        if pending && !self.tree {
            self.boundary_header = 0;
            self.without_header()
        } else {
            self
        }
    }

    fn without_header(mut self) -> Self {
        let rows = self.rects.header.height;
        self.rects.body.y = self.rects.body.y.saturating_sub(rows);
        self.rects.body.height = self.rects.body.height.saturating_add(rows);
        self.rects.header.height = 0;
        self
    }

    pub(super) fn content_top(&self, top: usize) -> usize {
        top.saturating_add(self.covered_rows())
    }

    fn covered_rows(&self) -> usize {
        if self.tree || self.preamble_end.is_none() {
            0
        } else {
            self.rects.header.height
        }
    }

    /// The window's logical top for a motion that asked for `top` as its
    /// first drawn row with point on row `point`. Wheels retain the logical
    /// scroll delta across the covered row; a restored position is already
    /// logical. A point motion is translated against the boundary itself,
    /// not against whether this layout's top shows the header: a top before
    /// the boundary draws from that row, and one past it has the header
    /// cover a row. The boundary row can never be the first drawn row, so a
    /// motion that asks for it lands on the side it travels toward: down
    /// from above (the header then covers it), or back up to the node's
    /// opening line from below. The logical top then moves the least that
    /// keeps point on a drawn row.
    pub(super) fn logical_top(
        self,
        top: usize,
        point: usize,
        moved: super::motion::Moved,
    ) -> usize {
        use super::motion::Moved;
        let (Some(end), Moved::Point, header) = (self.preamble_end, moved, self.boundary_header)
        else {
            return match moved {
                Moved::Restored => top,
                _ => top.saturating_sub(self.covered_rows()),
            };
        };
        if self.tree || header == 0 {
            return top;
        }
        // The first logical top whose first drawn row is `row`, or the one
        // before the boundary when the header would cover `row`.
        // Only the boundary rows depend on this layout: whether its top shows
        // the header says which way the motion travels.
        let upward = self.rects.header.height != 0;
        let showing = |row: usize| {
            if row < end {
                row
            } else if row >= end + header {
                row - header
            } else if upward {
                end - 1
            } else {
                end
            }
        };
        let drawn_top = |logical: usize| logical + if logical >= end { header } else { 0 };
        // The covering header leaves the bottom drawn row where it is.
        let rows = self.rects.body.height + self.rects.header.height;
        let mut logical = showing(top);
        let bottom = logical + rows.max(1) - 1;
        if point > bottom {
            logical = point + 1 - rows.max(1);
        } else if point < drawn_top(logical) {
            // Point on a row the header covers: show it below the header, or
            // return to the opening line for the boundary row itself.
            logical = if point < end {
                point
            } else if point >= end + header {
                point - header
            } else {
                end - 1
            };
        }
        logical
    }

    /// Preview chrome reclaims the header row for content. Applying this to an
    /// already fitted preview is idempotent; modeline and frame panels stay put.
    pub(super) fn with_preview_chrome(mut self, preview: bool) -> Self {
        if preview {
            self.preamble_end = None;
            self = self.without_header();
        }
        self
    }

    /// Reclaim a passive provider's modeline without moving frame input rows.
    pub(super) fn without_modeline(mut self) -> Self {
        self.rects.body.height = self
            .rects
            .body
            .height
            .saturating_add(self.rects.modeline.height);
        self.rects.modeline.height = 0;
        self.panel.modeline.height = 0;
        self
    }

    pub(super) fn placed(mut self, placement: Placement) -> Self {
        let shift = |rect: &mut Rect| rect.x += placement.x;
        for rect in [
            &mut self.rects.total,
            &mut self.rects.header,
            &mut self.rects.body,
            &mut self.rects.modeline,
            &mut self.panel.modeline,
        ] {
            shift(rect);
        }
        if let Some(tree) = &mut self.companion {
            for rect in [
                &mut tree.total,
                &mut tree.header,
                &mut tree.body,
                &mut tree.modeline,
            ] {
                shift(rect);
            }
        }
        if let Some(divider) = &mut self.divider {
            shift(divider);
        }
        if let Some(preview) = &mut self.link_preview {
            shift(preview);
        }
        for rect in [
            &mut self.panel.prompt,
            &mut self.panel.candidates,
            &mut self.echo,
            &mut self.surface,
        ] {
            rect.width = placement.frame_width;
        }
        self
    }

    /// Another window shares the selected window's frame rows: the same
    /// modeline rows above the same prompt, candidate and echo rows. Each
    /// window retains its own header height and fits its body above that band.
    pub(super) fn sharing_rows(mut self, selected: FrameLayout) -> Self {
        let rows = |rect: &mut Rect, from: Rect| {
            rect.y = from.y;
            rect.height = from.height;
        };
        rows(&mut self.rects.total, selected.rects.total);
        // Chrome belongs to the leaf band: surface remains frame-local even
        // for side-by-side peers nested below another row of windows. A
        // selected preview must not change its peer's own header height.
        self.rects.header.y = selected.rects.total.y;
        // Share the full body band, then resolve this window's own preview.
        // The selected window may already have shortened/narrowed its body.
        self.rects.body.y = self.rects.header.y.saturating_add(self.rects.header.height);
        self.rects.body.height = selected.rects.modeline.y.saturating_sub(self.rects.body.y);
        self.rects.body.width = self.rects.header.width;
        rows(&mut self.rects.modeline, selected.rects.modeline);
        if let Some(tree) = &mut self.companion {
            let height = selected
                .rects
                .modeline
                .y
                .saturating_sub(selected.rects.total.y);
            tree.total.y = selected.rects.total.y;
            tree.total.height = height;
            tree.header.y = selected.rects.total.y;
            tree.body.y = selected.rects.total.y + HEADER_ROWS;
            tree.body.height = height.saturating_sub(HEADER_ROWS);
            tree.modeline.y = selected.rects.modeline.y;
            if let Some(divider) = &mut self.divider {
                divider.y = selected.rects.total.y;
                divider.height = height;
            }
        }
        self.panel = PanelRects {
            modeline: self.rects.modeline,
            ..selected.panel
        };
        self.echo = selected.echo;
        self.prefix_menu = selected.prefix_menu;
        self.surface = selected.surface;
        ResponsivePolicy::allocate_link_preview(&mut self, selected.panel.prompt.height != 0);
        self
    }

    /// Place independent window chrome in a leaf and share only frame input rows.
    pub(super) fn placed_window(mut self, rect: Rect, frame: FrameLayout) -> Self {
        // Link companions allocate from the full contents band, and may have
        // moved the header downward or narrowed the body during local fitting.
        self.rects.header.y = self.rects.total.y;
        self.rects.body.y = self.rects.header.y.saturating_add(self.rects.header.height);
        self.rects.body.width = self.rects.header.width;
        self.rects.body.height = self.rects.modeline.y.saturating_sub(self.rects.body.y);
        self = self.placed(Placement {
            x: rect.x,
            frame_width: frame.surface.width,
        });
        let shift = |area: &mut Rect| area.y += rect.y;
        for area in [
            &mut self.rects.total,
            &mut self.rects.header,
            &mut self.rects.body,
            &mut self.rects.modeline,
            &mut self.panel.modeline,
        ] {
            shift(area);
        }
        if let Some(tree) = &mut self.companion {
            for area in [
                &mut tree.total,
                &mut tree.header,
                &mut tree.body,
                &mut tree.modeline,
            ] {
                shift(area);
            }
        }
        if let Some(area) = &mut self.divider {
            shift(area);
        }
        if let Some(area) = &mut self.link_preview {
            shift(area);
        }
        let panel_top = [frame.panel.prompt, frame.panel.candidates, frame.echo]
            .into_iter()
            .filter(|area| area.height != 0)
            .map(|area| area.y)
            .min()
            .unwrap_or(frame.surface.y + frame.surface.height);
        let modeline = self.rects.modeline.y.min(panel_top.saturating_sub(1));
        self.rects.modeline.y = modeline;
        self.rects.modeline.height =
            usize::from(modeline >= self.rects.total.y && modeline < panel_top);
        self.rects.header.height = self
            .rects
            .header
            .height
            .min(panel_top.saturating_sub(self.rects.header.y));
        self.rects.body.height = modeline.saturating_sub(self.rects.body.y);
        self.rects.total.height = modeline
            .saturating_add(1)
            .saturating_sub(self.rects.total.y);
        self.panel.modeline = self.rects.modeline;
        if let Some(tree) = &mut self.companion {
            tree.modeline.y = modeline;
            tree.modeline.height = self.rects.modeline.height;
            tree.header.height = tree
                .header
                .height
                .min(panel_top.saturating_sub(tree.header.y));
            tree.total.height = modeline.saturating_sub(tree.total.y);
            tree.body.height = modeline.saturating_sub(tree.body.y);
        }
        if let Some(divider) = &mut self.divider {
            divider.height = modeline.saturating_sub(divider.y);
        }
        ResponsivePolicy::allocate_link_preview(&mut self, frame.panel.prompt.height != 0);
        self.panel.prompt = frame.panel.prompt;
        self.panel.candidates = frame.panel.candidates;
        self.echo = frame.echo;
        self.surface = frame.surface;
        self.prefix_menu = frame.prefix_menu;
        self
    }

    /// Promote locally fitted minibuffer rows to the full frame surface.
    pub(super) fn with_frame_surface(mut self, surface: ScreenSize) -> Self {
        let delta = surface.height.saturating_sub(self.surface.height);
        for area in [
            &mut self.panel.prompt,
            &mut self.panel.candidates,
            &mut self.echo,
        ] {
            area.y += delta;
            area.width = surface.width;
        }
        self.surface = Rect {
            x: 0,
            y: 0,
            width: surface.width,
            height: surface.height,
        };
        self
    }

    /// Whether a surface cell lies in this window's columns, from its header
    /// row through its modeline, companion included.
    pub(super) fn window_contains(&self, column: usize, row: usize) -> bool {
        let left = self
            .companion
            .map_or(self.rects.total.x, |tree| tree.total.x);
        let right = self.rects.total.x + self.rects.total.width;
        (left..right).contains(&column)
            && (self.rects.total.y..=self.rects.modeline.y).contains(&row)
            && self.rects.modeline.height != 0
    }

    /// The width of the frame this layout was placed in.
    pub(super) fn surface_width(&self) -> usize {
        self.surface.width
    }

    /// Panel coordinates for input already routed to this frame's surface.
    /// Drawing retains the absolute panel rectangles in this same snapshot.
    pub(super) fn frame_panel(&self) -> PanelRects {
        let local = |rect: Rect| Rect {
            x: rect.x.saturating_sub(self.surface.x),
            y: rect.y.saturating_sub(self.surface.y),
            ..rect
        };
        PanelRects {
            prompt: local(self.panel.prompt),
            candidates: local(self.panel.candidates),
            modeline: local(self.panel.modeline),
        }
    }

    /// An already-routed frame event belongs to an allocated panel, even if
    /// the current buffer has since closed its search.
    pub(super) fn panel_input(&self, target: MouseTarget) -> bool {
        target == MouseTarget::Frame(self.frame)
            && (self.panel.prompt.height != 0 || self.panel.candidates.height != 0)
    }

    pub(super) fn candidate_input(&self, mouse: MouseEvent, target: MouseTarget) -> bool {
        let candidates = self.frame_panel().candidates;
        target == MouseTarget::Frame(self.frame)
            && (mouse.row as usize)
                .checked_sub(candidates.y)
                .is_some_and(|row| row < candidates.height)
            && (mouse.column as usize)
                .checked_sub(candidates.x)
                .is_some_and(|col| col < candidates.width)
    }

    /// The target of the leaf's main rectangles: the whole-window tree is
    /// addressed as its owner's companion.
    pub(super) fn leaf_target(&self) -> MouseTarget {
        if self.tree {
            MouseTarget::Companion(self.window)
        } else {
            MouseTarget::Window(self.window)
        }
    }

    fn addressed_window(&self, target: MouseTarget) -> Option<WindowRects> {
        match target {
            MouseTarget::Window(id) if id == self.window => Some(self.rects),
            MouseTarget::Companion(id) if id == self.window => {
                self.companion.or(self.tree.then_some(self.rects))
            }
            _ => None,
        }
    }

    pub(super) fn body_input(&self, target: MouseTarget) -> Option<InputRegion> {
        let rects = self.addressed_window(target)?;
        let mut region = InputRegion::from_allocation(rects.body, rects.total, self.surface)?;
        if target == MouseTarget::Window(self.window) {
            region.origin.1 = region.origin.1.saturating_sub(self.covered_rows());
        }
        Some(region)
    }

    pub(super) fn header_input(&self, target: MouseTarget) -> Option<InputRegion> {
        let rects = self.addressed_window(target)?;
        InputRegion::from_allocation(rects.header, rects.total, self.surface)
    }

    /// Bounded native fallback uses visible eligibility; ordinary wheel policies
    /// do not acquire a body restriction. Mapping retains the original origin.
    pub(super) fn mouse_body(&self, target: MouseTarget) -> Option<Rect> {
        self.body_input(target).map(|body| body.visible)
    }

    /// A covered menu row belongs to frame input even over a divider or a
    /// parked window. Read the last presented layout before any mouse handler.
    pub(super) fn prefix_menu_contains(&self, mouse: MouseEvent) -> bool {
        self.prefix_menu.is_some_and(|rect| {
            InputRegion {
                origin: (0, 0),
                visible: rect,
            }
            .contains(mouse.column as usize, mouse.row as usize)
        })
    }

    /// Route against the presented layout, clipping synthetic minimum-body
    /// rows to the surface. The echo and panel belong to the frame even when
    /// they overlap a window's minimum geometry in a tiny terminal.
    pub(super) fn route_mouse(&self, mouse: MouseEvent) -> Option<RoutedMouse> {
        let contains = |rect: Rect| {
            (mouse.column as usize)
                .checked_sub(rect.x)
                .is_some_and(|x| x < rect.width)
                && (mouse.row as usize)
                    .checked_sub(rect.y)
                    .is_some_and(|y| y < rect.height)
        };
        // The reserved echo row bounds the frame; keep no duplicate rectangle
        // in the layout copied by every draw.
        let surface = self.surface;
        if !contains(surface) {
            return None;
        }
        let target = if contains(self.echo)
            || self.prefix_menu_contains(mouse)
            || contains(self.panel.prompt)
            || contains(self.panel.candidates)
        {
            MouseTarget::Frame(self.frame)
        } else if self.link_preview.is_some_and(contains) {
            return None;
        } else if contains(self.rects.modeline) {
            self.leaf_target()
        } else if self.divider.is_some_and(contains) {
            return None;
        } else if self.companion.is_some_and(|tree| contains(tree.total)) {
            MouseTarget::Companion(self.window)
        } else if contains(self.rects.total) {
            self.leaf_target()
        } else {
            MouseTarget::Frame(self.frame)
        };
        let origin = match target {
            MouseTarget::Companion(_) if self.companion.is_some() => self.companion.unwrap().total,
            MouseTarget::Window(_) | MouseTarget::Companion(_) if contains(self.rects.modeline) => {
                Rect {
                    y: self.rects.total.y,
                    ..self.rects.modeline
                }
            }
            MouseTarget::Window(_) | MouseTarget::Companion(_) => self.rects.total,
            // The layout never routes to a divider; the frame does.
            MouseTarget::VerticalLine(_)
            | MouseTarget::HorizontalLine(_)
            | MouseTarget::CompanionLine(_)
            | MouseTarget::Frame(_) => surface,
        };
        Some(RoutedMouse {
            target,
            event: MouseEvent {
                column: (mouse.column as usize - origin.x) as u16,
                row: (mouse.row as usize - origin.y) as u16,
                ..mouse
            },
        })
    }

    #[cfg(test)]
    pub(super) fn single(size: ScreenSize, panel: PanelRequest, minimum_body: usize) -> Self {
        Self::with_tree(size, panel, minimum_body, false)
    }

    /// Reserve frame rows once, then apply the one companion policy. A tree
    /// has its own header; both windows share the contents modeline.
    #[cfg(test)]
    pub(super) fn with_tree(
        size: ScreenSize,
        panel: PanelRequest,
        minimum_body: usize,
        summoned: bool,
    ) -> Self {
        ResponsivePolicy::resolve(LayoutRequest::for_screen(
            size,
            PanelSpace::exact(panel.active, panel.rows),
            BodyMinimum(minimum_body),
            summoned,
        ))
    }

    pub(super) fn focused(mut self, tree: bool) -> Self {
        if self.companion.is_none() {
            self.tree = tree;
        }
        self
    }

    /// The minimum body preserves the existing document/tree one-row rule;
    /// source contents allow an empty body at tiny terminal heights. Canvas
    /// regions clip either policy to the real frame boundary.
    pub(super) fn in_rect(
        frame: FrameId,
        window: WindowId,
        rect: Rect,
        panel: PanelRequest,
        minimum_body: usize,
    ) -> Self {
        ResponsivePolicy::resolve(LayoutRequest {
            frame,
            window,
            surface: rect,
            panel: PanelSpace {
                active: panel.active,
                capacity: CandidateCapacity::Exact(panel.rows),
            },
            minimum_body: BodyMinimum(minimum_body),
            companion: false,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        })
    }
}

/// A projection painter supplies rows and effects; the frame composes the
/// same companion and contents leaves for every major mode.
pub(super) trait WindowPaint {
    /// View-local cached link geometry, if the producer keeps it between paints.
    fn retained_link_hits(&mut self) -> Option<&mut Vec<super::LinkHit>> {
        None
    }
    /// Whether this owner has auxiliary hit authority to stage and commit.
    fn has_auxiliary_paint(&self) -> bool {
        false
    }
    /// Stage auxiliary providers with the host's real owner before presentation.
    fn stage_auxiliary_paint(
        &mut self,
        _owner: super::buffer_store::BufferId,
        _layout: FrameLayout,
    ) {
    }
    /// Commit successful flush facts; failure or absent staging revokes old hits.
    fn commit_auxiliary_paint(&mut self, _serial: Option<u64>, _at: Option<Instant>) {}
    /// Passive hover uses the provider's last accepted paint, without admitting it.
    fn auxiliary_hover(
        &mut self,
        _mouse: crossterm::event::MouseEvent,
        _serial: Option<u64>,
    ) -> bool {
        false
    }
    /// Passive auxiliary views may consume named preview wheel commands.
    fn auxiliary_scroll(
        &mut self,
        _owner: super::buffer_store::BufferId,
        _command: super::keymap::Command,
        _row: usize,
        _column: usize,
        _serial: Option<u64>,
    ) -> io::Result<()> {
        Ok(())
    }
    fn reconcile_cursor(
        &mut self,
        _layout: FrameLayout,
        _buffer: Option<super::buffer_store::BufferId>,
    ) {
    }

    /// Whether keyboard focus is in this window's outline companion.
    fn companion_focused(&self) -> bool;
    /// The focused window's proven point, in the current frame allocation.
    /// Leading rows, stale geometry and unsupported correspondence stay hidden.
    fn projected_cursor(
        &self,
        _layout: FrameLayout,
        _buffer: Option<super::buffer_store::BufferId>,
    ) -> Option<super::canvas::CursorRequest> {
        None
    }
    fn paint_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: FrameLayout,
        now: Instant,
    ) -> io::Result<()>;
    /// Everything that decides this contents leaf's body cells apart from
    /// point, with point's body row, so a frame where only point moved paints
    /// just point's rows (C755). `None`, the default, repaints every row: a
    /// view answers it whenever it cannot vouch for its rows (a pulse,
    /// search, picker, preview or pending background styling is showing, or
    /// there is no presented `buffer`).
    fn tree_paint_state(
        &self,
        _layout: &FrameLayout,
        _buffer: Option<super::buffer_store::BufferId>,
    ) -> Option<(super::cell_map::PaintWitness, [u64; 6])> {
        None
    }

    fn tree_paint(
        &self,
        layout: &FrameLayout,
        buffer: Option<super::buffer_store::BufferId>,
    ) -> Option<super::cell_map::BodyPaint> {
        let (witness, revisions) = self.tree_paint_state(layout, buffer)?;
        Some(super::cell_map::BodyPaint {
            witness,
            revisions,
            decoration: None,
            search: None,
            hover: None,
        })
    }
    fn header_paint(&mut self, _now: Instant) -> Option<(super::cell_map::PaintOwner, u64)> {
        None
    }
    fn modeline_paint(
        &mut self,
        _layout: &FrameLayout,
    ) -> Option<(super::cell_map::PaintOwner, u64)> {
        None
    }
    fn chrome_paint(
        &mut self,
        layout: &FrameLayout,
        now: Instant,
        role: super::cell_map::PaintRole,
    ) -> Option<(super::cell_map::PaintOwner, u64)> {
        match role {
            super::cell_map::PaintRole::Header => self.header_paint(now),
            super::cell_map::PaintRole::Modeline => self.modeline_paint(layout),
            _ => None,
        }
    }

    fn body_paint(
        &mut self,
        _layout: &FrameLayout,
        _buffer: Option<super::buffer_store::BufferId>,
        _now: Instant,
    ) -> Option<(super::cell_map::BodyPaint, Option<usize>)> {
        None
    }
    #[inline]
    fn sample_body_paint(
        &mut self,
        canvas: &Canvas,
        layout: &FrameLayout,
        now: Instant,
    ) -> Option<(super::cell_map::BodyPaint, Option<usize>)> {
        let (mut paint, row) = self.body_paint(layout, canvas.positions.buffer, now)?;
        paint.search = canvas
            .source_search
            .clone()
            .map(super::cell_map::SearchPaint);
        Some((paint, row))
    }
}

pub(super) fn draw_windows(
    view: &mut impl WindowPaint,
    canvas: &mut Canvas,
    layout: FrameLayout,
    now: Instant,
) -> io::Result<()> {
    let companion_focused = view.companion_focused();
    if layout.active {
        // Only the selected window owns the cursor and presented positions.
        view.reconcile_cursor(layout, canvas.positions.buffer);
        if layout.input_active {
            canvas.request_cursor(view.projected_cursor(layout, canvas.positions.buffer));
        }
    }
    let mut companion_needed = false;
    if let Some(tree) = layout.companion {
        let tree_layout = FrameLayout {
            rects: tree,
            preamble_end: None,
            boundary_header: 0,
            companion: None,
            link_preview: None,
            link_preview_space: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            divider: None,
            tree: true,
            ..layout
        };
        let paint = view.tree_paint(&tree_layout, canvas.positions.buffer);
        companion_needed = canvas.plan_tree(tree_layout, paint);
        if companion_needed {
            view.paint_leaf(canvas, tree_layout, now)?;
        }
        if canvas.plan_chrome(
            tree_layout,
            super::cell_map::PaintRole::Header,
            tree.header,
            Some(u64::from(companion_focused)),
        ) {
            draw_companion_header(canvas, tree.header, companion_focused);
        }
    }
    // The mode line band spans the window's whole allocation, as in Emacs:
    // the painter's text stops a cell short of the edge (its label budget
    // reserves the last column), so the band is laid first and the text
    // drawn over it.
    let modeline = layout.rects.modeline;
    let mut chrome_needed = false;
    for (role, rect) in [
        (super::cell_map::PaintRole::Header, layout.rects.header),
        (super::cell_map::PaintRole::Modeline, modeline),
    ] {
        if layout.tree && role == super::cell_map::PaintRole::Header {
            chrome_needed |=
                canvas.plan_chrome(layout, role, rect, Some(u64::from(companion_focused)));
        } else {
            let revision = view.chrome_paint(&layout, now, role);
            chrome_needed |= canvas.plan_owned_chrome(layout, role, rect, revision);
        }
    }
    let band = super::canvas::Patch::face(&faces::MODELINE_BAR);
    canvas.region(modeline).patch(0, 0, modeline.width, band);
    // The selected contents leaf may keep or shift presented body rows; its
    // painter then paints only the planned rows.
    let planned = !layout.tree;
    if planned {
        let paint = view.sample_body_paint(canvas, &layout, now);
        canvas.plan_body(layout, paint);
        if canvas.body_shifted() {
            if let Some(hits) = view.retained_link_hits() {
                hits.retain_mut(|hit| {
                    let Some(row) = hit
                        .row
                        .checked_add(layout.rects.total.y)
                        .and_then(|row| canvas.shifted_body_row(row))
                        .and_then(|row| row.checked_sub(layout.rects.total.y))
                    else {
                        return false;
                    };
                    hit.row = row;
                    true
                });
            }
        }
    }
    let body_needed = if layout.tree {
        canvas.plan_tree(layout, view.tree_paint(&layout, canvas.positions.buffer))
    } else {
        canvas.body_needs_paint()
    };
    if body_needed || chrome_needed {
        view.paint_leaf(canvas, layout, now)?;
    }
    if planned && (body_needed || chrome_needed || companion_needed) {
        let paint = view.sample_body_paint(canvas, &layout, now);
        canvas.end_body_paint(paint);
    } else if planned {
        canvas.end_kept_body_paint();
    }
    if layout.tree {
        draw_companion_header(canvas, layout.rects.header, companion_focused);
    }
    if !layout.active {
        canvas.region(modeline).patch(
            0,
            0,
            modeline.width,
            super::canvas::Patch::face(&faces::MODELINE_INACTIVE),
        );
    }
    let mut divider_needed = false;
    if let Some(divider) = layout.divider {
        let hot = canvas.hot_line == Some(MouseTarget::CompanionLine(layout.window));
        divider_needed = canvas.plan_chrome(
            layout,
            super::cell_map::PaintRole::Divider,
            divider,
            Some(u64::from(hot)),
        );
        if divider_needed {
            draw_vertical_line(
                canvas,
                divider,
                if hot {
                    &faces::VERTICAL_BORDER_HIGHLIGHT
                } else {
                    &faces::VERTICAL_BORDER
                },
            );
        }
    }
    if !layout.active {
        dim_body(
            canvas,
            layout,
            body_needed,
            companion_needed,
            divider_needed,
        );
    }
    Ok(())
}

/// A passive inset encloses the provider header, body and modeline, with one
/// blank row outside its bottom edge. The provider's ordinary fit budget keeps
/// its reserved echo row at that edge; it is excluded from the painted surface.
#[derive(Clone, Copy)]
pub(super) struct InsetWindow {
    pub(super) border: Rect,
    pub(super) fit: Rect,
}
impl InsetWindow {
    pub(super) fn new(surface: Rect) -> Self {
        Self {
            border: Rect {
                height: surface.height.saturating_sub(1),
                ..surface
            },
            fit: Rect {
                x: surface.x.saturating_add(1),
                y: surface.y.saturating_add(1),
                width: surface.width.saturating_sub(2),
                height: surface.height.saturating_sub(2),
            },
        }
    }
    pub(super) fn layout(self, owner: FrameLayout) -> FrameLayout {
        let mut layout = FrameLayout::in_rect(
            owner.frame,
            owner.window,
            self.fit,
            PanelRequest::default(),
            0,
        );
        layout.surface = layout.rects.total;
        layout.echo.height = 0;
        layout.active = false;
        layout.input_active = false;
        layout
    }
}

/// Chrome fitted and painted by the shared auxiliary provider allocation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuxiliaryBorder {
    Box,
    BottomRule,
    Divider,
}

/// One auxiliary provider allocation, shared by fitting, paint and pointer staging.
#[derive(Clone, Copy)]
pub(super) struct AuxiliaryAllocation {
    inset: InsetWindow,
    modeline: bool,
    border: AuxiliaryBorder,
}
impl AuxiliaryAllocation {
    pub(super) fn inset(surface: Rect) -> Self {
        Self::boxed(surface, true, true)
    }
    /// Shared box chrome: hosts choose modeline and an outside bottom gap.
    pub(super) fn boxed(surface: Rect, modeline: bool, bottom_gap: bool) -> Self {
        let mut inset = InsetWindow::new(surface);
        if !bottom_gap {
            inset.border.height = surface.height;
            inset.fit.height = surface.height.saturating_sub(1);
        }
        Self {
            inset,
            modeline,
            border: AuxiliaryBorder::Box,
        }
    }
    /// Above content uses one bottom rule; right content uses height-aware chrome.
    pub(super) fn content_only(surface: Rect, above: bool) -> Self {
        if !above {
            return Self::beside(surface, false);
        }
        Self {
            inset: InsetWindow {
                border: surface,
                fit: surface,
            },
            modeline: false,
            border: AuxiliaryBorder::BottomRule,
        }
    }
    /// Short right panes spend every row on content, using the existing gutter
    /// for a vertical divider. Spacious panes retain their enclosing box.
    pub(super) fn beside(surface: Rect, modeline: bool) -> Self {
        if surface.height >= 12 {
            if modeline {
                return Self::inset(surface);
            }
            return Self::boxed(surface, false, false);
        }
        Self {
            inset: InsetWindow {
                border: surface,
                fit: Rect {
                    height: surface.height.saturating_add(1),
                    ..surface
                },
            },
            modeline: false,
            border: AuxiliaryBorder::Divider,
        }
    }
    pub(super) fn fit(self) -> Rect {
        let mut fit = self.inset.fit;
        // Parked providers retain their ordinary modeline in the fit budget.
        if !self.modeline {
            fit.height = fit.height.saturating_add(1);
        }
        fit
    }
    pub(super) fn layout(self, owner: FrameLayout) -> FrameLayout {
        let layout = self.inset.layout(owner).with_preview_chrome(true);
        if self.modeline {
            layout
        } else {
            let mut layout = layout.without_modeline();
            let bottom = self
                .inset
                .border
                .y
                .saturating_add(self.inset.border.height)
                .saturating_sub(usize::from(self.border != AuxiliaryBorder::Divider));
            layout.rects.body.height = bottom.saturating_sub(layout.rects.body.y);
            layout.surface = self.inset.border;
            layout
        }
    }
    pub(super) fn contains_body(self, owner: FrameLayout, row: usize, column: usize) -> bool {
        let body = self.layout(owner).rects.body;
        column.checked_sub(body.x).is_some_and(|x| x < body.width)
            && row.checked_sub(body.y).is_some_and(|y| y < body.height)
    }
    pub(super) fn draw_border(self, canvas: &mut Canvas) {
        let rect = self.inset.border;
        let style = super::canvas::Patch::face(&faces::PREVIEW_BORDER);
        match self.border {
            AuxiliaryBorder::Box => draw_box_border(canvas, rect, &faces::PREVIEW_BORDER),
            AuxiliaryBorder::BottomRule if rect.height > 0 => {
                let mut region = canvas.region(rect);
                let style = region.patched_style(style);
                region.fill_glyph(rect.height - 1, 0, rect.width, '─', style);
            }
            AuxiliaryBorder::Divider if rect.x > 0 => {
                let mut region = canvas.region(Rect {
                    x: rect.x - 1,
                    width: 1,
                    ..rect
                });
                let style = region.patched_style(style);
                for row in 0..rect.height {
                    region.fill_glyph(row, 0, 1, '│', style);
                }
            }
            _ => {}
        }
    }
}

/// Shared closed window border; callers paint any background or title separately.
pub(super) fn draw_box_border(canvas: &mut Canvas, rect: Rect, face: &faces::FaceSpec) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let mut region = canvas.region(rect);
    let right = rect.width - 1;
    let bottom = rect.height - 1;
    let style = region.patched_style(super::canvas::Patch::face(face));
    for (row, left, rule, end) in [(0, '┌', '─', '┐'), (bottom, '└', '─', '┘')] {
        region.fill_glyph(row, 0, 1, left, style);
        region.fill_glyph(row, 1, right - 1, rule, style);
        region.fill_glyph(row, right, 1, end, style);
    }
    for row in 1..bottom {
        region.fill_glyph(row, 0, 1, '│', style);
        region.fill_glyph(row, right, 1, '│', style);
    }
}

/// Header background contributed by a window adjacent to a frame divider.
/// Planning and drawing must agree on the exact patch covered by this owner.
pub(super) fn divider_header_patch(layout: &FrameLayout, divider: Rect) -> Option<Rect> {
    let header = layout.rects.header;
    (header.width != 0
        && header.height != 0
        && header.x + header.width == divider.x
        && header.y >= divider.y
        && header.y < divider.y + divider.height)
        .then_some(Rect {
            x: divider.x,
            y: header.y,
            width: divider.width,
            height: header.height,
        })
}

/// Draw a divider through every row of `rect` in `face`. Frame separators
/// include modeline junctions; companion separators use their shared body band.
/// On the header row it lies on the header band, which
/// then runs from the window on its left to the next one without a seam.
pub(super) fn draw_vertical_line(canvas: &mut Canvas, rect: Rect, face: &faces::FaceSpec) {
    let mut region = canvas.region(rect);
    let line = super::canvas::Patch::face(face);
    let style = region.patched_style(line);
    // On the header rows the line's face lies over the header band's.
    let header = super::canvas::Patch::face(&faces::HEADER);
    let header_style = region.patched_style(super::canvas::Patch {
        fg: line.fg.or(header.fg),
        bg: line.bg.or(header.bg),
        attrs: line.attrs | header.attrs,
    });
    for row in 0..rect.height {
        let style = if row < HEADER_ROWS {
            header_style
        } else {
            style
        };
        region.fill_glyph(row, 0, 1, '│', style);
    }
}

/// Lay `auto-dim-other-buffers` over the body of a window that is not
/// selected, its tree and the border between them; its header and modeline
/// keep their bands. The face's background replaces the default one, so
/// blank cells and the space past line ends dim too. A source block's
/// background mixes halfway toward it, so the block still reads as a panel
/// but darkens with the window. Every other background (the inactive current
/// line, search matches, link hover, the landing pulse) keeps its own colour,
/// and every foreground stays. The face sets no background by default, so
/// nothing dims and the pass returns before touching a cell; a theme turns
/// dimming on by giving the face one.
fn dim_body(canvas: &mut Canvas, layout: FrameLayout, body: bool, companion: bool, divider: bool) {
    if !body && !companion && !divider {
        return;
    }
    let Some(dim) = faces::AUTO_DIM.bg else {
        return;
    };
    let block = faces::ORG_BLOCK.bg;
    let remaps = [
        (None, dim),
        (block, block.map_or(dim, |block| mix_halfway(block, dim))),
    ];
    let border = layout.divider.filter(|_| divider).map(|divider| Rect {
        y: divider.y + HEADER_ROWS,
        height: divider.height.saturating_sub(HEADER_ROWS),
        ..divider
    });
    for rect in [
        body.then_some(layout.rects.body),
        layout.companion.filter(|_| companion).map(|tree| tree.body),
        border,
    ]
    .into_iter()
    .flatten()
    {
        canvas.region(rect).remap_backgrounds(&remaps);
    }
}

/// The colour halfway between `from` and `to`.
fn mix_halfway(from: [u8; 3], to: [u8; 3]) -> [u8; 3] {
    std::array::from_fn(|channel| ((u16::from(from[channel]) + u16::from(to[channel])) / 2) as u8)
}

fn draw_companion_header(canvas: &mut Canvas, rect: Rect, selected: bool) {
    let face = if selected {
        &faces::HEADER_ACTIVE
    } else {
        &faces::OUTLINE_INACTIVE
    };
    let mut region = canvas.region(rect);
    let painted = region.text(0, 0, "Outline", rect.width);
    region.patch(0, 0, rect.width, super::canvas::Patch::face(&faces::HEADER));
    region.patch(0, 0, painted, super::canvas::Patch::face(face));
}

/// The mode answers where an outline entry lands. Movement, synchronization,
/// preview origins and focus transitions are shared window behaviours.
pub(super) trait CompanionView: OutlineMotion {
    fn tree_motion(&mut self) -> Option<super::outline_tree::TreeWindow<'_>> {
        None
    }
    fn companion(&self) -> Option<&Companion>;
    fn companion_mut(&mut self) -> Option<&mut Companion>;
    fn tree_focused(&self) -> bool;
    fn set_tree_focus(&mut self, tree: bool);
    fn ensure_companion(&mut self);
    fn can_summon(&mut self) -> bool;
    fn companion_height(&self) -> usize;
    /// Whether the summoned companion fits beside contents in the current layout.
    fn companion_beside(&self) -> bool;
    fn contents_entry(&self) -> Option<usize>;
    fn companion_label_end(&self, _entry: usize) -> Option<usize> {
        None
    }
    fn contents_entry_or_first(&self) -> Option<usize> {
        self.contents_entry().or_else(|| {
            self.companion()
                .and_then(|tree| (tree.range_start < tree.range_end).then_some(tree.range_start))
        })
    }
    fn selected_row(&mut self, entry: usize) -> Option<usize>;
    fn contents_mark(&self) -> Option<Mark>;
    fn origin_row(&mut self, origin: Mark) -> Option<usize>;
    fn push_origin(&mut self, origin: Mark);
    fn pointer_window(&mut self, tree: Option<bool>) -> bool;
    fn companion_suspended(&self) -> bool {
        false
    }
    fn cancel_companion_preview(&mut self) {}
    /// Lay the tree companion out at the width its window's divider drag
    /// chose; the contents reflow for the width left. False when unchanged.
    fn set_tree_share(&mut self, share: Option<TreeShare>) -> bool;
}

pub(super) fn focus_companion(view: &mut dyn CompanionView, tree: bool, cancel: bool) {
    if tree == view.tree_focused() {
        return;
    }
    if tree {
        if !view.can_summon() {
            return;
        }
        let origin = view.contents_mark();
        view.ensure_companion();
        let selected = view.contents_entry_or_first();
        let height = view.companion_height();
        if let Some(companion) = view.companion_mut() {
            companion.shown = true;
            companion.origin = origin;
            companion.accepting = false;
            companion.hide_after_accept = false;
            if let Some(entry) = selected {
                companion.cursor = entry;
                companion.top = companion
                    .top
                    .min(entry)
                    .max(entry.saturating_sub(height.saturating_sub(1)));
            }
            // Focusing the tree only selects its row. Contents stays at
            // the origin until a later selection change requests a preview.
            companion.previewed = Some(companion.cursor);
            view.set_tree_focus(true);
        }
    } else {
        // A staged viewport can retain its old point after the full row map
        // previewed the selection. Verify the landing at acceptance, after
        // any stage adoption, rather than trusting the cached preview alone.
        if !cancel {
            let contents = view.contents_entry();
            if let Some(companion) = view.companion_mut() {
                if contents != Some(companion.cursor) {
                    companion.previewed = None;
                }
            }
        }
        if !cancel
            && view
                .companion()
                .is_some_and(|tree| tree.previewed != Some(tree.cursor))
        {
            synchronize_companion(view);
            if view
                .companion()
                .is_some_and(|tree| tree.previewed != Some(tree.cursor))
            {
                view.companion_mut().unwrap().accepting = true;
                return;
            }
        }
        if cancel {
            view.cancel_companion_preview();
        }
        if let Some(companion) = view.companion_mut() {
            companion.accepting = false;
        }
        let origin = view
            .companion_mut()
            .and_then(|companion| companion.origin.take());
        view.set_tree_focus(false);
        if let Some(companion) = view.companion_mut() {
            if companion.hide_after_accept && !cancel {
                companion.shown = false;
            }
            companion.hide_after_accept = false;
        }
        if let Some(origin) = origin {
            if cancel {
                if let Some(row) = view.origin_row(origin.clone()) {
                    let mut rows = view.window_rows();
                    rows.point = row;
                    // The origin's offset is from the window's logical top.
                    rows.top = row
                        .saturating_sub(origin.screen_offset.min(rows.height.saturating_sub(1)))
                        as isize;
                    view.set_window_rows(rows, Moved::Restored);
                    view.keep_point_visible();
                }
            } else {
                record_companion_jump(view, origin);
            }
        }
    }
}

/// Named focus and visibility actions share the existing preview barrier.
pub(super) fn companion_command(view: &mut dyn CompanionView, command: Command) -> bool {
    match command {
        Command::LineUp | Command::LineDown if view.tree_focused() => {
            let Some(mut tree) = view.tree_motion() else {
                return false;
            };
            tree.move_point(if command == Command::LineUp { -1 } else { 1 });
        }
        Command::ToggleTree => {
            if view.companion().is_some_and(|tree| tree.shown) {
                let focused = view.tree_focused();
                focus_companion(view, !focused, false);
            } else if view.can_summon() {
                view.ensure_companion();
                if let Some(tree) = view.companion_mut() {
                    tree.shown = true;
                }
                if !view.companion_beside() {
                    focus_companion(view, true, false);
                }
            }
        }
        Command::HideTree if view.companion().is_some_and(|tree| tree.shown) => {
            if view.tree_focused() {
                view.companion_mut().unwrap().hide_after_accept = true;
                focus_companion(view, false, false);
            } else {
                // Contents already owns point and viewport. Hiding its visible
                // companion must not accept a stale tree selection or move it.
                view.companion_mut().unwrap().shown = false;
            }
            return true;
        }
        Command::SelectAndHideTree if view.companion().is_some_and(|tree| tree.shown) => {
            if !view.tree_focused() {
                focus_companion(view, true, false);
            }
            view.companion_mut().unwrap().hide_after_accept = true;
            focus_companion(view, false, false);
        }
        Command::AcceptTree | Command::CancelTree if view.tree_focused() => {
            focus_companion(view, false, command == Command::CancelTree);
        }
        _ => return false,
    }
    synchronize_companion(view);
    true
}

/// Legacy view adapters resolve only companion actions through the same map.
/// Searches keep their own accept/cancel and text keys before the tree map.
pub(super) fn companion_key(view: &mut dyn CompanionView, key: KeyEvent) -> bool {
    if key.kind == KeyEventKind::Release
        || view.companion().is_some_and(|tree| tree.search.is_some())
    {
        return false;
    }
    let focused = view.tree_focused();
    let command = match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Char('t')) => {
            if focused {
                Command::AcceptTree
            } else {
                Command::ToggleTree
            }
        }
        (KeyModifiers::NONE, KeyCode::Enter) if focused => Command::AcceptTree,
        (KeyModifiers::NONE, KeyCode::Up) if focused => Command::LineUp,
        (KeyModifiers::NONE, KeyCode::Down) if focused => Command::LineDown,
        (KeyModifiers::NONE, KeyCode::Char('q' | '-')) if focused => Command::HideTree,
        (KeyModifiers::NONE, KeyCode::Esc) if focused => Command::CancelTree,
        (KeyModifiers::CONTROL, KeyCode::Char('g')) if focused => Command::CancelTree,
        _ => return false,
    };
    companion_command(view, command)
}

fn record_companion_jump(view: &mut dyn CompanionView, origin: Mark) {
    if view
        .contents_mark()
        .is_some_and(|mark| !mark.same_location(&origin))
    {
        view.push_origin(origin);
    }
}

/// Geometry binds companion label hits to named acceptance commands.
/// Label hits include leading space and one trailing blank column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CompanionMouseBinding {
    pub command: super::keymap::Command,
    entry: Option<usize>,
}

/// Resolve a Ctrl-click against a node label in the currently presented tree.
/// Text and its one trailing blank column count; chrome and blank rows do not.
pub(super) fn companion_node_click(
    view: &dyn CompanionView,
    mouse: MouseEvent,
    body: Option<InputRegion>,
) -> Option<CompanionMouseBinding> {
    use super::keymap::Command;
    use crossterm::event::{MouseButton, MouseEventKind};
    if mouse.kind != MouseEventKind::Down(MouseButton::Left)
        || !mouse.modifiers.contains(KeyModifiers::CONTROL)
    {
        return None;
    }
    let (entry, column) = companion_hit(view, mouse, body)?;
    companion_label_hit(view, entry, column).then_some(CompanionMouseBinding {
        command: Command::SelectAndHideTree,
        entry: Some(entry),
    })
}

fn companion_hit(
    view: &dyn CompanionView,
    mouse: MouseEvent,
    body: Option<InputRegion>,
) -> Option<(usize, usize)> {
    use crossterm::event::{MouseButton, MouseEventKind};
    if view.companion_suspended() || mouse.kind != MouseEventKind::Down(MouseButton::Left) {
        return None;
    }
    let tree = view.companion().filter(|tree| tree.shown)?;
    let (column, row) = body?.content_offset(mouse.column as usize, mouse.row as usize)?;
    let entry = tree.top.checked_add(row)?;
    (entry >= tree.range_start && entry < tree.range_end).then_some((entry, column))
}

fn companion_label_hit(view: &dyn CompanionView, entry: usize, column: usize) -> bool {
    view.companion_label_end(entry)
        .is_some_and(|end| column <= end)
}

pub(super) fn inactive_companion_mouse_in(
    view: &dyn CompanionView,
    mouse: MouseEvent,
    body: Option<InputRegion>,
) -> Option<CompanionMouseBinding> {
    use super::keymap::Command;
    use crossterm::event::{MouseButton, MouseEventKind};
    if view.tree_focused()
        || view.companion_suspended()
        || mouse.kind != MouseEventKind::Down(MouseButton::Left)
        || !view.companion().is_some_and(|tree| tree.shown)
    {
        return None;
    }
    let hit = companion_hit(view, mouse, body);
    let entry = hit.map(|(entry, _)| entry);
    let label = hit.is_some_and(|(entry, column)| companion_label_hit(view, entry, column));
    Some(CompanionMouseBinding {
        command: if label {
            Command::AcceptTree
        } else {
            Command::ToggleTree
        },
        entry: entry.filter(|_| label),
    })
}

#[cfg(test)]
pub(super) fn inactive_companion_mouse(
    view: &dyn CompanionView,
    mouse: MouseEvent,
) -> Option<CompanionMouseBinding> {
    // Legacy tests supply a local tree surface; production always supplies the
    // successfully presented allocation at the dispatch call site.
    inactive_companion_mouse_in(
        view,
        mouse,
        Some(InputRegion {
            origin: (0, HEADER_ROWS),
            visible: Rect {
                x: 0,
                y: HEADER_ROWS,
                width: usize::MAX,
                height: view.companion_height(),
            },
        }),
    )
}

pub(super) fn run_companion_mouse(view: &mut dyn CompanionView, binding: CompanionMouseBinding) {
    use super::keymap::Command;
    match binding.command {
        Command::ToggleTree => focus_companion(view, true, false),
        Command::AcceptTree => {
            accept_companion_entry(view, binding.entry.unwrap(), false);
        }
        Command::SelectAndHideTree => {
            accept_companion_entry(view, binding.entry.unwrap(), true);
        }
        _ => unreachable!("companion bindings use accept, select-and-hide or toggle"),
    }
}

fn accept_companion_entry(view: &mut dyn CompanionView, entry: usize, hide: bool) {
    let was_focused = view.tree_focused();
    if hide && !was_focused {
        // Entering tree focus records the current contents mark as the origin.
        focus_companion(view, true, false);
    }
    let origin = (!was_focused && !hide)
        .then(|| view.contents_mark())
        .flatten();
    let tree = view.companion_mut().unwrap();
    if !was_focused && !hide {
        tree.origin = origin;
    }
    tree.cursor = entry;
    tree.previewed = None;
    tree.last_click = None;
    // The same pending acceptance barrier queues later input while a folded
    // target is prepared; the named hide action consumes that accepted target.
    tree.accepting = true;
    if hide {
        companion_command(view, super::keymap::Command::SelectAndHideTree);
    } else {
        synchronize_companion(view);
    }
}

/// A contents command may move point to an ancestor hidden by its new folds.
/// Reflect that landing without previewing the old tree selection back into it.
pub(super) fn reflect_contents_point(view: &mut dyn CompanionView) {
    view.ensure_companion();
    if let Some(entry) = view.contents_entry_or_first() {
        if let Some(tree) = view.companion_mut() {
            tree.cursor = entry;
            tree.previewed = Some(entry);
            tree.top = tree.top.min(entry);
        }
    }
}

pub(super) fn synchronize_companion(view: &mut dyn CompanionView) {
    if view.companion_suspended() || !view.companion().is_some_and(|tree| tree.shown) {
        return;
    }
    if view.tree_focused() || view.companion().is_some_and(|tree| tree.accepting) {
        let height = view.companion_height();
        let tree = view.companion_mut().unwrap();
        tree.top = tree
            .top
            .min(tree.cursor)
            .max(tree.cursor.saturating_sub(height.saturating_sub(1)));
        let entry = tree.cursor;
        if tree.previewed == Some(entry) {
            return;
        }
        if let Some(row) = view.selected_row(entry) {
            view.point_to_row(row);
            view.place_jump();
            view.companion_mut().unwrap().previewed = Some(entry);
            if view.companion().unwrap().accepting {
                if view.tree_focused() {
                    focus_companion(view, false, false);
                } else {
                    let tree = view.companion_mut().unwrap();
                    tree.accepting = false;
                    let origin = tree.origin.take();
                    if let Some(origin) = origin {
                        record_companion_jump(view, origin);
                    }
                }
            }
        }
    } else if let Some(entry) = view.contents_entry_or_first() {
        let height = view.companion_height();
        let tree = view.companion_mut().unwrap();
        tree.cursor = entry;
        tree.top = tree
            .top
            .min(entry)
            .max(entry.saturating_sub(height.saturating_sub(1)));
        tree.previewed = Some(entry);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn layout_cache_releases_its_borrow_before_resolving_a_miss() {
        let app = crate::tui::App::new(
            "* Heading\nbody\n",
            std::path::Path::new("layout-cache.org"),
            54,
            30,
        );
        let layout = app.frame_layout();
        let cache = LayoutCache::<usize>::default();
        cache.get(0, || layout);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            cache.get(1, || {
                assert_eq!(cache.get(0, || panic!("existing entry")), layout);
                layout
            });
            assert_eq!(cache.get(1, || panic!("warm hit")), layout);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn an_undrawn_retained_window_queries_body_once_but_a_painter_still_revalidates() {
        use crate::tui::cell_map::{BodyPaint, PaintOwner, PaintRole};
        struct View {
            paint: BodyPaint,
            owner: PaintOwner,
            revision: u64,
            queries: usize,
            paints: usize,
            mutate: bool,
        }
        impl WindowPaint for View {
            fn companion_focused(&self) -> bool {
                false
            }
            fn chrome_paint(
                &mut self,
                _: &FrameLayout,
                _: Instant,
                _: PaintRole,
            ) -> Option<(PaintOwner, u64)> {
                Some((self.owner.clone(), self.revision))
            }
            fn body_paint(
                &mut self,
                _: &FrameLayout,
                _: Option<crate::tui::buffer_store::BufferId>,
                _: Instant,
            ) -> Option<(BodyPaint, Option<usize>)> {
                self.queries += 1;
                Some((self.paint.clone(), None))
            }
            fn paint_leaf(
                &mut self,
                canvas: &mut Canvas,
                layout: FrameLayout,
                _: Instant,
            ) -> io::Result<()> {
                self.paints += 1;
                for rect in [
                    layout.rects.header,
                    layout.rects.body,
                    layout.rects.modeline,
                ] {
                    canvas.region(rect).text(0, 0, "window", rect.width);
                }
                if self.mutate {
                    self.paint.revisions[0] += 1;
                }
                Ok(())
            }
        }
        let app = crate::tui::App::new(
            "* Heading\nordinary body\n",
            std::path::Path::new("retained.org"),
            54,
            30,
        );
        let mut layout = app.frame_layout();
        layout.active = false;
        let mut view = View {
            paint: BodyPaint {
                witness: app.paint_witness(None, layout),
                decoration: None,
                search: None,
                hover: None,
                revisions: [0; 6],
            },
            owner: PaintOwner::default(),
            revision: 0,
            queries: 0,
            paints: 0,
            mutate: false,
        };
        let mut canvas = Canvas::new(54, 30);
        let draw = |canvas: &mut Canvas, view: &mut View, retained| {
            canvas.begin_retained_frame(54, 30, layout, retained);
            canvas.permit_kept_body(retained);
            draw_windows(view, canvas, layout, Instant::now()).unwrap();
            assert!(!canvas.finish_body_plan());
        };
        draw(&mut canvas, &mut view, false);
        assert_eq!((view.queries, view.paints), (2, 1));
        canvas.positions.completed();
        canvas.verified_surface();
        // Warm the retained vectors before allocation-counted frames.
        draw(&mut canvas, &mut view, true);
        canvas.positions.completed();
        canvas.verified_surface();
        let before = canvas.image();
        for _ in 0..3 {
            view.queries = 0;
            view.paints = 0;
            let (_, allocations) =
                crate::alloc_count::count_allocations(|| draw(&mut canvas, &mut view, true));
            assert_eq!(allocations, 0);
            assert_eq!((view.queries, view.paints), (1, 0));
            canvas.positions.completed();
            canvas.verified_surface();
            canvas.assert_image(&before, "undrawn retained producer");
        }
        view.revision += 1;
        view.mutate = true;
        view.queries = 0;
        draw(&mut canvas, &mut view, true);
        assert_eq!(
            view.queries, 2,
            "a chrome painter can change the body identity"
        );
        assert!(canvas.kept_body_broken());
    }

    #[test]
    fn covered_prefix_rows_route_to_frame_over_divider_and_parked_window() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let mut selected = FrameLayout::in_rect(
            FrameId(4),
            WindowId::FIRST,
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 16,
            },
            PanelRequest::default(),
            0,
        );
        selected.prefix_menu = Some(Rect {
            x: 0,
            y: 11,
            width: 100,
            height: 4,
        });
        selected.divider = Some(Rect {
            x: 49,
            y: 0,
            width: 1,
            height: 15,
        });
        let mouse = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(selected.prefix_menu_contains(mouse(49, 12)));
        assert_eq!(
            selected.route_mouse(mouse(49, 12)).unwrap().target,
            MouseTarget::Frame(FrameId(4))
        );
        assert!(!selected.prefix_menu_contains(mouse(49, 10)));
        assert!(selected.route_mouse(mouse(49, 10)).is_none());

        let parked = FrameLayout::in_rect(
            FrameId(4),
            WindowId::at(1),
            Rect {
                x: 50,
                y: 0,
                width: 50,
                height: 16,
            },
            PanelRequest::default(),
            0,
        )
        .sharing_rows(selected);
        assert!(parked.prefix_menu_contains(mouse(90, 12)));
        assert_eq!(
            parked.route_mouse(mouse(90, 12)).unwrap().target,
            MouseTarget::Frame(FrameId(4))
        );
        assert!(!parked.prefix_menu_contains(mouse(100, 12)));
    }

    #[test]
    fn shared_rows_preserve_each_windows_preview_chrome() {
        let ordinary = FrameLayout::in_rect(
            FrameId(0),
            WindowId::FIRST,
            Rect {
                x: 0,
                y: 0,
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            0,
        );
        let preview = ordinary.with_preview_chrome(true);
        let peer = ordinary.sharing_rows(preview);
        assert_eq!(peer.rects.header.height, ordinary.rects.header.height);
        assert_eq!(peer.rects.body, ordinary.rects.body);
        let peer = preview.sharing_rows(ordinary);
        assert_eq!(peer.rects.header.height, 0);
        assert_eq!(peer.rects.body, preview.rects.body);
        assert_eq!(peer.rects.modeline, ordinary.rects.modeline);
    }

    #[test]
    fn lower_subtree_row_sharing_preserves_independent_chrome_and_preview_origins() {
        for width in [54, 120] {
            let size = ScreenSize { width, height: 30 };
            let frame_size = ScreenSize {
                width: width * 2 + 1,
                height: 59,
            };
            for selected_preview in [false, true] {
                for peer_preview in [false, true] {
                    for headerless in [false, true] {
                        for tree in [false, true] {
                            let make = |preview, headerless| {
                                let mut request = LayoutRequest::for_screen(
                                    size,
                                    PanelSpace::exact(false, 0),
                                    BodyMinimum(1),
                                    tree,
                                );
                                if preview {
                                    request.link_preview = LinkPreviewSpace::RightOrAbove;
                                }
                                ResponsivePolicy::resolve(request).with_preview_chrome(headerless)
                            };
                            let selected_local = make(selected_preview, false);
                            let frame = selected_local.with_frame_surface(frame_size);
                            let selected = selected_local.placed_window(
                                Rect {
                                    x: 0,
                                    y: 29,
                                    width,
                                    height: 29,
                                },
                                frame,
                            );
                            let peer = make(peer_preview, headerless).placed_window(
                                Rect {
                                    x: width + 1,
                                    y: 29,
                                    width,
                                    height: 29,
                                },
                                frame,
                            );
                            let shared = peer.sharing_rows(selected);
                            assert_eq!(shared.rects, peer.rects);
                            assert_eq!(shared.companion, peer.companion);
                            assert_eq!(shared.divider, peer.divider);
                            assert_eq!(shared.link_preview, peer.link_preview);
                            assert_eq!(shared.echo, selected.echo);
                            assert_eq!(shared.panel.prompt, selected.panel.prompt);
                            assert_eq!(shared.rects.total.y, 29);
                            assert!(shared.rects.body.y >= shared.rects.total.y);
                            assert_eq!(shared.rects.modeline.y, 57);
                            if let Some(companion) = shared.companion {
                                assert_eq!(companion.header.y, 29);
                                assert!(companion.body.y >= shared.rects.total.y);
                            }
                            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                                for _ in 0..20 {
                                    std::hint::black_box(peer.sharing_rows(selected));
                                }
                            });
                            assert_eq!(allocations, 0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn preview_chrome_reclaims_header_without_moving_modeline_or_panels() {
        for height in 0..32 {
            let normal = FrameLayout::in_rect(
                FrameId(0),
                WindowId::FIRST,
                Rect {
                    x: 4,
                    y: 3,
                    width: 54,
                    height,
                },
                PanelRequest {
                    active: true,
                    rows: 5,
                },
                0,
            );
            let preview = normal.with_preview_chrome(true);
            assert_eq!(preview.rects.header.height, 0);
            assert_eq!(preview.rects.body.y, normal.rects.header.y);
            assert_eq!(
                preview.rects.body.height,
                normal.rects.body.height + normal.rects.header.height
            );
            assert_eq!(preview.rects.modeline, normal.rects.modeline);
            assert_eq!(preview.panel.modeline, normal.panel.modeline);
            assert_eq!(preview.panel.prompt, normal.panel.prompt);
            assert_eq!(preview.panel.candidates, normal.panel.candidates);
            assert_eq!(preview.echo, normal.echo);
            assert_eq!(preview.with_preview_chrome(true).rects, preview.rects);
            assert_eq!(normal.with_preview_chrome(false).rects, normal.rects);
        }
    }

    #[test]
    fn vertical_auxiliary_content_uses_every_row_except_its_separator() {
        let owner = super::FrameLayout::single(
            super::ScreenSize {
                width: 100,
                height: 30,
            },
            super::PanelRequest::default(),
            0,
        );
        for height in 1..20 {
            let surface = super::Rect {
                x: 3,
                y: 5,
                width: 54,
                height,
            };
            let allocation = super::AuxiliaryAllocation::content_only(surface, true);
            let layout = allocation.layout(owner);
            assert_eq!(layout.rects.header.height, 0);
            assert_eq!(layout.rects.modeline.height, 0);
            assert_eq!(layout.rects.body.x, surface.x);
            assert_eq!(layout.rects.body.width, surface.width);
            assert_eq!(layout.rects.body.y, surface.y);
            assert_eq!(layout.rects.body.height, height - 1);
            assert_eq!(layout.without_modeline().rects, layout.rects);
            assert!(!allocation.contains_body(owner, surface.y + height - 1, surface.x));
            if height > 1 {
                assert!(allocation.contains_body(owner, layout.rects.body.y, surface.x));
                assert!(allocation.contains_body(
                    owner,
                    layout.rects.body.y + height - 2,
                    surface.x + surface.width - 1
                ));
            }
        }
    }

    #[test]
    fn top_preview_row_sharing_keeps_each_host_header_with_its_document() {
        let ordinary = FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        );
        let mut request = LayoutRequest::for_screen(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelSpace::exact(false, 0),
            BodyMinimum(1),
            false,
        );
        request.link_preview = LinkPreviewSpace::RightOrAbove;
        let top = ResponsivePolicy::resolve(request);
        assert_eq!(top.link_preview.unwrap().y, 0);
        assert_eq!(top.rects.header.y, 14);
        assert_eq!(top.rects.body.y, 15);
        let peer = ordinary.sharing_rows(top);
        assert_eq!(peer.rects.header.y, 0);
        assert_eq!(peer.rects.body.y, 1);
        assert_eq!(peer.rects.body.height, 27);
        let refitted = top.sharing_rows(ordinary);
        assert_eq!(refitted.rects, top.rects);
        assert_eq!(refitted.link_preview, top.link_preview);
        assert_eq!(top.sharing_rows(top).rects, top.rects);
    }

    #[test]
    fn short_right_previews_reclaim_every_row_and_keep_their_gutter_passive() {
        let owner = FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 15,
            },
            PanelRequest::default(),
            0,
        );
        let mut canvas = Canvas::new(100, 15);
        for height in 0..12 {
            let surface = Rect {
                x: 51,
                y: 2,
                width: 49,
                height,
            };
            for modeline in [false, true] {
                let allocation = AuxiliaryAllocation::beside(surface, modeline);
                let layout = allocation.layout(owner);
                assert_eq!(layout.rects.body, surface);
                assert_eq!(layout.rects.header.height, 0);
                assert_eq!(layout.rects.modeline.height, 0);
                assert!(!allocation.contains_body(owner, surface.y, surface.x - 1));
                if height > 0 {
                    assert!(allocation.contains_body(owner, surface.y, surface.x));
                    assert!(allocation.contains_body(
                        owner,
                        surface.y + height - 1,
                        surface.x + surface.width - 1
                    ));
                }
                allocation.draw_border(&mut canvas);
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..20 {
                        allocation.draw_border(&mut canvas);
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    #[test]
    fn inset_border_encloses_provider_chrome_with_external_blank_padding() {
        let surface = super::Rect {
            x: 50,
            y: 1,
            width: 49,
            height: 27,
        };
        let owner = super::FrameLayout::in_rect(
            super::FrameId(0),
            super::WindowId::FIRST,
            super::Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 30,
            },
            super::PanelRequest::default(),
            0,
        );
        let inset = super::InsetWindow::new(surface);
        let layout = inset.layout(owner);
        assert_eq!(layout.rects.header.y, 2);
        assert_eq!(layout.rects.body.y, 3);
        assert_eq!(layout.rects.body.width, 47);
        assert_eq!(layout.rects.modeline.y, 25);
        assert_eq!(inset.border.y + inset.border.height - 1, 26);
        assert_eq!(layout.echo.height, 0);
        assert_eq!(layout.surface, layout.rects.total);
        let mut canvas = super::Canvas::new(100, 30);
        super::draw_box_border(&mut canvas, inset.border, &super::faces::PREVIEW_BORDER);
        assert!(canvas.row_text(1).contains("┌"));
        assert!(canvas.row_text(26).contains("┘"));
        assert!(canvas.row_text(27).trim().is_empty());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                super::draw_box_border(&mut canvas, inset.border, &super::faces::PREVIEW_BORDER);
            }
        });
        assert_eq!(allocations, 0);
        for width in 0..3 {
            for height in 0..3 {
                super::draw_box_border(
                    &mut canvas,
                    super::Rect {
                        width,
                        height,
                        ..surface
                    },
                    &super::faces::PREVIEW_BORDER,
                );
            }
        }
    }

    use super::*;

    #[test]
    fn passive_link_preview_placement_and_row_sharing_keep_mouse_authority() {
        let make = |width, panel| {
            let mut request = LayoutRequest::for_screen(
                ScreenSize { width, height: 30 },
                PanelSpace::exact(panel, 0),
                BodyMinimum(1),
                false,
            );
            request.link_preview = LinkPreviewSpace::RightOrAbove;
            ResponsivePolicy::resolve(request)
        };
        let wide = make(100, false).placed(Placement {
            x: 17,
            frame_width: 200,
        });
        let preview = wide.link_preview.unwrap();
        assert_eq!(preview.x, 67);
        let mouse = MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: preview.x as u16,
            row: preview.y as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(wide.route_mouse(mouse).is_none());
        assert!(wide
            .route_mouse(MouseEvent {
                column: 18,
                ..mouse
            })
            .is_some());
        let panel = make(54, true);
        let hidden = make(54, false).sharing_rows(panel);
        assert!(hidden.link_preview.is_none());
        assert_eq!(hidden.rects.body.height, panel.rects.body.height);
        let restored = hidden.sharing_rows(make(54, false));
        assert!(restored.link_preview.is_some());
        assert_eq!(restored.rects.body.height, 13);
        let unsplit = FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        )
        .sharing_rows(make(54, false));
        assert!(unsplit.link_preview.is_none());
        assert_eq!(unsplit.rects.body.height, 27);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(wide.route_mouse(mouse));
                std::hint::black_box(hidden.sharing_rows(make(54, false)));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn entry_preview_moves_above_at_phone_width_and_right_at_desktop_width() {
        let body = Rect {
            x: 7,
            y: 3,
            width: 54,
            height: 21,
        };
        let phone = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Responsive);
        assert_eq!(phone.preview, Rect { height: 10, ..body });
        assert_eq!(
            phone.entries,
            Rect {
                y: 13,
                height: 11,
                ..body
            }
        );

        let desktop_body = Rect { width: 120, ..body };
        let desktop =
            ResponsivePolicy::entry_preview(desktop_body, EntryPreviewPlacement::Responsive);
        assert_eq!(
            desktop.entries,
            Rect {
                width: 48,
                ..desktop_body
            }
        );
        assert_eq!(
            desktop.preview,
            Rect {
                x: 56,
                width: 71,
                ..desktop_body
            }
        );
    }

    #[test]
    fn above_entry_preview_keeps_full_width_and_bounds_without_allocations() {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [0, 1, 54, 80, 120] {
                for height in 0..=30 {
                    let body = Rect {
                        x: 7,
                        y: 3,
                        width,
                        height,
                    };
                    let pair = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Above);
                    assert_eq!(pair.entries.width, body.width);
                    assert_eq!(pair.preview.width, body.width);
                    assert_eq!(pair.entries.x, body.x);
                    assert_eq!(pair.preview.x, body.x);
                    assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
                    assert_eq!(pair.entries.height + pair.preview.height, body.height);
                    if width == 0 || height < 7 {
                        assert_eq!(pair.preview.height, 0);
                    } else {
                        assert!(pair.preview.height >= 4);
                        assert!(pair.entries.height >= 3);
                    }
                }
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn entry_preview_allocations_fit_tiny_and_offset_bodies_without_allocating() {
        for width in [0, 1, 32, 54, 79, 80, 120] {
            for height in 0..=12 {
                let body = Rect {
                    x: 5,
                    y: 9,
                    width,
                    height,
                };
                let pair = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Responsive);
                for rect in [pair.entries, pair.preview] {
                    assert!(rect.x >= body.x);
                    assert!(rect.y >= body.y);
                    assert!(rect.x + rect.width <= body.x + body.width);
                    assert!(rect.y + rect.height <= body.y + body.height);
                }
                if height < 4 || (width < 80 && height < 7) || width == 0 {
                    assert_eq!(pair.entries, body);
                    assert_eq!(pair.preview.height, 0);
                } else if width < 80 {
                    assert!(pair.entries.height >= 3);
                    assert!(pair.preview.height >= 4);
                    assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
                } else {
                    assert_eq!(pair.entries.y, pair.preview.y);
                    assert_eq!(pair.entries.x + pair.entries.width + 1, pair.preview.x);
                }
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            std::hint::black_box(ResponsivePolicy::entry_preview(
                Rect {
                    x: 7,
                    y: 3,
                    width: 120,
                    height: 21,
                },
                EntryPreviewPlacement::Responsive,
            ));
        });
        assert_eq!(allocations, 0);
    }
    use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

    #[test]
    fn stacked_placement_retains_local_chrome_and_routes_shared_echo() {
        let mouse = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        for width in [10, 54, 120] {
            let local =
                FrameLayout::single(ScreenSize { width, height: 11 }, PanelRequest::default(), 1);
            let frame = local.with_frame_surface(ScreenSize { width, height: 21 });
            let top = local.placed_window(
                Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 10,
                },
                frame,
            );
            let bottom = local.placed_window(
                Rect {
                    x: 0,
                    y: 10,
                    width,
                    height: 10,
                },
                frame,
            );
            assert_eq!(top.rects.modeline.y, 9);
            assert_eq!(bottom.rects.modeline.y, 19);
            assert_eq!(bottom.rects.header.y, 10);
            assert_eq!(bottom.rects.body.y, local.rects.body.y + 10);
            assert_eq!(top.echo.y, 20);
            assert_eq!(top.echo, bottom.echo);
            assert!(!top.window_contains(0, 10));
            assert!(!bottom.window_contains(0, 9));
            assert!(bottom.window_contains(0, 19));
            assert_eq!(
                bottom.route_mouse(mouse(0, 20)).unwrap().target,
                MouseTarget::Frame(bottom.frame)
            );
            assert_eq!(bottom.route_mouse(mouse(0, 10)).unwrap().event.row, 0);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    std::hint::black_box(local.placed_window(
                        Rect {
                            x: 0,
                            y: 10,
                            width,
                            height: 10,
                        },
                        frame,
                    ));
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn placement_resolves_link_preview_once_from_the_full_contents_band() {
        for width in [54, 100] {
            for space in [LinkPreviewSpace::Disabled, LinkPreviewSpace::RightOrAbove] {
                let mut request = LayoutRequest::for_screen(
                    ScreenSize { width, height: 30 },
                    PanelSpace::exact(false, 0),
                    BodyMinimum(1),
                    false,
                );
                request.link_preview = space;
                let local = ResponsivePolicy::resolve(request);
                for (x, y, frame_width, frame_height) in [
                    (0, 0, width, 30),
                    (width + 1, 0, width * 2 + 1, 30),
                    (0, 29, width, 59),
                ] {
                    let frame = local.with_frame_surface(ScreenSize {
                        width: frame_width,
                        height: frame_height,
                    });
                    let placed = local.placed_window(
                        Rect {
                            x,
                            y,
                            width,
                            height: 29,
                        },
                        frame,
                    );
                    assert_eq!(placed.rects.header.y, local.rects.header.y + y);
                    assert_eq!(placed.rects.body.y, local.rects.body.y + y);
                    assert_eq!(placed.rects.body.height, local.rects.body.height);
                    assert_eq!(placed.rects.body.width, local.rects.body.width);
                    let preview = local.link_preview.map(|rect| Rect {
                        x: rect.x + x,
                        y: rect.y + y,
                        ..rect
                    });
                    assert_eq!(placed.link_preview, preview);
                }
            }
        }
    }

    #[test]
    fn stacked_peers_clip_before_frame_candidates_for_either_selection() {
        let ordinary = FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 11,
            },
            PanelRequest::default(),
            1,
        );
        let query = FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 11,
            },
            PanelRequest {
                active: true,
                rows: 3,
            },
            1,
        );
        let frame = query.with_frame_surface(ScreenSize {
            width: 54,
            height: 21,
        });
        let panel_top = frame.panel.candidates.y.min(frame.panel.prompt.y);
        for selected_y in [0, 10] {
            let selected = query.placed_window(
                Rect {
                    x: 0,
                    y: selected_y,
                    width: 54,
                    height: 10,
                },
                frame,
            );
            let peer = ordinary.placed_window(
                Rect {
                    x: 0,
                    y: 10 - selected_y,
                    width: 54,
                    height: 10,
                },
                selected,
            );
            for placed in [selected, peer] {
                assert!(placed.rects.body.y + placed.rects.body.height <= panel_top);
                assert!(placed.rects.modeline.y + placed.rects.modeline.height <= panel_top);
                assert_eq!(placed.panel.prompt, frame.panel.prompt);
                assert_eq!(placed.panel.candidates, frame.panel.candidates);
            }
        }
    }

    #[test]
    fn nested_split_admission_uses_the_selected_leaf_allocation() {
        let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
        frame.split_selected(Axis::Columns).unwrap();
        let size = ScreenSize {
            width: 41,
            height: 30,
        };
        let panel = FrameLayout::single(size, PanelRequest::default(), 1);
        let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
        frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
        let rect = leaves[0].1;
        assert!(frame.can_split(Axis::Columns, size));
        assert!(!frame.can_split_rect(Axis::Columns, rect));
        assert!(frame.can_split_rect(Axis::Rows, rect));
        assert!(!frame.can_split_rect(Axis::Rows, Rect { height: 5, ..rect }));
        assert!(frame.can_split_rect(Axis::Rows, Rect { height: 6, ..rect }));
        assert!(!frame.can_split_rect(
            Axis::Columns,
            Rect {
                height: 2,
                width: 100,
                ..rect
            }
        ));
    }

    #[test]
    fn nested_boundaries_route_to_the_visible_leaf_on_each_segment() {
        let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
        let lower = frame.split_selected(Axis::Rows).unwrap();
        let upper_right = frame.split_selected(Axis::Columns).unwrap();
        frame.focus(FocusTarget::Window(lower));
        let lower_right = frame.split_selected(Axis::Columns).unwrap();
        let size = ScreenSize {
            width: 101,
            height: 25,
        };
        let panel = FrameLayout::single(size, PanelRequest::default(), 1);
        let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
        frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
        assert_eq!(dividers.len(), 2);
        assert_eq!(dividers[0].x, dividers[1].x);
        assert_eq!(
            vertical_line_at(&dividers, &leaves, 0..24, 50, 3),
            Some(MouseTarget::VerticalLine(WindowId::FIRST))
        );
        assert_eq!(
            vertical_line_at(&dividers, &leaves, 0..24, 50, 15),
            Some(MouseTarget::VerticalLine(lower))
        );
        assert_eq!(
            horizontal_line_at(&leaves, 3, 11),
            Some(MouseTarget::HorizontalLine(WindowId::FIRST))
        );
        assert_eq!(
            horizontal_line_at(&leaves, 70, 11),
            Some(MouseTarget::HorizontalLine(upper_right))
        );
        assert_eq!(horizontal_line_at(&leaves, 70, 23), None);
        assert_eq!(horizontal_line_at(&leaves, 70, 10), None);
        assert_eq!(horizontal_line_at(&leaves, 50, 11), None);
        assert_eq!(leaves[3].0, lower_right);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for row in 0..25 {
                std::hint::black_box(horizontal_line_at(&leaves, 30, row));
                std::hint::black_box(vertical_line_at(&dividers, &leaves, 0..24, 50, row));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn panel_rows_reduce_nested_split_admission_and_resize_space() {
        let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
        frame.split_selected(Axis::Rows).unwrap();
        let size = ScreenSize {
            width: 54,
            height: 15,
        };
        let mut request = LayoutRequest::for_screen(
            size,
            PanelSpace {
                active: true,
                capacity: CandidateCapacity::Exact(3),
            },
            BodyMinimum(1),
            false,
        );
        let panel = ResponsivePolicy::resolve(request);
        let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
        let fit = frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
        request.surface.height = fit.height;
        let reserved = ResponsivePolicy::resolve(request).panel_rows_for_height(fit.height);
        assert!(reserved > 0);
        assert!(!frame.can_split_rect(Axis::Rows, leaves[0].1));
        let root = Rect {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height - 1 - reserved,
        };
        assert!(frame.resize_selected(root, Axis::Rows, isize::MAX));
        frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
        assert_eq!(leaves[1].1.height, MIN_WINDOW_ROWS);
        assert_eq!(leaves[1].1.y + leaves[1].1.height, root.height);
        assert!(!frame.resize_selected(root, Axis::Rows, 1));
    }

    #[test]
    fn horizontal_boundary_spans_a_lower_subtree_divider() {
        let upper = WindowId::FIRST;
        let mut frame = Frame::new(FrameId(0), upper);
        let lower = frame.split_selected(Axis::Rows).unwrap();
        frame.focus(FocusTarget::Window(lower));
        frame.split_selected(Axis::Columns).unwrap();
        let size = ScreenSize {
            width: 101,
            height: 25,
        };
        let panel = FrameLayout::single(size, PanelRequest::default(), 1);
        let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
        frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
        assert_eq!(
            horizontal_line_at(&leaves, 50, 11),
            Some(MouseTarget::HorizontalLine(upper))
        );
    }

    #[test]
    fn split_admission_requires_both_tree_dimensions() {
        let frame = Frame::new(FrameId(0), WindowId::FIRST);
        assert!(!frame.can_split(
            Axis::Rows,
            ScreenSize {
                width: 9,
                height: 30
            }
        ));
        assert!(frame.can_split(
            Axis::Rows,
            ScreenSize {
                width: 10,
                height: 7
            }
        ));
        assert!(!frame.can_split(
            Axis::Columns,
            ScreenSize {
                width: 100,
                height: 3
            }
        ));
        assert!(frame.can_split(
            Axis::Columns,
            ScreenSize {
                width: 21,
                height: 4
            }
        ));
    }

    #[test]
    fn frame_panel_budget_keeps_prepared_bodies_and_adjacent_window_chrome() {
        for capacity in [
            CandidateCapacity::Exact(0),
            CandidateCapacity::Exact(3),
            CandidateCapacity::HalfFrame,
            CandidateCapacity::LineMatches,
        ] {
            for selected_lower in [false, true] {
                let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
                let lower = frame.split_selected(Axis::Rows).unwrap();
                if selected_lower {
                    frame.focus(FocusTarget::Window(lower));
                }
                let size = ScreenSize {
                    width: 54,
                    height: 30,
                };
                let mut request = LayoutRequest::for_screen(
                    size,
                    PanelSpace {
                        active: true,
                        capacity,
                    },
                    BodyMinimum(1),
                    false,
                );
                let panel = ResponsivePolicy::resolve(request);
                let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
                let fit =
                    frame.layout_with_panel(size, panel, &mut leaves, &mut dividers, &mut stack);
                request.surface.height = fit.height;
                let local = ResponsivePolicy::resolve(request);
                let owner = local.with_frame_surface(size);
                let selected = leaves
                    .iter()
                    .find(|(id, _)| *id == frame.selected())
                    .unwrap()
                    .1;
                let placed = local.placed_window(selected, owner);
                assert_eq!(placed.rects.modeline.y + 1, selected.y + selected.height);
                assert_eq!(placed.rects.body.height, local.rects.body.height);
                assert_eq!(leaves[0].1.y + leaves[0].1.height, leaves[1].1.y);
                let reserved = local.panel_rows_for_height(fit.height);
                assert_eq!(
                    leaves[1].1.y + leaves[1].1.height + reserved + 1,
                    size.height
                );
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..100 {
                        std::hint::black_box(frame.layout_with_panel(
                            size,
                            panel,
                            &mut leaves,
                            &mut dividers,
                            &mut stack,
                        ));
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    #[test]
    fn split_admission_keeps_two_window_chromes_and_one_frame_echo() {
        let frame = Frame::new(FrameId(0), WindowId::FIRST);
        assert!(!frame.can_split(
            Axis::Rows,
            ScreenSize {
                width: 54,
                height: 6
            }
        ));
        assert!(frame.can_split(
            Axis::Rows,
            ScreenSize {
                width: 54,
                height: 7
            }
        ));
        assert!(!frame.can_split(
            Axis::Columns,
            ScreenSize {
                width: 20,
                height: 30
            }
        ));
        assert!(frame.can_split(
            Axis::Columns,
            ScreenSize {
                width: 21,
                height: 30
            }
        ));
    }

    #[test]
    fn placement_shifts_the_window_and_widens_only_the_frame_rows() {
        let size = ScreenSize {
            width: 50,
            height: 20,
        };
        let alone = FrameLayout::single(
            size,
            PanelRequest {
                active: true,
                rows: 3,
            },
            1,
        );
        let same = alone.placed(Placement {
            x: 0,
            frame_width: 50,
        });
        assert_eq!(
            format!("{same:?}"),
            format!("{alone:?}"),
            "one window is unchanged"
        );
        let right = alone.placed(Placement {
            x: 51,
            frame_width: 101,
        });
        for (placed, own) in [
            (right.rects.total, alone.rects.total),
            (right.rects.header, alone.rects.header),
            (right.rects.body, alone.rects.body),
            (right.rects.modeline, alone.rects.modeline),
        ] {
            assert_eq!(
                placed,
                Rect {
                    x: own.x + 51,
                    ..own
                }
            );
        }
        for (placed, own) in [
            (right.panel.prompt, alone.panel.prompt),
            (right.panel.candidates, alone.panel.candidates),
            (right.echo, alone.echo),
        ] {
            assert_eq!(placed, Rect { width: 101, ..own });
        }
        let mouse = |column: u16, row: u16| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let body = right.route_mouse(mouse(53, 2)).unwrap();
        assert_eq!(body.target, MouseTarget::Window(alone.window));
        assert_eq!((body.event.column, body.event.row), (2, 2));
        let echo = right.route_mouse(mouse(3, 19)).unwrap();
        assert_eq!(echo.target, MouseTarget::Frame(alone.frame));
        assert_eq!(
            right.body_input(body.target).unwrap().content_offset(2, 2),
            alone.body_input(body.target).unwrap().content_offset(2, 2)
        );
    }

    #[test]
    fn presented_input_queries_preserve_shift_and_clipped_mapping_origin() {
        let mut layout = FrameLayout::in_rect(
            FrameId(9),
            WindowId::at(2),
            Rect {
                x: 4,
                y: 8,
                width: 20,
                height: 20,
            },
            PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        layout.surface = Rect {
            x: 7,
            y: 11,
            width: 4,
            height: 3,
        };
        let body = layout
            .body_input(MouseTarget::Window(WindowId::at(2)))
            .unwrap();
        assert_eq!(body.origin, (0, 1));
        assert_eq!(body.content_offset(3, 3), Some((3, 2)));
        assert_eq!(body.content_offset(7, 3), None);
        assert!(layout
            .header_input(MouseTarget::Window(WindowId::at(2)))
            .unwrap()
            .content_offset(3, 3)
            .is_none());
        assert!(layout
            .body_input(MouseTarget::Frame(layout.frame))
            .is_none());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                std::hint::black_box(layout.body_input(MouseTarget::Window(WindowId::at(2))));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn frame_panel_is_surface_local_beside_contents_and_conversion_is_free() {
        let layout = ResponsivePolicy::resolve(LayoutRequest {
            frame: FrameId(8),
            window: WindowId::FIRST,
            surface: Rect {
                x: 5,
                y: 7,
                width: 100,
                height: 30,
            },
            panel: PanelSpace::exact(true, 6),
            minimum_body: BodyMinimum(1),
            companion: true,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        });
        assert!(layout.companion.is_some());
        assert!(layout.rects.total.x > 5);
        let local = layout.frame_panel();
        for (absolute, translated) in [
            (layout.panel.prompt, local.prompt),
            (layout.panel.candidates, local.candidates),
            (layout.panel.modeline, local.modeline),
        ] {
            assert_eq!(
                translated,
                Rect {
                    x: absolute.x - 5,
                    y: absolute.y - 7,
                    ..absolute
                }
            );
        }
        let mouse = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        for row in [
            layout.panel.prompt.y,
            layout.panel.candidates.y,
            layout.panel.candidates.y + 5,
            layout.echo.y,
        ] {
            let routed = layout.route_mouse(mouse(5, row as u16)).unwrap();
            assert_eq!(routed.target, MouseTarget::Frame(FrameId(8)));
            assert_eq!(
                (routed.event.column, routed.event.row as usize),
                (0, row - 7)
            );
        }
        assert!(layout
            .route_mouse(mouse(layout.divider.unwrap().x as u16, 8))
            .is_none());
        assert!(layout
            .route_mouse(mouse(4, layout.panel.candidates.y as u16))
            .is_none());
        assert!(layout
            .route_mouse(mouse(105, layout.panel.candidates.y as u16))
            .is_none());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(layout.frame_panel());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn companion_policy_thresholds_and_resize() {
        use CompanionLayout::{Beside, Hidden, Whole};
        for (width, rows, shown, expected) in [
            (100, 8, false, Hidden),
            (99, 8, true, Whole),
            (100, 7, true, Whole),
            (100, 8, true, Beside { tree_width: 30 }),
            (109, 8, true, Beside { tree_width: 32 }),
            (160, 8, true, Beside { tree_width: 48 }),
            (usize::MAX, 8, true, Beside { tree_width: 48 }),
            (0, 0, true, Whole),
            (0, 0, false, Hidden),
        ] {
            assert_eq!(companion_layout(width, rows, shown), expected);
        }
        for width in [100, 54, 160, 99, 100] {
            let layout = FrameLayout::with_tree(
                ScreenSize { width, height: 30 },
                PanelRequest::default(),
                1,
                true,
            );
            assert_eq!(layout.companion.is_some(), width >= 100);
            assert_eq!(layout.echo.y, 29);
            assert_eq!(layout.rects.modeline.width, width);
            assert_eq!(layout.rects.modeline.y, 28);
        }
    }

    #[test]
    fn companion_layout_reserves_panel_once_and_routes_each_rectangle() {
        let mouse = |column, row| MouseEvent {
            column,
            row,
            kind: MouseEventKind::Moved,
            modifiers: KeyModifiers::NONE,
        };
        let layout = FrameLayout::with_tree(
            ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest {
                active: true,
                rows: 5,
            },
            1,
            true,
        );
        let tree = layout.companion.unwrap();
        assert_eq!(
            tree.body,
            Rect {
                x: 0,
                y: 1,
                width: 30,
                height: 21
            }
        );
        assert_eq!(
            layout.rects.body,
            Rect {
                x: 31,
                y: 1,
                width: 69,
                height: 21
            }
        );
        assert_eq!(
            layout.route_mouse(mouse(29, 21)).unwrap().target,
            MouseTarget::Companion(WindowId::FIRST)
        );
        assert!(layout.route_mouse(mouse(30, 21)).is_none());
        let contents = layout.route_mouse(mouse(31, 1)).unwrap();
        assert_eq!(contents.target, MouseTarget::Window(WindowId::FIRST));
        assert_eq!((contents.event.column, contents.event.row), (0, 1));
        for row in 22..30 {
            let routed = layout.route_mouse(mouse(0, row)).unwrap();
            assert_eq!(
                routed.target,
                if row == 22 {
                    MouseTarget::Window(WindowId::FIRST)
                } else {
                    MouseTarget::Frame(FrameId(0))
                }
            );
        }
        assert!(layout.route_mouse(mouse(100, 0)).is_none());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [0, 54, 99, 100, 160] {
                std::hint::black_box(FrameLayout::with_tree(
                    ScreenSize { width, height: 30 },
                    PanelRequest::default(),
                    1,
                    true,
                ));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn mouse_routing_uses_target_origins_and_half_open_bounds() {
        let layout = FrameLayout::in_rect(
            FrameId(3),
            WindowId::at(7),
            Rect {
                x: 12,
                y: 4,
                width: 54,
                height: 30,
            },
            PanelRequest {
                active: true,
                rows: 5,
            },
            1,
        );
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            for (row, target) in [
                (4, MouseTarget::Window(WindowId::at(7))),
                (5, MouseTarget::Window(WindowId::at(7))),
                (26, MouseTarget::Window(WindowId::at(7))),
                (27, MouseTarget::Frame(FrameId(3))),
                (28, MouseTarget::Frame(FrameId(3))),
                (29, MouseTarget::Frame(FrameId(3))),
                (33, MouseTarget::Frame(FrameId(3))),
            ] {
                let mouse = MouseEvent {
                    kind,
                    row,
                    column: 65,
                    modifiers: KeyModifiers::ALT,
                };
                let routed = layout.route_mouse(mouse).unwrap();
                assert_eq!(routed.target, target);
                assert_eq!(
                    routed.event,
                    MouseEvent {
                        row: row - 4,
                        column: 53,
                        ..mouse
                    }
                );
            }
        }
        for (row, column) in [(3, 12), (4, 11), (34, 12), (4, 66)] {
            assert!(layout
                .route_mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    row,
                    column,
                    modifiers: KeyModifiers::NONE,
                })
                .is_none());
        }
    }

    #[test]
    fn the_divider_routes_to_the_window_on_its_left_above_the_modelines() {
        let column = |x, width| Rect {
            x,
            y: 0,
            width,
            height: 30,
        };
        let (left, right) = (WindowId::at(0), WindowId::at(1));
        let leaves = [(left, column(0, 70)), (right, column(71, 50))];
        let dividers = [column(70, 1)];
        let hit = |x, y| vertical_line_at(&dividers, &leaves, 0..27, x, y);
        assert_eq!(hit(70, 0), Some(MouseTarget::VerticalLine(left)));
        assert_eq!(hit(70, 26), Some(MouseTarget::VerticalLine(left)));
        assert_eq!(hit(70, 27), None, "the modelines meet below the divider");
        assert_eq!(hit(69, 5), None);
        assert_eq!(hit(71, 5), None);
        assert_eq!(vertical_line_at(&[], &leaves[..1], 0..27, 70, 5), None);
        assert_eq!(MouseTarget::VerticalLine(left).focus(), None);
    }

    #[test]
    fn mouse_routing_clips_tiny_frames_and_does_not_allocate() {
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: 0,
            column: 0,
            modifiers: KeyModifiers::NONE,
        };
        for height in 0..4 {
            let layout =
                FrameLayout::single(ScreenSize { width: 1, height }, PanelRequest::default(), 1);
            assert_eq!(layout.route_mouse(mouse).is_some(), height > 0);
            if height > 0 {
                assert_eq!(
                    layout
                        .route_mouse(MouseEvent {
                            row: height as u16 - 1,
                            ..mouse
                        })
                        .unwrap()
                        .target,
                    MouseTarget::Frame(FrameId(0))
                );
            }
            assert!(layout
                .route_mouse(MouseEvent {
                    row: height as u16,
                    ..mouse
                })
                .is_none());
        }
        let layout = FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest::default(),
            1,
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for row in 0..30 {
                std::hint::black_box(layout.route_mouse(MouseEvent { row, ..mouse }));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn single_window_reserves_panel_and_echo_once() {
        for (width, height) in [(100, 30), (54, 30), (40, 10)] {
            for rows in [0, 3, 5] {
                for active in [false, true] {
                    let layout = FrameLayout::single(
                        ScreenSize { width, height },
                        PanelRequest { active, rows },
                        1,
                    );
                    assert_eq!(layout.rects.body.width, width);
                    assert_eq!(
                        layout.rects.body.height,
                        height.saturating_sub(3 + rows + usize::from(active)).max(1)
                    );
                    assert_eq!(layout.panel.modeline.y, layout.rects.modeline.y);
                    assert_eq!(layout.panel.prompt.y, layout.rects.modeline.y + 1);
                    assert_eq!(layout.panel.candidates.y, layout.rects.modeline.y + 2);
                    assert_eq!(layout.echo.y, height - 1);
                }
            }
        }
    }

    #[test]
    fn layout_keeps_frame_identity_and_nonzero_origin() {
        let layout = FrameLayout::in_rect(
            FrameId(3),
            WindowId::at(7),
            Rect {
                x: 12,
                y: 4,
                width: 54,
                height: 30,
            },
            PanelRequest {
                active: true,
                rows: 5,
            },
            1,
        );
        assert_eq!((layout.frame, layout.window), (FrameId(3), WindowId::at(7)));
        assert_eq!(
            (
                layout.rects.body.x,
                layout.rects.body.y,
                layout.rects.body.height
            ),
            (12, 5, 21)
        );
        assert_eq!(
            (
                layout.rects.modeline.x,
                layout.panel.prompt.y,
                layout.panel.candidates.y,
                layout.echo.y
            ),
            (12, 27, 28, 33)
        );
    }

    #[test]
    fn tiny_frames_follow_explicit_body_policy_without_underflow() {
        for height in 0..5 {
            let size = ScreenSize { width: 0, height };
            assert_eq!(
                FrameLayout::single(size, PanelRequest::default(), 0)
                    .rects
                    .body
                    .height,
                height.saturating_sub(3)
            );
            assert_eq!(
                FrameLayout::single(size, PanelRequest::default(), 1)
                    .rects
                    .body
                    .height,
                height.saturating_sub(3).max(1)
            );
        }
    }

    #[test]
    fn native_fallback_body_is_addressed_clipped_and_allocation_free() {
        let layout = ResponsivePolicy::resolve(LayoutRequest {
            frame: FrameId(8),
            window: WindowId::FIRST,
            surface: Rect {
                x: 5,
                y: 7,
                width: 100,
                height: 30,
            },
            panel: PanelSpace::exact(true, 6),
            minimum_body: BodyMinimum(1),
            companion: true,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        });
        assert!(layout.panel_input(MouseTarget::Frame(FrameId(8))));
        assert!(!layout.panel_input(MouseTarget::Frame(FrameId(9))));
        assert!(!layout.panel_input(MouseTarget::Window(WindowId::FIRST)));
        for (target, rects) in [
            (MouseTarget::Window(WindowId::FIRST), layout.rects),
            (
                MouseTarget::Companion(WindowId::FIRST),
                layout.companion.unwrap(),
            ),
        ] {
            let body = layout.mouse_body(target).unwrap();
            assert_eq!(body.x, rects.body.x - rects.total.x);
            assert_eq!(body.y, rects.body.y - rects.total.y);
            assert_eq!(
                (body.width, body.height),
                (rects.body.width, rects.body.height)
            );
        }
        assert!(layout
            .mouse_body(MouseTarget::Frame(layout.frame))
            .is_none());
        assert!(layout
            .mouse_body(MouseTarget::Window(WindowId::at(99)))
            .is_none());
        for height in 0..=4 {
            let tiny = ResponsivePolicy::resolve(LayoutRequest {
                surface: Rect {
                    height,
                    ..layout.surface
                },
                companion: false,
                ..LayoutRequest {
                    frame: layout.frame,
                    window: layout.window,
                    surface: layout.surface,
                    panel: PanelSpace::exact(true, 0),
                    minimum_body: BodyMinimum(1),
                    companion: false,
                    link_preview: LinkPreviewSpace::Disabled,
                    link_preview_min_columns: 40,
                    focus_tree: None,
                    tree_share: None,
                }
            });
            let body = tiny.mouse_body(MouseTarget::Window(tiny.window)).unwrap();
            assert!(body.y + body.height <= height.max(body.y));
            if height == 0 {
                assert_eq!(body.height, 0);
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(layout.mouse_body(MouseTarget::Window(WindowId::FIRST)));
                std::hint::black_box(layout.panel_input(MouseTarget::Frame(layout.frame)));
            }
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn preamble_chrome_maps_input_and_movement_without_shifting_frame_rows() {
        for width in [100, 54] {
            let normal =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            let hidden = normal.with_initial_header(Some(10), 9);
            let shown = normal.with_initial_header(Some(10), 10);
            assert_eq!(hidden.rects.header.height, 0);
            assert_eq!(hidden.content_top(9), 9);
            assert_eq!(shown.content_top(10), 11);
            assert_eq!(shown.rects.modeline, hidden.rects.modeline);
            assert_eq!(shown.echo, hidden.echo);
            let target = MouseTarget::Window(shown.window);
            assert_eq!(
                hidden.body_input(target).unwrap().content_offset(2, 0),
                Some((2, 0))
            );
            assert_eq!(
                shown.body_input(target).unwrap().content_offset(2, 1),
                Some((2, 1))
            );
            assert!(!shown.body_input(target).unwrap().contains(2, 0));
            assert_eq!(hidden.logical_top(10, 12, Moved::Wheel), 10);
            assert_eq!(shown.logical_top(10, 12, Moved::Wheel), 9);
            // Point motion translates against the boundary, whichever layout
            // asks: the boundary row itself reveals the opening line above.
            let rows = shown.rects.body.height + shown.rects.header.height;
            // The boundary row itself lands on the side the motion travels
            // toward: down from above, up from below.
            assert_eq!(hidden.logical_top(10, 12, Moved::Point), 10);
            assert_eq!(shown.logical_top(10, 12, Moved::Point), 9);
            for layout in [hidden, shown] {
                assert_eq!(layout.logical_top(11, 12, Moved::Point), 10);
                assert_eq!(layout.logical_top(20, 21, Moved::Point), 19);
                assert_eq!(layout.logical_top(4, 5, Moved::Point), 4);
                // Point below the window moves the top just far enough, with
                // the bottom drawn row fixed by the covering header.
                assert_eq!(
                    layout.logical_top(9, 9 + rows, Moved::Point),
                    10,
                    "a point motion crosses the boundary"
                );
                // Point on a covered row brings the row above back.
                assert_eq!(layout.logical_top(21, 20, Moved::Point), 19);
                assert_eq!(layout.logical_top(12, 10, Moved::Point), 9);
            }
            let preview = shown.with_preview_chrome(true);
            assert_eq!(preview.rects.header.height, 0);
            assert_eq!(preview.content_top(10), 10);
            assert_eq!(preview.logical_top(10, 12, Moved::Point), 10);
            let peer = normal.sharing_rows(hidden);
            assert_eq!(peer.rects.header.height, 1);
            assert_eq!(peer.content_top(10), 10);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for top in 0..100 {
                    let layout = normal.with_initial_header(Some(10), top);
                    std::hint::black_box(layout.content_top(top));
                    std::hint::black_box(layout.body_input(target));
                }
            });
            assert_eq!(allocations, 0);
        }
        // A first node on the top row still hides the header there
        // (decision-header-bof); past its opening row the header covers a
        // row. A window that does not start at the beginning of the file
        // keeps its row.
        for width in [100, 54] {
            let normal =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            let top = normal.with_initial_header(Some(1), 0);
            assert_eq!(top.rects.header.height, 0);
            assert_eq!(top.content_top(0), 0);
            let below = normal.with_initial_header(Some(1), 1);
            assert_eq!(below.rects.header.height, 1);
            assert_eq!(below.content_top(1), 2);
            assert_eq!(below.rects.body.y, top.rects.body.y + 1);
            assert_eq!(below.logical_top(2, 3, Moved::Wheel), 1);
            let narrowed = normal.with_initial_header(None, 0);
            assert_eq!(narrowed.rects.header.height, 1);
            assert_eq!(narrowed.content_top(0), 0);
        }
        for height in 0..6 {
            let normal =
                FrameLayout::single(ScreenSize { width: 1, height }, PanelRequest::default(), 1);
            let hidden = normal.with_initial_header(Some(10), 0);
            let body = hidden
                .body_input(MouseTarget::Window(hidden.window))
                .unwrap();
            assert!(body.visible.height <= height);
            assert_eq!(hidden.rects.modeline, normal.rects.modeline);
        }
    }
}
