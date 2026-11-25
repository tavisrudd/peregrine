//! On-demand position reconstruction for an already presented preview.
//!
//! The caller supplies authority committed by the real presenter. The scratch
//! canvas reconstructs that same projection through its ordinary producer; it
//! is never published or treated as another terminal presentation.

use super::{
    App, FileMark,
    buffer::{LandOnMark, StyledRows},
    buffer_store::BufferId,
    canvas::Canvas,
    cell_map::Witness,
    entry_view::Segment,
    motion::{CursorWindow, PointMotion, VisualPoint, WindowRows},
    navigation::BufferKey,
    window::{FrameLayout, WindowPaint, WindowRef},
};
use crate::document::prepared_text::PreparedPosition;
use std::{io, time::Instant};

pub(super) enum PreviewCheckpoint {
    Mark(FileMark),
    Viewport(WindowRows),
}

/// Small answers supplied by the same view used for painting and motion.
pub(super) trait PreviewPoint:
    PointMotion + CursorWindow + WindowPaint + LandOnMark
{
    fn bind_window(&mut self, owner: WindowRef);
    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness;
    fn preview_location(&self, key: &BufferKey) -> FileMark;
    /// Request the owning buffer's complete projection when the view can.
    fn demand_full_stage(&mut self) {}
    fn scroll_preview_window(&mut self, amount: isize) {
        let rows = self.window_rows();
        if amount > 0
            && (rows.top.max(0) as usize).saturating_add(rows.rows().saturating_mul(2)) >= rows.end
        {
            self.demand_full_stage();
        }
        self.scroll(amount);
    }
    fn scroll_preview(&mut self, amount: isize) {
        self.scroll_preview_window(amount);
    }
    fn preview_checkpoint(&mut self, key: &BufferKey) -> PreviewCheckpoint {
        PreviewCheckpoint::Mark(self.preview_location(key))
    }
    fn restore_preview_checkpoint(&mut self, checkpoint: &PreviewCheckpoint) {
        if let PreviewCheckpoint::Mark(mark) = checkpoint {
            self.restore_on_mark(mark);
        }
    }
    fn clear_preview_hover(&mut self) -> bool {
        false
    }
    fn preview_hover(
        &mut self,
        _mouse: crossterm::event::MouseEvent,
        _layout: FrameLayout,
    ) -> bool {
        false
    }
    /// Identify a target in the provider's currently painted cell.
    fn pointer_target(
        &self,
        _row: usize,
        _column: usize,
        _layout: FrameLayout,
    ) -> Option<std::path::PathBuf> {
        None
    }
    fn segment_target(&self, _at: (usize, usize), _frame: FrameLayout) -> Option<Segment<'_>> {
        None
    }
    fn prepared_action(
        &self,
        _position: &PreparedPosition,
    ) -> Option<super::prepared_action::Action> {
        None
    }
    fn action_selection(&self) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        None
    }
    fn preview_point_supported(&self, _point: &VisualPoint) -> bool {
        true
    }
}

impl PreviewPoint for App {
    fn action_selection(&self) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        self.action_selection.as_ref()
    }
    fn clear_preview_hover(&mut self) -> bool {
        if let Some(entries) = self.entries.as_mut() {
            entries.clear_preview_row_hover()
        } else {
            super::buffer::LinkHover::clear_link_hover(self)
        }
    }
    fn preview_hover(&mut self, mouse: crossterm::event::MouseEvent, layout: FrameLayout) -> bool {
        if let Some(entries) = self.entries.as_mut() {
            return entries.preview_row_hover(
                mouse.row as usize + layout.rects.total.y,
                mouse.column as usize + layout.rects.total.x,
                layout,
            );
        }
        super::buffer::LinkHover::hover_link(
            self,
            mouse,
            layout,
            super::window::MouseTarget::Window(layout.window),
        )
    }

    fn pointer_target(
        &self,
        row: usize,
        column: usize,
        layout: FrameLayout,
    ) -> Option<std::path::PathBuf> {
        self.entries
            .as_ref()?
            .preview_row_target(row, column, layout)
            .map(std::path::Path::to_owned)
    }

    fn segment_target(&self, at: (usize, usize), frame: FrameLayout) -> Option<Segment<'_>> {
        self.entries.as_ref()?.segment_target(at, frame, None)
    }
    fn prepared_action(
        &self,
        position: &PreparedPosition,
    ) -> Option<super::prepared_action::Action> {
        (position.revision() == &self.buffer.prepared_document().revision())
            .then(|| App::prepared_action(self, position.byte()))
            .flatten()
    }

    fn bind_window(&mut self, owner: WindowRef) {
        self.frame_id = owner.frame;
        self.window_id = owner.window;
    }

    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness {
        let mut witness = self.position_witness(buffer, layout);
        if let Some(entries) = &self.entries {
            witness.top = entries.tree_top();
            witness.layout = entries.pointer_generation();
        }
        witness
    }

    fn preview_location(&self, key: &BufferKey) -> FileMark {
        super::mark_ring::file_location(self, None, &key.0, key.1.as_deref())
    }

    fn demand_full_stage(&mut self) {
        if self.partial_render {
            self.full_stage_demand = true;
        }
    }

    fn scroll_preview(&mut self, amount: isize) {
        if let Some(entries) = &mut self.entries {
            entries.scroll_preview(amount);
        } else {
            self.scroll_preview_window(amount);
        }
    }

    fn preview_checkpoint(&mut self, key: &BufferKey) -> PreviewCheckpoint {
        if let Some(entries) = &mut self.entries {
            PreviewCheckpoint::Viewport(entries.preview_rows())
        } else {
            PreviewCheckpoint::Mark(self.preview_location(key))
        }
    }

    fn restore_preview_checkpoint(&mut self, checkpoint: &PreviewCheckpoint) {
        match checkpoint {
            PreviewCheckpoint::Mark(mark) => {
                self.restore_on_mark(mark);
            }
            PreviewCheckpoint::Viewport(rows) => {
                if let Some(entries) = &mut self.entries {
                    entries.restore_preview_rows(*rows);
                }
            }
        }
    }

    fn preview_point_supported(&self, point: &VisualPoint) -> bool {
        if self.entries.is_some() {
            return false;
        }
        let current = self.position_witness(point.witness.buffer, self.frame_layout());
        point.content_row(&current).is_some()
            && self
                .buffer
                .prepared_document()
                .position(point.target.hit.byte, point.target.hit.affinity)
                .is_some_and(|position| {
                    self.buffer
                        .prepared_document()
                        .resolve_position(&position)
                        .is_none_or(|origin| {
                            std::sync::Arc::ptr_eq(
                                &origin.source.resource,
                                self.buffer.prepared_document().resource(),
                            )
                        })
                })
    }
}

