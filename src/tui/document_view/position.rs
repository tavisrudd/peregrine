//! Window point, exact mark correspondence and physical origin adapters.
//! Shared movement and mark commands retain their existing behavior owners.

use super::App;
use crate::tui::{
    buffer, cell_map, cursor_visibility, motion, CurrentLine, CurrentLineHighlight, FileMark,
    LineContext, Mark, MotionOptions, Moved, OutlineMotion, PointMotion, RecenterCycle, WindowRows,
};
#[cfg(test)]
use unicode_width::UnicodeWidthChar;

impl App {
    pub(in crate::tui) fn mark_for_line(
        &self,
        local_line: usize,
        visual_row: usize,
        screen_offset: usize,
    ) -> Option<Mark> {
        let source_offset = *self
            .facts
            .source_line_offsets
            .get(local_line.checked_sub(1)?)?;
        let heading = self
            .outline
            .partition_point(|item| item.offset <= source_offset)
            .checked_sub(1)
            .and_then(|index| self.outline.get(index));
        let (heading_offset, line_in_heading) = if let Some(heading) = heading {
            let heading_line = self
                .facts
                .source_line_offsets
                .partition_point(|offset| *offset <= heading.offset);
            (
                Some(heading.offset + self.source_byte_base),
                local_line - heading_line,
            )
        } else {
            (None, 0)
        };
        Some(Mark {
            exact: None,
            heading_offset,
            line_in_heading,
            source_line: local_line + self.source_line_base,
            source_column: 1,
            visual_row,
            screen_offset,
        })
    }

    /// Unmapped rows at the top of the full view when it starts the document,
    /// such as the title row. They stand for line 1.
    pub(in crate::tui) fn leading_rows(&self) -> usize {
        if self.source_byte_base == 0 {
            leading_unmapped_rows(&self.view.source_lines)
        } else {
            0
        }
    }

    pub(in crate::tui) fn mark_at(&self, row: usize, top: usize) -> Option<Mark> {
        let (source_line, visual_row) =
            mark_line_and_visual_row(&self.view.source_lines, row, self.leading_rows())?;
        self.mark_for_line(source_line, visual_row, row.saturating_sub(top))
    }

    pub(in crate::tui) fn current_mark(&self) -> Option<Mark> {
        if let Some(preview) = &self.viewport_preview {
            let source_line = preview.source_line()?;
            let visual_row = mark_line_and_visual_row(
                &preview.source_lines,
                preview.cursor,
                preview.leading_rows(),
            )
            .filter(|(line, _)| *line == source_line)
            .map_or(0, |(_, visual_row)| visual_row);
            return self.mark_for_line(source_line, visual_row, preview.screen_offset());
        }
        let mark = self.mark_at(self.cursor, self.top)?;
        if let Some(position) = self.source_point() {
            let (line, column) = self.prepared_line_column(position.byte())?;
            let mut exact = self.mark_for_line(
                line.checked_sub(self.source_line_base)?,
                mark.visual_row,
                mark.screen_offset,
            )?;
            exact.source_column = column;
            // Generated rows are front matter, whichever drawer line they
            // copy.
            if self.buffer.prepared_document().body_byte(position.byte()) != position.byte() {
                exact.heading_offset = None;
                exact.line_in_heading = 0;
            }
            exact.exact = Some(crate::position::SnapshotPosition::Prepared(
                position.clone(),
            ));
            return Some(exact);
        }
        Some(mark)
    }

    /// Where hidden raw text that a generated row repeats (a card's title
    /// line or drawer with `d` off) shows: the same place in that row, and
    /// the row. Point keeps the raw position; the hidden-point proxy and
    /// line landings show it here.
    pub(in crate::tui) fn shown_twin(
        &self,
        position: &crate::document::PreparedPosition,
    ) -> Option<(crate::document::PreparedPosition, usize)> {
        let document = self.buffer.prepared_document();
        let twin = document.generated_twin(position)?;
        let row = self
            .view
            .row_for_position(document, self.source_byte_base, &twin)?;
        Some((twin, row))
    }

