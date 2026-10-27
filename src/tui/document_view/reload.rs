//! Shared document window restoration for content and geometry workers.
use super::*;
use crate::position::{unique_matches, LineMap};
use crate::tui::async_open::WorkerPermit;

/// Geometry captured from ordinary rows or the bounded preview's body rows.
#[derive(Clone, Copy, PartialEq, Eq)]
struct GeometryViewport {
    wheel: bool,
    preview: bool,
}
impl GeometryViewport {
    fn capture(app: &App) -> Self {
        Self {
            wheel: app
                .viewport_preview
                .as_ref()
                .is_some_and(|preview| preview.wheel_scrolled),
            preview: app.viewport_preview.is_some(),
        }
    }
}

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    geometry_window: bool,
    geometry_viewport: GeometryViewport,
    size: (usize, usize),
    link_preview_enabled: bool,
    link_preview_space: window::LinkPreviewSpace,
    link_preview_covered: bool,
    link_preview_min_columns: usize,
    search: Option<super::search_transfer::Capture>,
    tree_search: Option<super::super::state_transfer::TreeSearchCapture>,
    source: OutlineDocument,
    buffer: Arc<super::super::state_transfer::BufferLayout<Folds, Mark>>,
    drawers: bool,
    fill_column: Option<usize>,
    layout: super::super::state_transfer::Layout<Mark>,
}
impl State {
    pub(in crate::tui) fn capture(app: &mut App, partial: bool) -> Self {
        Self::capture_with(app, partial, None, false)
    }
    fn capture_with(
        app: &mut App,
        partial: bool,
        shared: Option<Arc<super::super::state_transfer::BufferLayout<Folds, Mark>>>,
        geometry: bool,
    ) -> Self {
        if geometry {
            app.synchronize_buffer_state();
        } else {
            refresh_for_reload(app);
        }
        let drawers = app.show_drawers;
        let buffer = shared.unwrap_or_else(|| {
            let (folded, _) = app.reload_fold_snapshot();
            Arc::new(super::super::state_transfer::BufferLayout {
                folds: folded,
                marks: app.buffer.marks().snapshot(),
            })
        });
        let narrowed = app
            .narrowed_to
            .map(|offset| offset + app.source_byte_base)
            .or_else(|| partial.then_some(app.source_byte_base));
        Self {
            fold_revision: app.fold_generation,
            geometry_window: geometry,
            geometry_viewport: GeometryViewport::capture(app),
            size: (app.width, app.height),
            link_preview_enabled: app.link_preview.is_some(),
            link_preview_space: app.link_preview_space,
            link_preview_covered: app.link_preview_covered,
            link_preview_min_columns: app.link_preview_min_columns,
            search: super::search_transfer::Capture::new(app),
            tree_search: app.tree_search().map(|search| {
                super::super::state_transfer::TreeSearchCapture::new(search, |row| {
                    app.tree_cache
                        .as_ref()?
                        .offsets
                        .get(row)
                        .map(|offset| offset + app.source_byte_base)
                })
            }),
            source: app.buffer.prepared_document().clone(),
            buffer,
            drawers,
            fill_column: app.buffer.shared_state().fill_column(),
            layout: capture_layout(app, narrowed),
        }
    }
    pub(in crate::tui) fn same_preparation(&self, app: &App) -> bool {
        self.source.shares_prepared(app.buffer.prepared_document())
    }
    pub(in crate::tui) fn capture_geometry(app: &mut App) -> Self {
        let mut state = Self::capture_with(app, false, None, true);
        state.layout = capture_geometry_layout(app, state.layout.scope);
        state
    }
    pub(in crate::tui) fn capture_window(app: &mut App, partial: bool, primary: &Self) -> Self {
        Self::capture_with(app, partial, Some(primary.buffer.clone()), false)
    }
    pub(in crate::tui) fn still_current(
        &self,
        app: &mut App,
        partial: bool,
        geometry: bool,
    ) -> bool {
        if self.geometry_window {
            app.synchronize_buffer_state();
        } else {
            refresh_for_reload(app);
        }
        let narrowed = app
            .narrowed_to
            .map(|offset| offset + app.source_byte_base)
            .or_else(|| partial.then_some(app.source_byte_base));
        let current_layout = if self.geometry_window {
            capture_geometry_layout(app, narrowed)
        } else {
            capture_layout(app, narrowed)
        };
        self.link_preview_enabled == app.link_preview.is_some()
            && self.link_preview_min_columns == app.link_preview_min_columns
            && self.link_preview_space == app.link_preview_space
            && self.link_preview_covered == app.link_preview_covered
            && self.fold_revision == app.fold_generation
            && (!self.geometry_window || self.geometry_viewport == GeometryViewport::capture(app))
            && (!geometry || self.size == (app.width, app.height))
            && match (&self.layout.point, &current_layout.point) {
                (
                    super::super::state_transfer::Point::Leading(left),
                    super::super::state_transfer::Point::Leading(right),
                ) => left == right,
                (
                    super::super::state_transfer::Point::Source(saved),
                    super::super::state_transfer::Point::Source(mark),
                ) => {
                    if geometry {
                        saved == mark
                    } else {
                        saved.exact == mark.exact
                            && saved.source_line == mark.source_line
                            && saved.source_column == mark.source_column
                    }
                }
                _ => false,
            }
            && self
                .layout
                .viewport
                .matches(&current_layout.viewport, |left, right| {
                    if geometry {
                        left == right
                    } else {
                        left.exact == right.exact
                            && left.source_line == right.source_line
                            && left.source_column == right.source_column
                    }
                })
            && app.buffer.marks().matches(&self.buffer.marks)
            && self.layout.scope == narrowed
            && self.layout.companion.shown
                == app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown)
            && self.layout.companion.focused == app.tree_visible
            && self
                .layout
                .companion
                .selection
                .map(|(node, offset)| (node, geometry.then_some(offset)))
                == app.tree_cache.as_ref().and_then(|tree| {
                    tree.offsets.get(tree.cursor).map(|offset| {
                        (
                            *offset + app.source_byte_base,
                            geometry.then_some(tree.cursor.saturating_sub(tree.top)),
                        )
                    })
                })
            && self.layout.companion.accepting
                == app
                    .tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.accepting)
            && self.layout.companion.hide_after_accept
                == app
                    .tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.hide_after_accept)
            && self.layout.companion.origin
                == app
                    .tree_cache
                    .as_ref()
                    .and_then(|tree| tree.state.origin.clone())
            && self
                .search
                .as_ref()
                .map_or(app.search().is_none(), |capture| capture.still_current(app))
            && self
                .tree_search
                .as_ref()
                .map_or(app.tree_search().is_none(), |capture| {
                    app.tree_search().is_some_and(|search| {
                        capture.still_current(search, |row| {
                            app.tree_cache
                                .as_ref()?
                                .offsets
                                .get(row)
                                .map(|offset| offset + app.source_byte_base)
                        })
                    })
                })
    }
    fn positions(&self) -> impl Iterator<Item = Mark> + '_ {
        use super::super::state_transfer::{Point, Viewport};
        [
            match self.layout.point.clone() {
                Point::Source(mark) => Some(mark),
                Point::Leading(_) => None,
            },
            match self.layout.viewport.clone() {
                Viewport::Source(mark, _) => Some(mark),
                _ => None,
            },
            self.layout.companion.origin.clone(),
        ]
        .into_iter()
        .flatten()
        .chain(self.search.iter().flat_map(|capture| capture.positions()))
    }
    pub(in crate::tui) fn restore_with_map(
        &self,
        app: &mut App,
        map: &Map<'_>,
        permit: &WorkerPermit,
        buffer_state: bool,
    ) -> Result<(), String> {
        permit.check()?;
        use super::super::state_transfer::{mapped_folds, Point};
        let mut layout = self.layout.mapped(
            |mark| map.mark(mark, permit),
            |key| map.nodes.node(key),
            |key| map.nodes.scope(key),
        )?;
        let mut mark = point_mark(&layout);
        if let Some(offset) = layout.scope {
            let index = map
                .new_outline
                .partition_point(|entry| entry.offset <= offset)
                - 1;
            let level = map.new_outline[index].level;
            let mut end = app.source.len();
            for entry in &map.new_outline[index + 1..] {
                permit.check()?;
                if entry.level <= level {
                    end = entry.offset;
                    break;
                }
            }
            mark.source_line = mark.source_line.clamp(
                map.lines.new_line(offset),
                map.lines.new_line(end.saturating_sub(1)),
            );
            mark.heading_offset = None;
            layout.point = Point::Source(mark.clone());
        }
        if buffer_state {
            app.folded = mapped_folds(
                &self.buffer.folds,
                |offset| {
                    if map.nodes.contains(offset) {
                        map.nodes.node(offset)
                    } else {
                        map.lines
                            .mapped_line(map.lines.old_line(offset))
                            .and_then(|line| map.lines.offset(line))
                    }
                },
                permit,
            )?;
            self.apply_drawer_policy(app, permit)?;
            app.buffer.shared = shared::SharedDocumentState::with_fill_column(
                app.folded.clone(),
                self.drawers,
                self.fill_column,
            );
            app.fold_snapshot = app.folded.clone();
            app.drawer_snapshot = self.drawers;
            if let Some(fill_column) = self.fill_column {
                app.paragraph_layout = app.paragraph_layout.with_fill_column(fill_column);
            }
            let mut marks = Vec::with_capacity(self.buffer.marks.len());
            for mark in self.buffer.marks.iter().cloned() {
                permit.check()?;
                if mark.exact.is_some() {
                    if let Some(mark) = map.unique_mark(mark, permit)? {
                        marks.push(mark);
                    }
                } else {
                    marks.push(map.mark(mark, permit)?);
                }
            }
            app.buffer.install_fresh_marks(marks);
        }
        // Retain the minor-mode intent, not the old preview's origin, selection,
        // cached providers or pending jobs. The next poll derives fresh facts
        // from this replacement document. Geometry adoption moves the live
        // companion separately and never constructs a replacement here.
        if self.link_preview_enabled != app.link_preview.is_some() {
            app.toggle_link_preview();
        }
        self.restore_projection(app, layout, mark.clone(), map, permit, true)
    }

    /// Geometry preserves canonical source coordinates; no content map is built.
    pub(in crate::tui) fn prepare_geometry(
        &self,
        app: &mut App,
        landing: Option<usize>,
        permit: &WorkerPermit,
    ) -> Result<Folds, String> {
        permit.check()?;
        let base = app.source_byte_base;
        let end = base + app.source.len();
        let canonical = |offset: usize| (base..end).contains(&offset).then_some(offset);
        let mut layout = self.layout.mapped(
            Ok::<Mark, String>,
            |offset| canonical(offset).map(|offset| offset - base),
            |offset| canonical(offset).map(|offset| offset - base),
        )?;
        if let Some(line) = landing {
            layout.point = super::super::state_transfer::Point::Source(Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: line,
                source_column: 1,
                visual_row: 0,
                screen_offset: point_mark(&layout).screen_offset,
            });
        }
        let mark = point_mark(&layout);
        let baseline = super::super::state_transfer::mapped_folds(
            &self.buffer.folds,
            |offset| {
                offset
                    .checked_sub(base)
                    .filter(|offset| *offset < app.source.len())
            },
            permit,
        )?;
        let mut folded = baseline.clone();
        let old_end = self.source.len();
        use crate::tui::fold_state::FoldSnapshot;
        app.folded.try_visit(|offset, value| {
            permit.check()?;
            if base + offset >= old_end {
                folded.assign(offset, Some(value));
            }
            Ok::<(), String>(())
        })?;
        // An incoming attached facade may share the live fold authority.
        // Worker synchronization is provisional until checked installation.
        app.buffer.shared = shared::SharedDocumentState::with_fill_column(
            self.buffer.folds.clone(),
            self.drawers,
            self.fill_column,
        );
        app.fold_snapshot = baseline.clone();
        app.drawer_snapshot = self.drawers;
        app.fold_generation = u64::MAX;
        app.link_preview_space = self.link_preview_space;
        app.link_preview_covered = self.link_preview_covered;
        app.link_preview_min_columns = self.link_preview_min_columns;
        let reflow = app.folded != folded
            || app.show_drawers != self.drawers
            || app.narrowed_to != layout.scope
            || app.companion_preview != layout.companion.shown
            || app.rendered_width != app.frame_layout().rects.body.width
            || app.rendered_height != app.height
            || app.theme_generation != faces::generation()
            || app.paragraph_layout.fill_column()
                != self.fill_column.unwrap_or_else(|| {
                    crate::render::ParagraphLayout::default_fill_column(app.buffer.major_mode())
                });
        app.folded = folded;
        self.apply_drawer_policy(app, permit)?;
        self.restore_projection(
            app,
            layout,
            mark,
            &GeometryPositions { start: base, end },
            permit,
            reflow,
        )?;
        Ok(baseline)
    }

    fn apply_drawer_policy(&self, app: &mut App, permit: &WorkerPermit) -> Result<(), String> {
        if app.show_drawers != self.drawers {
            permit.check()?;
            app.outline = prepared_outline_items_checked(
                app.buffer.prepared_document(),
                app.source_byte_base..app.source_byte_base + app.source.len(),
                self.drawers,
                app.source_line_base == 0,
                Some(permit),
            )?;
            app.stage_show_drawers(self.drawers);
            permit.check()?;
        }
        Ok(())
    }

    fn restore_projection(
        &self,
        app: &mut App,
        layout: super::super::state_transfer::Layout<Mark>,
        mark: Mark,
        mapping: &impl ProjectionPositions,
        permit: &WorkerPermit,
        reflow: bool,
    ) -> Result<(), String> {
        app.narrowed_to = layout.scope;
        app.narrow_range = None;
        app.companion_preview = layout.companion.shown;
        app.link_preview_space = self.link_preview_space;
        app.link_preview_covered = self.link_preview_covered;
        app.link_preview_min_columns = self.link_preview_min_columns;
        if reflow {
            app.full_plain_lines.clear();
            app.reflow(app.width, app.height);
        } else {
            // A retained candidate may already have the requested projection.
            // Restoring its scope still needs the matching row bounds.
            app.update_narrow_range();
        }
        permit.check()?;
        let saved = FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: app.buffer.path().to_path_buf(),
            revision: None,
            mark: mark.clone(),
        };
        // A surviving visible heading needs no reveal. Revealing it through the
        // mark-ring path would open its own folded body during a reload.
        if mapping.reveal_point() && app.row_for_mark(&mark).is_none() {
            buffer::LandOnMark::restore_on_mark(app, &saved);
        }
        place_rows(
            app,
            &layout,
            &mark,
            self.geometry_window.then_some(self.geometry_viewport),
        );
        app.tree_cache = (layout.companion.shown || layout.companion.selection.is_some())
            .then(|| app.build_tree());
        app.pointer_tree = None;
        if let Some(tree) = app.tree_cache.as_mut() {
            tree.state.shown = layout.companion.shown;
            if let Some((offset, screen)) = layout.companion.selection {
                if let Some(entry) = tree.offsets.iter().position(|found| *found == offset) {
                    tree.cursor = entry;
                    tree.top = entry.saturating_sub(screen);
                    tree.state.previewed = (!layout.companion.accepting).then_some(entry);
                }
            }
            tree.state.origin = layout.companion.origin;
            tree.state.accepting = layout.companion.accepting;
            tree.state.hide_after_accept = layout.companion.hide_after_accept;
        }
        // Reflow used this temporary reservation before the native tree was
        // rebuilt. The tree now owns visibility; retaining the reservation
        // would leave its pane open after HideTree clears `shown`.
        app.companion_preview = false;
        if let Some(capture) = &self.search {
            capture.restore(
                app,
                |mark| mapping.position(mark, permit),
                |mark| mapping.unique_position(mark, permit),
                |offset| Ok(mapping.fold_key(offset)),
                permit,
            )?;
        }
        if let Some(capture) = &self.tree_search {
            let offsets = app
                .tree_cache
                .as_ref()
                .map(|tree| tree.offsets.clone())
                .unwrap_or_default();
            let row = |key| {
                mapping
                    .node(key)
                    .and_then(|key| key.checked_sub(app.source_byte_base))
                    .and_then(|key| offsets.binary_search(&key).ok())
            };
            app.set_tree_search(Some(capture.restored(row)));
            app.refresh_tree_search_matches(false, Some(permit))?;
            let base = app.source_byte_base;
            if let Some(search) = app.tree_search_mut() {
                capture.select(search, |key| {
                    mapping
                        .node(key)
                        .and_then(|key| key.checked_sub(base))
                        .and_then(|key| offsets.binary_search(&key).ok())
                });
            }
            permit.check()?;
        }
        app.tree_visible = layout.companion.focused && layout.companion.shown;
        app.current_line_highlight = layout.highlight.carried_to(app.cursor);
        app.prepare_tree_rows();
        permit.check()
    }
}

