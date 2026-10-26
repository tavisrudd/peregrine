#[test]
fn consumed_cursor_authority_does_not_block_an_independent_async_result() {
    use super::super::frame_present;
    use super::super::presenter::FrameOutput;

    #[derive(Default)]
    struct Output(Vec<u8>);
    impl io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl FrameOutput for Output {
        fn origin(&self) -> usize {
            0
        }
        fn inline(&self) -> bool {
            false
        }
        fn region_changed(&self) -> bool {
            false
        }
        fn mark_presented(&mut self, _: Option<(usize, usize)>) {}
    }
    fn publish(runtime: &mut SessionRuntime, output: &mut Output) -> String {
        let draft = frame_present::prepare_owned(runtime, false, false)
            .unwrap()
            .expect("an independently changed owner may publish after cursor completion");
        // The presenter moves the prepared cells into its own accepted image;
        // the canvas holds reusable scratch cells after successful publication.
        let echo = runtime.frame.display.canvas.row_text(draft.layout.echo.y);
        frame_present::publish(
            frame_present::PresentFacets {
                navigation: &mut runtime.navigation,
                frame: &mut runtime.frame,
                messages: &mut runtime.messages,
            },
            output,
            draft,
            None,
        )
        .unwrap();
        echo
    }

    let fixture = Fixture::new("cursor-independent-result");
    for width in [100, 54] {
        let mut runtime = session(&fixture, width);
        present_cursor_frame(&mut runtime, width);
        let before = cursor_hit(&runtime);
        runtime.frame.input.admit_controller();
        cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
        assert!(runtime.frame.input.pending_cursor.is_none());
        assert_ne!(cursor_hit(&runtime), before);
        let mut output = Output::default();
        let _ = publish(&mut runtime, &mut output);
        let point = cursor_hit(&runtime);
        let serial = runtime.frame.display.presenter.presented_serial().unwrap();

        // Re-resolving the same command without an ingress envelope cannot
        // spend the completed operation's cursor authority again.
        cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
        assert_eq!(cursor_hit(&runtime), point);
        assert!(runtime.frame.input.pending_cursor.is_none());

        // Model a worker publishing a result through the existing selected
        // window owner. No input, timer or telemetry wake grants admission.
        runtime.navigation.echo("ASYNC_RESULT_READY".into());
        runtime.frame.display.redraw = true;
        output.0.clear();
        let echo = publish(&mut runtime, &mut output);
        assert_eq!(cursor_hit(&runtime), point);
        assert_eq!(
            runtime.frame.display.presenter.presented_serial(),
            Some(serial + 1)
        );
        assert!(
            echo.contains("ASYNC_RESULT_READY"),
            "width {width}: {echo:?}"
        );
        assert!(!output.0.is_empty());
    }
}

#[test]
fn cell_cursor_crosses_source_preamble_chrome_in_both_directions() {
    use super::super::frame_present;
    let fixture = Fixture::new("cursor-preamble-boundary");
    let path = fixture.path("preamble.rs");
    let source = format!(
        "{}fn first() {{\n{}}}\n",
        (0..34)
            .map(|row| format!("// preamble row {row:02}\n"))
            .collect::<String>(),
        (0..200)
            .map(|row| format!("    let value_{row:03} = {row};\n"))
            .collect::<String>()
    );
    fs::write(&path, source).unwrap();
    for width in [100, 54] {
        let mut runtime = rust_session_from_path(&fixture, width, path.clone());
        runtime
            .navigation
            .source_view
            .as_mut()
            .unwrap()
            .wait_for_outline();
        present_cursor_frame(&mut runtime, width);
        let mut output = TestOutput::new();
        for (command, forward) in [(ViewCommand::LineDown, true), (ViewCommand::LineUp, false)] {
            for _ in 0..90 {
                let before = cursor_hit(&runtime).unwrap().byte;
                runtime.frame.input.admit_controller();
                cursor_dispatch::run(&mut runtime, command, None);
                let deadline = Instant::now() + Duration::from_secs(2);
                let draft = loop {
                    runtime.navigation.source_view.as_mut().unwrap().poll();
                    if let Some(draft) = frame_present::prepare_owned(&mut runtime, false, false).unwrap()
                    {
                        break draft;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "width {width}, {command:?}, byte {before}: {:?}",
                        runtime
                            .frame
                            .input
                            .pending_cursor
                            .as_ref()
                            .map(cursor_dispatch::Pending::diagnostic)
                    );
                    std::thread::sleep(Duration::from_millis(1));
                };
                frame_present::publish(
                    frame_present::PresentFacets {
                        navigation: &mut runtime.navigation,
                        frame: &mut runtime.frame,
                        messages: &mut runtime.messages,
                    },
                    &mut output,
                    draft,
                    None,
                )
                .unwrap();
                let after = cursor_hit(&runtime).unwrap().byte;
                assert!(
                    if forward {
                        after > before
                    } else {
                        after < before
                    },
                    "width {width}, {command:?}: byte {before} -> {after}"
                );
                assert!(runtime.frame.input.pending_cursor.is_none());
            }
        }
    }
}

