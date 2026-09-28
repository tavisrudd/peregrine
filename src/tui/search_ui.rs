//! Shared layout and painting rules for every search and mark picker.

use super::{clip_ansi, paint_background_line};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use unicode_width::UnicodeWidthChar;

pub(super) const PROMPT_STYLE: &str = "\x1b[38;2;194;155;185m";
const RESULT_BACKGROUND: &str = "\x1b[48;2;14;14;14m";
const SELECTED_BACKGROUND: &str = "\x1b[48;2;48;48;48m";

#[derive(Clone, Copy)]
pub(super) struct PanelRows {
    pub(super) modeline: usize,
    pub(super) prompt: usize,
    pub(super) results: usize,
}

impl PanelRows {
    pub(super) fn after_viewport(body_start: usize, viewport: usize, _height: usize) -> Self {
        let modeline = body_start + viewport;
        Self {
            modeline,
            prompt: modeline + 1,
            results: modeline + 2,
        }
    }
}

pub(super) fn line_result_rows(height: usize, query: &str) -> usize {
    if query.is_empty() {
        0
    } else {
        height.saturating_sub(8).min(8)
    }
}

pub(super) fn completion_rows(height: usize, matches: usize, maximum: usize) -> usize {
    let limit = maximum.min(height / 2).min(height.saturating_sub(5));
    let minimum = (height / 4).clamp(3, 8).min(limit);
    matches.min(limit).max(minimum)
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

pub(super) fn first_visible_match(count: usize, selected: usize, rows: usize) -> usize {
    selected
        .saturating_sub(rows / 2)
        .min(count.saturating_sub(rows))
}

/// Keep the end and beginning of a long result list adjacent, as in Consult.
pub(super) fn cyclic_match_index(
    count: usize,
    selected: usize,
    rows: usize,
    row: usize,
) -> Option<usize> {
    if row >= rows || row >= count || count == 0 {
        return None;
    }
    if count <= rows {
        return Some(row);
    }
    Some((selected + count - (rows / 2).min(count - 1) + row) % count)
}

pub(super) fn cyclic_mouse_selection(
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
            cyclic_match_index(count, selected, rows, row - results_row)
        }
        _ => None,
    }
}

pub(super) fn wheel_direction(kind: MouseEventKind) -> Option<isize> {
    match kind {
        MouseEventKind::ScrollUp => Some(-1),
        MouseEventKind::ScrollDown => Some(1),
        _ => None,
    }
}

pub(super) fn selection_key_direction(key: KeyEvent) -> Option<isize> {
    match key.code {
        KeyCode::Up => Some(-1),
        KeyCode::Down => Some(1),
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(-1),
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(1),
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

pub(super) trait SearchSelection {
    fn match_count(&self) -> usize;
    fn selected_index(&self) -> usize;
    fn select_index(&mut self, index: usize);

    fn step(&mut self, amount: isize, wrap: bool) -> bool {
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

    fn mouse(&mut self, kind: MouseEventKind, row: usize, results_row: usize, rows: usize) -> bool {
        let Some(index) = cyclic_mouse_selection(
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

pub(super) fn prompt(text: &str, width: usize) -> String {
    paint_background_line(&clip_ansi(text, width), width, RESULT_BACKGROUND)
}

pub(super) fn prompt_into(out: &mut String, text: &str, width: usize) {
    out.clear();
    out.push_str(RESULT_BACKGROUND);
    let mut chars = text.chars().peekable();
    let mut cells = 0;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            out.push(ch);
            out.push(chars.next().unwrap());
            let mut reset = true;
            for code in chars.by_ref() {
                out.push(code);
                if code == 'm' {
                    break;
                }
                reset &= code == '0';
            }
            if reset {
                out.push_str(RESULT_BACKGROUND);
            }
            continue;
        }
        let size = ch.width().unwrap_or(0);
        if cells + size > width {
            break;
        }
        out.push(ch);
        cells += size;
    }
    out.push_str("\x1b[0m");
    out.push_str(RESULT_BACKGROUND);
    for _ in cells..width {
        out.push(' ');
    }
    out.push_str("\x1b[0m");
}

pub(super) fn result(text: &str, width: usize, selected: bool) -> String {
    let text = clip_ansi(text, width);
    let background = if selected {
        SELECTED_BACKGROUND
    } else {
        RESULT_BACKGROUND
    };
    paint_background_line(&text, width, background)
}

pub(super) fn selected_content(text: &str, width: usize) -> String {
    paint_background_line(text, width, SELECTED_BACKGROUND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_prompt_buffer_matches_existing_painter() {
        let mut out = String::with_capacity(128);
        for text in [
            "",
            "Marks: 2/9",
            "\x1b[38;2;194;155;185mIsearch:\x1b[0m term",
        ] {
            prompt_into(&mut out, text, 32);
            assert_eq!(out, prompt(text, 32));
            let pointer = out.as_ptr();
            prompt_into(&mut out, text, 32);
            assert_eq!(pointer, out.as_ptr());
        }
    }

    #[test]
    fn layout_and_selection_wrap_consistently() {
        assert_eq!(line_result_rows(24, ""), 0);
        assert_eq!(line_result_rows(24, "needle"), 8);
        assert_eq!(line_result_rows(12, "needle"), 4);
        assert_eq!(completion_rows(30, 1, 10), 7);
        assert_eq!(completion_rows(16, 1, 10), 4);
        assert_eq!(initial_selection(&[3, 9, 15], 10, false), 2);
        assert_eq!(initial_selection(&[3, 9, 15], 2, true), 2);
        assert_eq!(first_visible_match(18, 12, 8), 8);
    }

    #[test]
    fn minibuffer_uses_neutral_backgrounds_and_a_selected_row() {
        assert!(prompt("Isearch:", 20).starts_with(RESULT_BACKGROUND));
        assert!(result("match", 20, false).starts_with(RESULT_BACKGROUND));
        assert!(result("match", 20, true).starts_with(SELECTED_BACKGROUND));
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
        assert_eq!(cyclic_match_index(9, 8, 5, 2), Some(8));
        assert_eq!(cyclic_match_index(9, 8, 5, 3), Some(0));
        assert_eq!(cyclic_match_index(3, 2, 5, 3), None);
    }
}
