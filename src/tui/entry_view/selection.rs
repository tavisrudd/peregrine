//! Selection adapters over the same entry query, projection and preview controller.
use super::*;
use crate::tui::faces;

use crate::selection::{CandidateId, Target as SelectionTarget};
use std::collections::{HashMap, HashSet};

pub(super) fn collection_status(total: usize, listed: usize) -> String {
    format!(
        "{total} selected · {} not listed",
        total.saturating_sub(listed)
    )
}

pub(super) struct ReviewOrigin {
    query: String,
    cursor: usize,
    focus: Option<EntryIdentity>,
}
impl Prepared {
    pub(super) fn decorate_selection(&mut self, snapshot: &SelectionSnapshot) {
        let selected: HashMap<_, _> = snapshot
            .members
            .iter()
            .map(|value| (&value.id, value))
            .collect();
        let targets: HashMap<_, _> = snapshot
            .members
            .iter()
            .map(|value| (&value.target, value))
            .collect();
        let mut listed = HashSet::<&CandidateId>::new();
        for row in &mut self.projection.rows {
            let retained = row.candidate.as_ref().and_then(|value| {
                selected
                    .get(&value.id)
                    .or_else(|| targets.get(&value.target))
                    .copied()
            });
            let member = retained.is_some();
            let unresolved = retained.is_some_and(|retained| {
                listed.insert(&retained.id);
                snapshot.unresolved.contains(&retained.id)
                    || row
                        .candidate
                        .as_ref()
                        .is_some_and(|value| value.target != retained.target)
            });
            let face = faces::PICKER_COLLECTED.get();
            row.gutter = TreeGutter {
                background: if member { face.bg } else { None },
                marker: unresolved.then_some('!'),
            };
        }
        let hidden = snapshot
            .members
            .iter()
            .filter(|value| !listed.contains(&value.id))
            .count();
        self.collection_status =
            collection_status(snapshot.members.len(), snapshot.members.len() - hidden);
    }
}
impl EntryWindow {
    pub(super) fn collect_preview_candidate(
        &mut self,
        candidate: Arc<Candidate>,
        session: &mut SelectionSession,
    ) {
        self.cancel_accept();
        self.record_collection_result(session.collect(candidate));
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
    }

