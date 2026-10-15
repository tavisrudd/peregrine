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
    fn publish(runtime: &mut SessionRuntime, output: &mut Output) {
        let draft = frame_present::prepare(runtime, false, false)
            .unwrap()
            .expect("an independently changed owner may publish after cursor completion");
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
        publish(&mut runtime, &mut output);
        let point = cursor_hit(&runtime);
        let serial = runtime.frame.display.presenter.presented_serial().unwrap();

        // Re-resolving the same command without an ingress envelope cannot
        // spend the completed operation's cursor authority again.
        cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
        assert_eq!(cursor_hit(&runtime), point);
        assert!(runtime.frame.input.pending_cursor.is_none());

        // Model a worker publishing an error/result through the existing echo
        // owner. No physical input, timer or telemetry wake grants admission.
        runtime.frame.echo.notice = Some(("ASYNC_RESULT_READY".into(), None));
        runtime.frame.display.redraw = true;
        output.0.clear();
        publish(&mut runtime, &mut output);
        assert_eq!(cursor_hit(&runtime), point);
        assert_eq!(
            runtime.frame.display.presenter.presented_serial(),
            Some(serial + 1)
        );
        assert!(runtime
            .frame
            .display
            .canvas
            .row_text(runtime.frame.display.presented.echo.y)
            .contains("ASYNC_RESULT_READY"));
        assert!(!output.0.is_empty());
    }
}
