//! Movement: the one set of point and scroll primitives every window runs
//! over its buffer, as Emacs's `next-line`, `scroll-up`, `recenter-top-bottom`
//! and `outline-forward-same-level` run over any buffer. A view answers
//! small questions through [`PointMotion`]: its rows, point, top row and
//! height ([`WindowRows`]), and where a motion leaves them. The primitives
//! own everything else: stepping point and keeping it on screen, pages and
//! half pages, the edges, wheel scrolling, the recentre cycle, and applying
//! a burst of held keys or wheel ticks.
//!
//! Structural motion asks the major mode where things are in its text:
//! [`OutlineLevels`] is the outline a mode found (Org and Markdown
//! headings, the tree's rows, tree-sitter symbols, `*log*` entries) and its
//! levels; [`OutlineMotion`] moves to a sibling or up to the enclosing entry
//! over it, and [`entry_after`] finds the next or previous entry's row.
//! Where a jump (a link, `M-t`, a mark, a tree search) leaves the window
//! is one rule too, [`OutlineMotion::place_jump`]: the mode answers only
//! where the entry at point and its subtree end.
//!
//! Where uses differ they set [`MotionOptions`] instead of copying the code:
//! text windows keep blank padding below the end ([`EndRule::Padded`]),
//! lists such as the trees end flush and let the wheel move the selection
//! when every row fits ([`MotionOptions::LIST`]), and the quick preview of
//! a document ends flush but leaves point to the wheel
//! ([`MotionOptions::PREVIEW`]). Pickers select from their matches with
//! `search_ui::SearchSelection`, which is the same kind of primitive for a
//! list whose display keeps the selection centred.

use crossterm::event::KeyCode;
use std::ops::Range;

/// Half a page of `rows`, the page keys' step.
pub(super) fn half_page(rows: usize) -> usize {
    rows.div_ceil(2).max(1)
}

/// How a window's rows end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EndRule {
    /// A text window: the top row stops short of the end so the last rows
    /// show blank padding (`eof_max_top`), and point on the last row shows
    /// that padding. Before any motion the top is kept inside the rows.
    Padded,
    /// A list: the last row may sit on the window's last row, and point
    /// motion only reveals point.
    Flush,
}

/// Where the movement of one kind of window differs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MotionOptions {
    pub(super) end: EndRule,
    /// A wheel over rows that all fit on screen moves point instead of
    /// the (fixed) top row.
    pub(super) wheel_moves_point_when_fits: bool,
}

impl MotionOptions {
    /// Org, Markdown, generated and source windows.
    pub(super) const TEXT: Self = Self {
        end: EndRule::Padded,
        wheel_moves_point_when_fits: false,
    };
    /// The heading and symbol trees.
    pub(super) const LIST: Self = Self {
        end: EndRule::Flush,
        wheel_moves_point_when_fits: true,
    };
    /// The quick preview a document shows while its full render is made.
    pub(super) const PREVIEW: Self = Self {
        end: EndRule::Flush,
        wheel_moves_point_when_fits: false,
    };
}

/// A window's point and top row over the rows point may take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowRows {
    /// Point's row.
    pub(super) point: usize,
    /// The row at the window's top. A quick preview may hold it above its
    /// first row, so point keeps the screen row it had.
    pub(super) top: isize,
    /// The rows point may take: `start..end` (a narrowing, or all rows).
    pub(super) start: usize,
    pub(super) end: usize,
    /// Rows the window shows.
    pub(super) height: usize,
}

impl WindowRows {
    fn rows(&self) -> usize {
        self.height.max(1)
    }

    /// Whether point's row is inside the rows the window shows.
    pub(super) fn shows_point(&self) -> bool {
        let top = self.top.max(0) as usize;
        self.point >= top && self.point < top.saturating_add(self.rows())
    }

    /// The last row point may take.
    fn last(&self) -> usize {
        self.end.saturating_sub(1).max(self.start)
    }

    /// The highest top row the end rule allows.
    pub(super) fn max_top(&self, end: EndRule) -> usize {
        match end {
            EndRule::Padded => super::eof_max_top(self.start, self.end, self.rows()),
            EndRule::Flush => self.end.saturating_sub(self.rows()).max(self.start),
        }
    }

    /// Clamps point into the rows and scrolls just far enough to show it.
    pub(super) fn reveal(&mut self, end: EndRule) {
        let rows = self.rows() as isize;
        let last = self.last();
        self.point = self.point.clamp(self.start, last);
        if end == EndRule::Padded {
            self.top = self.top.clamp(self.start as isize, last as isize);
        }
        let point = self.point as isize;
        if point < self.top {
            self.top = point;
        } else if point >= self.top + rows {
            self.top = point + 1 - rows;
        }
        if end == EndRule::Padded {
            let max_top = self.max_top(end) as isize;
            self.top = self.top.min(max_top);
            if self.point == self.end.saturating_sub(1) {
                self.top = max_top;
            }
        }
    }

    /// Moves point `delta` rows and shows it.
    pub(super) fn step(&mut self, delta: isize, end: EndRule) {
        self.point = self
            .point
            .saturating_add_signed(delta)
            .clamp(self.start, self.last());
        self.reveal(end);
    }

