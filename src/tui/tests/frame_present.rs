use super::super::{
    frame_present::{self, PresentFacets},
    presenter::FrameOutput,
};
use std::{
    io::{self, Write},
    time::Instant,
};

struct TestOutput {
    bytes: Vec<u8>,
    fail_flush: bool,
    marks: usize,
    first_write: Option<Instant>,
}

impl TestOutput {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            fail_flush: false,
            marks: 0,
            first_write: None,
        }
    }
}

impl Write for TestOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.first_write.get_or_insert_with(Instant::now);
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.fail_flush {
            Err(io::Error::other("injected frame flush failure"))
        } else {
            Ok(())
        }
    }
}

impl FrameOutput for TestOutput {
    fn origin(&self) -> usize {
        0
    }

    fn inline(&self) -> bool {
        false
    }

    fn region_changed(&self) -> bool {
        false
    }

    fn mark_presented(&mut self, _cursor: Option<(usize, usize)>) {
        self.marks += 1;
    }
}

fn present(
    session: &mut SessionRuntime,
    output: &mut TestOutput,
) -> io::Result<frame_present::PresentedOutcome> {
    frame_present::present(
        PresentFacets {
            navigation: &mut session.navigation,
            frame: &mut session.frame,
            messages: &mut session.messages,
        },
        output,
        false,
        false,
        None,
    )
}

#[test]
fn failed_complete_present_keeps_layout_and_press_replay_uncommitted() {
    let fixture = Fixture::new("frame-present-failure");
    let mut session = session(&fixture, 100);
    let previous_anchor = Some(Instant::now());
    session.frame.display.last_frame = previous_anchor;
    let previous_layout = session.frame.display.presented;
    let press = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let follower = Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    session.frame.input.replay_after_present = Some(ReplayAfterPresent::Press(press.clone()));
    session
        .frame
        .input
        .typeahead
        .push_back(InputEvent::synthetic(follower.clone()));
    let mut output = TestOutput::new();
    output.fail_flush = true;

    assert!(present(&mut session, &mut output).is_err());
    assert_eq!(session.frame.display.last_frame, previous_anchor);
    assert_eq!(
        session.frame.display.presented.rects.total,
        previous_layout.rects.total
    );
    assert!(session.frame.display.presenter.presented_serial().is_none());
    let failed_witness = session
        .navigation
        .position_witness(session.navigation.app.frame_layout())
        .unwrap();
    assert!(!session
        .frame
        .display
        .canvas
        .positions
        .current(&failed_witness));
    assert!(session.frame.input.deferred_event.is_none());
    assert!(matches!(
        session.frame.input.replay_after_present,
        Some(ReplayAfterPresent::Press(_))
    ));
    assert_eq!(
        session.frame.input.typeahead.front(),
        Some(&InputEvent::synthetic(follower.clone()))
    );
    assert_eq!(output.marks, 0);
}

#[test]
fn successful_present_commits_layout_and_releases_ordinary_press() {
    let fixture = Fixture::new("frame-present-success");
    let mut session = session(&fixture, 100);
    let press = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let follower = Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    session.frame.input.replay_after_present = Some(ReplayAfterPresent::Press(press.clone()));
    session
        .frame
        .input
        .typeahead
        .push_back(InputEvent::synthetic(follower.clone()));
    let mut output = TestOutput::new();

    let call_entry = Instant::now();
    let outcome = present(&mut session, &mut output).unwrap();
    let frame_started = session.frame.display.last_frame.unwrap();
    assert!(frame_started >= call_entry);
    assert!(frame_started <= output.first_write.unwrap());
    assert!(outcome.link.is_none());
    assert!(session.frame.display.presenter.presented_serial().is_some());
    assert_eq!(session.frame.display.presented.rects.total.width, 100);
    assert_eq!(
        session.frame.input.deferred_event,
        Some(InputEvent::synthetic(press))
    );
    assert!(session.frame.input.replay_after_present.is_none());
    assert_eq!(
        session.frame.input.typeahead.front(),
        Some(&InputEvent::synthetic(follower.clone()))
    );
    assert_eq!(
        session.frame.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE
            ))),
            from_deferred: true,
        }
    );
    assert!(session.frame.input.release_typeahead_if(true));
    assert_eq!(
        session.frame.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(follower),
            from_deferred: true,
        }
    );
    assert_eq!(output.marks, 1);
}

