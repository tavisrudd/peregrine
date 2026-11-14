use super::*;

#[test]
fn compact_search_capture_shares_history_and_skips_large_result_vectors() {
    let text = format!("* Heading\n- {}\n", "needle ".repeat(100_000));
    let mut app = App::new(&text, Path::new("capture.org"), 100, 30);
    app.select_line_for_stage(2);
    app.start_search(1);
    app.search_mut().unwrap().query = "needle".into();
    app.refresh_search();
    app.wait_for_search_work();
    assert_eq!(app.search().unwrap().occurrences.occurrences.len(), 100_000);
    assert!(!app.search().unwrap().session.candidate_rows().is_empty());
    assert_eq!(app.search().unwrap().occurrences.paint_spans.len(), 100_000);
    let small = crate::alloc_count::count_allocations(|| Capture::new(&app).unwrap()).1;
    let row = app.search().unwrap().matches[0];
    let search = app.search_mut().unwrap();
    search.matches = vec![row; 100_000];
    search.origin_folded = Some((0..100_000).collect());
    let (capture, large) = crate::alloc_count::count_allocations(|| Capture::new(&app).unwrap());
    assert_eq!(small, large);
    assert_eq!(large, 1); // The owned query; vector and fold history are shared or omitted.
    assert!(capture.native.matches.is_empty());
    assert_eq!(capture.native.matches.capacity(), 0);
    assert!(
        capture
            .native
            .origin_folded
            .as_ref()
            .unwrap()
            .same_snapshot(app.search().unwrap().origin_folded.as_ref().unwrap())
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(capture.still_current(&app));
        }
    });
    assert_eq!(allocations, 0);
    app.search_mut()
        .unwrap()
        .origin_folded
        .as_mut()
        .unwrap()
        .set(100_001, Some(crate::folds::Fold::Body));
    assert!(!capture.still_current(&app));
}
