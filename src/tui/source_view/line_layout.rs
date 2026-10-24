//! Window-local horizontal viewport over the shared literal projection.
//! Prepared slices carry their own source proof; painting never invents offsets.
use super::*;

pub(super) struct StyledLine {
    line: usize,
    width: usize,
    wrapped: bool,
    options: super::super::line_layout::WrapOptions,
    epoch: usize,
    prepared: buffer::LiteralLine,
}

pub(super) struct HorizontalRow {
    line: usize,
    offset: usize,
    width: usize,
    version: u64,
    row: buffer::LiteralRow,
}

/// The slice `prepare_horizontal_row` left for `line` at `visible_row`. A
/// free function over the ring, so painting can borrow it beside other fields.
pub(super) fn horizontal_row(
    rows: &[Option<HorizontalRow>],
    visible_row: usize,
    line: usize,
) -> Option<&buffer::LiteralRow> {
    rows.get(visible_row % rows.len().max(1))?
        .as_ref()
        .filter(|cached| cached.line == line)
        .map(|cached| &cached.row)
}

impl SourceView {
    pub(super) fn literal_style_ready(&self, line: usize) -> bool {
        let index = line - 1;
        self.literal_lines.is_empty()
            || self.literal_styled.get(index).copied().unwrap_or(false)
            || self
                .cache
                .get(&(index / CHUNK))
                .and_then(|rows| rows.get(index % CHUNK))
                .is_none_or(|row| row.len() <= 64 * 1024)
    }

    pub(super) fn prepare_visible_large_styles(&mut self) {
        if self.literal_lines.is_empty()
            || self.projection_job.is_some()
            || !self.highlighting
            || self.tree_only()
        {
            return;
        }
        let first = self.frame_layout().content_top(self.top);
        let end = (first + self.viewport()).min(self.visible.len);
        if let Some(line) = self
            .literal_style_line
            .filter(|_| self.literal_style_job.is_some())
        {
            if !(first..end).any(|row| self.visible.line_at(row) == Some(line)) {
                self.literal_style_job = None;
                self.literal_style_line = None;
            }
        }
        if self.literal_style_job.is_some() {
            return;
        }
        let mut previous = None;
        for row in first..end {
            let Some(line) = self.visible.line_at(row) else {
                break;
            };
            if previous == Some(line) {
                continue;
            }
            previous = Some(line);
            if self.row_styled(line) && !self.literal_style_ready(line) {
                self.prepare_large_literal_style(line);
                break;
            }
        }
    }

    pub(super) fn prepare_large_literal_style(&mut self, line: usize) {
        if self.literal_style_job.is_some() {
            return;
        }
        let index = line - 1;
        let Some(rows) = self.cache.get(&(index / CHUNK)).cloned() else {
            return;
        };
        let raw = self.buffer.resource.clone();
        let display = self.buffer.source.clone();
        let start = self.buffer.line_starts[index];
        let end = self
            .buffer
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(display.len());
        let links = self.comment_links.get(&line).cloned();
        let width = self.projection_width;
        let wrapped = self.projection_wrapped;
        let options = self.projection_options;
        let epoch = self.highlight_epoch;
        self.literal_style_line = Some(line);
        self.literal_style_job = Some(WorkerJob::spawn("Source line styling", move |permit| {
            let Some(styled) = rows.get(index % CHUNK) else {
                return Err("Missing source styling row".to_owned());
            };
            permit.check()?;
            let styled = links
                .as_ref()
                .map_or_else(|| styled.clone(), |links| links.style(styled));
            // Invalid raw UTF-8 has no cursor authority, but its sanitized
            // display remains viewable, as in initial literal preparation.
            let raw = raw
                .text()
                .ok()
                .and_then(|text| text.get(start..end))
                .unwrap_or("");
            let display = display
                .text()
                .map_err(|error| error.to_string())?
                .get(start..end)
                .ok_or("Source display range changed")?;
            let source = buffer::LiteralSource {
                raw,
                display,
                hidden: links
                    .as_ref()
                    .map_or(&[][..], |links| links.hidden.as_slice()),
            };
            let prepared = buffer::LiteralProjector::new(width, options, wrapped)
                .project_source_checked(&styled, source, || permit.check())?;
            Ok(StyledLine {
                line,
                width,
                wrapped,
                options,
                epoch,
                prepared,
            })
        }));
    }

