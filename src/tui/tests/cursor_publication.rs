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
        let draft = frame_present::prepare(runtime, false, false)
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
                    if let Some(draft) = frame_present::prepare(&mut runtime, false, false).unwrap()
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
            if let Some(draft) = frame_present::prepare(&mut runtime, false, false).unwrap() {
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
