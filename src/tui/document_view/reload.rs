//! Snapshot restoration for a newly loaded document, off the UI thread.
use super::*;
use crate::tui::async_open::WorkerPermit;
use crate::tui::navigation::reload::{unique_matches, LineMap};

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    size: (usize, usize),
    search: Option<(String, usize, usize)>,
    tree_search: Option<(String, usize, usize)>,
    source: OutlineDocument,
    folded: Folds,
    drawers: bool,
    mark: Mark,
    marks: Vec<Mark>,
    narrowed: Option<usize>,
    shown: bool,
    focused: bool,
    tree_selection: Option<(usize, usize)>,
    tree_origin: Option<Mark>,
}
impl State {
    pub(in crate::tui) fn capture(app: &mut App, partial: bool) -> Self {
        refresh_for_reload(app);
        let (folded, drawers) = app.reload_fold_snapshot();
        let narrowed = app
            .narrowed_to
            .map(|offset| offset + app.source_byte_base)
            .or_else(|| partial.then_some(app.source_byte_base));
        Self {
            fold_revision: app.fold_generation,
            size: (app.width, app.height),
            search: app
                .search()
                .map(|search| (search.query.clone(), search.input_cursor, search.selected)),
            tree_search: app
                .tree_search()
                .map(|search| (search.query.clone(), search.input_cursor, search.selected)),
            source: app.buffer.document.clone(),
            folded,
            drawers,
            mark: app.current_mark().unwrap_or(Mark {
                heading_offset: None,
                line_in_heading: 0,
                source_line: 1,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            }),
            marks: app.buffer.marks.snapshot(),
            narrowed,
            shown: app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown),
            focused: app.tree_visible,
            tree_selection: app.tree_cache.as_ref().and_then(|tree| {
                tree.offsets.get(tree.cursor).map(|offset| {
                    (
                        *offset + app.source_byte_base,
                        tree.cursor.saturating_sub(tree.top),
                    )
                })
            }),
            tree_origin: app.tree_cache.as_ref().and_then(|tree| tree.state.origin),
        }
    }
    pub(in crate::tui) fn still_current(
        &self,
        app: &mut App,
        partial: bool,
        geometry: bool,
    ) -> bool {
        refresh_for_reload(app);
        let narrowed = app
            .narrowed_to
            .map(|offset| offset + app.source_byte_base)
            .or_else(|| partial.then_some(app.source_byte_base));
        let mark = app.current_mark().unwrap_or(self.mark);
        self.fold_revision == app.fold_generation
            && (!geometry || self.size == (app.width, app.height))
            && (if geometry {
                self.mark == mark
            } else {
                self.mark.source_line == mark.source_line
                    && self.mark.source_column == mark.source_column
            })
            && self.marks == app.buffer.marks.snapshot()
            && self.narrowed == narrowed
            && self.shown == app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown)
            && self.focused == app.tree_visible
            && self
                .tree_selection
                .map(|(node, offset)| (node, geometry.then_some(offset)))
                == app.tree_cache.as_ref().and_then(|tree| {
                    tree.offsets.get(tree.cursor).map(|offset| {
                        (
                            *offset + app.source_byte_base,
                            geometry.then_some(tree.cursor.saturating_sub(tree.top)),
                        )
                    })
                })
            && self.tree_origin == app.tree_cache.as_ref().and_then(|tree| tree.state.origin)
            && self.search.as_ref().map(|(q, c, s)| (q.as_str(), *c, *s))
                == app
                    .search()
                    .map(|search| (search.query.as_str(), search.input_cursor, search.selected))
            && self
                .tree_search
                .as_ref()
                .map(|(q, c, s)| (q.as_str(), *c, *s))
                == app
                    .tree_search()
                    .map(|search| (search.query.as_str(), search.input_cursor, search.selected))
    }
    pub(in crate::tui) fn restore(
        self,
        app: &mut App,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        self.restore_with_buffer(app, permit, true)
    }
    pub(in crate::tui) fn restore_window(
        self,
        app: &mut App,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        self.restore_with_buffer(app, permit, false)
    }
    fn restore_with_buffer(
        self,
        app: &mut App,
        permit: &WorkerPermit,
        buffer_state: bool,
    ) -> Result<(), String> {
        let map = LineMap::new(&self.source, &app.source, permit)?;
        let old_outline = buffer_outline_items(&self.source, self.drawers, app.major_mode, true);
        permit.check()?;
        let new_outline = buffer_outline_items(&app.source, self.drawers, app.major_mode, true);
        permit.check()?;
        fn key(entry: &OutlineItem) -> (Option<&str>, &str, bool) {
            match entry.id.as_deref() {
                Some(id) => (Some(id), "", false),
                None => (None, &entry.path, entry.preamble),
            }
        }
        let indices = unique_matches(
            &old_outline.iter().map(key).collect::<Vec<_>>(),
            &new_outline.iter().map(key).collect::<Vec<_>>(),
            permit,
        )?;
        let headings: std::collections::HashMap<_, _> = old_outline
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                (
                    entry.offset,
                    indices[index].map(|next| new_outline[next].offset),
                )
            })
            .collect();
        let heading = |offset: usize| headings.get(&offset).copied().flatten();
        let mut folds = Folds::new();
        for (offset, kind) in self.folded.iter() {
            permit.check()?;
            let mapped = if headings.contains_key(&offset) {
                heading(offset)
            } else {
                map.mapped_line(map.old_line(offset))
                    .and_then(|line| map.offset(line))
            };
            if let Some(offset) = mapped {
                folds.set(offset, Some(kind));
            }
        }
        let narrowed = self.narrowed.and_then(|offset| {
            let mut index = old_outline
                .partition_point(|entry| entry.offset <= offset)
                .checked_sub(1)?;
            loop {
                if let Some(offset) = heading(old_outline[index].offset) {
                    break Some(offset);
                }
                match old_outline[index].parent {
                    Some(parent) => index = parent,
                    None => break None,
                }
            }
        });
        let remap_mark = |mut mark: Mark| {
            let mapped_line = self
                .source
                .facts()
                .source_line_offsets
                .get(mark.source_line.saturating_sub(1))
                .and_then(|offset| self.source.origins().resolve(*offset))
                .and_then(|origin| {
                    app.buffer
                        .document
                        .origins()
                        .rebase(&origin, permit)
                        .ok()
                        .flatten()
                })
                .map(|offset| map.new_line(offset))
                .or_else(|| map.mapped_line(mark.source_line));
            mark.heading_offset = if mapped_line.is_some() {
                None
            } else {
                mark.heading_offset.and_then(heading)
            };
            mark.source_line = mapped_line.unwrap_or_else(|| map.point(mark.source_line));
            mark.source_column = map.column(mark.source_line, mark.source_column);
            if mapped_line.is_none() {
                mark.visual_row = 0;
            }
            mark
        };
        let mut mark = remap_mark(self.mark);
        if let Some(offset) = narrowed {
            let index = new_outline.partition_point(|entry| entry.offset <= offset) - 1;
            let level = new_outline[index].level;
            let end = new_outline[index + 1..]
                .iter()
                .find(|entry| entry.level <= level)
                .map_or(app.source.len(), |entry| entry.offset);
            mark.source_line = mark
                .source_line
                .clamp(map.new_line(offset), map.new_line(end.saturating_sub(1)));
            // Restore by the surviving source point, not the removed child.
            mark.heading_offset = None;
        }
        let mut marks = Vec::with_capacity(self.marks.len());
        for previous in self.marks {
            permit.check()?;
            marks.push(remap_mark(previous));
        }
        let tree_selection = self
            .tree_selection
            .and_then(|(offset, screen)| heading(offset).map(|offset| (offset, screen)));
        let tree_origin = self.tree_origin.map(remap_mark);
        drop(map);
        if buffer_state {
            app.folded = folds;
            app.show_drawers = self.drawers;
            app.buffer.shared = shared::SharedDocumentState::new(app.folded.clone(), self.drawers);
            app.fold_snapshot = app.folded.clone();
            app.drawer_snapshot = self.drawers;
        }
        app.narrowed_to = narrowed;
        app.narrow_range = None;
        app.companion_preview = self.shown;
        app.reflow(app.width, app.height);
        permit.check()?;
        let saved = FileMark {
            path: app.path.clone(),
            revision: None,
            mark,
        };
        buffer::LandOnMark::restore_on_mark(app, &saved);
        if buffer_state {
            app.buffer.marks = marks.into();
        }
        if self.shown {
            app.enter_tree();
        }
        if let Some(tree) = app.tree_cache.as_mut() {
            if let Some((offset, screen)) = tree_selection {
                if let Some(entry) = tree.offsets.iter().position(|found| *found == offset) {
                    tree.cursor = entry;
                    tree.top = entry.saturating_sub(screen);
                    tree.state.previewed = Some(entry);
                }
            }
            tree.state.origin = tree_origin;
        }
        app.tree_visible = self.focused && self.shown;
        Ok(())
    }
}

/// Reload captures local edits as well as canonical peer edits, and keeps the
/// retained rendered rows coherent if publication subsequently rejects them.
fn refresh_for_reload(app: &mut App) {
    let edited = app.folded != app.fold_snapshot || app.show_drawers != app.drawer_snapshot;
    app.refresh_buffer_state();
    if edited {
        app.synchronize_buffer_state();
        app.reflow(app.width, app.height);
    }
}
