//! Shared query editing, layout and painting rules for searches and pickers.

mod editing;
pub(crate) use editing::{change_next_word_case, complete_search_word, WordCase};
pub(super) use editing::{
    char_to_byte, next_word_end, previous_char_boundary, previous_word_start,
};

use super::{
    canvas::{Patch, RowCanvas},
    faces,
    window::{CandidateCapacity, QueryPromptRequest, ResponsivePolicy},
    Orderless,
};
#[cfg(test)]
use super::{
    window::{FrameLayout, PanelRequest},
    ScreenSize,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use unicode_width::UnicodeWidthChar;

pub(super) const PROMPT_STYLE: faces::FaceId = faces::SEARCH_PROMPT;

#[derive(Clone, Copy, Debug)]
pub(super) struct PanelRows {
    pub(super) modeline: usize,
    pub(super) prompt: usize,
    pub(super) results: usize,
}

impl PanelRows {
    /// The minibuffer panel of a frame `height` rows tall whose picker
    /// lists `rows` results: the window's modeline, the prompt and the first
    /// result row. It belongs to the frame, like the echo area, so it stays
    /// put whatever the window above it shows: the header row, a window of
    /// at least one row, the modeline, the prompt, the results, then the
    /// echo row.
    #[cfg(test)]
    pub(super) fn for_frame(height: usize, rows: usize) -> Self {
        FrameLayout::single(
            ScreenSize { width: 0, height },
            PanelRequest { active: true, rows },
            1,
        )
        .panel
        .rows()
    }

    pub(super) fn after_viewport(body_start: usize, viewport: usize, _height: usize) -> Self {
        let modeline = body_start + viewport;
        Self {
            modeline,
            prompt: modeline + 1,
            results: modeline + 2,
        }
    }
}

#[cfg(test)]
pub(super) fn line_result_rows(height: usize) -> usize {
    ResponsivePolicy::candidate_rows(height, CandidateCapacity::LineMatches)
}

pub(super) fn fixed_panel_rows(height: usize, maximum: usize) -> usize {
    ResponsivePolicy::candidate_rows(height, CandidateCapacity::Maximum(maximum))
}

pub(super) fn selection_counter(selected: usize, count: usize, capacity: usize) -> String {
    let current = if count == 0 { 0 } else { selected + 1 };
    let counter = format!("{current}/{count}");
    let width = format!("{capacity}/{capacity}").len();
    format!("{counter:<width$}")
}

/// The rows of a list of lines that matched a query: typing on narrows
/// them, so a longer query scans only these rows ([`narrows_query`]).
#[derive(Default)]
pub(super) struct MatchedRows {
    query: String,
    rows: Vec<usize>,
}

impl MatchedRows {
    pub(super) fn new(query: &str, rows: Vec<usize>) -> Self {
        Self {
            query: query.to_owned(),
            rows,
        }
    }

    /// The rows the matches of `query` are among, when this scan's query
    /// narrows to it.
    pub(super) fn candidates_for(&self, query: &str) -> Option<&[usize]> {
        narrows_query(&self.query, query).then_some(self.rows.as_slice())
    }
}

/// Whether every line matching `query` also matches `previous`: `query`
/// only adds letters, digits and blanks to it, which every style of the
/// matcher (literal, regexp, word prefixes) takes as a stricter term or an
/// added one. Affix characters and regexp syntax can widen a match.
pub(super) fn narrows_query(previous: &str, query: &str) -> bool {
    !previous.is_empty()
        && query.starts_with(previous)
        && query.chars().all(|c| c.is_alphanumeric() || c == ' ')
}

pub(super) fn initial_selection(matches: &[usize], origin: usize, reverse: bool) -> usize {
    if reverse {
        matches
            .iter()
            .rposition(|candidate| *candidate <= origin)
            .unwrap_or(matches.len().saturating_sub(1))
    } else {
        matches
            .iter()
            .position(|candidate| *candidate >= origin)
            .unwrap_or(0)
    }
}

/// Keep both result groups sorted; put wrapped results last in either direction.
pub(super) fn rotate_line_matches(
    matches: &mut [usize],
    origin: usize,
    selected: usize,
    reverse: bool,
) -> (usize, usize) {
    if matches.is_empty() {
        return (0, 0);
    }
    if reverse {
        return (selected, matches.partition_point(|line| *line <= origin));
    }
    let split = matches.partition_point(|line| *line < origin);
    let wrap_start = matches.len() - split;
    matches.rotate_left(split);
    ((selected + wrap_start) % matches.len(), wrap_start)
}

pub(super) fn switch_line_match_direction(
    matches: &mut [usize],
    origin: usize,
    selected: usize,
    wrap_start: usize,
    was_reverse: bool,
) -> (usize, usize) {
    if matches.is_empty() {
        return (0, 0);
    }
    let selected_line = matches[selected];
    if !was_reverse {
        matches.rotate_left(wrap_start);
    }
    let selected = matches.binary_search(&selected_line).unwrap();
    rotate_line_matches(matches, origin, selected, !was_reverse)
}

pub(super) fn rebase_line_matches(
    matches: &mut [usize],
    selected: usize,
    wrap_start: usize,
    reverse: bool,
) -> (usize, usize) {
    if matches.is_empty() || selected < wrap_start {
        return (selected, wrap_start);
    }
    let selected_line = matches[selected];
    if !reverse {
        matches.rotate_left(wrap_start);
    }
    let selected = matches.binary_search(&selected_line).unwrap();
    rotate_line_matches(matches, selected_line, selected, reverse)
}

pub(super) fn contains_rotated_match(matches: &[usize], wrap_start: usize, line: usize) -> bool {
    let split = wrap_start.min(matches.len());
    matches[..split].binary_search(&line).is_ok() || matches[split..].binary_search(&line).is_ok()
}

pub(super) fn line_indicator(line: usize, total_lines: usize, wrapped: bool) -> String {
    let width = total_lines.max(1).ilog10() as usize + 1;
    if line == 0 {
        return format!("{} ", " ".repeat(width));
    }
    let color = if wrapped {
        faces::SEARCH_WRAPPED_LINE.ansi
    } else {
        faces::SEARCH_LINE.ansi
    };
    format!("{color}{line:>width$}\x1b[0m ")
}

pub(super) fn first_visible_match(count: usize, selected: usize, rows: usize) -> usize {
    selected
        .saturating_sub(rows / 2)
        .min(count.saturating_sub(rows))
}

pub(super) fn wheel_direction(kind: MouseEventKind) -> Option<isize> {
    match kind {
        MouseEventKind::ScrollUp => Some(-1),
        MouseEventKind::ScrollDown => Some(1),
        _ => None,
    }
}

/// Up and Down, plain or with Alt to wrap, and exactly `C-p` and `C-n`.
/// Shift or Ctrl with an arrow is another key, as in the document view.
pub(super) fn selection_key_direction(key: KeyEvent) -> Option<isize> {
    let arrow = key
        .modifiers
        .difference(KeyModifiers::ALT | KeyModifiers::META)
        .is_empty();
    match key.code {
        KeyCode::Up if arrow => Some(-1),
        KeyCode::Down if arrow => Some(1),
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => Some(-1),
        KeyCode::Char('n') if key.modifiers == KeyModifiers::CONTROL => Some(1),
        _ => None,
    }
}

pub(super) fn selection_key_wrap(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Up | KeyCode::Down)
        && key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::META)
}

