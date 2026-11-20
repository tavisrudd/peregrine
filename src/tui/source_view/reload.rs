//! Source-state restoration for an explicit disk refresh.
use super::*;
use crate::position::{LineMap, unique_matches};

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    line_wrap: super::super::line_wrap::Settings,
    horizontal_offset: usize,
    size: (usize, usize),
    search: Option<SearchCapture>,
    tree_search: Option<super::super::state_transfer::TreeSearchCapture>,
    picker: Option<PickerCapture>,
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    /// The old view's installed outline arrays, present only when that
    /// outline was ready without failure. A view's resource, mode and outline
    /// never change after construction, so they belong to `resource`.
    outline: Option<PreparedOutline>,
    buffer: Arc<super::super::state_transfer::BufferLayout<Folds<SourceFoldKey>, SourceMark>>,
    layout: super::super::state_transfer::Layout<SourceMark>,
}
#[derive(Clone)]
struct SearchCapture {
    native: SourceSearch,
    selected_start: Option<SourceMark>,
    selected_end: Option<SourceMark>,
    occurrence_state: (usize, usize, usize),
    match_count: usize,
}

fn selected_anchor_marks(search: &SourceSearch) -> (Option<SourceMark>, Option<SourceMark>) {
    let Some(occurrence) = search.occurrences.selected() else {
        return (None, None);
    };
    let Some((start, end)) = &search.selected_anchors else {
        return (None, None);
    };
    let mark = |position: &crate::position::SnapshotPosition| match position {
        crate::position::SnapshotPosition::Literal(exact) => Some(SourceMark {
            exact: Some(exact.clone()),
            line: occurrence.row,
            column: 1,
            screen_offset: search.origin.screen_offset,
        }),
        crate::position::SnapshotPosition::Prepared(_) => None,
    };
    (mark(start), mark(end))
}
impl SearchCapture {
    fn new(
        search: &SourceSearch,
        selected_start: Option<SourceMark>,
        selected_end: Option<SourceMark>,
    ) -> Self {
        Self {
            native: SourceSearch {
                session: super::super::search_ui::SearchSession::new(
                    search.query.clone(),
                    search.input_cursor,
                    search.direction,
                    search
                        .origin
                        .exact
                        .clone()
                        .map(crate::position::SnapshotPosition::Literal),
                ),
                matches: Vec::new(),
                origin: search.origin.clone(),
                layout: search.layout.clone(),
                anchor_line: search.anchor_line,
            },
            selected_start,
            selected_end,
            occurrence_state: search.occurrences.state(),
            match_count: search.occurrences.occurrences.len(),
        }
    }
    fn still_current(
        &self,
        current: &SourceSearch,
        selected_start: Option<SourceMark>,
        selected_end: Option<SourceMark>,
    ) -> bool {
        let old = &self.native;
        old.query == current.query
            && old.input_cursor == current.input_cursor
            && self.occurrence_state == current.occurrences.state()
            && old.origin == current.origin
            && old.anchor_line == current.anchor_line
            && old.direction == current.direction
            && old.layout.top == current.layout.top
            && old.layout.zoom == current.layout.zoom
            && old.layout.undo.same_snapshot(&current.layout.undo)
            && self.match_count == current.occurrences.occurrences.len()
            && self.selected_start == selected_start
            && self.selected_end == selected_end
    }
}
#[derive(Clone)]
struct PickerCapture {
    native: SymbolPicker,
    selected: Option<usize>,
    match_count: usize,
}
impl PickerCapture {
    fn new(picker: &SymbolPicker) -> Self {
        Self {
            native: SymbolPicker {
                query: picker.query.clone(),
                input_cursor: picker.input_cursor,
                matches: Vec::new(),
                selected: picker.selected,
                origin: picker.origin.clone(),
                layout: picker.layout.clone(),
            },
            selected: picker.matches.get(picker.selected).copied(),
            match_count: picker.matches.len(),
        }
    }
    fn still_current(&self, current: &SymbolPicker) -> bool {
        let old = &self.native;
        old.query == current.query
            && old.input_cursor == current.input_cursor
            && old.selected == current.selected
            && old.origin == current.origin
            && old.layout.top == current.layout.top
            && old.layout.zoom == current.layout.zoom
            && old.layout.undo.same_snapshot(&current.layout.undo)
            && self.match_count == current.matches.len()
            && self.selected == current.matches.get(current.selected).copied()
    }
}