    pub(super) fn poll_literal_style(&mut self) -> bool {
        let Some(result) = self.literal_style_job.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        crate::event_trace::record_work(
            crate::event_trace::WorkKind::Collected,
            crate::wake::SOURCE_RESULTS,
        );
        self.literal_style_job = None;
        self.literal_style_line = None;
        let Ok(result) = result else {
            return false;
        };
        if result.width != self.projection_width
            || result.wrapped != self.projection_wrapped
            || result.options != self.projection_options
            || result.epoch != self.highlight_epoch
        {
            return false;
        }
        let index = result.line - 1;
        if self
            .literal_lines
            .get(index)
            .is_none_or(|line| line.rows.len() != result.prepared.rows.len())
        {
            return false;
        }
        let first = self.frame_layout().content_top(self.top);
        let end = (first + self.viewport()).min(self.visible.len);
        if (first..end).any(|row| self.visible.line_at(row) == Some(result.line)) {
            self.paint_changed();
        } else {
            self.viewport_readiness.invalidate();
        }
        self.literal_lines.set(index, result.prepared);
        self.literal_styled[index] = true;
        self.literal_versions[index] = self.literal_versions[index].wrapping_add(1);
        true
    }

    pub(super) fn truncated(&self) -> bool {
        self.buffer.major_mode.row_projection().configurable_wrap() && !self.projection_wrapped
    }

    fn set_horizontal_offset(&mut self, offset: usize) {
        if self.horizontal_offset != offset {
            self.horizontal_offset = offset;
            self.projection_generation = self.projection_generation.wrapping_add(1);
            self.clear_hover();
        }
    }

    /// Sizes the truncated-row slice ring for a body of `rows` rows. The
    /// ring is indexed by visible row modulo its length, two windows deep,
    /// so a vertical scroll of less than a window finds every row that stays
    /// on screen and scrolling back finds the rows that just left it. Each
    /// entry's key still decides whether its slice is current.
    pub(super) fn size_horizontal_rows(&mut self, rows: usize) {
        let slots = rows.max(1) * 2;
        if self.horizontal_rows.len() != slots {
            self.horizontal_rows.clear();
            self.horizontal_rows.resize_with(slots, || None);
        }
    }

    pub(super) fn prepare_horizontal_row(&mut self, visible_row: usize, line: usize, width: usize) {
        if self.horizontal_rows.is_empty() {
            return;
        }
        let slot = visible_row % self.horizontal_rows.len();
        let offset = self.horizontal_offset;
        let Some(projected) = self.literal_lines.get(line - 1) else {
            self.horizontal_rows[slot] = None;
            return;
        };
        let version = self.literal_versions[line - 1];
        if self.horizontal_rows[slot].as_ref().is_some_and(|cached| {
            cached.line == line
                && cached.offset == offset
                && cached.width == width
                && cached.version == version
        }) {
            return;
        }
        let row = projected.slice_columns(offset, width);
        self.horizontal_rows[slot] = Some(HorizontalRow {
            line,
            offset,
            width,
            version,
            row,
        });
    }

