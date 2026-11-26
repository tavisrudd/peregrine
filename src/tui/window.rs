//! Frame-owned geometry and focus, including the summoned outline companion.

use crate::entry_source::EntryPreviewPlacement;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use std::{io, time::Instant};

use super::{
    Mark,
    buffer::{CommandEffects, SelectedView},
    buffer_store::BufferId,
    canvas::Canvas,
    cell_map::RegionPaint,
    keymap::Command,
    mark_ring::MarkRing,
    motion::CursorWindow,
    motion::{Moved, OutlineMotion, PointMotion},
    outline_tree::Companion,
};

use crate::faces;

use super::{HEADER_ROWS, ScreenSize, canvas::Rect};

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
    proved_header_visible: std::cell::Cell<Option<bool>>,
}

impl<K: Copy> Default for LayoutCache<K> {
    fn default() -> Self {
        Self {
            cached: std::cell::RefCell::new(None),
            proved_header_visible: std::cell::Cell::new(None),
        }
    }
}

impl<K: Copy + PartialEq> LayoutCache<K> {
    /// Preserve the last proved visibility when the current boundary is absent.
    /// Ordinary chrome carries no boundary proof into point movement.
    pub(super) fn header_boundary(&self, end: Option<usize>, top: usize) -> Option<usize> {
        if let Some(end) = end {
            self.proved_header_visible.set(Some(top >= end));
            Some(end)
        } else if self.proved_header_visible.get() == Some(true) {
            None
        } else {
            Some(usize::MAX)
        }
    }

