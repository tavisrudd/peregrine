//! Existing document-window painting and search result drawing.
//! Fields, callers and control flow retain their existing owners.

use super::*;

impl App {
    pub(in crate::tui) fn modeline_text(&mut self, width: usize) -> &str {
        self.modeline.text(
            self.buffer.path_label(),
            self.buffer.major_mode(),
            width,
            self.buffer.prepared_document().resource().stale(),
            self.survey_lighter.text.as_deref().unwrap_or(""),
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
        let pulse = self
            .link_flash
            .as_ref()
            .filter(|pulse| pulse.active(now))
            .cloned();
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
                if let Some(tree) = self.tree_cache.as_ref() {
                    let tree_search = self.tree_search().filter(|_| !external_menu);
                    tree.draw(
                        tree,
                        canvas,
                        TreeViewport {
                            body_start,
                            height: viewport,
                            width: content_width,
                        },
                        tree_search,
                        self.tree_visible,
                        layout.active,
                    );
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
                        Some(preview) => usize::try_from(preview.top + screen_row as isize)
                            .ok()
                            .and_then(|index| preview.source_lines.get(index).copied().flatten()),
                        None => self.view.source_lines.get(row).copied().flatten(),
                    };
                    let selected = self
                        .viewport_preview
                        .as_ref()
                        .map_or(row == self.cursor, |preview| {
                            preview.top + screen_row as isize == preview.cursor as isize
                        });
                    let pulse = pulse.as_ref().filter(|pulse| {
                        row_source_line.map(|line| line + self.source_line_base) == Some(pulse.line)
                    });
                    let matches = if let Some(preview) = self.viewport_preview.as_mut() {
                        let index = preview.top + screen_row as isize;
                        if let Ok(index) = usize::try_from(index) {
                            let text =
                                if preview.highlighted_code_line(&self.source, index).is_some() {
                                    preview.highlighted_code_line(&self.source, index)
                                } else {
                                    preview.lines.get(index).map(String::as_str)
                                };
                            let write = if pulse.is_some() {
                                canvas::CanvasRegion::text_mapped
                            } else {
                                canvas::CanvasRegion::text
                            };
                            write(canvas, y, 0, text.unwrap_or(""), content_width);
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
                            query_matcher.ranges(&ov_text::strip_ansi(text))
                        } else {
                            Vec::new()
                        };
                        if position_witness.is_some()
                            || search_snapshot.is_some()
                            || line_search
                            || pulse.is_some()
                            || has_row_faces
                        {
                            canvas.text_mapped(y, 0, text, content_width);
                        } else {
                            canvas.text(y, 0, text, content_width);
                        }
                        matches
                    };
                    if self.viewport_preview.is_none() {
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
                                    self.view.row_position_runs(
                                        self.buffer.prepared_document(),
                                        row,
                                        self.source_byte_base,
                                        runs,
                                    )
                                },
                            );
                        }
                    }
                    if self.viewport_preview.is_none() {
                        paint_row_faces(canvas, y, self.view.row_faces(row));
                    }
                    canvas.patch_chars(y, &matches, match_patch(false));
                    if let Some(occurrence) = self.search().and_then(|search| {
                        search
                            .occurrences
                            .selected()
                            .filter(|occurrence| occurrence.row == row)
                    }) {
                        if let Some(search) = self.search() {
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
                    }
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
                    if self.viewport_preview.is_none() {
                        if let Some(selection) = &inspection {
                            selection.paint(self.view.row_actions(row), canvas, y);
                        }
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
            draw_query_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                &search.query,
                search.query.len(),
                layout.panel.prompt.width,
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
            draw_query_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                &search.query,
                search.input_cursor,
                layout.panel.prompt.width,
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
                    let ranges = result_matcher.ranges(&ov_text::strip_ansi(&content));
                    draw_result(canvas, y, &content, content_width, current, &ranges);
                    continue;
                }
                let line = self
                    .view
                    .source_lines
                    .get(candidate)
                    .copied()
                    .flatten()
                    .map_or(0, |line| line + self.source_line_base);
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
        let status = self.modeline_text(rect.width);
        canvas.region(rect).text(0, 0, status, rect.width);
        Ok(())
    }
}

