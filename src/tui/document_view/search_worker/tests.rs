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

#[test]
fn search_projection_uses_the_captured_theme_after_a_switch() {
    faces::activate(&[]);
    let text = "* Hidden\nneedle *bold* [[file:target.org][link]]\n";
    let mut app = App::new(text, Path::new("search-theme.org"), 54, 24);
    app.folded.insert(0);
    app.reflow(54, 24);
    app.start_search(1);
    app.search_mut().unwrap().session.query = "needle".into();
    let source = app.search_source().unwrap();
    let permit = WorkerPermit::for_test();
    let query = Query {
        query: "needle".into(),
        input_cursor: 6,
        direction: 1,
        origin: None,
        anchor: (0, 0),
        purpose: crate::tui::search_ui::RebuildPurpose::QueryEdit,
    };
    let mut expected = source.prepare(&permit).unwrap();
    source
        .prepare_query(&mut expected, &query, &permit)
        .unwrap();
    let expected = expected.app.as_ref().unwrap().view.clone();
    assert!(!expected.text.contains("*bold*"));
    assert!(!expected.links().is_empty());

    faces::show_emphasis_markers();
    let mut actual = source.prepare(&permit).unwrap();
    source.prepare_query(&mut actual, &query, &permit).unwrap();
    let retained = actual.app.as_ref().unwrap().view.clone();
    source.prepare_query(&mut actual, &query, &permit).unwrap();
    assert!(Arc::ptr_eq(&retained, &actual.app.as_ref().unwrap().view));
    faces::activate(&[]);
    assert!(source.current(&app));
    assert_eq!(retained.text, expected.text);
    assert_eq!(retained.links(), expected.links());
}
