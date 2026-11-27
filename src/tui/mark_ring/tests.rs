use super::*;
use crate::position::Affinity;
use crate::tui::buffer::CommandEffects;

#[test]
fn recent_files_allocate_only_when_the_borrowed_location_path_changes() {
    for width in [100, 54] {
        let first = App::new(
            "* First
body
",
            Path::new("first.org"),
            width,
            30,
        );
        let second = App::new(
            "* Second
body
",
            Path::new("second.org"),
            width,
            30,
        );
        let mut recent = Vec::with_capacity(2);
        for app in [&first, &second, &first] {
            let path = app.buffer.path();
            let expected = file_location(app, None, path, None).path;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                remember_file(&mut recent, app, None, path);
            });
            assert_eq!(allocations, 1, "only the newly active path is cloned");
            assert_eq!(recent.last(), Some(&expected));
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    remember_file(&mut recent, app, None, path);
                }
            });
            assert_eq!(allocations, 0, "unchanged recent file at {width} columns");
        }
        assert_eq!(
            recent,
            [PathBuf::from("second.org"), PathBuf::from("first.org")]
        );
    }
}

#[test]
fn recent_files_use_the_source_view_path_instead_of_the_standin() {
    let link = crate::tui::FileLink {
        path: PathBuf::from("source.txt"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let source = SourceView::from_resource(
        &link,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        100,
        30,
        None,
        crate::resource::ResourceData::new(b"source text\n".to_vec(), None),
    )
    .unwrap();
    let app = App::new("standin\n", Path::new("standin.org"), 100, 30);
    let mut recent = Vec::with_capacity(1);
    remember_file(&mut recent, &app, Some(&source), Path::new("standin.org"));
    assert_eq!(recent.last().unwrap(), &link.path);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        remember_file(&mut recent, &app, Some(&source), Path::new("standin.org"));
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        recent.last().unwrap(),
        &file_location(&app, Some(&source), Path::new("standin.org"), None).path
    );
}

#[test]
fn recent_files_follow_the_member_origin_without_allocating_a_mark() {
    let text = "* Host\nmember body\n";
    let start = text.find("member").unwrap();
    let document = crate::test_fixtures::included_document(
        text,
        Path::new("member.org"),
        b"member body\n",
        start..text.len(),
        0,
    );
    let mut app = App::from_document(&document, Path::new("host.org"), 100, 30);
    app.select_line_for_stage(2);
    let mut recent = Vec::with_capacity(2);
    remember_file(&mut recent, &app, None, Path::new("host.org"));
    assert_eq!(recent.last().unwrap(), Path::new("member.org"));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        remember_file(&mut recent, &app, None, Path::new("host.org"));
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        recent.last().unwrap(),
        &file_location(&app, None, Path::new("host.org"), None).path
    );
    app.set_point_row(0);
    remember_file(&mut recent, &app, None, Path::new("host.org"));
    assert_eq!(recent.last().unwrap(), Path::new("host.org"));
}

#[test]
fn distinct_marks_on_one_displayed_row_survive_the_global_ring() {
    let (mut app, first, second) = test_support::same_row_marks("row.org");
    let ring = GlobalMarkRing::default();
    ring.bind_view(&app, Path::new("row.org"), None, ReturnTarget::Resource);
    app.push_mark(first.clone());
    app.push_mark(second.clone());
    assert_eq!(
        app.buffer.marks().snapshot(),
        vec![first.clone(), second.clone()]
    );
    assert_eq!(
        ring.snapshot().len(),
        1,
        "consecutive pushes in one buffer share a global entry"
    );
    assert_eq!(ring.snapshot()[0].mark, first);
    ring.push(FileMark::source(
        Path::new("other.org"),
        None,
        second.clone(),
    ));
    app.push_mark(second.clone());
    assert_eq!(ring.snapshot().len(), 3);
    assert_eq!(ring.snapshot().last().unwrap().mark, second);
}

#[test]
fn saved_locations_compare_exactly_within_a_snapshot_and_by_line_across() {
    let (_, first, second) = test_support::same_row_marks("compare.org");
    assert!(first.same_location(&first.clone()));
    assert!(!first.same_location(&second));
    // Another snapshot of the same text proves nothing: line and column decide.
    let (_, other_first, other_second) = test_support::same_row_marks("compare.org");
    assert!(first.same_location(&other_first));
    assert!(!first.same_location(&other_second));
    // Without any position the displayed row is the only wrapped-row hint.
    let bare = |row: usize, column: usize| Mark {
        exact: None,
        heading_offset: None,
        line_in_heading: 0,
        source_line: 2,
        source_column: column,
        visual_row: row,
        screen_offset: 0,
    };
    assert!(bare(0, 1).same_location(&bare(0, 1)));
    assert!(!bare(0, 1).same_location(&bare(1, 1)));
    assert!(!bare(0, 1).same_location(&bare(0, 4)));
    // Without proof a positioned mark compares by line and column alone.
    assert!(first.same_location(&bare(5, 1)));
    assert!(!second.same_location(&bare(0, 1)));
}

