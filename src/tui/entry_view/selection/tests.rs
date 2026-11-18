use super::*;
use crate::alloc_count::count_allocations;
use crate::tui::selection::Captured;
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
                target: SelectionTarget::File(PathBuf::from(format!("/candidate-fixture/{name}"))),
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
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        Query(ReviewQuery {
            candidates: candidates(),
            indices: Vec::new(),
            visits: 0,
        })
        .project(
            budget,
            54,
            selected,
            Some(&crate::test_fixtures::CATALOG),
            permit,
        )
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
            indices: Vec::new(),
            visits: 0,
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
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let mut projection = self.0.project(
            budget,
            columns,
            selected,
            Some(&crate::test_fixtures::CATALOG),
            permit,
        )?;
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
    window.set_registry(Arc::new(
        super::super::super::keymap::registry::Registry::default(),
    ));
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
    let mut session = SelectionSession::new();
    window.selection_command(Command::SelectionDwim, Some(&mut session));
    assert!(window.selection_pending());
    settle(&mut window, &mut session);
    assert_eq!(session.members().len(), 1);
    window.query = "beta".to_owned();
    window.schedule();
    window.selection_command(Command::SelectionDwim, Some(&mut session));
    window.cancel_selection_input();
    settle(&mut window, &mut session);
    assert_eq!(session.members().len(), 1);
}
/// A window that first shows the selections after it refreshed (the zoxide
/// menu refreshes as it opens) leaves them resolved; a refresh after it has
/// shown them marks them for validation again.
#[test]
fn a_refresh_before_the_first_sync_leaves_selections_resolved() {
    let mut window = window();
    let mut session = SelectionSession::new();
    let candidate = candidates()[0].clone();
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
    let refresh = |window: &mut EntryWindow| {
        window.buffer.current.lock().unwrap().refresh_generation += 1;
    };
    refresh(&mut window);
    assert!(window.poll_selection(Some(&mut session)));
    assert!(!session.unresolved(&candidate.id));
    refresh(&mut window);
    window.dirty |= ENTRY_COLLECTION;
    window.poll_selection(Some(&mut session));
    assert!(session.unresolved(&candidate.id));
}
/// Two listings share the session's selections: a selection made through
/// one listing (or anywhere else) reaches the other on its next poll, with
/// no dirty bit raised in it.
#[test]
fn a_peer_listing_shows_selections_made_elsewhere() {
    let mut first = window();
    let mut second = window();
    let mut session = SelectionSession::new();
    settle(&mut first, &mut session);
    settle(&mut second, &mut session);
    assert!(second.collection_status.is_empty());
    first.selection_command(Command::SelectionDwim, Some(&mut session));
    settle(&mut first, &mut session);
    assert_eq!(session.members().len(), 1);
    assert_eq!(second.dirty & ENTRY_COLLECTION, 0);
    assert!(second.poll_selection(Some(&mut session)));
    assert_eq!(
        second.collection.as_ref().map(|shown| shown.members.len()),
        Some(1)
    );
    // A selection made outside any listing reaches both.
    session
        .collect(candidates()[2].clone(), Captured::bare())
        .unwrap();
    assert!(first.poll_selection(Some(&mut session)));
    assert!(second.poll_selection(Some(&mut session)));
    // Nothing changed since: the warm poll does nothing.
    assert!(!second.poll_selection(Some(&mut session)));
    assert_eq!(
        second.collection.as_ref().map(|shown| shown.members.len()),
        Some(2)
    );
}
#[test]
fn independent_provider_reviews_hidden_stale_members() {
    let mut window = window();
    let mut session = SelectionSession::new();
    settle(&mut window, &mut session);
    assert_eq!(window.projection.rows.len(), 1);
    for candidate in candidates() {
        session.collect(candidate, Captured::bare()).unwrap();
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
    assert!(
        (0..window.projection.rows.len()).all(|row| window.row_gutter(row).marker == Some('!'))
    );
    window.selection_command(Command::SelectionDwim, Some(&mut session));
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
    let mut session = SelectionSession::new();
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
    let query =
        ReviewQuery::prepare_from(session.snapshot(), "", &[], &WorkerPermit::for_test()).unwrap();
    let file = query.containing_file(&candidate).unwrap();
    assert_eq!(
        file.target,
        SelectionTarget::File(PathBuf::from("/one/link/../file"))
    );
    session.collect(file, Captured::bare()).unwrap();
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
        let mut session = SelectionSession::new();
        for candidate in &candidates {
            session
                .collect(candidate.clone(), Captured::bare())
                .unwrap();
        }
        let snapshot = session.snapshot();
        let projection = ReviewQuery {
            candidates,
            indices: Vec::new(),
            visits: 0,
        }
        .project(
            count,
            54,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let mut window = window();
        window.projection = projection;
        window.collection = Some(snapshot);
        let original: Vec<_> = window
            .projection
            .rows
            .iter()
            .map(|row| (row.text.clone(), row.highlights.clone()))
            .collect();
        let (_, allocations) = count_allocations(|| window.refresh_selection_status());
        assert!(
            allocations <= 2 * count as u64 + 16,
            "{count} review rows used {allocations} allocations"
        );
        assert_eq!(window.collection_status, collection_status(count, count));
        assert!(window.projection.rows.iter().zip(original).enumerate().all(
            |(index, (row, (text, highlights)))| {
                row.text == text
                    && row.highlights == highlights
                    && window.row_gutter(index).background.is_some()
            }
        ));
    }
}
#[test]
fn warm_selection_poll_and_indicator_draw_allocate_nothing() {
    let mut window = window();
    let mut session = SelectionSession::new();
    settle(&mut window, &mut session);
    for candidate in candidates() {
        session.collect(candidate, Captured::bare()).unwrap();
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
        for row in 0..window.projection.rows.len() {
            if window.row_gutter(row).background.is_none()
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
        assert!(
            canvas
                .row_text(layout.rects.modeline.y)
                .contains("3 selected")
        );
    }
}

#[test]
fn review_narrows_completed_survivors_and_falls_back_for_widening() {
    let mut session = SelectionSession::new();
    for index in 0..500 {
        let label = format!("entry-{index:04}");
        session
            .collect(
                Arc::new(Candidate {
                    id: CandidateId {
                        producer: "test/independent",
                        key: Arc::from(label.as_bytes()),
                    },
                    target: SelectionTarget::File(PathBuf::from(format!(
                        "/candidate-fixture/{label}"
                    ))),
                    label,
                }),
                Captured::bare(),
            )
            .unwrap();
    }
    let permit = WorkerPermit::for_test();
    let base = ReviewQuery::prepare_from(session.snapshot(), "=entry-00", &[], &permit).unwrap();
    assert_eq!(base.candidate_visits(), Some(500));
    for query in ["=entry-001", "entry-00 | entry-04", "!entry-001"] {
        let narrowed = ReviewQuery::prepare_from(
            session.snapshot(),
            query,
            &[Some(("=entry-00", &base))],
            &permit,
        )
        .unwrap();
        let fresh = ReviewQuery::prepare_from(session.snapshot(), query, &[], &permit).unwrap();
        assert_eq!(narrowed.indices, fresh.indices);
        assert_eq!(
            narrowed
                .candidates
                .iter()
                .map(|v| &v.id)
                .collect::<Vec<_>>(),
            fresh.candidates.iter().map(|v| &v.id).collect::<Vec<_>>()
        );
        if query == "=entry-001" {
            assert_eq!(narrowed.candidate_visits(), Some(base.indices.len()));
        } else {
            assert_eq!(narrowed.candidate_visits(), Some(500));
        }
    }
}

#[test]
fn review_history_invalidates_on_same_size_collection_replacement() {
    let mut window = window();
    let mut session = SelectionSession::new();
    for candidate in candidates() {
        session.collect(candidate, Captured::bare()).unwrap();
    }
    settle(&mut window, &mut session);
    window.selection_command(Command::PickerReviewSelection, Some(&mut session));
    settle(&mut window, &mut session);
    window.query = "a".to_owned();
    window.schedule();
    settle(&mut window, &mut session);
    assert_eq!(window.query_history.borrow().entries.len(), 1);
    let previous = window.query_key.as_ref().unwrap().review;
    session.clear();
    for name in ["delta", "eta", "zeta"] {
        session
            .collect(
                Arc::new(Candidate {
                    id: CandidateId {
                        producer: "test/independent",
                        key: Arc::from(name.as_bytes()),
                    },
                    target: SelectionTarget::File(PathBuf::from(format!(
                        "/candidate-fixture/{name}"
                    ))),
                    label: name.to_owned(),
                }),
                Captured::bare(),
            )
            .unwrap();
    }
    settle(&mut window, &mut session);
    assert_ne!(window.query_key.as_ref().unwrap().review, previous);
    let labels = window
        .projection
        .rows
        .iter()
        .map(|row| row.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["delta", "eta", "zeta"]);
}