    fn record_collection_result(
        &mut self,
        result: Result<bool, crate::tui::selection::SelectionError>,
    ) -> bool {
        match result {
            Ok(_) => {
                self.collection_error = None;
                true
            }
            Err(error) => {
                self.collection_error = Some(error.to_string());
                false
            }
        }
    }
    pub(in crate::tui) fn pick_configured(&self) -> bool {
        self.pick_types.is_some()
    }
    pub(in crate::tui) fn pick_initial_error(&self) -> Option<&str> {
        (self.unprepared && !self.opening_pending && !self.notice.is_empty())
            .then_some(self.notice.as_str())
    }
    pub(in crate::tui) fn configure_pick(
        &mut self,
        options: &crate::pick::Options,
        query: Option<String>,
    ) {
        self.set_pick_options(options.types, query);
        self.query_key = None;
        self.schedule();
    }
    pub(super) fn configure_pick_startup(&mut self, startup: &super::PickStartup) {
        self.set_pick_options(startup.types, Some(startup.query.clone()));
    }
    fn set_pick_options(&mut self, types: crate::pick::Types, query: Option<String>) {
        self.dirty |= ENTRY_COLLECTION;
        self.pick_types = Some(types);
        self.search_options.collect = true;
        if let Some(query) = query {
            // File-only queries ignore the occurrence option; content queries
            // start with individual physical-line candidates.
            self.search_options.occurrences = true;
            self.query = query;
            self.input_cursor = self.query.len();
        }
    }
    pub(in crate::tui) fn pick_ready(&self) -> bool {
        self.selection_ready()
            && !self.opening_pending()
            && !self.startup_location_pending()
            && !(self.selected_target().is_none() && self.discovery_pending())
    }
    pub(in crate::tui) fn defer_pick_accept(&mut self) {
        self.pending_accept = true;
        self.dirty |= ENTRY_PREVIEW;
    }
    pub(in crate::tui) fn pick_authority(&self) -> PickAuthority {
        PickAuthority {
            revision: self.revision,
            query: self.query_generation,
            refresh: self.refresh_generation,
            focus: self.selected,
        }
    }
    #[cfg(test)]
    pub(in crate::tui) fn pick_query_focus(&self) -> (u64, usize) {
        (self.query_generation, self.selected)
    }
    pub(in crate::tui) fn focused_candidate(&self) -> Option<Arc<Candidate>> {
        if let Some(location) = self.active_startup_location() {
            return Some(location.candidate.clone());
        }
        if self.startup_location.is_some() {
            return None;
        }
        self.selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows.get(*row))
            .and_then(|row| row.candidate.clone())
    }
    pub(in crate::tui) fn focused_directory(&self) -> bool {
        self.selected_target()
            .is_some_and(|(_, directory)| *directory)
    }
    pub(in crate::tui) fn pick_notice(&mut self, notice: String) {
        self.collection_error = Some(notice);
    }
    pub(in crate::tui) fn cancel_pick_notice(&mut self) {
        if self.collection_error.as_deref() == Some("Validating selection…") {
            self.collection_error = None;
        }
    }
    /// Synchronize only when window authority changes. Warm polling borrows scalars.
    pub(in crate::tui) fn poll_selection(
        &mut self,
        session: Option<&mut SelectionSession>,
    ) -> bool {
        if self.dirty & ENTRY_COLLECTION == 0 {
            return false;
        }
        self.dirty &= !ENTRY_COLLECTION;
        if self.dirty == 0 {
            self.retry_interval = ENTRY_WORK_POLL;
        }
        #[cfg(test)]
        {
            self.collection_entries += 1;
        }
        let Some(session) = session else {
            if self.collection.is_none() {
                return false;
            }
            self.collection = None;
            self.pending_selection = None;
            self.collection_error = None;
            self.collection_status.clear();
            self.search_options.collect = false;
            self.leave_review();
            self.query_key = None;
            self.schedule();
            return true;
        };
        let mut changed = false;
        let refresh = self
            .buffer
            .current
            .try_lock()
            .ok()
            .map(|value| value.refresh_generation);
        if refresh.is_none() {
            self.dirty |= ENTRY_COLLECTION;
        }
        if let Some(refresh) = refresh {
            if refresh != self.validation_revision {
                self.validation_revision = refresh;
                changed |= session.invalidate_validation();
            }
        }
        let current = self.collection.as_ref().is_some_and(|value| {
            value.session_id == session.id()
                && value.owner == session.owner()
                && value.revision == session.revision()
        });
        if !current {
            self.collection = Some(session.snapshot());
            self.search_options.collect = true;
            if self.review_origin.is_some() {
                self.query_key = None;
            }
            self.cancel_accept();
            self.schedule();
            changed = true;
        }
        if self.pending_selection.is_some() && self.selection_ready() {
            let command = self.pending_selection.take().expect("pending command");
            self.selection_command(command, Some(session));
            changed = true;
        }
        if self.pending_selection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        changed
    }
    fn selection_ready(&self) -> bool {
        self.query_job.is_none() && self.job.is_none() && self.refresh.is_none()
    }
    pub(in crate::tui) fn selection_pending(&self) -> bool {
        self.pending_selection.is_some()
    }
    pub(in crate::tui) fn cancel_selection_input(&mut self) {
        self.pending_selection = None;
    }
    pub(in crate::tui) fn selection_command(
        &mut self,
        command: Command,
        session: Option<&mut SelectionSession>,
    ) -> bool {
        if !matches!(
            command,
            Command::PickerToggleSelection
                | Command::PickerCollectFile
                | Command::PickerClearSelection
                | Command::PickerReviewSelection
        ) {
            return false;
        }
        let Some(session) = session else {
            return false;
        };
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
        self.cancel_accept();
        self.collection_error = None;
        match command {
            Command::PickerClearSelection => {
                session.clear();
            }
            Command::PickerReviewSelection => {
                if self.review_origin.is_some() {
                    self.leave_review();
                } else {
                    self.review_origin = Some(ReviewOrigin {
                        query: std::mem::take(&mut self.query),
                        cursor: self.input_cursor,
                        focus: self.selected_identity(),
                    });
                    self.input_cursor = 0;
                    self.preferred_target = None;
                }
                self.query_key = None;
                self.schedule();
            }
            Command::PickerToggleSelection | Command::PickerCollectFile => {
                if !self.selection_ready() {
                    self.pending_selection = Some(command);
                    return true;
                }
                let Some(candidate) = self.focused_candidate() else {
                    self.collection_error = Some("This entry cannot be collected".to_owned());
                    return true;
                };
                let result = if command == Command::PickerCollectFile {
                    if self
                        .pick_types
                        .is_some_and(|types| !types.contains(crate::pick::Types::FILE))
                    {
                        self.collection_error =
                            Some("File results are excluded by --types".to_owned());
                        return true;
                    }
                    if let Some(file) = self
                        .query_facts
                        .as_ref()
                        .and_then(|facts| facts.containing_file(&candidate))
                    {
                        session.collect(file)
                    } else {
                        self.collection_error =
                            Some("This candidate has no collectible file".to_owned());
                        return true;
                    }
                } else {
                    if self
                        .pick_types
                        .is_some_and(|types| !types.permits(&candidate.target))
                    {
                        self.collection_error =
                            Some("This result type is excluded by --types".to_owned());
                        return true;
                    }
                    session.toggle(candidate)
                };
                if self.record_collection_result(result)
                    && command == Command::PickerToggleSelection
                {
                    self.step_match(true);
                }
            }
            _ => unreachable!(),
        }
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
        true
    }
    fn leave_review(&mut self) {
        if let Some(origin) = self.review_origin.take() {
            self.query = origin.query;
            self.input_cursor = origin.cursor;
            self.preferred_target = origin.focus;
        }
    }
}