    pub(in crate::tui) fn source_point(&self) -> Option<&crate::document::PreparedPosition> {
        self.point
            .as_ref()
            .filter(|position| position.revision() == &self.buffer.prepared_document().revision())
    }

    pub(in crate::tui) fn exact_point(&self) -> Option<&crate::document::PreparedPosition> {
        let position = self.source_point()?;
        self.view
            .contains_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                self.cursor,
                position,
            )
            .then_some(position)
    }

    pub(in crate::tui) fn set_point_row(&mut self, row: usize) {
        self.visual_point = None;
        self.cursor = row;
        self.point = self.view.row_boundary_position(
            self.buffer.prepared_document(),
            self.source_byte_base,
            row,
            false,
        );
    }

    /// The line and column of prepared `byte`; a byte of the buffer's
    /// generated text answers with the raw text it copies.
    pub(in crate::tui) fn prepared_line_column(&self, byte: usize) -> Option<(usize, usize)> {
        let document = self.buffer.prepared_document();
        let byte = document.body_byte(byte);
        let line = document
            .facts()
            .source_line_offsets
            .partition_point(|start| *start <= byte)
            .max(1);
        let start = document
            .facts()
            .source_line_offsets
            .get(line - 1)
            .copied()
            .unwrap_or(0);
        Some((line, document.get(start..byte)?.chars().count() + 1))
    }

    /// A mapped click or search retains its exact validated preparation byte.
    pub(in crate::tui) fn editor_position(&self, line: usize) -> (usize, usize) {
        self.exact_point()
            .and_then(|position| self.prepared_line_column(position.byte()))
            .unwrap_or((line, 1))
    }

    #[cfg(test)]
    pub(in crate::tui) fn set_editor_column_from_click(
        &mut self,
        row: usize,
        screen_column: usize,
    ) {
        self.point = None;
        let display = self.view.plain_row(row);
        let mut column: usize = 0;
        let mut byte = display.len();
        for (at, ch) in display.char_indices() {
            let width = ch.width().unwrap_or(0);
            if column.saturating_add(width) > screen_column {
                byte = at;
                break;
            }
            column += width;
        }
        self.set_prepared_point_from_row_byte(row, byte);
    }

    #[cfg(test)]
    pub(in crate::tui) fn set_prepared_point_from_row_byte(&mut self, row: usize, byte: usize) {
        let Some(position) = self.view.position_at_plain_byte(
            self.buffer.prepared_document(),
            self.source_byte_base,
            row,
            byte,
        ) else {
            return;
        };
        self.point = Some(position);
    }

    pub(in crate::tui) fn retain_exact_mark(&mut self, mark: &Mark) {
        self.point = None;
        let document = self.buffer.prepared_document();
        if let Some(position) = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
            .filter(|position| position.revision() == &document.revision())
        {
            if let Some(row) = self
                .view
                .row_for_position(document, self.source_byte_base, position)
            {
                self.cursor = row;
            }
            self.point = Some(position.clone());
            return;
        }
        let Some(start) = document
            .facts()
            .source_line_offsets
            .get(mark.source_line.saturating_sub(1))
            .copied()
        else {
            return;
        };
        let Some(line) = document.get(start..).and_then(|text| text.lines().next()) else {
            return;
        };
        let byte = start
            + line
                .char_indices()
                .nth(mark.source_column.saturating_sub(1))
                .map_or(line.len(), |(byte, _)| byte);
        let Some(position) = document.position(byte, crate::document::Affinity::Before) else {
            return;
        };
        if let Some(row) = self
            .view
            .row_for_position(document, self.source_byte_base, &position)
        {
            // A legacy row mark has no exact byte authority. Its default
            // column must not pull a later wrap back to the line's beginning.
            if mark.source_column == 1 && row != self.cursor {
                return;
            }
            self.set_point_row(row);
            self.point = Some(position);
        }
    }

    pub(in crate::tui) fn local_line_for_mark(&self, mark: &Mark) -> Option<usize> {
        if let Some(offset) = mark
            .heading_offset
            .and_then(|offset| offset.checked_sub(self.source_byte_base))
        {
            if let Ok(index) = self
                .outline
                .binary_search_by_key(&offset, |item| item.offset)
            {
                let heading_line = self
                    .facts
                    .source_line_offsets
                    .partition_point(|start| *start <= offset);
                if let Some(line) = heading_line.checked_add(mark.line_in_heading) {
                    if let Some(&line_offset) =
                        self.facts.source_line_offsets.get(line.saturating_sub(1))
                    {
                        if self
                            .outline
                            .get(index + 1)
                            .is_none_or(|next| line_offset < next.offset)
                        {
                            return Some(line);
                        }
                    }
                }
            }
        }
        let source_line = mark
            .source_line
            .checked_sub(self.source_line_base)
            .filter(|line| *line > 0)?;
        if source_line <= self.facts.source_line_offsets.len() {
            return Some(source_line);
        }
        // A trailing newline has a physical EOF point but no painted row.
        // Anchor its viewport on the last row; retain_exact_mark keeps the
        // validated prepared EOF boundary as the point when it exists.
        mark.exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
            .filter(|position| {
                position.revision() == &self.buffer.prepared_document().revision()
                    && position.byte() == self.buffer.prepared_document().len()
            })
            .map(|_| self.facts.source_line_offsets.len())
    }

    pub(in crate::tui) fn row_for_mark(&self, mark: &Mark) -> Option<usize> {
        if let Some(position) = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
        {
            if let Some(row) = self.view.row_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                position,
            ) {
                return Some(row);
            }
        }
        let local_line = self.local_line_for_mark(mark)?;
        let leading = self.leading_rows();
        if local_line == 1 && leading > 0 {
            if mark.visual_row < leading {
                return Some(mark.visual_row);
            }
            let mut row = (leading..self.view.source_lines.len())
                .find(|row| self.view.row_contains_line(*row, 1))?;
            for _ in leading..mark.visual_row {
                if !self.view.row_contains_line(row + 1, 1) {
                    break;
                }
                row += 1;
            }
            return Some(row);
        }
        let target_offset = self.facts.source_line_offsets[local_line - 1];
        let heading_index = self
            .view
            .headings
            .partition_point(|heading| heading.offset <= target_offset);
        let first_possible_row = heading_index
            .checked_sub(1)
            .map_or(0, |index| self.view.headings[index].row);
        let mut row = (first_possible_row..self.view.source_lines.len())
            .find(|row| self.view.row_contains_line(*row, local_line))?;
        for _ in 0..mark.visual_row {
            if !self.view.row_contains_line(row + 1, local_line) {
                break;
            }
            row += 1;
        }
        Some(row)
    }

    pub(in crate::tui) fn source_origin(
        &self,
        row: usize,
    ) -> Option<crate::document::origins::Origin> {
        if row == self.cursor && self.viewport_preview.is_none() {
            if let Some(position) = self.exact_point() {
                return self.buffer.prepared_document().resolve_position(position);
            }
        }
        let line = self.mark_at(row, self.top)?.source_line;
        let document = self.buffer.prepared_document();
        let offset = *document
            .facts()
            .source_line_offsets
            .get(line.saturating_sub(1))?;
        document.origins().resolve(offset)
    }

    pub(in crate::tui) fn editor_origin(&self) -> Option<crate::document::origins::Origin> {
        if self.viewport_preview.is_none() {
            if let Some(position) = self.source_point() {
                return self.buffer.prepared_document().resolve_position(position);
            }
        }
        let line = self.current_mark()?.source_line;
        let (line, column) = if self.viewport_preview.is_some() {
            (line, 1)
        } else {
            self.editor_position(line)
        };
        let document = self.buffer.prepared_document();
        let start = *document
            .facts()
            .source_line_offsets
            .get(line.checked_sub(1)?)?;
        let text = document.get(start..)?.lines().next().unwrap_or("");
        let byte = text
            .char_indices()
            .nth(column.saturating_sub(1))
            .map_or(text.len(), |(byte, _)| byte);
        let offset = start + byte;
        document.resolve_position(&document.position(offset, crate::document::Affinity::Before)?)
    }
}

