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

use super::buffer_store::BufferId;
use super::cell_map::Witness;
use super::window::FrameLayout;
use crossterm::event::KeyCode;
use pere_core::mode::{BlankLines, ParagraphLines};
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
    pub(super) fn rows(&self) -> usize {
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
    /// The position proof for this window at the supplied presented layout.
    fn position_witness(&self, _buffer: BufferId, _layout: FrameLayout) -> Option<Witness> {
        None
    }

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
    fn cell_point_valid(&self, _point: &VisualPoint) -> bool {
        false
    }
    fn put_cell_point(&mut self, _point: VisualPoint) {}
    /// Validate and install one proved stop through the concrete window adapter.
    /// The provided method keeps its three owner calls direct even when the
    /// caller borrows the window through a selected-view trait object.
    fn install_stop(&mut self, point: VisualPoint, cell_moved: bool) {
        if !self.cell_point_valid(&point) {
            return;
        }
        // Movement can change a cell within a tab or wide glyph without changing
        // the source byte. It still cancels temporary visibility restoration.
        if let Some(state) = self.visibility_state() {
            state.explicit_motion();
            if cell_moved {
                state.record_cell_motion();
            }
        }
        self.put_cell_point(point);
    }

    #[cfg(test)]
    fn character_point(&self) -> Option<(&str, usize)>;
    /// The buffer's text, borrowed, which point's bytes index; absent while
    /// the window shows no buffer text (a tree, a preview or a picker).
    fn buffer_text(&self) -> Option<&str> {
        None
    }
    /// First body position when point is in displayed front matter stored after it.
    fn paragraph_body_byte(&self, _forward: bool) -> Option<Option<usize>> {
        None
    }
    /// Which of the buffer's lines separate paragraphs: its major mode's
    /// answer, blank lines by default.
    fn paragraph_lines(&self) -> &'static dyn ParagraphLines {
        &BlankLines
    }
    fn put_character_point(&mut self, byte: usize);
    #[cfg(test)]
    fn move_line_boundary(&mut self, end: bool) {
        let Some((text, byte)) = self.character_point() else {
            return;
        };
        let next = if end {
            byte + text[byte..].find('\n').unwrap_or(text.len() - byte)
        } else {
            text[..byte].rfind('\n').map_or_default(|at| at + 1)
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
pub(super) fn reveal_cell_edge(
    view: &mut (impl PointMotion + ?Sized),
    forward: bool,
    count: usize,
) -> bool {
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

/// Where `forward-paragraph` and `backward-paragraph` may put point, best
/// first: the separator line that ends or starts the paragraph, then (when
/// the view shows no stop there) the paragraph's own first or last line.
/// Only the lines walked are read: the walk runs from point's line to the
/// destination.
pub(super) fn paragraph_landings(
    text: &str,
    point: usize,
    forward: bool,
    rule: &dyn ParagraphLines,
) -> [Option<usize>; 2] {
    let line_end = |start: usize| text[start..].find('\n').map_or(text.len(), |at| start + at);
    let separates = |start: usize| rule.separates(&text[start..line_end(start)]);
    let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |at| at + 1);
    let start = line_start(point.min(text.len()));
    if forward {
        let mut at = start;
        while at < text.len() && separates(at) {
            at = line_end(at) + 1;
        }
        let (first, mut last) = (at.min(text.len()), None);
        while at < text.len() && !separates(at) {
            last = Some(at);
            at = line_end(at) + 1;
        }
        let at = at.min(text.len());
        let fallback = if at == text.len() { last } else { Some(first) };
        [Some(at), fallback]
    } else {
        let previous = |at: usize| line_start(at - 1);
        let mut at = start;
        if point == start {
            if start == 0 {
                return [None, None];
            }
            at = previous(start);
        }
        while separates(at) {
            if at == 0 {
                return [Some(0), None];
            }
            at = previous(at);
        }
        let mut first = at;
        loop {
            if at == 0 {
                return [Some(0), None];
            }
            at = previous(at);
            if separates(at) {
                return [Some(at), Some(first)];
            }
            first = at;
        }
    }
}

/// `forward-paragraph` and `backward-paragraph`: the one motion every
/// window runs, over the buffer's text and its mode's separator rule.
pub(super) fn move_paragraph_in(view: &mut (impl CursorWindow + PointMotion), forward: bool) {
    let Some(hit) = view.character_hit() else {
        return;
    };
    let body_byte = view.paragraph_body_byte(forward);
    if body_byte == Some(None) && !forward {
        return;
    }
    let landings = if let Some(Some(byte)) = body_byte {
        [Some(byte), None]
    } else {
        let Some(text) = view.buffer_text() else {
            return;
        };
        let start = if body_byte.is_some() { 0 } else { hit.byte };
        paragraph_landings(text, start, forward, view.paragraph_lines())
    };
    view.point_motion_started();
    for byte in landings.into_iter().flatten() {
        if body_byte.is_none() && ((forward && byte <= hit.byte) || (!forward && byte >= hit.byte))
        {
            continue;
        }
        view.put_character_point(byte);
        if let Some(state) = view.visibility_state() {
            state.explicit_motion();
        }
        view.keep_point_visible();
        if view.character_hit().is_some_and(|now| now.byte == byte) {
            return;
        }
    }
}

/// The selected window's paragraph motion.
pub(super) fn move_paragraph(runtime: &mut super::frame_state::SessionRuntime, forward: bool) {
    if runtime.navigation.staging() {
        return;
    }
    if let Some(view) = runtime.navigation.source_view.as_mut() {
        move_paragraph_in(view, forward);
    } else {
        move_paragraph_in(&mut runtime.navigation.app, forward);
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

    /// Whether point may rest on `row`: false for decoration without stops
    /// (a table border, a block frame). The document view answers from its
    /// row boundary positions; a list or source window has a position on
    /// every row.
    fn row_has_position(&self, _row: usize) -> bool {
        true
    }

    /// Moves `rows.point`, which a row motion put on `from + delta`, off a
    /// row without a position so point is never left unset. Going in the
    /// direction of travel it takes the next row with a position unless that
    /// row is more than a page from `from`; then it takes the nearest row
    /// with a position before the run of rows without one (the last real
    /// row before the run going down, the first after it going up). Window
    /// plan `decision-row-motion-positions`. When that row is where the motion
    /// began, it crosses the run to the first row with a position beyond it,
    /// so repeated presses never stick.
    fn land_on_position(&self, rows: &mut WindowRows, from: usize) {
        if self.row_has_position(rows.point) {
            return;
        }
        let forward = rows.point >= from;
        let last = rows.last();
        let next = |row: usize, forward: bool| {
            if forward {
                (row < last).then_some(row + 1)
            } else {
                row.checked_sub(1).filter(|&row| row >= rows.start)
            }
        };
        // The page-distance rule needs only a page of rows from `from`.
        let page = rows.rows();
        let mut ahead = rows.point;
        while let Some(row) = next(ahead, forward) {
            if row.abs_diff(from) > page {
                break;
            }
            ahead = row;
            if self.row_has_position(row) {
                rows.point = row;
                return;
            }
        }
        // The next real row is further than a page: take the last real row
        // before the run, but only when that is progress. The scan stops at
        // `from`, so it never moves point against the direction of travel.
        let mut behind = rows.point;
        while behind != from {
            let Some(row) = next(behind, !forward) else {
                break;
            };
            behind = row;
            if behind != from && self.row_has_position(row) {
                rows.point = row;
                return;
            }
        }
        // No progress is possible before the run (`decision-buffer-text`:
        // motion never gets stuck): cross to the first row with a position
        // beyond it, the one scan that may run to the end of the run.
        let mut beyond = rows.point;
        while let Some(row) = next(beyond, forward) {
            beyond = row;
            if self.row_has_position(row) {
                rows.point = row;
                return;
            }
        }
        rows.point = from;
    }

    /// Explicit command entry points notify the existing cursor visibility owner.
    /// Projection clamps and reveal/recenter helpers do not call this hook.
    fn point_motion_started(&mut self) {}

    /// Prepare a page destination using the window's current projection.
    fn prepare_page(&mut self, _delta: isize) {}

    /// Moves point `delta` rows, scrolling only as far as point needs.
    fn move_point(&mut self, delta: isize) {
        let end = self.motion_options().end;
        let mut rows = self.window_rows();
        let from = rows.point;
        rows.step(delta, end);
        self.land_on_position(&mut rows, from);
        rows.reveal(end);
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
        let from = rows.point;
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
        let mut landed = self.window_rows();
        if landed.point != from && self.land_wheel_point(&mut landed, delta) {
            self.set_window_rows(landed, Moved::Wheel);
        }
    }

    /// After a wheel scroll moved point onto a row without a position, puts
    /// it on one through [`Self::land_on_position`]: first inside the rows
    /// the window shows, going the way the wheel went and then back, and
    /// otherwise on the nearest positioned row outside them. The window
    /// does not move. Returns whether point changed.
    fn land_wheel_point(&self, rows: &mut WindowRows, delta: isize) -> bool {
        if self.row_has_position(rows.point) {
            return false;
        }
        let edge = rows.point;
        let top = rows.top.max(0) as usize;
        let last = (top + rows.rows() - 1).min(rows.last());
        let mut visible = *rows;
        visible.start = top.min(last);
        visible.end = last + 1;
        for forward in [delta > 0, delta <= 0] {
            visible.point = edge;
            // `land_on_position` goes the way point lies from `from`.
            let from = if forward { edge } else { edge + 1 };
            self.land_on_position(&mut visible, from);
            if (visible.start..visible.end).contains(&visible.point)
                && self.row_has_position(visible.point)
            {
                rows.point = visible.point;
                return true;
            }
        }
        let before = rows.point;
        self.land_on_position(rows, if delta > 0 { edge } else { edge + 1 });
        rows.point != before
    }

    /// Moves the window and point a page of `delta` rows together.
    fn page(&mut self, delta: isize) {
        let end = self.motion_options().end;
        let mut rows = self.window_rows();
        let from = rows.point;
        rows.page(delta, end);
        self.land_on_position(&mut rows, from);
        rows.reveal(end);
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
            Move::HalfPages(pages) => {
                let delta = pages * half_page(page) as isize;
                self.prepare_page(delta);
                self.move_point(delta);
            }
            Move::Page => {
                self.prepare_page(page as isize);
                self.page(page as isize);
            }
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
            if matches!(burst, super::ScrollBurst::Page(_)) {
                self.prepare_page(amount);
            }
            self.move_point(amount);
        }
    }
}

pub(super) use crate::source_outline::OutlineLevels;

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
mod tests;
