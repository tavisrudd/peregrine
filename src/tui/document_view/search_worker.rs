//! Immutable document search capture and worker-prepared fold projections.
use super::*;
use crate::tui::search_worker::{Query, SearchCorpus, SearchSource, SearchWork};
use crate::worker::{Latest, WorkerPermit};

pub(in crate::tui) struct Source {
    generation: u64,
    document: OutlineDocument,
    runtime: crate::mode::runtime::Runtime,
    path: PathBuf,
    capture: search_transfer::Capture,
    folded: Folds,
    window_snapshot: Folds,
    canonical: Folds,
    canonical_drawers: bool,
    canonical_fill: Option<usize>,
    drawer_snapshot: bool,
    fold_generation: u64,
    show_drawers: bool,
    size: (usize, usize),
    render_width: usize,
    theme: u64,
    paragraph: crate::render::ParagraphLayout,
    section: (usize, usize, usize),
    window: (window::FrameId, window::WindowId),
    picker: Option<usize>,
    picker_contents_only: bool,
    tree_share: Option<window::TreeShare>,
    companion: bool,
    tree_visible: bool,
    narrowing: (Option<usize>, Option<(usize, usize)>),
    point: Option<Mark>,
}

pub(in crate::tui) struct Corpus {
    app: Option<App>,
    full_view: RenderOutput,
    full_plain_lines: Vec<String>,
    full_matches: Option<MatchedRows>,
    projection: Option<(Folds, RenderOutput)>,
}

impl SearchCorpus for Corpus {
    type Rows<'a> = super::search::DocumentSearchRows<'a>;
    fn rows<'a>(&'a mut self, permit: &'a WorkerPermit) -> Self::Rows<'a> {
        let app = self
            .app
            .as_ref()
            .expect("prepared document search projection");
        let (start, end) = app.content_range();
        super::search::DocumentSearchRows {
            view: &app.view,
            document: app.buffer.prepared_document(),
            base: app.source_byte_base,
            row_range: start..end,
            permit: Some(permit),
        }
    }
}

impl Source {
    fn prepare_app(&self, permit: &WorkerPermit) -> Result<App, String> {
        permit.check()?;
        let mut folded = self.canonical.window(self.document.canonical_range());
        super::super::fold_state::merge_edits(&mut folded, &self.window_snapshot, &self.folded, 0);
        permit.check()?;
        let drawers = if self.show_drawers != self.drawer_snapshot {
            self.show_drawers
        } else {
            self.canonical_drawers
        };
        let mut app = App::prepare_literal_shell(
            self.document.clone(),
            self.runtime.clone(),
            &self.path,
            (self.render_width, self.size.1),
            drawers,
            folded,
            permit,
        )?;
        app.width = self.size.0;
        app.source_byte_base = self.section.0;
        app.source_line_base = self.section.1;
        app.total_source_lines = self.section.2;
        app.picker_rows = self.picker;
        app.picker_contents_only = self.picker_contents_only;
        app.tree_share = self.tree_share;
        app.companion_preview = self.companion;
        app.tree_visible = self.tree_visible;
        app.narrowed_to = self.narrowing.0;
        app.narrow_range = self.narrowing.1;
        app.paragraph_layout = self.paragraph.with_fill_column(self.effective_fill());
        // Capture contains only compact native state. The shared worker builds
        // occurrences once, after the final fold projection is installed.
        app.set_search(Some(self.capture.native.clone()));
        app.rendered_width = self.render_width;
        permit.check()?;
        Ok(app)
    }