impl PointMotion for App {
    fn point_motion_started(&mut self) {
        self.cursor_visibility.explicit_motion();
    }
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::TEXT
    }

    fn window_rows(&self) -> WindowRows {
        let (start, end) = self.content_range();
        WindowRows {
            point: self.cursor,
            top: self.frame_layout().content_top(self.top) as isize,
            start,
            end,
            height: self.viewport_height(),
        }
    }

    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved) {
        let top = self
            .frame_layout()
            .logical_top(rows.top.max(0) as usize, rows.point, moved);
        if self.cursor != rows.point {
            self.set_point_row(rows.point);
        }
        self.top = top;
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        &mut self.recenter
    }
}

impl CurrentLine for App {
    fn current_line_highlight(&mut self) -> &mut CurrentLineHighlight {
        &mut self.current_line_highlight
    }

    fn point_line(&self) -> usize {
        self.cursor
    }

    fn line_context(&self) -> LineContext {
        if self.viewport_preview.is_some() {
            LineContext::Standin
        } else if self.picker_rows.is_some() {
            LineContext::Picker
        } else if self.frame_layout().companion.is_some() {
            LineContext::Companion
        } else if self.tree_only() {
            LineContext::Hidden
        } else {
            LineContext::Normal
        }
    }

    fn contents_searching(&self) -> bool {
        self.search().is_some() && self.picker_rows.is_none()
    }
}