/// Immutable adapters select coordinates; native owners restore window behavior.
trait ProjectionPositions {
    fn reveal_point(&self) -> bool {
        true
    }
    fn position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Mark, String>;
    fn unique_position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Option<Mark>, String>;
    fn node(&self, key: usize) -> Option<usize>;
    fn fold_key(&self, key: usize) -> Option<usize>;
}
struct GeometryPositions {
    start: usize,
    end: usize,
}
impl ProjectionPositions for GeometryPositions {
    fn reveal_point(&self) -> bool {
        false
    }
    fn position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Mark, String> {
        permit.check()?;
        Ok(mark)
    }
    fn unique_position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Option<Mark>, String> {
        self.position(mark, permit).map(Some)
    }
    fn node(&self, key: usize) -> Option<usize> {
        (self.start..self.end).contains(&key).then_some(key)
    }
    fn fold_key(&self, key: usize) -> Option<usize> {
        self.node(key)
    }
}
impl ProjectionPositions for Map<'_> {
    fn position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Mark, String> {
        self.mark(mark, permit)
    }
    fn unique_position(&self, mark: Mark, permit: &WorkerPermit) -> Result<Option<Mark>, String> {
        self.unique_mark(mark, permit)
    }
    fn node(&self, key: usize) -> Option<usize> {
        self.nodes.node(key)
    }
    fn fold_key(&self, key: usize) -> Option<usize> {
        self.fold_key(key)
    }
}

