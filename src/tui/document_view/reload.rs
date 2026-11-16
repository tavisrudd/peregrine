//! Shared document window restoration for content and geometry workers.
use super::*;
use crate::faces;
use crate::position::{LineMap, unique_matches};
use crate::tui::async_open::WorkerPermit;

/// Geometry captured from ordinary rows or the bounded preview's body rows.
#[derive(Clone, Copy, PartialEq, Eq)]
struct GeometryViewport {
    wheel: bool,
    preview: bool,
    point_first: bool,
}
impl GeometryViewport {
    fn capture(app: &App) -> Self {
        Self {
            wheel: app
                .viewport_preview
                .as_ref()
                .is_some_and(|preview| preview.wheel_scrolled),
            preview: app.viewport_preview.is_some(),
            point_first: app
                .viewport_preview
                .as_ref()
                .is_some_and(|preview| preview.point_first),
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
    window_settings: super::projection::WindowSettings,
    companion_settings: super::projection::CompanionSettings,
    tree_previewed: Option<usize>,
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
            window_settings: super::projection::WindowSettings::capture(app),
            companion_settings: super::projection::CompanionSettings::capture(app),
            tree_previewed: app.tree_cache.as_ref().and_then(|tree| {
                tree.state.previewed.and_then(|row| {
                    tree.offsets
                        .get(row)
                        .map(|offset| offset + app.source_byte_base)
                })
            }),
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
            && self.window_settings.matches(app)
            && self.companion_settings == super::projection::CompanionSettings::capture(app)
            && self.tree_previewed
                == app.tree_cache.as_ref().and_then(|tree| {
                    tree.state.previewed.and_then(|row| {
                        tree.offsets
                            .get(row)
                            .map(|offset| offset + app.source_byte_base)
                    })
                })
            && self.fold_revision == app.fold_generation
            && (!self.geometry_window || self.geometry_viewport == GeometryViewport::capture(app))
            && (!geometry || self.size == (app.width, app.height))
            && {
                let (saved, mark) = (&self.layout.point, &current_layout.point);
                if geometry {
                    saved == mark
                } else {
                    saved.exact == mark.exact
                        && saved.source_line == mark.source_line
                        && saved.source_column == mark.source_column
                }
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
        use super::super::state_transfer::Viewport;
        [
            Some(self.layout.point.clone()),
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
        use super::super::state_transfer::mapped_folds;
        let mut layout = self.layout.mapped(
            |mark| map.mark(mark, permit),
            |key| map.nodes.node(key),
            |key| map.nodes.scope(key),
        )?;
        // A point on a generated row whose rows are all gone takes the
        // buffer's first row; it never follows its origin into raw text.
        let first_row = layout.point.exact.is_none()
            && self
                .layout
                .point
                .exact
                .as_ref()
                .and_then(crate::position::SnapshotPosition::prepared)
                .is_some_and(|position| map.source.body_byte(position.byte()) != position.byte());
        let mut mark = layout.point.clone();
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
            layout.point = mark.clone();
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
        // Retain the minor-mode intent here; installation hands the live
        // passive companion over (App::adopt_link_preview_from), and its next
        // poll derives fresh facts from this replacement document. Geometry
        // adoption moves the live companion separately.
        if self.link_preview_enabled != app.link_preview.is_some() {
            app.toggle_link_preview();
        }
        self.restore_projection(app, layout, map, permit, true, first_row, true)
    }

    /// Reuse the native tree rebuild's unique identity and offset fallback.
    /// Only a window with an existing tree needs the old view on the worker.
    fn restore_companion(&self, app: &mut App, permit: &WorkerPermit) -> Result<(), String> {
        self.window_settings.apply(app);
        self.companion_settings.apply(app);
        if self.layout.companion.selection.is_none() {
            return Ok(());
        }
        permit.check()?;
        let mut previous = App::from_document_with_runtime(
            &self.source,
            app.buffer.path(),
            app.width,
            app.height,
            app.buffer.runtime().clone(),
        );
        previous.folded = self.buffer.folds.clone();
        previous.show_drawers = self.drawers;
        previous.synchronize_buffer_state();
        previous.reflow(previous.width, previous.height);
        self.window_settings.apply(&mut previous);
        self.companion_settings.apply(&mut previous);
        let mut tree = previous.build_tree();
        let companion = &self.layout.companion;
        tree.state.shown = companion.shown;
        tree.state.origin = companion.origin.clone();
        tree.state.accepting = companion.accepting;
        tree.state.hide_after_accept = companion.hide_after_accept;
        if let Some((offset, screen)) = companion.selection {
            tree.cursor = tree
                .offsets
                .iter()
                .position(|candidate| *candidate == offset)
                .unwrap_or(0);
            tree.top = tree.cursor.saturating_sub(screen);
        }
        tree.state.previewed = self.tree_previewed.and_then(|offset| {
            tree.offsets
                .iter()
                .position(|candidate| *candidate == offset)
        });
        previous.tree_cache = Some(tree);
        previous.carry_window_state_checked(app, || permit.check())?;
        permit.check()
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
            layout.point = Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: line,
                source_column: 1,
                visual_row: 0,
                screen_offset: layout.point.screen_offset,
            };
        }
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
        self.window_settings.apply(app);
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
            &GeometryPositions { start: base, end },
            permit,
            reflow,
            false,
            false,
        )?;
        Ok(baseline)
    }

