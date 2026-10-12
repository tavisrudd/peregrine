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
    pub(in crate::tui) source_start: usize,
    pub(in crate::tui) source_end: usize,
    pub(in crate::tui) render_width: usize,
    pub(in crate::tui) cursor: usize,
    pub(in crate::tui) top: isize,
    pub(in crate::tui) wheel_scrolled: bool,
}

impl ViewportPreview {
    pub(in crate::tui) fn poll_code_highlighting(&mut self) -> bool {
        self.highlighted_code
            .iter_mut()
            .filter_map(Option::as_mut)
            .map(|cache| cache.poll())
            .fold(false, |changed, polled| changed | polled)
    }

    pub(in crate::tui) fn waiting_for_code_highlighting(&self) -> bool {
        self.highlighted_code
            .iter()
            .filter_map(Option::as_ref)
            .any(CodeHighlightCache::waiting)
    }

    /// `App::visible_code_waiting` for the preview's rows `first..end`.
    pub(in crate::tui) fn visible_code_waiting(
        &mut self,
        source: &str,
        first: usize,
        end: usize,
    ) -> bool {
        let end = end.min(self.lines.len());
        let mut index = self
            .code_blocks
            .partition_point(|block| block.end_row <= first);
        let mut waiting = false;
        while let Some(block) = self.code_blocks.get(index).copied() {
            if block.start_row >= end {
                break;
            }
            self.highlighted_code_line(source, block.end_row.min(end) - 1);
            waiting |= self.highlighted_code[index]
                .as_ref()
                .is_some_and(CodeHighlightCache::waiting);
            index += 1;
        }
        waiting
    }

    pub(in crate::tui) fn highlighted_code_line(
        &mut self,
        source: &str,
        row: usize,
    ) -> Option<&str> {
        let index = self
            .code_blocks
            .partition_point(|block| block.start_row <= row)
            .checked_sub(1)?;
        let block = self.code_blocks[index];
        if row >= block.end_row {
            return None;
        }
        let section = &source[self.source_start..self.source_end];
        if self.highlighted_code[index].is_none() {
            self.highlighted_code[index] =
                Some(CodeHighlightCache::new(section, block, self.render_width));
        }
        self.highlighted_code[index]
            .as_mut()?
            .line(section, row - block.start_row)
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