#[test]
fn global_mark_ring_retains_order_and_file_identity() {
    let mut first = App::new("* First\nbody\n", Path::new("a.org"), 80, 24);
    let mut second = App::new("* Second\nbody\n", Path::new("b.org"), 80, 24);
    let ring = GlobalMarkRing::default();
    ring.bind_view(&first, Path::new("a.org"), None, ReturnTarget::Resource);
    ring.bind_view(&second, Path::new("b.org"), None, ReturnTarget::Resource);
    let first_point = first.current_mark().unwrap();
    first.push_mark(first_point.clone());
    second.push_mark(second.current_mark().unwrap());
    first.push_mark(first_point.clone());
    assert_eq!(
        ring.snapshot()
            .iter()
            .map(|mark| mark.path.as_path())
            .collect::<Vec<_>>(),
        vec![Path::new("a.org"), Path::new("b.org"), Path::new("a.org")]
    );
    assert_eq!(
        first.buffer.marks().snapshot(),
        vec![first_point.clone(), first_point.clone()]
    );
    assert!(first.pop_mark());
    assert_eq!(first.current_mark(), Some(first_point));
    assert_eq!(
        ring.snapshot().len(),
        3,
        "local rotation leaves global history alone"
    );
}

/// A line mark (no exact position) on the buffer's own file after an
/// `#+INCLUDE:`-style query include keeps the buffer line today; the file
/// handoff must name the file's own line.
#[cfg(unix)]
#[test]
fn line_mark_after_an_include_hands_the_file_line() {
    let host = "* Start\nreturn body\n* Results\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format include\n#+END:\n* Peer\npeer omega body\n";
    let member =
        "* COMMENT meta\n:PROPERTIES:\n:GROUPS: C14\n:END:\n* Member\nmember λ alpha text\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("host.org", host.as_bytes()),
        ("member.org", member.as_bytes()),
    ]);
    let root = std::fs::canonicalize(fixture.path()).unwrap();
    let path = root.join("host.org");
    let resource = crate::resource::ResourceData::from_file(host.as_bytes().to_vec(), None, &path);
    let document = crate::document::OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        &path,
    )
    .unwrap();
    let mut app = App::from_document(&document, &path, 100, 30);
    let byte = app.buffer.prepared_document().find("omega").unwrap();
    let position = app
        .buffer
        .prepared_document()
        .position(byte, Affinity::Before)
        .unwrap();
    app.cursor = app
        .view
        .row_for_position(
            &app.buffer.prepared_document().clone(),
            app.source_byte_base(),
            &position,
        )
        .unwrap();
    app.point = None;
    let buffer_line = app.current_mark().unwrap().source_line;
    assert_ne!(buffer_line, 7, "the fixture needs a shifted buffer line");
    let saved = file_location(&app, None, &path, None);
    assert_eq!(saved.path, path);
    assert_eq!(
        saved.source_mark().source_line,
        7,
        "the handoff names the file line"
    );
}

#[test]
fn region_current_and_older_marks_survive_inactive_reload() {
    let mut app = App::new(
        "* Sprint notes\nPrepare the parser review.\n* Release\nShip the viewer.\n",
        Path::new("sprint.org"),
        100,
        30,
    );
    let a = app.mark_for_line(1, 0, 0).unwrap();
    let b = app.mark_for_line(2, 0, 0).unwrap();
    let c = app.mark_for_line(4, 0, 0).unwrap();
    let ring = &app.buffer.marks().clone();
    for mark in [&a, &b, &c] {
        ring.insert(mark.clone());
    }
    ring.activate(true);
    ring.insert(a.clone());
    assert_eq!(ring.snapshot(), vec![a.clone(), b.clone(), c.clone()]);
    assert!(ring.active());
    let capture = ring.capture();
    assert_eq!(capture.mark, Some(c.clone()));
    assert_eq!(capture.older, vec![a.clone(), b.clone()]);
    assert!(ring.active());
    let restored: MarkRing<Mark> = capture.into();
    assert!(!restored.active());
    restored.rotate();
    assert_eq!(restored.snapshot(), vec![c.clone(), a.clone(), b.clone()]);
    restored.rotate();
    restored.rotate();
    assert_eq!(restored.snapshot(), vec![a.clone(), b.clone(), c.clone()]);
    let snapshot = restored.snapshot();
    assert!(app.land_at_mark(&c, crate::tui::buffer::MarkLanding::Jump));
    assert_eq!(
        restored.snapshot(),
        snapshot,
        "landing must not add a history entry"
    );
    ring.activate(false);
    let mut revisited = c.clone();
    revisited.screen_offset = 5;
    ring.insert(revisited.clone());
    assert_eq!(
        ring.snapshot(),
        vec![a.clone(), b.clone(), c, revisited.clone()]
    );
    assert_eq!(ring.last(), Some(revisited));
}

#[test]
fn region_active_flag_reads_and_history_comparison_allocate_nothing() {
    let app = App::new(
        "* Code review\nReview the parser before release.\n",
        Path::new("review.org"),
        54,
        30,
    );
    let ring = app.buffer.marks();
    ring.insert(app.current_mark().unwrap());
    let expected = ring.capture();
    for active in [true, false] {
        ring.activate(active);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(ring.active(), active);
                assert!(ring.matches(&expected));
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn warm_bound_mark_pushes_reuse_storage_within_one_buffer() {
    let mut app = App::new(
        "* Review notes\nCheck the parser before release.\n",
        Path::new("review.org"),
        100,
        30,
    );
    let global = GlobalMarkRing::default();
    global.bind_view(&app, Path::new("review.org"), None, ReturnTarget::Resource);
    let origin = app.current_mark().unwrap();
    for _ in 0..32 {
        app.push_mark(origin.clone());
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            app.push_mark(origin.clone());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(global.snapshot().len(), 1);
    assert_eq!(app.buffer.marks().len(), 17);
}
