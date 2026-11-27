//! Window point, exact mark correspondence and physical origin adapters.
//! Shared movement and mark commands retain their existing behavior owners.

use super::App;
use crate::position::{Origin, SnapshotPosition};
#[cfg(feature = "ext")]
use crate::source_outline::OutlineLevels;
use crate::tui::buffer_store::BufferId;
use crate::tui::cell_map::Witness;
use crate::tui::fold_state::FoldUndo;
use crate::tui::mark_ring::MarkRing;
use crate::tui::outline_tree::TreeSearchOwner;
use crate::tui::window::FrameLayout;
use crate::tui::{
    CurrentLine, CurrentLineHighlight, FileMark, LineContext, Mark, MotionOptions, Moved,
    OutlineMotion, PointMotion, RecenterCycle, WindowRows, buffer, cell_map, cursor_visibility,
    motion,
};
use crate::{
    document::prepared_text::{PreparedPosition, PreparedRevision},
    position::Affinity,
};
use std::ops::Range;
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
                Some(heading.offset + self.source_byte_base()),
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

    /// The mark for `row`: its source line, or for a row without one (such
    /// as a generated metadata row) the exact position at its start.
    pub(in crate::tui) fn mark_at(&self, row: usize, top: usize) -> Option<Mark> {
        let screen_offset = row.saturating_sub(top);
        if let Some((source_line, visual_row)) =
            mark_line_and_visual_row(&self.view.source_lines, row)
        {
            return self.mark_for_line(source_line, visual_row, screen_offset);
        }
        let position = self.view.row_boundary_position(
            self.buffer.prepared_document(),
            self.source_byte_base(),
            row,
            false,
        )?;
        self.mark_for_position(&position, 0, screen_offset)
    }

    /// An exact mark for `position`, with the line and column its origin
    /// names.
    fn mark_for_position(
        &self,
        position: &PreparedPosition,
        visual_row: usize,
        screen_offset: usize,
    ) -> Option<Mark> {
        let (line, column) = self.buffer_line_column(position.byte())?;
        let local_line = line.checked_sub(self.source_line_base)?;
        // A trailing newline has an EOF line without a painted source row.
        let mark_line = if position.byte() == self.buffer.prepared_document().body_range().end {
            local_line.min(self.facts.source_line_offsets.len())
        } else {
            local_line
        };
        let mut exact = self.mark_for_line(mark_line, visual_row, screen_offset)?;
        exact.source_line = line;
        exact.source_column = column;
        // Generated rows are front matter, whichever drawer line they copy.
        if self.buffer.prepared_document().body_byte(position.byte()) != position.byte() {
            exact.heading_offset = None;
            exact.line_in_heading = 0;
        }
        exact.exact = Some(SnapshotPosition::Prepared(position.clone()));
        Some(exact)
    }

    pub(in crate::tui) fn current_mark(&self) -> Option<Mark> {
        if let Some(preview) = &self.viewport_preview {
            if let Some(point) = &preview.point {
                return self.mark_for_position(point, 0, preview.screen_offset());
            }
            let source_line = preview.source_line()?;
            let visual_row = mark_line_and_visual_row(&preview.source_lines, preview.cursor)
                .filter(|(line, _)| *line == source_line)
                .map_or_default(|(_, visual_row)| visual_row);
            return self.mark_for_line(source_line, visual_row, preview.screen_offset());
        }
        let mark = self.mark_at(self.cursor, self.top)?;
        if let Some(position) = self.source_point() {
            return self
                .mark_for_position(position, mark.visual_row, mark.screen_offset)
                .or_else(|| {
                    (position.byte() == 0).then(|| {
                        let mut mark = mark;
                        mark.exact = Some(SnapshotPosition::Prepared(position.clone()));
                        mark
                    })
                });
        }
        Some(mark)
    }

    /// Where hidden raw text that a generated row repeats (a card's title
    /// line or drawer with `d` off) shows: the same place in that row, and
    /// the row. Point keeps the raw position; the hidden-point proxy and
    /// line landings show it here.
    pub(in crate::tui) fn shown_twin(
        &self,
        position: &PreparedPosition,
    ) -> Option<(PreparedPosition, usize)> {
        let document = self.buffer.prepared_document();
        let twin = document.generated_twin(position)?;
        let row = self
            .view
            .row_for_position(document, self.source_byte_base(), &twin)?;
        Some((twin, row))
    }

    pub(in crate::tui) fn source_point(&self) -> Option<&PreparedPosition> {
        self.point
            .as_ref()
            .filter(|position| position.revision() == &self.buffer.prepared_document().revision())
    }

    pub(in crate::tui) fn exact_point(&self) -> Option<&PreparedPosition> {
        let position = self.source_point()?;
        self.view
            .contains_position(
                self.buffer.prepared_document(),
                self.source_byte_base(),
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
            self.source_byte_base(),
            row,
            false,
        );
    }

    /// The buffer line and column of prepared `byte`
    /// ([`OutlineDocument::line_column`]), the coordinates a [`Mark`] keeps
    /// (window plan, =decision-buffer-text=). File coordinates come only from
    /// origins ([`Self::line_origin`], [`Self::editor_origin`]).
    fn buffer_line_column(&self, byte: usize) -> Option<(usize, usize)> {
        self.buffer
            .prepared_document()
            .line_column(byte, || Ok(()))
            .ok()
            .flatten()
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
            self.source_byte_base(),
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
            .and_then(SnapshotPosition::prepared)
            .filter(|position| position.revision() == &document.revision())
        {
            if let Some(row) =
                self.view
                    .row_for_position(document, self.source_byte_base(), position)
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
        let byte = document.prepared_range(byte..byte).start;
        let Some(position) = document.position(byte, Affinity::Before) else {
            return;
        };
        if let Some(row) = self
            .view
            .row_for_position(document, self.source_byte_base(), &position)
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
            .and_then(|offset| offset.checked_sub(self.source_byte_base()))
            && let Ok(index) = self
                .outline
                .binary_search_by_key(&offset, |item| item.offset)
        {
            let heading_line = self
                .facts
                .source_line_offsets
                .partition_point(|start| *start <= offset);
            if let Some(line) = heading_line.checked_add(mark.line_in_heading)
                && let Some(&line_offset) =
                    self.facts.source_line_offsets.get(line.saturating_sub(1))
                && self
                    .outline
                    .get(index + 1)
                    .is_none_or(|next| line_offset < next.offset)
            {
                return Some(line);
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
            .and_then(SnapshotPosition::prepared)
            .filter(|position| {
                position.revision() == &self.buffer.prepared_document().revision()
                    && position.byte() == self.buffer.prepared_document().body_range().end
            })
            .map(|_| self.facts.source_line_offsets.len())
    }

    pub(in crate::tui) fn row_for_mark(&self, mark: &Mark) -> Option<usize> {
        self.mark_row(mark).map(|found| found.row)
    }

    /// Point on `mark` at `found`, its [`Self::mark_row`]: what
    /// [`Self::set_point_row`] then [`Self::retain_exact_mark`] leave. A mark
    /// whose exact position of this revision placed the row keeps that
    /// position as point without mapping it to its row again.
    pub(in crate::tui) fn place_point_on_mark(&mut self, mark: &Mark, found: MarkRow) {
        if found.exact
            && let Some(position) = mark.exact.as_ref().and_then(SnapshotPosition::prepared)
        {
            self.visual_point = None;
            self.cursor = found.row;
            self.point = Some(position.clone());
            return;
        }
        self.set_point_row(found.row);
        self.retain_exact_mark(mark);
    }

    /// The row `mark` lands on, as [`Self::row_for_mark`] finds it.
    pub(in crate::tui) fn mark_row(&self, mark: &Mark) -> Option<MarkRow> {
        let document = self.buffer.prepared_document();
        if let Some(position) = mark.exact.as_ref().and_then(SnapshotPosition::prepared)
            && let Some(row) =
                self.view
                    .row_for_position(document, self.source_byte_base(), position)
        {
            return Some(MarkRow {
                row,
                exact: position.revision() == &document.revision(),
            });
        }
        let local_line = self.local_line_for_mark(mark)?;
        let target_offset = self.facts.source_line_offsets[local_line - 1];
        let heading_index = self
            .view
            .headings
            .partition_point(|heading| heading.offset <= target_offset);
        let first_possible_row = heading_index
            .checked_sub(1)
            .map_or_default(|index| self.view.headings[index].row);
        let mut row = (first_possible_row..self.view.source_lines.len())
            .find(|row| self.view.row_contains_line(*row, local_line))?;
        for _ in 0..mark.visual_row {
            if !self.view.row_contains_line(row + 1, local_line) {
                break;
            }
            row += 1;
        }
        Some(MarkRow { row, exact: false })
    }

    pub(in crate::tui) fn source_origin(&self, row: usize) -> Option<Origin> {
        if row == self.cursor
            && self.viewport_preview.is_none()
            && let Some(position) = self.exact_point()
        {
            return self.buffer.prepared_document().resolve_position(position);
        }
        self.line_origin(self.mark_at(row, self.top)?.source_line)
    }

    /// Where buffer `line` starts in the file its text came from, through
    /// the start's [`PreparedPosition::origin`](PreparedPosition::origin):
    /// copied text names its file line at column 1, an anchored start its
    /// anchor.
    fn line_origin(&self, line: usize) -> Option<Origin> {
        let document = self.buffer.prepared_document();
        let start = *document
            .facts()
            .source_line_offsets
            .get(line.checked_sub(1)?)?;
        document
            .position(
                document.prepared_range(start..start).start,
                Affinity::Before,
            )?
            .origin()
    }

    /// The file position editor handoff opens: the origin of point, or of
    /// a viewport preview's own point, else the start of the shown line.
    pub(in crate::tui) fn editor_origin(&self) -> Option<Origin> {
        let point = match &self.viewport_preview {
            Some(preview) => preview.point.as_ref(),
            None => self.source_point(),
        };
        if let Some(position) = point {
            return self.buffer.prepared_document().resolve_position(position);
        }
        self.line_origin(self.current_mark()?.source_line)
    }
}

impl buffer::CommandEffects for App {
    fn command_region_text(
        &mut self,
        range: Range<usize>,
        visible: bool,
    ) -> Result<String, String> {
        self.region_text(range, visible)
    }

    fn region_marks(&self) -> Option<&MarkRing<Mark>> {
        self.entries.is_none().then(|| self.buffer.marks())
    }
    #[cfg(all(feature = "ext", test))]
    fn command_fold_keys(&self) -> Vec<usize> {
        let mut keys: Vec<_> = self
            .reload_fold_snapshot()
            .0
            .iter()
            .map(|(key, _)| key)
            .collect();
        keys.sort_unstable();
        keys
    }
    #[cfg(feature = "ext")]
    fn command_outline_generation(&self) -> u64 {
        self.outline_generation
    }
    #[cfg(feature = "ext")]
    fn command_witness(&self, buffer: BufferId) -> Option<cell_map::Witness> {
        Some(self.position_witness(buffer, self.frame_layout()))
    }
    fn command_source(&self) -> Option<(&str, usize, bool)> {
        let point = self.source_point()?;
        Some((
            self.buffer.prepared_document().position_text(),
            point.byte(),
            point.affinity() == Affinity::After,
        ))
    }
    fn command_accessible_range(&self) -> Option<Range<usize>> {
        let range = self.narrowed_source_range();
        let start = if self.narrowed_to.is_none()
            && self
                .buffer
                .prepared_document()
                .starts_at_body(self.source_byte_base())
        {
            0
        } else {
            self.source_byte_base() + range.start
        };
        Some(start..self.source_byte_base() + range.end)
    }
    fn command_accepts_byte(&self, byte: usize) -> bool {
        self.buffer
            .prepared_document()
            .position(byte, Affinity::Before)
            .is_some()
            && self
                .command_accessible_range()
                .is_some_and(|range| range.start <= byte && byte <= range.end)
    }
    #[cfg(feature = "ext")]
    fn command_input(
        &self,
        ticket: u64,
        prefix: i32,
    ) -> Result<buffer::CommandInput, &'static str> {
        use crate::ext::command::{NODE_LIMIT, Node, Snapshot, TEXT_LIMIT};
        let point = self
            .source_point()
            .ok_or("No source point for extension command")?;
        let document = self.buffer.prepared_document().whole();
        if document.position_text().len() > TEXT_LIMIT || self.outline.len() > NODE_LIMIT {
            return Err("Extension command snapshot exceeds its bound");
        }
        let byte = point.byte() as u32;
        let after = point.affinity() == Affinity::After;
        let outline = self.outline.clone();
        let generation = self.outline_generation;
        let base = self.source_byte_base();
        Ok(Box::new(move |permit| {
            permit.check()?;
            let mut nodes = Vec::new();
            nodes
                .try_reserve_exact(outline.len())
                .map_err(|_| "Outline snapshot allocation refused")?;
            for (index, item) in outline.iter().enumerate() {
                permit.check()?;
                let end = outline
                    .get(outline.subtree_end(index))
                    .map_or(document.body_range().end, |next| next.offset + base);
                nodes.push(Node {
                    start: (item.offset + base) as u32,
                    end: end as u32,
                    depth: item.level.saturating_sub(1) as u32,
                });
            }
            let snapshot = Snapshot {
                window: ticket,
                buffer: ticket,
                generation: ticket,
                outline_generation: generation,
                byte,
                after,
                prefix,
                text: Vec::new(),
                nodes,
            };
            snapshot.with_text(document.position_text().as_bytes())
        }))
    }
    fn command_mark(&self) -> Option<Mark> {
        self.current_mark()
    }
    fn command_move(&mut self, byte: usize, after: bool) {
        let affinity = if after {
            Affinity::After
        } else {
            Affinity::Before
        };
        let Some(position) = self.buffer.prepared_document().position(byte, affinity) else {
            return;
        };
        let offset = self.cursor.saturating_sub(self.top);
        let Some(mut mark) = self.mark_for_position(&position, 0, offset).or_else(|| {
            (byte == 0)
                .then(|| {
                    self.view.nearest_visible_position(
                        self.buffer.prepared_document(),
                        self.source_byte_base(),
                        &position,
                    )
                })
                .flatten()
                .and_then(|shown| self.mark_for_position(&shown, 0, offset))
        }) else {
            return;
        };
        mark.exact = Some(SnapshotPosition::Prepared(position));
        // A jump landing in this buffer, as `land_on_mark` makes, without
        // building a file mark the document landing never reads.
        if self.land_document_mark(mark, buffer::MarkLanding::Jump) {
            self.place_jump();
        }
    }
    fn command_folds(&mut self, assignments: &[pere_core::command_effect::FoldAssignment]) {
        crate::tui::cursor_dispatch::capture_projection(self);
        let mut folded = self.folded.clone();
        for assignment in assignments {
            let key = self.outline[assignment.node as usize].offset;
            if assignment.folded {
                folded.insert(key);
            } else {
                folded.remove(&key);
            }
        }
        self.apply_folds(folded, crate::tui::FoldLanding::Heading);
    }
    #[cfg(feature = "ext")]
    fn command_stage(
        &mut self,
        effects: std::sync::Arc<pere_core::command_effect::Effects>,
    ) -> Option<crate::tui::preparation::StageSlot> {
        Some(crate::tui::preparation::stage_command_transaction(
            self, effects,
        ))
    }
    #[cfg(feature = "ext")]
    fn command_poll_stage(
        &mut self,
        stage: &mut Option<crate::tui::preparation::StageSlot>,
    ) -> crate::tui::preparation::StageStep {
        crate::tui::preparation::advance_stage(stage, self)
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

    fn row_has_position(&self, row: usize) -> bool {
        self.view
            .row_boundary_position(
                self.buffer.prepared_document(),
                self.source_byte_base(),
                row,
                false,
            )
            .is_some()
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
    fn position_witness(&self, buffer: BufferId, layout: FrameLayout) -> Option<Witness> {
        Some(App::position_witness(self, buffer, layout))
    }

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
                self.source_byte_base(),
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
                self.source_byte_base(),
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
            self.source_byte_base(),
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
            self.source_byte_base(),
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
        Some((
            self.buffer.prepared_document().position_text(),
            self.source_point()?.byte(),
        ))
    }
    fn paragraph_body_byte(&self, forward: bool) -> Option<Option<usize>> {
        let document = self.buffer.prepared_document();
        let region = document.generated()?;
        if !region.contains(self.source_point()?.byte()) {
            return None;
        }
        if !forward {
            return Some(None);
        }
        let (_, end) = self.content_range();
        let row = self.view.meta_rows;
        Some(
            (row > self.cursor && row < end)
                .then(|| {
                    self.view
                        .row_boundary_position(document, self.source_byte_base(), row, false)
                })
                .flatten()
                .or_else(|| {
                    let start = document.position(document.body_range().start, Affinity::Before)?;
                    self.view.nearest_visible_position_in(
                        document,
                        self.source_byte_base(),
                        &start,
                        document.body_range(),
                    )
                })
                .map(|position| position.byte()),
        )
    }
    fn paragraph_lines(&self) -> &'static dyn pere_core::mode::ParagraphLines {
        crate::mode::ModeCapabilities::paragraph_lines(self.buffer.major_mode())
    }
    fn buffer_text(&self) -> Option<&str> {
        if self.tree_visible || self.viewport_preview.is_some() || self.picker_rows.is_some() {
            return None;
        }
        Some(self.buffer.prepared_document().position_text())
    }
    fn put_character_point(&mut self, byte: usize) {
        self.visual_point = None;
        let Some(position) = self
            .buffer
            .prepared_document()
            .position(byte, Affinity::Before)
        else {
            return;
        };
        let Some(row) = self.view.row_for_position(
            self.buffer.prepared_document(),
            self.source_byte_base(),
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
    revision: PreparedRevision,
    folded: crate::folds::Folds,
    drawers: bool,
    narrowing: Option<usize>,
}
struct MarkVisibilityUndo {
    revision: PreparedRevision,
    folds: FoldUndo,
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
    fn land_local_mark(&mut self, mark: &Mark) -> bool {
        self.land_at_mark(mark, buffer::MarkLanding::Jump)
    }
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
            .record(&before.folded, &self.folded, self.source_byte_base());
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
        let base = self.source_byte_base();
        undo.folds.undo(&mut self.folded, base);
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
        if self.land_document_mark(mark.mark.clone(), buffer::MarkLanding::Jump) {
            self.place_jump();
            true
        } else {
            false
        }
    }
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.land_document_mark(mark.mark.clone(), buffer::MarkLanding::Restore)
    }
}

impl App {
    fn land_document_mark(&mut self, mark: Mark, intent: buffer::MarkLanding) -> bool {
        let focused = self.tree_visible;
        let restored = self.land_at_mark(&mark, intent);
        self.tree_visible = focused;
        restored
    }
}

impl buffer::BufferMarks for App {}

/// The row a mark lands on ([`App::mark_row`]), and whether the mark's exact
/// position of the current revision placed it there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct MarkRow {
    pub(in crate::tui) row: usize,
    exact: bool,
}