    fn effective_fill(&self) -> usize {
        self.canonical_fill.unwrap_or_else(|| {
            crate::render::ParagraphLayout::default_fill_column(self.document.mode())
        })
    }
    fn effective_drawers(&self) -> bool {
        if self.show_drawers != self.drawer_snapshot {
            self.show_drawers
        } else {
            self.canonical_drawers
        }
    }
    fn current(&self, app: &App) -> bool {
        self.generation == app.search_work_generation
            && self
                .document
                .shares_prepared(app.buffer.prepared_document())
            && self.runtime.same(app.buffer.runtime())
            && self.window == (app.frame_id, app.window_id)
            && self.section
                == (
                    app.source_byte_base,
                    app.source_line_base,
                    app.total_source_lines,
                )
            && self.point == app.current_mark()
            && self.size == (app.width, app.height)
            && self.render_width == app.frame_layout().rects.body.width
            && self.theme == faces::generation()
            && self.paragraph.fill_column() == app.paragraph_layout.fill_column()
            && self.paragraph.headings() == app.paragraph_layout.headings()
            && self.fold_generation == app.buffer.shared_state().layout_generation()
            && self.folded.same_snapshot(&app.folded)
            && self.window_snapshot.same_snapshot(&app.fold_snapshot)
            && self.show_drawers == app.show_drawers
            && self.picker == app.picker_rows
            && self.picker_contents_only == app.picker_contents_only
            && self.tree_share == app.tree_share
            && self.companion == app.companion_preview
            && self.tree_visible == app.tree_visible
            && self.narrowing == (app.narrowed_to, app.narrow_range)
            && app.search().is_some_and(|search| {
                let before = &self.capture.native;
                search.mode == before.mode
                    && search.query == before.query
                    && search.input_cursor == before.input_cursor
                    && search.direction == before.direction
            })
    }
}

