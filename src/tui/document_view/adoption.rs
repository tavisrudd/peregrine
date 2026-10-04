//! Existing staged document adoption and state retention.
//! Buffer interpretation and window fields retain the existing adoption order.

use super::*;

impl App {
    pub(in crate::tui) fn adopt_stage(&mut self, mut next: App) {
        self.synchronize_buffer_state();
        next.frame_id = self.frame_id;
        next.window_id = self.window_id;
        // The stage shares the loaded resource and its original modification time.
        next.buffer.marks = self.buffer.marks.clone();
        next.buffer.runtime = self.buffer.runtime.clone();
        next.link_landing = self.link_landing;
        next.link_flash = self.link_flash.clone();
        // A picker opened while the buffer was still loading keeps its
        // panel: the window stays above it.
        next.picker_rows = self.picker_rows;
        next.picker_contents_only = self.picker_contents_only;
        let companion_preview = self.companion_preview;
        next.companion_preview = companion_preview
            || self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.shown);
        let cursor_mark = self.current_mark();
        let source_line = |row: usize| {
            self.view
                .source_lines
                .get(row)
                .copied()
                .flatten()
                .map(|line| line + self.source_line_base)
        };
        // A search stage puts point on the match it was started for.
        let search_landing = self
            .search_stage
            .and_then(|stage| stage.landing)
            .map(|line| line + self.source_line_base);
        let cursor_line = search_landing.or_else(|| {
            self.viewport_preview
                .as_ref()
                .and_then(ViewportPreview::source_line)
                .map(|line| line + self.source_line_base)
                .or_else(|| source_line(self.cursor))
        });
        let origin_line = self.search().and_then(|search| source_line(search.origin));
        let anchor_line = self
            .search()
            .and_then(|search| source_line(search.line_anchor));
        let origin_top_line = self
            .search()
            .and_then(|search| source_line(search.origin_top));
        // The candidate a search started from: a row for text search, an
        // outline item for heading search.
        let origin_candidate_line = self
            .search()
            .filter(|search| search.mode == SearchMode::Lines)
            .and_then(|search| source_line(search.origin_candidate));
        let origin_candidate_heading = self
            .search()
            .filter(|search| search.mode == SearchMode::Headings)
            .and_then(|search| self.outline.get(search.origin_candidate))
            .map(|item| item.offset + self.source_byte_base);
        let selected_heading = self.search().and_then(|search| {
            (search.mode == SearchMode::Headings)
                .then(|| search.matches.get(search.selected))
                .flatten()
                .and_then(|index| self.outline.get(*index))
                .map(|item| item.offset + self.source_byte_base)
        });
        let screen_offset = self.viewport_preview.as_ref().map_or_else(
            || self.cursor.saturating_sub(self.top),
            ViewportPreview::screen_offset,
        );
        let (cursor_leading_row, top_leading_row) = match &self.viewport_preview {
            Some(preview) => (
                preview.leading_cursor_row(),
                (preview.wheel_scrolled && (preview.top.max(0) as usize) < preview.leading_rows())
                    .then_some(preview.top.max(0) as usize),
            ),
            None => (
                (self.cursor < leading_unmapped_rows(&self.view.source_lines))
                    .then_some(self.cursor),
                None,
            ),
        };
        let wheel_top_line = self
            .viewport_preview
            .as_ref()
            .filter(|preview| preview.wheel_scrolled)
            .and_then(ViewportPreview::top_source_line)
            .map(|line| line + self.source_line_base);
        let old_byte_base = self.source_byte_base;
        let new_byte_base = next.source_byte_base;
        let new_source_len = next.source.len();
        let rebase_offset = |offset: usize| {
            offset
                .checked_add(old_byte_base)?
                .checked_sub(new_byte_base)
                .filter(|offset| *offset < new_source_len)
        };
        // The stage's own startup folds (see `App::from_document`) apply to
        // the headings it adds beyond the canonical prepared document; the folds
        // this buffer has, the user's included, stay as they are.
        let old_end = self.buffer.document.len();
        let previous_fold_snapshot = self.folded.rebased(rebase_offset);
        let mut folded = previous_fold_snapshot.clone();
        folded.merge(&next.folded, |offset| new_byte_base + offset >= old_end);
        let mut needs_reflow = next.folded != folded
            || next.show_drawers != self.show_drawers
            || next.width != self.width
            || next.height != self.height
            || next.rendered_width != self.frame_layout().rects.body.width;
        next.folded = folded;
        next.narrowed_to = self.narrowed_to.and_then(rebase_offset);
        next.show_drawers = self.show_drawers;
        // A stage renders a window projection, not a new fold authority.
        next.buffer.shared = self.buffer.shared.clone();
        // Newly added startup folds are real additions to the canonical set.
        // Existing fold choices remain the baseline for delta reconciliation.
        next.fold_snapshot = previous_fold_snapshot;
        next.drawer_snapshot = next.show_drawers;
        next.fold_generation = u64::MAX;
        needs_reflow |= next.synchronize_buffer_state();
        next.paragraph_layout = self.paragraph_layout;
        next.echo_message = self.echo_message.clone();
        next.header.set_hover(self.header.hover());
        next.recenter = self.recenter;
        if needs_reflow {
            next.outline = buffer_outline_items(
                &next.source,
                next.show_drawers,
                next.buffer.major_mode,
                next.source_line_base == 0,
            );
            next.full_plain_lines.clear();
            next.reflow(self.width, self.height);
        }
        let new_line_base = next.source_line_base;
        let row_for_line = |line: Option<usize>, fallback: usize| {
            line.and_then(|line| line.checked_sub(new_line_base))
                .and_then(|line| next.view.first_row_at_or_after(line))
                .unwrap_or(fallback.min(next.view.row_count().saturating_sub(1)))
        };
        use super::super::state_transfer::{Point, Viewport};
        let mut layout = super::reload::capture_layout(self, self.narrowed_to);
        layout.point = cursor_mark
            .filter(|_| search_landing.is_none())
            .map(Point::Source)
            .unwrap_or_else(|| {
                Point::Source(Mark {
                    heading_offset: None,
                    line_in_heading: 0,
                    source_line: cursor_line.unwrap_or(1),
                    source_column: 1,
                    visual_row: 0,
                    screen_offset,
                })
            });
        layout.viewport =
            Viewport::PointOffset(cursor_mark.map_or(screen_offset, |mark| mark.screen_offset));
        if let Some(line) = wheel_top_line {
            layout.viewport = Viewport::Source(
                Mark {
                    heading_offset: None,
                    line_in_heading: 0,
                    source_line: line,
                    source_column: 1,
                    visual_row: 0,
                    screen_offset: 0,
                },
                screen_offset,
            );
        }
        let next_leading = if new_byte_base == old_byte_base {
            leading_unmapped_rows(&next.view.source_lines)
        } else {
            0
        };
        if let Some(row) = cursor_leading_row {
            layout.point = Point::Leading(row);
        }
        if let Some(row) = top_leading_row {
            layout.viewport = Viewport::Leading(row, screen_offset);
        }
        let fallback = row_for_line(cursor_line, self.cursor);
        let (cursor, top) = layout.rows(
            |mark| {
                next.row_for_mark(mark).or_else(|| {
                    mark.source_line
                        .checked_sub(new_line_base)
                        .and_then(|line| next.view.first_row_at_or_after(line))
                })
            },
            next_leading,
            fallback,
        );
        next.cursor = cursor;
        next.top = top;
        if let Some(mut search) = self.search().cloned() {
            search.origin = row_for_line(origin_line, search.origin);
            if let Some(mark) = search.origin_mark {
                search.origin = next.row_for_mark(mark).unwrap_or(search.origin);
            }
            search.origin_top = row_for_line(origin_top_line, search.origin_top);
            search.line_anchor = row_for_line(anchor_line, search.line_anchor);
            search.origin_folded = search
                .origin_folded
                .map(|folded| folded.rebased(rebase_offset));
            search.origin_candidate = if search.mode == SearchMode::Lines {
                row_for_line(origin_candidate_line, search.origin_candidate)
            } else {
                origin_candidate_heading
                    .and_then(|offset| offset.checked_sub(new_byte_base))
                    .and_then(|offset| next.outline.iter().position(|item| item.offset == offset))
                    .unwrap_or(search.origin_candidate)
            };
            search.matches = next.search_candidates(search.mode, &search.query);
            search.selected = if search.mode == SearchMode::Headings {
                selected_heading
                    .and_then(|offset| offset.checked_sub(new_byte_base))
                    .and_then(|offset| {
                        search
                            .matches
                            .iter()
                            .position(|index| next.outline[*index].offset == offset)
                    })
                    .unwrap_or(search.selected.min(search.matches.len().saturating_sub(1)))
            } else {
                search
                    .matches
                    .iter()
                    .position(|row| *row >= next.cursor)
                    .unwrap_or(0)
            };
            if search.mode == SearchMode::Lines {
                (search.selected, search.wrap_start) = rotate_line_matches(
                    &mut search.matches,
                    search.line_anchor,
                    search.selected,
                    search.direction < 0,
                );
            }
            next.set_search(Some(search));
            if search_landing.is_some() {
                let shown = next.search().and_then(|search| {
                    search
                        .matches
                        .get(search.selected)
                        .copied()
                        .map(|row| (search.mode, row))
                });
                if let Some((mode, row)) = shown {
                    next.preview_search_candidate(mode, row);
                }
            }
        }
        next.update_narrow_range();
        if wheel_top_line.is_some() {
            next.top = next
                .top
                .min(next.view.row_count().saturating_sub(next.viewport_height()));
        } else {
            next.keep_point_visible();
        }
        let same_outline = self.source_byte_base == next.source_byte_base
            && self.source.len() == next.source.len()
            && self.show_drawers == next.show_drawers
            && self.outline.len() == next.outline.len()
            && self
                .outline
                .iter()
                .zip(&next.outline)
                .all(|(old, new)| old.offset == new.offset);
        if same_outline {
            next.outline_generation = self.outline_generation;
            next.tree_cache = self.tree_cache.take();
            next.tree_visible = self.tree_visible;
            next.refresh_tree_cache();
        } else if self.tree_cache.is_some() && !self.tree_only() {
            // A partial buffer became complete while its tree was hidden.
            let previous = self.tree_cache.as_ref().unwrap();
            let selected = previous
                .source_anchor(previous.cursor)
                .and_then(rebase_offset);
            let mut tree = next.build_tree();
            tree.state.shown = previous.state.shown;
            tree.state.origin = previous.state.origin;
            tree.state.accepting = previous.state.accepting;
            tree.state.hide_after_accept = previous.state.hide_after_accept;
            tree.cursor = selected
                .and_then(|offset| {
                    tree.offsets
                        .iter()
                        .position(|candidate| *candidate == offset)
                })
                .unwrap_or(0);
            tree.top = tree
                .cursor
                .saturating_sub(previous.cursor.saturating_sub(previous.top));
            next.tree_cache = Some(tree);
        } else if self.tree_only() {
            let selected = self
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.offsets.get(tree.cursor).copied())
                .and_then(rebase_offset);
            let screen_offset = self
                .tree_cache
                .as_ref()
                .map_or(0, |tree| tree.cursor.saturating_sub(tree.top));
            let origin = self.tree_cache.as_ref().and_then(|tree| tree.state.origin);
            let accepting = self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.accepting);
            let hide_after_accept = self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.hide_after_accept);
            next.enter_tree();
            if let Some(search) = self.tree_search() {
                next.set_tree_search(Some(TreeSearch {
                    input_cursor: 0,
                    query: search.query.clone(),
                    matches: Vec::new(),
                    selected: 0,
                    origin_cursor: search.origin_cursor,
                    origin_top: search.origin_top,
                    direction: search.direction,
                }));
                next.refresh_tree_search();
            }
            let tree = next.tree_cache.as_mut().unwrap();
            tree.state.origin = origin;
            tree.state.accepting = accepting;
            tree.state.hide_after_accept = hide_after_accept;
            if let Some(index) = selected.and_then(|offset| {
                tree.offsets
                    .iter()
                    .position(|candidate| *candidate == offset)
            }) {
                tree.cursor = index.clamp(tree.range_start, tree.range_end.saturating_sub(1));
            }
            tree.top = tree
                .cursor
                .saturating_sub(screen_offset)
                .max(tree.range_start);
        }
        next.companion_preview = companion_preview;
        self.carry_current_line(&mut next);
        *self = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::current_line::CurrentLine;

    #[test]
    fn layout_transfer_stage_observes_movement_before_draw() {
        let path = Path::new("transfer-highlight.org");
        let mut app = App::new("* Heading\nfirst\nsecond\nthird\n", path, 100, 30);
        assert!(app.current_line_frame().background().is_none());
        app.cursor += 1;
        let stage = App::from_document_with_runtime(
            &app.buffer.document,
            path,
            54,
            30,
            app.buffer.runtime.clone(),
        );
        app.adopt_stage(stage);
        assert!(app.current_line_frame().background().is_some());
    }
}