pub(super) fn stepped_index(
    selected: usize,
    count: usize,
    amount: isize,
    wrap: bool,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(if wrap {
        (selected as isize + amount).rem_euclid(count as isize) as usize
    } else {
        selected.saturating_add_signed(amount).min(count - 1)
    })
}

pub(super) fn mouse_selection(
    kind: MouseEventKind,
    row: usize,
    results_row: usize,
    rows: usize,
    count: usize,
    selected: usize,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let results = results_row..results_row + rows;
    match kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if results.contains(&row) => Some(
            selected
                .saturating_add_signed(wheel_direction(kind)?)
                .min(count - 1),
        ),
        MouseEventKind::Down(MouseButton::Left) if results.contains(&row) => {
            let first = first_visible_match(count, selected, rows);
            (first + row - results_row < count).then_some(first + row - results_row)
        }
        _ => None,
    }
}

/// `PageDown` and `PageUp`, unmodified, as in the document view.
pub(super) fn page_key_direction(key: KeyEvent) -> Option<isize> {
    if !key.modifiers.is_empty() {
        return None;
    }
    match key.code {
        KeyCode::PageDown => Some(1),
        KeyCode::PageUp => Some(-1),
        _ => None,
    }
}

/// Picker selection: the movement primitive of every list of matches,
/// whose display keeps the selection centred (`first_visible_match`). A
/// picker answers its match count and selection; stepping, wrapping,
/// paging and the wheel and click are written here once.
pub(super) trait SearchSelection {
    fn match_count(&self) -> usize;
    fn selected_index(&self) -> usize;
    fn select_index(&mut self, index: usize);
    /// A key asks to move the selection, before it moves (or cannot).
    fn selection_key(&mut self) {}

    /// Select the first or last result. A no-op leaves picker state alone;
    /// in particular, it does not call `selection_key` and restart preview work.
    fn select_endpoint(&mut self, last: bool) -> bool {
        let count = self.match_count();
        if count == 0 {
            return false;
        }
        let index = if last { count - 1 } else { 0 };
        if self.selected_index() == index {
            return false;
        }
        self.selection_key();
        self.select_index(index);
        true
    }

    /// Moves the selection `amount` matches, wrapping at the ends when
    /// `wrap`; returns whether it moved.
    fn step(&mut self, amount: isize, wrap: bool) -> bool {
        self.selection_key();
        let Some(next) = stepped_index(self.selected_index(), self.match_count(), amount, wrap)
        else {
            return false;
        };
        if next == self.selected_index() {
            return false;
        }
        self.select_index(next);
        true
    }

    /// The page keys: `direction` half pages of a list showing `rows`,
    /// clamped at its ends; the step of every picker, as in a window.
    fn page(&mut self, direction: isize, rows: usize) -> bool {
        self.step(direction * super::half_page(rows) as isize, false)
    }

    fn mouse(&mut self, kind: MouseEventKind, row: usize, results_row: usize, rows: usize) -> bool {
        let Some(index) = mouse_selection(
            kind,
            row,
            results_row,
            rows,
            self.match_count(),
            self.selected_index(),
        ) else {
            return false;
        };
        self.select_index(index);
        true
    }
}

