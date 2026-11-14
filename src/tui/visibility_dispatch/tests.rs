use super::*;

#[test]
fn staged_drawer_command_uses_its_name_with_a_key_or_palette_origin() {
    let path = Path::new("stage.org");
    let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Heading\nBody\n", path);
    let app = App::from_document(&document, path, 100, 30);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    // A rebound key is opaque input provenance. The named drawer action
    // must not be reconstructed from its default physical binding.
    let rebound = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
    for original in [Some(rebound), None] {
        let before = nav.app.show_drawers;
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        assert_eq!(
            run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::ToggleDrawers,
                screen,
                original,
            ),
            None,
        );
        let stage = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(stage);
        assert_eq!(
            run_waiting_command(&mut nav, &document, None, screen),
            (true, None)
        );
        assert_ne!(nav.app.show_drawers, before);
        assert_eq!(nav.take_stage_wait(), None);
    }
}

#[test]
fn large_named_drawer_and_child_fold_commands_stage_before_reflow() {
    let path = Path::new("large-stage.org");
    let source = format!("* Root\n** Child\n{}", "body line\n".repeat(8_000));
    let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    for command in [
        ViewCommand::ToggleDrawers,
        ViewCommand::FoldChildren,
        ViewCommand::UnfoldChildren,
    ] {
        let mut nav = Navigation::new(
            App::from_document(&document, path, screen.width, screen.height),
            None,
            false,
            path.to_owned(),
        );
        if command == ViewCommand::UnfoldChildren {
            nav.app.folded.insert(nav.app.outline[1].offset);
            nav.app.reflow(screen.width, screen.height);
        }
        let before_drawers = nav.app.show_drawers;
        let before_folds = nav.app.folded.clone();
        let before_reflows = nav.app.reflows;
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, command, screen, None),
            None
        );
        assert!(nav.stage_rx.is_some(), "{command:?} must stage");
        assert_eq!(nav.app.reflows, before_reflows);
        assert!(nav.app.pending_view.is_some());
        // Staging publishes canonical intent and a bounded preview. It
        // leaves whole-document rendering to the worker, as the key path did.
        let stage = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(stage);
        if command == ViewCommand::ToggleDrawers {
            assert_ne!(nav.app.show_drawers, before_drawers);
        } else {
            assert_ne!(nav.app.folded, before_folds);
        }
    }
}

#[test]
fn named_entry_folds_do_not_replay_rebound_arrows() {
    for width in [100, 54] {
        for (name, source) in [
            (
                "named.org",
                "* Heading\nBody with an exact point.\n* Later\nTail\n",
            ),
            (
                "named.md",
                "# Heading\nBody with an exact point.\n# Later\nTail\n",
            ),
        ] {
            let path = Path::new(name);
            let document = OutlineDocument::from_source(mode_for(path), source, path);
            let mut app = App::from_document(&document, path, width, 24);
            motion::CursorWindow::put_character_point(&mut app, document.find("exact").unwrap());
            let before = app.current_mark().unwrap();
            let offset = app.outline[0].offset;
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let screen = ScreenSize { width, height: 24 };
            for command in [ViewCommand::FoldEntry, ViewCommand::UnfoldEntry] {
                assert!(
                    crate::tui::keymap::registry::builtin_commands().any(|named| named == command)
                );
            }
            assert!(
                run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::FoldEntry,
                    screen,
                    None
                )
                .is_none()
            );
            assert!(nav.app.folded.contains(&offset));
            assert!(nav.fold_return.is_some());

            // A resize queues the resolved unfold; replay performs the
            // action itself and returns no newly interpreted arrow.
            nav.app.record_resize(width, 24);
            nav.stage_rx = Some(spawn_view_update(&nav.app));
            assert!(
                run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    ViewCommand::PopMark,
                    screen,
                    None
                )
                .is_none()
            );
            assert_eq!(nav.stage_wait, Some(ViewCommand::UnfoldEntry));
            let stage = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(stage);
            assert_eq!(
                run_waiting_command(&mut nav, &document, None, screen),
                (true, None)
            );
            assert!(!nav.app.folded.contains(&offset));
            assert_eq!(nav.app.current_mark().unwrap().exact, before.exact);
            assert!(nav.app.buffer.marks().is_empty());
            assert!(nav.fold_return.is_none());
        }
    }
}

#[test]
fn staged_mark_pop_stays_a_mark_after_a_later_fold() {
    let path = Path::new("staged-mark.org");
    let document = OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "* First\nBody\n* Second\nMore body\n",
        path,
    );
    let mut app = App::from_document(&document, path, 80, 24);
    let first = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    assert_eq!(
        run_visibility_command(
            &mut nav,
            &document,
            None,
            ViewCommand::PopMark,
            screen,
            None
        ),
        None
    );
    assert_eq!(nav.stage_wait, Some(ViewCommand::PopMark));
    let stage = nav.stage_rx.take().unwrap().recv().unwrap();
    nav.app.adopt_stage(stage);
    assert_eq!(
        run_visibility_command(
            &mut nav,
            &document,
            None,
            ViewCommand::FoldEntry,
            screen,
            None
        ),
        None
    );
    let folded = nav.app.folded.clone();
    assert!(nav.fold_return.is_some());
    assert_eq!(
        run_waiting_command(&mut nav, &document, None, screen),
        (true, Some((ViewCommand::PopMark, None)))
    );
    let mut pending_visit = None;
    crate::tui::run_pop_mark(&mut nav, &mut pending_visit, screen);
    assert_eq!(nav.app.current_mark(), Some(first));
    assert_eq!(nav.app.folded, folded, "late fold was not reinterpreted");
}
