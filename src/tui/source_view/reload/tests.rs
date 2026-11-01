use super::*;
use crate::tui::async_open::WorkerJob;

#[test]
fn restored_source_isearch_line_faces_follow_mapped_interior_origin() {
    let permit = WorkerPermit::for_test();
    let link = FileLink {
        path: "origin-reload.txt".into(),
        revision: None,
        line: Some(4),
        search: None,
        column: None,
    };
    let old = format!("// Heading\n// needle BEFORE\n// gap\n// needle ORIGIN {} needle\n// gap\n// needle AFTER\n", "padding ".repeat(7));
    let inserted = format!("// intro\n// more\n{old}");
    for width in [100, 54] {
        let resource = crate::resource::ResourceData::new(old.as_bytes().to_vec(), None);
        let mut previous = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            width,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        let mut mark = previous.current_mark();
        mark.exact = crate::position::LiteralPosition::new(
            &resource,
            old.find("ORIGIN").unwrap(),
            crate::document::Affinity::After,
        );
        mark.column = 11;
        previous.restore_mark(mark);
        previous.start_search(false);
        previous.search_mut().unwrap().query = "needle".into();
        previous.refresh_search();
        previous.wait_for_search_work();
        previous.step_search(1, true);
        previous.wait_for_search_work();
        for (text, origin, expected) in [
            (
                &inserted,
                6,
                vec![(4, true), (6, false), (6, false), (8, false)],
            ),
            (&old, 4, vec![(2, true), (4, false), (4, false), (6, false)]),
        ] {
            let state = State::capture(&mut previous);
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let mut restored = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            state.restore(&mut restored, &permit).unwrap();
            assert_eq!(restored.search().unwrap().origin.line, origin);
            assert!(restored.search().unwrap().origin.column > 1);
            let mut canvas = Canvas::new(width, 30);
            restored.draw(&mut canvas).unwrap();
            let rect = restored.frame_layout().panel.candidates;
            assert_eq!(
                crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                expected
            );
            previous = restored;
        }
    }
}

#[test]
fn c307_literal_reload_rebases_only_unique_raw_snapshot_positions() {
    let link = FileLink {
        path: PathBuf::from("exact.rs"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let old = "λ first\nunique 界 target\n";
    let new = "added\nλ first\nunique 界 target\n";
    let resource = crate::resource::ResourceData::new(old.as_bytes().to_vec(), None);
    let mut previous = SourceView::from_resource(
        &link,
        &crate::mode::RUST_MODE,
        54,
        30,
        None,
        resource.clone(),
    )
    .unwrap();
    let byte = old.find("target").unwrap();
    let saved = SourceMark {
        exact: crate::position::LiteralPosition::new(
            &resource,
            byte,
            crate::document::Affinity::After,
        ),
        line: 2,
        column: 10,
        screen_offset: 1,
    };
    previous.restore_mark(saved.clone());
    let state = State::capture(&mut previous);
    let target = crate::resource::ResourceData::new(new.as_bytes().to_vec(), None);
    let view =
        SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 30, None, target.clone())
            .unwrap();
    let permit = WorkerPermit::for_test();
    let map = Map::new(&state, &view, old, new, &permit).unwrap();
    let mapped = map.mark(saved.clone(), &permit).unwrap();
    let position = mapped.exact.unwrap();
    assert!(position.belongs_to(&target));
    assert_eq!(
        (position.byte(), position.affinity()),
        (
            new.find("target").unwrap(),
            crate::document::Affinity::After
        )
    );
    let ambiguous = "unique 界 target\nunique 界 target\n";
    let target = crate::resource::ResourceData::new(ambiguous.as_bytes().to_vec(), None);
    let view =
        SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 30, None, target).unwrap();
    let map = Map::new(&state, &view, old, ambiguous, &permit).unwrap();
    assert!(map.mark(saved, &permit).unwrap().exact.is_none());
    assert!(
        crate::position::LiteralPosition::new(&resource, 1, crate::document::Affinity::Before)
            .is_none()
    );
}