    /// Moves the top row and point by `delta` together, so point keeps its
    /// screen row while the end rule allows (`SPC`: a whole page).
    pub(super) fn page(&mut self, delta: isize, end: EndRule) {
        let max_top = self.max_top(end) as isize;
        self.top = (self.top + delta).clamp(self.start as isize, max_top.max(self.start as isize));
        self.point = self
            .point
            .saturating_add_signed(delta)
            .clamp(self.start, self.last());
        self.reveal(end);
    }

    /// Scrolls the top row by `delta`; point keeps its row while it stays
    /// on screen and otherwise sits on the nearest edge row.
    pub(super) fn scroll(&mut self, delta: isize, options: MotionOptions) {
        let max_top = self.max_top(options.end);
        if options.wheel_moves_point_when_fits && max_top == self.start {
            self.step(delta, options.end);
            return;
        }
        self.top = (self.top + delta).clamp(self.start as isize, max_top as isize);
        let top = self.top as usize;
        let last = (top + self.rows() - 1).min(self.last());
        self.point = self.point.clamp(top.min(last), last);
    }

    /// Point to the first row, shown from the top.
    pub(super) fn go_start(&mut self) {
        self.point = self.start;
        self.top = self.start as isize;
    }

    /// Point to the last row, with the rows before it filling the window
    /// (and a text window's end padding below it).
    pub(super) fn go_end(&mut self, end: EndRule) {
        self.point = self.last();
        self.top = self.max_top(end) as isize;
    }

    /// Point's row on the window's `row`th screen row, as far as the end
    /// rule allows.
    pub(super) fn put_point_on(&mut self, row: usize, end: EndRule) {
        self.top = self
            .point
            .saturating_sub(row)
            .min(self.max_top(end))
            .max(self.start) as isize;
    }

    /// Places the window after a jump to point, whose outline entry and its
    /// subtree take the rows `point..entry_end` as rendered (wrapped rows
    /// count; a target that is no entry's heading takes its one row). When
    /// they fit in the window the heading is centred, raised only as far as
    /// the subtree's last row needs to show; otherwise the heading goes one
    /// fifth of the way down, so the start of the subtree fills the window
    /// (window plan `decision-jump-placement`). The end rule holds.
    pub(super) fn place_jump(&mut self, entry_end: usize, end: EndRule) {
        let rows = self.rows();
        let span = entry_end.saturating_sub(self.point).max(1);
        let row = if span <= rows {
            (rows / 2).min(rows - span)
        } else {
            rows / 5
        };
        self.put_point_on(row, end);
    }

    /// Point in the middle of the window. `past_end` lets the top go up to
    /// the last row, so a match near the end is centred too; otherwise the
    /// end rule holds.
    pub(super) fn center(&mut self, end: EndRule, past_end: bool) {
        let max_top = if past_end {
            self.last()
        } else {
            self.max_top(end)
        };
        self.top = self
            .point
            .saturating_sub(self.rows() / 2)
            .clamp(self.start, max_top.max(self.start)) as isize;
    }
}

/// The `C-l` cycle: middle, top, bottom. Any other command restarts it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RecenterCycle(u8);

impl RecenterCycle {
    /// The screen row for this press in a window `rows` tall, and the
    /// cycle advanced to the next.
    fn next_row(&mut self, rows: usize) -> usize {
        let row = self.row(rows);
        self.0 = (self.0 + 1) % 3;
        row
    }

    /// The screen row of the press this cycle stands at, without advancing.
    fn row(self, rows: usize) -> usize {
        match self.0 {
            0 => rows / 2,
            1 => 0,
            _ => rows.saturating_sub(1),
        }
    }

    pub(super) fn reset(&mut self) {
        self.0 = 0;
    }

    /// A cycle one press past its start, for tests that carry it.
    #[cfg(test)]
    pub(super) fn advanced() -> Self {
        Self(1)
    }
}

/// What a motion did, for a view that remembers it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Moved {
    /// Point moved, or the window was placed around it.
    Point,
    /// The wheel moved the top row.
    Wheel,
    /// A saved position came back: `rows.top` is the window's own logical
    /// top row, as saved, rather than its first drawn row.
    Restored,
}

/// A motion a key asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Move {
    Lines(isize),
    HalfPages(isize),
    /// A whole page down (`SPC`).
    Page,
    Start,
    End,
}

/// The keys every window binds the same way: the arrows, the page keys
/// and `SPC`. A view's own keys (`j`, `k`, `TAB`, `g`, `G`, `Home`, `End`)
/// map to a [`Move`] in its handler.
pub(super) fn scroll_key_move(code: KeyCode) -> Option<Move> {
    match code {
        KeyCode::Up => Some(Move::Lines(-1)),
        KeyCode::Down => Some(Move::Lines(1)),
        KeyCode::PageUp => Some(Move::HalfPages(-1)),
        KeyCode::PageDown => Some(Move::HalfPages(1)),
        KeyCode::Char(' ') => Some(Move::Page),
        _ => None,
    }
}

/// The questions movement asks a window.
/// Immutable text authority and validated point installation. The movement
/// algorithm is shared; windows only project the resulting byte.
/// A cell preference is valid only for the exact window projection and source
/// point that produced it. It distinguishes cells within tabs and wide glyphs.
#[derive(Clone)]
pub(super) struct VisualPoint {
    pub witness: super::cell_map::Witness,
    pub target: super::cell_map::CellTarget,
    pub goal_column: Option<usize>,
}