pub(in crate::tui) struct Map<'a> {
    source: &'a OutlineDocument,
    target: &'a OutlineDocument,
    origins: std::collections::HashMap<usize, Option<usize>>,
    exact: std::collections::HashMap<(usize, crate::document::Affinity), Option<usize>>,
    lines: LineMap<'a>,
    nodes: crate::position::NodeMap,
    new_outline: Vec<OutlineItem>,
}
impl<'a> Map<'a> {
    pub(in crate::tui) fn new(
        state: &'a State,
        target: &'a OutlineDocument,
        windows: &[&State],
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let source = &state.source;
        let lines = LineMap::new(source, target, permit)?;
        let old_outline = buffer_outline_items(source, state.drawers, true);
        permit.check()?;
        let new_outline = buffer_outline_items(target, state.drawers, true);
        permit.check()?;
        fn key(entry: &OutlineItem) -> (Option<&str>, &str, bool) {
            match entry.id.as_deref() {
                Some(id) => (Some(id), "", false),
                None => (None, &entry.path, entry.preamble),
            }
        }
        let matches = unique_matches(
            &old_outline.iter().map(key).collect::<Vec<_>>(),
            &new_outline.iter().map(key).collect::<Vec<_>>(),
            permit,
        )?;
        let nodes = crate::position::NodeMap::new(
            old_outline.iter().map(|entry| entry.offset).collect(),
            old_outline.iter().map(|entry| entry.parent).collect(),
            &new_outline
                .iter()
                .map(|entry| entry.offset)
                .collect::<Vec<_>>(),
            matches,
            permit,
        )?;
        let mut origins = std::collections::HashMap::new();
        let mut exact = std::collections::HashMap::new();
        let facts = source.facts();
        for mark in state
            .buffer
            .marks
            .iter()
            .cloned()
            .chain(state.positions())
            .chain(windows.iter().flat_map(|state| state.positions()))
        {
            permit.check()?;
            if let Some(position) = mark
                .exact
                .as_ref()
                .and_then(crate::position::SnapshotPosition::prepared)
                .filter(|position| position.revision() == &source.revision())
            {
                let key = (position.byte(), position.affinity());
                if let std::collections::hash_map::Entry::Vacant(entry) = exact.entry(key) {
                    let mapped = source
                        .resolve_position(position)
                        .map(|origin| target.origins().rebase(&origin, permit))
                        .transpose()?
                        .flatten();
                    entry.insert(mapped);
                }
            }
            if origins.contains_key(&mark.source_line) {
                continue;
            }
            let origin = facts
                .source_line_offsets
                .get(mark.source_line.saturating_sub(1))
                .and_then(|offset| source.origins().resolve(*offset));
            let mapped = if let Some(origin) = origin {
                target
                    .origins()
                    .rebase(&origin, permit)?
                    .map(|offset| lines.new_line(offset))
            } else {
                lines.mapped_line(mark.source_line)
            };
            origins.insert(mark.source_line, mapped);
        }
        Ok(Self {
            source,
            target,
            origins,
            exact,
            lines,
            nodes,
            new_outline,
        })
    }
    fn fold_key(&self, key: usize) -> Option<usize> {
        if self.nodes.contains(key) {
            self.nodes.node(key)
        } else {
            self.lines
                .mapped_line(self.lines.old_line(key))
                .and_then(|line| self.lines.offset(line))
        }
    }
    fn rebase_exact(&self, mark: &mut Mark) {
        let Some(old) = mark
            .exact
            .take()
            .and_then(|position| position.prepared().cloned())
        else {
            return;
        };
        if old.revision() == &self.target.revision() {
            mark.exact = Some(crate::position::SnapshotPosition::Prepared(old));
            return;
        }
        if old.revision() != &self.source.revision() {
            return;
        }
        mark.exact = self
            .exact
            .get(&(old.byte(), old.affinity()))
            .copied()
            .flatten()
            .and_then(|byte| self.target.position(byte, old.affinity()))
            .map(crate::position::SnapshotPosition::Prepared);
    }