impl motion::CursorWindow for App {
    fn point_validity(&self) -> Option<super::super::interaction_diagnostics::PointValidity> {
        Some(super::super::interaction_diagnostics::PointValidity {
            stored: self.point.is_some(),
            snapshot_matches: self.source_point().is_some(),
            in_projected_row: self.exact_point().is_some(),
            physical_origin: self
                .source_origin(self.cursor)
                .is_some_and(|origin| origin.source.resource.has_physical_origin()),
        })
    }

    fn underlying_point(&self) -> Option<cell_map::Hit> {
        self.source_point().map(|point| cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visibility_state(&mut self) -> Option<&mut cursor_visibility::CursorVisibility> {
        Some(&mut self.cursor_visibility)
    }
    fn project_anchor(&self, anchor: cell_map::Hit) -> cursor_visibility::Projection {
        use cursor_visibility::{ProjectedPoint, Projection};
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(anchor.byte, anchor.affinity)
        else {
            return Projection::Unavailable;
        };
        if self
            .view
            .row_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                &position,
            )
            .is_some()
        {
            return Projection::Visible { cell: None };
        }
        if let Some((twin, _)) = self.shown_twin(&position) {
            return Projection::Hidden {
                proxy: ProjectedPoint {
                    hit: cell_map::Hit {
                        byte: twin.byte(),
                        affinity: twin.affinity(),
                    },
                    cell: None,
                },
            };
        }
        self.view
            .nearest_visible_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                &position,
            )
            .map_or(Projection::Unavailable, |position| Projection::Hidden {
                proxy: ProjectedPoint {
                    hit: cell_map::Hit {
                        byte: position.byte(),
                        affinity: position.affinity(),
                    },
                    cell: None,
                },
            })
    }
    fn install_visibility_anchor(&mut self, hit: cell_map::Hit) {
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(hit.byte, hit.affinity)
        else {
            return;
        };
        let Some(row) = self.view.row_for_position(
            self.buffer.prepared_document(),
            self.source_byte_base,
            &position,
        ) else {
            return;
        };
        self.cursor = row;
        self.point = Some(position);
        self.keep_point_visible();
    }
    fn character_hit(&self) -> Option<cell_map::Hit> {
        if self.tree_visible || self.viewport_preview.is_some() || self.picker_rows.is_some() {
            return None;
        }
        let point = self.source_point()?;
        Some(cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visual_point(&self) -> Option<&motion::VisualPoint> {
        self.visual_point.as_ref()
    }
    fn unproven_content_row(&self) -> Option<usize> {
        let hidden =
            self.tree_visible || self.viewport_preview.is_some() || self.picker_rows.is_some();
        (!hidden && self.source_point().is_none()).then_some(self.cursor)
    }
    fn cell_point_valid(&self, point: &motion::VisualPoint) -> bool {
        let current = self.position_witness(point.witness.buffer, self.frame_layout());
        let Some(row) = point.content_row(&current) else {
            return false;
        };
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(point.target.hit.byte, point.target.hit.affinity)
        else {
            return false;
        };
        self.view.contains_position(
            self.buffer.prepared_document(),
            self.source_byte_base,
            row,
            &position,
        )
    }
    fn put_cell_point(&mut self, point: motion::VisualPoint) {
        if !self.cell_point_valid(&point) {
            return;
        }
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(point.target.hit.byte, point.target.hit.affinity)
        else {
            return;
        };
        let row = point.witness.top + point.target.row - point.witness.body.y;
        let (start, end) = self.content_range();
        if !(start..end).contains(&row) {
            return;
        }
        self.cursor = row;
        self.point = Some(position);
        self.keep_point_visible();
        self.visual_point = Some(point);
    }
    #[cfg(test)]
    fn character_point(&self) -> Option<(&str, usize)> {
        if self.tree_visible || self.viewport_preview.is_some() {
            return None;
        }
        Some((self.buffer.prepared_document(), self.source_point()?.byte()))
    }
    fn put_character_point(&mut self, byte: usize) {
        self.visual_point = None;
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(byte, crate::document::Affinity::Before)
        else {
            return;
        };
        let Some(row) = self.view.row_for_position(
            self.buffer.prepared_document(),
            self.source_byte_base,
            &position,
        ) else {
            return;
        };
        let (start, end) = self.content_range();
        if !(start..end).contains(&row) {
            return;
        }
        self.cursor = row;
        self.keep_point_visible();
        self.point = Some(position);
    }
}

/// Only the document mode interprets these opaque preview tokens.
struct MarkVisibilityBefore {
    revision: crate::document::PreparedRevision,
    folded: crate::folds::Folds,
    drawers: bool,
    narrowing: Option<usize>,
}
struct MarkVisibilityUndo {
    revision: crate::document::PreparedRevision,
    folds: crate::tui::fold_state::FoldUndo<crate::folds::Fold>,
    drawers: Option<(bool, bool)>,
    narrowing: Option<(Option<usize>, Option<usize>)>,
}

fn record_visibility_value<T: Copy + Eq>(record: &mut Option<(T, T)>, old: T, new: T) {
    if old != new {
        let change = record.get_or_insert((old, new));
        if change.1 != old {
            change.0 = old;
        }
        change.1 = new;
    }
}

impl buffer::LandOnMark for App {
    fn capture_mark_visibility(&mut self) -> Option<buffer::MarkVisibility> {
        self.refresh_buffer_state();
        Some(Box::new(MarkVisibilityBefore {
            revision: self.buffer.prepared_document().revision(),
            folded: self.folded.clone(),
            drawers: self.show_drawers,
            narrowing: self.narrowed_to,
        }))
    }
    fn record_mark_visibility(
        &mut self,
        before: buffer::MarkVisibility,
        record: &mut Option<buffer::MarkVisibility>,
    ) {
        let Ok(before) = before.downcast::<MarkVisibilityBefore>() else {
            return;
        };
        if before.revision != self.buffer.prepared_document().revision() {
            return;
        }
        self.synchronize_buffer_state();
        let undo = record.get_or_insert_with(|| {
            Box::new(MarkVisibilityUndo {
                revision: before.revision.clone(),
                folds: Default::default(),
                drawers: None,
                narrowing: None,
            })
        });
        let Some(undo) = undo.downcast_mut::<MarkVisibilityUndo>() else {
            return;
        };
        if undo.revision != before.revision {
            return;
        }
        undo.folds
            .record(&before.folded, &self.folded, self.source_byte_base);
        record_visibility_value(&mut undo.drawers, before.drawers, self.show_drawers);
        record_visibility_value(&mut undo.narrowing, before.narrowing, self.narrowed_to);
    }
    fn undo_mark_visibility(&mut self, undo: buffer::MarkVisibility) {
        let Ok(mut undo) = undo.downcast::<MarkVisibilityUndo>() else {
            return;
        };
        if undo.revision != self.buffer.prepared_document().revision() {
            return;
        }
        self.refresh_buffer_state();
        let before = self.folded.clone();
        undo.folds.undo(&mut self.folded, self.source_byte_base);
        let folded = self.folded.clone();
        let drawers = undo
            .drawers
            .filter(|(_, produced)| self.show_drawers == *produced);
        if let Some((old, _)) = drawers {
            // The ordinary drawer switch opens drawer folds. Put back the
            // reconciled folds afterwards, including edits from peer windows.
            self.set_show_drawers(old);
            self.folded = folded;
        }
        let narrowing = undo
            .narrowing
            .filter(|(_, produced)| self.narrowed_to == *produced);
        if let Some((old, _)) = narrowing {
            self.narrowed_to = old;
            self.update_narrow_range();
        }
        if self.folded != before || drawers.is_some() || narrowing.is_some() {
            self.reflow(self.width, self.height);
        }
    }
    fn land_on_mark(&mut self, mark: &FileMark) -> bool {
        if self.land_document_mark(mark, buffer::MarkLanding::Jump) {
            self.place_jump();
            true
        } else {
            false
        }
    }
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.land_document_mark(mark, buffer::MarkLanding::Restore)
    }
}

impl App {
    fn land_document_mark(&mut self, mark: &FileMark, intent: buffer::MarkLanding) -> bool {
        let focused = self.tree_visible;
        self.buffer.marks().push(mark.mark.clone());
        let restored = self.pop_mark_with_intent(intent);
        self.tree_visible = focused;
        if !restored {
            // `pop_mark` keeps a mark it could not reach.
            self.buffer.marks().pop();
        }
        restored
    }
}

impl buffer::BufferMarks for App {
    fn own_marks(&self) -> Vec<Mark> {
        self.buffer.marks().snapshot()
    }

    fn clear_marks(&mut self) {
        self.buffer.marks().clear();
    }
}

/// Rows before the first row that maps to a source line. With a title row
/// these stand for the top of the document.
pub(in crate::tui) fn leading_unmapped_rows(lines: &[Option<usize>]) -> usize {
    lines.iter().take_while(|line| line.is_none()).count()
}

/// The source line and the visual row within it for a mark at `row`. The
/// first `leading` unmapped rows (the title row) count as the first visual
/// rows of line 1, so rows that render line 1 follow them in numbering and
/// every row keeps a distinct mark.
pub(in crate::tui) fn mark_line_and_visual_row(
    lines: &[Option<usize>],
    row: usize,
    leading: usize,
) -> Option<(usize, usize)> {
    if row < leading {
        return Some((1, row));
    }
    let line = lines.get(row).copied().flatten()?;
    let mut visual_row = (0..row)
        .rev()
        .take_while(|index| lines[*index] == Some(line))
        .count();
    if line == 1 && row - visual_row == leading {
        visual_row += leading;
    }
    Some((line, visual_row))
}

#[cfg(test)]
mod tests;