impl PreviewPoint for super::SourceView {
    fn clear_preview_hover(&mut self) -> bool {
        super::buffer::LinkHover::clear_link_hover(self)
    }
    fn preview_hover(&mut self, mouse: crossterm::event::MouseEvent, layout: FrameLayout) -> bool {
        super::buffer::LinkHover::hover_link(
            self,
            mouse,
            layout,
            super::window::MouseTarget::Window(layout.window),
        )
    }

    fn bind_window(&mut self, owner: WindowRef) {
        self.frame_id = owner.frame;
        self.window_id = owner.window;
    }

    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness {
        self.position_witness(buffer, layout)
    }

    fn preview_location(&self, key: &BufferKey) -> FileMark {
        FileMark::source(&key.0, key.1.as_deref(), self.mark())
    }
}

/// Allocates only on the first click; no work is performed during ordinary draw.
#[derive(Default)]
pub(super) struct PointProjection {
    canvas: Option<Box<Canvas>>,
}

impl PointProjection {
    /// Resolve and install a clicked producer-proved point. Coordinates belong
    /// to the real frame, not to the preview's local content allocation.
    pub(super) fn click<V: PreviewPoint + StyledRows + ?Sized>(
        &mut self,
        view: &mut V,
        key: &BufferKey,
        committed: &Witness,
        layout: FrameLayout,
        row: usize,
        column: usize,
    ) -> io::Result<Option<FileMark>> {
        if view.geometry_pending()
            || layout.tree
            || view.preview_witness(committed.buffer, layout) != *committed
            || row < committed.body.y
            || row >= committed.body.y.saturating_add(committed.body.height)
            || column < committed.body.x
            || column >= committed.body.x.saturating_add(committed.body.width)
        {
            return Ok(None);
        }
        let width = layout.surface_width().max(
            layout
                .rects
                .total
                .x
                .saturating_add(layout.rects.total.width),
        );
        let height = layout.echo.y.saturating_add(layout.echo.height).max(
            layout
                .rects
                .total
                .y
                .saturating_add(layout.rects.total.height),
        );
        let canvas = self
            .canvas
            .get_or_insert_with(|| Box::new(Canvas::new(width, height)));
        canvas.begin_frame(width, height);
        canvas.positions.buffer = Some(committed.buffer);
        view.paint_leaf(canvas, layout, Instant::now())?;
        if view.geometry_pending() || view.preview_witness(committed.buffer, layout) != *committed {
            return Ok(None);
        }
        let Some(target) = canvas
            .positions
            .projected_pointer_cell(committed, row, column)
        else {
            return Ok(None);
        };
        let point = VisualPoint {
            witness: committed.clone(),
            target,
            goal_column: None,
        };
        if !view.cell_point_valid(&point) || !view.preview_point_supported(&point) {
            return Ok(None);
        }
        let previous = view.preview_location(key);
        view.put_cell_point(point);
        let location = view.preview_location(key);
        // Coordinate-only fallbacks do not prove the requested source point.
        // Source-origin preflight rejects redirects before mutation; this is a
        // defensive fallback if a provider cannot produce its promised mark.
        if location.mark.exact.is_none() {
            view.restore_on_mark(&previous);
            return Ok(None);
        }
        if let Some(state) = view.visibility_state() {
            state.explicit_motion();
        }
        Ok(Some(location))
    }
}

#[cfg(test)]
mod tests;