    fn unique_mark(&self, mut mark: Mark, permit: &WorkerPermit) -> Result<Option<Mark>, String> {
        permit.check()?;
        let had_exact = mark.exact.is_some();
        self.rebase_exact(&mut mark);
        let mapped_exact = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared);
        if had_exact && mapped_exact.is_none() {
            return Ok(None);
        }
        let (line, column) = if let Some(position) = mapped_exact {
            locate_in(self.target, position.byte(), permit)?
        } else if let Some(line) = self
            .origins
            .get(&mark.source_line)
            .copied()
            .flatten()
            .or_else(|| self.lines.mapped_line(mark.source_line))
        {
            (line, self.lines.column(line, mark.source_column, permit)?)
        } else {
            return Ok(None);
        };
        mark.heading_offset = None;
        mark.source_line = line;
        mark.source_column = column;
        Ok(Some(mark))
    }
    fn mark(&self, mut mark: Mark, permit: &WorkerPermit) -> Result<Mark, String> {
        permit.check()?;
        let mapped = self.origins.get(&mark.source_line).copied().flatten();
        mark.heading_offset = if mapped.is_some() {
            None
        } else {
            mark.heading_offset
                .and_then(|offset| self.nodes.node(offset))
        };
        mark.source_line = mapped.unwrap_or_else(|| self.lines.point(mark.source_line));
        mark.source_column = self
            .lines
            .column(mark.source_line, mark.source_column, permit)?;
        self.rebase_exact(&mut mark);
        if mapped.is_none() {
            mark.visual_row = 0;
        }
        Ok(mark)
    }
}
/// One-based line and column of prepared `byte` in `target`.
fn locate_in(
    target: &OutlineDocument,
    byte: usize,
    permit: &WorkerPermit,
) -> Result<(usize, usize), String> {
    let offsets = &target.facts().source_line_offsets;
    let line = offsets.partition_point(|start| *start <= byte).max(1);
    let start = offsets[line - 1];
    let mut column = 1;
    for (index, _) in target[start..byte].chars().enumerate() {
        if index % 1024 == 0 {
            permit.check()?;
        }
        column += 1;
    }
    Ok((line, column))
}

/// The physical source position a saved mark's exact position names, and
/// its affinity, when its snapshot is not live: a prepared position resolves
/// through its own retained preparation; a literal one is a byte of its
/// resource, named `path`.
fn saved_origin(
    exact: &crate::position::SnapshotPosition,
    path: &std::path::Path,
) -> Option<(crate::document::origins::Origin, crate::document::Affinity)> {
    match exact {
        crate::position::SnapshotPosition::Prepared(position) => {
            Some((position.origin()?, position.affinity()))
        }
        crate::position::SnapshotPosition::Literal(position) => Some((
            crate::document::origins::Origin {
                source: Arc::new(crate::document::origins::Snapshot {
                    path: path.to_owned(),
                    resource: position.resource().clone(),
                }),
                offset: position.byte(),
            },
            position.affinity(),
        )),
    }
}

