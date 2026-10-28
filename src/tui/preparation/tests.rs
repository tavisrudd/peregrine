use super::*;

#[test]
fn refused_preview_retains_old_point_until_staged_landing() {
    for width in [100, 54] {
        let source = format!(
            "* Big\n{}* After\nTail\n",
            "Body line with enough padding to stage.\n".repeat(2200)
        );
        let path = Path::new("no-preview.org");
        let mut app = App::new(&source, path, width, 30);
        let row = app.view.row_for_line(300).unwrap();
        app.set_point_row(row);
        app.top = row - 5;
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let old = (nav.app.cursor, nav.app.top, nav.app.source_point().cloned());
        let mut folded = nav.app.folded.clone();
        folded.insert(0);
        stage_view_change(&mut nav, (false, folded, Some(1)));
        assert!(nav.app.viewport_preview.is_none());
        assert_eq!(
            (nav.app.cursor, nav.app.top, nav.app.source_point().cloned()),
            old
        );
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
        assert_eq!(nav.app.view.source_lines[nav.app.cursor], Some(1));
        assert!(nav.app.view.row_for_line(300).is_none());
    }
}

#[test]
fn document_fit_checks_body_width_even_at_the_same_terminal_size() {
    let path = Path::new("fit-body.org");
    let mut app = App::new("* Heading\nbody\n", path, 124, 40);
    let screen = ScreenSize {
        width: 124,
        height: 40,
    };
    assert!(document_fitted(&app, screen));
    // Summoning the tree changes the body allocation at this same size.
    window::CompanionView::ensure_companion(&mut app);
    window::CompanionView::companion_mut(&mut app)
        .unwrap()
        .shown = true;
    assert!(!document_fitted(&app, screen));
    let mut stage = None;
    assert!(fit_document(&mut app, &mut stage, screen));
    assert!(stage.is_some());
}

#[test]
fn an_overlay_or_a_stage_in_flight_starts_no_tree_width_render() {
    let path = Path::new("overlay-tree.org");
    let app = App::new("* Heading\nbody\n", path, 160, 40);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    // A picker over the window, and the previews it shows, start nothing.
    prepare_tree_width(&mut nav, true);
    assert!(matches!(
        nav.app.tree_width,
        document_view::TreeWidthRender::Waiting
    ));
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    prepare_tree_width(&mut nav, false);
    assert!(matches!(
        nav.app.tree_width,
        document_view::TreeWidthRender::Waiting
    ));
    nav.stage_rx = None;
    prepare_tree_width(&mut nav, false);
    assert!(matches!(
        nav.app.tree_width,
        document_view::TreeWidthRender::Settled { _job: Some(_) }
    ));
}