#[test]
fn cursor_command_recovers_point_below_viewport_with_one_publication() {
    use super::super::{
        frame_present,
        motion::{Moved, PointMotion},
        presenter::FrameOutput,
    };
    #[derive(Default)]
    struct Output {
        writes: usize,
        flushes: usize,
    }
    impl io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }
    impl FrameOutput for Output {
        fn origin(&self) -> usize {
            0
        }
        fn inline(&self) -> bool {
            false
        }
        fn region_changed(&self) -> bool {
            false
        }
        fn mark_presented(&mut self, _: Option<(usize, usize)>) {}
    }
    let fixture = Fixture::new("offscreen-cursor-start");
    for mode in [
        &crate::mode::RUST_MODE,
        &crate::mode::ORG_MODE,
        &crate::mode::MARKDOWN_MODE,
    ] {
        let mut runtime = if mode == &crate::mode::RUST_MODE {
            let path = fixture.path("wrapped-resize.rs");
            let source = (0..120)
                .map(|row| format!("// ROW_{row:03} {}\n", "word ".repeat(15)))
                .collect::<String>();
            fs::write(&path, source).unwrap();
            let mut runtime = rust_session_from_path(&fixture, 100, path);
            let view = runtime.navigation.source_view.as_mut().unwrap();
            view.wait_for_outline();
            view.go_to(60);
            let mut rows = view.window_rows();
            rows.top = rows.point.saturating_add(1).saturating_sub(rows.height) as isize;
            view.set_window_rows(rows, Moved::Wheel);
            present_cursor_frame(&mut runtime, 100);
            runtime.lay_out_windows(ScreenSize {
                width: 54,
                height: 30,
            });
            runtime
                .navigation
                .source_view
                .as_mut()
                .unwrap()
                .resize(54, 30);
            // A fit shows point again; scroll it below the wrapped rows as
            // the document case does, so the command must recover it.
            let view = runtime.navigation.source_view.as_mut().unwrap();
            let mut rows = view.window_rows();
            rows.top = rows.point.saturating_sub(rows.height + 5) as isize;
            view.set_window_rows(rows, Moved::Wheel);
            runtime
        } else {
            let mut runtime = session(&fixture, 54);
            let path = fixture.path("offscreen-document");
            let source = (0..120)
                .map(|row| format!("ROW_{row:03} body\n\n"))
                .collect::<String>();
            let document = OutlineDocument::from_source(mode, &source, &path);
            let app = App::from_document(&document, &path, 54, 30);
            runtime.navigation.switch_buffer(
                (path, None),
                navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(
                    app, document,
                ))),
                navigation::Leave::BACK,
            );
            runtime.navigation.app.point_to_row(40);
            let mut rows = runtime.navigation.app.window_rows();
            rows.top = 0;
            runtime.navigation.app.set_window_rows(rows, Moved::Wheel);
            runtime
        };
        present_cursor_frame(&mut runtime, 54);
        let rows = runtime.navigation.source_view.as_ref().map_or_else(
            || runtime.navigation.app.window_rows(),
            |view| view.window_rows(),
        );
        assert!(
            rows.point >= (rows.top.max(0) as usize).saturating_add(rows.height),
            "{} must start below the painted viewport",
            mode.name.local
        );
        let before = cursor_hit(&runtime).unwrap().byte;
        let serial = runtime.frame.display.presenter.presented_serial();
        runtime.frame.input.admit_controller();
        cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
        let deadline = Instant::now() + Duration::from_secs(3);
        let draft = loop {
            if let Some(view) = runtime.navigation.source_view.as_mut() {
                view.poll();
            }
            if let Some(draft) = frame_present::prepare_owned(&mut runtime, false, false).unwrap() {
                break draft;
            }
            assert!(
                Instant::now() < deadline,
                "{} cursor did not recover",
                mode.name.local
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(runtime.frame.input.pending_cursor.is_none());
        assert!(
            cursor_hit(&runtime).unwrap().byte > before,
            "{} moves from its retained source byte",
            mode.name.local
        );
        assert!(runtime.frame.display.canvas.cursor().is_some());
        assert_eq!(
            runtime.frame.display.presenter.presented_serial(),
            serial,
            "reveal and continuation remain private"
        );
        let mut output = Output::default();
        frame_present::publish(
            frame_present::PresentFacets {
                navigation: &mut runtime.navigation,
                frame: &mut runtime.frame,
                messages: &mut runtime.messages,
            },
            &mut output,
            draft,
            None,
        )
        .unwrap();
        assert_eq!((output.writes, output.flushes), (1, 1));
        assert_eq!(
            runtime.frame.display.presenter.presented_serial(),
            serial.map(|serial| serial + 1)
        );
    }
}

