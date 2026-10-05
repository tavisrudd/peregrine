//! Source-state restoration for an explicit disk refresh.
use super::*;
use crate::position::{unique_matches, LineMap};

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    size: (usize, usize),
    search: Option<SearchCapture>,
    tree_search: Option<super::super::state_transfer::TreeSearchCapture>,
    picker: Option<PickerCapture>,
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    buffer: Arc<super::super::state_transfer::BufferLayout<HashSet<usize>, SourceMark>>,
    layout: super::super::state_transfer::Layout<SourceMark>,
}
#[derive(Clone)]
struct SearchCapture {
    native: SourceSearch,
    selected: Option<usize>,
    match_count: usize,
}
impl SearchCapture {
    fn new(search: &SourceSearch) -> Self {
        Self {
            native: SourceSearch {
                query: search.query.clone(),
                input_cursor: search.input_cursor,
                matches: Vec::new(),
                selected: search.selected,
                wrap_start: search.wrap_start,
                origin: search.origin.clone(),
                layout: search.layout.clone(),
                anchor_line: search.anchor_line,
                reverse: search.reverse,
            },
            selected: search.matches.get(search.selected).copied(),
            match_count: search.matches.len(),
        }
    }
    fn still_current(&self, current: &SourceSearch) -> bool {
        let old = &self.native;
        old.query == current.query
            && old.input_cursor == current.input_cursor
            && old.selected == current.selected
            && old.wrap_start == current.wrap_start
            && old.origin == current.origin
            && old.anchor_line == current.anchor_line
            && old.reverse == current.reverse
            && old.layout.top == current.layout.top
            && old.layout.zoom == current.layout.zoom
            && old.layout.undo.same_snapshot(&current.layout.undo)
            && self.match_count == current.matches.len()
            && self.selected == current.matches.get(current.selected).copied()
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
        shared: Option<Arc<super::super::state_transfer::BufferLayout<HashSet<usize>, SourceMark>>>,
    ) -> Self {
        view.refresh_buffer_state();
        let buffer = shared.unwrap_or_else(|| {
            Arc::new(super::super::state_transfer::BufferLayout {
                folds: view.folded.clone(),
                marks: view.marks.snapshot(),
            })
        });
        Self {
            fold_revision: view.fold_generation,
            size: (view.width, view.height),
            search: view.search().map(SearchCapture::new),
            tree_search: view.tree_search().map(|search| {
                super::super::state_transfer::TreeSearchCapture::new(search, |row| {
                    view.tree_projection.node(row)
                })
            }),
            picker: view.picker.as_ref().map(PickerCapture::new),
            resource: view.resource.clone(),
            mode: view.major_mode,
            buffer,
            layout: capture_layout(view),
        }
    }
    pub(in crate::tui) fn capture_window(view: &mut SourceView, primary: &Self) -> Self {
        Self::capture_with(view, Some(primary.buffer.clone()))
    }
    pub(in crate::tui) fn still_current(&self, view: &mut SourceView, geometry: bool) -> bool {
        view.refresh_buffer_state();
        self.fold_revision == view.fold_generation
            && (!geometry || self.size == (view.width, view.height))
            && (if geometry {
                point_mark(&self.layout) == view.mark()
            } else {
                point_mark(&self.layout).exact == view.mark().exact
                    && point_mark(&self.layout).line == view.mark().line
                    && point_mark(&self.layout).column == view.mark().column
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
                    view.search()
                        .is_some_and(|search| capture.still_current(search))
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
        use super::super::state_transfer::mapped_folds;
        let layout = self.layout.mapped(
            |mark| map.mark(mark, permit),
            |key| map.nodes.node(key),
            |key| map.nodes.scope(key),
        )?;
        let mut mark = point_mark(&layout);
        if let Some(index) = layout.scope {
            let scope = &view.outline[index];
            mark.line = mark.line.clamp(scope.line, scope.end_line.max(scope.line));
            mark.column = map.lines.column(mark.line, mark.column, permit)?;
        }
        if buffer_state {
            view.folded = mapped_folds(&self.buffer.folds, |key| map.nodes.node(key), permit)?;
        }
        view.zoom = layout.scope;
        view.tree.shown = layout.companion.shown;
        view.set_tree_only(layout.companion.focused);
        view.point = mark.line;
        view.rebuild_visibility(mark.screen_offset);
        view.restore_external_mark(mark);
        let (cursor, top) =
            layout.rows(|mark| view.row_for_source_mark(mark), 0, view.visible_row());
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
                undo: layout.undo.mapped(|key| Ok(map.nodes.node(key)), permit)?,
            })
        };
        if let Some(capture) = &self.search {
            let old = &capture.native;
            let mut search = old.clone();
            search.origin = map.mark(old.origin.clone(), permit)?;
            search.layout = restore_layout(&old.layout)?;
            search.anchor_line = map.lines.point(old.anchor_line);
            let selected = capture
                .selected
                .and_then(|line| map.lines.mapped_line(line));
            search.matches = view.search_candidates(&search.query, Some(permit))?;
            search.selected = selected
                .and_then(|line| {
                    search
                        .matches
                        .iter()
                        .position(|candidate| *candidate == line)
                })
                .unwrap_or_else(|| {
                    initial_search_selection(&search.matches, search.anchor_line, search.reverse)
                });
            (search.selected, search.wrap_start) = rotate_line_matches(
                &mut search.matches,
                search.anchor_line,
                search.selected,
                search.reverse,
            );
            let selected = search.matches.get(search.selected).copied();
            view.set_search(Some(search));
            if selected.is_some_and(|line| line != view.point) {
                view.preview_search();
            }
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
    permit.check()
}
pub(in crate::tui) struct Map<'a> {
    source: Arc<crate::resource::ResourceData>,
    target: Arc<crate::resource::ResourceData>,
    lines: LineMap<'a>,
    nodes: crate::position::NodeMap,
}
impl<'a> Map<'a> {
    pub(in crate::tui) fn new(
        state: &State,
        view: &SourceView,
        old: &'a str,
        new: &'a str,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let old_outline = prepare_outline(
            source_outline::parse(state.mode, &state.resource.bytes),
            state.resource.line_starts.len(),
            state.mode,
        );
        permit.check()?;
        fn keys(
            symbols: &[Symbol],
            parents: &[usize],
            permit: &WorkerPermit,
        ) -> Result<Vec<String>, String> {
            let mut keys: Vec<String> = Vec::with_capacity(symbols.len());
            for (index, entry) in symbols.iter().enumerate() {
                permit.check()?;
                let parent = keys.get(parents[index]).map_or("", String::as_str);
                let mut key = String::with_capacity(parent.len() + 1 + entry.qualified.len());
                crate::position::append_label(&mut key, parent, permit)?;
                key.push('\x1f');
                crate::position::append_label(&mut key, &entry.qualified, permit)?;
                keys.push(key);
            }
            Ok(keys)
        }
        let old_keys = keys(&old_outline.symbols, &old_outline.parents, permit)?;
        let new_keys = keys(&view.outline, &view.outline_parents, permit)?;
        let matches = unique_matches(
            &old_keys
                .iter()
                .map(|key| (None, key.as_str(), false))
                .collect::<Vec<_>>(),
            &new_keys
                .iter()
                .map(|key| (None, key.as_str(), false))
                .collect::<Vec<_>>(),
            permit,
        )?;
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
        })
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
fn point_mark(layout: &super::super::state_transfer::Layout<SourceMark>) -> SourceMark {
    match layout.point.clone() {
        super::super::state_transfer::Point::Source(mark) => mark,
        super::super::state_transfer::Point::Leading(_) => {
            unreachable!("source point is file-backed")
        }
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
    use super::super::state_transfer::{Companion, Layout, Point, Viewport};
    let point = view.mark();
    let viewport = view
        .top_mark()
        .map_or(Viewport::PointOffset(point.screen_offset), |mark| {
            Viewport::Source(mark, point.screen_offset)
        });
    Layout {
        point: Point::Source(point),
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

impl SourceView {
    pub(in crate::tui) fn recenter_focused_window(&mut self) {
        if self.tree_only() {
            self.symbol_tree().recenter();
        } else {
            self.recenter();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::async_open::WorkerJob;

    #[test]
    fn c307_literal_reload_rebases_only_unique_raw_snapshot_positions() {
        let link = FileLink {
            path: PathBuf::from("exact.rs"),
            revision: None,
            line: None,
            search: None,
        };
        let old = "λ first\nunique 界 target\n";
        let new = "added\nλ first\nunique 界 target\n";
        let resource = crate::resource::ResourceData::new(old.as_bytes().to_vec(), None);
        let mut previous = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            54,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        let byte = old.find("target").unwrap();
        let saved = SourceMark {
            exact: crate::position::LiteralPosition::new(
                &resource,
                byte,
                crate::document::Affinity::After,
            ),
            line: 2,
            column: 10,
            screen_offset: 1,
        };
        previous.restore_mark(saved.clone());
        let state = State::capture(&mut previous);
        let target = crate::resource::ResourceData::new(new.as_bytes().to_vec(), None);
        let view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 30, None, target.clone())
                .unwrap();
        let permit = WorkerPermit::for_test();
        let map = Map::new(&state, &view, old, new, &permit).unwrap();
        let mapped = map.mark(saved.clone(), &permit).unwrap();
        let position = mapped.exact.unwrap();
        assert!(position.belongs_to(&target));
        assert_eq!(
            (position.byte(), position.affinity()),
            (
                new.find("target").unwrap(),
                crate::document::Affinity::After
            )
        );
        let ambiguous = "unique 界 target\nunique 界 target\n";
        let target = crate::resource::ResourceData::new(ambiguous.as_bytes().to_vec(), None);
        let view = SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 30, None, target)
            .unwrap();
        let map = Map::new(&state, &view, old, ambiguous, &permit).unwrap();
        assert!(map.mark(saved, &permit).unwrap().exact.is_none());
        assert!(crate::position::LiteralPosition::new(
            &resource,
            1,
            crate::document::Affinity::Before
        )
        .is_none());
    }

    #[test]
    fn compact_source_and_symbol_captures_skip_result_vectors_and_share_undo() {
        let origin = SourceMark {
            exact: None,
            line: 4,
            column: 2,
            screen_offset: 1,
        };
        let before = (0..100_000).collect::<HashSet<_>>();
        let mut undo = super::super::super::fold_state::FoldUndo::default();
        undo.record(&before, &HashSet::new(), 0);
        let layout = FoldLayout {
            top: origin.clone(),
            zoom: Some(3),
            undo,
        };
        let search = SourceSearch {
            query: "needle".into(),
            input_cursor: 2,
            matches: vec![4; 100_000],
            selected: 7,
            wrap_start: 2,
            origin: origin.clone(),
            layout: layout.clone(),
            anchor_line: 4,
            reverse: true,
        };
        let (captured, allocations) =
            crate::alloc_count::count_allocations(|| SearchCapture::new(&search));
        assert_eq!(allocations, 1);
        assert!(captured.native.matches.is_empty());
        assert!(captured
            .native
            .layout
            .undo
            .same_snapshot(&search.layout.undo));
        let picker = SymbolPicker {
            query: "symbol".into(),
            input_cursor: 3,
            matches: vec![3; 100_000],
            selected: 8,
            origin: origin.clone(),
            layout,
        };
        let (picked, allocations) =
            crate::alloc_count::count_allocations(|| PickerCapture::new(&picker));
        assert_eq!(allocations, 1);
        assert!(picked.native.matches.is_empty());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(captured.still_current(&search));
                assert!(picked.still_current(&picker));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn content_search_transfer_preserves_source_text_symbol_and_tree_returns() {
        let job = WorkerJob::spawn("Source search transfer regression", |permit| {
            let text = (0..20)
                .map(|index| format!("fn symbol_{index}() {{\n // focused {index}\n}}\n"))
                .collect::<String>();
            let path = PathBuf::from("source-transfer.rs");
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
            };
            let build = |text: &str| {
                SourceView::from_resource(
                    &link,
                    &crate::mode::RUST_MODE,
                    54,
                    12,
                    None,
                    crate::resource::ResourceData::new(text.as_bytes().to_vec(), None),
                )
                .unwrap()
            };
            for kind in 0..3 {
                let mut old = build(&text);
                ready_outline(&mut old, permit)?;
                old.restore_external_mark(SourceMark {
                    exact: None,
                    line: 20,
                    column: 5,
                    screen_offset: 4,
                });
                let returning = old.mark();
                let returning_top = old.top_mark().unwrap();
                if kind == 0 {
                    old.start_search(true);
                    let search = old.search_mut().unwrap();
                    search.query = "focused 12".into();
                    search.input_cursor = 7;
                    old.refresh_search();
                } else if kind == 1 {
                    old.handle(Event::Key(KeyEvent::new(
                        KeyCode::Char('t'),
                        KeyModifiers::ALT,
                    )));
                    let picker = old.picker.as_mut().unwrap();
                    picker.query = "symbol_12".into();
                    picker.input_cursor = 6;
                    old.refresh_picker();
                } else {
                    old.set_tree_only(true);
                    old.tree.cursor = 8;
                    old.tree.top = 3;
                    old.start_tree_search(true);
                    let search = old.tree_search_mut().unwrap();
                    search.query = "symbol_12".into();
                    search.input_cursor = 6;
                    old.refresh_tree_search();
                }
                let state = State::capture(&mut old);
                let changed = format!("fn inserted() {{}}\n{text}");
                let mut new = build(&changed);
                state.restore(&mut new, permit)?;
                if kind == 0 {
                    let search = new.search().unwrap();
                    assert_eq!((search.input_cursor, search.reverse), (7, true));
                    assert!(new
                        .source_line_bytes(search.matches[search.selected] - 1)
                        .contains("focused 12"));
                } else if kind == 1 {
                    let picker = new.picker.as_ref().unwrap();
                    assert_eq!(picker.input_cursor, 6);
                    assert_eq!(
                        new.outline[picker.matches[picker.selected]].name,
                        "symbol_12"
                    );
                } else {
                    let search = new.tree_search().unwrap();
                    assert_eq!((search.input_cursor, search.direction), (6, -1));
                    assert_eq!((search.origin_cursor, search.origin_top), (9, 4));
                }
                new.handle(Event::Key(KeyEvent::new(
                    KeyCode::Char('g'),
                    KeyModifiers::CONTROL,
                )));
                if kind == 2 {
                    assert_eq!((new.tree.cursor, new.tree.top), (9, 4));
                } else {
                    assert_eq!(
                        (new.mark().line, new.mark().column),
                        (returning.line + 1, returning.column)
                    );
                    assert_eq!(new.top_mark().unwrap().line, returning_top.line + 1);
                }
            }
            Ok(())
        });
        job.wait_result().unwrap();
    }

    #[test]
    fn reload_source_keeps_surviving_line_zoom_and_independent_tree_selection() {
        for width in [100, 54] {
            let job = WorkerJob::spawn("Reload source regression", move |permit| {
                let original = (0..40)
                    .map(|n| format!("fn symbol_{n}() {{\n    // focused {n}\n}}\n"))
                    .collect::<String>();
                let path = PathBuf::from("reload-source.rs");
                let link = FileLink {
                    path: path.clone(),
                    revision: None,
                    line: None,
                    search: None,
                };
                let resource =
                    crate::resource::ResourceData::new(original.as_bytes().to_vec(), None);
                let mut old = SourceView::from_resource(
                    &link,
                    &crate::mode::RUST_MODE,
                    width,
                    30,
                    None,
                    resource,
                )
                .unwrap();
                old.start_outline();
                while !old.outline_ready {
                    permit.check()?;
                    old.poll();
                    thread::sleep(Duration::from_millis(1));
                }
                old.restore_external_mark(SourceMark {
                    exact: None,
                    line: 5,
                    column: 8,
                    screen_offset: 4,
                });
                old.set_tree_only(true);
                let selected = old
                    .outline
                    .iter()
                    .position(|symbol| symbol.name == "symbol_32")
                    .unwrap();
                old.tree.cursor = old.tree_projection.entry(selected);
                old.tree.top = old.tree.cursor - 10;
                let point = old.mark();
                let contents = (old.point, old.top);
                old.recenter_focused_window();
                assert_eq!((old.point, old.top), contents);
                let tree_screen = old.tree.cursor - old.tree.top;
                let state = State::capture(&mut old);
                let new_text = format!("// inserted\n{original}");
                let resource = crate::resource::ResourceData::new(new_text.into_bytes(), None);
                let mut new = SourceView::from_resource(
                    &link,
                    &crate::mode::RUST_MODE,
                    width,
                    30,
                    None,
                    resource,
                )
                .unwrap();
                state.restore(&mut new, permit)?;
                assert_eq!(new.mark().line, point.line + 1);
                assert_eq!(new.mark().column, point.column);
                assert_eq!(new.mark().screen_offset, point.screen_offset);
                assert!(new.tree.shown && new.tree_only());
                let selected = new.tree_projection.node(new.tree.cursor).unwrap();
                assert!(new.outline[selected].name == "symbol_32");
                assert_eq!(new.tree.cursor - new.tree.top, tree_screen);

                let scoped = new
                    .outline
                    .iter()
                    .position(|symbol| symbol.name == "symbol_1")
                    .unwrap();
                new.zoom = Some(scoped);
                new.point = new.outline[scoped].line + 1;
                new.rebuild_visibility(0);
                let state = State::capture(&mut new);
                // Delete the focused body and shorten the preceding text, so a
                // raw line-number fallback would fall outside the surviving scope.
                let resource = crate::resource::ResourceData::new(
                    b"fn symbol_1() {}\nfn other() {}\n".to_vec(),
                    None,
                );
                let mut shortened = SourceView::from_resource(
                    &link,
                    &crate::mode::RUST_MODE,
                    width,
                    30,
                    None,
                    resource,
                )
                .unwrap();
                state.restore(&mut shortened, permit)?;
                let scope = shortened.zoom.expect("surviving zoom scope");
                assert!(shortened.outline[scope].name == "symbol_1");
                assert_eq!(shortened.point, shortened.outline[scope].line);
                Ok(())
            });
            job.wait_result().unwrap();
        }
    }
}
