//! Source-state restoration for an explicit disk refresh.
use super::*;
use crate::position::{unique_matches, LineMap};

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    size: (usize, usize),
    search: Option<(String, usize, usize)>,
    tree_search: Option<(String, usize, usize)>,
    picker: Option<(String, usize, usize)>,
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    buffer: Arc<super::super::state_transfer::BufferLayout<HashSet<usize>, SourceMark>>,
    layout: super::super::state_transfer::Layout<SourceMark>,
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
            search: view
                .search()
                .map(|search| (search.query.clone(), search.input_cursor, search.selected)),
            tree_search: view
                .tree_search()
                .map(|search| (search.query.clone(), search.input_cursor, search.selected)),
            picker: view
                .picker
                .as_ref()
                .map(|picker| (picker.query.clone(), picker.input_cursor, picker.selected)),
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
                point_mark(&self.layout).line == view.mark().line
                    && point_mark(&self.layout).column == view.mark().column
            })
            && self
                .layout
                .viewport
                .matches(&capture_layout(view).viewport, |left, right| {
                    left.line == right.line && left.column == right.column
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
            && self.layout.companion.origin == view.tree.origin.map(source_mark)
            && self.search.as_ref().map(|(q, c, s)| (q.as_str(), *c, *s))
                == view
                    .search()
                    .map(|search| (search.query.as_str(), search.input_cursor, search.selected))
            && self
                .tree_search
                .as_ref()
                .map(|(q, c, s)| (q.as_str(), *c, *s))
                == view
                    .tree_search()
                    .map(|search| (search.query.as_str(), search.input_cursor, search.selected))
            && self.picker.as_ref().map(|(q, c, s)| (q.as_str(), *c, *s))
                == view
                    .picker
                    .as_ref()
                    .map(|picker| (picker.query.as_str(), picker.input_cursor, picker.selected))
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
                .copied()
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
        view.current_line_highlight = layout.highlight.carried_to(view.point_line());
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
            lines: LineMap::new(old, new, permit)?,
            nodes,
        })
    }
    fn mark(&self, mut mark: SourceMark, permit: &WorkerPermit) -> Result<SourceMark, String> {
        permit.check()?;
        mark.line = self.lines.point(mark.line);
        mark.column = self.lines.column(mark.line, mark.column, permit)?;
        Ok(mark)
    }
}
fn point_mark(layout: &super::super::state_transfer::Layout<SourceMark>) -> SourceMark {
    match layout.point {
        super::super::state_transfer::Point::Source(mark) => mark,
        super::super::state_transfer::Point::Leading(_) => {
            unreachable!("source point is file-backed")
        }
    }
}
fn source_mark(mark: crate::tui::Mark) -> SourceMark {
    SourceMark {
        line: mark.source_line,
        column: mark.source_column,
        screen_offset: mark.screen_offset,
    }
}
fn document_mark(mark: SourceMark) -> crate::tui::Mark {
    crate::tui::Mark {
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
    let viewport =
        view.visible
            .line_at(view.top)
            .map_or(Viewport::PointOffset(point.screen_offset), |line| {
                Viewport::Source(
                    SourceMark {
                        line,
                        column: view
                            .literal_columns
                            .get(line.saturating_sub(1))
                            .and_then(|columns| columns.get(view.visible.part_at(view.top)))
                            .copied()
                            .unwrap_or(1),
                        screen_offset: 0,
                    },
                    point.screen_offset,
                )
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
            origin: view.tree.origin.map(source_mark),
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