    pub(super) fn reveal_horizontal_point(&mut self, width: usize) {
        if !self.truncated() {
            return;
        }
        let hit = super::super::motion::CursorWindow::underlying_point(self);
        if self.horizontal_hold.is_some() && self.horizontal_hold == hit {
            return;
        }
        self.horizontal_hold = None;
        let Some(hit) = hit else {
            return;
        };
        let Some(start) = self.buffer.line_starts.get(self.point.saturating_sub(1)) else {
            return;
        };
        let Some(line) = self.literal_lines.get(self.point.saturating_sub(1)) else {
            return;
        };
        let Some(column) = line.column_for_raw_byte(hit.byte.saturating_sub(*start), hit.affinity)
        else {
            return;
        };
        let available = width.saturating_sub(2).max(1);
        let right = self.horizontal_offset.saturating_add(available);
        // A complete line has no right overflow indicator. Its proved EOL may
        // use that final body cell, including after a two-cell final glyph.
        let right_eol = column == right && column == line.display_columns();
        if column < self.horizontal_offset {
            self.set_horizontal_offset(column.saturating_sub(available / 3));
        } else if column >= right && !right_eol {
            self.set_horizontal_offset(column.saturating_sub(available.saturating_sub(1)));
        }
    }

    pub(super) fn reveal_horizontal_row_edge_at(
        &mut self,
        stop: &super::super::cursor_motion::OwnedStop,
        end: bool,
    ) -> bool {
        if !self.truncated() || stop.witness.body.width < 4 {
            return false;
        }
        let Some(physical) = stop
            .target
            .row
            .checked_sub(stop.witness.body.y)
            .and_then(|row| self.visible.line_at(stop.witness.top + row))
        else {
            return false;
        };
        let Some(line) = self.literal_lines.get(physical - 1) else {
            return false;
        };
        let next = if end {
            // A complete final slice has no ellipsis. Its proved EOL uses
            // that last body cell, preserving a two-cell final glyph even at
            // the narrowest four-cell body width.
            line.display_columns()
                .saturating_sub(stop.witness.body.width - 2)
        } else {
            0
        };
        if self.horizontal_offset == next {
            return false;
        }
        self.horizontal_hold = super::super::motion::CursorWindow::underlying_point(self);
        self.set_horizontal_offset(next);
        true
    }

    pub(super) fn reveal_horizontal_neighbor_at(
        &mut self,
        stop: &super::super::cursor_motion::OwnedStop,
        forward: bool,
    ) -> Option<isize> {
        if !self.truncated() || stop.witness.body.width < 4 {
            return None;
        }
        let physical = self
            .visible
            .line_at(stop.witness.top + stop.target.row.checked_sub(stop.witness.body.y)?)?;
        let line = self.literal_lines.get(physical - 1)?;
        let local = stop.target.column.saturating_sub(stop.witness.body.x + 1);
        let column = self.horizontal_offset.saturating_add(local);
        let available = stop.witness.body.width.saturating_sub(2);
        let old = self.horizontal_offset;
        let next = if forward {
            if column >= line.display_columns() {
                let row = self.visible.row_of(physical)?;
                if old == 0 || row + 1 >= self.visible.len {
                    return None;
                }
                0
            } else if local.saturating_add(2) >= available {
                old.saturating_add((available / 2).max(1))
            } else {
                return None;
            }
        } else if column == 0 {
            let previous = self.visible.row_of(physical)?.checked_sub(1)?;
            let previous = self.visible.line_at(previous)?;
            self.literal_lines
                .get(previous - 1)?
                .display_columns()
                .saturating_sub(available.saturating_sub(1))
        } else if local <= 1 && old > 0 {
            old.saturating_sub((available / 2).max(1))
        } else {
            return None;
        };
        if old == next {
            return None;
        }
        self.horizontal_hold = super::super::motion::CursorWindow::underlying_point(self);
        self.set_horizontal_offset(next);
        Some(next as isize - old as isize)
    }
}