pub(super) fn selection_key_endpoint(key: KeyEvent) -> Option<bool> {
    if !key.modifiers.is_empty() {
        return None;
    }
    match key.code {
        KeyCode::Home => Some(false),
        KeyCode::End => Some(true),
        _ => None,
    }
}

/// Draw a minibuffer or echo row: `text` on the terminal's default
/// background. The row is the frame's: it is cleared first, so nothing a
/// window drew there shows through.
pub(super) fn draw_prompt(canvas: &mut impl RowCanvas, row: usize, text: &str, width: usize) {
    canvas.clear_row(row);
    // Mapped for the echo area's landing pulse. No fill: the echo area and
    // minibuffer sit on the terminal's default background.
    canvas.text_mapped(row, 0, text, width);
}

/// Paint a query prompt with a borrowed query viewport. The cursor remains
/// inside the query allocation even when the label or query exceeds the row.
pub(super) fn draw_query_prompt(
    canvas: &mut impl RowCanvas,
    row: usize,
    label: &str,
    query: &str,
    cursor_byte: usize,
    width: usize,
) {
    canvas.clear_row(row);
    let allocation = ResponsivePolicy::query_prompt(QueryPromptRequest {
        allocated_columns: width,
        label_columns: super::visible_width(label),
    });
    canvas.text_mapped(row, 0, label, allocation.label_columns);
    let query_x = allocation.label_columns;
    let query_width = allocation.query_columns;
    if query_width == 0 {
        return;
    }

    let cursor = floor_char_boundary(query, cursor_byte.min(query.len()));
    let cursor_char = query[cursor..].chars().next();
    let cursor_at_end = cursor_char.is_none();
    let cursor_cells = if cursor_at_end {
        1
    } else {
        cursor_char
            .map(|ch| UnicodeWidthChar::width(ch).unwrap_or(0).max(1))
            .unwrap_or(1)
    };
    let probe_width = query_width.saturating_sub(usize::from(cursor_at_end));
    let mut rendered_end = canvas.text_mapped(row, query_x, query, probe_width);
    let last_char_start = query.char_indices().next_back().map(|(byte, _)| byte);
    let query_fits =
        last_char_start.is_none_or(|start| canvas.byte_columns(start, query.len()).is_some());
    let (start, end) = if query_fits {
        (0, query.len())
    } else {
        canvas.clear_row(row);
        canvas.text_mapped(row, 0, label, allocation.label_columns);
        let (start, end) = query_viewport(query, cursor, query_width, cursor_cells, cursor_at_end);
        rendered_end = canvas.text_mapped(row, query_x, &query[start..end], query_width);
        (start, end)
    };

    if cursor_at_end {
        if rendered_end < query_x + query_width {
            canvas.text_face(row, rendered_end, " ", 1, &faces::MINIBUFFER_CURSOR);
        } else {
            canvas.patch(
                row,
                rendered_end.saturating_sub(1),
                rendered_end,
                Patch::face(&faces::MINIBUFFER_CURSOR),
            );
        }
    } else {
        let cursor_end = cursor + cursor_char.map_or(0, char::len_utf8);
        let cursor_columns = (cursor >= start && cursor_end <= end)
            .then(|| {
                query_cursor_columns(
                    canvas,
                    &query[start..end],
                    cursor - start,
                    cursor_end - start,
                )
            })
            .flatten();
        if let Some((from, to)) = cursor_columns {
            canvas.patch(row, from, to, Patch::face(&faces::MINIBUFFER_CURSOR));
        } else {
            canvas.text_face(row, query_x, " ", 1, &faces::MINIBUFFER_CURSOR);
        }
    }
}

fn query_cursor_columns(
    canvas: &impl RowCanvas,
    visible: &str,
    cursor_start: usize,
    cursor_end: usize,
) -> Option<(usize, usize)> {
    let (from, to) = canvas.byte_columns(cursor_start, cursor_end)?;
    if from < to {
        return Some((from, to));
    }
    for (byte, ch) in visible[..cursor_start].char_indices().rev() {
        if let Some((from, to)) = canvas.byte_columns(byte, byte + ch.len_utf8()) {
            if from < to {
                return Some((from, to));
            }
        }
    }
    None
}

fn floor_char_boundary(text: &str, byte: usize) -> usize {
    (0..=byte)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0)
}

fn query_viewport(
    query: &str,
    cursor: usize,
    width: usize,
    cursor_cells: usize,
    cursor_at_end: bool,
) -> (usize, usize) {
    let available = width.saturating_sub(cursor_cells.min(width));
    let before_budget = if cursor_at_end {
        available
    } else {
        available.div_ceil(2)
    };
    let after_budget = available.saturating_sub(before_budget);
    let mut start = cursor;
    let mut used_before = 0;
    for (byte, ch) in query[..cursor].char_indices().rev() {
        if used_before >= before_budget {
            break;
        }
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cells == 0 {
            continue;
        }
        if used_before + cells > before_budget {
            break;
        }
        used_before += cells;
        start = byte;
    }
    let mut end = cursor + query[cursor..].chars().next().map_or(0, char::len_utf8);
    let mut used_after = cursor_cells.min(width);
    let after_start = end;
    for (offset, ch) in query[after_start..].char_indices() {
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cells > 0 && used_after + cells > cursor_cells.min(width) + after_budget {
            break;
        }
        end = after_start + offset + ch.len_utf8();
        used_after += cells;
    }
    (start, end)
}