impl VisualPoint {
    /// Scrolling relocates a stop without changing its content or layout.
    /// Reflow invalidates cell geometry; the durable source anchor survives.
    pub(super) fn projected(
        &self,
        witness: &super::cell_map::Witness,
        hit: super::cell_map::Hit,
    ) -> Option<super::cell_map::CellTarget> {
        if self.target.hit != hit {
            return None;
        }
        let row = self.content_row(witness)?;
        let relative = row.checked_sub(witness.top)?;
        if relative >= witness.body.height {
            return None;
        }
        Some(super::cell_map::CellTarget {
            hit,
            row: witness.body.y + relative,
            column: witness.body.x + self.target.column.checked_sub(self.witness.body.x)?,
        })
    }
    /// Retained keyboard stops remain valid when continuation scrolls them offscreen.
    pub(super) fn content_row(&self, witness: &super::cell_map::Witness) -> Option<usize> {
        if self.witness.window != witness.window
            || self.witness.buffer != witness.buffer
            || self.witness.snapshot != witness.snapshot
            || self.witness.layout != witness.layout
            || self.witness.folds != witness.folds
            || self.witness.scope != witness.scope
            || self.witness.body.width != witness.body.width
            || self.target.column < self.witness.body.x
            || self.target.column >= self.witness.body.x.saturating_add(self.witness.body.width)
            || self.target.row < self.witness.body.y
            || self.target.row >= self.witness.body.y.saturating_add(self.witness.body.height)
        {
            return None;
        }
        self.witness
            .top
            .checked_add(self.target.row.checked_sub(self.witness.body.y)?)
    }
}

pub(super) trait CursorWindow {
    /// Owner-supplied scalar validity facts, collected only on command rejection.
    fn point_validity(&self) -> Option<super::interaction_diagnostics::PointValidity> {
        None
    }

    /// Reveal a clipped adjacent cell; retain `stop` in the viewport when it fits.
    /// Return the new horizontal origin minus the old origin, in display cells.
    /// The cursor engine replays after presentation; this hook never supplies
    /// an unpresented source stop. Ordinary wrapped windows need no override.
    fn reveal_horizontal_neighbor(
        &mut self,
        _stop: &super::cursor_motion::OwnedStop,
        _forward: bool,
    ) -> Option<isize> {
        None
    }
    /// Reveal the whole logical line's requested edge when it is clipped.
    /// Wrapped windows retain their displayed-row edges by default. A true
    /// result requests a redraw; the presented cells still prove the landing.
    fn reveal_horizontal_row_edge(
        &mut self,
        _stop: &super::cursor_motion::OwnedStop,
        _end: bool,
    ) -> bool {
        false
    }
    /// A pending reveal landed or was canceled while this window still owns it.
    fn horizontal_reveal_finished(&mut self) {}
    fn underlying_point(&self) -> Option<super::cell_map::Hit> {
        self.character_hit()
    }
    fn visibility_state(&mut self) -> Option<&mut super::cursor_visibility::CursorVisibility> {
        None
    }
    fn project_anchor(
        &self,
        _anchor: super::cell_map::Hit,
    ) -> super::cursor_visibility::Projection {
        super::cursor_visibility::Projection::Unavailable
    }
    fn install_visibility_anchor(&mut self, hit: super::cell_map::Hit) {
        self.put_character_point(hit.byte);
    }
    fn character_hit(&self) -> Option<super::cell_map::Hit> {
        None
    }
    fn visual_point(&self) -> Option<&VisualPoint> {
        None
    }
    /// The content row the window sits on when it has no source point to
    /// move from (the title row), so motion can start from the nearest
    /// proven cell instead of being refused.
    fn unproven_content_row(&self) -> Option<usize> {
        None
    }
    fn cell_point_valid(&self, _point: &VisualPoint) -> bool {
        false
    }
    fn put_cell_point(&mut self, _point: VisualPoint) {}
    #[cfg(test)]
    fn character_point(&self) -> Option<(&str, usize)>;
    fn put_character_point(&mut self, byte: usize);
    #[cfg(test)]
    fn move_line_boundary(&mut self, end: bool) {
        let Some((text, byte)) = self.character_point() else {
            return;
        };
        let next = if end {
            byte + text[byte..].find('\n').unwrap_or(text.len() - byte)
        } else {
            text[..byte].rfind('\n').map_or(0, |at| at + 1)
        };
        self.put_character_point(next);
    }
    #[cfg(test)]
    fn move_character(&mut self, forward: bool) {
        let Some((text, byte)) = self.character_point() else {
            return;
        };
        let next = if forward {
            text.get(byte..)
                .and_then(|tail| tail.chars().next())
                .map(|ch| byte + ch.len_utf8())
        } else {
            text.get(..byte)
                .and_then(|head| head.char_indices().next_back())
                .map(|(byte, _)| byte)
        };
        if let Some(byte) = next {
            self.put_character_point(byte);
        }
    }
}