/// The source line `row` renders and the visual row within it.
pub(in crate::tui) fn mark_line_and_visual_row(
    lines: &[Option<usize>],
    row: usize,
) -> Option<(usize, usize)> {
    let line = lines.get(row).copied().flatten()?;
    let visual_row = (0..row)
        .rev()
        .take_while(|index| lines[*index] == Some(line))
        .count();
    Some((line, visual_row))
}

/// The source line `row` sits under: its own, else the nearest one above
/// it, else `first`, the line the rows start at. A row without a line of
/// its own (a generated metadata row, a table border) belongs to the text
/// before it. `None` past the last row.
pub(in crate::tui) fn line_at_or_above(
    lines: &[Option<usize>],
    row: usize,
    first: usize,
) -> Option<usize> {
    let rows = lines.get(..=row)?;
    Some(rows.iter().rev().find_map(|line| *line).unwrap_or(first))
}

#[cfg(test)]
mod tests;

impl App {
    pub(in crate::tui) fn land_at_mark(
        &mut self,
        mark: &Mark,
        intent: buffer::MarkLanding,
    ) -> bool {
        let Some(local_line) = self.local_line_for_mark(mark) else {
            return false;
        };
        self.cursor_visibility.explicit_motion();
        self.set_tree_only(false);
        self.set_tree_search(None);
        self.set_search(None);
        self.viewport_preview = None;
        // Each fold or drawer change may move rows, so the row is found
        // again only after one.
        // A narrowed end belongs to the next row or has no painted row.
        // Reveal its last accessible line before anchoring the exact boundary.
        let narrowed_end = self.narrowed_to.is_some()
            && mark
                .exact
                .as_ref()
                .and_then(SnapshotPosition::prepared)
                .is_some_and(|position| {
                    position.revision() == &self.buffer.prepared_document().revision()
                        && position.byte()
                            == self.source_byte_base() + self.narrowed_source_range().end
                });
        // Generated text starts with a non-painted separator. Keep that exact
        // accessible boundary on its first row rather than revealing raw drawers.
        let generated_start = self.source_byte_base() > 0
            && self
                .buffer
                .prepared_document()
                .starts_at_body(self.source_byte_base())
            && mark
                .exact
                .as_ref()
                .and_then(SnapshotPosition::prepared)
                .is_some_and(|position| position.byte() == 0);
        let mut found = if generated_start {
            let (start, end) = self.content_range();
            (start..end)
                .find(|&row| self.row_has_position(row))
                .map(|row| MarkRow { row, exact: true })
        } else if narrowed_end {
            let end = self.narrowed_source_range().end;
            let last_line = self
                .facts
                .source_line_offsets
                .partition_point(|&start| start < end);
            if last_line > 0 {
                self.reveal_mark_ancestors(last_line);
            }
            let (start, end) = self.content_range();
            (start..end)
                .rev()
                .find(|&row| self.row_has_position(row))
                .map(|row| MarkRow { row, exact: true })
        } else {
            None
        };
        if found.is_none() && intent == buffer::MarkLanding::Restore {
            found = self.mark_row(mark);
        }
        if found.is_none() {
            self.reveal_mark_ancestors(local_line);
            found = self.mark_row(mark);
        }
        if found.is_none() && !self.show_drawers {
            self.set_show_drawers(true);
            self.reveal_mark_ancestors(local_line);
            found = self.mark_row(mark);
        }
        // Trailing blank lines can leave EOF without a painted source row.
        // Only fall back after revealing its ancestors, so a folded last
        // heading cannot hide the mark's content.
        if found.is_none()
            && self.narrowed_to.is_none()
            && mark
                .exact
                .as_ref()
                .and_then(SnapshotPosition::prepared)
                .is_some_and(|position| {
                    position.revision() == &self.buffer.prepared_document().revision()
                        && position.byte() == self.source_byte_base() + self.source.len()
                })
        {
            let (start, end) = self.content_range();
            found = (start..end)
                .rev()
                .find(|&row| self.row_has_position(row))
                .map(|row| MarkRow { row, exact: true });
        }
        if let Some(found) = found {
            // A reveal reflow captures the old point; this jump supersedes it.
            self.cursor_visibility.explicit_motion();
            let row = found.row;
            let (start, end) = self.content_range();
            if row < start || row >= end {
                self.widen_content();
            }
            self.place_point_on_mark(mark, found);
            self.top = self.clamp_top(
                row.saturating_sub(
                    mark.screen_offset
                        .min(self.viewport_height().saturating_sub(1)),
                ),
            );
            return true;
        }
        false
    }
}