/// Rebase a mark saved against a snapshot that is no longer live onto
/// `target`. Reload (through [`Map`]) and the reopening of a saved location
/// (global marks, history, mode changes) share the same origin rebasing: an
/// exact position survives only where its source line is unique on both
/// snapshots, or its bytes were copied unchanged.
///
/// Fallback: a position whose anchor was removed or is ambiguous keeps no
/// byte, no heading anchor and no displayed row. It lands on its saved
/// physical line clamped into `target`, at the line start, never on a
/// guessed offset. A mark with no exact position is returned unchanged;
/// its line coordinates are all it ever had.
pub(in crate::tui) fn rebase_saved_mark(
    mut mark: Mark,
    path: &std::path::Path,
    target: &OutlineDocument,
    permit: &WorkerPermit,
) -> Result<Mark, String> {
    permit.check()?;
    let Some(exact) = mark.exact.take() else {
        return Ok(mark);
    };
    if exact
        .prepared()
        .is_some_and(|position| position.revision() == &target.revision())
    {
        mark.exact = Some(exact);
        return Ok(mark);
    }
    let rebased = match saved_origin(&exact, path) {
        Some((origin, affinity)) => {
            let mut byte = target.origins().rebase(&origin, permit)?;
            if byte.is_none() {
                // Repeated lines cannot anchor a changed file, but an
                // unchanged host keeps every byte where it was.
                let host = target.resource();
                let unchanged = match (origin.source.resource.text(), host.text()) {
                    (Ok(old), Ok(new)) => crate::position::equal(old, new, permit)?,
                    _ => false,
                };
                if unchanged {
                    let same = crate::document::origins::Origin {
                        source: Arc::new(crate::document::origins::Snapshot {
                            path: origin.source.path.clone(),
                            resource: host.clone(),
                        }),
                        offset: origin.offset,
                    };
                    byte = target.origins().rebase(&same, permit)?;
                }
            }
            byte.and_then(|byte| target.position(byte, affinity))
        }
        None => None,
    };
    mark.heading_offset = None;
    mark.line_in_heading = 0;
    if let Some(position) = rebased {
        (mark.source_line, mark.source_column) = locate_in(target, position.byte(), permit)?;
        mark.exact = Some(crate::position::SnapshotPosition::Prepared(position));
    } else {
        let lines = target.facts().source_line_offsets.len().max(1);
        mark.source_line = mark.source_line.clamp(1, lines);
        mark.source_column = 1;
        mark.visual_row = 0;
    }
    Ok(mark)
}
/// Put point and the viewport on the rows a layout captured. `geometry` is
/// present when only the window's geometry changed: the viewport
/// keeps its EOF padding and reveal policy, and a wheel-scrolled viewport stays
/// where the wheel left it.
fn place_rows(
    app: &mut App,
    layout: &super::super::state_transfer::Layout<Mark>,
    mark: &Mark,
    geometry: Option<GeometryViewport>,
) {
    let leading = leading_unmapped_rows(&app.view.source_lines);
    let (cursor, top) = layout.rows(|mark| app.row_for_mark(&mark), leading, app.cursor);
    app.cursor = cursor;
    app.retain_exact_mark(mark);
    app.top = if geometry.is_some_and(|geometry| geometry.preview) {
        // Preview offsets name painted body rows. Ordinary saved tops name
        // logical rows; use the shared header-boundary conversion once.
        let moved = if geometry.is_some_and(|geometry| geometry.wheel) {
            motion::Moved::Wheel
        } else {
            motion::Moved::Point
        };
        app.frame_layout().logical_top(top, cursor, moved)
    } else if geometry.is_some() {
        top
    } else {
        let rows = app.window_rows();
        top.clamp(rows.start, rows.max_top(motion::EndRule::Flush))
    };
    match geometry {
        Some(GeometryViewport { wheel: true, .. }) => {
            app.top = app
                .top
                .min(app.view.row_count().saturating_sub(app.viewport_height()));
        }
        Some(_) => app.keep_point_visible(),
        None => {}
    }
}

/// A window's point and viewport captured before a geometry fit replaces its
/// rows with another projection of the same section, and placed again on the
/// new rows by the same code as a worker geometry stage.
pub(in crate::tui) struct GeometryRows {
    layout: super::super::state_transfer::Layout<Mark>,
    viewport: GeometryViewport,
}
impl GeometryRows {
    pub(in crate::tui) fn capture(app: &App) -> Self {
        Self {
            layout: capture_geometry_layout(app, app.narrowed_to),
            viewport: GeometryViewport::capture(app),
        }
    }
    pub(in crate::tui) fn restore(&self, app: &mut App) {
        place_rows(
            app,
            &self.layout,
            &point_mark(&self.layout),
            Some(self.viewport),
        );
    }
}

fn point_mark(layout: &super::super::state_transfer::Layout<Mark>) -> Mark {
    match layout.point.clone() {
        super::super::state_transfer::Point::Source(mark) => mark,
        super::super::state_transfer::Point::Leading(_) => Mark {
            exact: None,
            heading_offset: None,
            line_in_heading: 0,
            source_line: 1,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        },
    }
}
fn capture_geometry_layout(
    app: &App,
    narrowed: Option<usize>,
) -> super::super::state_transfer::Layout<Mark> {
    let mut layout = capture_layout(app, narrowed);
    if let Some(preview) = &app.viewport_preview {
        use super::super::state_transfer::{Point, Viewport};
        let screen = preview.screen_offset();
        layout.viewport = Viewport::PointOffset(screen);
        if let Some(row) = preview.leading_cursor_row() {
            layout.point = Point::Leading(row);
        }
        if preview.wheel_scrolled {
            let row = preview.top.max(0) as usize;
            layout.viewport = if row < preview.leading_rows() {
                Viewport::Leading(row, screen)
            } else {
                preview
                    .top_source_line()
                    .map_or(Viewport::PointOffset(screen), |line| {
                        Viewport::Source(
                            Mark {
                                exact: None,
                                heading_offset: None,
                                line_in_heading: 0,
                                source_line: line + app.source_line_base,
                                source_column: 1,
                                visual_row: 0,
                                screen_offset: 0,
                            },
                            screen,
                        )
                    })
            };
        }
    }
    layout
}

