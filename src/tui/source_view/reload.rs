//! Source-state restoration for an explicit disk refresh.
use super::*;
use crate::tui::navigation::reload::{unique_matches, LineMap};

#[derive(Clone)]
pub(in crate::tui) struct State {
    fold_revision: u64,
    size: (usize, usize),
    search: Option<(String, usize, usize)>,
    tree_search: Option<(String, usize, usize)>,
    picker: Option<(String, usize, usize)>,
    resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    folded: HashSet<usize>,
    zoom: Option<usize>,
    mark: SourceMark,
    marks: Vec<SourceMark>,
    shown: bool,
    focused: bool,
    tree_selection: Option<(usize, usize)>,
    tree_origin: Option<crate::tui::Mark>,
}
impl State {
    pub(in crate::tui) fn capture(view: &mut SourceView) -> Self {
        view.refresh_buffer_state();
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
            folded: view.folded.clone(),
            zoom: view.zoom,
            mark: view.mark(),
            marks: view.marks.snapshot(),
            shown: view.tree.shown,
            focused: view.tree_only(),
            tree_selection: view
                .tree_projection
                .node(view.tree.cursor)
                .map(|node| (node, view.tree.cursor.saturating_sub(view.tree.top))),
            tree_origin: view.tree.origin,
        }
    }
    pub(in crate::tui) fn still_current(&self, view: &mut SourceView, geometry: bool) -> bool {
        view.refresh_buffer_state();
        self.fold_revision == view.fold_generation
            && (!geometry || self.size == (view.width, view.height))
            && (if geometry {
                self.mark == view.mark()
            } else {
                self.mark.line == view.mark().line && self.mark.column == view.mark().column
            })
            && self.marks == view.marks.snapshot()
            && self.zoom == view.zoom
            && self.shown == view.tree.shown
            && self.focused == view.tree_only()
            && self
                .tree_selection
                .map(|(node, offset)| (node, geometry.then_some(offset)))
                == view.tree_projection.node(view.tree.cursor).map(|node| {
                    (
                        node,
                        geometry.then_some(view.tree.cursor.saturating_sub(view.tree.top)),
                    )
                })
            && self.tree_origin == view.tree.origin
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
    pub(in crate::tui) fn restore(
        self,
        view: &mut SourceView,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        self.restore_with_buffer(view, permit, true)
    }
    pub(in crate::tui) fn restore_window(
        self,
        view: &mut SourceView,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        self.restore_with_buffer(view, permit, false)
    }
    fn restore_with_buffer(
        self,
        view: &mut SourceView,
        permit: &WorkerPermit,
        buffer_state: bool,
    ) -> Result<(), String> {
        view.start_outline();
        while !view.outline_ready {
            permit.check()?;
            view.poll();
            thread::sleep(Duration::from_millis(1));
        }
        permit.check()?;
        let old_outline = prepare_outline(
            source_outline::parse(self.mode, &self.resource.bytes),
            self.resource.line_starts.len(),
            self.mode,
        );
        permit.check()?;
        let old_text = String::from_utf8_lossy(&self.resource.bytes);
        let new_text = String::from_utf8_lossy(&view.resource.bytes);
        let map = LineMap::new(&old_text, &new_text, permit)?;
        fn keys(
            symbols: &[Symbol],
            parents: &[usize],
            permit: &WorkerPermit,
        ) -> Result<Vec<String>, String> {
            let mut keys: Vec<String> = Vec::with_capacity(symbols.len());
            for (index, entry) in symbols.iter().enumerate() {
                permit.check()?;
                let parent = keys.get(parents[index]).map_or("", String::as_str);
                keys.push(format!("{parent}\x1f{}", entry.qualified));
            }
            Ok(keys)
        }
        let indices = unique_matches(
            &keys(&old_outline.symbols, &old_outline.parents, permit)?,
            &keys(&view.outline, &view.outline_parents, permit)?,
            permit,
        )?;
        let symbol = |index: usize| indices.get(index).copied().flatten();
        let folded = self.folded.into_iter().filter_map(symbol).collect();
        let zoom = self.zoom.and_then(|mut index| loop {
            if let Some(next) = symbol(index) {
                break Some(next);
            }
            let depth = old_outline.symbols.get(index)?.depth;
            match old_outline.symbols[..index]
                .iter()
                .rposition(|entry| entry.depth < depth)
            {
                Some(parent) => index = parent,
                None => break None,
            }
        });
        let remap = |mut mark: SourceMark| {
            mark.line = map.point(mark.line);
            mark.column = map.column(mark.line, mark.column);
            mark
        };
        let mut mark = remap(self.mark);
        if let Some(index) = zoom {
            let scope = &view.outline[index];
            mark.line = mark.line.clamp(scope.line, scope.end_line.max(scope.line));
            mark.column = map.column(mark.line, mark.column);
        }
        let marks: Vec<_> = self.marks.into_iter().map(remap).collect();
        let tree_selection = self
            .tree_selection
            .and_then(|(index, screen)| symbol(index).map(|index| (index, screen)));
        let tree_origin = self.tree_origin.map(|mut origin| {
            let mark = remap(SourceMark {
                line: origin.source_line,
                column: origin.source_column,
                screen_offset: origin.screen_offset,
            });
            origin.source_line = mark.line;
            origin.source_column = mark.column;
            origin
        });
        if buffer_state {
            view.folded = folded;
        }
        view.zoom = zoom;
        view.tree.shown = self.shown;
        view.set_tree_only(self.focused);
        view.point = mark.line;
        view.rebuild_visibility(mark.screen_offset);
        view.restore_external_mark(mark);
        if buffer_state {
            view.buffer.marks = marks.into();
        }
        if let Some((index, screen)) = tree_selection {
            let entry = view.tree_projection.entry(index);
            view.tree.cursor = entry;
            view.tree.top = entry.saturating_sub(screen);
            view.tree.previewed = Some(entry);
        }
        view.tree.origin = tree_origin;
        permit.check()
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