impl SearchSource for Source {
    type Key = (
        crate::document::PreparedRevision,
        usize,
        usize,
        usize,
        usize,
        crate::render::HeadingDisplay,
        bool,
        u64,
    );
    type Corpus = Corpus;
    type Publication = App;
    fn key(&self) -> Self::Key {
        (
            self.document.revision(),
            self.render_width,
            self.section.0,
            self.document.len(),
            self.effective_fill(),
            self.paragraph.headings(),
            self.effective_drawers(),
            self.theme,
        )
    }
    fn prepare(&self, permit: &WorkerPermit) -> Result<Corpus, String> {
        permit.check()?;
        Ok(Corpus {
            app: None,
            full_view: RenderOutput::default(),
            full_plain_lines: Vec::new(),
            full_matches: None,
            projection: None,
        })
    }
    fn prepare_query(
        &self,
        corpus: &mut Corpus,
        query: &Query,
        permit: &WorkerPermit,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut app = self.prepare_app(permit)?;
        app.full_view = std::mem::take(&mut corpus.full_view);
        app.full_plain_lines = std::mem::take(&mut corpus.full_plain_lines);
        app.full_matches = corpus.full_matches.take();
        app.undo_search_folds();
        app.reveal_line_matches(&query.query, permit);
        permit.check()?;
        let prepared = corpus
            .projection
            .as_ref()
            .filter(|(folded, _)| *folded == app.folded)
            .map(|(_, view)| view.copy_prepared(permit))
            .transpose()?
            .map(|view| Arc::new(super::super::entry_view::Retired::new(view)));
        // The one shared projection installer handles both cold render and
        // immutable reuse. Native matching belongs only to SearchCache below.
        let search = app.take_search();
        app.reflow_with_projection(self.size.0, self.size.1, prepared);
        app.set_search(search);
        permit.check()?;
        if !corpus
            .projection
            .as_ref()
            .is_some_and(|(folded, _)| *folded == app.folded)
        {
            corpus.projection = Some((app.folded.clone(), app.view.copy_prepared(permit)?));
        }
        // A failed nonempty query keeps the last displayed point and viewport.
        // A selected result below may replace them; empty input restores origin.
        if let Some(mark) = self.point.as_ref() {
            if let Some(row) = app.row_for_mark(mark) {
                app.set_point_row(row);
                app.retain_exact_mark(mark);
                app.top = row.saturating_sub(mark.screen_offset);
                // Reveal only a point that left the window: re-placing one
                // already shown could clamp the top across the header's
                // boundary and move the kept viewport.
                if !crate::tui::motion::PointMotion::window_rows(&app).shows_point() {
                    app.keep_point_visible();
                }
            }
        }
        let selected_start = (query.direction > 0)
            .then(|| self.capture.selected_start())
            .flatten();
        let anchor = selected_start
            .or(self.point.as_ref())
            .and_then(|mark| mark.exact.as_ref())
            .and_then(|point| {
                if let crate::position::SnapshotPosition::Prepared(point) = point {
                    app.view.presented_boundary_for_position(
                        app.buffer.prepared_document(),
                        app.source_byte_base,
                        point,
                    )
                } else {
                    None
                }
            })
            .unwrap_or((app.search().map_or(0, |search| search.line_anchor), 0));
        let origin_mark = app.search().and_then(|search| search.origin_mark.clone());
        if let Some(origin_row) = origin_mark.as_ref().and_then(|mark| app.row_for_mark(mark)) {
            let screen_offset = self
                .capture
                .native
                .origin
                .saturating_sub(self.capture.native.origin_top);
            let top = origin_row
                .saturating_sub(screen_offset)
                .min(app.content_range().1.saturating_sub(app.viewport_height()));
            if let Some(search) = app.search_mut() {
                search.origin = origin_row;
                search.origin_top = top;
                search.line_anchor = anchor.0;
            }
        }
        corpus.app = Some(app);
        Ok(Some(anchor))
    }
    fn query_publication(
        &self,
        corpus: &mut Corpus,
        session: &search_ui::SearchSession,
        permit: &WorkerPermit,
    ) -> Result<App, String> {
        permit.check()?;
        let mut app = corpus.app.take().expect("prepared query");
        let mut session = session.clone();
        // Query edits retain a still-matching selected start through producer
        // correspondence, even when fold reflow changes its displayed row.
        let selected_start = self
            .capture
            .selected_start()
            .and_then(|mark| mark.exact.as_ref())
            .and_then(crate::position::SnapshotPosition::prepared)
            .and_then(|point| {
                app.view.presented_boundary_for_position(
                    app.buffer.prepared_document(),
                    app.source_byte_base,
                    point,
                )
            });
        if let Some((row, start)) = selected_start {
            if let Some(index) = session
                .occurrences
                .occurrences
                .iter()
                .position(|at| at.row == row && at.start == start)
            {
                session.occurrences.select_physical(index);
                let (from, to) = app.content_range();
                let mut rows = super::search::DocumentSearchRows {
                    view: &app.view,
                    document: app.buffer.prepared_document(),
                    base: app.source_byte_base,
                    row_range: from..to,
                    permit: Some(permit),
                };
                session.capture_selected_anchors(&mut rows);
            }
        }
        let selected = session.occurrences.selected();
        let empty = session.query.is_empty();
        let search = app.search_mut().expect("active query");
        search.matches = session.candidate_rows().to_vec();
        search.session = session;
        search.rebase_if_wrapped();
        if let Some(selected) = selected {
            app.preview_search_candidate(SearchMode::Lines, selected.row);
        } else if empty {
            let search = app.search().expect("active query");
            let mark = search.origin_mark.clone();
            let row = mark
                .as_ref()
                .and_then(|mark| app.row_for_mark(mark))
                .unwrap_or(search.origin);
            let top = search.origin_top;
            app.set_point_row(row);
            if let Some(mark) = mark.as_ref() {
                app.retain_exact_mark(mark);
            }
            app.top = top;
            app.keep_point_visible();
            if let Some(search) = app.search_mut() {
                search.origin = row;
                search.line_anchor = row;
            }
        }
        corpus.full_view = std::mem::take(&mut app.full_view);
        corpus.full_plain_lines = std::mem::take(&mut app.full_plain_lines);
        corpus.full_matches = app.full_matches.take();
        Ok(app)
    }
}