impl State {
    pub(in crate::tui) fn capture(view: &mut SourceView) -> Self {
        Self::capture_with(view, None)
    }
    fn capture_with(
        view: &mut SourceView,
        shared: Option<
            Arc<super::super::state_transfer::BufferLayout<Folds<SourceFoldKey>, SourceMark>>,
        >,
    ) -> Self {
        view.refresh_buffer_state();
        let buffer = shared.unwrap_or_else(|| {
            Arc::new(super::super::state_transfer::BufferLayout {
                folds: view.folded.clone(),
                marks: view.marks.snapshot(),
            })
        });
        let search_capture = view.search().map(|search| {
            let (start, end) = selected_anchor_marks(search);
            SearchCapture::new(search, start, end)
        });
        Self {
            fold_revision: view.fold_generation,
            line_wrap: view.buffer.line_wrap.clone(),
            horizontal_offset: view.horizontal_offset,
            size: (view.width, view.height),
            search: search_capture,
            tree_search: view.tree_search().map(|search| {
                super::super::state_transfer::TreeSearchCapture::new(search, |row| {
                    view.tree_projection.node(row)
                })
            }),
            picker: view.picker.as_ref().map(PickerCapture::new),
            resource: view.resource.clone(),
            mode: view.major_mode,
            outline: view.ready_prepared_outline(),
            buffer,
            layout: capture_layout(view),
        }
    }
    pub(in crate::tui) fn capture_window(view: &mut SourceView, primary: &Self) -> Self {
        Self::capture_with(view, Some(primary.buffer.clone()))
    }
    pub(in crate::tui) fn still_current(&self, view: &mut SourceView, geometry: bool) -> bool {
        view.refresh_buffer_state();
        let (selected_start, selected_end) = view
            .search()
            .map(selected_anchor_marks)
            .unwrap_or((None, None));
        self.fold_revision == view.fold_generation
            && (!geometry || self.size == (view.width, view.height))
            && (if geometry {
                self.layout.point == view.mark()
            } else {
                self.layout.point.exact == view.mark().exact
                    && self.layout.point.line == view.mark().line
                    && self.layout.point.column == view.mark().column
            })
            && self
                .layout
                .viewport
                .matches(&capture_layout(view).viewport, |left, right| {
                    left.exact == right.exact
                        && left.line == right.line
                        && left.column == right.column
                })
            && view.marks.matches(&self.buffer.marks)
            && self.layout.scope == view.zoom
            && self.layout.companion.shown == view.tree.shown
            && self.layout.companion.focused == view.tree_only()
            && self
                .layout
                .companion
                .selection
                .map(|(node, offset)| (node, geometry.then_some(offset)))
                == view.tree_projection.node(view.tree.cursor).map(|node| {
                    (
                        node,
                        geometry.then_some(view.tree.cursor.saturating_sub(view.tree.top)),
                    )
                })
            && self.layout.companion.origin == view.tree.origin.clone().map(source_mark)
            && self
                .search
                .as_ref()
                .map_or(view.search().is_none(), |capture| {
                    view.search().is_some_and(|search| {
                        capture.still_current(search, selected_start.clone(), selected_end.clone())
                    })
                })
            && self
                .tree_search
                .as_ref()
                .map_or(view.tree_search().is_none(), |capture| {
                    view.tree_search().is_some_and(|search| {
                        capture.still_current(search, |row| view.tree_projection.node(row))
                    })
                })
            && self
                .picker
                .as_ref()
                .map_or(view.picker.is_none(), |capture| {
                    view.picker
                        .as_ref()
                        .is_some_and(|picker| capture.still_current(picker))
                })
    }
    #[cfg(test)]
    pub(in crate::tui) fn restore(
        &self,
        view: &mut SourceView,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        ready_outline(view, permit)?;
        let resource = view.resource.clone();
        let old = String::from_utf8_lossy(&self.resource.bytes);
        let new = String::from_utf8_lossy(&resource.bytes);
        let map = Map::new(self, view, &old, &new, permit)?;
        if let Some(outline) = &self.outline {
            // Each restoring fixture also proves the reuse maps as a reparse.
            let parsed = Self {
                outline: None,
                ..self.clone()
            };
            let reference = Map::new(&parsed, view, &old, &new, permit)?;
            tests::assert_same_nodes(&map, &reference, outline.symbols.len());
        }
        self.restore_with_map(view, &map, permit, true)
    }
    pub(in crate::tui) fn restore_with_map(
        &self,
        view: &mut SourceView,
        map: &Map<'_>,
        permit: &WorkerPermit,
        buffer_state: bool,
    ) -> Result<(), String> {
        permit.check()?;
        view.buffer.line_wrap = self.line_wrap.clone();
        view.horizontal_offset = self.horizontal_offset;
        view.project_rows(view.frame_layout().rects.body.width);
        use super::super::state_transfer::mapped_folds;
        let layout = self.layout.mapped(
            |mark| map.mark(mark, permit),
            |key| map.nodes.node(key),
            |key| map.nodes.scope(key),
        )?;
        let mut mark = layout.point.clone();
        if let Some(index) = layout.scope {
            let scope = &view.outline[index];
            mark.line = mark.line.clamp(scope.line, scope.end_line.max(scope.line));
            mark.column = map.lines.column(mark.line, mark.column, permit)?;
        }
        if buffer_state {
            view.folded = mapped_folds(&self.buffer.folds, |key| map.fold(key), permit)?;
        }
        view.zoom = layout.scope;
        view.tree.shown = layout.companion.shown;
        view.set_tree_only(layout.companion.focused);
        view.point = mark.line;
        view.rebuild_visibility(mark.screen_offset);
        view.restore_external_mark(mark);
        let (cursor, top) = layout.rows(|mark| view.row_for_source_mark(mark), view.visible_row());
        let _ = cursor; // Point's source column/wrapped part was restored above.
        view.top = top.min(view.max_top());
        if buffer_state {
            view.buffer.marks = self
                .buffer
                .marks
                .iter()
                .cloned()
                .map(|mark| map.mark(mark, permit))
                .collect::<Result<Vec<_>, _>>()?
                .into();
        }
        if let Some((index, screen)) = layout.companion.selection {
            let entry = view.tree_projection.entry(index);
            view.tree.cursor = entry;
            view.tree.top = entry.saturating_sub(screen);
            view.tree.previewed = Some(entry);
        }
        view.tree.origin = layout.companion.origin.map(document_mark);
        view.tree.accepting = layout.companion.accepting;
        view.tree.hide_after_accept = layout.companion.hide_after_accept;
        self.restore_search(view, map, permit)?;
        view.current_line_highlight = layout.highlight.carried_to(view.point_line());
        permit.check()
    }
    fn restore_search(
        &self,
        view: &mut SourceView,
        map: &Map<'_>,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let restore_layout = |layout: &FoldLayout| -> Result<FoldLayout, String> {
            Ok(FoldLayout {
                top: map.mark(layout.top.clone(), permit)?,
                zoom: layout.zoom.and_then(|key| map.nodes.scope(key)),
                undo: layout.undo.mapped(|key| Ok(map.fold(key)), permit)?,
            })
        };
        if let Some(capture) = &self.search {
            let old = &capture.native;
            let mut search = old.clone();
            search.origin = map.mark(old.origin.clone(), permit)?;
            search.session.origin = search
                .origin
                .exact
                .clone()
                .map(crate::position::SnapshotPosition::Literal);
            search.layout = restore_layout(&old.layout)?;
            search.anchor_line = map.lines.point(old.anchor_line);
            let selected_start = capture
                .selected_start
                .clone()
                .map(|mark| map.mark(mark, permit))
                .transpose()?;
            let selected_end = capture
                .selected_end
                .clone()
                .map(|mark| map.mark(mark, permit))
                .transpose()?;
            let anchor_line = search.anchor_line;
            {
                let mut corpus = super::SourceSearchRows {
                    view,
                    permit: Some(permit),
                    proof_line: selected_start
                        .as_ref()
                        .zip(selected_end.as_ref())
                        .filter(|(start, end)| start.line == end.line)
                        .map(|(start, _)| start.line),
                };
                search.session.rebuild_from(
                    &mut corpus,
                    (anchor_line, 0),
                    crate::tui::search_ui::RebuildPurpose::ProjectionReplacement,
                    permit,
                )?;
                search.matches = search.session.candidate_rows().to_vec();
                if let (Some(start), Some(end)) = (selected_start, selected_end) {
                    let pair = start
                        .exact
                        .clone()
                        .zip(end.exact.clone())
                        .map(|(start, end)| {
                            (
                                crate::position::SnapshotPosition::Literal(start),
                                crate::position::SnapshotPosition::Literal(end),
                            )
                        });
                    if let Some(pair) = pair {
                        search.session.restore_unique_occurrence(
                            &mut corpus,
                            &pair,
                            Some((capture.occurrence_state, capture.match_count)),
                            || permit.check(),
                        )?;
                    }
                }
            }
            view.set_search(Some(search));
            view.preview_search();
        }
        if let Some(capture) = &self.picker {
            let old = &capture.native;
            let mut picker = old.clone();
            picker.origin = map.mark(old.origin.clone(), permit)?;
            picker.layout = restore_layout(&old.layout)?;
            let selected = capture.selected.and_then(|key| map.nodes.node(key));
            picker.matches = view.symbol_candidates(&picker.query, Some(permit))?;
            picker.selected = selected
                .and_then(|key| {
                    picker
                        .matches
                        .iter()
                        .position(|candidate| *candidate == key)
                })
                .unwrap_or_else(|| old.selected.min(picker.matches.len().saturating_sub(1)));
            let selected = picker
                .matches
                .get(picker.selected)
                .map(|index| view.outline[*index].line);
            view.picker = Some(picker);
            if selected.is_some_and(|line| line != view.point) {
                view.preview_picker();
            }
        }
        if let Some(capture) = &self.tree_search {
            view.set_tree_search(Some(capture.restored(|key| {
                map.nodes
                    .node(key)
                    .map(|key| view.tree_projection.entry(key))
            })));
            view.refresh_tree_search_matches(false, Some(permit))?;
            let projection = &view.tree_projection;
            if let Some(search) = &mut view.tree.search {
                capture.select(search, |key| {
                    map.nodes.node(key).map(|key| projection.entry(key))
                });
            }
        }
        permit.check()
    }
}
pub(in crate::tui) fn ready_outline(
    view: &mut SourceView,
    permit: &WorkerPermit,
) -> Result<(), String> {
    view.start_outline();
    while !view.outline_ready {
        permit.check()?;
        view.poll();
        thread::sleep(Duration::from_millis(1));
    }
    permit.check()?;
    match &view.outline_failure {
        Some(error) => Err(error.to_string()),
        None => Ok(()),
    }
}
/// Reload position keys for an old and a new outline. Two entries share a
/// key when their qualified names and every ancestor's are equal, as when the
/// key spelled out the parent's key and the entry's qualified name, but each
/// distinct (parent key, qualified name) pair is interned once, borrowing the
/// name from its outline, and a key is that pair's number. A spelled-out key
/// copied every ancestor's key, so key memory grew with depth times entries:
/// about 475 MB an outline for the crafted deep JSON fixture. Interned keys
/// cost a table entry and a fixed-width number per outline entry.
pub(super) struct PositionKeys {
    /// Each outline's keys, [`KEY_WIDTH`] hex digits per entry.
    keys: [String; 2],
    /// The interning table's peak heap bytes, freed before matching.
    #[cfg(test)]
    table_bytes: usize,
}
const KEY_WIDTH: usize = 2 * std::mem::size_of::<usize>();
impl PositionKeys {
    pub(super) fn new<'a>(
        outlines: [(&'a [Symbol], &'a [usize]); 2],
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let mut classes: HashMap<(Option<usize>, &'a str), usize> = HashMap::new();
        let mut keys = [String::new(), String::new()];
        let mut own = Vec::new();
        for ((symbols, parents), keys) in outlines.into_iter().zip(&mut keys) {
            own.clear();
            own.reserve(symbols.len());
            keys.reserve_exact(symbols.len() * KEY_WIDTH);
            for (index, entry) in symbols.iter().enumerate() {
                permit.check()?;
                // A parent at or after its child marks a root, as in NodeMap.
                let parent = own.get(parents[index]).copied();
                let next = classes.len();
                let class = *classes
                    .entry((parent, entry.qualified.as_str()))
                    .or_insert(next);
                own.push(class);
                for shift in (0..KEY_WIDTH).rev() {
                    keys.push(char::from(
                        b"0123456789abcdef"[(class >> (4 * shift)) & 0xf],
                    ));
                }
            }
        }
        Ok(Self {
            #[cfg(test)]
            table_bytes: classes.capacity()
                * (std::mem::size_of::<((Option<usize>, &str), usize)>() + 1),
            keys,
        })
    }
    fn node_keys(&self, side: usize) -> Vec<crate::position::NodeKey<'_>> {
        (0..self.keys[side].len() / KEY_WIDTH)
            .map(|index| {
                let start = index * KEY_WIDTH;
                (None, &self.keys[side][start..start + KEY_WIDTH], false)
            })
            .collect()
    }
    /// Heap bytes the keys hold: the interning table's slots and the keys.
    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.table_bytes + self.keys.iter().map(String::capacity).sum::<usize>()
    }
}
pub(in crate::tui) struct Map<'a> {
    source: Arc<crate::resource::ResourceData>,
    target: Arc<crate::resource::ResourceData>,
    lines: LineMap<'a>,
    nodes: crate::position::NodeMap,
    old_outline: Arc<Vec<Symbol>>,
    new_outline: Arc<Vec<Symbol>>,
}
impl<'a> Map<'a> {
    pub(in crate::tui) fn new(
        state: &State,
        view: &SourceView,
        old: &'a str,
        new: &'a str,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let parsed;
        let old_outline = match &state.outline {
            Some(outline) => outline,
            None => {
                parsed = prepare_outline(
                    source_outline::parse(state.mode, &state.resource.bytes)?,
                    state.resource.line_starts.len(),
                    state.mode,
                );
                &parsed
            }
        };
        permit.check()?;
        let keys = PositionKeys::new(
            [
                (&old_outline.symbols[..], &old_outline.parents[..]),
                (&view.outline[..], &view.outline_parents[..]),
            ],
            permit,
        )?;
        let matches = unique_matches(&keys.node_keys(0), &keys.node_keys(1), permit)?;
        drop(keys);
        let nodes = crate::position::NodeMap::new(
            (0..old_outline.symbols.len()).collect(),
            old_outline
                .parents
                .iter()
                .enumerate()
                .map(|(index, &parent)| (parent < index).then_some(parent))
                .collect(),
            &(0..view.outline.len()).collect::<Vec<_>>(),
            matches,
            permit,
        )?;
        Ok(Self {
            source: state.resource.clone(),
            target: view.buffer.resource.clone(),
            lines: LineMap::new(old, new, permit)?,
            nodes,
            old_outline: old_outline.symbols.clone(),
            new_outline: view.buffer.outline.clone(),
        })
    }
    fn fold(&self, key: SourceFoldKey) -> impl Iterator<Item = SourceFoldKey> + '_ {
        fold_symbols(&self.old_outline, key)
            .filter_map(|(old, _)| self.nodes.node(old))
            .filter_map(|new| self.new_outline.get(new).map(fold_key))
    }
    fn mark(&self, mut mark: SourceMark, permit: &WorkerPermit) -> Result<SourceMark, String> {
        permit.check()?;
        mark.exact = mark.exact.take().and_then(|position| {
            if position.belongs_to(&self.target) {
                return Some(position);
            }
            if !position.belongs_to(&self.source) {
                return None;
            }
            let old_line = self.lines.old_line(position.byte());
            let new_line = self.lines.mapped_line(old_line)?;
            let old_start = *self.source.line_starts.get(old_line.checked_sub(1)?)?;
            let new_start = self.lines.offset(new_line)?;
            let byte = new_start.checked_add(position.byte().checked_sub(old_start)?)?;
            crate::position::LiteralPosition::new(&self.target, byte, position.affinity())
        });
        mark.line = self.lines.point(mark.line);
        mark.column = self.lines.column(mark.line, mark.column, permit)?;
        Ok(mark)
    }
}
fn source_mark(mark: crate::tui::Mark) -> SourceMark {
    SourceMark {
        exact: mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::literal)
            .cloned(),
        line: mark.source_line,
        column: mark.source_column,
        screen_offset: mark.screen_offset,
    }
}
fn document_mark(mark: SourceMark) -> crate::tui::Mark {
    crate::tui::Mark {
        exact: mark
            .exact
            .clone()
            .map(crate::position::SnapshotPosition::Literal),
        heading_offset: None,
        line_in_heading: 0,
        source_line: mark.line,
        source_column: mark.column,
        visual_row: 0,
        screen_offset: mark.screen_offset,
    }
}
pub(super) fn capture_layout(
    view: &SourceView,
) -> super::super::state_transfer::Layout<SourceMark> {
    use super::super::state_transfer::{Companion, Layout, Viewport};
    let point = view.mark();
    let viewport = view
        .top_mark()
        .map_or(Viewport::PointOffset(point.screen_offset), |mark| {
            Viewport::Source(mark, point.screen_offset)
        });
    Layout {
        point,
        viewport,
        scope: view.zoom,
        companion: Companion {
            shown: view.tree.shown,
            focused: view.tree_only(),
            selection: view
                .tree_projection
                .node(view.tree.cursor)
                .map(|node| (node, view.tree.cursor.saturating_sub(view.tree.top))),
            origin: view.tree.origin.clone().map(source_mark),
            accepting: view.tree.accepting,
            hide_after_accept: view.tree.hide_after_accept,
        },
        highlight: view
            .current_line_highlight
            .observed_at(view.point_line(), view.line_context()),
    }
}