    fn apply_drawer_policy(&self, app: &mut App, permit: &WorkerPermit) -> Result<(), String> {
        if app.show_drawers != self.drawers {
            permit.check()?;
            app.outline = Arc::new(prepared_outline_items_checked(
                app.buffer.prepared_document(),
                app.source_byte_base..app.source_byte_base + app.source.len(),
                self.drawers,
                app.source_line_base == 0,
                Some(permit),
            )?);
            app.stage_show_drawers(self.drawers);
            permit.check()?;
        }
        Ok(())
    }

    /// `first_row` puts point at the start of the first row instead of on
    /// `mark`.
    #[allow(clippy::too_many_arguments)] // Shared content and geometry restoration use one pipeline.
    fn restore_projection(
        &self,
        app: &mut App,
        layout: super::super::state_transfer::Layout<Mark>,
        mapping: &impl ProjectionPositions,
        permit: &WorkerPermit,
        reflow: bool,
        first_row: bool,
        restore_companion: bool,
    ) -> Result<(), String> {
        app.narrowed_to = layout.scope;
        app.narrow_range = None;
        self.companion_settings.apply(app);
        app.companion_preview = layout.companion.shown;
        self.window_settings.apply(app);
        if reflow {
            app.full_plain_lines.clear();
            app.reflow(app.width, app.height);
        } else {
            // A retained candidate may already have the requested projection.
            // Restoring its scope still needs the matching row bounds.
            app.update_narrow_range();
        }
        permit.check()?;
        let mark = &layout.point;
        let saved = FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: app.buffer.path().to_path_buf(),
            revision: None,
            mark: mark.clone(),
        };
        // A surviving visible heading needs no reveal. Revealing it through the
        // mark-ring path would open its own folded body during a reload. The
        // first row names no text to reveal.
        if mapping.reveal_point() && !first_row && app.row_for_mark(mark).is_none() {
            buffer::LandOnMark::restore_on_mark(app, &saved);
        }
        place_rows(
            app,
            &layout,
            self.geometry_window.then_some(self.geometry_viewport),
        );
        if first_row {
            app.set_point_row(0);
            motion::PointMotion::keep_point_visible(app);
        }
        app.tree_cache = (layout.companion.shown || layout.companion.selection.is_some())
            .then(|| app.build_tree());
        app.pointer_tree = None;
        if let Some(tree) = app.tree_cache.as_mut() {
            tree.state.shown = layout.companion.shown;
            if let Some((offset, screen)) = layout.companion.selection
                && let Some(entry) = tree.offsets.iter().position(|found| *found == offset)
            {
                tree.cursor = entry;
                tree.top = entry.saturating_sub(screen);
                tree.state.previewed = (!layout.companion.accepting).then_some(entry);
            }
            tree.state.accepting = layout.companion.accepting;
            tree.state.hide_after_accept = layout.companion.hide_after_accept;
        }
        // Reflow used this temporary reservation before the native tree was
        // rebuilt. The tree now owns visibility; retaining the reservation
        // would leave its pane open after HideTree clears `shown`.
        app.companion_preview = false;
        if restore_companion {
            self.restore_companion(app, permit)?;
        }
        if let Some(tree) = app.tree_cache.as_mut() {
            tree.state.origin = layout.companion.origin.clone();
        }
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
                .map_or_default(|tree| tree.offsets.clone());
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
        if restore_companion {
            self.companion_settings.apply(app);
        }
        app.current_line_highlight = layout.highlight.carried_to(app.cursor);
        if app.rendered_width != app.frame_layout().rects.body.width {
            let rows = GeometryRows::capture(app);
            app.reflow(app.width, app.height);
            rows.restore(app);
        }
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
        let matches = unique_matches(
            &old_outline
                .iter()
                .map(OutlineItem::identity)
                .collect::<Vec<_>>(),
            &new_outline
                .iter()
                .map(OutlineItem::identity)
                .collect::<Vec<_>>(),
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
                    let mapped = match generated_place(position, target) {
                        Some(byte) => byte,
                        None => source
                            .resolve_position(position)
                            .map(|origin| target.origins().rebase(&origin, permit))
                            .transpose()?
                            .flatten(),
                    };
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
/// Where a position on a generated row (a card's metadata rows) lands in
/// `target`: the same row at the same value offset, clamped to the row's
/// new length, else the nearest remaining generated row (window plan,
/// =decision-buffer-text=); `Some(None)` when `target` has no generated
/// rows. Its file origin is metadata and never decides the landing. `None`
/// when `position` is not generated text.
fn generated_place(
    position: &crate::document::PreparedPosition,
    target: &OutlineDocument,
) -> Option<Option<usize>> {
    let slot = position
        .revision()
        .generated()
        .filter(|region| region.contains(position.byte()))?
        .slot(position.byte())?;
    Some(
        target
            .generated()
            .and_then(|region| region.place(slot, target.prepared_text())),
    )
}

/// One-based line and column of prepared `byte` in `target`.
fn locate_in(
    target: &OutlineDocument,
    byte: usize,
    permit: &WorkerPermit,
) -> Result<(usize, usize), String> {
    target
        .line_column(byte, || permit.check())?
        .ok_or_else(|| "position outside its document".to_owned())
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
    // A position on a generated row keeps a generated row
    // (`generated_place`).
    let generated = exact.prepared().and_then(|position| {
        generated_place(position, target)
            .map(|byte| byte.and_then(|byte| target.position(byte, position.affinity())))
    });
    let rebased = match saved_origin(&exact, path) {
        _ if generated.is_some() => generated.flatten(),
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
    geometry: Option<GeometryViewport>,
) {
    let (cursor, top) = layout.rows(|mark| app.row_for_mark(&mark), app.cursor);
    app.cursor = cursor;
    app.retain_exact_mark(&layout.point);
    app.top = if geometry.is_some_and(|geometry| geometry.point_first && !geometry.wheel) {
        // The metadata toggle's own landing rule (`drawer_toggle_top`).
        app.clamp_top(cursor)
    } else if geometry.is_some_and(|geometry| geometry.preview) {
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
        Some(GeometryViewport {
            point_first: true,
            wheel: false,
            ..
        }) => {}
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
        place_rows(app, &self.layout, Some(self.viewport));
    }
}

fn capture_geometry_layout(
    app: &App,
    narrowed: Option<usize>,
) -> super::super::state_transfer::Layout<Mark> {
    let mut layout = capture_layout(app, narrowed);
    if let Some(preview) = &app.viewport_preview {
        use super::super::state_transfer::Viewport;
        let screen = preview.screen_offset();
        layout.viewport = Viewport::PointOffset(screen);
        if preview.wheel_scrolled {
            layout.viewport =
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
                    });
        }
    }
    layout
}

pub(super) fn capture_layout(
    app: &App,
    narrowed: Option<usize>,
) -> super::super::state_transfer::Layout<Mark> {
    use super::super::state_transfer::{Companion, Layout, Viewport};
    let mark = app.current_mark().unwrap_or(Mark {
        exact: None,
        heading_offset: None,
        line_in_heading: 0,
        source_line: 1,
        source_column: 1,
        visual_row: 0,
        screen_offset: 0,
    });
    let viewport = app
        .mark_at(app.top, app.top)
        .map_or(Viewport::PointOffset(mark.screen_offset), |top| {
            Viewport::Source(top, mark.screen_offset)
        });
    Layout {
        point: mark,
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
mod tests;