#[test]
fn automatic_action_preview_publishes_cursor_replay_before_details_are_ready() {
    // Wake delivery is process-wide. Isolate this check from other tests that
    // legitimately consume or produce wakes on their own worker threads.
    const CHILD: &str = "OV_TEST_IDLE_INSPECTION_WAKE";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tui::frame_state::tests::automatic_action_preview_publishes_cursor_replay_before_details_are_ready",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    use crate::document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction};
    use crate::org_node::{OrgBlock, StyledLine};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct Gated(Arc<AtomicBool>);
    impl ActionProvider for Gated {
        fn preview_on_point(&self, _: ActionId) -> bool {
            true
        }
        fn prepare(
            &self,
            _: ActionId,
            permit: &crate::worker::WorkerPermit,
        ) -> Result<ActionDocument, String> {
            while !self.0.load(Ordering::Acquire) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(ActionDocument {
                label: "*automatic-detail*".into(),
                projection: crate::document::Projection::plain("Details ready".into()),
            })
        }
    }
    let fixture = Fixture::new("automatic-action-replay");
    let mut runtime = session(&fixture, 100);
    let ready = Arc::new(AtomicBool::new(false));
    let mut projection = crate::org_node::write_blocks(
        &[OrgBlock::StyledLiteral(
            (0..80)
                .map(|id| StyledLine {
                    text: "# chart".into(),
                    faces: Vec::new(),
                    actions: vec![SourceAction {
                        start: 0,
                        end: 1,
                        id: ActionId(id),
                        hover: false,
                    }],
                })
                .collect(),
        )],
        100,
    );
    projection.actions.provider = Some(Arc::new(Gated(ready.clone())));
    let document = crate::mode::inspection_document(projection).unwrap();
    let path = Path::new("*automatic-replay*");
    let mut app = App::from_document(&document, path, 100, 30);
    let last = motion::PointMotion::window_rows(&app).height - 1;
    app.cursor = last;
    let action_start = app.view.row_actions(last)[0].start;
    app.set_prepared_point_from_row_byte(last, action_start);
    app.action_preview_point = app.exact_point().cloned();
    runtime.navigation = Navigation::new(app, None, false, path.into());
    runtime.lay_out_windows(ScreenSize {
        width: 100,
        height: 30,
    });
    present_cursor_frame(&mut runtime, 100);
    let accepted = runtime.frame.display.presenter.presented_serial();
    let before = cursor_hit(&runtime);
    runtime.frame.input.admit_controller();
    cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
    assert!(
        runtime.frame.input.pending_cursor.is_some(),
        "move must require row replay"
    );
    let point_draft = super::frame_present::prepare_owned(&mut runtime, false, false)
        .unwrap()
        .expect("pending inspection must not fence the point frame");
    assert!(runtime.frame.input.pending_cursor.is_none());
    assert_ne!(cursor_hit(&runtime), before);
    assert!(runtime.navigation.app.inspection_waiting());
    assert!(!runtime.navigation.app.link_preview_waiting());
    assert!(!ready.load(Ordering::Acquire));
    assert!(!(0..30).any(|row| runtime
        .frame
        .display
        .canvas
        .row_text(row)
        .contains("Details ready")));
    assert!(matches!(
        runtime.frame.input.cursor_publication,
        super::frame_present::CursorPublicationState::Published
    ));
    let mut output = TestOutput::new();
    frame_present::publish(
        PresentFacets {
            navigation: &mut runtime.navigation,
            frame: &mut runtime.frame,
            messages: &mut runtime.messages,
        },
        &mut output,
        point_draft,
        None,
    )
    .unwrap();
    let point_serial = runtime.frame.display.presenter.presented_serial();
    assert_eq!(point_serial, accepted.map(|serial| serial + 1));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(runtime.navigation.app.inspection_waiting());
            assert!(!runtime.navigation.app.link_preview_waiting());
        }
    });
    assert_eq!(allocations, 0);
    crate::wake::clear();
    ready.store(true, Ordering::Release);
    runtime.navigation.app.settle_inspection_for_test();
    assert!(
        crate::wake::is_wake(&crossterm::event::Event::Resize(100, 30), 100, 30),
        "completed details must wake an idle UI without another input"
    );
    let draft = super::frame_present::prepare_owned(&mut runtime, false, false)
        .unwrap()
        .expect("worker completion may publish the details independently");
    assert!(!runtime.navigation.app.inspection_waiting());
    assert!((0..30).any(|row| runtime
        .frame
        .display
        .canvas
        .row_text(row)
        .contains("Details ready")));
    assert!(matches!(
        runtime.frame.input.cursor_publication,
        super::frame_present::CursorPublicationState::None
    ));
    assert!(draft.layout.link_preview.is_some());
    frame_present::publish(
        PresentFacets {
            navigation: &mut runtime.navigation,
            frame: &mut runtime.frame,
            messages: &mut runtime.messages,
        },
        &mut output,
        draft,
        None,
    )
    .unwrap();
    assert_eq!(
        runtime.frame.display.presenter.presented_serial(),
        point_serial.map(|serial| serial + 1)
    );

    // A new overlay is independent interaction. A pending inspection must not
    // prevent its menu from painting or require the worker to finish first.
    ready.store(false, Ordering::Release);
    let app = &mut runtime.navigation.app;
    let row = app.cursor + 1;
    let action_start = app.view.row_actions(row)[0].start;
    app.cursor = row;
    app.set_prepared_point_from_row_byte(row, action_start);
    assert!(app.follow_action_point(false, true));
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.inspection_waiting());
    runtime.frame.input.cursor_publication.independent();
    runtime.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
        &runtime.frame.input.keymap,
        &crate::mode::ORG_MODE,
    ));
    assert!(
        super::frame_present::prepare_owned(&mut runtime, false, true)
            .unwrap()
            .is_some()
    );
    assert!(runtime.navigation.app.inspection_waiting());
}