pub(in crate::tui) struct ResumeState {
    state: State,
    pub(in crate::tui) active: Option<super::super::buffer_store::RuntimeId>,
}

impl SourceView {
    pub(in crate::tui) fn capture_resume_origin(
        &mut self,
        active: Option<super::super::buffer_store::RuntimeId>,
    ) {
        self.resume_origin = Some(super::super::entry_view::Retired::new(Box::new(
            ResumeState {
                state: State::capture(self),
                active,
            },
        )));
    }

    /// The attempt never published folds. Refresh from the shared authority,
    /// then use the ordinary layout adapter without restoring buffer state.
    /// Keeping the intent until success also makes deadline retries reversible.
    pub(in crate::tui) fn restore_cancelled_resume(
        &mut self,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let Some(state) = self.resume_origin.take() else {
            return Ok(());
        };
        let result = (|| {
            permit.check()?;
            let (generation, folded) = self.buffer.visibility.fold_snapshot(permit)?;
            self.folded = folded.clone();
            self.fold_snapshot = folded;
            self.fold_markers = fold_marker_lines(&self.buffer.outline, &self.folded);
            self.fold_generation = generation;
            ready_outline(self, permit)?;
            let resource = self.buffer.resource.clone();
            let text = String::from_utf8_lossy(&resource.bytes);
            let map = Map::new(&state.state, self, &text, &text, permit)?;
            state.state.restore_with_map(self, &map, permit, false)
        })();
        self.resume_origin = Some(state);
        result
    }

    pub(in crate::tui) fn recenter_focused_window(&mut self) {
        if self.tree_only() {
            self.symbol_tree().recenter();
        } else {
            self.recenter();
        }
    }
}

#[cfg(test)]
mod tests;