    pub(super) fn get(&self, key: K, resolve: impl FnOnce() -> FrameLayout) -> FrameLayout {
        // Compare the key in place; copying the entire cached key/layout just
        // to test a hit defeats the prepared layout's purpose.
        if let Some((previous, layout)) = self.cached.borrow().as_ref()
            && previous == &key
        {
            return *layout;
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

#[derive(Clone, Copy, Default)]
pub(super) enum NoticeFit {
    #[default]
    Clip,
    WholeParts,
}

/// A window-owned notice shown after the focused minibuffer query. The
/// placement and face are explicit so ordinary echo messages keep defaults.
#[derive(Clone, Copy)]
pub(super) struct MinibufferNotice<'a> {
    pub text: &'a str,
    pub query_gap: usize,
    pub face: faces::FaceId,
    pub fit: NoticeFit,
}

impl<'a> MinibufferNotice<'a> {
    pub(super) fn echo(text: &'a str) -> Self {
        Self {
            text,
            query_gap: 2,
            face: faces::SEARCH_RESULT,
            fit: NoticeFit::Clip,
        }
    }
}

pub(super) trait WindowInput {
    /// Whether contents or outline-tree search is active.
    fn search_active(&self) -> bool {
        false
    }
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

impl ResponsivePolicy {
    pub(super) fn entry_preview(
        body: Rect,
        placement: EntryPreviewPlacement,
    ) -> EntryPreviewLayout {
        Self::entry_preview_with_width(body, placement, 0)
    }

    pub(super) fn entry_preview_with_width(
        body: Rect,
        placement: EntryPreviewPlacement,
        desired_width: usize,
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
            let baseline = body.width / 5 * 2;
            let cap = (body.width / 100 * 65 + body.width % 100 * 65 / 100)
                .min(body.width.saturating_sub(31));
            let entry_width = desired_width.max(baseline).min(cap.max(baseline));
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
    /// `minibuffer_extra` rows above the echo row go to the frame's wrapped
    /// minibuffer; the second result is how many of them fit.
    pub(super) fn layout_with_panel(
        &self,
        surface: ScreenSize,
        panel: FrameLayout,
        minibuffer_extra: usize,
        leaves: &mut Vec<(WindowId, Rect)>,
        dividers: &mut Vec<Rect>,
        stack: &mut Vec<(usize, Rect)>,
    ) -> (ScreenSize, usize) {
        let mut reserved = 0;
        let mut fitted = surface;
        let mut applied = 0;
        // Capacities are monotone and bounded by the fit height or an exact
        // count. Starting at zero reaches the least stable reservation.
        for _ in 0..=usize::BITS {
            applied =
                ResponsivePolicy::minibuffer_extra_fit(surface.height, reserved, minibuffer_extra);
            self.windows.layout_into(
                Rect {
                    x: 0,
                    y: 0,
                    width: surface.width,
                    height: surface
                        .height
                        .saturating_sub(1 + reserved + applied)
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
        (fitted, applied)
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
    /// How many selections the session holds, which the selected window's
    /// modeline shows; zero for every other window. A `u16` (the collection
    /// holds at most 4,096) fits the layout's padding, so the copies the
    /// frame makes of it do not grow.
    pub selections: u16,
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
    /// (decision-sticky-header). A narrowed window uses its own opening
    /// line. `None` retains ordinary chrome without asserting a boundary.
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

    /// Grow the frame's minibuffer by `extra` rows into the rows its windows
    /// gave up above it: the prompt when a panel is open, else the echo
    /// area. The layout was fitted `extra` rows shorter and promoted to the
    /// frame surface, which left those rows free (C1149).
    pub(super) fn grow_minibuffer(mut self, extra: usize) -> Self {
        let area = if self.panel.prompt.height != 0 {
            &mut self.panel.prompt
        } else {
            &mut self.echo
        };
        if area.height != 0 {
            area.y = area.y.saturating_sub(extra);
            area.height += extra;
        }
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
    fn draw_window(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()>;
    fn hovering_link(&self) -> bool;

    /// Publish the shared tree painter's staged cell extents.
    fn commit_tree_paint(&mut self, _presented: bool) {}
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
    /// An unset point, stale geometry and unsupported correspondence stay hidden.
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

/// Region behavior is shared by every text window through existing capabilities.
pub(super) trait RegionWindow: CommandEffects + CursorWindow {
    #[inline]
    fn region_paint(&self, layout: &FrameLayout, buffer: Option<BufferId>) -> Option<RegionPaint> {
        if !layout.active || layout.tree {
            return None;
        }
        self.region_capture(layout, buffer)
    }

    fn region_capture(
        &self,
        layout: &FrameLayout,
        buffer: Option<BufferId>,
    ) -> Option<RegionPaint> {
        let marks = self.region_marks()?;
        if !marks.active() {
            return None;
        }
        active_region_paint(self, marks, layout, buffer?)
    }
}
impl<T: CommandEffects + CursorWindow + ?Sized> RegionWindow for T {}

// Keep layout copies and mark cloning behind the atomic check even without LTO.
#[inline(never)]
fn active_region_paint(
    view: &(impl CursorWindow + ?Sized),
    marks: &MarkRing<Mark>,
    layout: &FrameLayout,
    buffer: BufferId,
) -> Option<RegionPaint> {
    let witness = view.position_witness(buffer, *layout)?;
    let point = view.underlying_point()?.byte;
    let mark = marks.last()?;
    let mark = witness.snapshot.position_byte(mark.exact.as_ref()?)?;
    (point != mark).then_some(RegionPaint {
        witness,
        bytes: point.min(mark)..point.max(mark),
    })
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
        if canvas.body_shifted()
            && let Some(hits) = view.retained_link_hits()
        {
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingCompanion {
    Show,
    Focus,
}

/// The mode answers where an outline entry lands. Movement, synchronization,
/// preview origins and focus transitions are shared window behaviours.
pub(super) trait CompanionView:
    OutlineMotion + super::buffer::Fit + super::buffer::LinkHover
{
    fn picker_wheel(&mut self, mouse: MouseEvent, layout: FrameLayout, target: MouseTarget);
    fn tree_motion(&mut self) -> Option<super::outline_tree::TreeWindow<'_>> {
        None
    }
    fn companion(&self) -> Option<&Companion>;
    fn companion_mut(&mut self) -> Option<&mut Companion>;
    fn tree_focused(&self) -> bool;
    fn set_tree_focus(&mut self, tree: bool);
    fn ensure_companion(&mut self);
    fn can_summon(&mut self) -> bool;
    fn outline_pending(&self) -> bool {
        false
    }
    fn pending_companion(&mut self) -> Option<&mut Option<PendingCompanion>> {
        None
    }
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

fn defer_companion(view: &mut dyn CompanionView, action: PendingCompanion) -> bool {
    if !view.outline_pending() {
        return false;
    }
    if let Some(pending) = view.pending_companion() {
        *pending = if *pending == Some(action) {
            None
        } else {
            Some(action)
        };
        return true;
    }
    false
}

pub(super) fn resolve_pending_companion(view: &mut dyn SelectedView, idle: bool) {
    let pending = view.pending_companion().and_then(Option::take);
    if idle
        && view.selected_input_mode().is_none()
        && let Some(action) = pending
    {
        match action {
            PendingCompanion::Show => {
                companion_command(view, Command::ToggleTree);
            }
            PendingCompanion::Focus => focus_companion(view, true, false),
        }
    }
}

/// Fit only when a companion transition changes the contents allocation.
fn fit_companion_transition(view: &mut dyn CompanionView, before: Rect) {
    if view.frame_layout().rects.body != before {
        let (width, height) = view.fitted();
        view.fit(width, height);
    }
}

pub(super) fn focus_companion(view: &mut dyn CompanionView, tree: bool, cancel: bool) {
    let before = view.frame_layout().rects.body;
    focus_companion_inner(view, tree, cancel);
    fit_companion_transition(view, before);
}

fn focus_companion_inner(view: &mut dyn CompanionView, tree: bool, cancel: bool) {
    if tree == view.tree_focused() {
        return;
    }
    if tree {
        if defer_companion(view, PendingCompanion::Focus) {
            return;
        }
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
            if let Some(companion) = view.companion_mut()
                && contents != Some(companion.cursor)
            {
                companion.previewed = None;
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
        // A narrow tree hid the contents and any retained preview changed
        // its height. Reveal the accepted point in the restored allocation.
        if !cancel && !view.window_rows().shows_point() {
            view.keep_point_visible();
        }
    }
}

/// Named focus and visibility actions share the existing preview barrier.
pub(super) fn companion_command(view: &mut dyn CompanionView, command: Command) -> bool {
    let before = match command {
        Command::ToggleTree
        | Command::HideTree
        | Command::SelectAndHideTree
        | Command::AcceptTree
        | Command::CancelTree => Some(view.frame_layout().rects.body),
        _ => None,
    };
    match command {
        Command::LineUp | Command::LineDown if view.tree_focused() => {
            let Some(mut tree) = view.tree_motion() else {
                return false;
            };
            tree.move_point(if command == Command::LineUp { -1 } else { 1 });
        }
        Command::ToggleTree => {
            if defer_companion(view, PendingCompanion::Show) {
                return true;
            }
            if view.companion().is_some_and(|tree| tree.shown) {
                let focused = view.tree_focused();
                focus_companion_inner(view, !focused, false);
            } else if view.can_summon() {
                view.ensure_companion();
                if let Some(tree) = view.companion_mut() {
                    tree.shown = true;
                }
                if !view.companion_beside() {
                    focus_companion_inner(view, true, false);
                }
            }
        }
        Command::HideTree if view.companion().is_some_and(|tree| tree.shown) => {
            if view.tree_focused() {
                view.companion_mut().unwrap().hide_after_accept = true;
                focus_companion_inner(view, false, false);
            } else {
                // Contents already owns point and viewport. Hiding its visible
                // companion must not accept a stale tree selection or move it.
                view.companion_mut().unwrap().shown = false;
            }
            if let Some(before) = before {
                fit_companion_transition(view, before);
            }
            return true;
        }
        Command::SelectAndHideTree if view.companion().is_some_and(|tree| tree.shown) => {
            if !view.tree_focused() {
                focus_companion_inner(view, true, false);
            }
            view.companion_mut().unwrap().hide_after_accept = true;
            focus_companion_inner(view, false, false);
        }
        Command::AcceptTree | Command::CancelTree if view.tree_focused() => {
            focus_companion_inner(view, false, command == Command::CancelTree);
        }
        _ => return false,
    }
    if let Some(before) = before {
        fit_companion_transition(view, before);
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
    if let Some(entry) = view.contents_entry_or_first()
        && let Some(tree) = view.companion_mut()
    {
        tree.cursor = entry;
        tree.previewed = Some(entry);
        tree.top = tree.top.min(entry);
    }
}

pub(super) fn synchronize_companion(view: &mut dyn CompanionView) {
    if !view.companion_suspended() && view.companion().is_some_and(|tree| tree.shown) {
        if view.tree_focused() || view.companion().is_some_and(|tree| tree.accepting) {
            let height = view.companion_height();
            let tree = view.companion_mut().unwrap();
            tree.top = tree
                .top
                .min(tree.cursor)
                .max(tree.cursor.saturating_sub(height.saturating_sub(1)));
            let entry = tree.cursor;
            if tree.previewed != Some(entry)
                && let Some(row) = view.selected_row(entry)
            {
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
    view.revalidate_link_hover(Some(true));
}

#[cfg(test)]
mod tests;
