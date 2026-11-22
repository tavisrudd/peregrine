//! The window-local viewport stand-in and its shared motion adapter.
//! This is distinct from the auxiliary picker preview.

use super::App;
use crate::tui::{
    CodeHighlightCache, MotionOptions, Moved, PointMotion, RecenterCycle, WindowRows,
};
use crate::{document::prepared_text::PreparedPosition, tui::window};

pub(in crate::tui) struct ViewportPreview {
    pub(in crate::tui) lines: Vec<String>,
    pub(in crate::tui) projection: crate::render::RenderOutput,
    pub(in crate::tui) source_lines: Vec<Option<usize>>,
    pub(in crate::tui) code_blocks: Vec<crate::render::CodeBlockSpan>,
    pub(in crate::tui) highlighted_code: Vec<Option<CodeHighlightCache>>,
    pub(in crate::tui) code_work: super::highlighting::CodeWorkset,
    pub(in crate::tui) source_start: usize,
    /// The local line the preview's rows start at.
    pub(in crate::tui) first_line: usize,
    pub(in crate::tui) source_end: usize,
    pub(in crate::tui) render_width: usize,
    pub(in crate::tui) cursor: usize,
    /// Point's exact position while the preview's cursor is on a row no
    /// source line names (a generated metadata row): the window's point
    /// the preview was found for, or the start of the row motion in the
    /// preview moved to ([`Self::set_cursor`]).
    pub(in crate::tui) point: Option<PreparedPosition>,
    /// The start positions of the generated metadata rows at the top of
    /// the preview, one per row; empty when the preview has none.
    pub(in crate::tui) meta_points: Vec<PreparedPosition>,
    pub(in crate::tui) top: isize,
    pub(in crate::tui) wheel_scrolled: bool,
    /// The metadata toggle put point's row first in a window that started at
    /// the beginning ([`App::drawer_toggle_top`]): the landing keeps that
    /// row as the logical top, under the header that names it, rather than
    /// drawing it below an empty header.
    pub(in crate::tui) point_first: bool,
    /// The row just past the opening rows of the first heading the landed
    /// window will show ([`super::chrome::opening_rows_end`]), when that
    /// heading is in the preview's rows or below them; `None` when it is
    /// above them, so the contents header shows wherever the preview's top
    /// is.
    pub(in crate::tui) header_end: Option<usize>,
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

    pub(in crate::tui) fn source_line(&self) -> Option<usize> {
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

    /// Put the preview's cursor on `row`, as motion or a click does. On a
    /// generated metadata row point becomes that row's start, so the
    /// landing keeps it; elsewhere the row's source line places it.
    pub(in crate::tui) fn set_cursor(&mut self, row: usize) {
        if self.cursor != row {
            self.point = self.meta_points.get(row).cloned();
        }
        self.cursor = row;
    }

    pub(in crate::tui) fn screen_offset(&self) -> usize {
        (self.cursor as isize - self.top).max(0) as usize
    }

    /// The source line the top row sits under
    /// ([`super::position::line_at_or_above`]).
    pub(in crate::tui) fn top_source_line(&self) -> Option<usize> {
        super::position::line_at_or_above(
            &self.source_lines,
            self.top.max(0) as usize,
            self.first_line,
        )
    }
}

/// What the window's layout over a preview depends on apart from the
/// preview's top: the resolved frame, the preview's header boundary
/// ([`ViewportPreview::header_end`], the window's
/// `initial_headerless_end` while it stands in) and preview chrome.
#[derive(Clone, Copy)]
pub(in crate::tui) struct PreviewGeometry {
    pub(in crate::tui) base: window::FrameLayout,
    pub(in crate::tui) header_end: Option<usize>,
    pub(in crate::tui) headerless: bool,
}

impl PreviewGeometry {
    /// The window's own layout with logical top `top` over the preview's
    /// rows: past the header boundary the header covers a row. Motion
    /// places the preview's top through it, as the window places its own.
    /// A first drawn row and its logical top sit on the same side of the
    /// boundary, so either chooses the header state.
    pub(in crate::tui) fn boundary(self, top: usize) -> window::FrameLayout {
        self.base
            .with_initial_header(self.header_end, top)
            .with_preview_chrome(self.headerless)
    }

    /// The layout the preview is drawn, clicked and hovered through with
    /// `top` as its first drawn row: the header state of
    /// [`Self::boundary`], with no covered row, since the preview's top is
    /// already the row below the header.
    pub(in crate::tui) fn frame(self, top: usize) -> window::FrameLayout {
        // Above the boundary the header never shows; from it on, ordinary
        // chrome shows it without covering a row.
        let header_end = match self.header_end {
            Some(end) if top < end => Some(usize::MAX),
            _ => None,
        };
        self.base
            .with_initial_header(header_end, top)
            .with_preview_chrome(self.headerless)
    }
}

/// The quick preview in its window, `height` rows tall, for movement.
pub(in crate::tui) struct PreviewWindow<'a> {
    pub(in crate::tui) preview: &'a mut ViewportPreview,
    pub(in crate::tui) height: usize,
    pub(in crate::tui) geometry: PreviewGeometry,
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
        self.preview.set_cursor(rows.point);
        self.preview.top = match usize::try_from(rows.top) {
            // The window's own rule ([`window::FrameLayout::logical_top`]):
            // across the header boundary the covering header keeps the
            // bottom drawn row, so point stays on a drawn row.
            Ok(top) => {
                let current = self
                    .geometry
                    .boundary(usize::try_from(self.preview.top).unwrap_or_default());
                let logical = current.logical_top(top, rows.point, moved);
                self.geometry.boundary(logical).content_top(logical) as isize
            }
            Err(_) => rows.top,
        };
        self.preview.wheel_scrolled = moved == Moved::Wheel;
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        self.recenter
    }
}

impl App {
    /// The quick preview in this window, for movement, while it stands in.
    pub(in crate::tui) fn preview_window(&mut self) -> Option<PreviewWindow<'_>> {
        self.viewport_preview.as_ref()?;
        let height = self.viewport_height();
        let geometry = self.preview_geometry();
        Some(PreviewWindow {
            preview: self.viewport_preview.as_mut()?,
            height,
            geometry,
            recenter: &mut self.recenter,
        })
    }
}