/// Cached appearance is a base foreground/background layer. Search, pulse, selection
/// and cursor effects are applied by the ordinary painter after this call.
fn paint_row_faces(
    canvas: &mut canvas::CanvasRegion<'_>,
    row: usize,
    faces: &[crate::mode::RowFace],
) {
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
mod tests {
    use super::*;

    #[test]
    fn typed_cached_faces_follow_glyph_geometry_and_preserve_other_channels() {
        let mut canvas = Canvas::new(54, 3);
        let spans = [crate::mode::RowFace {
            background: None,
            start: 1,
            end: 4,
            face: faces::LINK,
        }];
        let text = "\x1b[38;2;17;19;23;48;2;1;2;3;4ma界e\u{301}⠿z\x1b[0m";
        let rect = canvas::Rect {
            x: 2,
            y: 1,
            width: 50,
            height: 1,
        };
        let original = {
            let mut region = canvas.region(rect);
            region.text_mapped(0, 0, text, 50);
            region.row(0)[0]
        };
        {
            let mut region = canvas.region(rect);
            paint_row_faces(&mut region, 0, &spans);
            for column in 1..=3 {
                assert_ne!(region.row(0)[column].fg, original.fg);
                assert_eq!(region.row(0)[column].bg, original.bg);
                assert_eq!(region.row(0)[column].attrs, original.attrs);
            }
            assert_eq!(region.row(0)[0].fg, original.fg);
            assert_eq!(region.row(0)[4].fg, original.fg);
            // Later ordinary effects retain their own background precedence.
            let foreground = region.row(0)[1].fg;
            region.patch(
                0,
                1,
                4,
                canvas::Patch {
                    bg: Some([31, 37, 41]),
                    ..canvas::Patch::default()
                },
            );
            assert_eq!(region.row(0)[1].fg, foreground);
            assert_ne!(region.row(0)[1].bg, original.bg);
        }
        // Warm decoder, palette, mapping and typed span consumption once.
        for _ in 0..2 {
            let mut region = canvas.region(rect);
            region.text_mapped(0, 0, text, 50);
            paint_row_faces(&mut region, 0, &spans);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                let mut region = canvas.region(rect);
                region.text_mapped(0, 0, text, 50);
                paint_row_faces(&mut region, 0, &spans);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn named_event_foreground_and_band_background_retheme_without_rebuilding_ranges() {
        let (themes, errors) = faces::parse_faces_file(
            r##"
[themes.first]
stats-key = { fg = "#123456" }
org-block = { bg = "#234567" }
[themes.second]
stats-key = { fg = "#345678" }
org-block = { bg = "#456789" }
"##,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let spans = [crate::mode::RowFace {
            start: 1,
            end: 3,
            face: faces::STATS_KEY,
            background: Some(faces::ORG_BLOCK),
        }];
        let rect = canvas::Rect {
            x: 2,
            y: 1,
            width: 50,
            height: 1,
        };
        let mut canvas = Canvas::new(54, 3);
        let draw = |canvas: &mut Canvas| {
            let mut region = canvas.region(rect);
            region.text_mapped(0, 0, "a⠿⠇z", 50);
            paint_row_faces(&mut region, 0, &spans);
        };
        faces::activate_stack(
            &themes,
            &faces::ThemeStack::default().with_base(Some("first")),
        );
        draw(&mut canvas);
        let first = canvas.row(1)[3];
        assert_ne!(first.fg, canvas.row(1)[2].fg);
        assert_ne!(first.bg, canvas.row(1)[2].bg);
        faces::activate_stack(
            &themes,
            &faces::ThemeStack::default().with_base(Some("second")),
        );
        draw(&mut canvas);
        let second = canvas.row(1)[3];
        assert_ne!(first.fg, second.fg);
        assert_ne!(first.bg, second.bg);
        {
            let mut region = canvas.region(rect);
            region.patch_chars(
                0,
                &[(1, 3)],
                canvas::Patch {
                    bg: faces::SEARCH_MATCH.bg,
                    ..canvas::Patch::default()
                },
            );
            assert_eq!(region.row(0)[1].fg, second.fg);
            assert_ne!(region.row(0)[1].bg, second.bg);
        }
        draw(&mut canvas);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                draw(&mut canvas);
            }
        });
        assert_eq!(allocations, 0);
        faces::activate(&[]);
    }
}