impl super::super::line_wrap::LineWrapOwner for SourceView {
    fn line_wrap_settings(&self) -> &super::super::line_wrap::Settings {
        &self.buffer.line_wrap
    }
    fn line_wrap_settings_mut(&mut self) -> &mut super::super::line_wrap::Settings {
        &mut self.buffer.line_wrap
    }
    fn reconcile_line_wrap(&mut self) {
        self.projection_job = None;
        self.horizontal_hold = None;
        self.project_rows(self.frame_layout().rects.body.width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{
        line_wrap::{Defaults, LineWrapOwner, Style},
        motion::CursorWindow,
    };

    fn source(width: usize) -> SourceView {
        source_text(
            width,
            format!(
                "fn example() {{\n    let value = \"{}end\";\n}}\n",
                "word ".repeat(50)
            ),
        )
    }

    fn source_text(width: usize, text: String) -> SourceView {
        let link = FileLink {
            path: PathBuf::from("line-layout.rs"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
        let mut view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, width, 30, None, resource)
                .unwrap();
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        view
    }

    #[test]
    fn missing_horizontal_line_drops_the_reused_slice() {
        let mut view = source(54);
        view.buffer.line_wrap.toggle();
        view.reconcile_line_wrap();
        view.size_horizontal_rows(1);
        view.prepare_horizontal_row(0, 1, 52);
        assert!(horizontal_row(&view.horizontal_rows, 0, 1).is_some());
        // A sparse projection can lack a physical line at a reused ring slot.
        view.literal_lines = projection::ProjectionLines::default();
        view.prepare_horizontal_row(2, 2, 52);
        assert!(view.horizontal_rows[0].is_none());
    }

    #[test]
    fn shared_style_preserves_exact_point_and_reflows_each_window() {
        let mut left = source(100);
        left.put_character_point(180);
        let saved = left.current_mark().exact;
        let mut right = left.attached_view(54, 30);
        right.put_character_point(180);
        let mut canvas = Canvas::new(100, 30);
        left.draw(&mut canvas).unwrap();
        assert!(left.projection_wrapped);
        assert!(left.literal_lines[1]
            .rows
            .iter()
            .skip(1)
            .all(|row| row.indent == 6));
        assert!((0..30).any(|row| canvas.row_text(row).contains('↩')));
        assert!((0..30).any(|row| canvas.row_text(row).contains('↪')));
        left.buffer.line_wrap.toggle();
        left.reconcile_line_wrap();
        right.poll();
        assert!(!left.projection_wrapped && !right.projection_wrapped);
        left.draw(&mut canvas).unwrap();
        right.draw(&mut Canvas::new(54, 30)).unwrap();
        assert_eq!(left.current_mark().exact, saved);
        assert!(left.horizontal_offset > 0);
        assert!(right.horizontal_offset > left.horizontal_offset);
        let row = left.frame_layout().rects.body.y + 1;
        assert_eq!(
            crate::tui::current_line::cell_background(&canvas, row, 0),
            faces::LINE_TRUNCATION_GUTTER.bg
        );
        left.buffer.line_wrap.reset();
        left.reconcile_line_wrap();
        right.poll();
        assert!(left.projection_wrapped && right.projection_wrapped);
        assert_eq!(left.current_mark().exact, saved);
        assert_eq!(left.horizontal_offset, 0);
    }

    #[test]
    fn warm_wrapped_and_horizontal_slices_do_not_allocate() {
        for width in [100, 54] {
            let mut view = source(width);
            let mut canvas = Canvas::new(width, 30);
            for style in [Style::Indented, Style::Character, Style::Off] {
                view.configure_line_wrap(Defaults { style });
                view.put_character_point(180);
                for _ in 0..3 {
                    canvas.begin_frame(width, 30);
                    view.draw(&mut canvas).unwrap();
                }
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..16 {
                        canvas.begin_frame(width, 30);
                        view.draw(&mut canvas).unwrap();
                    }
                });
                assert_eq!(allocations, 0, "{width} {style:?}");
            }
            assert_truncated_scroll_steps_do_not_allocate(width);
        }
    }

    /// With wrapping off, a vertical scroll step reuses the horizontal
    /// slices of every line that stays on screen or was shown recently.
    fn assert_truncated_scroll_steps_do_not_allocate(width: usize) {
        use crate::tui::motion::PointMotion;
        let text: String = (0..200)
            .map(|line| format!("    let value_{line} = \"{}end\";\n", "word ".repeat(40)))
            .collect();
        let mut view = source_text(width, text);
        let mut canvas = Canvas::new(width, 30);
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.go_to(100);
        // Settle the full syntax cache first, as a warm window has it: until
        // then each scroll requests the missing chunks.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !view.fully_cached && std::time::Instant::now() < deadline {
            view.poll();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(view.fully_cached);
        let deltas = [1, 1, 3, 3, -1, -3, -3, -1, -4, 4];
        let step = |view: &mut SourceView, canvas: &mut Canvas, delta: isize| {
            view.scroll(delta);
            canvas.begin_frame(width, 30);
            view.draw(canvas).unwrap();
        };
        // Show every line the measured steps show, then measure each step.
        for delta in deltas {
            step(&mut view, &mut canvas, delta);
        }
        let top = view.top;
        for delta in deltas {
            let (_, allocations) =
                crate::alloc_count::count_allocations(|| step(&mut view, &mut canvas, delta));
            assert_eq!(allocations, 0, "{width} scroll by {delta}");
        }
        assert_eq!(view.top, top, "the steps return to their start");
        assert!(!view.projection_wrapped);
    }

    #[test]
    fn prepared_line_publication_only_invalidates_visible_paint() {
        for width in [100, 54] {
            for moved in [false, true] {
                let mut view = source_text(width, "// ordinary source row\n".repeat(400));
                view.wait_for_frame_fixture();
                view.literal_styled[0] = false;
                let version = view.literal_versions[0];
                view.prepare_large_literal_style(1);
                // Publication is deterministic; the normal adoption consumes it.
                view.literal_style_job.as_mut().unwrap().wait_ready();
                if moved {
                    view.top = 200;
                }
                let paint = view.paint_revision;
                assert!(view.first_viewport_ready());
                let computations = view.viewport_readiness.computations.get();
                assert!(view.poll_literal_style());
                assert_eq!(view.paint_revision, paint + u64::from(!moved));
                assert!(view.literal_styled[0], "offscreen preparation is installed");
                assert_eq!(view.literal_versions[0], version + 1);
                assert!(view.literal_style_job.is_none());
                assert!(view.literal_style_line.is_none());
                assert!(view.first_viewport_ready());
                assert_eq!(
                    view.viewport_readiness.computations.get(),
                    computations + 1,
                    "adoption still invalidates cached readiness"
                );
            }
        }
    }

    #[test]
    fn large_line_styling_holds_the_frame_until_prepared_rows_are_ready() {
        let text = format!(
            "fn example() {{ let text = \"{}\"; }}\n",
            "word ".repeat(20_000)
        );
        assert!(text.len() > 64 * 1024);
        let link = FileLink {
            path: PathBuf::from("large-style-readiness.rs"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
        let mut view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 20, None, resource)
                .unwrap();
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        assert!(view.first_viewport_ready());
        assert!(
            view.literal_styled[0],
            "initial readiness requires prepared syntax faces"
        );
        assert!(view.literal_style_job.is_none());

        // A syntax change invalidates the prepared faces while the cached
        // syntax row is already available, as during a theme replacement.
        view.paint_changed();
        view.literal_styled[0] = false;
        assert!(view.row_styled(1), "the syntax cache alone is ready");
        assert!(!view.first_viewport_ready());
        view.poll();
        assert!(
            view.literal_style_job.is_some(),
            "poll schedules preparation before painting"
        );
        assert_eq!(view.literal_style_line, Some(1));
        assert!(!view.first_viewport_ready());
        assert!(
            buffer::StyledRows::geometry_pending(&view),
            "the frame hold must survive the styling timeout"
        );
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        assert!(view.literal_styled[0]);
        assert!(view.first_viewport_ready());
        assert!(view.literal_style_job.is_none());
        assert!(!buffer::StyledRows::geometry_pending(&view));
    }
}
