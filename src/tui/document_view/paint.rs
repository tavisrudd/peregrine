//! Existing document-window painting and search result drawing.

use super::*;
use crate::document::mode::RowFace;
use crate::faces;
use crate::tui::header_line::WithHeader;

impl App {
    pub(in crate::tui) fn modeline_text(&mut self, width: usize, selections: usize) -> &str {
        self.modeline.text_with_options(
            self.buffer.path_label(),
            self.buffer.major_mode(),
            width,
            modeline::ModelineOptions {
                resource: Some(self.buffer.resource()),
                resource_path: modeline::spelling(self.buffer.path(), self.buffer.resource()),
                stale: self.buffer.prepared_document().resource().stale(),
                minor: self.buffer_lighter.text.as_deref().unwrap_or(""),
                selections,
                ..modeline::ModelineOptions::default()
            },
        )
    }

    #[cfg(test)]
    pub(in crate::tui) fn draw(&mut self, canvas: &mut Canvas) -> io::Result<()> {
        self.draw_in(canvas, self.frame_layout())
    }

    pub(in crate::tui) fn draw_in(
        &mut self,
        canvas: &mut Canvas,
        layout: window::FrameLayout,
    ) -> io::Result<()> {
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.state.discard_staged_paint();
        }
        if let Some(entries) = &mut self.entries {
            if layout.active {
                // Entries bypass draw_windows, so clear any protected body
                // before drawing; they cannot retain document body rows.
                canvas.plan_full_window(layout.rects.total);
                canvas.plan_body(layout, None);
            }
            return entries.draw(canvas, layout);
        }
        window::draw_windows(self, canvas, layout, Instant::now())?;
        if let (Some(companion), Some(rect)) = (self.link_preview.as_mut(), layout.link_preview) {
            companion.draw(canvas, layout, rect)?;
        }
        Ok(())
    }

    pub(in crate::tui) fn draw_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        // Resize events own geometry changes. Painting must not parse and
        // reflow a document as a side effect of querying terminal size.
        let cols = layout.rects.body.width.min(u16::MAX as usize);
        let rows = self.height.min(u16::MAX as usize);
        if !window::ResponsivePolicy::allows_display(
            window::DisplayRequirement {
                minimum_frame_rows: window::MIN_WINDOW_ROWS + 1,
                minimum_body_cells: window::MIN_WINDOW_COLUMNS_FLOOR,
            },
            rows,
            cols,
        ) {
            canvas
                .region(layout.rects.total)
                .text(0, 0, "Terminal too small", cols);
            return Ok(());
        }
        if !layout.tree {
            self.with_header(|header, app| header.draw(app, canvas, layout.rects.header, now));
        }
        let content_width = cols.saturating_sub(1);
        let position_witness = canvas
            .positions
            .buffer
            .map(|buffer| self.position_witness(buffer, layout));
        let search_snapshot = canvas.source_search.as_ref().map(|_| {
            super::super::cell_map::Snapshot::Prepared(self.buffer.prepared_document().revision())
        });
        let body_start = 0;
        let viewport = layout.rects.body.height;
        let content_top = layout.content_top(self.top);
        let now = Instant::now();
        let pulse_line = self
            .link_flash
            .as_ref()
            .filter(|pulse| pulse.active(now))
            .map(|pulse| pulse.line);
        let external_menu = self.picker_rows.is_some();
        let current_line = self.current_line_frame_in(layout.active);
        // One matcher per frame, not one per row. It owns its terms, so the
        // query is not copied.
        let query_matcher = Orderless::new(if external_menu {
            ""
        } else {
            self.active_query()
        });
        {
            let mut body = canvas.region(layout.rects.body);
            let canvas = &mut body;
            if layout.tree {
                self.prepare_tree_rows();
                if let Some(tree) = self.tree_cache.as_mut() {
                    let mut extents = tree.state.take_paint_extents();
                    let tree_search = tree.state.search.as_ref().filter(|_| !external_menu);
                    let area = TreeViewport {
                        body_start,
                        height: viewport,
                        width: content_width,
                    };
                    let drawing = super::super::outline_tree::TreeDrawing {
                        focused: self.tree_visible,
                        active: layout.active,
                        selection: super::super::outline_tree::TreeSelection::CurrentLine,
                    };
                    let first = tree.links.partition_point(|(row, _)| *row < tree.top);
                    let has_links = tree.links.get(first).is_some_and(|(row, _)| {
                        *row < tree.top.saturating_add(viewport).min(tree.range_end)
                    });
                    if has_links {
                        tree.state.draw_recording(
                            tree,
                            canvas,
                            area,
                            tree_search,
                            drawing,
                            |row, end| {
                                if end > 0 && !tree.row_links(row).is_empty() {
                                    extents.push((row, end));
                                }
                            },
                        );
                    } else {
                        tree.state
                            .draw_with_selection(tree, canvas, area, tree_search, drawing);
                    }
                    tree.state.stage_paint_extents(content_width, extents);
                }
            } else {
                let hovered = self
                    .hovered_link
                    .filter(|_| self.viewport_preview.is_none());
                // Resolve the overlay and its producer once. A temporary shared
                // borrow survives mutable legacy syntax-cache access below.
                let inspection = self
                    .link_preview
                    .as_ref()
                    .and_then(|preview| preview.action_selection())
                    .filter(|selection| {
                        self.buffer
                            .prepared_document()
                            .actions()
                            .provider
                            .as_ref()
                            .is_some_and(|provider| selection.matches(provider))
                    })
                    .cloned();
                // A stand-in's first drawn row, through the same layout that
                // maps its clicks and its cursor.
                let preview_top = self
                    .viewport_preview
                    .as_ref()
                    .map_or_default(|preview| preview.top + layout.content_top(0) as isize);
                for screen_row in 0..viewport {
                    let row = content_top + screen_row;
                    if self.viewport_preview.is_none() && row >= self.content_range().1 {
                        break;
                    }
                    let y = screen_row + body_start;
                    // A kept row retains its presented cells and proofs.
                    if !canvas.paints(y) {
                        continue;
                    }
                    // The source line of this screen row, from the preview while
                    // one is shown: the main view's rows are stale then.
                    let row_source_line = match &self.viewport_preview {
                        Some(preview) => usize::try_from(preview_top + screen_row as isize)
                            .ok()
                            .and_then(|index| preview.source_lines.get(index).copied().flatten()),
                        None => self.view.source_lines.get(row).copied().flatten(),
                    };
                    let selected = self
                        .viewport_preview
                        .as_ref()
                        .map_or(row == self.cursor, |preview| {
                            preview_top + screen_row as isize == preview.cursor as isize
                        });
                    let pulsing = pulse_line.is_some()
                        && row_source_line.map(|line| line + self.source_line_base) == pulse_line;
                    let matches = if let Some(preview) = self.viewport_preview.as_mut() {
                        let index = preview_top + screen_row as isize;
                        if let Ok(index) = usize::try_from(index) {
                            let text =
                                if preview.highlighted_code_line(&self.source, index).is_some() {
                                    preview.highlighted_code_line(&self.source, index)
                                } else {
                                    preview.lines.get(index).map(String::as_str)
                                };
                            canvas.text_mapped(y, 0, text.unwrap_or(""), content_width);
                        }
                        Vec::new()
                    } else {
                        let line_search = self.search().is_some_and(|search| {
                            search.mode == SearchMode::Lines
                                && search.matches.binary_search(&row).is_ok()
                        });
                        let has_row_faces = !self.view.row_faces(row).is_empty();
                        let text = if self.highlighted_code_line(row).is_some() {
                            self.highlighted_code_line(row).unwrap_or("")
                        } else {
                            self.view.row(row)
                        };
                        let matches = if line_search {
                            query_matcher.ranges(&pere_text::strip_ansi(text))
                        } else {
                            Vec::new()
                        };
                        if position_witness.is_some()
                            || search_snapshot.is_some()
                            || line_search
                            || pulsing
                            || has_row_faces
                        {
                            canvas.text_mapped(y, 0, text, content_width);
                        } else {
                            canvas.text(y, 0, text, content_width);
                        }
                        matches
                    };
                    if self.viewport_preview.is_none() {
                        paint_row_faces(canvas, y, self.view.row_faces(row));
                    }
                    if let Some(preview) = &self.viewport_preview {
                        if let (Some(witness), Ok(index)) = (
                            position_witness.as_ref(),
                            usize::try_from(preview_top + screen_row as isize),
                        ) {
                            canvas.capture_correspondence(
                                y,
                                Some(witness),
                                &witness.snapshot,
                                |runs| {
                                    preview.projection.row_position_runs::<false>(
                                        self.buffer.prepared_document(),
                                        index,
                                        self.source_byte_base() + preview.source_start,
                                        runs,
                                    )
                                },
                            );
                        }
                    } else {
                        if let Some(snapshot) = position_witness
                            .as_ref()
                            .map(|witness| &witness.snapshot)
                            .or(search_snapshot.as_ref())
                        {
                            canvas.capture_correspondence(
                                y,
                                position_witness.as_ref(),
                                snapshot,
                                |runs| {
                                    self.view.row_position_runs::<false>(
                                        self.buffer.prepared_document(),
                                        row,
                                        self.source_byte_base(),
                                        runs,
                                    )
                                },
                            );
                        }
                    }
                    canvas.patch_chars(y, &matches, match_patch(false));
                    if let Some(occurrence) = self.search().and_then(|search| {
                        search
                            .occurrences
                            .selected()
                            .filter(|occurrence| occurrence.row == row)
                    }) && let Some(search) = self.search()
                    {
                        search_ui::patch_byte_spans(
                            canvas,
                            y,
                            &search.occurrences.paint_spans
                                [occurrence.paint_start..occurrence.paint_end],
                            0,
                            None,
                            true,
                        );
                    }
                    let pulse = self.link_flash.as_ref().filter(|_| pulsing);
                    let pulse_columns = pulse.and_then(|pulse| canvas.pulse_columns(&pulse.needle));
                    let under = if selected {
                        current_line.draw(canvas, y, content_width);
                        current_line.pulse_underlay()
                    } else {
                        None
                    };
                    if let (Some(pulse), Some(columns)) = (pulse, pulse_columns) {
                        super::super::pulse::paint(canvas, y, pulse, now, under, Some(columns));
                    }
                    if self.viewport_preview.is_none()
                        && let Some(selection) = &inspection
                    {
                        selection.paint(self.view.row_actions(row), canvas, y);
                    }
                    if let Some((_, start, end)) =
                        hovered.filter(|(hover_row, _, _)| *hover_row == row)
                    {
                        canvas.patch(y, start, end, Patch::face(&faces::LINK_HOVER));
                    }
                }
            }
        }
        debug_assert_eq!(layout.panel.modeline.y, layout.rects.modeline.y);
        if let Some(search) = self.tree_search().filter(|_| !external_menu) {
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}Tree search {}:\x1b[0m ",
                if search.direction >= 0 { "→" } else { "←" },
            );
            // Document tree search is append-only (its key handler passes
            // editable=false), so its insertion point is always at the end.
            crate::tui::search_ui::draw_minibuffer_query(
                canvas,
                layout.panel.prompt,
                &prompt,
                &search.query,
                search.query.len(),
            );
        }
        if let Some(search) = self.search().filter(|_| !external_menu) {
            let name = if search.mode == SearchMode::Headings {
                format!(
                    "{}  Go to heading",
                    selection_counter(search.selected, search.matches.len(), self.outline.len())
                )
            } else {
                format!(
                    "{}  Isearch {}",
                    selection_counter(
                        search.occurrences.selected,
                        search.occurrences.occurrences.len(),
                        self.view.row_count()
                    ),
                    if search.direction >= 0 { "→" } else { "←" }
                )
            };
            let prompt = format!("{SEARCH_PROMPT_STYLE}{name}:\x1b[0m ");
            crate::tui::search_ui::draw_minibuffer_query(
                canvas,
                layout.panel.prompt,
                &prompt,
                &search.query,
                search.input_cursor,
            );
            let content_width = layout.panel.candidates.width.saturating_sub(1);
            let mut candidates = canvas.region(layout.panel.candidates);
            let canvas = &mut candidates;
            let rows = layout.panel.candidates.height;
            let result_count = if search.mode == SearchMode::Lines {
                search.occurrences.occurrences.len()
            } else {
                search.matches.len()
            };
            let result_selected = if search.mode == SearchMode::Lines {
                search.occurrences.selected
            } else {
                search.selected
            };
            let first = first_visible_match(result_count, result_selected, rows);
            let result_matcher = Orderless::new(&search.query);
            let origin_line = search
                .origin_mark
                .as_ref()
                .map(|mark| mark.source_line)
                .or_else(|| {
                    self.view
                        .source_lines
                        .get(search.origin)
                        .copied()
                        .flatten()
                        .map(|line| line + self.source_line_base)
                });
            for (screen_row, index) in (first..result_count).take(rows).enumerate() {
                let y = screen_row;
                let candidate = if search.mode == SearchMode::Lines {
                    search.occurrences.at(index).unwrap().row
                } else {
                    search.matches[index]
                };
                let current = index == result_selected;
                if search.mode == SearchMode::Headings {
                    let item = &self.outline[candidate];
                    let badge = item.keyword.as_deref().unwrap_or("");
                    let badge_width = visible_width(badge);
                    let available = content_width.saturating_sub(search_ui::RESULT_INDENT);
                    let path_width = available.saturating_sub(badge_width + 2);
                    let path = colored_outline_path(item, path_width);
                    let padding = available.saturating_sub(visible_width(&path) + badge_width);
                    let badge = if badge.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "{}{}\x1b[0m",
                            self.paragraph_layout.keyword_face(badge),
                            badge
                        )
                    };
                    let content = format!("{path}{}{badge}", " ".repeat(padding));
                    let ranges = result_matcher.ranges(&pere_text::strip_ansi(&content));
                    draw_result(canvas, y, &content, content_width, current, &ranges);
                    continue;
                }
                let line = self
                    .view
                    .source_lines
                    .get(candidate)
                    .copied()
                    .flatten()
                    .map_or_default(|line| line + self.source_line_base);
                let indicator = line_indicator(
                    line,
                    self.total_source_lines,
                    search.line_on_wrapped_side(line, origin_line),
                );
                let occurrence = search.occurrences.at(index).unwrap();
                let selected_spans = current.then(|| {
                    &search.occurrences.paint_spans[occurrence.paint_start..occurrence.paint_end]
                });
                let row_occurrences = search.occurrences.occurrences_for_row(candidate);
                search_ui::draw_line_result_occurrence(
                    canvas,
                    y,
                    &indicator,
                    self.view.row(candidate),
                    &result_matcher,
                    content_width,
                    search_ui::LineResultOptions {
                        selected: current,
                        match_occurrences: Some(super::search_ui::MatchOccurrences {
                            occurrences: row_occurrences,
                            paint_spans: search.occurrences.paint_spans.as_slice(),
                        }),
                        selected_spans,
                        map_span: None,
                    },
                );
            }
            for row in result_count.saturating_sub(first).min(rows)..rows {
                draw_result(canvas, row, "", content_width, false, &[]);
            }
        }
        let rect = layout.rects.modeline;
        let status = self.modeline_text(rect.width, layout.selections.into());
        canvas.region(rect).text(0, 0, status, rect.width);
        Ok(())
    }
}