#[test]
fn scrolling_cursor_replay_selects_its_own_link_preview_before_publication() {
    use super::super::{buffer::LineLinks, frame_present};
    let fixture = Fixture::new("scroll-replay-link-preview");
    // Each row holds a link of a different width, so every selection changes
    // the companion's minimum contents columns and calls `keep_point_visible`.
    let mut source = String::from("#+STARTUP: showall\n* Links\n");
    for row in 0..80 {
        source.push_str(&format!(
            "[[file:b.org::*Beta {row}][card {row} {}]]\n",
            "x".repeat(30 + row % 7)
        ));
    }
    fs::write(fixture.path("a.org"), source).unwrap();
    for width in [100, 54] {
        let mut runtime = session(&fixture, width);
        let app = &mut runtime.navigation.app;
        let first = app.link_hits()[0].row;
        app.set_point_row(first);
        app.toggle_link_preview();
        let settle = |runtime: &mut SessionRuntime| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let app = &mut runtime.navigation.app;
                app.poll_link_preview(false, Duration::ZERO);
                if app.reflow_pending() {
                    app.reflow(app.width, app.height);
                }
                if !app.link_preview_waiting() && !app.reflow_pending() {
                    break;
                }
                assert!(Instant::now() < deadline, "width {width}: preview never settled");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        settle(&mut runtime);
        present_cursor_frame(&mut runtime, width);
        let mut output = TestOutput::new();
        let mut scrolled = 0;
        for _ in 0..60 {
            let before = runtime.navigation.app.source_point().cloned();
            runtime.frame.input.admit_controller();
            cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
            let replay = runtime.frame.input.pending_cursor.is_some();
            let draft = if replay {
                // The event loop's own observation ran before this replay; only
                // frame preparation sees the motion's final point.
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut waited_for_resize = false;
                let draft = loop {
                    if let Some(draft) = frame_present::prepare_owned(&mut runtime, false, false).unwrap() {
                        break draft;
                    }
                    // Crossing the host's header boundary changes the real
                    // companion height and may require provider geometry.
                    waited_for_resize |= runtime.navigation.app.link_preview_waiting();
                    settle(&mut runtime);
                    assert!(Instant::now() < deadline, "preview resize never settled");
                };
                assert!(runtime.frame.input.pending_cursor.is_none());
                let app = &runtime.navigation.app;
                let point = app.source_point().cloned();
                assert_ne!(point, before, "width {width}: replay moved point");
                let target = app.preview_link(false).map(|link| link.prepared_offset);
                assert!(target.is_some(), "width {width}: every row holds a link");
                assert_eq!(
                    app.link_preview_selected_offset(),
                    target,
                    "width {width}: the companion selected the replayed row's link"
                );
                assert!(
                    waited_for_resize || app.link_preview_waiting(),
                    "width {width}: the interaction waits for this row's preview"
                );
                let row = app.cursor;
                let rows = motion::PointMotion::window_rows(app);
                assert!(
                    (rows.top.max(0) as usize..rows.top.max(0) as usize + rows.height)
                        .contains(&row),
                    "width {width}: replayed point stays visible"
                );
                scrolled += 1;
                draft
            } else {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    if let Some(draft) = frame_present::prepare_owned(&mut runtime, false, false).unwrap()
                    {
                        break draft;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            frame_present::publish(
                frame_present::PresentFacets {
                    navigation: &mut runtime.navigation,
                    frame: &mut runtime.frame,
                    messages: &mut runtime.messages,
                },
                &mut output,
                draft,
                None,
            )
            .unwrap();
            let published = runtime.navigation.app.source_point().cloned();
            settle(&mut runtime);
            // Loading the selected preview can change the companion's layout;
            // the replayed point survives it.
            assert_eq!(runtime.navigation.app.source_point().cloned(), published);
            if scrolled == 5 {
                break;
            }
        }
        assert_eq!(scrolled, 5, "width {width}: Down reached scrolling rows");
    }
}
