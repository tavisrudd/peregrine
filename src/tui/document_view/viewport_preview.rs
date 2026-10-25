//! The window-local viewport stand-in and its shared motion adapter.
//! This is distinct from the auxiliary picker preview.

use super::App;
use crate::tui::{
    leading_unmapped_rows, CodeHighlightCache, MotionOptions, Moved, PointMotion, RecenterCycle,
    WindowRows,
};

pub(in crate::tui) struct ViewportPreview {
    pub(in crate::tui) lines: Vec<String>,
    pub(in crate::tui) source_lines: Vec<Option<usize>>,
    pub(in crate::tui) code_blocks: Vec<crate::render::CodeBlockSpan>,
    pub(in crate::tui) highlighted_code: Vec<Option<CodeHighlightCache>>,
    pub(in crate::tui) code_work: super::highlighting::CodeWorkset,
    pub(in crate::tui) source_start: usize,
    pub(in crate::tui) source_end: usize,
    pub(in crate::tui) render_width: usize,
    pub(in crate::tui) cursor: usize,
    pub(in crate::tui) top: isize,
    pub(in crate::tui) wheel_scrolled: bool,
}

impl ViewportPreview {
    pub(in crate::tui) fn poll_code_highlighting(&mut self) -> bool {
        self.code_work.poll(&mut self.highlighted_code)
    }

    pub(in crate::tui) fn waiting_for_code_highlighting(&self) -> bool {
        self.code_work.waiting()
    }

    /// Boolean-only adapter for the retained admission probe.
    #[cfg(test)]
    pub(in crate::tui) fn visible_code_waiting(
        &mut self,
        source: &str,
        first: usize,
        end: usize,
    ) -> bool {
        self.admit_visible_code(source, first, end).0
    }

    pub(in crate::tui) fn admit_visible_code(
        &mut self,
        source: &str,
        first: usize,
        end: usize,
    ) -> (bool, bool) {
        self.code_work.admit_visible(
            &mut self.highlighted_code,
            &source[self.source_start..self.source_end],
            &self.code_blocks,
            self.render_width,
            first,
            end.min(self.lines.len()),
        )
    }

    pub(in crate::tui) fn highlighted_code_line(
        &mut self,
        source: &str,
        row: usize,
    ) -> Option<&str> {
        self.code_work.line(
            &mut self.highlighted_code,
            &source[self.source_start..self.source_end],
            &self.code_blocks,
            self.render_width,
            row,
        )
    }

    /// Unmapped rows at the top of a preview that starts the document, such as
    /// the title row. They stand for the top of the document (line 1).
    pub(in crate::tui) fn leading_rows(&self) -> usize {
        if self.source_start == 0 {
            leading_unmapped_rows(&self.source_lines)
        } else {
            0
        }
    }

    pub(in crate::tui) fn leading_cursor_row(&self) -> Option<usize> {
        (self.cursor < self.leading_rows()).then_some(self.cursor)
    }

    pub(in crate::tui) fn source_line(&self) -> Option<usize> {
        if self.leading_cursor_row().is_some() {
            return Some(1);
        }
        self.source_lines
            .get(self.cursor)
            .copied()
            .flatten()
            .or_else(|| {
                self.source_lines
                    .iter()
                    .skip(self.cursor)
                    .copied()
                    .flatten()
                    .next()
            })
            .or_else(|| {
                self.source_lines
                    .iter()
                    .take(self.cursor)
                    .rev()
                    .copied()
                    .flatten()
                    .next()
            })
    }

    pub(in crate::tui) fn screen_offset(&self) -> usize {
        (self.cursor as isize - self.top).max(0) as usize
    }

    pub(in crate::tui) fn top_source_line(&self) -> Option<usize> {
        if (self.top.max(0) as usize) < self.leading_rows() {
            return Some(1);
        }
        self.source_lines
            .iter()
            .skip(self.top.max(0) as usize)
            .copied()
            .flatten()
            .next()
    }
}

/// The quick preview in its window, `height` rows tall, for movement.
pub(in crate::tui) struct PreviewWindow<'a> {
    pub(in crate::tui) preview: &'a mut ViewportPreview,
    pub(in crate::tui) height: usize,
    pub(in crate::tui) recenter: &'a mut RecenterCycle,
}

impl PointMotion for PreviewWindow<'_> {
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::PREVIEW
    }

    fn window_rows(&self) -> WindowRows {
        WindowRows {
            point: self.preview.cursor,
            top: self.preview.top,
            start: 0,
            end: self.preview.lines.len(),
            height: self.height,
        }
    }

    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved) {
        self.preview.cursor = rows.point;
        self.preview.top = rows.top;
        self.preview.wheel_scrolled = moved == Moved::Wheel;
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        self.recenter
    }
}

impl App {
    /// The quick preview in this window, for movement, while it stands in.
    pub(in crate::tui) fn preview_window(&mut self) -> Option<PreviewWindow<'_>> {
        let height = self.viewport_height();
        Some(PreviewWindow {
            preview: self.viewport_preview.as_mut()?,
            height,
            recenter: &mut self.recenter,
        })
    }
}