/// Pacing bounds terminal output: a presentation that changes nothing on the
/// terminal leaves the pacing anchor where it was, so a result arriving just
/// after a key's unchanged flush draws without waiting a frame interval
/// (C746). A presentation that writes rows starts the interval.
#[test]
fn only_a_presentation_that_changes_the_terminal_starts_the_frame_interval() {
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("frame-present-pacing-{width}"));
        let mut session = session(&fixture, width);
        let mut output = TestOutput::new();
        present(&mut session, &mut output).unwrap();
        let first = session
            .frame
            .display
            .last_frame
            .expect("the first full paint starts the interval");

        let previous = session.frame.display.presenter.last_written();
        output.bytes.clear();
        present(&mut session, &mut output).unwrap();
        assert_eq!(session.frame.display.presenter.last_written().rows, 0);
        assert_eq!(
            output.bytes, b"\x1b[?2026h\x1b[?7l\x1b[0m\x1b[?7h\x1b[?2026l",
            "an unchanged flush sends only the synchronized-update brackets"
        );
        assert_eq!(
            session.frame.display.last_frame,
            Some(first),
            "an unchanged flush leaves the anchor (width {width})"
        );
        assert_ne!(previous.rows, 0);

        session.frame.echo.notice = Some(("Changed".to_owned(), None));
        let call_entry = Instant::now();
        present(&mut session, &mut output).unwrap();
        assert_ne!(session.frame.display.presenter.last_written().rows, 0);
        let changed = session.frame.display.last_frame.unwrap();
        assert!(changed > first && changed >= call_entry);
    }
}

#[test]
fn captured_parked_link_is_consumed_only_after_its_origin_is_presented() {
    for changed in [false, true] {
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            row,
            _fixture,
            ..
        } = link_split(&format!("frame-present-link-{changed}"));
        let mut output = TestOutput::new();
        present(&mut session, &mut output).unwrap();

        assert!(session.select_window(other));
        present(&mut session, &mut output).unwrap();
        let press = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: left as u16,
            row: row as u16,
            modifiers: KeyModifiers::CONTROL,
        };
        let accepted = session.accepted_other_link(press).unwrap();
        if changed {
            parked_app(&mut session, selected).top += 1;
        }
        assert!(matches!(
            session.select_other_link_press(accepted),
            OtherWindowInput::Selected
        ));

        let accepted_layout = session.frame.display.presented;
        output.fail_flush = true;
        assert!(present(&mut session, &mut output).is_err());
        assert_eq!(
            session.frame.display.presented.rects.total,
            accepted_layout.rects.total
        );
        assert!(session.frame.display.accepted_parked.is_empty());
        assert!(matches!(
            session.frame.input.replay_after_present,
            Some(ReplayAfterPresent::Link(_))
        ));
        output.fail_flush = false;

        let outcome = present(&mut session, &mut output).unwrap();
        if changed {
            assert!(
                outcome.link.is_none(),
                "changed source proof must revoke link"
            );
        } else {
            let link = outcome.link.expect("the captured link remains eligible");
            assert_eq!(link.target, "https://example.com/x");
        }
        assert!(session.frame.input.replay_after_present.is_none());
    }
}

#[test]
fn warm_complete_frame_presentation_allocates_nothing() {
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("frame-present-alloc-{width}"));
        let mut session = session(&fixture, width);
        let mut output = TestOutput::new();
        for _ in 0..5 {
            present(&mut session, &mut output).unwrap();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..5 {
                present(&mut session, &mut output).unwrap();
            }
        });
        assert_eq!(
            allocations, 0,
            "warm complete presentation at width {width}"
        );
    }

    let fixture = Fixture::new("frame-present-alloc-split");
    let mut session = session(&fixture, 100);
    assert_eq!(
        session.run_window_command(ViewCommand::SplitWindowRight),
        WindowChange::Refit
    );
    refit(&mut session);
    let mut output = TestOutput::new();
    for _ in 0..5 {
        present(&mut session, &mut output).unwrap();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..5 {
            present(&mut session, &mut output).unwrap();
        }
    });
    assert_eq!(allocations, 0, "warm split complete presentation");
}