/// Horizontal movement consumes successfully presented cells. Hidden source
/// syntax and unproved decoration never become movement stops.
#[cfg(test)]
pub(super) fn move_presented_cell(
    view: &mut impl CursorWindow,
    cells: &super::cell_map::PresentedCells,
    witness: super::cell_map::Witness,
    cursor: Option<(usize, usize)>,
    forward: bool,
) -> bool {
    let Some(hit) = view.character_hit() else {
        return false;
    };
    let current = view
        .visual_point()
        .filter(|point| point.witness == witness && point.target.hit == hit)
        .map(|point| (point.target.column, point.target.row))
        .or_else(|| {
            cells
                .cell_for_hit(&witness, hit)
                .map(|cell| (cell.column, cell.row))
        })
        .or(cursor);
    let Some(current) = current else {
        return false;
    };
    let Some(target) = cells.next_cell(&witness, current, forward) else {
        return false;
    };
    view.put_cell_point(VisualPoint {
        witness,
        target,
        goal_column: None,
    });
    true
}

/// Reconcile content visibility before painting one complete window image.
/// This is temporary cursor state; no mark-ring operation is involved.
pub(super) fn reconcile_visibility(
    view: &mut impl CursorWindow,
    witness: &super::cell_map::Witness,
) {
    use super::cursor_visibility::{Action, CursorOwner};
    let Some(current) = view.underlying_point() else {
        return;
    };
    let owner = CursorOwner::from(witness);
    let Some(state) = view.visibility_state() else {
        return;
    };
    let anchor = state.anchor_for(&owner, current);
    let projection = view.project_anchor(anchor);
    let selection = view
        .visibility_state()
        .unwrap()
        .reconcile(&owner, current, projection);
    if selection.action != Action::Keep && selection.point.hit != current {
        view.install_visibility_anchor(selection.point.hit);
    }
}

/// Reveal another projected row without moving point. A caller redraws and
/// replays the same named command before accepting further input.
pub(super) fn reveal_cell_edge(view: &mut impl PointMotion, forward: bool, count: usize) -> bool {
    let mut rows = view.window_rows();
    let previous_top = rows.top;
    let top = rows.top.max(0) as usize;
    // Keep the starting anchor visible while exposing a bounded batch.
    let anchor_margin = if forward {
        rows.point.saturating_sub(top)
    } else {
        top.saturating_add(rows.height.saturating_sub(1))
            .saturating_sub(rows.point)
    };
    let count = count
        .max(1)
        .min(rows.height.saturating_sub(1).max(1))
        .min(anchor_margin.max(1));
    let next = if forward {
        if top.saturating_add(rows.height) >= rows.end {
            return false;
        }
        top.saturating_add(count)
            .min(rows.end.saturating_sub(rows.height))
    } else {
        if top <= rows.start {
            return false;
        }
        top.saturating_sub(count).max(rows.start)
    };
    rows.top = next as isize;
    view.set_window_rows(rows, Moved::Point);
    // An owner may clamp or translate the requested viewport. A continuation
    // needs actual progress, otherwise private composition would retry forever.
    let installed_top = view.window_rows().top;
    if forward {
        installed_top > previous_top
    } else {
        installed_top < previous_top
    }
}