impl App {
    fn search_source(&self) -> Option<Source> {
        let (fold_generation, canonical, canonical_drawers, canonical_fill) =
            self.buffer.shared_state().search_snapshot();
        Some(Source {
            generation: self.search_work_generation,
            document: self
                .buffer
                .prepared_document()
                .section(self.source_byte_base..self.source_byte_base + self.source.len()),
            runtime: self.buffer.runtime().clone(),
            path: self.buffer.path().to_path_buf(),
            capture: search_transfer::Capture::new(self)?,
            folded: self.folded.clone(),
            window_snapshot: self.fold_snapshot.clone(),
            canonical,
            canonical_drawers,
            canonical_fill,
            drawer_snapshot: self.drawer_snapshot,
            fold_generation,
            show_drawers: self.show_drawers,
            size: (self.width, self.height),
            render_width: self.frame_layout().rects.body.width,
            theme: faces::generation(),
            paragraph: self.paragraph_layout,
            section: (
                self.source_byte_base,
                self.source_line_base,
                self.total_source_lines,
            ),
            window: (self.frame_id, self.window_id),
            picker: self.picker_rows,
            picker_contents_only: self.picker_contents_only,
            tree_share: self.tree_share,
            companion: self.companion_preview,
            tree_visible: self.tree_visible,
            narrowing: (self.narrowed_to, self.narrow_range),
            point: self.current_mark(),
        })
    }
    pub(super) fn request_search_work(&mut self) {
        self.search_work_generation = self.search_work_generation.wrapping_add(1);
        let Some(source) = self.search_source() else {
            return;
        };
        let native = &source.capture.native;
        let query = Query {
            query: native.query.clone(),
            input_cursor: native.input_cursor,
            direction: native.direction,
            origin: native.session.origin.clone(),
            anchor: (native.line_anchor, 0),
            purpose: search_ui::RebuildPurpose::ProjectionReplacement,
        };
        self.search_work
            .get_or_insert_with(|| Box::new(SearchWork::new()))
            .query(source, query);
        if let Some(search) = self.search_mut() {
            search.matches.clear();
            search.session.occurrences.clear();
            search.session.selected_anchors = None;
        }
    }
    #[cfg(test)]
    pub(in crate::tui) fn wait_for_search_work(&mut self) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.search_work_pending() {
            self.poll_search_work();
            assert!(Instant::now() < until, "document search did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub(in crate::tui) fn search_work_generation(&self) -> u64 {
        self.search_work_generation
    }
    pub(in crate::tui) fn search_work_pending(&self) -> bool {
        self.search_work.as_ref().is_some_and(|work| work.pending())
    }
    pub(super) fn poll_search_work(&mut self) -> bool {
        let Some(result) = self.search_work.as_mut().and_then(|work| work.poll()) else {
            return false;
        };
        match result {
            Latest::Current(Ok(completion)) if completion.source.current(self) => {
                let work = self.search_work.take();
                let generation = self.search_work_generation;
                let baseline = completion.source.folded.clone();
                completion
                    .publication
                    .into_inner()
                    .install_prepared_stage(self, baseline);
                self.search_work = work;
                self.search_work_generation = generation;
                true
            }
            Latest::Current(Ok(_)) => {
                self.request_search_work();
                false
            }
            Latest::Current(Err(error)) => {
                self.echo_message = Some(error.into());
                true
            }
            Latest::Stale(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folded_query_preparation_keeps_rendering_off_the_ui() {
        let text = format!(
            "* Hidden\n{}needle\n* Other\nother\n",
            "body\n".repeat(2000)
        );
        let mut app = App::new(&text, Path::new("search.org"), 54, 24);
        app.folded.insert(0);
        app.reflow(54, 24);
        app.start_search(1);
        let origin = app.source_point().cloned();
        app.search_mut().unwrap().session.query = "needle".into();
        let before = app.folded.clone();
        let reflows = app.reflows;
        app.refresh_search();
        assert!(app.search_work_pending());
        assert!(app.full_plain_lines.is_empty());
        assert!(app.folded.same_snapshot(&before));
        assert_eq!(app.reflows, reflows);
        app.wait_for_search_work();
        assert_eq!(app.search().unwrap().occurrences.occurrences.len(), 1);
        assert!(app.view.text.contains("needle"));
        app.search_mut().unwrap().session.query.clear();
        app.refresh_search();
        app.wait_for_search_work();
        assert_eq!(app.source_point(), origin.as_ref());
        assert!(app.folded.contains(&0));
        assert!(!app.view.text.contains("needle"));
    }
    #[test]
    fn unmatched_query_keeps_last_point_instead_of_shell_origin() {
        let text = format!("* Root\n{}needle\n", "body\n".repeat(60));
        let mut app = App::new(&text, Path::new("no-hit.org"), 54, 24);
        app.start_search(1);
        app.search_mut().unwrap().session.query = "needle".into();
        app.refresh_search();
        app.wait_for_search_work();
        let point = app.source_point().cloned();
        let top = app.top;
        app.search_mut().unwrap().session.query = "needle-missing".into();
        app.refresh_search();
        app.wait_for_search_work();
        assert_eq!(app.source_point(), point.as_ref());
        assert_eq!(app.top, top);
        assert!(app.search().unwrap().occurrences.occurrences.is_empty());
    }

    #[test]
    fn repeated_query_reuses_proved_fold_projection_but_empty_restores_folds() {
        let mut app = App::new(
            "* Hidden\nneedle body\n* Other\nother\n",
            Path::new("cache.org"),
            54,
            24,
        );
        app.folded.insert(0);
        app.reflow(54, 24);
        app.start_search(1);
        let origin = app.source_point().cloned();
        app.search_mut().unwrap().session.query = "need".into();
        app.refresh_search();
        app.wait_for_search_work();
        let layout = app.view.position_layout();
        assert!(app.view.text.contains("needle body"));
        for query in ["needle", "need", "needle"] {
            app.search_mut().unwrap().session.query = query.into();
            app.refresh_search();
            app.wait_for_search_work();
            assert_eq!(app.view.position_layout(), layout);
            assert_eq!(app.search().unwrap().occurrences.occurrences.len(), 1);
            assert!(app.source_point().is_some());
        }
        app.search_mut().unwrap().session.query.clear();
        app.refresh_search();
        app.wait_for_search_work();
        assert_ne!(app.view.position_layout(), layout);
        assert!(app.folded.contains(&0));
        assert_eq!(app.source_point(), origin.as_ref());
    }

    #[test]
    fn query_captures_canonical_peer_settings_without_ui_reflow() {
        let mut app = App::new(
            "* Root\nneedle body\n* Peer\npeer body\n",
            Path::new("peer.org"),
            100,
            24,
        );
        app.folded.insert(0);
        app.reflow(100, 24);
        let mut peer = app.attached_view(54, 24, None);
        let peer_key = peer
            .outline
            .iter()
            .find(|node| node.path == "Peer")
            .unwrap()
            .offset;
        app.start_search(1);
        peer.folded.insert(peer_key);
        peer.set_show_drawers(true);
        let reflows = app.reflows;
        app.search_mut().unwrap().query = "needle".into();
        app.refresh_search();
        assert_eq!(app.reflows, reflows);
        app.wait_for_search_work();
        assert!(!app.folded.contains(&0));
        assert!(app.folded.contains(&peer_key));
        assert!(app.show_drawers);
        assert!(!app.view.text.contains("peer body"));
    }
    #[test]
    fn captured_query_rejects_geometry_and_peer_fold_changes() {
        let mut app = App::new(
            "* One\nneedle\n* Two\nbody\n",
            Path::new("search.org"),
            100,
            24,
        );
        app.start_search(1);
        app.search_mut().unwrap().session.query = "needle".into();
        let source = app.search_source().unwrap();
        assert!(source.current(&app));
        app.width = 54;
        assert!(!source.current(&app));
        app.width = 100;
        app.folded.insert(0);
        assert!(!source.current(&app));
        app.cancel_search();
        assert!(!source.current(&app));
    }
}