#[test]
fn position_notice_refresh_reuses_its_storage_while_point_moves() {
    let fixture = Fixture::new("position-notice-alloc");
    for source in [false, true] {
        let mut session = cursor_test_session(&fixture, 100, source);
        present_cursor_frame(&mut session, 100);
        // Warm: the first moves set the key and the label's capacity.
        for _ in 0..3 {
            run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
            session.frame.echo.refresh_position(&session.navigation, false);
        }
        let mut allocations = 0;
        let mut labels = Vec::new();
        for _ in 0..8 {
            run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
            let ((), counted) = crate::alloc_count::count_allocations(|| {
                session.frame.echo.refresh_position(&session.navigation, false);
            });
            allocations += counted;
            labels.push(
                session
                    .frame
                    .echo
                    .position_notice
                    .as_ref()
                    .expect("a moving point shows its position")
                    .label
                    .clone(),
            );
        }
        assert_eq!(allocations, 0, "position notice refresh (source: {source})");
        labels.dedup();
        assert_eq!(labels.len(), 8, "each step names a new line: {labels:?}");
        assert!(labels.iter().all(|label| label.contains('/')));
    }
}

/// One arrow key end to end, as `run_core` handles it: mode activation, the
/// keymap, the cursor command and the complete presentation, with the
/// selected buffer's cell proofs (`canvas.positions.buffer`) as production
/// sets them. Point moves to a new line on every key and the window scrolls
/// past its last row, so the position notice and scrolled rows repaint. A
/// first pass down and back up prepares the lines (a source view styles each
/// line once, when it first shows), and a source view's highlighting has
/// finished, so the measured pass is warm.
#[test]
fn warm_arrow_key_dispatch_and_scrolling_presentation_allocate_nothing() {
    let fixture = Fixture::new("key-dispatch-alloc");
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    let key = |session: &mut SessionRuntime, output: &mut TestOutput, key: KeyEvent| {
        session.frame.input.admit_controller();
        session.activate_key_modes();
        let KeyResolution::Command(command) = session.frame.input.resolve_key(key, false) else {
            panic!("{key:?} resolves to a command");
        };
        assert!(matches!(
            command,
            ViewCommand::LineDown | ViewCommand::LineUp
        ));
        super::super::cursor_dispatch::run(session, command, Some(key));
        // The terminal stand-in keeps its capacity, as a terminal writer's
        // buffer does.
        output.bytes.clear();
        present(session, output).unwrap();
        assert!(session.frame.display.canvas.positions.buffer.is_some());
    };
    let label = |session: &SessionRuntime| {
        session
            .frame
            .echo
            .position_notice
            .as_ref()
            .map(|notice| notice.label.clone())
    };
    for source in [false, true] {
        for width in [100, 54] {
            let mut session = cursor_test_session(&fixture, width, source);
            if let Some(view) = session.navigation.source_view.as_mut() {
                // Highlighting has finished, as it soon does in a session.
                view.wait_until("full source cache", |view| view.is_fully_cached());
            }
            let mut output = TestOutput::new();
            present(&mut session, &mut output).unwrap();
            for _ in 0..45 {
                key(&mut session, &mut output, down);
            }
            for _ in 0..45 {
                key(&mut session, &mut output, up);
            }
            key(&mut session, &mut output, down);
            let first_row = session.frame.display.canvas.row_text(1);
            let before = label(&session);
            let mut allocations = Vec::new();
            for _ in 0..40 {
                let ((), counted) = crate::alloc_count::count_allocations(|| {
                    key(&mut session, &mut output, down)
                });
                allocations.push(counted);
            }
            assert!(
                allocations.iter().all(|count| *count == 0),
                "warm arrow dispatch (source: {source}, width {width}), per key: {allocations:?}"
            );
            assert!(before.is_some());
            assert_ne!(label(&session), before, "point moved to new lines");
            assert_ne!(
                session.frame.display.canvas.row_text(1),
                first_row,
                "the window scrolled"
            );
        }
    }
}