/// The search match face, for the selected result or line or another.
pub(super) fn match_patch(selected: bool) -> Patch {
    Patch::face(if selected {
        &faces::SEARCH_CURRENT_MATCH
    } else {
        &faces::SEARCH_MATCH
    })
}

/// The columns a picker result row keeps for its selection marker; its
/// content starts after them.
pub(super) const RESULT_INDENT: usize = 2;

/// Start a picker result row with its selection marker; returns the column
/// its content starts at. The row is the frame's panel row: it is cleared
/// first (text, colours and attributes), so nothing a window drew there
/// shows through, whether or not the result face has a background.
pub(super) fn begin_result(canvas: &mut impl RowCanvas, row: usize, selected: bool) -> usize {
    canvas.clear_row(row);
    if selected {
        canvas.text_face(row, 0, "»", 1, &faces::SEARCH_MARKER);
    }
    RESULT_INDENT
}

/// Finish a picker result row `width` columns wide: its background, or
/// the terminal's own when the face sets none.
pub(super) fn end_result(canvas: &mut impl RowCanvas, row: usize, width: usize, selected: bool) {
    let face = if selected {
        &faces::SEARCH_SELECTED_RESULT
    } else {
        &faces::SEARCH_RESULT
    };
    if let Some(bg) = face.bg {
        canvas.fill_background(row, 0, width, bg);
    }
}

/// A picker result row `width` columns wide showing styled `text`, with
/// the character ranges `matches` of its plain text highlighted.
pub(super) fn draw_result(
    canvas: &mut impl RowCanvas,
    row: usize,
    text: &str,
    width: usize,
    selected: bool,
    matches: &[(usize, usize)],
) {
    let column = begin_result(canvas, row, selected);
    canvas.text_mapped_elided(row, column, text, width.saturating_sub(column));
    canvas.patch_chars(row, matches, match_patch(selected));
    end_result(canvas, row, width, selected);
}

/// What a picker says when its query matches nothing.
pub(super) const NO_MATCH: &str = "No match";

/// Blank result rows `from..rows` of a picker whose results start at row
/// `start`; the first says "No match" when `none_matched`.
pub(super) fn draw_blank_results(
    canvas: &mut impl RowCanvas,
    start: usize,
    from: usize,
    rows: usize,
    width: usize,
    none_matched: bool,
) {
    for row in from..rows {
        let text = if none_matched && row == 0 {
            NO_MATCH
        } else {
            ""
        };
        draw_result(canvas, start + row, text, width, false, &[]);
    }
}

/// A line search result row: the line indicator, then styled `text` with
/// the matches of `matcher` highlighted. Tabs in `text` expand from the start
/// of the row's content, as the whole row is one piece of text.
pub(super) fn draw_line_result(
    canvas: &mut impl RowCanvas,
    row: usize,
    indicator: &str,
    text: &str,
    matcher: &Orderless,
    width: usize,
    selected: bool,
) {
    let offset = super::strip_ansi(indicator).chars().count() + 1;
    let ranges = matcher.ranges_from(&super::strip_ansi(text), offset);
    draw_result(
        canvas,
        row,
        &format!("{indicator} {text}"),
        width,
        selected,
        &ranges,
    );
}

/// Exercise the real menu handler against a previously presented allocation.
#[cfg(test)]
pub(super) fn check_presented_panel_mouse(
    purpose: CandidateCapacity,
    mut handle: impl FnMut(crossterm::event::Event, ScreenSize, FrameLayout, bool) -> usize,
) {
    use super::canvas::Rect;
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    for (old_height, new_height) in [(12, 30), (30, 12), (4, 30)] {
        let old_rows = ResponsivePolicy::candidate_rows(old_height, purpose);
        let layout = FrameLayout::in_rect(
            super::window::FrameId(7),
            super::window::WindowId(0),
            Rect {
                x: 5,
                y: 7,
                width: 54,
                height: old_height,
            },
            PanelRequest {
                active: true,
                rows: old_rows,
            },
            0,
        );
        let panel = layout.frame_panel();
        let screen = ScreenSize {
            width: 54,
            height: new_height,
        };
        for row in 0..old_height {
            let inside = (panel.candidates.y..panel.candidates.y + old_rows).contains(&row);
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::ScrollDown,
            ] {
                let raw = MouseEvent {
                    kind,
                    column: 6,
                    row: (row + 7) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                let routed = layout.route_mouse(raw).expect("inside frame");
                // The callback resets selection to zero before each real event.
                for empty in [false, true] {
                    let expected = if inside && !empty {
                        if kind == MouseEventKind::ScrollDown {
                            1
                        } else {
                            row - panel.candidates.y
                        }
                    } else {
                        0
                    };
                    assert_eq!(
                        handle(Event::Mouse(routed.event), screen, layout, empty),
                        expected,
                        "old {old_height}, new {new_height}, row {row}, kind {kind:?}"
                    );
                }
            }
        }
    }
}