pub(super) fn capture_layout(
    app: &App,
    narrowed: Option<usize>,
) -> super::super::state_transfer::Layout<Mark> {
    use super::super::state_transfer::{Companion, Layout, Point, Viewport};
    let mark = app.current_mark().unwrap_or(Mark {
        exact: None,
        heading_offset: None,
        line_in_heading: 0,
        source_line: 1,
        source_column: 1,
        visual_row: 0,
        screen_offset: 0,
    });
    let viewport = if app.top < leading_unmapped_rows(&app.view.source_lines) {
        Viewport::Leading(app.top, mark.screen_offset)
    } else {
        app.mark_at(app.top, app.top)
            .map_or(Viewport::PointOffset(mark.screen_offset), |top| {
                Viewport::Source(top, mark.screen_offset)
            })
    };
    Layout {
        point: if app.cursor < leading_unmapped_rows(&app.view.source_lines) {
            Point::Leading(app.cursor)
        } else {
            Point::Source(mark)
        },
        viewport,
        scope: narrowed,
        companion: Companion {
            shown: app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown),
            focused: app.tree_visible,
            selection: app.tree_cache.as_ref().and_then(|tree| {
                tree.offsets.get(tree.cursor).map(|offset| {
                    (
                        *offset + app.source_byte_base,
                        tree.cursor.saturating_sub(tree.top),
                    )
                })
            }),
            origin: app
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.state.origin.clone()),
            accepting: app
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.accepting),
            hide_after_accept: app
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.hide_after_accept),
        },
        highlight: app
            .current_line_highlight
            .observed_at(app.cursor, app.line_context()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::WorkerJob;

    #[test]
    fn c307_content_capture_rejects_same_byte_changed_affinity() {
        let mut app = App::new("* H\nselected body\n", Path::new("affinity.org"), 54, 30);
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".into();
        app.select_search_match(false);
        app.wait_for_search_work();
        app.take_search();
        let position = app.source_point().unwrap();
        let byte = position.byte();
        let changed_affinity = match position.affinity() {
            crate::document::Affinity::Before => crate::document::Affinity::After,
            crate::document::Affinity::After => crate::document::Affinity::Before,
        };
        let state = State::capture(&mut app, false);
        assert!(state.still_current(&mut app, false, false));
        app.point = app
            .buffer
            .prepared_document()
            .position(byte, changed_affinity);
        assert!(!state.still_current(&mut app, false, false));
    }

    #[test]
    fn c307_exact_saved_marks_rebase_by_occurrence_or_refuse_ambiguity() {
        use crate::document::origins::{Mapping, Origins, Run, Snapshot};
        use crate::document::{Literals, Projection};
        let member = Arc::new(Snapshot {
            path: PathBuf::from("member.org"),
            resource: crate::resource::ResourceData::new("λ selected\n".as_bytes().to_vec(), None),
        });
        let make = |text: &str| {
            let rows = text
                .match_indices("λ selected\n")
                .map(|(start, row)| Run {
                    prepared: start..start + row.len(),
                    source: member.clone(),
                    mapping: Mapping::Copied { start: 0 },
                })
                .collect();
            OutlineDocument::from_projection(
                &crate::mode::ORG_MODE,
                Projection {
                    appearance: Vec::new(),
                    actions: Default::default(),
                    text: std::borrow::Cow::Borrowed(text),
                    literals: Literals::default(),
                    origins: Some(Origins::new(text, rows).unwrap()),
                },
            )
            .unwrap()
        };
        let old = make("* H\nλ selected\n");
        let mut previous = App::from_document(&old, Path::new("host.org"), 54, 30);
        previous.start_search(1);
        previous.search_mut().unwrap().query = "selected".into();
        previous.select_search_match(false);
        previous.wait_for_search_work();
        previous.take_search();
        let saved = previous.current_mark().unwrap();
        previous.buffer.marks().push(saved.clone());
        let state = State::capture(&mut previous, false);
        let permit = WorkerPermit::for_test();
        let new = make("* New\npreamble\nλ selected\n");
        let map = Map::new(&state, &new, &[], &permit).unwrap();
        let mapped = map.unique_mark(saved.clone(), &permit).unwrap().unwrap();
        let position = mapped.exact.unwrap();
        let position = position.prepared().unwrap();
        assert_eq!(
            new.resolve_position(position).unwrap().line_column(),
            (1, 11)
        );
        assert_eq!(
            position.byte(),
            new.find("selected").unwrap() + "selected".len()
        );
        let repeated = make("* H\nλ selected\n* Again\nλ selected\n");
        let map = Map::new(&state, &repeated, &[], &permit).unwrap();
        assert!(map.unique_mark(saved, &permit).unwrap().is_none());
    }

    fn mark_at(app: &mut App, byte: usize) -> Mark {
        app.point = app
            .buffer
            .prepared_document()
            .position(byte, crate::document::Affinity::Before);
        app.current_mark().unwrap()
    }

    #[test]
    fn saved_marks_rebase_by_unique_line_or_clamp_without_guessing() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("saved.org");
        let old = "* A\nsame\nsame\nunique line\n";
        let mut app = App::new(old, path, 40, 12);
        let unique = mark_at(&mut app, old.find("unique").unwrap() + 3);
        let repeated = mark_at(&mut app, old.rfind("same").unwrap() + 2);
        let blank_heading = Mark {
            heading_offset: Some(0),
            line_in_heading: 1,
            ..repeated.clone()
        };
        // A unique insertion before the mark moves it by exactly that much.
        let inserted = format!("one\ntwo\n{old}");
        let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, &inserted, path);
        let moved = rebase_saved_mark(unique.clone(), path, &target, &permit).unwrap();
        assert_eq!((moved.source_line, moved.source_column), (6, 4));
        assert_eq!(
            moved.exact.as_ref().unwrap().prepared().unwrap().byte(),
            inserted.find("unique").unwrap() + 3
        );
        assert_eq!(moved.heading_offset, None);
        // Repeated lines cannot anchor a changed file: the saved line is
        // clamped, with no byte, heading anchor or column kept.
        let changed = format!("{old}more\n");
        let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, &changed, path);
        let lost = rebase_saved_mark(blank_heading, path, &target, &permit).unwrap();
        assert!(lost.exact.is_none() && lost.heading_offset.is_none());
        assert_eq!((lost.source_line, lost.source_column), (3, 1));
        let tiny = OutlineDocument::from_source(&crate::mode::ORG_MODE, "* A\n", path);
        let clamped = rebase_saved_mark(repeated.clone(), path, &tiny, &permit).unwrap();
        assert_eq!(clamped.source_line, 1);
        // An unchanged file keeps each byte even on repeated lines.
        let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, old, path);
        let same = rebase_saved_mark(repeated.clone(), path, &target, &permit).unwrap();
        assert_eq!(
            same.exact.as_ref().unwrap().prepared().unwrap().byte(),
            old.rfind("same").unwrap() + 2
        );
        assert_eq!(same.source_line, repeated.source_line);
        // The target's own positions are already exact.
        let current = rebase_saved_mark(same.clone(), path, &target, &permit).unwrap();
        assert_eq!(current, same);
    }

    /// Org text prepared from a member whose physical lines differ from the
    /// prepared ones, as an include or a sanitized row would.
    fn transformed(
        text: &str,
        member: &Arc<crate::document::origins::Snapshot>,
    ) -> OutlineDocument {
        use crate::document::origins::{Mapping, Origins, Run};
        use crate::document::{Literals, Projection};
        let rows = text
            .match_indices("λ selected\n")
            .map(|(start, row)| Run {
                prepared: start..start + row.len(),
                source: member.clone(),
                mapping: Mapping::Copied { start: 0 },
            })
            .collect();
        OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(text),
                literals: Literals::default(),
                origins: Some(Origins::new(text, rows).unwrap()),
            },
        )
        .unwrap()
    }

    #[test]
    fn a_mode_change_converts_positions_through_their_origins() {
        let permit = WorkerPermit::for_test();
        let member = Arc::new(crate::document::origins::Snapshot {
            path: PathBuf::from("member.org"),
            resource: crate::resource::ResourceData::new("λ selected\n".as_bytes().to_vec(), None),
        });
        let old = transformed("* H\nλ selected\n", &member);
        let mut app = App::from_document(&old, Path::new("member.org"), 54, 30);
        let byte = old.find("selected").unwrap();
        let prepared = mark_at(&mut app, byte);
        assert_eq!(
            prepared.source_line, 2,
            "prepared line, not the physical one"
        );
        // Prepared Org position to the raw source view: the physical byte.
        let saved = FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: PathBuf::from("member.org"),
            revision: None,
            mark: prepared,
        };
        let literal = saved.source_mark();
        assert_eq!((literal.line, literal.column), (1, 3));
        let exact = literal.exact.clone().expect("copied bytes prove the byte");
        assert!(exact.belongs_to(&member.resource));
        assert_eq!(exact.byte(), "λ ".len());
        // And back: the literal byte finds its prepared byte in another
        // preparation of the same member, whatever its prepared lines.
        let target = transformed("* New\npreamble\nλ selected\n", &member);
        let back = rebase_saved_mark(
            Mark::from(crate::tui::SourceMark {
                exact: Some(exact),
                ..literal.clone()
            }),
            Path::new("member.org"),
            &target,
            &permit,
        )
        .unwrap();
        assert_eq!(back.source_line, 3);
        assert_eq!(
            back.exact.unwrap().prepared().unwrap().byte(),
            target.find("selected").unwrap()
        );
        // With no proof (no exact position) only the physical coordinates
        // remain: a literal-less saved mark stays as saved.
        let bare = Mark {
            exact: None,
            heading_offset: None,
            line_in_heading: 0,
            source_line: literal.line,
            source_column: literal.column,
            visual_row: 0,
            screen_offset: 0,
        };
        assert_eq!(
            rebase_saved_mark(bare.clone(), Path::new("member.org"), &target, &permit).unwrap(),
            bare
        );
    }

    #[test]
    fn restored_isearch_line_faces_follow_mapped_interior_origin() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("origin-reload.org");
        let old = format!(
            "* Heading\n- needle BEFORE\n- gap\n- needle ORIGIN {} needle\n- gap\n- needle AFTER\n",
            "padding ".repeat(7)
        );
        let inserted = format!("intro\n\n{old}");
        for width in [100, 54] {
            let mut previous = App::new(&old, path, width, 30);
            let row = previous.view.row_for_line(4).unwrap();
            previous.set_point_row(row);
            previous.set_prepared_point_from_row_byte(
                row,
                previous.view.plain_row(row).find("ORIGIN").unwrap(),
            );
            previous.start_search(1);
            previous.search_mut().unwrap().query = "needle".into();
            previous.refresh_search();
            previous.wait_for_search_work();
            previous.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
            for (text, origin, expected) in [
                (
                    &inserted,
                    6,
                    vec![(4, true), (6, false), (6, false), (8, false)],
                ),
                (&old, 4, vec![(2, true), (4, false), (4, false), (6, false)]),
            ] {
                let state = State::capture(&mut previous, false);
                let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, text, path);
                let mut restored = App::from_document(&target, path, width, 30);
                let map = Map::new(&state, &target, &[], &permit).unwrap();
                state
                    .restore_with_map(&mut restored, &map, &permit, true)
                    .unwrap();
                let mark = restored.search().unwrap().origin_mark.as_ref().unwrap();
                assert_eq!(mark.source_line, origin);
                assert!(mark.source_column > 1);
                let mut canvas = Canvas::new(width, 30);
                restored.draw(&mut canvas).unwrap();
                let rect = restored.frame_layout().panel.candidates;
                assert_eq!(
                    crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                    expected
                );
                previous = restored;
            }
        }
    }

    #[test]
    fn changed_content_retains_preview_intent_and_can_disable_it() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("preview-reload.org");
        for width in [100, 54] {
            let old = "* Root\n[[file:old.org][Old target]]\n";
            let new = "* Root\n[[file:new.org][New target]]\n";
            let mut previous = App::new(old, path, width, 30);
            previous.set_point_row(previous.view.row_for_line(2).unwrap());
            previous.toggle_link_preview();
            previous.poll_link_preview(false, std::time::Duration::ZERO);
            let state = State::capture(&mut previous, false);
            let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, new, path);
            let mut refreshed = App::from_document(&target, path, width, 30);
            let map = Map::new(&state, &target, &[], &permit).unwrap();
            state
                .restore_with_map(&mut refreshed, &map, &permit, true)
                .unwrap();
            assert!(refreshed.link_preview.is_some());
            assert!(!refreshed.link_preview_waiting());
            assert_eq!(
                crate::tui::buffer::LineLinks::preview_link(&refreshed, true)
                    .unwrap()
                    .target,
                "file:new.org"
            );
            refreshed.poll_link_preview(false, std::time::Duration::ZERO);
            assert!(refreshed.frame_layout().link_preview.is_some());
            refreshed.toggle_link_preview();
            refreshed.reflow(width, 30);
            assert!(refreshed.link_preview.is_none());
            assert!(refreshed.frame_layout().link_preview.is_none());
        }
    }

    #[test]
    fn preview_toggle_invalidates_pending_refresh_without_placement_change() {
        let mut app = App::new("* Root\n", Path::new("preview-toggle.org"), 100, 30);
        let off = State::capture(&mut app, false);
        app.toggle_link_preview();
        assert!(!off.still_current(&mut app, false, true));
        let on = State::capture(&mut app, false);
        app.toggle_link_preview();
        assert!(!on.still_current(&mut app, false, true));
    }

    #[test]
    fn shared_refresh_keeps_peer_preview_modes_independent() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("peer-preview-reload.org");
        let old = "* Root\n[[file:old.org][Target]]\n";
        let mut primary = App::new(old, path, 100, 30);
        let mut peer = primary.attached_view(54, 30, None);
        primary.toggle_link_preview();
        primary.poll_link_preview(false, std::time::Duration::ZERO);
        let state = State::capture(&mut primary, false);
        let peer_state = State::capture_window(&mut peer, false, &state);
        let target = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* Root\n[[file:new.org][Target]]\n",
            path,
        );
        let map = Map::new(&state, &target, &[&peer_state], &permit).unwrap();
        let mut refreshed = App::from_document(&target, path, 100, 30);
        state
            .restore_with_map(&mut refreshed, &map, &permit, true)
            .unwrap();
        let mut refreshed_peer = refreshed.attached_view(54, 30, None);
        peer_state
            .restore_with_map(&mut refreshed_peer, &map, &permit, false)
            .unwrap();
        assert!(refreshed.link_preview.is_some());
        assert!(refreshed_peer.link_preview.is_none());
        assert!(refreshed_peer.frame_layout().link_preview.is_none());
    }

    #[test]
    fn replaced_document_and_virtual_packet_release_tree_reservation_after_hide() {
        let permit = WorkerPermit::for_test();
        for name in ["outline-reload.org", "ov+cards://list"] {
            let path = Path::new(name);
            let old = OutlineDocument::from_source(
                &crate::mode::ORG_MODE,
                "* First\nbody\n* Second\nbody\n",
                path,
            );
            let mut primary = App::from_document(&old, path, 100, 30);
            let mut peer = primary.attached_view(54, 30, None);
            primary.enter_tree();
            peer.enter_tree();
            // A visible companion may remain open while contents has focus.
            window::companion_command(&mut peer, keymap::Command::ToggleTree);
            assert!(primary.tree_visible);
            assert!(!peer.tree_visible);
            assert!(peer.tree_cache.as_ref().unwrap().state.shown);

            let state = State::capture(&mut primary, false);
            let peer_state = State::capture_window(&mut peer, false, &state);
            let target = OutlineDocument::from_source(
                &crate::mode::ORG_MODE,
                "* Added\nnew body\n* First\nbody\n* Second\nbody\n",
                path,
            );
            let map = Map::new(&state, &target, &[&peer_state], &permit).unwrap();
            let mut refreshed = App::from_document(&target, path, 100, 30);
            state
                .restore_with_map(&mut refreshed, &map, &permit, true)
                .unwrap();
            let mut refreshed_peer = refreshed.attached_view(54, 30, None);
            peer_state
                .restore_with_map(&mut refreshed_peer, &map, &permit, false)
                .unwrap();

            for (app, focused) in [(&mut refreshed, true), (&mut refreshed_peer, false)] {
                assert_eq!(app.tree_visible, focused);
                assert!(app.tree_cache.as_ref().unwrap().state.shown);
                assert!(!app.companion_preview);
                assert!(window::companion_command(app, keymap::Command::HideTree));
                assert!(!app.tree_visible);
                assert!(!app.tree_cache.as_ref().unwrap().state.shown);
                assert!(app.frame_layout().companion.is_none());
            }
        }
    }

    #[test]
    fn changed_content_keeps_the_viewport_inside_narrowing() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("narrowed-reload.org");
        for width in [100, 54] {
            let old = "#+title: Before\n* Earlier\nearlier body\n* Focus\nfocus body\n** Child\nchild body\n* Later\nlater body\n";
            let new = format!("inserted preamble\n{old}");
            let mut previous = App::new(old, path, width, 30);
            previous.select_heading(old.find("* Focus").unwrap());
            previous.zoom_content().unwrap();
            let state = State::capture(&mut previous, false);
            let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, &new, path);
            let mut refreshed = App::from_document(&target, path, width, 30);
            let map = Map::new(&state, &target, &[], &permit).unwrap();
            state
                .restore_with_map(&mut refreshed, &map, &permit, true)
                .unwrap();
            assert_eq!(refreshed.narrowed_to, Some(new.find("* Focus").unwrap()));
            let rows = refreshed.window_rows();
            assert!(rows.start > 0);
            assert!(refreshed.top >= rows.start);
            assert!(refreshed.top <= rows.max_top(motion::EndRule::Flush));
            assert_eq!(refreshed.current_mark().unwrap().source_line, 5);
        }
    }

    #[test]
    fn changed_content_keeps_the_focused_heading_folded() {
        let permit = WorkerPermit::for_test();
        let path = Path::new("folded-reload.org");
        for width in [100, 54] {
            let old = "* Before\nbody\n* Focus\nfocus body\n** Child\nchild body\n* After\nlast\n";
            let new = "inserted preamble\n* Before\nbody\n* Focus\nfocus body\n** Child\nchild body\n* After\nlast\n";
            let mut previous = App::new(old, path, width, 30);
            let focused = old.find("* Focus").unwrap();
            previous
                .folded
                .set(focused, Some(crate::folds::Fold::Subtree));
            previous.synchronize_buffer_state();
            previous.reflow(width, 30);
            previous.set_point_row(previous.view.row_for_line(3).unwrap());
            let state = State::capture(&mut previous, false);
            let target = OutlineDocument::from_source(&crate::mode::ORG_MODE, new, path);
            let mut refreshed = App::from_document(&target, path, width, 30);
            let map = Map::new(&state, &target, &[], &permit).unwrap();
            state
                .restore_with_map(&mut refreshed, &map, &permit, true)
                .unwrap();
            assert_eq!(refreshed.current_mark().unwrap().source_line, 4);
            assert_eq!(
                refreshed.folded.get(new.find("* Focus").unwrap()),
                Some(crate::folds::Fold::Subtree)
            );
            assert!(refreshed.view.row_for_line(5).is_none());
        }
    }

    #[test]
    fn search_transfer_section_to_whole_keeps_canonical_undo_and_return() {
        let job = WorkerJob::spawn("Section search transfer", |permit| {
            let raw =
                "#+title: Whole\n* A\na body\n* B\n** B1\nb1 body\n** B2\nb2 body\n* C\nc body\n";
            let path = Path::new("section-transfer.org");
            let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
            let start = raw.find("* B\n").unwrap();
            let end = raw.find("* C\n").unwrap();
            let mut partial = App::from_document(&document.section(start..end), path, 80, 24);
            partial.source_byte_base = start;
            partial.source_line_base = raw[..start].lines().count();
            partial.folded.set(0, Some(crate::folds::Fold::Subtree));
            partial.synchronize_buffer_state();
            partial.reflow(80, 24);
            partial.start_outline_search();
            partial.search_mut().unwrap().query = "B2".into();
            partial.search_mut().unwrap().input_cursor = 1;
            partial.refresh_search();
            partial.wait_for_search_work();
            let state = State::capture(&mut partial, true);
            let mut whole = App::from_document_with_runtime(
                &document,
                path,
                80,
                24,
                partial.buffer.runtime().clone(),
            );
            let map = Map::new(&state, &document, &[], permit)?;
            state.restore_with_map(&mut whole, &map, permit, true)?;
            let search = whole.search().unwrap();
            assert_eq!(search.input_cursor, 1);
            assert_eq!(
                search.origin_folded.as_ref().unwrap().get(start),
                Some(crate::folds::Fold::Subtree)
            );
            assert!(whole.outline[search.matches[search.selected]]
                .path
                .ends_with("B2"));
            whole.cancel_search();
            assert_eq!(whole.folded.get(start), Some(crate::folds::Fold::Subtree));
            assert_eq!(whole.current_mark().unwrap().source_line, 4);
            Ok(())
        });
        job.wait_result().unwrap();
    }

    #[test]
    fn layout_transfer_peers_share_one_buffer_capture_and_cancel_before_restore() {
        let path = Path::new("transfer.org");
        let mut primary = App::new("* First\nbody\n* Second\nother\n", path, 100, 30);
        let mut peer = App::from_document_with_runtime(
            primary.buffer.prepared_document(),
            path,
            54,
            12,
            primary.buffer.runtime().clone(),
        );
        let state = State::capture(&mut primary, false);
        let peer_state = State::capture_window(&mut peer, false, &state);
        assert!(Arc::ptr_eq(&state.buffer, &peer_state.buffer));
        let target = primary.buffer.prepared_document().clone();
        let (ready, started) = std::sync::mpsc::channel();
        let (send, recv) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let job = WorkerJob::spawn("Transfer restore cancellation", move |permit| {
            let map = Map::new(&state, &target, &[&peer_state], permit).unwrap();
            ready.send(()).unwrap();
            wait.recv().unwrap();
            peer.cursor = 2;
            let before = (
                peer.cursor,
                peer.top,
                std::ptr::from_ref(peer.buffer.shared_state()),
            );
            let result = peer_state.restore_with_map(&mut peer, &map, permit, false);
            send.send((
                result.err(),
                (peer.cursor, peer.top) == (before.0, before.1),
                std::ptr::from_ref(peer.buffer.shared_state()) == before.2,
            ))
            .unwrap();
            Ok(())
        });
        started.recv().unwrap();
        drop(job);
        release.send(()).unwrap();
        let (error, same_position, same_shared_state) = recv.recv().unwrap();
        assert_eq!(error.as_deref(), Some("cancelled"));
        assert!(same_position);
        assert!(same_shared_state);
    }
}