pub(super) trait PointMotion {
    fn motion_options(&self) -> MotionOptions;
    /// Point, top row, the rows point may take, and the window's height.
    fn window_rows(&self) -> WindowRows;
    /// Puts point and the top row where a motion left them (`rows.start`,
    /// `rows.end` and `rows.height` are as `window_rows` gave them).
    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved);
    /// The window's `C-l` cycle.
    fn recenter_cycle(&mut self) -> &mut RecenterCycle;

    /// Explicit command entry points notify the existing cursor visibility owner.
    /// Projection clamps and reveal/recenter helpers do not call this hook.
    fn point_motion_started(&mut self) {}

    /// Moves point `delta` rows, scrolling only as far as point needs.
    fn move_point(&mut self, delta: isize) {
        let end = self.motion_options().end;
        let mut rows = self.window_rows();
        rows.step(delta, end);
        self.set_window_rows(rows, Moved::Point);
    }

    /// Keeps point inside the rows and on screen, after a jump put it
    /// anywhere.
    fn keep_point_visible(&mut self) {
        self.keep_point_visible_with_start_context(None);
    }

    /// After the window's own rows change shape (a header row arrives, for
    /// instance), keep point on screen if it was on screen in `before`, the
    /// rows as they were. Point that a wheel scroll left off screen stays
    /// where it is.
    fn keep_point_through_layout(&mut self, before: WindowRows) {
        if before.shows_point() && !self.window_rows().shows_point() {
            self.keep_point_visible();
        }
    }

    /// Reveal preceding context at the first selectable row, when it fits
    /// alongside point. Selection eligibility remains the caller's policy.
    fn keep_point_visible_with_start_context(&mut self, first_selectable: Option<usize>) {
        let end = self.motion_options().end;
        let mut rows = self.window_rows();
        rows.reveal(end);
        if first_selectable.is_some_and(|first| rows.point <= first)
            && rows.point.saturating_sub(rows.start) < rows.rows()
        {
            rows.top = rows.start as isize;
        }
        self.set_window_rows(rows, Moved::Point);
    }

    /// Places the window with `place`, which puts point on a screen row
    /// measured in the window's rows. Leaving or reaching the top of the
    /// file shows or hides the header (decision-header-bof) and changes how
    /// many rows the window draws, so a placement that crossed it is made
    /// again in the rows the window has now.
    fn place_rows(&mut self, place: &dyn Fn(&mut WindowRows)) {
        let mut rows = self.window_rows();
        place(&mut rows);
        self.set_window_rows(rows, Moved::Point);
        let mut placed = self.window_rows();
        if placed.height != rows.height {
            place(&mut placed);
            self.set_window_rows(placed, Moved::Point);
        }
    }

    /// Puts point on `row` and shows it.
    fn point_to_row(&mut self, row: usize) {
        let end = self.motion_options().end;
        self.place_rows(&|rows| {
            rows.point = row;
            rows.reveal(end);
        });
    }

    /// Scrolls the window `delta` rows, as the wheel does.
    fn scroll(&mut self, delta: isize) {
        let options = self.motion_options();
        let mut rows = self.window_rows();
        rows.scroll(delta, options);
        self.set_window_rows(rows, Moved::Wheel);
        // Scrolling off the top of the file brings the header, which covers
        // the window's first row (decision-header-bof): keep point on the
        // rows still drawn, as the wheel does at every other position.
        let mut placed = self.window_rows();
        if !placed.shows_point() {
            let top = placed.top.max(0) as usize;
            let last = (top + placed.rows() - 1).min(placed.last());
            placed.point = placed.point.clamp(top.min(last), last);
            self.set_window_rows(placed, Moved::Wheel);
        }
    }

    /// Moves the window and point a page of `delta` rows together.
    fn page(&mut self, delta: isize) {
        let end = self.motion_options().end;
        let mut rows = self.window_rows();
        rows.page(delta, end);
        self.set_window_rows(rows, Moved::Point);
    }

    fn point_to_start(&mut self) {
        let mut rows = self.window_rows();
        rows.go_start();
        self.set_window_rows(rows, Moved::Point);
    }

    fn point_to_end(&mut self) {
        let end = self.motion_options().end;
        self.place_rows(&|rows| rows.go_end(end));
    }

    /// `C-l`: point's row to the middle, then the top, then the bottom.
    fn recenter(&mut self) {
        let end = self.motion_options().end;
        let cycle = *self.recenter_cycle();
        self.place_rows(&|rows| rows.put_point_on(cycle.row(rows.rows()), end));
        self.recenter_cycle().next_row(0);
    }

    /// Point's row to the middle of the window; see [`WindowRows::center`].
    fn center_point(&mut self, past_end: bool) {
        let end = self.motion_options().end;
        self.place_rows(&|rows| rows.center(end, past_end));
    }

    fn apply_move(&mut self, motion: Move) {
        self.point_motion_started();
        let page = self.window_rows().rows();
        match motion {
            Move::Lines(lines) => self.move_point(lines),
            Move::HalfPages(pages) => self.move_point(pages * half_page(page) as isize),
            Move::Page => self.page(page as isize),
            Move::Start => self.point_to_start(),
            Move::End => self.point_to_end(),
        }
    }

    /// A coalesced run of arrow, page or wheel input `amount` rows long:
    /// keys move point, the wheel scrolls.
    fn apply_scroll_burst(&mut self, burst: super::ScrollBurst, amount: isize) {
        self.recenter_cycle().reset();
        if burst.wheel_direction().is_some() {
            self.scroll(amount);
        } else {
            self.point_motion_started();
            self.move_point(amount);
        }
    }
}

pub(super) use crate::target_selection::OutlineLevels;