pub(super) struct ReviewQuery {
    candidates: Vec<Arc<Candidate>>,
}
impl ReviewQuery {
    pub(super) fn prepare(
        snapshot: SelectionSnapshot,
        query: &str,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let matcher = crate::search_pattern::Orderless::new(query);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut candidates = Vec::new();
        for member in snapshot.members {
            permit.check()?;
            if matcher.matches(&member.label) {
                candidates.push(member);
            }
        }
        Ok(Self { candidates })
    }
}
impl EntryQuery for ReviewQuery {
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        (!matches!(candidate.target, SelectionTarget::Directory(_)))
            .then(|| candidate.containing_file())
    }
    fn project(
        &self,
        budget: usize,
        _columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let mut rows = Vec::new();
        for candidate in &self.candidates {
            permit.check()?;
            rows.push(EntryRow {
                candidate: Some(candidate.clone()),
                text: candidate.label.clone(),
                highlights: Vec::new(),
                level: 0,
                matched: true,
                target: Some((
                    candidate.target.path().to_owned(),
                    matches!(candidate.target, SelectionTarget::Directory(_)),
                )),
                location: match &candidate.target {
                    SelectionTarget::File(_) | SelectionTarget::Directory(_) => None,
                    SelectionTarget::Location { hint, .. } => Some(hint.clone()),
                },
                gutter: TreeGutter::default(),
            });
        }
        Ok(EntryProjection {
            keyboard_start_row: 0,
            match_face: crate::tui::faces::SEARCH_MATCH,
            matched: rows.len(),
            overflow: rows.len() > budget,
            partial: false,
            selected: selected.map(Path::to_owned).or_else(|| {
                rows.first()
                    .and_then(|row| row.target.as_ref().map(|value| value.0.clone()))
            }),
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_count::count_allocations;
    use std::time::{Duration, Instant};

    struct Source;
    static SOURCE: Source = Source;
    struct Snapshot;
    struct Query(ReviewQuery);
    fn candidates() -> Vec<Arc<Candidate>> {
        ["alpha", "beta", "gamma"]
            .into_iter()
            .map(|name| {
                Arc::new(Candidate {
                    id: CandidateId {
                        producer: "test/independent",
                        key: Arc::from(name.as_bytes()),
                    },
                    target: SelectionTarget::File(PathBuf::from(format!(
                        "/candidate-fixture/{name}"
                    ))),
                    label: name.to_owned(),
                })
            })
            .collect()
    }
    impl EntrySource for Source {
        fn load(
            &self,
            _: &Path,
            _: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            permit.check()?;
            Ok(Arc::new(Snapshot))
        }
    }
    impl EntrySnapshot for Snapshot {
        fn root(&self) -> &Path {
            Path::new("/candidate-fixture")
        }
        fn prepare(
            &self,
            _: &str,
            budget: usize,
            selected: Option<&Path>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            Query(ReviewQuery {
                candidates: candidates(),
            })
            .project(budget, 54, selected, permit)
        }
        fn prepare_query(
            self: Arc<Self>,
            query: &str,
            _: EntrySearchOptions,
            permit: &WorkerPermit,
        ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
            permit.check()?;
            let matcher = crate::search_pattern::Orderless::new(query);
            Ok(Some(Arc::new(Query(ReviewQuery {
                candidates: candidates()
                    .into_iter()
                    .filter(|candidate| matcher.matches(&candidate.label))
                    .collect(),
            }))))
        }
    }
    impl EntryQuery for Query {
        fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
            self.0.containing_file(candidate)
        }
        fn project(
            &self,
            budget: usize,
            columns: usize,
            selected: Option<&Path>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            let mut projection = self.0.project(budget, columns, selected, permit)?;
            projection.rows.truncate(budget);
            Ok(projection)
        }
    }
    fn window() -> EntryWindow {
        let mut window = EntryWindow::from_snapshot(
            &SOURCE,
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(Arc::new(Snapshot)),
            EntryPolicy::default(),
            None,
        );
        window.size = (54, 1);
        window.schedule();
        window
    }
    fn settle(window: &mut EntryWindow, session: &mut SelectionSession) {
        window.dirty |= ENTRY_COLLECTION;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            window.poll();
            window.poll_selection(Some(session));
            if window.selection_ready() && !window.selection_pending() {
                break;
            }
            assert!(Instant::now() < deadline, "selection worker did not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn pending_toggle_replays_once_and_cancellation_removes_it() {
        let mut window = window();
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        window.selection_command(Command::PickerToggleSelection, Some(&mut session));
        assert!(window.selection_pending());
        settle(&mut window, &mut session);
        assert_eq!(session.members().len(), 1);
        window.query = "beta".to_owned();
        window.schedule();
        window.selection_command(Command::PickerToggleSelection, Some(&mut session));
        window.cancel_selection_input();
        settle(&mut window, &mut session);
        assert_eq!(session.members().len(), 1);
    }
    #[test]
    fn independent_provider_reviews_hidden_stale_members() {
        let mut window = window();
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        settle(&mut window, &mut session);
        assert_eq!(window.projection.rows.len(), 1);
        for candidate in candidates() {
            session.collect(candidate).unwrap();
        }
        settle(&mut window, &mut session);
        assert_eq!(session.members().len(), 3);
        assert!(window.collection_status.contains("2 not listed"));
        // A query failure clears rows without mutating the retained collection.
        window.clear_query_results();
        assert!(window.collection_status.contains("3 not listed"));
        window.query = "absent".to_owned();
        window.schedule();
        settle(&mut window, &mut session);
        assert!(window.collection_status.contains("3 not listed"));
        session.invalidate_validation();
        window.selection_command(Command::PickerReviewSelection, Some(&mut session));
        settle(&mut window, &mut session);
        assert_eq!(window.projection.rows.len(), 3);
        assert!(window
            .projection
            .rows
            .iter()
            .all(|row| row.gutter.marker == Some('!')));
        window.selection_command(Command::PickerToggleSelection, Some(&mut session));
        settle(&mut window, &mut session);
        assert_eq!(session.members().len(), 2);
        window.selection_command(Command::PickerReviewSelection, Some(&mut session));
        settle(&mut window, &mut session);
        assert_eq!(window.query, "absent");
        assert!(window.projection.rows.is_empty());
    }
    #[test]
    fn review_can_collect_a_locations_containing_file_without_replacing_it() {
        let files =
            crate::test_fixtures::FixtureDir::new(&[crate::test_fixtures::fixture!("Cargo.toml")]);
        let hint = crate::position::SourceHint {
            byte: 1,
            stamp: crate::resource::FileStamp::from_metadata(
                &std::fs::metadata(files.path().join("Cargo.toml")).unwrap(),
            ),
        };
        let candidate = Arc::new(Candidate {
            id: CandidateId {
                producer: "test/independent",
                key: Arc::from(b"location".as_slice()),
            },
            target: SelectionTarget::Location {
                path: PathBuf::from("/one/link/../file"),
                hint,
            },
            label: "location".to_owned(),
        });
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        session.collect(candidate.clone()).unwrap();
        let query =
            ReviewQuery::prepare(session.snapshot(), "", &WorkerPermit::for_test()).unwrap();
        let file = query.containing_file(&candidate).unwrap();
        assert_eq!(
            file.target,
            SelectionTarget::File(PathBuf::from("/one/link/../file"))
        );
        session.collect(file).unwrap();
        assert_eq!(session.members().len(), 2);
        assert_eq!(session.members()[0].target, candidate.target);
    }
    #[test]
    fn indicator_preparation_allocations_follow_visible_rows() {
        for count in [16, 256] {
            let candidates: Vec<_> = (0..count)
                .map(|index| {
                    Arc::new(Candidate {
                        id: CandidateId {
                            producer: "test/independent",
                            key: Arc::from(index.to_string().into_bytes()),
                        },
                        target: SelectionTarget::File(PathBuf::from(format!("/candidate/{index}"))),
                        label: index.to_string(),
                    })
                })
                .collect();
            let mut session = SelectionSession::new(WindowRef::PRIMARY);
            for candidate in &candidates {
                session.collect(candidate.clone()).unwrap();
            }
            let snapshot = session.snapshot();
            let projection = ReviewQuery { candidates }
                .project(count, 54, None, &WorkerPermit::for_test())
                .unwrap();
            let mut prepared = Prepared::new(0, projection);
            let original: Vec<_> = prepared
                .projection
                .rows
                .iter()
                .map(|row| (row.text.clone(), row.highlights.clone()))
                .collect();
            let (_, allocations) = count_allocations(|| prepared.decorate_selection(&snapshot));
            assert!(
                allocations <= count as u64 + 16,
                "{count} rows used {allocations} allocations"
            );
            assert_eq!(prepared.collection_status, collection_status(count, count));
            assert!(prepared.projection.rows.iter().zip(original).all(
                |(row, (text, highlights))| {
                    row.text == text
                        && row.highlights == highlights
                        && row.gutter.background.is_some()
                }
            ));
        }
    }
    #[test]
    fn warm_selection_poll_and_indicator_draw_allocate_nothing() {
        let mut window = window();
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        settle(&mut window, &mut session);
        for candidate in candidates() {
            session.collect(candidate).unwrap();
        }
        settle(&mut window, &mut session);
        window.previewing = false;
        for width in [54, 100] {
            let layout = FrameLayout::single(
                ScreenSize { width, height: 30 },
                super::super::super::window::PanelRequest::default(),
                1,
            );
            window.fit(layout);
            settle(&mut window, &mut session);
            let mut canvas = Canvas::new(width, 30);
            let mut frame = || {
                assert!(!window.poll_selection(Some(&mut session)));
                canvas.begin_frame(width, 30);
                window.draw(&mut canvas, layout).unwrap();
            };
            frame();
            let (_, allocations) = count_allocations(|| {
                for _ in 0..20 {
                    frame();
                }
            });
            assert_eq!(allocations, 0);
            let indicator = faces::PICKER_COLLECTED
                .get()
                .bg
                .expect("picker-collected has a background");
            let indicator_bg = canvas.palette_rgb(indicator);
            let selected_style = canvas.style_of(faces::OUTLINE_SELECTED_ACTIVE.get());
            let allocation = window.allocations(layout);
            let mut indicators = 0;
            for (row, entry) in window.projection.rows.iter().enumerate() {
                if entry.gutter.background.is_none()
                    || row < window.tree.top
                    || row >= window.tree.top + allocation.entries.height
                {
                    continue;
                }
                let y = allocation.entries.y + row - window.tree.top;
                let cell = &canvas.row(y)[allocation.entries.x];
                assert_eq!(cell.bg, indicator_bg);
                indicators += 1;
            }
            assert_eq!(indicators, 3);
            let marker_y = allocation.entries.y + window.tree.cursor - window.tree.top;
            let marker = &canvas.row(marker_y)[allocation.entries.x];
            let mut scratch = [0; 4];
            assert_eq!(canvas.glyph(marker, &mut scratch), Some("›"));
            assert_eq!(marker.fg, selected_style.fg);
            assert_eq!(marker.bg, indicator_bg);
            assert!(canvas
                .row_text(layout.rects.modeline.y)
                .contains("3 selected"));
        }
    }
}