/// Assert all menu painting stays inside the resolved allocations, including
/// an empty candidate region and composition with the authoritative echo row.
#[cfg(test)]
pub(super) fn check_resolved_panel_draw(
    purpose: CandidateCapacity,
    mut draw: impl FnMut(&mut super::canvas::Canvas, ScreenSize, FrameLayout, bool),
) {
    use super::canvas::{Canvas, Rect};
    for minimum in [0, 1] {
        for height in (0..=6).chain([12, 30]) {
            for shifted in [false, true] {
                let (x, y) = if shifted { (5, 7) } else { (0, 0) };
                let layout = FrameLayout::in_rect(
                    super::window::FrameId(7),
                    super::window::WindowId(0),
                    Rect {
                        x,
                        y,
                        width: 54,
                        height,
                    },
                    PanelRequest {
                        active: true,
                        rows: ResponsivePolicy::candidate_rows(height, purpose),
                    },
                    minimum,
                );
                for empty in [false, true] {
                    let mut canvas = Canvas::new(x + 60, y + height);
                    for row in 0..canvas.height() {
                        canvas.text(row, 0, &"~".repeat(canvas.width()), canvas.width());
                    }
                    let before: Vec<_> = (0..canvas.height()).map(|r| canvas.row_text(r)).collect();
                    draw(
                        &mut canvas,
                        ScreenSize {
                            width: 54,
                            height: 30,
                        },
                        layout,
                        empty,
                    );
                    let contains = |rect: Rect, row: usize, col: usize| {
                        row >= rect.y
                            && row - rect.y < rect.height
                            && col >= rect.x
                            && col - rect.x < rect.width
                    };
                    for (row, old) in before.iter().enumerate() {
                        let now = canvas.row_text(row);
                        for (col, (a, b)) in old.chars().zip(now.chars()).enumerate() {
                            if !contains(layout.panel.prompt, row, col)
                                && !contains(layout.panel.candidates, row, col)
                            {
                                assert_eq!(a, b, "outside allocated panel: h{height}, min{minimum}, ({col},{row})");
                            }
                        }
                    }
                    if height == 4 && minimum == 0 {
                        assert_eq!(layout.panel.prompt.y, y + 2);
                        assert!(canvas.row_text(y + 2).contains(':'));
                    }
                    if height > 0 {
                        draw_prompt(
                            &mut canvas.region(layout.echo),
                            0,
                            "ECHO",
                            layout.echo.width,
                        );
                        assert!(canvas.row_text(y + height - 1).contains("ECHO"));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::canvas::Canvas;

    #[test]
    fn query_prompt_keeps_fitting_text_and_tracks_cursor_positions() {
        let mut canvas = Canvas::new(14, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", "abcde", 5, 14);
        assert_eq!(canvas.row_text(0), "Q: abcde      ");
        assert_cursor_cells(&canvas, 8, 9);

        let exactly_full = "123456";
        let mut canvas = Canvas::new(9, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", exactly_full, exactly_full.len(), 9);
        assert_eq!(canvas.row_text(0), "Q: 23456 ");
        assert_cursor_cells(&canvas, 8, 9);

        let mut canvas = Canvas::new(14, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", "abcde", 0, 14);
        assert_eq!(canvas.row_text(0), "Q: abcde      ");
        assert_cursor_cells(&canvas, 3, 4);

        let long = "x".repeat(30);
        let mut canvas = Canvas::new(43, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", &long, long.len(), 43);
        assert_eq!(canvas.row_text(0), format!("Q: {long}          "));
        assert_cursor_cells(&canvas, 33, 34);

        let wide = "ab漢cd";
        let mut canvas = Canvas::new(9, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", wide, 2, 9);
        assert_eq!(canvas.row_text(0), "Q: ab漢cd");
        assert_cursor_cells(&canvas, 5, 7);

        let joined = "👩\u{200d}💻";
        let cursor = joined.find('💻').unwrap();
        let mut canvas = Canvas::new(7, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", joined, cursor, 7);
        assert_eq!(canvas.row_text(0), "Q: 👩\u{200d}💻  ");
        assert_cursor_cells(&canvas, 3, 5);

        let combining = "A e\u{301}B";
        let mut canvas = Canvas::new(10, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", combining, 3, 10);
        assert_eq!(canvas.row_text(0), "Q: A e\u{301}B   ");
        assert_cursor_cells(&canvas, 5, 6);

        let combining_at_end = "abc e\u{301}";
        let mut canvas = Canvas::new(12, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", combining_at_end, 4, 12);
        assert_eq!(canvas.row_text(0), "Q: abc e\u{301}    ");
        assert_cursor_cells(&canvas, 7, 8);

        let overflow = "0123456789ABCDEFGHIJ";
        let cursor = overflow.char_indices().nth(10).unwrap().0;
        let mut canvas = Canvas::new(10, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", overflow, cursor, 10);
        assert_eq!(canvas.row_text(0), "Q: 789ABCD");
        assert_cursor_cells(&canvas, 6, 7);

        let overflow_wide = "aa漢bbcc";
        let mut canvas = Canvas::new(8, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", overflow_wide, 2, 8);
        assert_eq!(canvas.row_text(0), "Q: aa漢b");
        assert_cursor_cells(&canvas, 5, 7);

        let overflow_joined = "0123456789AB👩\u{200d}💻XYZ";
        let cursor = overflow_joined.find('💻').unwrap();
        let mut canvas = Canvas::new(11, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", overflow_joined, cursor, 11);
        assert_eq!(canvas.row_text(0), "Q: B👩\u{200d}💻XYZ  ");
        assert_cursor_cells(&canvas, 4, 6);

        let overflow_wide_end = "0123456789abc漢";
        let mut canvas = Canvas::new(10, 1);
        draw_query_prompt(
            &mut canvas,
            0,
            "Q: ",
            overflow_wide_end,
            overflow_wide_end.len(),
            10,
        );
        assert_eq!(canvas.row_text(0), "Q: 9abc漢 ");
        assert_cursor_cells(&canvas, 9, 10);

        let overflow_combining = "0123456789e\u{301}ABCDEFGHIJ";
        let cursor = overflow_combining.find('A').unwrap();
        let mut canvas = Canvas::new(9, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", overflow_combining, cursor, 9);
        assert_eq!(canvas.row_text(0), "Q: 89e\u{301}ABC");
        assert_cursor_cells(&canvas, 6, 7);

        let near_tail_unicode = "0123456789ABCDEFGHIJ漢e\u{301}";
        let cursor = near_tail_unicode.find('J').unwrap();
        let mut canvas = Canvas::new(12, 1);
        draw_query_prompt(&mut canvas, 0, "Q: ", near_tail_unicode, cursor, 12);
        assert_eq!(canvas.row_text(0), "Q: FGHIJ漢e\u{301} ");
        assert_cursor_cells(&canvas, 7, 8);

        let combining_cursor = "abcdefgh e\u{301}xyz";
        let cursor = combining_cursor.find('\u{301}').unwrap();
        for width in [1, 2] {
            let mut canvas = Canvas::new(width, 1);
            draw_query_prompt(&mut canvas, 0, "Q:", combining_cursor, cursor, width);
            assert_eq!(canvas.row_text(0), if width == 1 { " " } else { "Q " });
            assert!(canvas.row(0)[width - 1].bg != super::super::canvas::DEFAULT_COLOR);
            assert!(super::super::visible_width(&canvas.row_text(0)) <= width);
        }

        for width in [0, 1, 2] {
            let mut canvas = Canvas::new(width, 1);
            draw_query_prompt(&mut canvas, 0, "Long label:", "query", 5, width);
            assert!(super::super::visible_width(&canvas.row_text(0)) <= width);
            if width > 0 {
                assert!(canvas
                    .row(0)
                    .iter()
                    .any(|cell| cell.bg != super::super::canvas::DEFAULT_COLOR));
            }
        }
    }

    fn assert_cursor_cells(canvas: &Canvas, from: usize, to: usize) {
        assert!(canvas.row(0)[from..to]
            .iter()
            .all(|cell| cell.bg != super::super::canvas::DEFAULT_COLOR));
    }

    #[test]
    fn warm_query_prompt_paint_allocates_nothing() {
        let mut canvas = Canvas::new(54, 1);
        let fit_query = "café 漢 e\u{301}";
        let overflow_query = "long query with 漢 and e\u{301} ".repeat(8);
        let draw_queries = |canvas: &mut Canvas| {
            canvas.begin_frame(54, 1);
            draw_query_prompt(canvas, 0, "M-x: ", fit_query, fit_query.len(), 54);
            canvas.begin_frame(54, 1);
            draw_query_prompt(
                canvas,
                0,
                "Search: ",
                &overflow_query,
                overflow_query.len(),
                54,
            );
        };
        draw_queries(&mut canvas);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                draw_queries(&mut canvas);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn a_longer_plain_query_matches_a_subset_of_the_lines_its_prefix_does() {
        use crate::tui::orderless::Orderless;
        let lines = [
            "Heading 29 and more",
            "  Body heading 299 text",
            "heading 2",
            "Another Line 99",
            "h e a d",
            "Cafe\u{301} menu 2999",
            "",
        ];
        let queries = [
            "h",
            "he",
            "head",
            "heading",
            "heading ",
            "heading 2",
            "heading 29",
            "a b",
            "a bc",
            "2",
            "29",
        ];
        for previous in queries {
            for query in queries {
                if !narrows_query(previous, query) {
                    continue;
                }
                let before = Orderless::new(previous);
                let after = Orderless::new(query);
                for line in lines {
                    assert!(
                        !after.matches(line) || before.matches(line),
                        "{query:?} matches {line:?} but {previous:?} does not"
                    );
                }
            }
        }
        assert!(narrows_query("head", "heading 2"));
        assert!(!narrows_query("", "a"));
        assert!(!narrows_query("head", "hea"));
        assert!(!narrows_query("a", "a!b"));
        assert!(!narrows_query("a", "a.*"));
    }

    #[test]
    fn layout_and_selection_wrap_consistently() {
        assert_eq!(line_result_rows(24), 8);
        assert_eq!(line_result_rows(12), 4);
        assert_eq!(fixed_panel_rows(30, 10), 10);
        assert_eq!(fixed_panel_rows(16, 10), 8);
        assert_eq!(
            selection_counter(0, 11, 11).len(),
            selection_counter(0, 0, 11).len()
        );
        assert_eq!(initial_selection(&[3, 9, 15], 10, false), 2);
        assert_eq!(initial_selection(&[3, 9, 15], 2, true), 2);
        assert_eq!(first_visible_match(18, 12, 8), 8);
    }

    #[test]
    fn cut_result_rows_end_with_an_ellipsis_and_keep_match_columns() {
        // 54 columns, as on a phone: the row is the marker column, a space
        // and 52 columns of text.
        let doc = "Open a file from the list, remembering where it was opened";
        let mut canvas = Canvas::new(54, 1);
        draw_result(&mut canvas, 0, doc, 54, false, &[(0, 4), (48, 56)]);
        let text = canvas.row_text(0);
        assert_eq!(text.trim_end().chars().count(), 54);
        assert!(
            text.trim_end()
                .ends_with("remembering where it was\u{2026}"),
            "{text}"
        );
        let plain = |column: usize| canvas.row(0)[column].bg;
        // The match on the first word is patched; the one that is cut off
        // is clipped without touching the ellipsis.
        assert_ne!(canvas.row(0)[2].bg, plain(20));
        assert_eq!(canvas.row(0)[53].bg, plain(20));
        // Wide characters give up their whole cell to the ellipsis.
        let mut canvas = Canvas::new(8, 1);
        draw_result(
            &mut canvas,
            0,
            "\u{4e2d}\u{6587}\u{5b57}\u{7b26}\u{4e32}",
            8,
            false,
            &[],
        );
        assert_eq!(canvas.row_text(0).trim_end(), "  \u{4e2d}\u{6587}\u{2026}");
        // Text that fits is untouched.
        let mut canvas = Canvas::new(12, 1);
        draw_result(&mut canvas, 0, "0123456789", 12, false, &[]);
        assert_eq!(canvas.row_text(0).trim_end(), "  0123456789");
    }

    #[test]
    fn minibuffer_prompt_has_no_background_and_results_keep_theirs() {
        let mut canvas = Canvas::new(24, 3);
        draw_prompt(&mut canvas, 0, "Isearch:", 20);
        draw_result(&mut canvas, 1, "match here", 20, false, &[]);
        draw_result(&mut canvas, 2, "match here", 20, true, &[(0, 5)]);
        let background =
            |row: usize, column: usize| canvas.palette.rgb_of(canvas.row(row)[column].bg);
        assert_eq!(background(0, 0), None);
        assert_eq!(background(0, 19), None);
        assert_eq!(background(1, 0), faces::SEARCH_RESULT.bg);
        assert_eq!(background(2, 0), faces::SEARCH_SELECTED_RESULT.bg);
        assert_eq!(background(2, 2), faces::SEARCH_CURRENT_MATCH.bg);
        assert_eq!(background(2, 7), faces::SEARCH_SELECTED_RESULT.bg);
        assert!(canvas.row_text(2).starts_with("» match here"));
        assert!(canvas.row_text(1).starts_with("  match here"));
    }

    #[test]
    fn panel_rows_show_nothing_of_the_window_drawn_beneath() {
        const WIDTH: usize = 30;
        // A document row with text past every result, a background, an
        // attribute, a wide glyph and a cluster, as a source block frame or
        // a heading leaves it.
        let beneath = "\x1b[1;38;2;1;2;3;48;2;40;40;40mld the CLI 漢字 e\u{301} without Nix │";
        let mut canvas = Canvas::new(WIDTH, 7);
        for row in 0..7 {
            canvas.text(row, 0, beneath, WIDTH);
        }
        draw_prompt(&mut canvas, 0, "Find file:", WIDTH);
        draw_result(&mut canvas, 1, "README.md", WIDTH, true, &[(0, 3)]);
        draw_result(&mut canvas, 2, "AGENTS.md", WIDTH - 1, false, &[]);
        let column = begin_result(&mut canvas, 3, false);
        canvas.text_mapped(3, column, "Cargo.toml", WIDTH - 1 - column);
        end_result(&mut canvas, 3, WIDTH - 1, false);
        draw_line_result(
            &mut canvas,
            4,
            &line_indicator(12, 99, false),
            "a line",
            &Orderless::new("line"),
            WIDTH,
            false,
        );
        draw_blank_results(&mut canvas, 5, 0, 2, WIDTH, true);
        let expected = [
            "Find file:",
            "» README.md",
            "  AGENTS.md",
            "  Cargo.toml",
            "  12  a line",
            "  No match",
            "",
        ];
        for (row, text) in expected.iter().enumerate() {
            assert_eq!(canvas.row_text(row).trim_end(), *text, "row {row}");
            assert!(!canvas.has_cluster(row), "row {row}");
            // Past its text a row is blank in the row's face: the result
            // face's background where it has one, else the terminal's, and
            // never the attributes or colours of the text beneath.
            let face = match row {
                0 => None,
                1 => faces::SEARCH_SELECTED_RESULT.bg,
                _ => faces::SEARCH_RESULT.bg,
            };
            let end = if row == 2 || row == 3 {
                WIDTH - 1
            } else {
                WIDTH
            };
            for column in text.chars().count() + 1..end {
                let cell = canvas.row(row)[column];
                assert_eq!(
                    canvas.palette.rgb_of(cell.bg),
                    face,
                    "row {row} col {column}"
                );
                assert_eq!(
                    canvas.palette.rgb_of(cell.fg),
                    None,
                    "row {row} col {column}"
                );
                assert_eq!(cell.attrs, 0, "row {row} col {column}");
            }
        }
    }

    #[test]
    fn prompt_and_results_follow_modeline() {
        let panel = PanelRows::after_viewport(1, 14, 20);
        assert_eq!(panel.modeline, 15);
        assert_eq!(panel.prompt, 16);
        assert_eq!(panel.results, 17);
    }

    #[test]
    fn mouse_rows_match_visible_picker_rows() {
        assert_eq!(
            mouse_selection(MouseEventKind::ScrollDown, 11, 10, 5, 9, 4),
            Some(5)
        );
        assert_eq!(
            mouse_selection(MouseEventKind::ScrollUp, 11, 10, 5, 9, 4),
            Some(3)
        );
        assert_eq!(
            mouse_selection(MouseEventKind::ScrollDown, 5, 10, 5, 9, 4),
            None
        );
        assert_eq!(
            mouse_selection(MouseEventKind::Down(MouseButton::Left), 11, 10, 5, 9, 6),
            Some(5)
        );
        assert_eq!(
            mouse_selection(MouseEventKind::Down(MouseButton::Left), 9, 10, 5, 9, 6),
            None
        );
    }

    #[test]
    fn navigation_direction_and_bounds_are_shared() {
        struct Selection {
            selected: usize,
            count: usize,
        }
        impl SearchSelection for Selection {
            fn match_count(&self) -> usize {
                self.count
            }
            fn selected_index(&self) -> usize {
                self.selected
            }
            fn select_index(&mut self, index: usize) {
                self.selected = index;
            }
        }
        let mut selection = Selection {
            selected: 0,
            count: 3,
        };
        assert_eq!(wheel_direction(MouseEventKind::ScrollDown), Some(1));
        assert_eq!(wheel_direction(MouseEventKind::ScrollUp), Some(-1));
        assert_eq!(
            selection_key_direction(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Some(1)
        );
        assert!(selection_key_wrap(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::ALT
        )));
        assert!(!selection_key_wrap(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE
        )));
        selection.step(1, false);
        assert_eq!(selection.selected, 1);
        selection.step(10, false);
        assert_eq!(selection.selected, 2);
        selection.step(1, true);
        assert_eq!(selection.selected, 0);
        selection.step(-1, false);
        assert_eq!(selection.selected, 0);
        selection.step(-1, true);
        assert_eq!(selection.selected, 2);
        selection.count = 20;
        selection.selected = 0;
        let page_down = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
        assert_eq!(page_key_direction(page_down), Some(1));
        assert_eq!(
            page_key_direction(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT)),
            None
        );
        selection.page(1, 6);
        assert_eq!(selection.selected, 3);
        selection.page(1, 6);
        assert_eq!(selection.selected, 6);
        selection.page(1, 60);
        assert_eq!(selection.selected, 19);
        selection.page(-1, 7);
        assert_eq!(selection.selected, 15);
    }

    #[test]
    fn endpoints_are_shared_and_noops_do_not_run_selection_hooks() {
        use std::cell::Cell;
        struct Selection {
            selected: usize,
            count: usize,
            hooks: Cell<usize>,
        }
        impl SearchSelection for Selection {
            fn match_count(&self) -> usize {
                self.count
            }
            fn selected_index(&self) -> usize {
                self.selected
            }
            fn select_index(&mut self, index: usize) {
                self.selected = index;
            }
            fn selection_key(&mut self) {
                self.hooks.set(self.hooks.get() + 1);
            }
        }
        let mut selection = Selection {
            selected: 0,
            count: 4,
            hooks: Cell::new(0),
        };
        assert!(!selection.select_endpoint(false));
        assert_eq!(selection.hooks.get(), 0);
        assert!(selection.select_endpoint(true));
        assert_eq!(selection.selected, 3);
        assert_eq!(selection.hooks.get(), 1);
        assert!(!selection.select_endpoint(true));
        assert_eq!(selection.hooks.get(), 1);
        selection.count = 1;
        selection.selected = 0;
        assert!(!selection.select_endpoint(false));
        assert!(!selection.select_endpoint(true));
        assert_eq!(selection.hooks.get(), 1);
        selection.count = 0;
        assert!(!selection.select_endpoint(false));
        assert_eq!(selection.hooks.get(), 1);
    }

    #[test]
    fn line_results_are_reachable_in_origin_order() {
        let mut matches = vec![2, 5, 9, 12];
        let (selected, wrap_start) = rotate_line_matches(&mut matches, 7, 2, false);
        assert_eq!(matches, [9, 12, 2, 5]);
        assert_eq!((selected, wrap_start), (0, 2));
        assert!(contains_rotated_match(&matches, wrap_start, 2));
        assert!(contains_rotated_match(&matches, wrap_start, 12));
        assert!(!contains_rotated_match(&matches, wrap_start, 7));
        assert_eq!(
            line_indicator(2, 120, true),
            "\x1b[38;2;219;181;89m  2\x1b[0m "
        );
        let (selected, wrap_start) =
            switch_line_match_direction(&mut matches, 7, selected, wrap_start, false);
        assert_eq!(matches, [2, 5, 9, 12]);
        assert_eq!((selected, wrap_start), (2, 2));
        let mut matches = vec![9, 12, 2, 5];
        let (selected, wrap_start) = rebase_line_matches(&mut matches, 2, 2, false);
        assert_eq!(matches, [2, 5, 9, 12]);
        assert_eq!((selected, wrap_start), (0, 4));
    }
}