/// The index of the first entry whose row is after `point` (or, going
/// back, the last whose row is before it), for entries `count` long whose
/// rows ascend.
pub(super) fn entry_after(
    count: usize,
    row_of: impl Fn(usize) -> usize,
    point: usize,
    forward: bool,
) -> Option<usize> {
    // A binary search over the ascending rows, as `partition_point`.
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = low + (high - low) / 2;
        let before = if forward {
            row_of(middle) <= point
        } else {
            row_of(middle) < point
        };
        if before {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    if forward {
        (low < count).then_some(low)
    } else {
        low.checked_sub(1)
    }
}

/// Structural motion over a window's outline: the entry point is in, and
/// how point reaches an entry. The mode answers where entries are; the
/// motion, and where a jump leaves the window ([`Self::place_jump`]), are
/// written here once.
pub(super) trait OutlineMotion: PointMotion {
    /// The window's outline.
    fn outline_levels(&self) -> &dyn OutlineLevels;
    /// The innermost entry that holds point.
    fn entry_at_point(&self) -> Option<usize>;
    /// Whether point is on the entry's own first row.
    fn point_on_entry(&self, entry: usize) -> bool;
    /// The row `entry`'s own first row is on, when it is shown.
    fn entry_row(&self, entry: usize) -> Option<usize>;
    /// The row after `entry` and its subtree as shown: the row of the next
    /// entry not inside it, or `None` for the end of the rows. A mode whose
    /// entries end before the next begins (a tree-sitter symbol's last
    /// line) answers this itself.
    fn subtree_end_row(&self, entry: usize) -> Option<usize> {
        let outline = self.outline_levels();
        let next = outline.subtree_end(entry);
        if next < outline.entry_count() {
            self.entry_row(next)
        } else {
            None
        }
    }
    /// The entries motion may reach (a narrowing, or all).
    fn entry_range(&self) -> Range<usize> {
        0..self.outline_levels().entry_count()
    }
    /// Moves point to `entry`'s row and shows it; the caller places the
    /// window ([`Self::place_jump`]).
    fn go_to_entry(&mut self, entry: usize);
    /// Moving up from `entry`, which the window may be zoomed on, to
    /// `parent`: returns whether the window handled it by zooming out.
    fn zoom_out_from(&mut self, _entry: usize, _parent: Option<usize>) -> bool {
        false
    }

    /// Places the window after a jump put point anywhere (a link, `M-t`,
    /// a mark, a tree search): centred when point's entry and its subtree
    /// fit, otherwise one fifth down; see [`WindowRows::place_jump`].
    fn place_jump(&mut self) {
        let end = self.motion_options().end;
        let rows = self.window_rows();
        let entry_end = self
            .entry_at_point()
            .filter(|&entry| self.point_on_entry(entry))
            .map_or(rows.point + 1, |entry| {
                self.subtree_end_row(entry).unwrap_or(rows.end)
            });
        self.place_rows(&|rows| rows.place_jump(entry_end.min(rows.end), end));
    }

    /// To the next (or previous) entry of the same level in the parent,
    /// placed as a jump places it.
    fn sibling_entry(&mut self, forward: bool) {
        let Some(entry) = self.entry_at_point() else {
            return;
        };
        let range = self.entry_range();
        if let Some(sibling) = self.outline_levels().sibling(entry, forward, range) {
            self.go_to_entry(sibling);
            self.place_jump();
        }
    }

    /// To the entry's own row, or from there to its parent.
    fn up_entry(&mut self) {
        let Some(entry) = self.entry_at_point() else {
            return;
        };
        if !self.point_on_entry(entry) {
            self.go_to_entry(entry);
            self.place_jump();
            return;
        }
        let range = self.entry_range();
        let parent = self.outline_levels().parent(entry, range);
        if self.zoom_out_from(entry, parent) {
            return;
        }
        if let Some(parent) = parent {
            self.go_to_entry(parent);
            self.place_jump();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_line_motion_preserves_utf8_without_allocation() {
        struct TextPoint<'a> {
            text: &'a str,
            byte: usize,
        }
        impl super::CursorWindow for TextPoint<'_> {
            fn character_point(&self) -> Option<(&str, usize)> {
                Some((self.text, self.byte))
            }
            fn put_character_point(&mut self, byte: usize) {
                self.byte = byte;
            }
        }
        use super::CursorWindow;
        let text = "α_β, 界!\nsecond line\n";
        let mut point = TextPoint { text, byte: 0 };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            point.move_line_boundary(true);
            assert_eq!(text.as_bytes()[point.byte], b'\n');
            point.move_character(true);
            assert_eq!(&text[point.byte..], "second line\n");
            point.move_line_boundary(true);
            assert_eq!(&text[point.byte..], "\n");
            point.move_line_boundary(false);
            assert_eq!(&text[point.byte..], "second line\n");
            point.move_character(false);
            point.move_line_boundary(false);
            assert_eq!(point.byte, 0);
        });
        assert_eq!(allocations, 0);
    }

    use super::*;

    fn rows(point: usize, top: isize, end: usize, height: usize) -> WindowRows {
        WindowRows {
            point,
            top,
            start: 0,
            end,
            height,
        }
    }

    #[test]
    fn text_point_motion_scrolls_at_the_edges_and_shows_end_padding() {
        let mut window = rows(0, 0, 100, 20);
        window.step(19, EndRule::Padded);
        assert_eq!((window.point, window.top), (19, 0));
        window.step(1, EndRule::Padded);
        assert_eq!((window.point, window.top), (20, 1));
        window.step(-10, EndRule::Padded);
        assert_eq!((window.point, window.top), (10, 1));
        window.step(-10, EndRule::Padded);
        assert_eq!((window.point, window.top), (0, 0));
        // The last row shows five blank rows below it.
        window.step(1000, EndRule::Padded);
        assert_eq!((window.point, window.top), (99, 85));
        assert_eq!(window.max_top(EndRule::Padded), 85);
    }

    #[test]
    fn a_page_scrolls_the_window_from_the_top_row_too() {
        let mut window = rows(0, 0, 100, 20);
        window.page(20, EndRule::Padded);
        assert_eq!((window.point, window.top), (20, 20));
        window.page(20, EndRule::Padded);
        assert_eq!((window.point, window.top), (40, 40));
        // Point from mid-window keeps its screen row.
        let mut window = rows(5, 0, 100, 20);
        window.page(20, EndRule::Padded);
        assert_eq!((window.point, window.top), (25, 20));
        // The end rule holds and point reaches the last row.
        window.page(1000, EndRule::Padded);
        assert_eq!((window.point, window.top), (99, 85));
    }

    struct Window(WindowRows, RecenterCycle);

    impl PointMotion for Window {
        fn motion_options(&self) -> MotionOptions {
            MotionOptions::TEXT
        }
        fn window_rows(&self) -> WindowRows {
            self.0
        }
        fn set_window_rows(&mut self, rows: WindowRows, _moved: Moved) {
            self.0 = rows;
        }
        fn recenter_cycle(&mut self) -> &mut RecenterCycle {
            &mut self.1
        }
    }

    #[test]
    fn cell_edge_reveal_requires_progress_from_the_viewport_owner() {
        struct Clamped(Window);
        impl PointMotion for Clamped {
            fn motion_options(&self) -> MotionOptions {
                self.0.motion_options()
            }
            fn window_rows(&self) -> WindowRows {
                self.0.window_rows()
            }
            fn set_window_rows(&mut self, _: WindowRows, _: Moved) {}
            fn recenter_cycle(&mut self) -> &mut RecenterCycle {
                self.0.recenter_cycle()
            }
        }
        for (forward, initial) in [(true, rows(8, 0, 100, 10)), (false, rows(11, 10, 100, 10))] {
            let mut clamped = Clamped(Window(initial, RecenterCycle::default()));
            let mut moving = Window(initial, RecenterCycle::default());
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                assert!(!reveal_cell_edge(&mut clamped, forward, 1));
                assert!(reveal_cell_edge(&mut moving, forward, 1));
            });
            assert_eq!(allocations, 0);
            assert_eq!(clamped.window_rows().top, initial.top);
            assert_eq!(clamped.window_rows().point, initial.point);
            assert_eq!(moving.window_rows().point, initial.point);
        }
    }

    #[test]
    fn start_context_reveal_preserves_point_and_respects_window_height() {
        for height in [0, 1, 2, 20] {
            let mut window = Window(rows(1, 1, 100, height), RecenterCycle::default());
            window.keep_point_visible_with_start_context(Some(1));
            assert_eq!(window.0.point, 1);
            assert_eq!(window.0.top, if height >= 2 { 0 } else { 1 });
        }
        let mut window = Window(rows(2, 2, 100, 20), RecenterCycle::default());
        window.keep_point_visible_with_start_context(Some(1));
        assert_eq!(window.0.top, 2);
        window.0.start = 5;
        window.0.point = 6;
        window.0.top = 6;
        window.keep_point_visible_with_start_context(Some(6));
        assert_eq!(window.0.top, 5);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                window.0.top = 6;
                window.keep_point_visible_with_start_context(Some(6));
                assert_eq!(window.0.top, 5);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn the_first_space_from_the_top_scrolls_a_whole_page() {
        let mut window = Window(rows(0, 0, 100, 20), RecenterCycle::default());
        window.apply_move(Move::Page);
        assert_eq!((window.0.point, window.0.top), (20, 20));
        window.apply_move(Move::Page);
        assert_eq!((window.0.point, window.0.top), (40, 40));
    }

    #[test]
    fn list_point_motion_ends_flush_and_only_reveals() {
        let mut window = rows(0, 0, 100, 20);
        window.step(1000, EndRule::Flush);
        assert_eq!((window.point, window.top), (99, 80));
        // A top a resize left past the end stays while point is on screen.
        let mut window = rows(95, 90, 100, 20);
        window.step(-1, EndRule::Flush);
        assert_eq!((window.point, window.top), (94, 90));
    }

    #[test]
    fn a_preview_top_above_its_first_row_is_kept_until_the_wheel() {
        let mut window = rows(3, -5, 50, 20);
        window.step(1, EndRule::Flush);
        assert_eq!((window.point, window.top), (4, -5));
        window.scroll(1, MotionOptions::PREVIEW);
        assert_eq!((window.point, window.top), (4, 0));
    }

    #[test]
    fn the_wheel_moves_the_top_and_drags_point_only_at_the_edges() {
        let mut window = rows(5, 0, 100, 20);
        window.scroll(3, MotionOptions::TEXT);
        assert_eq!((window.point, window.top), (5, 3));
        window.scroll(10, MotionOptions::TEXT);
        assert_eq!((window.point, window.top), (13, 13));
        window.scroll(1000, MotionOptions::TEXT);
        assert_eq!((window.point, window.top), (85, 85));
        window.scroll(1000, MotionOptions::LIST);
        assert_eq!((window.point, window.top), (85, 80));
    }

    #[test]
    fn the_wheel_over_a_list_that_fits_moves_the_selection() {
        let mut list = rows(2, 0, 10, 20);
        list.scroll(1, MotionOptions::LIST);
        assert_eq!((list.point, list.top), (3, 0));
        let mut text = rows(2, 0, 10, 20);
        text.scroll(1, MotionOptions::TEXT);
        assert_eq!((text.point, text.top), (2, 0));
    }

    #[test]
    fn motion_stays_inside_a_narrowing() {
        let mut window = WindowRows {
            point: 45,
            top: 40,
            start: 40,
            end: 60,
            height: 10,
        };
        window.step(-100, EndRule::Padded);
        assert_eq!((window.point, window.top), (40, 40));
        window.go_end(EndRule::Padded);
        assert_eq!((window.point, window.top), (59, 55));
        window.scroll(-100, MotionOptions::TEXT);
        assert_eq!((window.point, window.top), (49, 40));
        window.go_end(EndRule::Flush);
        assert_eq!((window.point, window.top), (59, 50));
        window.go_start();
        assert_eq!((window.point, window.top), (40, 40));
    }

    #[test]
    fn recenter_cycles_middle_top_bottom_within_the_end_rule() {
        let mut cycle = RecenterCycle::default();
        let mut window = rows(50, 45, 100, 20);
        let row = cycle.next_row(20);
        window.put_point_on(row, EndRule::Padded);
        assert_eq!(window.top, 40);
        let row = cycle.next_row(20);
        window.put_point_on(row, EndRule::Padded);
        assert_eq!(window.top, 50);
        let row = cycle.next_row(20);
        window.put_point_on(row, EndRule::Padded);
        assert_eq!(window.top, 31);
        cycle.reset();
        assert_eq!(cycle.next_row(20), 10);
        let mut end = rows(98, 80, 100, 20);
        end.put_point_on(10, EndRule::Padded);
        assert_eq!(end.top, 85);
        end.put_point_on(10, EndRule::Flush);
        assert_eq!(end.top, 80);
    }

    #[test]
    fn centring_past_the_end_is_an_option() {
        let mut window = rows(98, 0, 100, 20);
        window.center(EndRule::Padded, false);
        assert_eq!(window.top, 85);
        window.center(EndRule::Padded, true);
        assert_eq!(window.top, 88);
    }

    #[test]
    fn a_jump_centres_an_entry_whose_subtree_fits() {
        // Heading on row 50, subtree to row 54, in a 20-row window.
        let mut window = rows(50, 0, 200, 20);
        window.place_jump(54, EndRule::Padded);
        assert_eq!(window.point as isize - window.top, 10);
        // A subtree 15 rows tall fits only with the heading raised.
        window.place_jump(65, EndRule::Padded);
        assert_eq!(window.point as isize - window.top, 5);
        // Exactly the window's height: the heading on the top row.
        window.place_jump(70, EndRule::Padded);
        assert_eq!(window.top, 50);
    }

    #[test]
    fn a_jump_puts_a_subtree_taller_than_the_window_one_fifth_down() {
        let mut window = rows(50, 0, 200, 20);
        window.place_jump(71, EndRule::Padded);
        assert_eq!(window.point as isize - window.top, 4);
        let mut list = rows(50, 0, 200, 20);
        list.place_jump(150, EndRule::Flush);
        assert_eq!(list.point as isize - list.top, 4);
    }

    #[test]
    fn a_jump_near_the_end_keeps_the_end_rule() {
        // Centring row 98 would need a top of 88; a text window stops at
        // its padded end, a list at its last row.
        let mut window = rows(98, 0, 100, 20);
        window.place_jump(100, EndRule::Padded);
        assert_eq!(window.top, 85);
        window.place_jump(100, EndRule::Flush);
        assert_eq!(window.top, 80);
        // Near the start the top stays at the first row.
        let mut start = rows(3, 10, 100, 20);
        start.place_jump(4, EndRule::Padded);
        assert_eq!(start.top, 0);
    }

    #[test]
    fn a_jump_in_a_tiny_window_keeps_point_on_screen() {
        for height in 0..5 {
            for entry_end in [11, 12, 50] {
                let mut window = rows(10, 0, 100, height);
                window.place_jump(entry_end, EndRule::Padded);
                let row = window.point as isize - window.top;
                assert!(
                    (0..height.max(1) as isize).contains(&row),
                    "height {height}, entry end {entry_end}: row {row}"
                );
            }
        }
        // Too tall for a 4-row window: one fifth down is the top row.
        let mut window = rows(10, 0, 100, 4);
        window.place_jump(50, EndRule::Padded);
        assert_eq!(window.top, 10);
        // A one-row entry in 4 rows is centred.
        window.place_jump(11, EndRule::Padded);
        assert_eq!(window.top, 8);
    }

    #[test]
    fn scroll_keys_are_one_binding_for_every_window() {
        assert_eq!(scroll_key_move(KeyCode::Down), Some(Move::Lines(1)));
        assert_eq!(scroll_key_move(KeyCode::PageUp), Some(Move::HalfPages(-1)));
        assert_eq!(scroll_key_move(KeyCode::Char(' ')), Some(Move::Page));
        assert_eq!(scroll_key_move(KeyCode::Char('j')), None);
    }

    struct Levels(Vec<usize>);
    impl OutlineLevels for Levels {
        fn entry_count(&self) -> usize {
            self.0.len()
        }
        fn entry_level(&self, entry: usize) -> usize {
            self.0[entry]
        }
    }

    #[test]
    fn siblings_and_parents_follow_the_levels_inside_the_range() {
        //                   0  1  2  3  4  5  6
        let levels = Levels(vec![1, 2, 3, 2, 1, 2, 2]);
        let all = 0..levels.entry_count();
        assert_eq!(levels.sibling(1, true, all.clone()), Some(3));
        assert_eq!(levels.sibling(3, true, all.clone()), None);
        assert_eq!(levels.sibling(3, false, all.clone()), Some(1));
        assert_eq!(levels.sibling(0, true, all.clone()), Some(4));
        assert_eq!(levels.sibling(0, true, 0..4), None);
        assert_eq!(levels.sibling(5, false, 5..7), None);
        assert_eq!(levels.parent(2, all.clone()), Some(1));
        assert_eq!(levels.parent(6, all.clone()), Some(4));
        assert_eq!(levels.parent(6, 5..7), None);
        assert_eq!(levels.parent(0, all), None);
        assert_eq!(levels.subtree_end(0), 4);
        assert_eq!(levels.subtree_end(1), 3);
        assert_eq!(levels.subtree_end(2), 3);
        assert_eq!(levels.subtree_end(4), 7);
        assert_eq!(levels.subtree_end(6), 7);
    }

    #[test]
    fn the_next_entry_is_strictly_after_point_and_the_previous_strictly_before() {
        let entries = [2, 10, 30];
        let row = |index: usize| entries[index];
        assert_eq!(entry_after(3, row, 0, true), Some(0));
        assert_eq!(entry_after(3, row, 2, true), Some(1));
        assert_eq!(entry_after(3, row, 30, true), None);
        assert_eq!(entry_after(3, row, 10, false), Some(0));
        assert_eq!(entry_after(3, row, 11, false), Some(1));
        assert_eq!(entry_after(3, row, 2, false), None);
    }
}