/// Cached appearance is a base foreground/background layer. Search, pulse, selection
/// and cursor effects are applied by the ordinary painter after this call.
fn paint_row_faces(canvas: &mut canvas::CanvasRegion<'_>, row: usize, faces: &[RowFace]) {
    for face in faces {
        canvas.patch_chars(
            row,
            &[(face.start, face.end)],
            canvas::Patch {
                fg: face.face.fg,
                bg: face.background.and_then(|background| background.bg),
                ..canvas::Patch::default()
            },
        );
    }
}

#[cfg(test)]
mod tests;

impl window::WindowPaint for App {
    fn draw_window(&mut self, canvas: &mut Canvas, layout: window::FrameLayout) -> io::Result<()> {
        self.draw_in(canvas, layout)
    }
    fn hovering_link(&self) -> bool {
        App::hovering_link(self)
    }

    fn commit_tree_paint(&mut self, presented: bool) {
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.state.commit_paint_extents(presented);
        }
    }
    fn has_auxiliary_paint(&self) -> bool {
        self.link_preview.is_some()
    }
    fn stage_auxiliary_paint(
        &mut self,
        owner: buffer_store::BufferId,
        layout: window::FrameLayout,
    ) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.stage_paint(owner, layout);
        }
    }
    fn commit_auxiliary_paint(&mut self, serial: Option<u64>, at: Option<Instant>) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.commit_paint_at(serial, at);
        }
    }
    fn auxiliary_hover(&mut self, mouse: MouseEvent, serial: Option<u64>) -> bool {
        self.link_preview
            .as_mut()
            .is_some_and(|companion| companion.hover(mouse, serial))
    }
    fn auxiliary_scroll(
        &mut self,
        owner: buffer_store::BufferId,
        command: keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<()> {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.scroll(owner, command, row, column, serial)?;
        }
        Ok(())
    }
    fn reconcile_cursor(
        &mut self,
        layout: window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) {
        if let Some(buffer) = buffer {
            let witness = self.position_witness(buffer, layout);
            motion::reconcile_visibility(self, &witness);
        }
    }
    fn projected_cursor(
        &self,
        layout: window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) -> Option<canvas::CursorRequest> {
        if self.tree_visible || self.picker_rows.is_some() {
            return None;
        }
        if let Some(preview) = &self.viewport_preview {
            let document = self.buffer.prepared_document();
            let base = self.source_byte_base() + preview.source_start;
            let position = preview.point.clone().or_else(|| {
                preview
                    .projection
                    .row_boundary_position(document, base, preview.cursor, false)
            })?;
            let relative = preview
                .cursor
                .checked_sub(usize::try_from(preview.top).ok()? + layout.content_top(0))?;
            if relative >= layout.rects.body.height {
                return None;
            }
            let (_, byte) = preview
                .projection
                .presented_boundary_for_position(document, base, &position)?;
            return Some(canvas::CursorRequest {
                witness: self.position_witness(buffer?, layout),
                row: layout.rects.body.y + relative,
                point: cell_map::Hit {
                    byte: position.byte(),
                    affinity: position.affinity(),
                },
                boundary: canvas::CursorBoundary::Display(byte),
            });
        }
        let position = self.source_point()?;
        let witness = self.position_witness(buffer?, layout);
        let hit = cell_map::Hit {
            byte: position.byte(),
            affinity: position.affinity(),
        };
        if let Some(target) = self
            .visual_point
            .as_ref()
            .and_then(|point| point.projected(&witness, hit))
        {
            return Some(canvas::CursorRequest {
                witness,
                row: target.row,
                point: hit,
                boundary: canvas::CursorBoundary::Cell(target.column),
            });
        }
        let row = self.view.row_for_position(
            self.buffer.prepared_document(),
            self.source_byte_base(),
            position,
        )?;
        let relative = row.checked_sub(layout.content_top(self.top))?;
        if relative >= layout.rects.body.height {
            return None;
        }
        let boundary = self
            .view
            .presented_boundary_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base(),
                position,
            )
            .filter(|(mapped_row, _)| *mapped_row == row)
            .map_or(
                canvas::CursorBoundary::Source {
                    byte: position.byte(),
                    affinity: position.affinity(),
                },
                |(_, byte)| canvas::CursorBoundary::Display(byte),
            );
        Some(canvas::CursorRequest {
            witness,
            row: layout.rects.body.y + relative,
            point: cell_map::Hit {
                byte: position.byte(),
                affinity: position.affinity(),
            },
            boundary,
        })
    }
    fn companion_focused(&self) -> bool {
        self.tree_visible
    }
    fn paint_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        self.draw_leaf(canvas, layout, now)
    }
    fn tree_paint_state(
        &self,
        layout: &window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) -> Option<(cell_map::PaintWitness, [u64; 6])> {
        if self.tree_search().is_some() || self.pending_view.is_some() {
            return None;
        }
        let tree = self.tree_cache.as_ref()?;
        if tree.hovered.is_some() {
            return None;
        }
        let mut witness = self.paint_witness(buffer, *layout);
        witness.top = tree.top;
        Some((
            witness,
            [
                tree.generation,
                self.outline_generation,
                tree.cursor as u64,
                tree.range_start as u64,
                tree.range_end as u64,
                u64::from(self.tree_visible),
            ],
        ))
    }
    fn header_paint(&mut self, now: Instant) -> Option<(cell_map::PaintOwner, u64)> {
        self.with_header(|header, view| header.paint_identity(view, now))
    }
    fn modeline_paint(
        &mut self,
        layout: &window::FrameLayout,
    ) -> Option<(cell_map::PaintOwner, u64)> {
        self.modeline_text(layout.rects.modeline.width, layout.selections.into());
        Some(self.modeline.paint_identity())
    }
    fn body_paint(
        &mut self,
        layout: &window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
        now: Instant,
    ) -> Option<(cell_map::BodyPaint, Option<usize>)> {
        // Rows that a pulse, search, picker, viewport preview or
        // pending highlighting may change are painted every frame.
        if self.entries.is_some()
            || self.viewport_preview.is_some()
            || self.pending_view.is_some()
            || self.search().is_some()
            || self.tree_search().is_some()
            || self
                .link_flash
                .as_ref()
                .is_some_and(|pulse| !pulse.finished(now))
            || self.waiting_for_code_highlighting()
        {
            return None;
        }
        let point_row = self
            .cursor
            .checked_sub(layout.content_top(self.top))
            .filter(|row| *row < layout.rects.body.height);
        let decoration = Some(self.current_line_frame_in(layout.active));
        let paint = cell_map::BodyPaint {
            witness: self.paint_witness(buffer, *layout),
            decoration,
            search: None,
            hover: self.hovered_link,
            revisions: [
                self.paint_revision,
                self.theme_generation,
                self.outline_generation,
                u64::from(self.show_drawers),
                0,
                0,
            ],
        };
        Some((paint, point_row))
    }
}