#[test]
fn compact_source_and_symbol_captures_skip_result_vectors_and_share_undo() {
    let origin = SourceMark {
        exact: None,
        line: 4,
        column: 2,
        screen_offset: 1,
    };
    let before = (0..100_000).collect::<HashSet<_>>();
    let mut undo = super::super::super::fold_state::FoldUndo::default();
    undo.record(&before, &HashSet::new(), 0);
    let layout = FoldLayout {
        top: origin.clone(),
        zoom: Some(3),
        undo,
    };
    let search = SourceSearch {
        session: crate::tui::search_ui::SearchSession::new("needle".into(), 2, -1, None),
        matches: vec![4; 100_000],
        origin: origin.clone(),
        layout: layout.clone(),
        anchor_line: 4,
    };
    let (captured, allocations) =
        crate::alloc_count::count_allocations(|| SearchCapture::new(&search, None, None));
    assert_eq!(allocations, 1);
    assert!(captured.native.matches.is_empty());
    assert!(captured
        .native
        .layout
        .undo
        .same_snapshot(&search.layout.undo));
    let picker = SymbolPicker {
        query: "symbol".into(),
        input_cursor: 3,
        matches: vec![3; 100_000],
        selected: 8,
        origin: origin.clone(),
        layout,
    };
    let (picked, allocations) =
        crate::alloc_count::count_allocations(|| PickerCapture::new(&picker));
    assert_eq!(allocations, 1);
    assert!(picked.native.matches.is_empty());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(captured.still_current(&search, None, None));
            assert!(picked.still_current(&picker));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn compact_source_search_capture_omits_populated_occurrence_arenas() {
    let text = format!("fn repeated() {{\n // {}\n}}\n", "needle ".repeat(100_000));
    let link = FileLink {
        path: PathBuf::from("source-capture.rs"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let mut view =
        SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 24, None, resource).unwrap();
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    let search = view.search().unwrap();
    assert_eq!(search.occurrences.occurrences.len(), 100_000);
    assert_eq!(search.occurrences.paint_spans.len(), 100_000);
    assert!(!search.session.candidate_rows().is_empty());
    let (capture, allocations) =
        crate::alloc_count::count_allocations(|| SearchCapture::new(search, None, None));
    assert_eq!(allocations, 1); // The owned query only.
    assert!(capture.native.matches.is_empty());
    assert_eq!(capture.match_count, 100_000);
}

#[test]
fn content_search_transfer_preserves_source_text_symbol_and_tree_returns() {
    let job = WorkerJob::spawn("Source search transfer regression", |permit| {
        let text = (0..20)
            .map(|index| format!("fn symbol_{index}() {{\n // focused {index}\n}}\n"))
            .collect::<String>();
        let path = PathBuf::from("source-transfer.rs");
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let build = |text: &str| {
            SourceView::from_resource(
                &link,
                &crate::mode::RUST_MODE,
                54,
                12,
                None,
                crate::resource::ResourceData::new(text.as_bytes().to_vec(), None),
            )
            .unwrap()
        };
        for kind in 0..3 {
            let mut old = build(&text);
            ready_outline(&mut old, permit)?;
            old.restore_external_mark(SourceMark {
                exact: None,
                line: 20,
                column: 5,
                screen_offset: 4,
            });
            let returning = old.mark();
            let returning_exact = old.source_point();
            let returning_top = old.top_mark().unwrap();
            if kind == 0 {
                old.start_search(true);
                let search = old.search_mut().unwrap();
                search.query = "focused 12".into();
                search.input_cursor = 7;
                old.refresh_search();
                old.wait_for_search_work();
            } else if kind == 1 {
                old.handle(Event::Key(KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::ALT,
                )));
                old.wait_for_search_work();
                let picker = old.picker.as_mut().unwrap();
                picker.query = "symbol_12".into();
                picker.input_cursor = 6;
                old.refresh_picker();
            } else {
                old.set_tree_only(true);
                old.tree.cursor = 8;
                old.tree.top = 3;
                old.start_tree_search(true);
                let search = old.tree_search_mut().unwrap();
                search.query = "symbol_12".into();
                search.input_cursor = 6;
                old.refresh_tree_search();
            }
            let state = State::capture(&mut old);
            let changed = format!("fn inserted() {{}}\n{text}");
            let mut new = build(&changed);
            state.restore(&mut new, permit)?;
            if kind == 0 {
                let search = new.search().unwrap();
                assert_eq!((search.input_cursor, search.direction), (7, -1));
                let selected_row = search.occurrences.selected().unwrap().row;
                assert!(new
                    .source_line_bytes(selected_row - 1)
                    .contains("focused 12"));
            } else if kind == 1 {
                let picker = new.picker.as_ref().unwrap();
                assert_eq!(picker.input_cursor, 6);
                assert_eq!(
                    new.outline[picker.matches[picker.selected]].name,
                    "symbol_12"
                );
            } else {
                let search = new.tree_search().unwrap();
                assert_eq!((search.input_cursor, search.direction), (6, -1));
                assert_eq!((search.origin_cursor, search.origin_top), (9, 4));
                assert_eq!(search.matches.len(), 1);
                let node = new
                    .tree_projection
                    .node(search.matches[search.selected])
                    .unwrap();
                assert_eq!(new.outline[node].name, "symbol_12");
            }
            new.handle(Event::Key(KeyEvent::new(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL,
            )));
            new.wait_for_search_work();
            if kind == 2 {
                assert_eq!((new.tree.cursor, new.tree.top), (9, 4));
            } else {
                assert_eq!(
                    (new.mark().line, new.mark().column),
                    (returning.line + 1, returning.column)
                );
                assert_eq!(new.top_mark().unwrap().line, returning_top.line + 1);
                if kind == 0 {
                    let original = returning_exact.as_ref().unwrap();
                    let restored = new.source_point().unwrap();
                    assert_eq!(
                        restored.byte(),
                        original.byte() + "fn inserted() {}\n".len()
                    );
                    assert_eq!(restored.affinity(), original.affinity());
                }
            }
        }
        Ok(())
    });
    job.wait_result().unwrap();
}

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
                column: None,
            };
            let resource = crate::resource::ResourceData::new(original.as_bytes().to_vec(), None);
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
                exact: None,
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
