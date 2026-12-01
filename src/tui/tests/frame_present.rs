use super::super::overlay::{BackgroundWork, EntryHost};
use crate::directory::DirectorySource;
use crate::glyph_width::visible_width;
use crate::test_fixtures::REGION_CARD;
use crate::document::generated::Region;
use crate::tui::highlight_excerpt;
use super::super::frame_present::{self, PresentFacets, PresentedPointer};
use std::{io, ops::Range, time::Instant};

use crate::tui::tests::support::TestOutput;
use crate::tui::{mark_state, canvas::Rect};
use crate::tui::cursor_tests::document as document_navigation;
use crate::mode::{HELP_PATH, INSPECTION_MODE};
use crate::document::prepared_text::SourceFace;
use crate::org_node::{OrgBlock, StyledLine, write_blocks};

fn present(
    session: &mut SessionRuntime,
    output: &mut impl super::super::presenter::FrameOutput,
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
fn selected_source_without_echo_paints_document_fallback() {
    let fixture = Fixture::new("source-echo-fallback");
    let mut session = rust_session(&fixture, 100);
    assert_eq!(session.navigation.source_view.as_ref().unwrap().echo_message(), None);
    session.navigation.app.echo_message = Some("document fallback".to_owned().into());
    session.frame.echo.notice = None;
    session.frame.echo.position_notice = None;

    present(&mut session, &mut TestOutput::new()).unwrap();
    let echo_row = session.frame.display.presented.echo.y;
    assert!(session.frame.display.canvas.row_text(echo_row).contains("document fallback"));
}

fn report_for(session: &SessionRuntime) -> super::super::frame_timing::FrameReport {
    super::super::frame_report(
        (
            super::super::frame_timing::Trigger::Startup,
            std::time::Duration::from_millis(8),
            std::time::Duration::from_millis(9),
            super::super::frame_timing::Phases::default(),
        ),
        &session.navigation,
        session.frame.display.surface,
        Default::default(),
        None,
    )
}

#[test]
fn frame_report_uses_the_displayed_buffer_mode_and_matching_location() {
    let fixture = Fixture::new("frame-report-owner");
    let mut session = session(&fixture, 100);
    let log_path = std::path::Path::new(crate::mode::LOG_PATH);
    session.messages.push("log entry".to_owned());
    let (width, height) = (
        session.frame.display.requested.width,
        session.frame.display.requested.height,
    );
    session.navigation.open_generated(
        log_path,
        &crate::mode::SessionData::with_log(&session.messages),
        width,
        height,
    );
    session.navigation.finish_generated_for_test(width, height);

    // A dispatch map can outlive the displayed buffer's major mode.
    session.frame.input.keymap.set_modes(
        &crate::mode::INTERACTION_STATS_MODE,
        &[]);
    let report = report_for(&session);
    assert_eq!(report.context.view, "core/log-mode");
    assert_eq!(report.context.file.path, log_path);

    let stats_path = std::path::Path::new(crate::mode::INTERACTION_STATS_PATH);
    let snapshot = super::super::interaction_statistics::Snapshot {
        version: 1,
        projection: Projection::plain(
            "* Interaction latency\nOne retained report sample.\n".into(),
        ),
    };
    let mut data = crate::mode::SessionData::with_log(&session.messages);
    let projection = std::sync::Arc::new(snapshot.projection);
    data.interaction_statistics = Some((snapshot.version, &projection));
    session
        .navigation
        .open_generated(stats_path, &data, width, height);
    session.navigation.finish_generated_for_test(width, height);
    session
        .frame
        .input
        .keymap
        .set_modes(&crate::mode::LOG_MODE, &[]);
    let report = report_for(&session);
    assert_eq!(report.context.view, "core/interaction-stats-mode");
    assert_eq!(report.context.file.path, stats_path);
}

#[test]
fn frame_report_keeps_major_mode_through_overlays_and_on_the_first_frame() {
    let fixture = Fixture::new("frame-report-overlays");
    let session = session(&fixture, 100);
    let org_path = session.navigation.current_path.clone();
    // No dispatch mode has been activated for the first frame.
    let report = report_for(&session);
    assert_eq!(report.context.view, "core/org-mode");
    assert_eq!(report.context.file.path, org_path);

    let mut session = session;
    session.frame.input.keymap.set_modes(
        &crate::document::mode::ORG_MODE,
        &[super::super::keymap::Mode::Minibuffer, super::super::keymap::Mode::Isearch]);
    assert_eq!(report_for(&session).context.view, "core/org-mode");

    let source = rust_session(&fixture, 100);
    let source_path = source.navigation.current_path.clone();
    let report = report_for(&source);
    assert_eq!(report.context.view, "core/rust-mode");
    assert_eq!(report.context.file.path, source_path);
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
            let PresentedPointer::Link(link) = outcome.link.expect("the captured link remains eligible") else { panic!("a link replay"); };
            assert_eq!(link.target, "https://example.com/x");
        }
        assert!(session.frame.input.replay_after_present.is_none());
    }
}

#[test]
fn warm_complete_frame_presentation_allocates_nothing() {
    for create in [session, rust_session, card_region_session] {
        for width in [100, 54] {
            let fixture = Fixture::new(&format!("frame-present-alloc-{width}"));
            let mut session = create(&fixture, width);
            settle_highlighting(&mut session);
            mark_state::run(session.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
            let mut output = TestOutput::new();
            for _ in 0..5 {
                present(&mut session, &mut output).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..5 {
                    run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
                    present(&mut session, &mut output).unwrap();
                    assert!(region_cell_count(&session, session.frame.display.presented.rects.body) > 0);
                }
            });
            assert_eq!(
                allocations, 0,
                "warm complete presentation at width {width}"
            );
            assert!(region_cell_count(&session, session.frame.display.presented.rects.body) > 0);
        }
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
fn borrowed_frame_drafts_reuse_storage_without_allocating() {
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("frame-scratch-{width}"));
        let mut session = session(&fixture, width);
        let mut output = TestOutput::new();
        let mut scratch = Box::<frame_present::FrameScratch>::default();
        let mut address = None;
        let mut render = || {
            let draft = frame_present::prepare(
                &mut session,
                false,
                false,
                scratch.as_mut(),
            )
            .unwrap()
            .expect("the frame publishes");
            let current = std::ptr::from_ref(&draft.layout);
            if let Some(previous) = address {
                assert_eq!(current, previous, "frame metadata stays in its slot");
            } else {
                address = Some(current);
            }
            frame_present::publish(
                PresentFacets {
                    navigation: &mut session.navigation,
                    frame: &mut session.frame,
                    messages: &mut session.messages,
                },
                &mut output,
                draft,
                None,
            )
            .unwrap();
        };
        for _ in 0..4 {
            render();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                render();
            }
        });
        assert_eq!(allocations, 0, "reused frame scratch at width {width}");
        frame_present::verify_presented(&mut session, "reused draft storage").unwrap();
    }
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

#[test]
fn position_notice_respects_selected_search_menu_and_pulse() {
    use crate::tui::buffer::PickerPanel;
    use crate::tui::outline_tree::TreeSearchOwner;

    let fixture = Fixture::new("position-notice-search");
    for source in [false, true] {
        for tree in [false, true] {
            if source && tree {
                continue;
            }
            let mut session = cursor_test_session(&fixture, 100, source);
            if tree {
                session.navigation.app.enter_tree();
            }
            let echo = &mut session.frame.echo;
            echo.refresh_position(&session.navigation, false);
            echo.position_notice = Some(position_notice::PositionNotice {
                label: "old".into(), since: Instant::now(),
                fade: position_notice::NoticeFade::Position,
            });
            if tree && !source {
                session.navigation.app.start_tree_search(false);
            } else {
                session.navigation.selected_view_mut().selected_named_command(ViewCommand::IsearchForward);
            }
            assert!(session.navigation.selected_view().search_active());
            echo.refresh_position(&session.navigation, false);
            assert!(echo.position_notice.is_none(), "source={source}, tree={tree}");
        }
        let mut session = cursor_test_session(&fixture, 100, source);
        if !source {
            session.navigation.app.set_picker(Some(buffer::PickerRows {
                rows: 1, contents_only: false, current_line: false,
            }));
            assert!(session.navigation.selected_view().position_notice_allowed());
        }
        let echo = &mut session.frame.echo;
        let notice = || position_notice::PositionNotice {
            label: "old".into(), since: Instant::now(),
            fade: position_notice::NoticeFade::Position,
        };
        echo.refresh_position(&session.navigation, false);
        echo.position_notice = Some(notice());
        echo.mtime_notice = Some(notice());
        echo.refresh_position(&session.navigation, true);
        assert!(echo.position_notice.is_none());
        assert!(echo.mtime_notice.is_none());
        let line = session.navigation.selected_view().position_key().1;
        *session.navigation.selected_view_mut().link_flash_mut() = Some(LinkPulse::new(line, "target".into()));
        echo.position_notice = Some(notice());
        echo.refresh_position(&session.navigation, false);
        assert!(echo.position_notice.is_none());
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
        let maps = &mut session.frame.input;
        activate_key_modes(&session.navigation, &maps.overlay, &mut maps.keymap);
        let KeyResolution::Command(command) = session.frame.input.resolve_key(key, false) else {
            panic!("{key:?} resolves to a command");
        };
        std::assert_matches!(
            command,
            ViewCommand::LineDown | ViewCommand::LineUp
        );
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
            session.frame.display.presenter = super::super::presenter::ScreenPresenter::new(true);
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

fn publish_draft(
    session: &mut SessionRuntime,
    output: &mut TestOutput,
    draft: frame_present::Draft,
) {
    frame_present::publish(
        PresentFacets {
            navigation: &mut session.navigation,
            frame: &mut session.frame,
            messages: &mut session.messages,
        },
        output,
        draft,
        None,
    )
    .unwrap();
}

fn stable_echo(session: &mut SessionRuntime) {
    session.frame.echo.notice = Some(("stable echo".to_owned(), None));
    session.frame.echo.mtime_notice = None;
}

/// Publish the next frame as the event loop does, then compose the same
/// state again repainting every row and check that the terminal image, cursor
/// and accepted cell proofs equal it. Returns whether the frame kept the
/// selected window's body rows, and what it wrote.
fn publish_checked(
    session: &mut SessionRuntime,
    context: &str,
) -> (bool, super::super::presenter::Written) {
    let menu_active = session.frame.input.overlay.is_menu();
    let draft = frame_present::prepare_owned(session, false, menu_active)
        .unwrap()
        .unwrap_or_else(|| panic!("{context}: the frame publishes"));
    let kept = session.frame.display.canvas.keeps_body();
    let mut output = TestOutput::new();
    publish_draft(session, &mut output, draft);
    let written = session.frame.display.presenter.last_written();
    frame_present::verify_presented(session, context).unwrap();
    (kept, written)
}

/// Fit the final allocation, then fence queued syntax publications so the
/// frames under test see only the changes they make.
fn settle_highlighting(session: &mut SessionRuntime) {
    refit(session);
    if let Some(view) = session.navigation.source_view.as_mut() {
        view.wait_for_frame_fixture();
    }
    for index in 0..session.frame.display.leaves.len() {
        let id = session.frame.display.leaves[index].0;
        let reference = session.reference(id);
        if let Some(navigation::Buffer::Source(view)) = session.navigation.parked_view_mut(reference) {
            view.wait_for_frame_fixture();
        }
    }
}

fn window_top(session: &SessionRuntime) -> usize {
    session
        .navigation
        .position_witness(session.navigation.window().frame_layout())
        .map_or(usize::MAX, |witness| witness.top)
}

/// A long-line Rust fixture whose rows wrap at desktop and phone widths.
fn wrapped_fixture(fixture: &Fixture) -> std::path::PathBuf {
    let path = fixture.path("wrapped.rs");
    let mut source = String::from("fn wrapped() {\n");
    for row in 0..60 {
        if row % 3 == 0 {
            source.push_str(&format!(
                "    let long_{row} = \"{}\";\n",
                "wrapped words go past the edge ".repeat(5)
            ));
        } else {
            source.push_str(&format!("    short_{row}();\n"));
        }
    }
    source.push_str("}\n");
    fs::write(&path, source).unwrap();
    path
}

fn markdown_motion_session(fixture: &Fixture, width: usize) -> SessionRuntime {
    let mut runtime = session(fixture, width);
    let path = fixture.path("motion.md");
    let text = "# Markdown motion\n\n".to_owned()
        + &(0..60)
            .map(|row| format!("Paragraph {row} with **emphasis**, `code` and ordinary words.\n\n"))
            .collect::<String>();
    fs::write(&path, &text).unwrap();
    let document = OutlineDocument::from_source(&crate::document::mode::MARKDOWN_MODE, &text, &path);
    let app = App::from_document(&document, &path, width, 30);
    runtime.navigation.switch_buffer(
        (path, None),
        navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(app, document))),
        navigation::Leave::BACK,
    );
    runtime
        .frame
        .input
        .keymap
        .set_modes(&crate::document::mode::MARKDOWN_MODE, &[]);
    runtime.lay_out_windows(ScreenSize { width, height: 30 });
    runtime
}

/// Follow the ordinary pointer path: route against accepted layout, resolve a
/// proved cell, let the owner handle the press, then install its exact stop.
fn click_another_presented_point(runtime: &mut SessionRuntime) {
    use super::super::{cursor_dispatch, motion::CursorWindow};
    let layout = runtime.frame.display.presented;
    let before = runtime.navigation.source_view.as_ref().map_or_else(
        || runtime.navigation.app.character_hit(),
        |view| view.character_hit(),
    );
    let body = layout.rects.body;
    let (routed, point) = (body.y + 1..body.y + body.height.min(8))
        .flat_map(|row| (body.x + 2..body.x + body.width.min(12)).map(move |column| (row, column)))
        .find_map(|(row, column)| {
            let routed = layout.route_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: column as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            })?;
            let point = cursor_dispatch::pointer_point(
                runtime,
                routed.event.row as usize,
                routed.event.column as usize,
            )?;
            (Some(point.target.hit.byte) != before.map(|hit| hit.byte)).then_some((routed, point))
        })
        .expect("a different proved source cell is visible");
    let expected = point.target.hit.byte;
    if let Some(view) = runtime.navigation.source_view.as_mut() {
        view.handle_in_with_position(
            Event::Mouse(routed.event),
            Some((layout, routed.target)),
            Some(point.clone()),
        );
        cursor_dispatch::install_stop(view, point, true);
        assert_eq!(view.character_hit().map(|hit| hit.byte), Some(expected));
    } else {
        runtime.navigation.app.mouse_in_with_position(
            routed.event,
            layout,
            routed.target,
            Some(point.clone()),
        );
        cursor_dispatch::install_stop(&mut runtime.navigation.app, point, true);
        assert_eq!(
            runtime.navigation.app.character_hit().map(|hit| hit.byte),
            Some(expected)
        );
    }
}

/// C755: a frame where only point moved keeps the selected window's
/// presented body rows and paints just point's rows, and every such frame
/// shows exactly what a full repaint would: character, word and line motion,
/// across wrapped rows, with the current-line highlight appearing on the
/// first motion, in Org, Markdown, wrapped and truncated source windows at
/// desktop and phone widths and beside a split. A mouse press then moves point
/// using the accepted cell image and gets the same full-repaint oracle.
#[test]
fn cursor_only_frames_keep_body_rows_and_match_a_full_repaint() {
    use ViewCommand::*;
    let motions = [
        ForwardChar,
        ForwardChar,
        ForwardWord,
        ForwardChar,
        BackwardChar,
        LineDown,
        ForwardWord,
        LineDown,
        LineDown,
        LineUp,
        BackwardWord,
        LineDown,
    ];
    for (name, split) in [
        ("org", false), ("markdown", false), ("source", false),
        ("wrapped", false), ("truncated", false), ("org", true),
    ] {
        for width in [100, 54] {
            let fixture = Fixture::new(&format!("kept-body-{name}-{split}-{width}"));
            let mut session = match name {
                "org" => session(&fixture, width),
                "markdown" => markdown_motion_session(&fixture, width),
                "source" => rust_session(&fixture, width),
                _ => rust_session_from_path(&fixture, width, wrapped_fixture(&fixture)),
            };
            if name == "truncated" {
                super::super::line_wrap::LineWrapOwner::configure_line_wrap(
                    session.navigation.source_view.as_mut().unwrap(),
                    super::super::line_wrap::Defaults {
                        style: super::super::line_wrap::Style::Off,
                    },
                );
                assert_eq!(
                    super::super::line_wrap::LineWrapOwner::line_wrap_settings(
                        session.navigation.source_view.as_ref().unwrap(),
                    ).style(),
                    super::super::line_wrap::Style::Off,
                );
            }
            if split {
                // Side by side where the frame is wide enough, else stacked.
                let split = if width >= 100 {
                    SplitWindowRight
                } else {
                    SplitWindowBelow
                };
                assert_eq!(session.run_window_command(split), WindowChange::Refit);
                refit(&mut session);
            }
            settle_highlighting(&mut session);
            let context = format!("{name} split={split} width={width}");
            let (kept, _) = publish_checked(&mut session, &format!("{context} first frame"));
            assert!(!kept, "{context}: the first frame paints every row");
            let source_state = session.navigation.source_view.as_ref()
                .map(|view| view.frame_fixture_state());
            let (kept, written) = publish_checked(&mut session, &format!("{context} unchanged"));
            assert_eq!(source_state,
                session.navigation.source_view.as_ref().map(|view| view.frame_fixture_state()),
                "{context}: source paint or geometry changed after fixture settlement");
            assert!(kept, "{context}: an unchanged frame keeps its body");
            assert_eq!(written.rows, 0, "{context}: an unchanged frame writes no row");
            let mut kept_frames = 0;
            for (step, command) in motions.into_iter().enumerate() {
                let top = window_top(&session);
                run_cursor_fixture(&mut session, command, None);
                let context = format!("{context} step {step} {command:?}");
                let (kept, written) = publish_checked(&mut session, &context);
                if window_top(&session) == top {
                    assert!(kept, "{context}: point moved within the viewport");
                    kept_frames += 1;
                    // Point's old and new rows, the header, the modeline and
                    // the echo row are all a motion can change.
                    assert!(written.rows <= 5, "{context}: wrote {} rows", written.rows);
                } else {
                    assert!(!kept, "{context}: a scrolled frame paints every row");
                }
            }
            assert!(kept_frames > motions.len() / 2, "{context}: {kept_frames} kept");
            let top = window_top(&session);
            click_another_presented_point(&mut session);
            assert_eq!(window_top(&session), top, "{context}: a visible click does not scroll");
            let (kept, _) = publish_checked(&mut session, &format!("{context} mouse point move"));
            assert!(kept, "{context}: a mouse point move keeps body rows");
        }
    }
}

#[test]
fn visible_inspection_keeps_uncovered_rows_and_updates_linked_selection() {
    use crate::document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction};
    use crate::org_node::{OrgBlock, StyledLine};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    fn checked(session: &mut SessionRuntime, context: &str) -> bool {
        // The loop collects ready owner results before admitting a frame.
        session.navigation.app.poll_link_preview(false, std::time::Duration::ZERO);
        let draft = frame_present::prepare_owned(session, false, false)
            .unwrap()
            .expect("inspection frame publishes");
        let body = draft.layout.rects.body;
        assert!(body.height > 4);
        let painted = session.frame.display.canvas.painted_rows()[body.y + 4];
        publish_draft(session, &mut TestOutput::new(), draft);
        frame_present::verify_presented(session, context).unwrap();
        painted
    }

    struct Related(Arc<AtomicBool>);
    impl ActionProvider for Related {
        fn prepare(
            &self,
            action: ActionId,
            permit: &crate::worker::WorkerPermit,
        ) -> Result<ActionDocument, String> {
            while !self.0.load(Ordering::Acquire) {
                permit.check()?;
                std::thread::yield_now();
            }
            Ok(ActionDocument {
                label: "*retained-detail*".into(),
                projection: Projection::plain(
                    format!("Detail {}", action.0).into(),
                ),
            })
        }
        fn related_actions(
            &self,
            action: ActionId,
            _: &crate::worker::WorkerPermit,
        ) -> Result<Vec<ActionId>, String> {
            Ok(vec![action, ActionId(action.0 + 4)])
        }
    }
    for width in [100, 54] {
        let fixture = Fixture::new("kept-inspection");
        let mut session = session(&fixture, width);
        let mut projection = crate::org_node::write_blocks(
            &[OrgBlock::StyledLiteral(
                (0..60)
                    .map(|id| StyledLine {
                        text: format!("# chart row {id:02} with prose beside the action"),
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
            width,
        );
        let ready = Arc::new(AtomicBool::new(false));
        projection.actions.provider = Some(Arc::new(Related(ready.clone())));
        let document = crate::document::OutlineDocument::from_projection(&crate::mode::INSPECTION_MODE, projection).unwrap();
        let first = document.actions().spans[0].start;
        let second = document.actions().spans[1].start;
        let path = Path::new("*retained-actions*");
        let mut app = App::from_document(&document, path, width, 30);
        let column = app.view.row_actions(0)[0].start;
        app.set_prepared_point_from_row_byte(0, column + 2);
        session.navigation = Navigation::new(app, None, false, path.into());
        session.lay_out_windows(ScreenSize { width, height: 30 });
        checked(&mut session, "inspection origin");
        assert!(session.navigation.app.inspect_action_at(first));
        checked(&mut session, "inspection point before details");
        ready.store(true, Ordering::Release);
        session.navigation.app.settle_inspection_for_test();
        let painted = checked(&mut session, "linked selection appears");
        assert!(
            painted,
            "new linked styling invalidates the host's old cells"
        );
        assert!(session
            .navigation
            .app
            .link_preview
            .as_ref()
            .unwrap()
            .action_selection()
            .is_some());
        for command in [ViewCommand::ForwardChar, ViewCommand::BackwardChar] {
            run_cursor_fixture(&mut session, command, None);
            let painted = checked(&mut session, "motion beside visible inspection");
            assert!(
                !painted,
                "visible details must not disable host row retention at {width}"
            );
        }
        ready.store(false, Ordering::Release);
        assert!(session.navigation.app.inspect_action_at(second));
        let painted = checked(
            &mut session,
            "old linked styling clears while replacement loads",
        );
        assert!(
            painted,
            "clearing the old linked styling invalidates host cells"
        );
        ready.store(true, Ordering::Release);
        session.navigation.app.settle_inspection_for_test();
        let painted = checked(&mut session, "replacement linked selection appears");
        assert!(painted, "replacement linked styling invalidates host cells");
        let painted = checked(&mut session, "unchanged replacement inspection");
        assert!(!painted);
        assert!(session.navigation.app.close_explicit_preview());
        checked(&mut session, "closed inspection clears linked styling");
    }
}

#[test]
fn character_motion_with_a_visible_tree_keeps_body_rows_and_matches_a_full_repaint() {
    for source in [false, true] {
        for width in [100, 170] {
            let fixture = Fixture::new(&format!("kept-visible-tree-{source}-{width}"));
            let mut session = cursor_test_session(&fixture, width, source);
            if let Some(view) = session.navigation.source_view.as_mut() {
                view.wait_for_outline();
            }
            window::companion_command(session.navigation.selected_view_mut(), ViewCommand::ToggleTree);
            fit_active_view(
                session.frame.display.requested,
                &mut session.navigation.app,
                session.navigation.source_view.as_mut(),
                &mut session.navigation.stage_rx,
            );
            while session.navigation.stage_rx.is_some() {
                preparation::advance_stage(&mut session.navigation.stage_rx,
                                           &mut session.navigation.app);
                std::thread::yield_now();
            }
            if let Some(view) = session.navigation.source_view.as_mut() {
                view.wait_for_outline();
            }
            settle_highlighting(&mut session);
            let layout = session.navigation.window().frame_layout();
            assert!(layout.companion.is_some(), "the outline tree is visible beside contents");
            assert!(!layout.tree, "contents owns character motion");
            publish_checked(&mut session, "initial visible-tree frame");
            let placed = session.frame.place_selected_layout(session.navigation.window().frame_layout());
            assert!(session.frame.display.canvas.positions.accepted_paints().iter()
                .any(|record| record.body().is_some() && record.layout == placed),
                "source={source}, width={width}: the fitted boundary is published");
            for command in [ViewCommand::ForwardChar, ViewCommand::BackwardChar,
                            ViewCommand::ForwardChar] {
                run_cursor_fixture(&mut session, command, None);
                let before = session.frame.display.canvas.composition_passes;
                let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
                assert!(session.navigation.window().frame_layout().companion.is_some());
                assert!(session.frame.display.canvas.keeps_body(), "source={source}, width={width}");
                assert_eq!(session.frame.display.canvas.composition_passes - before, 1);
                publish_draft(&mut session, &mut TestOutput::new(), draft);
            }
            frame_present::verify_presented(&mut session, "kept motion beside visible tree").unwrap();
        }
    }
}

#[test]
fn entry_preview_pointer_restores_the_owner_and_preserves_consumption() {
    use super::super::entry_view::EntryWindow;
    use crate::event_trace::{self as trace, Context, Record, ResourceRole};
    use crate::tui::tests::support::{assert_trace_command, assert_trace_resources};
    if !crate::test_fixtures::run_isolated(
        "tui::frame_state::tests::entry_preview_pointer_restores_the_owner_and_preserves_consumption",
        |_| {},
    ) { return; }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let mut records = Vec::new();
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("entry-preview-pointer-{width}"));
        let mut session = session(&fixture, width);
        let policy = EntryPolicy::default();
        let mut entries = EntryWindow::from_snapshot(
            &DirectorySource { highlighter: highlight_excerpt },
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(DirectorySource { highlighter: highlight_excerpt }.seed(&fixture.root, policy).unwrap()),
            policy,
            None,
        );
        entries.show_root_preview();
        let layout = session.frame.place_selected_layout(session.navigation.app.frame_layout());
        let preview = entries.allocations(layout).preview;
        assert!(preview.width > 1 && preview.height > 2);
        session.frame.display.presented = layout;
        session.navigation.app.entries = Some(entries);
        let command = ViewCommand::PreviewHover;
        let mut mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            row: layout.echo.y as u16,
            column: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert!(!crate::tui::entry_preview_pointer(&mut session, command, mouse, None).unwrap());
        assert_eq!(session.frame.input.last_admitted_command, None);
        assert_eq!(session.navigation.app.entries.as_ref().unwrap().root(), fixture.root);
        mouse.row = (preview.y + 1) as u16;
        mouse.column = (preview.x + 1) as u16;
        let pointer_id = trace::new_event_id();
        {
            let _context = trace::context_guard(Context::root(pointer_id));
            assert!(crate::tui::entry_preview_pointer(&mut session, command, mouse, None).unwrap());
        }
        assert_eq!(session.frame.input.last_admitted_command, Some(command));
        assert_eq!(session.navigation.app.entries.as_ref().unwrap().root(), fixture.root);

        // Exercise the actual paste adapter while the entry owns the root.
        session.frame.input.keymap.set_modes(
            &crate::document::mode::ORG_MODE,
            &[super::super::keymap::Mode::Minibuffer, super::super::keymap::Mode::EntrySearch]);
        let paste_id = trace::new_event_id();
        {
            let _context = trace::context_guard(Context::root(paste_id));
            crate::tui::dispatch_shared_paste(&mut session, "a");
        }
        let expected = fixture.root.clone();
        show(&mut session, &fixture, "b.org");
        assert_ne!(session.navigation.telemetry_path(), expected);
        append_trace(&mut reader, &mut records);
        for (id, expected_command) in [
            (pointer_id, ViewCommand::PreviewHover),
            (paste_id, ViewCommand::InputSelfInsert),
        ] {
            assert_trace_command(&records, id, expected_command);
            assert_eq!(records.iter().filter(|record| matches!(record,
                Record::Command { context, .. } if context.event_id == id)).count(), 1);
            assert_trace_resources(&records, id, ResourceRole::OwnerAtDispatch, &expected, 1);
        }
    }
}

#[test]
fn motion_keeps_unchanged_modelines_echo_and_peer_columns() {
    for source in [false, true] {
        for split in [None, Some(ViewCommand::SplitWindowRight), Some(ViewCommand::SplitWindowBelow)] {
            let fixture = Fixture::new("unchanged-peer-chrome");
            let mut session = cursor_test_session(&fixture, 170, source);
            if let Some(command) = split {
                assert_eq!(session.run_window_command(command), WindowChange::Refit);
            }
            settle_highlighting(&mut session);
            // A stable priority winner deliberately hides changing position
            // notices: these are keys whose visible echo fields do not change.
            stable_echo(&mut session);
            session.frame.echo.pulse = None;
            for _ in 0..3 { publish_checked(&mut session, "warm split chrome"); }
            for command in [ViewCommand::ForwardChar, ViewCommand::BackwardChar,
                            ViewCommand::LineDown, ViewCommand::LineUp] {
                run_cursor_fixture(&mut session, command, None);
                let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
                let mut chrome = vec![draft.layout.rects.modeline, draft.layout.echo];
                chrome.extend(session.frame.display.others.iter().map(|layout| layout.rects.modeline));
                for rect in chrome {
                    assert!(!session.frame.display.canvas.damage().iter().any(|damage|
                        damage.x < rect.x + rect.width && rect.x < damage.x + damage.width
                        && damage.y >= rect.y && damage.y < rect.y + rect.height),
                        "{command:?}: unchanged chrome is neither composed nor staged for diff");
                }
                for layout in &session.frame.display.others {
                    let rect = layout.rects.body;
                    assert!(!session.frame.display.canvas.damage().iter().any(|damage|
                        damage.x < rect.x + rect.width && rect.x < damage.x + damage.width
                        && damage.y >= rect.y && damage.y < rect.y + rect.height),
                        "{command:?}: unchanged peer body never enters staging/diff");
                }
                publish_draft(&mut session, &mut TestOutput::new(), draft);
                frame_present::verify_presented(&mut session, "motion with unchanged peer/chrome").unwrap();
            }
            if split.is_some() {
                session.run_window_command(ViewCommand::OtherWindow);
                settle_highlighting(&mut session);
                publish_checked(&mut session, "focus the previously retained peer");
                session.navigation.window_mut().scroll(3);
                publish_checked(&mut session, "scroll the peer while retaining the former selection");
            }
        }
    }
}

#[test]
fn picker_preview_retention_matches_a_full_repaint_and_scroll() {
    use super::super::{file_picker::FilePicker, preview::{Landing, Target}};
    use crate::event_trace::{self as trace, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::frame_state::tests::picker_preview_retention_matches_a_full_repaint_and_scroll", |_| {}) { return; }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let mut records = Vec::new();
    for source in [false, true] {
        let fixture = Fixture::new("kept-picker-preview");
        let mut session = cursor_test_session(&fixture, 170, source);
        assert_eq!(session.run_window_command(ViewCommand::SplitWindowRight), WindowChange::Refit);
        settle_highlighting(&mut session);
        assert_eq!(session.frame.display.leaves.len(), 2);
        publish_checked(&mut session, "origin before picker");
        let key = session.navigation.key();
        let cause = trace::Context::root(trace::new_event_id());
        let _cause = trace::context_guard(cause);
        session.frame.input.interaction_timing.external(cause.event_id,
            super::super::interaction_statistics::Kind::Key, Instant::now(), false);
        let mut picker = FilePicker::new(&key.0, &[], key.clone());
        let rows = picker.panel_rows(session.frame.display.surface.height);
        picker.preview.set_picker_rows(&mut session.navigation, rows);
        picker.preview.select(Target { key, landing: Landing::Start, text: None,
            preparation: None, search: None }, &mut session.navigation);
        picker.preview.wait_loaded();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while picker.preview.waiting() {
            picker.preview.poll(&mut session.navigation);
            assert!(Instant::now() < deadline, "preview settled");
            std::thread::yield_now();
        }
        session.frame.input.overlay = Overlay::FilePicker(Box::new(picker));
        settle_highlighting(&mut session);
        for _ in 0..3 { publish_checked(&mut session, "warm picker preview"); }
        append_trace(&mut reader, &mut records);
        let preview_id = records.iter().find_map(|record| match record {
            Record::PreviewCause { id, initiating, .. } if *initiating == cause => Some(*id), _ => None,
        }).expect("window preview retains its initiating event");
        let ended = records.iter().find_map(|record| match record {
            Record::EventEnded { id, outcome: trace::Outcome::Presented, ended, .. }
                if *id == preview_id => Some(*ended), _ => None,
        }).expect("window preview completes at its real flush");
        assert!(records.iter().any(|record| matches!(record,
            Record::Presentation { id, at, .. } if *id == cause.event_id && *at == ended)));
        assert_eq!(records.iter().filter(|record| matches!(record,
            Record::EventEnded { id, .. } if *id == preview_id)).count(), 1);
        let draft = frame_present::prepare_owned(&mut session, false, true).unwrap().unwrap();
        let body = draft.layout.rects.body;
        assert!(session.frame.display.canvas.keeps_body());
        assert!(!session.frame.display.canvas.damage().iter().any(|span|
            span.y >= body.y && span.y < body.y + body.height
            && span.x < body.x + body.width && body.x < span.x + span.width));
        publish_draft(&mut session, &mut TestOutput::new(), draft);
        frame_present::verify_presented(&mut session, "unchanged picker preview").unwrap();
        session.navigation.window_mut().scroll(1);
        publish_checked(&mut session, "scrolled picker preview");
        assert_eq!(session.frame.display.others.len(), 1, "preview retains the split peer");
    }
}

#[test]
fn warm_kept_split_motion_allocates_nothing() {
    for source in [false, true] {
        let fixture = Fixture::new("kept-split-allocations");
        let mut session = cursor_test_session(&fixture, 170, source);
        assert_eq!(session.run_window_command(ViewCommand::SplitWindowRight), WindowChange::Refit);
        settle_highlighting(&mut session);
        stable_echo(&mut session);
        let mut output = TestOutput::new();
        let mut step = |session: &mut SessionRuntime, forward| {
            run_cursor_fixture(session, if forward { ViewCommand::ForwardChar } else { ViewCommand::BackwardChar }, None);
            output.bytes.clear();
            let draft = frame_present::prepare_owned(session, false, false).unwrap().unwrap();
            publish_draft(session, &mut output, draft);
        };
        for forward in [true, false, true, false, true, false] { step(&mut session, forward); }
        for forward in [true, false, true, false] {
            let (_, allocations) = crate::alloc_count::count_allocations(|| step(&mut session, forward));
            assert_eq!(allocations, 0, "source={source}: two-window retained motion");
        }
        frame_present::verify_presented(&mut session, "allocation-counted split").unwrap();
    }
}

/// Entry listings bypass draw_windows. A retained document with exactly the
/// listing's layout must clear before drawing and compose the listing once.
#[test]
fn directory_after_a_kept_document_composes_once_and_matches_a_full_repaint() {
    use super::super::entry_view::EntryWindow;
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("directory-one-composition-{width}"));
        let mut session = session(&fixture, width);
        let policy = EntryPolicy::default();
        session.navigation.app.entries = Some(EntryWindow::from_snapshot(
            &DirectorySource { highlighter: highlight_excerpt },
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(DirectorySource { highlighter: highlight_excerpt }.seed(&fixture.root, policy).unwrap()),
            policy,
            None,
        ));
        let layout = session.frame.place_selected_layout(session.navigation.app.frame_layout());
        let mut entries = session.navigation.app.entries.take().unwrap();
        entries.set_registry(session.registry.clone());
        entries.fit(layout);
        while entries.wait_ready() {}
        publish_checked(&mut session, "initial document");
        let buffer = session.frame.display.canvas.positions.buffer;
        // Paint and accept the document using the future directory layout.
        // This prevents a header-policy change from invalidating retention
        // before the entry painter encounters the protected document body.
        for retained in [false, true] {
            let canvas = &mut session.frame.display.canvas;
            let height = canvas.height();
            if retained {
                canvas.begin_retained_frame(width, height, layout, true);
            } else {
                canvas.begin_frame(width, height);
            }
            canvas.positions.buffer = buffer;
            canvas.permit_kept_body(true);
            session.navigation.app.draw_in(canvas, layout).unwrap();
            assert!(!canvas.finish_body_plan());
            assert_eq!(canvas.keeps_body(), retained);
            session.frame.display.presenter.present(&mut TestOutput::new(), canvas).unwrap();
        }
        session.navigation.app.entries = Some(entries);
        // Use the real frame path for the transition and steady-state frames;
        // count compose_once calls before the full oracle can recompose.
        for _ in 0..3 {
            let before = session.frame.display.canvas.composition_passes;
            let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
            assert_eq!(session.frame.display.canvas.composition_passes - before, 1);
            assert!(!session.frame.display.canvas.keeps_body());
            assert!(session.frame.display.canvas.painted_rows().iter().enumerate()
                .all(|(row, painted)| *painted || row == draft.layout.echo.y),
                "directory paints its allocation; unchanged frame echo may remain kept");
            publish_draft(&mut session, &mut TestOutput::new(), draft);
            frame_present::verify_presented(&mut session, "single-composition directory").unwrap();
        }
    }
}

/// C781 counts actual row staging, diff access and commit, rather than
/// terminal output (an unchanged compared row can emit no bytes).
#[test]
#[cfg(debug_assertions)]
fn kept_character_frames_only_stage_compare_and_commit_painted_rows() {
    for source in [false, true] {
        for width in [170, 100, 54] {
            let fixture = Fixture::new(&format!("kept-row-work-{source}-{width}"));
            if !source {
                let path = fixture.path("a.org");
                let text = fs::read_to_string(&path).unwrap()
                    .replace("paragraph", "paragraph e\u{301} ❤\u{fe0f} 界");
                fs::write(path, text).unwrap();
            }
            let mut session = cursor_test_session(&fixture, width, source);
            settle_highlighting(&mut session);
            publish_checked(&mut session, "initial row-work frame");
            if !source {
                assert!((0..session.frame.display.canvas.height())
                    .any(|row| session.frame.display.canvas.has_cluster(row)));
            }
            // Keep three published surfaces in succession: the full oracle
            // must not rebuild the canvas between retained frames.
            for command in [ViewCommand::ForwardChar, ViewCommand::BackwardChar,
                            ViewCommand::ForwardChar] {
                run_cursor_fixture(&mut session, command, None);
                let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
                assert!(session.frame.display.canvas.keeps_body());
                let painted = session.frame.display.canvas.painted_rows()
                    .iter().filter(|row| **row).count();
                assert!(painted < session.frame.display.surface.height / 2);
                publish_draft(&mut session, &mut TestOutput::new(), draft);
                assert_eq!(session.frame.display.presenter.debug_row_work(),
                           (painted, painted, painted), "source={source}, width={width}");
            }
            frame_present::verify_presented(&mut session, "consecutive counted kept frames").unwrap();
        }
    }
}

#[test]
#[cfg(debug_assertions)]
fn persistent_canvas_rejects_resize_theme_resume_failure_and_unpublished_drafts() {
    for change in ["resize", "theme", "resume", "failed flush", "unpublished"] {
        let fixture = Fixture::new(&format!("retained-canvas-{change}"));
        let mut session = session(&fixture, 100);
        publish_checked(&mut session, "initial retained surface");
        assert!(publish_checked(&mut session, "warm retained surface").0);
        match change {
            "resize" => {
                let size = session.lay_out_windows(ScreenSize { width: 54, height: 30 });
                session.navigation.window_mut().fit(size.width, size.height);
            }
            "theme" => { crate::tui::theme::activate_auto_dim("#123456"); }
            "resume" => session.frame.display.presenter.invalidate(),
            "failed flush" => {
                let mut failed = TestOutput::new();
                failed.fail_flush = true;
                assert!(present(&mut session, &mut failed).is_err());
            }
            "unpublished" => {
                run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
                assert!(frame_present::prepare_owned(&mut session, false, false).unwrap().is_some());
            }
            _ => unreachable!(),
        }
        present(&mut session, &mut TestOutput::new()).unwrap();
        assert!(!session.frame.display.canvas.keeps_body(), "{change}");
        let height = session.frame.display.surface.height;
        assert_eq!(session.frame.display.presenter.debug_row_work(),
                   (height, height, height), "{change}");
        frame_present::verify_presented(&mut session, change).unwrap();
        if change == "theme" { faces::activate(&[]); }
    }
}

/// Changes to geometry or covering effects repaint the affected body.
#[test]
fn frames_that_change_more_than_point_paint_every_row() {
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("kept-body-negative-{width}"));
        for source in [false, true] {
            let mut session = cursor_test_session(&fixture, width, source);
            settle_highlighting(&mut session);
            let context = format!("source={source} width={width}");
            publish_checked(&mut session, &context);
            assert!(publish_checked(&mut session, &context).0);

            // The first scroll changes header geometry and repaints the body.
            let mut scrolled = false;
            for _ in 0..40 {
                let top = window_top(&session);
                run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
                let (kept, _) = publish_checked(&mut session, &context);
                if window_top(&session) != top {
                    assert!(!kept, "{context}: the changed header repaints the body");
                    scrolled = true;
                    break;
                }
                assert!(kept, "{context}: point moved within the viewport");
            }
            assert!(scrolled, "{context}: line motion scrolled the window");

            // An overlay draws over the body: neither its frames nor the
            // first frame after it closes keep rows.
            session.frame.input.overlay =
                Overlay::FileInfo(file_info::FileInfo::open(fixture.path("a.org"), None, &crate::document::mode::ORG_MODE));
            assert!(!publish_checked(&mut session, &context).0);
            session.frame.input.overlay = Overlay::None;
            assert!(!publish_checked(&mut session, &context).0);
            assert!(publish_checked(&mut session, &context).0);

            if !source {
                // A hovered link repaints its row, wherever it is.
                session.navigation.app.hovered_link = Some((session.navigation.app.top, 0, 3));
                assert!(!publish_checked(&mut session, &context).0, "{context}: hover");
                assert!(publish_checked(&mut session, &context).0);
                session.navigation.app.hovered_link = None;
                assert!(!publish_checked(&mut session, &context).0, "{context}: unhover");
            }
        }
    }
}

/// C755: warm character motion that keeps the body allocates nothing:
/// dispatch, the kept composition, restoring kept rows and their proofs, and
/// presentation.
#[test]
fn warm_kept_body_character_motion_allocates_nothing() {
    let fixture = Fixture::new("kept-body-alloc");
    for source in [false, true] {
        for width in [100, 54] {
            let mut session = cursor_test_session(&fixture, width, source);
            if let Some(view) = session.navigation.source_view.as_mut() {
                view.wait_until("full source cache", |view| view.is_fully_cached());
            }
            let mut output = TestOutput::new();
            let mut step = |session: &mut SessionRuntime, forward: bool| {
                run_cursor_fixture(
                    session,
                    if forward {
                        ViewCommand::ForwardChar
                    } else {
                        ViewCommand::BackwardChar
                    },
                    None,
                );
                output.bytes.clear();
                let draft = frame_present::prepare_owned(session, false, false)
                    .unwrap()
                    .expect("the frame publishes");
                let kept = session.frame.display.canvas.keeps_body();
                frame_present::publish(
                    PresentFacets {
                        navigation: &mut session.navigation,
                        frame: &mut session.frame,
                        messages: &mut session.messages,
                    },
                    &mut output,
                    draft,
                    None,
                )
                .unwrap();
                kept
            };
            for forward in [true, true, true, false, false, false] {
                step(&mut session, forward);
            }
            let mut allocations = Vec::new();
            for forward in [true, false, true, false, true, false, true, false] {
                let (kept, counted) =
                    crate::alloc_count::count_allocations(|| step(&mut session, forward));
                assert!(kept, "character motion keeps the body (source: {source})");
                allocations.push(counted);
            }
            assert!(
                allocations.iter().all(|count| *count == 0),
                "kept character motion (source: {source}, width {width}): {allocations:?}"
            );
        }
    }
}

#[test]
fn presentation_records_report_kept_character_frames_and_full_repaints() {
    use super::super::interaction_statistics::Kind;
    use crate::event_trace::{EventId, Record};
    let fixture = Fixture::new("presentation-evidence");
    for width in [100, 54] {
        let mut session = cursor_test_session(&fixture, width, false);
        for (index, (code, command)) in [
            (KeyCode::Right, None),
            (KeyCode::Right, Some(ViewCommand::ForwardChar)),
            (KeyCode::Left, Some(ViewCommand::BackwardChar)),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 1 {
                run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
                publish_checked(&mut session, "warm current-line paint");
            }
            let now = Instant::now();
            session.frame.input.interaction_timing.enter(
                InputEvent::with_stamp(
                    Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                    Some(super::super::interaction_input::Stamp {
                        id: index as u64 + 1,
                        started: now,
                        kind: Kind::Key,
                    }),
                ),
                now,
            );
            if let Some(command) = command {
                run_cursor_fixture(&mut session, command, None);
            }
            session
                .frame
                .input
                .interaction_timing
                .settle(Instant::now());
            let (kept, written) = publish_checked(&mut session, "presentation evidence");
            let expected_kept = index != 0;
            assert_eq!(kept, expected_kept);
            if !expected_kept {
                assert!(written.rows > 0);
            }
            std::assert_matches!(session.frame.input.interaction_timing.last_presentation,
                Some(Record::Presentation { id, rows, kept_body_rows, .. })
                if id == EventId(index as u64 + 1)
                    && rows == written.rows as u64 && kept_body_rows == expected_kept,
                "frame evidence: {:?}; expected rows {}, kept {expected_kept}",
                session.frame.input.interaction_timing.last_presentation,
                written.rows
            );
            session
                .frame
                .input
                .interaction_timing
                .complete(Instant::now(), true, false);
        }
    }
}

#[test]
fn a_region_change_reports_a_full_presentation_after_kept_composition() {
    use super::super::interaction_statistics::Kind;
    use crate::event_trace::{EventId, Record};
    let fixture = Fixture::new("presentation-region-change");
    for width in [100, 54] {
        let mut session = cursor_test_session(&fixture, width, false);
        publish_checked(&mut session, "initial frame");
        run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
        publish_checked(&mut session, "warm current-line paint");
        session.frame.input.interaction_timing.external(
            EventId(42),
            Kind::Key,
            Instant::now(),
            false,
        );
        let draft = frame_present::prepare_owned(&mut session, false, false)
            .unwrap()
            .unwrap();
        assert!(session.frame.display.canvas.keeps_body());
        let mut output = TestOutput::new();
        output.region_changed = true;
        frame_present::publish(
            PresentFacets {
                navigation: &mut session.navigation,
                frame: &mut session.frame,
                messages: &mut session.messages,
            },
            &mut output,
            draft,
            None,
        )
        .unwrap();
        let written = session.frame.display.presenter.last_written();
        assert!(written.rows > 0);
        std::assert_matches!(session.frame.input.interaction_timing.last_presentation,
            Some(Record::Presentation { id: EventId(42), rows, kept_body_rows: false, .. })
            if rows == written.rows as u64
        );
    }
}

#[test]
fn tree_header_owner_changes_at_phone_width_and_beside_a_split() {
    for (width, split) in [(54, false), (170, true)] {
        let fixture = Fixture::new("tree-header-owner");
        let mut session = cursor_test_session(&fixture, width, false);
        if split { session.run_window_command(ViewCommand::SplitWindowRight); }
        settle_highlighting(&mut session);
        publish_checked(&mut session, "before tree toggle");
        for _ in 0..4 {
            window::companion_command(session.navigation.selected_view_mut(), ViewCommand::ToggleTree);
            fit_active_view(session.frame.display.requested, &mut session.navigation.app,
                session.navigation.source_view.as_mut(), &mut session.navigation.stage_rx);
            while session.navigation.stage_rx.is_some() {
                preparation::advance_stage(&mut session.navigation.stage_rx, &mut session.navigation.app);
                std::thread::yield_now();
            }
            settle_highlighting(&mut session);
            publish_checked(&mut session, "tree painter ownership toggle");
        }
    }
}

// The encoder positions every painted run with CUP. Count cells and erases,
// not cursor placement or SGR, so a no-write assertion also catches the
// cluster-safe whole-row fallback crossing a retained neighbour.
fn rows_written_in(bytes: &[u8], rect: canvas::Rect, width: usize, height: usize) -> usize {
    use unicode_width::UnicodeWidthChar;
    let text = std::str::from_utf8(bytes).unwrap();
    let mut chars = text.chars().peekable();
    let (mut row, mut column) = (0usize, 0usize);
    let mut rows = std::collections::BTreeSet::new();
    let mut written = |y: usize, from: usize, to: usize| {
        if y >= rect.y && y < rect.y + rect.height
            && from < rect.x + rect.width && rect.x < to {
            rows.insert(y);
        }
    };
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.next().expect("escape introducer") {
                '[' => {
                    let mut parameters = String::new();
                    let command = loop {
                        let next = chars.next().expect("complete CSI");
                        if ('@'..='~').contains(&next) { break next; }
                        parameters.push(next);
                    };
                    match command {
                        'H' | 'f' => {
                            let mut values = parameters.split(';').map(|p|
                                p.parse::<usize>().unwrap_or(1).max(1) - 1);
                            row = values.next().unwrap_or(0);
                            column = values.next().unwrap_or(0);
                        }
                        'K' => written(row, column, width),
                        'J' => { for y in 0..height { written(y, 0, width); } },
                        'm' | 'h' | 'l' => {},
                        other => panic!("unhandled frame CSI {other}"),
                    }
                }
                ']' => loop {
                    match chars.next().expect("complete OSC") {
                        '\x07' => break,
                        '\x1b' => { assert_eq!(chars.next(), Some('\\')); break; },
                        _ => {},
                    }
                },
                other => panic!("unhandled frame escape {other}"),
            }
        } else if !ch.is_control() {
            let cells = ch.width().unwrap_or(0);
            written(row, column, column + cells);
            column += cells;
        }
    }
    rows.len()
}

fn publish_with_untouched_windows(
    session: &mut SessionRuntime,
    untouched: &[(window::WindowId, canvas::Rect)],
    context: &str,
) {
    let before = session.frame.display.canvas.composition_passes;
    let menu_active = session.frame.input.overlay.is_menu();
    let draft = frame_present::prepare_owned(session, false, menu_active).unwrap().unwrap();
    assert_eq!(session.frame.display.canvas.composition_passes - before, 1, "{context}");
    for (_, rect) in untouched {
        assert!(!session.frame.display.canvas.damage().iter().any(|span|
            span.x < rect.x + rect.width && rect.x < span.x + span.width
                && span.y < rect.y + rect.height && rect.y < span.y + span.height),
            "{context}: an unchanged window must not be composed: {rect:?}");
    }
    let mut output = TestOutput::new();
    frame_present::publish(PresentFacets { navigation: &mut session.navigation,
        frame: &mut session.frame, messages: &mut session.messages },
        &mut output, draft, None).unwrap();
    for (_, rect) in untouched {
        assert_eq!(rows_written_in(&output.bytes, *rect,
            session.frame.display.surface.width, session.frame.display.surface.height), 0,
            "{context}: zero terminal rows written in {rect:?}");
    }
    frame_present::verify_presented(session, context).unwrap();
}

#[test]
fn changing_one_windows_tree_and_focus_keeps_unaffected_windows() {
    for source in [false, true] {
        for width in [54, 270] {
            for windows in [2, 3] {
                let fixture = Fixture::new("local-layout-invalidation");
                let mut session = cursor_test_session(&fixture, width, source);
                for _ in 1..windows {
                    session.run_window_command(if width > 100 { ViewCommand::SplitWindowRight }
                        else { ViewCommand::SplitWindowBelow });
                }
                settle_retention_layout(&mut session);
                for _ in 0..3 { publish_checked(&mut session, "warm split layouts"); }
                let selected = session.frame.selection.selected();
                let selected_rect = session.frame.display.leaves.iter()
                    .find(|(id, _)| *id == selected).unwrap().1;
                let mut untouched: Vec<_> = session.frame.display.leaves.iter().copied()
                    .filter(|(id, _)| *id != selected).collect();
                untouched.extend(session.frame.display.dividers.iter().copied()
                    .filter(|rect| rect.x != selected_rect.x + selected_rect.width
                        && rect.x + rect.width != selected_rect.x)
                    .map(|rect| (selected, rect)));
                for command in [ViewCommand::ToggleTree, ViewCommand::HideTree] {
                    window::companion_command(session.navigation.selected_view_mut(), command);
                    settle_retention_layout(&mut session);
                    publish_with_untouched_windows(&mut session, &untouched, "one tree toggled");
                }
                session.run_window_command(ViewCommand::OtherWindow);
                settle_retention_layout(&mut session);
                let new_selected = session.frame.selection.selected();
                let mut untouched: Vec<_> = untouched.into_iter()
                    .filter(|(id, _)| *id != new_selected && *id != selected).collect();
                untouched.extend(session.frame.display.dividers.iter().copied()
                    .map(|rect| (selected, rect)));
                publish_with_untouched_windows(&mut session, &untouched, "focus affects only two owners");
            }
        }
    }
}

#[test]
fn echo_messages_fades_and_prompt_typing_keep_modelines() {
    fn modelines(session: &SessionRuntime) -> Vec<(window::WindowId, canvas::Rect)> {
        std::iter::once(&session.frame.display.presented)
            .chain(session.frame.display.others.iter())
            .map(|layout| (layout.window, layout.rects.modeline)).collect()
    }
    for source in [false, true] {
        for width in [54, 170] {
            let fixture = Fixture::new("echo-keeps-modeline");
            let mut session = cursor_test_session(&fixture, width, source);
            session.run_window_command(ViewCommand::SplitWindowBelow);
            settle_retention_layout(&mut session);
            for _ in 0..3 { publish_checked(&mut session, "warm echo fixture"); }
            let chrome = modelines(&session);
            for message in [Some("first message"), Some("second message"), None] {
                session.frame.echo.notice = message.map(|text| (text.to_owned(), None));
                publish_with_untouched_windows(&mut session, &chrome, "echo message only");
            }
            for label in ["12/340", "13/340"] {
                session.frame.echo.position_notice = Some(position_notice::PositionNotice {
                    label: label.to_owned(), since: Instant::now(),
                    fade: position_notice::NoticeFade::Position,
                });
                publish_with_untouched_windows(&mut session, &chrome, "position notice only");
            }
            session.frame.echo.clear_position_notice();
            // The mtime fade has broad plateaus; avoid racing the full oracle
            // across a position fade's 40 ms phase boundary on a loaded host.
            for milliseconds in [0, 700, 1300, 1900] {
                session.frame.echo.mtime_notice = Some(position_notice::PositionNotice {
                    label: "modified".to_owned(),
                    since: Instant::now() - std::time::Duration::from_millis(milliseconds),
                    fade: position_notice::NoticeFade::Mtime,
                });
                publish_with_untouched_windows(&mut session, &chrome, "notice fade only");
            }
            text_prompt::TextPrompt::open(session.navigation.selected_view_mut());
            session.frame.input.overlay = Overlay::TextPrompt(text_prompt::TextPrompt::new(
                "Fill column:", "80".to_owned(), text_prompt::Purpose::FillColumn));
            settle_retention_layout(&mut session);
            for _ in 0..3 { publish_checked(&mut session, "open minibuffer"); }
            let chrome = modelines(&session);
            for code in [KeyCode::Char('1'), KeyCode::Backspace] {
                let Overlay::TextPrompt(prompt) = &mut session.frame.input.overlay else { unreachable!() };
                prompt.handle(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
                publish_with_untouched_windows(&mut session, &chrome, "minibuffer text only");
            }
        }
    }
}

#[test]
fn modeline_divider_hover_leave_and_drag_end_match_a_full_repaint() {
    let fixture = Fixture::new("modeline-divider-identity");
    let mut session = cursor_test_session(&fixture, 100, false);
    session.run_window_command(ViewCommand::SplitWindowBelow);
    settle_highlighting(&mut session);
    publish_checked(&mut session, "stacked windows");
    let owner = session.frame.display.leaves.iter().min_by_key(|(_, rect)| rect.y).unwrap().0;
    let line = window::MouseTarget::HorizontalLine(owner);
    for (hover, dragging) in [(true, false), (false, false), (true, true), (false, false)] {
        session.frame.input.divider_hover = hover.then_some(line);
        session.frame.input.drag = dragging.then_some(frame_state::FrameDrag::Divider(frame_state::DividerDrag { line, position: None }));
        publish_checked(&mut session, "modeline hover/drag transition");
    }
}

#[test]
fn deleting_then_splitting_a_window_revokes_old_region_layouts() {
    fn check(session: &mut SessionRuntime, context: &str) {
        let before = session.frame.display.canvas.composition_passes;
        present(session, &mut TestOutput::new()).unwrap();
        assert_eq!(session.frame.display.canvas.composition_passes - before, 1,
            "{context}: layout changes skip the doomed partial pass");
        frame_present::verify_presented(session, context).unwrap();
    }
    let fixture = Fixture::new("remove-recreate-regions");
    let mut session = cursor_test_session(&fixture, 170, false);
    session.run_window_command(ViewCommand::SplitWindowBelow);
    settle_highlighting(&mut session);
    check(&mut session, "stacked before removal");
    session.run_window_command(ViewCommand::DeleteWindow);
    check(&mut session, "removed window");
    session.run_window_command(ViewCommand::SplitWindowRight);
    settle_highlighting(&mut session);
    check(&mut session, "recreated beside the survivor");
}

#[test]
fn fold_narrow_and_changing_position_notice_invalidate_only_their_regions() {
    let fixture = Fixture::new("fold-narrow-regions");
    let mut session = cursor_test_session(&fixture, 170, false);
    session.run_window_command(ViewCommand::SplitWindowRight);
    settle_highlighting(&mut session);
    publish_checked(&mut session, "before structural changes");
    session.navigation.app.set_fold(None);
    settle_highlighting(&mut session);
    publish_checked(&mut session, "fold invalidation");
    session.navigation.app.set_fold(None);
    settle_highlighting(&mut session);
    publish_checked(&mut session, "unfold invalidation");
    let startup = crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE,
        &session.navigation.app.source, &fixture.path("a.org"));
    super::super::run_narrowing(&mut session.navigation, &startup, None,
        ViewCommand::NarrowToSubtree, session.frame.display.requested);
    if session.navigation.staging() { land_stage(&mut session); }
    publish_checked(&mut session, "narrowed projection");
    super::super::run_narrowing(&mut session.navigation, &startup, None,
        ViewCommand::Widen, session.frame.display.requested);
    if session.navigation.staging() { land_stage(&mut session); }
    publish_checked(&mut session, "widened projection");
    session.frame.echo.notice = Some(("position one".to_owned(), None));
    session.frame.echo.pulse = None;
    publish_checked(&mut session, "stable position notice");
    session.frame.echo.notice = Some(("position two".to_owned(), None));
    let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
    assert!(session.frame.display.canvas.damage().iter().all(|span|
        span.y == draft.layout.echo.y));
    publish_draft(&mut session, &mut TestOutput::new(), draft);
    assert_eq!(session.frame.display.presenter.last_written().rows, 1);
    frame_present::verify_presented(&mut session, "changed notice row only").unwrap();
}

fn settle_retention_layout(session: &mut SessionRuntime) {
    fit_active_view(session.frame.display.requested, &mut session.navigation.app,
        session.navigation.source_view.as_mut(), &mut session.navigation.stage_rx);
    while let Some(stage) = session.navigation.stage_rx.as_mut() {
        stage.wait_ready();
        preparation::advance_stage(&mut session.navigation.stage_rx, &mut session.navigation.app);
    }
    settle_highlighting(session);
    land_other_window(session);
}

#[test]
#[cfg(debug_assertions)]
fn split_retention_invalidations_match_full_repaint() {
    for source in [false, true] {
        for width in [170, 54] {
            for change in ["theme", "resize", "write failure", "cover/uncover"] {
                let fixture = Fixture::new("split-invalidation-oracles");
                let mut session = cursor_test_session(&fixture, width, source);
                session.run_window_command(if width > 100 { ViewCommand::SplitWindowRight }
                    else { ViewCommand::SplitWindowBelow });
                settle_retention_layout(&mut session);
                publish_checked(&mut session, "initial split invalidation frame");
                publish_checked(&mut session, "warm split invalidation frame");
                let context = format!("{change} source={source} width={width}");
                match change {
                    "theme" => { crate::tui::theme::activate_auto_dim("#123456"); },
                    "resize" => {
                        session.lay_out_windows(ScreenSize { width: 100, height: 32 });
                        settle_retention_layout(&mut session);
                    }
                    "write failure" => {
                        run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
                        let mut output = TestOutput::new();
                        output.fail_flush = true;
                        assert!(present(&mut session, &mut output).is_err());
                    }
                    "cover/uncover" => {
                        session.frame.input.overlay = Overlay::FileInfo(
                            file_info::FileInfo::open(fixture.path("a.org"), None, &crate::document::mode::ORG_MODE));
                        publish_checked(&mut session, "overlay covers a split");
                        session.frame.input.overlay = Overlay::None;
                    }
                    _ => unreachable!(),
                }
                settle_retention_layout(&mut session);
                publish_checked(&mut session, &context);
                publish_checked(&mut session, "retention after invalidation recovery");
                if change == "theme" { faces::activate(&[]); }
            }
        }
    }
}

#[test]
fn split_link_hover_enter_and_leave_match_a_full_repaint() {
    let LinkSplit { mut session, selected, left, row, _fixture, .. } = link_split("retained-link-hover");
    settle_highlighting(&mut session);
    publish_checked(&mut session, "links in split windows");
    let layout = session.frame.display.presented;
    for column in [left, layout.rects.body.x + layout.rects.body.width - 1] {
        let mouse = MouseEvent { kind: MouseEventKind::Moved, column: column as u16,
            row: row as u16, modifiers: KeyModifiers::NONE };
        assert!(super::super::buffer::LinkHover::hover_link(&mut session.navigation.app, mouse, layout,
            window::MouseTarget::Window(selected)));
        publish_checked(&mut session, "link hover transition beside a kept peer");
    }
}

#[test]
fn scrolling_one_window_keeps_another_windows_tree_pane() {
    let fixture = Fixture::new("tree-and-peer-scroll");
    let mut session = cursor_test_session(&fixture, 270, false);
    session.frame.display.presenter = super::super::presenter::ScreenPresenter::new(true);
    session.run_window_command(ViewCommand::SplitWindowRight);
    settle_retention_layout(&mut session);
    window::companion_command(session.navigation.selected_view_mut(), ViewCommand::ToggleTree);
    settle_retention_layout(&mut session);
    publish_checked(&mut session, "tree beside another window");
    assert!(session.frame.display.presented.companion.is_some());
    session.run_window_command(ViewCommand::OtherWindow);
    settle_retention_layout(&mut session);
    for _ in 0..3 { publish_checked(&mut session, "focus the window beside the tree"); }
    let mut stable_layouts = 0;
    for _ in 0..3 {
        let previous_layout = session.frame.display.presented;
        let previous_tree = session.frame.display.others.iter().find_map(|peer| peer.companion).unwrap();
        session.navigation.window_mut().scroll(3);
        let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
        let tree = session.frame.display.others.iter().find_map(|peer| peer.companion).unwrap();
        if previous_tree == tree && previous_layout == draft.layout {
            stable_layouts += 1;
            assert!(!session.frame.display.canvas.damage().iter().any(|span|
                span.x < tree.body.x + tree.body.width && tree.body.x < span.x + span.width
                && span.y >= tree.body.y && span.y < tree.body.y + tree.body.height),
                "stable tree allocation: {tree:?}");
        }
        let mut output = TestOutput::new();
        publish_draft(&mut session, &mut output, draft);
        assert!(!output.bytes.windows(3).any(|bytes| bytes == b"\x1b[M" || bytes == b"\x1b[L"));
        frame_present::verify_presented(&mut session, "scroll beside a kept tree pane").unwrap();
    }
    assert!(stable_layouts > 0, "exercise retained trees after the header transition");
}

fn settled_scroll_session(
    fixture: &Fixture, source: bool, width: usize, capability: bool, output: &mut TestOutput,
) -> SessionRuntime {
    let mut session = cursor_test_session(fixture, width, source);
    session.frame.display.presenter = super::super::presenter::ScreenPresenter::new(capability);
    settle_scroll_session(&mut session, output);
    session
}

fn settle_scroll_session(session: &mut SessionRuntime, output: &mut TestOutput) {
    settle_retention_layout(session);
    session.navigation.window_mut().scroll(10);
    settle_retention_layout(session);
    for _ in 0..3 {
        present(session, output).unwrap();
        frame_present::verify_presented(session, "settled scroll baseline").unwrap();
    }
}

#[test]
fn scrolling_a_stable_body_repaints_only_exposed_and_effect_rows() {
    let mut counts = Vec::new();
    for (source, width) in [(false, 54), (false, 100), (true, 54), (true, 100)] {
        let fixture = Fixture::new("retained-scroll-body");
        let mut session = settled_scroll_session(&fixture, source, width, false, &mut TestOutput::new());
        for delta in [1, 1, -1] {
            let previous_top = cursor_rows(&session).top;
            session.navigation.window_mut().scroll(delta);
            assert_eq!(cursor_rows(&session).top, previous_top + delta);
            let draft = frame_present::prepare_owned(&mut session, false, false)
                .unwrap().unwrap();
            let body = draft.layout.rects.body;
            let painted = session.frame.display.canvas.painted_rows();
            let count = (body.y..body.y + body.height)
                .filter(|&row| painted[row]).count();
            publish_draft(&mut session, &mut TestOutput::new(), draft);
            frame_present::verify_presented(&mut session, "retained scroll body").unwrap();
            counts.push((source, width, delta, count));
        }
        session.navigation.window_mut().scroll(1);
        let mut failed = TestOutput::new();
        failed.fail_flush = true;
        assert!(present(&mut session, &mut failed).is_err());
        assert!(session.frame.display.canvas.keeps_body(), "the failed frame shifted rows");
        present(&mut session, &mut TestOutput::new()).unwrap();
        assert!(!session.frame.display.canvas.keeps_body(), "failure forces a full repaint");
        frame_present::verify_presented(&mut session, "recovered shifted scroll").unwrap();
    }
    assert!(counts.iter().all(|(_, _, _, count)| *count <= 4), "{counts:?}");
}

#[test]
fn retained_scroll_emits_bounded_terminal_movement() {
    for width in [100, 54] {
        let fixture = Fixture::new("terminal-scroll-region");
        let mut sessions = [
            settled_scroll_session(&fixture, true, width, true, &mut TestOutput::new()),
            settled_scroll_session(&fixture, true, width, false, &mut TestOutput::new()),
        ];
        for delta in [1, -1] {
            let mut sizes = [0; 2];
            for (index, session) in sessions.iter_mut().enumerate() {
                session.navigation.window_mut().scroll(delta);
                let draft = frame_present::prepare_owned(session, false, false).unwrap().unwrap();
                assert!(session.frame.display.canvas.body_shifted());
                let mut output = TestOutput::new();
                publish_draft(session, &mut output, draft);
                frame_present::verify_presented(session, "terminal scroll").unwrap();
                let movement = if delta > 0 { b"\x1b[M" } else { b"\x1b[L" };
                assert_eq!(output.bytes.windows(3).any(|bytes| bytes == movement), index == 0);
                sizes[index] = output.bytes.len();
            }
            assert!(sizes[0] < sizes[1], "width {width}, delta {delta}: {sizes:?}");
        }
    }
}

#[test]
fn ineligible_terminal_scrolls_use_row_writes() {
    for change in ["inline", "resize", "cover", "stale witness"] {
        let fixture = Fixture::new("ineligible-terminal-scroll");
        let mut output = TestOutput::new();
        output.inline = change == "inline";
        let mut session = settled_scroll_session(&fixture, false, 54, true, &mut output);
        session.navigation.window_mut().scroll(1);
        match change {
            "inline" => {},
            "resize" => {
                session.lay_out_windows(ScreenSize { width: 100, height: 30 });
                settle_retention_layout(&mut session);
            }
            "cover" => session.frame.input.overlay = Overlay::FileInfo(
                file_info::FileInfo::open(fixture.path("a.org"), None, &crate::document::mode::ORG_MODE)),
            "stale witness" => session.frame.display.canvas.positions.failed(),
            _ => unreachable!(),
        }
        output.bytes.clear();
        present(&mut session, &mut output).unwrap();
        if change == "inline" { assert!(session.frame.display.canvas.body_shifted()); }
        assert!(!output.bytes.windows(3).any(|bytes| bytes == b"\x1b[M" || bytes == b"\x1b[L"), "{change}");
        frame_present::verify_presented(&mut session, change).unwrap();
    }
}

#[test]
fn terminal_scroll_write_failure_repaints_before_returning() {
    let fixture = Fixture::new("terminal-scroll-recovery");
    let setup = || {
        let mut session = settled_scroll_session(&fixture, false, 54, true, &mut TestOutput::new());
        session.navigation.window_mut().scroll(1);
        session
    };
    let mut reference = setup();
    let mut complete = TestOutput::new();
    present(&mut reference, &mut complete).unwrap();
    assert!(complete.bytes.windows(3).any(|bytes| bytes == b"\x1b[M"));
    for cut in 0..=complete.bytes.len() {
        let mut session = setup();
        let mut output = TestOutput::new();
        output.fail_at = (cut < complete.bytes.len()).then_some(cut);
        output.fail_flush_once = cut == complete.bytes.len();
        assert!(present(&mut session, &mut output).is_err(), "cut {cut}");
        assert!(session.frame.display.presenter.presented_serial().is_none());
        let reset = b"\x18\x1b\\\x1b[r\x1b[?6l";
        assert!(output.bytes[cut..].starts_with(reset), "cut {cut}");
        assert!(session.frame.display.presenter.last_written().rows >= 30);
        present(&mut session, &mut TestOutput::new()).unwrap();
        frame_present::verify_presented(&mut session, "recovered terminal scroll").unwrap();
    }
}

#[test]
fn failed_scroll_recovery_resets_before_retrying() {
    let fixture = Fixture::new("failed-scroll-recovery");
    let mut baseline = TestOutput::new();
    let mut session = settled_scroll_session(&fixture, false, 54, true, &mut baseline);
    session.navigation.window_mut().scroll(1);
    let mut probe = TestOutput::new();
    let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
    publish_draft(&mut session, &mut probe, draft);
    assert!(probe.bytes.windows(3).any(|bytes| bytes == b"\x1b[M"));
    let margins_end = probe.bytes.windows(1).position(|byte| byte == b"r").unwrap() + 1;

    let mut failed_baseline = TestOutput::new();
    let mut session = settled_scroll_session(&fixture, false, 54, true, &mut failed_baseline);
    session.navigation.window_mut().scroll(1);
    let mut output = TestOutput::new();
    output.fail_at = Some(margins_end);
    output.fail_persist = true;
    assert!(present(&mut session, &mut output).is_err());
    assert!(session.frame.display.presenter.presented_serial().is_none());
    let partial = output.bytes.clone();
    let mut retry = TestOutput::new();
    retry.fail_at = Some(3);
    retry.fail_persist = true;
    assert!(present(&mut session, &mut retry).is_err());
    assert!(session.frame.display.presenter.presented_serial().is_none());
    assert_eq!(retry.bytes, b"\x18\x1b\\");
    output = TestOutput::new();
    present(&mut session, &mut output).unwrap();
    assert!(output.bytes.starts_with(b"\x18\x1b\\\x1b[r\x1b[?6l"));
    frame_present::verify_presented(&mut session, "retry after failed recovery").unwrap();
    if std::env::var_os("PERE_RECOVERY_REPLAY").is_some() {
        let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let expected = [baseline.bytes.as_slice(), probe.bytes.as_slice()].concat();
        let actual = [failed_baseline.bytes.as_slice(), partial.as_slice(), retry.bytes.as_slice(),
            output.bytes.as_slice()].concat();
        println!("RECOVERY_REPLAY {} {}", hex(&expected), hex(&actual));
    }
}

#[test]
fn scrolling_retains_source_link_hit_geometry() {
    use super::super::window::WindowPaint;
    let fixture = Fixture::new("shifted-source-links");
    let path = fixture.path("links.rs");
    let source: String = (0..80)
        .map(|row| format!("// [[https://example.test/{row}][link {row}]]\n"))
        .collect();
    fs::write(&path, source).unwrap();
    let mut session = rust_session_from_path(&fixture, 100, path);
    settle_scroll_session(&mut session, &mut TestOutput::new());
    let layout = session.frame.display.presented;
    let hits = session.navigation.source_view.as_mut().unwrap()
        .retained_link_hits().unwrap().clone();
    let original = hits.iter().find(|hit| hit.row == layout.rects.body.y + 8)
        .expect("a retained interior link").clone();
    session.navigation.window_mut().scroll(1);
    let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
    let hits = session.navigation.source_view.as_mut().unwrap().retained_link_hits().unwrap();
    assert!(hits.iter().any(|hit| hit.target == original.target && hit.row + 1 == original.row
        && hit.start == original.start && hit.end == original.end));
    publish_draft(&mut session, &mut TestOutput::new(), draft);
    frame_present::verify_presented(&mut session, "scrolled source links").unwrap();
    let mut scratch = Box::<frame_present::FrameScratch>::default();
    let mut output = TestOutput::new();
    let mut step = |session: &mut SessionRuntime, delta| {
        session.navigation.window_mut().scroll(delta);
        let draft = frame_present::prepare(session, false, false, scratch.as_mut())
            .unwrap().expect("the linked scroll publishes");
        assert!(session.frame.display.canvas.body_shifted(), "the linked scroll reuses rows");
        frame_present::publish(
            PresentFacets { navigation: &mut session.navigation, frame: &mut session.frame,
                messages: &mut session.messages },
            &mut output, draft, None,
        ).unwrap();
        output.bytes.clear();
    };
    for delta in [-1, 1, -1, 1, -1, 1] { step(&mut session, delta); }
    let mut allocations = [0; 4];
    for (count, delta) in allocations.iter_mut().zip([-1, 1, -1, 1]) {
        *count = crate::alloc_count::count_allocations(|| step(&mut session, delta)).1;
    }
    assert!(allocations.iter().all(|&count| count <= 2),
        "warm linked scroll target-clone ceiling: {allocations:?}");
    frame_present::verify_presented(&mut session, "warm bidirectional linked scroll").unwrap();
}


#[test]
fn hover_title_publication_changes_only_echo_and_matches_a_full_repaint() {
    use super::super::{buffer::LinkHover, hover_title};
    for width in [100, 54] {
        for split in [false, true] {
            let fixture = Fixture::new(&format!("hover-title-{width}-{split}"));
            fs::write(fixture.path("a.org"), "* Hover\nSee [[file:b.org][target label]].\n").unwrap();
            fs::write(fixture.path("b.org"), "#+title: The target title\n* Target\n").unwrap();
            let mut session = session(&fixture, width);
            if split { session.run_window_command(ViewCommand::SplitWindowBelow); refit(&mut session); }
            publish_checked(&mut session, "initial hover title fixture");
            let at = (0..28).find_map(|row| {
                let text = session.frame.display.canvas.row_text(row);
                text.find("target label").map(|column| (column, row))
            }).unwrap();
            let layout = session.frame.display.presented;
            session.navigation.app.hover_link(MouseEvent {
                kind: MouseEventKind::Moved, column: at.0 as u16, row: at.1 as u16,
                modifiers: KeyModifiers::NONE,
            }, layout, window::MouseTarget::Window(layout.window));
            let target = hover_title::target(&session.navigation, &session.frame).unwrap();
            session.frame.hover_title.prepare_publication(target);
            publish_checked(&mut session, "target remains visible before title publication");
            assert!(session.frame.display.canvas.row_text(29).contains("file:b.org"));
            session.frame.hover_title.wait_ready();
            let target = hover_title::target(&session.navigation, &session.frame).unwrap();
            assert!(session.frame.hover_title.poll(Some(target)));
            let (kept, written) = publish_checked(&mut session, "hover title echo-only publication");
            assert!(kept);
            assert_eq!(written.rows, 1, "only the echo row changes");
            let echo = session.frame.display.canvas.row_text(29);
            assert!(echo.contains("file:b.org"));
            assert!(echo.contains("The target title"));
            let column = visible_width(&echo[..echo.find("The target title").unwrap()]);
            let target_column = echo.find("file:b.org").unwrap();
            let title_face = session.frame.display.canvas.palette.rgb(crate::faces::LINK_TARGET_TITLE.fg.unwrap());
            let cells = session.frame.display.canvas.surface().cells();
            assert_eq!(cells[29 * width + column].fg, title_face);
            assert_ne!(cells[29 * width + column].fg, cells[29 * width + target_column].fg);
            session.frame.echo.notice = Some(("higher priority notice".to_owned(), None));
            publish_checked(&mut session, "hover title preserves notice priority");
            assert!(session.frame.display.canvas.row_text(29).contains("higher priority notice"));
        }
    }
}

#[test]
fn no_hover_turns_and_frames_do_not_probe_or_poll_title_metadata() {
    for width in [100, 54] {
        let fixture = Fixture::new(&format!("idle-hover-title-{width}"));
        let mut session = session(&fixture, width);
        publish_checked(&mut session, "idle title fixture");
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 { assert!(!session.poll_hover_title()); }
        });
        assert_eq!(allocations, 0);
        for command in [ViewCommand::ForwardChar, ViewCommand::BackwardChar,
                        ViewCommand::LineDown, ViewCommand::LineUp] {
            run_cursor_fixture(&mut session, command, None);
            assert!(!session.poll_hover_title());
            publish_checked(&mut session, "plain motion has no title metadata work");
        }
        assert_eq!(session.frame.hover_title.probes.get(), 0);
        assert_eq!(session.frame.hover_title.polls, 0);
        session.pointer_at(MouseEvent { kind: MouseEventKind::Moved, column: 0, row: 0,
                                       modifiers: KeyModifiers::NONE });
        assert!(session.frame.hover_title.needs_poll());
        assert!(!session.poll_hover_title());
        assert!(!session.frame.hover_title.needs_poll());
        let probes = session.frame.hover_title.probes.get();
        let polls = session.frame.hover_title.polls;
        assert_eq!((probes, polls), (1, 1), "an input miss reconciles once");
        for _ in 0..32 { assert!(!session.poll_hover_title()); }
        publish_checked(&mut session, "idle again after a pointer miss");
        assert_eq!(session.frame.hover_title.probes.get(), probes);
        assert_eq!(session.frame.hover_title.polls, polls);
    }
}

#[test]
fn pointer_input_admits_a_title_and_hover_end_retires_its_activity() {
    use super::super::buffer::LinkHover;
    let fixture = Fixture::new("hover-title-activity");
    fs::write(fixture.path("a.org"), "* Hover\nSee [[file:b.org][target label]].\n").unwrap();
    fs::write(fixture.path("b.org"), "#+title: Activity title\n").unwrap();
    let mut session = session(&fixture, 100);
    publish_checked(&mut session, "title activity fixture");
    let (column, row) = (0..28).find_map(|row| {
        session.frame.display.canvas.row_text(row).find("target label").map(|column| (column, row))
    }).unwrap();
    let mouse = MouseEvent { kind: MouseEventKind::Moved, column: column as u16,
                             row: row as u16, modifiers: KeyModifiers::NONE };
    session.pointer_at(mouse);
    let layout = session.frame.display.presented;
    session.navigation.app.hover_link(mouse, layout, window::MouseTarget::Window(layout.window));
    session.poll_hover_title();
    assert!(session.frame.hover_title.needs_poll());
    session.frame.hover_title.wait_ready();
    session.poll_hover_title();
    publish_checked(&mut session, "title admitted from real pointer routing");
    assert!(session.frame.display.canvas.row_text(29).contains("Activity title"));
    // Reflow and focus can clear a hover without another mouse event.
    session.navigation.app.clear_link_hover();
    session.poll_hover_title();
    assert!(!session.frame.hover_title.needs_poll());
    let before = (session.frame.hover_title.probes.get(), session.frame.hover_title.polls);
    for _ in 0..32 { assert!(!session.poll_hover_title()); }
    publish_checked(&mut session, "hover ended without a new pointer event");
    assert_eq!((session.frame.hover_title.probes.get(), session.frame.hover_title.polls), before);
    // A prepared-link completion can restore this hover after the original
    // mouse event has finished. It requests one new reconciliation.
    session.navigation.app.hover_link(mouse, layout, window::MouseTarget::Window(layout.window));
    session.frame.hover_title.request_reconcile();
    session.poll_hover_title();
    session.frame.hover_title.wait_ready();
    session.poll_hover_title();
    publish_checked(&mut session, "hover restored by a prepared-link completion");
    assert!(session.frame.display.canvas.row_text(29).contains("Activity title"));
}

fn append_trace(reader: &mut crate::event_trace::Reader, records: &mut Vec<crate::event_trace::Record>) {
    crate::event_trace::flush();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
}

#[test]
fn entry_host_flushes_before_a_gated_preview_and_failed_flush_keeps_it_unproved() {
    use super::super::{entry_view::{self, EntryWindow}};
    use crate::event_trace::{self as trace, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::frame_state::tests::entry_host_flushes_before_a_gated_preview_and_failed_flush_keeps_it_unproved", |_| {}) { return; }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let mut records = Vec::new();
    for (width, retained) in [(100, false), (100, true), (54, false), (54, true)] {
        let fixture = Fixture::new("gated-entry-publication");
        let mut session = session(&fixture, width);
        let cause = trace::Context::root(trace::new_event_id());
        let _cause = trace::context_guard(cause);
        let _command = trace::command_guard(Some(trace::CommandIdentity {
            namespace: &["core"], mode: None, name: "minibuffer-self-insert",
        }));
        session.frame.input.interaction_timing.external(cause.event_id,
            super::super::interaction_statistics::Kind::Key, Instant::now(), false);
        settle_highlighting(&mut session);
        std::fs::create_dir_all(fixture.root.join("gated-dir")).unwrap();
        std::fs::write(fixture.root.join("gated-dir/complete.org"), "* Complete").unwrap();
        let (source, gate) = entry_view::gated_source_for_test(&DirectorySource { highlighter: highlight_excerpt });
        let policy = EntryPolicy::default();
        let snapshot = source.load(&fixture.root, policy, &crate::worker::WorkerPermit::for_test()).unwrap();
        let mut entries = EntryWindow::from_snapshot(source,
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(snapshot), policy, None);
        let layout = session.frame.place_selected_layout(session.navigation.app.frame_layout());
        entries.set_registry(session.registry.clone());
        entries.fit(layout);
        while entries.wait_ready() {}
        entries.command_text(super::super::keymap::Command::InputSelfInsert, "a.org");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !entries.acceptance_ready() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(entries.selected_target().unwrap().0, fixture.path("a.org"));
        entries.preview_for_test().settle_for_test();
        assert_eq!(entries.preview_for_test().displayed_target().unwrap().key.0, fixture.path("a.org"));
        if !retained { entries.preview_for_test().clear(); }
        entries.named_command(super::super::keymap::Command::InputKillAll);
        entries.command_text(super::super::keymap::Command::InputSelfInsert, "gated-dir");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !entries.acceptance_ready() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(entries.selected_target().unwrap().0, fixture.path("gated-dir"));
        assert!(!gate.load(std::sync::atomic::Ordering::Acquire));
        assert!(entries.preview_for_test().waiting());
        let preview_id = entries.preview_for_test().timing_context_for_test().unwrap().event_id;
        assert_eq!(entries.preview_for_test().displayed_target().map(|target| &target.key.0),
                   retained.then_some(&fixture.path("a.org")));
        session.navigation.app.entries = Some(entries);
        assert!(!session.navigation.window().geometry_pending());
        assert!(!super::super::interaction_readiness::pending(&session));
        let draft = frame_present::prepare_owned(&mut session, false, false).unwrap()
            .expect("a gated preview cannot prevent the host draft");
        let mut output = TestOutput::new();
        output.fail_flush = true;
        assert!(frame_present::publish(PresentFacets { navigation: &mut session.navigation,
            frame: &mut session.frame, messages: &mut session.messages }, &mut output, draft, None).is_err());
        let preview = session.navigation.app.entries.as_mut().unwrap().preview_for_test();
        assert!(preview.painted_owner().is_none());
        assert_eq!(preview.frame_layout().is_some(), retained);
        assert!(!preview.committed_selection(None));
        publish_checked(&mut session, "host frame before preview completion");
        assert!(session.frame.display.canvas.row_text(29).contains("Search: gated-dir"));
        let serial = session.frame.display.presenter.presented_serial();
        let preview = session.navigation.app.entries.as_mut().unwrap().preview_for_test();
        assert!(preview.waiting());
        assert_eq!(preview.painted_owner().is_some(), retained);
        assert!(!preview.committed_selection(serial), "old provider cannot prove the selected directory");
        gate.store(true, std::sync::atomic::Ordering::Release);
        preview.settle_for_test();
        // A ready staged body whose output fails must not be credited by a
        // subsequent successful frame covering its host.
        let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
        output.fail_flush = true;
        assert!(frame_present::publish(PresentFacets { navigation: &mut session.navigation,
            frame: &mut session.frame, messages: &mut session.messages }, &mut output, draft, None).is_err());
        assert!(session.navigation.app.entries.as_mut().unwrap().preview_for_test().painted_owner().is_none());
        let key = session.navigation.key();
        session.frame.input.overlay = Overlay::FilePicker(Box::new(
            super::super::file_picker::FilePicker::new(&key.0, &[], key.clone())));
        publish_checked(&mut session, "covered preview after failed output");
        append_trace(&mut reader, &mut records);
        assert!(!records.iter().any(|record| matches!(record,
            Record::EventEnded { id, .. } if *id == preview_id)),
            "failed and covered frames cannot complete a ready request");
        session.frame.input.overlay = Overlay::None;
        publish_checked(&mut session, "complete selected preview");
        let serial = session.frame.display.presenter.presented_serial();
        let preview = session.navigation.app.entries.as_mut().unwrap().preview_for_test();
        assert_eq!(preview.displayed_target().unwrap().key.0, source.buffer_path(&fixture.path("gated-dir")));
        assert!(preview.painted_owner().is_some());
        assert!(preview.committed_selection(serial));
        append_trace(&mut reader, &mut records);
        let ended = records.iter().find_map(|record| match record {
            Record::EventEnded { id, outcome: trace::Outcome::Presented, ended, .. }
                if *id == preview_id => Some(*ended), _ => None,
        }).expect("the selected preview completes at the actual flush");
        assert!(records.iter().any(|record| matches!(record,
            Record::Presentation { id, serial: actual, at, .. }
            if *id == cause.event_id && Some(*actual) == serial && *at == ended)));
    }
}


fn entry_with_prefetched_neighbour(name: &str, width: usize, selected: &str) -> (Fixture, SessionRuntime, std::sync::Arc<std::sync::Mutex<Instant>>) {
    let fixture = Fixture::new(name);
    fs::write(fixture.path("c.org"), "* Gamma\nGamma neighbour body\n").unwrap();
    let mut runtime = entry_session(&fixture, width);
    let entries = runtime.navigation.app.entries.as_mut().unwrap();
    let clock = entries.preview_for_test().clock_for_test();
    // Cross the left neighbour with the ordinary loader held, so a later
    // left-side hit must come from speculation, not a previous selection.
    let initial_load = entries.preview_for_test().gate_requests_for_test();
    for _ in 0..if selected == "b.org" { 2 } else { 1 } {
        entries.named_command(super::super::keymap::Command::MenuNext);
    }
    initial_load.0.store(true, std::sync::atomic::Ordering::Release);
    while entries.wait_ready() {}
    entries.preview_for_test().settle_for_test();
    assert_eq!(entries.selected_target().unwrap().0, fixture.path(selected));
    publish_checked(&mut runtime, "selected entry before neighbour preparation");
    // Each successful host presentation admits at most one side.
    for _ in 0..2 {
        runtime.navigation.after_entry_present(runtime.frame.display.requested);
        runtime.navigation.app.entries.as_mut().unwrap().preview_for_test().settle_prefetch_for_test();
    }
    (fixture, runtime, clock)
}

#[test]
fn no_entry_post_present_skips_origin_checks_and_allocations() {
    let fixture = Fixture::new("no-entry-admission");
    let mut session = session(&fixture, 100);
    session.navigation.entry_origin_checks.set(0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            super::super::reconcile_entry_hosts(&mut session);
            super::super::after_entry_present(&mut session);
        }
    });
    assert_eq!(session.navigation.entry_origin_checks.get(), 0);
    assert_eq!(allocations, 0);
}

fn zoxide_fixture_menu(fixture: &Fixture, session: &SessionRuntime) -> Box<super::super::zoxide::Menu> {
    let mut menu = super::super::zoxide::Menu::new(crate::test_fixtures::CATALOG.launcher(), fixture.root.clone(), session.navigation.key(),
        session.navigation.selected_window_ref(), None, session.frame.display.surface, String::new());
    menu.capture_origin(&session.navigation);
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while !menu.entries_mut().acceptance_ready() {
        menu.poll();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    menu.entries_mut().preview_for_test().settle_for_test();
    Box::new(menu)
}

#[test]
fn accepted_surface_tracks_entry_and_full_cover_providers() {
    let fixture = Fixture::new("accepted-surface-provider");
    for width in [100, 54] {
        let mut entry = entry_session(&fixture, width);
        let mut output = TestOutput::new();
        assert!(!entry.accepted_windows_ready());
        present(&mut entry, &mut output).unwrap();
        assert!(entry.accepted_windows_ready(), "entry @{width}");
        entry.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
            &entry.frame.input.keymap, entry.navigation.major_mode(),
        ));
        assert!(super::Turn::Redraw.apply(&mut entry.frame.display.redraw).is_none());
        publish_checked(&mut entry, "palette covering entry");
        assert!(entry.accepted_windows_ready(), "palette covering entry @{width}");
        entry.frame.input.overlay = Overlay::None;
        assert!(super::Turn::Redraw.apply(&mut entry.frame.display.redraw).is_none());
        present(&mut entry, &mut output).unwrap();
        let action = entry.navigation.app.entries.as_mut().unwrap().named_command(ViewCommand::MenuNext);
        assert!(matches!(action, entry_view::Action::Handled));
        assert!(super::Turn::Redraw.apply(&mut entry.frame.display.redraw).is_none());
        assert!(!entry.accepted_windows_ready(), "changed entry projection @{width}");
        present(&mut entry, &mut output).unwrap();
        assert!(entry.accepted_windows_ready());

        let mut file_session = session(&fixture, width);
        let mut output = TestOutput::new();
        present(&mut file_session, &mut output).unwrap();
        file_session.frame.input.overlay = Overlay::FileInfo(file_info::FileInfo::open(fixture.path("a.org"), None, &crate::document::mode::ORG_MODE));
        assert!(super::Turn::Redraw.apply(&mut file_session.frame.display.redraw).is_none());
        assert!(!file_session.accepted_windows_ready());
        present(&mut file_session, &mut output).unwrap();
        assert!(file_session.accepted_windows_ready(), "file info @{width}");
        let Overlay::FileInfo(info) = &mut file_session.frame.input.overlay else { unreachable!() };
        let input = Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        std::assert_matches!(info.handle(&input), file_info::Action::Skin(_));
        assert!(super::Turn::Redraw.apply(&mut file_session.frame.display.redraw).is_none());
        assert!(!file_session.accepted_windows_ready(), "stale file info @{width}");
        present(&mut file_session, &mut output).unwrap();
        assert!(file_session.accepted_windows_ready());
        file_session.navigation.app.buffer.shared_state().set_fill_column(Some(37));
        assert!(!file_session.accepted_windows_ready(), "covered stale shared state @{width}");

        let mut session = session(&fixture, width);
        let mut output = TestOutput::new();
        present(&mut session, &mut output).unwrap();
        session.frame.input.overlay = Overlay::Zoxide(zoxide_fixture_menu(&fixture, &session));
        assert!(super::Turn::Redraw.apply(&mut session.frame.display.redraw).is_none());
        assert!(!session.accepted_windows_ready());
        present(&mut session, &mut output).unwrap();
        assert!(session.accepted_windows_ready(), "zoxide @{width}");
        session.navigation.app.buffer.shared_state().set_fill_column(Some(37));
        assert!(!session.accepted_windows_ready(), "zoxide retains shared freshness @{width}");
    }
}

#[test]
fn covered_selected_image_does_not_restore_input_authority() {
    let fixture = Fixture::new("covered-image-witness");
    for width in [100, 54] {
        let mut runtime = session(&fixture, width);
        publish_checked(&mut runtime, "uncovered selected image");
        runtime.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
            &runtime.frame.input.keymap, &crate::document::mode::ORG_MODE,
        ));
        publish_checked(&mut runtime, "covered selected image");
        let layout = runtime.frame.display.presented;
        let witness = runtime.navigation.position_witness(layout).unwrap();
        assert!(runtime.frame.display.canvas.positions.image_current(&witness, runtime.frame.display.redraw.generation()));
        assert!(!runtime.link_witness_current(layout), "cover must not grant input authority");
        assert!(super::super::interaction_readiness::frame_complete(&runtime, false));
        runtime.frame.display.redraw.request();
        assert!(!super::super::interaction_readiness::frame_complete(&runtime, false),
                "a requested repaint must be presented");
        publish_checked(&mut runtime, "covered repaint");
        assert!(super::super::interaction_readiness::frame_complete(&runtime, false));
        runtime.navigation.app.top += 1;
        assert!(!super::super::interaction_readiness::frame_complete(&runtime, false),
                "unpresented viewport must not satisfy the image witness");
        runtime.navigation.app.top -= 1;
        assert!(super::super::interaction_readiness::frame_complete(&runtime, false));
        let draft = frame_present::prepare_owned(&mut runtime, false, true).unwrap().unwrap();
        let mut failed = TestOutput::new();
        failed.fail_flush = true;
        assert!(frame_present::publish(
            PresentFacets { navigation: &mut runtime.navigation, frame: &mut runtime.frame,
                            messages: &mut runtime.messages },
            &mut failed, draft, None,
        ).is_err());
        assert!(!runtime.frame.display.canvas.positions.image_current(&witness, runtime.frame.display.redraw.generation()));
    }
}

fn zoxide_fixture_gated_neighbour(
    fixture: &Fixture,
    session: &mut SessionRuntime,
    case: &str,
) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    session.frame.input.overlay = Overlay::Zoxide(zoxide_fixture_menu(fixture, session));
    publish_checked(session, "zoxide before gated neighbour");
    let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
    let gate = menu.entries_mut().preview_for_test().gate_prefetch_for_test();
    super::super::after_entry_present(session);
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while !gate.1.load(std::sync::atomic::Ordering::Acquire) {
        assert!(Instant::now() < deadline, "{case}: neighbour did not start");
        std::thread::yield_now();
    }
    gate
}

#[test]
fn presented_zoxide_admits_and_paints_a_prefetched_neighbour() {
    use super::super::{keymap::Command, zoxide};
    use std::sync::atomic::Ordering;
    if !crate::test_fixtures::run_isolated(
        "tui::frame_state::tests::presented_zoxide_admits_and_paints_a_prefetched_neighbour",
        |_| {},
    ) { return; }
    let fixture = Fixture::new("zoxide-prefetched-frame");
    for name in ["choice-one", "choice-two"] {
        fs::create_dir_all(fixture.path(name)).unwrap();
        fs::write(fixture.path(&format!("{name}/{name}-marker.org")), "* Marker\n").unwrap();
    }
    fs::create_dir_all(fixture.path("zoxide")).unwrap();
    fs::write(fixture.path("zoxide/db.txt"), format!("0\t1\t{}\n0\t1\t{}\n",
        fixture.path("choice-one").display(), fixture.path("choice-two").display())).unwrap();
    zoxide::capture_startup_settings(std::sync::Arc::new(zoxide::Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| fixture.path("zoxide").into_os_string()),
        Some(fixture.root.clone()),
    )));
    for width in [100, 54] {
        let mut session = session(&fixture, width);
        session.navigation.entry_prefetch = super::super::entry_view::speculative::SpeculativeOpen::new(true);
        session.frame.input.overlay = Overlay::Zoxide(zoxide_fixture_menu(&fixture, &session));
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(!menu.entries_mut().preview_for_test().prefetch_pending());
        let draft = frame_present::prepare_owned(&mut session, false, true).unwrap().unwrap();
        let mut failed = TestOutput::new();
        failed.fail_flush = true;
        assert!(frame_present::publish(PresentFacets { navigation: &mut session.navigation,
            frame: &mut session.frame, messages: &mut session.messages }, &mut failed, draft, None).is_err());
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(!menu.entries_mut().preview_for_test().prefetch_pending());
        publish_checked(&mut session, "zoxide host before neighbour admission");
        super::super::after_entry_present(&mut session);
        assert!(!session.navigation.entry_prefetch.has_ticket_for_test(), "zoxide directory preparation is ineligible");
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(menu.entries_mut().preview_for_test().prefetch_pending(), "presented menu admits neighbour");
        menu.entries_mut().preview_for_test().settle_prefetch_for_test();
        super::super::after_entry_present(&mut session);
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        menu.entries_mut().preview_for_test().settle_prefetch_for_test();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 { super::super::after_entry_present(&mut session); }
        });
        assert_eq!(allocations, 0, "exhausted overlay admission");
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(!menu.entries_mut().preview_for_test().prefetch_pending());
        let gate = menu.entries_mut().preview_for_test().gate_requests_for_test();
        menu.entries_mut().named_command(Command::MenuNext);
        assert!(!gate.1.load(Ordering::Acquire), "neighbour uses the prepared provider");
        publish_checked(&mut session, "prefetched zoxide selection");
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(!menu.entries_mut().preview_for_test().foreground_pending_for_test());
        assert!((0..29).any(|row| session.frame.display.canvas.row_text(row).contains("choice-two-marker")));
    }

    for transition in ["origin", "focus", "closed", "cancel"] {
        let mut session = session(&fixture, 100);
        assert_eq!(session.run_window_command(ViewCommand::SplitWindowRight), WindowChange::Refit);
        refit(&mut session);
        let first = session.frame.selection.selected();
        let second = session.frame.selection.windows().next(first).unwrap();
        let gate = zoxide_fixture_gated_neighbour(&fixture, &mut session, transition);
        match transition {
            "origin" => show(&mut session, &fixture, "b.org"),
            "focus" => assert!(session.select_window(second)),
            "closed" => assert!(session.delete_selected_window(false)),
            "cancel" => {
                session.frame.input.overlay = Overlay::None;
                session.frame.input.overlay = Overlay::Zoxide(zoxide_fixture_menu(&fixture, &session));
            }
            _ => unreachable!(),
        }
        super::super::preview::poll_frame_boundary(&mut session);
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert!(!menu.entries_mut().preview_for_test().prefetch_pending(), "{transition}");
        assert_eq!(menu.entries_mut().preview_for_test().retained_prefetch_count_for_test(), 0, "{transition}");
        gate.0.store(true, Ordering::Release);
        super::super::preview::poll_frame_boundary(&mut session);
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        assert_eq!(menu.entries_mut().preview_for_test().retained_prefetch_count_for_test(), 0, "{transition}");
        if transition == "cancel" {
            assert!(!menu.entries_mut().preview_for_test().prefetch_pending(), "replacement waits for presentation");
            publish_checked(&mut session, "reopened zoxide");
            super::super::after_entry_present(&mut session);
            let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
            assert!(menu.entries_mut().preview_for_test().prefetch_pending());
        }
    }
    for change in ["selection", "query", "resize", "theme"] {
        let mut session = session(&fixture, 100);
        let gate = zoxide_fixture_gated_neighbour(&fixture, &mut session, change);
        match change {
            "selection" => if let Overlay::Zoxide(menu) = &mut session.frame.input.overlay {
                menu.entries_mut().named_command(Command::MenuNext);
            },
            "query" => if let Overlay::Zoxide(menu) = &mut session.frame.input.overlay {
                menu.paste("choice-two");
            },
            "resize" => session.frame.display.surface.width = 54,
            "theme" => { crate::tui::theme::activate_auto_dim("#123456"); },
            _ => unreachable!(),
        }
        super::super::preview::poll_frame_boundary(&mut session);
        gate.0.store(true, Ordering::Release);
        let Overlay::Zoxide(menu) = &mut session.frame.input.overlay else { unreachable!() };
        menu.entries_mut().preview_for_test().settle_prefetch_for_test();
        assert_eq!(menu.entries_mut().preview_for_test().retained_prefetch_count_for_test(), 0, "{change}");
        if change == "theme" { crate::faces::activate(&[]); }
    }
}

#[test]
fn prefetched_entry_paints_in_its_first_selection_frame_without_validation_or_load() {
    use super::super::keymap::Command;
    use std::sync::atomic::Ordering;
    for width in [100, 54] {
        for (selected, destination, movement, marker) in [
            ("a.org", "b.org", Command::MenuNext, "Beta"),
            ("b.org", "a.org", Command::MenuPrevious, "Alpha"),
            ("b.org", "c.org", Command::MenuNext, "Gamma"),
        ] {
            let (fixture, mut runtime, _clock) = entry_with_prefetched_neighbour(
                &format!("prefetched-entry-first-frame-{width}-{destination}"), width, selected);
            let entries = runtime.navigation.app.entries.as_mut().unwrap();
            let load = entries.preview_for_test().gate_requests_for_test();
            let validation = entries.preview_for_test().gate_validation_for_test();
            entries.named_command(movement);
            assert_eq!(entries.selected_target().unwrap().0, fixture.path(destination));
            admit_frame_previews(&mut runtime);
            assert!(!super::super::interaction_readiness::pending(&runtime));
            publish_checked(&mut runtime, "first prefetched selection frame");
            let serial = runtime.frame.display.presenter.presented_serial();
            let preview = runtime.navigation.app.entries.as_mut().unwrap().preview_for_test();
            assert!(preview.committed_selection(serial));
            assert_eq!(preview.displayed_target().unwrap().key.0, fixture.path(destination));
            assert!(!preview.foreground_pending_for_test());
            assert!(!load.1.load(Ordering::Acquire));
            assert!(!validation.1.load(Ordering::Acquire));
            assert!((0..29).any(|row| runtime.frame.display.canvas.row_text(row).contains(marker)));
        }
    }
}

#[test]
fn entry_presentations_exhaust_neighbours_without_restarting_idle_work() {
    for width in [100, 54] {
        let (_fixture, mut runtime, _clock) = entry_with_prefetched_neighbour(
            &format!("prefetched-entry-idle-{width}"), width, "b.org");
        let size = runtime.frame.display.requested;
        let mut present_idle = || {
            runtime.navigation.after_entry_present(size);
            let preview = runtime.navigation.app.entries.as_mut().unwrap().preview_for_test();
            assert!(!preview.needs_prefetch(), "the exhausted applicability key remains installed");
            assert!(!preview.prefetch_pending(), "no new neighbour job or preparation is admitted");
        };
        present_idle();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 { present_idle(); }
        });
        assert_eq!(allocations, 0, "warm post-presentation neighbour bookkeeping");
    }
}

#[test]
fn expired_prefetched_entry_keeps_complete_content_until_worker_validation_and_reload() {
    use super::super::keymap::Command;
    use std::sync::atomic::Ordering;
    let (fixture, mut runtime, clock) = entry_with_prefetched_neighbour("expired-entry-first-frame", 100, "a.org");
    *clock.lock().unwrap() += Duration::from_secs(6);
    fs::write(fixture.path("b.org"), "* Updated neighbour\nCurrent offscreen edit\n").unwrap();
    let entries = runtime.navigation.app.entries.as_mut().unwrap();
    let validation = entries.preview_for_test().gate_validation_for_test();
    entries.named_command(Command::MenuNext);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !validation.1.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "expired neighbour did not enter worker validation");
        std::thread::yield_now();
    }
    admit_frame_previews(&mut runtime);
    publish_checked(&mut runtime, "old complete preview while expired neighbour validates");
    let preview = runtime.navigation.app.entries.as_mut().unwrap().preview_for_test();
    assert_eq!(preview.displayed_target().unwrap().key.0, fixture.path("a.org"));
    assert!(preview.foreground_pending_for_test());
    validation.0.store(true, Ordering::Release);
    preview.settle_for_test();
    publish_checked(&mut runtime, "changed neighbour after validation and ordinary reload");
    let serial = runtime.frame.display.presenter.presented_serial();
    assert!(runtime.navigation.app.entries.as_mut().unwrap().preview_for_test().committed_selection(serial));
    assert!((0..29).any(|row| runtime.frame.display.canvas.row_text(row).contains("Updated neighbour")));
}

// Every surface lends the same engine; only fixture access differs.
fn surface_preview<'a>(session: &'a mut SessionRuntime, surface: &str)
    -> &'a mut super::super::preview::AuxiliaryPreview
{
    match surface {
        "link" => session.navigation.app.link_preview.as_mut().unwrap().preview_for_test(),
        "zoxide" => match &mut session.frame.input.overlay {
            Overlay::Zoxide(menu) => menu.entries_mut().preview_for_test(),
            _ => unreachable!(),
        },
        _ => session.navigation.app.entries.as_mut().unwrap().preview_for_test(),
    }
}

#[test]
fn asynchronous_preview_surfaces_publish_hosts_before_the_gated_target() {
    use crate::event_trace::{self as trace, Record};
    use super::super::{entry_view, keymap::Command, zoxide};
    if !crate::test_fixtures::run_isolated(
        "tui::frame_state::tests::asynchronous_preview_surfaces_publish_hosts_before_the_gated_target",
        |_| {},
    ) { return; }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let mut records = Vec::new();
    let fixture = Fixture::new("async-preview-surfaces");
    fs::write(fixture.path("a.org"), "* Origin\n[[file:b.org][Preview target]]\n").unwrap();
    fs::create_dir_all(fixture.path("choices-one")).unwrap();
    fs::create_dir_all(fixture.path("choices-two")).unwrap();
    fs::write(fixture.path("choices-two/preview-child.org"), "* Preview child").unwrap();
    fs::create_dir_all(fixture.path("zoxide")).unwrap();
    fs::write(fixture.path("zoxide/db.txt"), format!("0\t1\t{}\n0\t1\t{}\n",
        fixture.path("choices-one").display(), fixture.path("choices-two").display())).unwrap();
    zoxide::capture_startup_settings(std::sync::Arc::new(zoxide::Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| fixture.path("zoxide").into_os_string()),
        Some(fixture.root.clone()),
    )));
    for width in [100, 54] {
        for surface in ["link", "directory", "find-file", "zoxide"] {
            let mut session = session(&fixture, width);
            let cause = trace::Context::root(trace::new_event_id());
            let _cause = trace::context_guard(cause);
            let command = trace::CommandIdentity { namespace: &["core"], mode: None,
                name: if surface == "link" { "org-link-preview-mode" } else { "minibuffer-self-insert" } };
            let _command = trace::command_guard(Some(command));
            session.frame.input.interaction_timing.external(cause.event_id,
                super::super::interaction_statistics::Kind::Key, Instant::now(), false);
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            let (gate, entered) = if surface == "link" {
                let row = session.navigation.app.link_hits()[0].row;
                session.navigation.app.set_point_row(row);
                session.navigation.app.toggle_link_preview();
                let gate = surface_preview(&mut session, surface).gate_requests_for_test();
                session.navigation.app.poll_link_preview(false, std::time::Duration::ZERO);
                gate
            } else if surface == "zoxide" {
                let mut menu = zoxide::Menu::new(crate::test_fixtures::CATALOG.launcher(), fixture.root.clone(), session.navigation.key(),
                    session.navigation.selected_window_ref(), None, session.frame.display.surface, String::new());
                menu.capture_origin(&session.navigation);
                let gate = menu.entries_mut().preview_for_test().gate_requests_for_test();
                menu.paste("choices-two");
                while !menu.entries_mut().acceptance_ready() {
                    menu.poll();
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                session.frame.input.overlay = Overlay::Zoxide(Box::new(menu));
                gate
            } else {
                // x d and ordinary find-file share this opening and entry mode.
                let opening = entry_view::Opening::start(&session.navigation, &crate::mode::DIRECTORY_MODE,
                    fixture.root.clone(), session.frame.display.requested).unwrap();
                while opening.poll(&mut session.navigation).is_none() {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                let layout = session.navigation.app.frame_layout();
                let entries = session.navigation.app.entries.as_mut().unwrap();
                entries.fit(layout);
                let gate = entries.preview_for_test().gate_requests_for_test();
                entries.command_text(Command::InputSelfInsert, "b.org");
                while !entries.acceptance_ready() {
                    entries.poll();
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                gate
            };
            while !entered.load(std::sync::atomic::Ordering::Acquire) {
                assert!(Instant::now() < deadline, "{surface}@{width}: selected load entered the gate");
                std::thread::yield_now();
            }
            let preview_id = surface_preview(&mut session, surface).timing_context_for_test()
                .expect("accepted selected target starts a preview event").event_id;
            assert!(surface_preview(&mut session, surface).waiting());
            fit_active_view(session.frame.display.requested, &mut session.navigation.app,
                session.navigation.source_view.as_mut(), &mut session.navigation.stage_rx);
            while session.navigation.stage_rx.is_some() {
                preparation::advance_stage(&mut session.navigation.stage_rx, &mut session.navigation.app);
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(!super::super::interaction_readiness::pending(&session), "{surface}@{width}: host is usable");
            publish_checked(&mut session, "usable host before preview gate");
            append_trace(&mut reader, &mut records);
            let host_flushed = records.iter().find_map(|record| match record {
                Record::Presentation { id, at, .. } if *id == cause.event_id => Some(*at), _ => None,
            }).expect("the usable host has its own flush");
            session.frame.input.interaction_timing.complete(host_flushed, true, false);
            append_trace(&mut reader, &mut records);
            assert!(records.iter().any(|record| matches!(record,
                Record::EventEnded { id, outcome: trace::Outcome::Presented, ended, .. }
                if *id == cause.event_id && *ended == host_flushed)));
            assert!(!records.iter().any(|record| matches!(record,
                Record::EventEnded { id, .. } if *id == preview_id)));
            gate.store(true, std::sync::atomic::Ordering::Release);
            while surface_preview(&mut session, surface).waiting() {
                match surface {
                    "link" => { session.navigation.app.poll_link_preview(false, std::time::Duration::ZERO); },
                    "zoxide" => if let Overlay::Zoxide(menu) = &mut session.frame.input.overlay { menu.poll(); },
                    _ => { session.navigation.app.entries.as_mut().unwrap().poll(); },
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            publish_checked(&mut session, "matching preview after gate release");
            let serial = session.frame.display.presenter.presented_serial().unwrap();
            append_trace(&mut reader, &mut records);
            let ended = records.iter().find_map(|record| match record {
                Record::EventEnded { id, outcome: trace::Outcome::Presented, ended, .. }
                    if *id == preview_id => Some(*ended), _ => None,
            }).expect("ready selected target completes at its matching flush");
            assert!(ended >= host_flushed);
            assert!(records.iter().any(|record| matches!(record,
                Record::ResultPublication { context, serial: actual, at, .. }
                if context.event_id == preview_id && *actual == serial && *at == ended)));
            assert!(records.iter().any(|record| matches!(record,
                Record::PreviewCause { id, initiating, command: Some(actual) }
                if *id == preview_id && *initiating == cause && *actual == command)));
        }
    }
}

#[test]
fn start_document_preview_bounds_rows_and_matches_full_prefix() {
    use super::super::{
        buffer::PickerRows,
        navigation::{load_preview, Buffer},
        preview::{Landing, Request, Target},
    };
    use crate::worker::WorkerPermit;

    let fixture = Fixture::new("document-preview-row-budget");
    for (name, heading, link) in [
        ("large.org", "* Heading", "[[file:other.org][the link]]"),
        ("large.md", "# Heading", "[the link](other.md)"),
    ] {
        let path = fixture.path(name);
        let mut text = format!("{heading}\n\n");
        for index in 0..500 {
            text.push_str(&format!("Paragraph {index} with Unicode λ and {link}.\n\n"));
        }
        std::fs::write(&path, &text).unwrap();
        let prepared = OutlineDocument::prepare_resource(
            crate::mode::mode_for(&path),
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path),
            &path,
            crate::document::Escapes::Dropped,
            &crate::test_fixtures::catalog(),
        ).unwrap();
        for width in [100, 54] {
            let full = App::from_prepared(&prepared, &path, width, 20);
            let picker = PickerRows { rows: 8, contents_only: false, current_line: false };
            let bounded = App::from_document_with_preview(
                &prepared.document, &path, width, 20, prepared.runtime.clone(), Some(picker),
            );
            assert!(bounded.view.row_count() <= 20);
            for row in 0..8 {
                let text = full.view.plain_row(row);
                assert_eq!(bounded.view.plain_row(row), text);
                for (byte, _) in text.char_indices() {
                    assert_eq!(
                        bounded.view.position_at_plain_byte(&prepared.document, 0, row, byte),
                        full.view.position_at_plain_byte(&prepared.document, 0, row, byte),
                        "{name} width {width} row {row} byte {byte}",
                    );
                }
            }
            let request = Request {
                registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
                target: Target {
                    key: (path.clone(), None),
                    landing: Landing::Start,
                    text: None,
                    preparation: None,
                    search: None,
                },
                width,
                height: 20,
                picker,
            };
            let Buffer::Document(preview) = load_preview(&WorkerPermit::for_test(), &request).unwrap() else {
                panic!("document preview");
            };
            let rows = preview.app.view.row_count();
            assert!(rows <= 20, "{name} at {width}: {rows} rows");
            assert_eq!(
                preview.app.view.plain_rows().take(8).collect::<Vec<_>>(),
                full.view.plain_rows().take(8).collect::<Vec<_>>(),
                "{name} at {width}",
            );
            for row in 0..8 {
                assert_eq!(preview.app.view.source_lines[row], full.view.source_lines[row]);
                assert_eq!(preview.app.view.links_on(row), full.view.links_on(row));
            }
        }
    }
}

#[test]
fn wheel_in_open_document_preview_demands_full_stage() {
    use super::super::{
        file_picker::FilePicker,
        preview::{Landing, Target},
        preview_point::PreviewPoint,
    };
    let fixture = Fixture::new("document-preview-wheel-demand");
    let path = fixture.path("wheel.org");
    let mut text = String::from("* Wheel preview\n");
    for index in 0..300 {
        text.push_str(&format!("* Row {index}\nBody {index}\n\n"));
    }
    text.push_str("* Last wheel row\n");
    std::fs::write(&path, text).unwrap();
    for width in [100, 54] {
        let mut session = session(&fixture, width);
        let key = (path.clone(), None);
        let mut picker = FilePicker::new(&key.0, &[], session.navigation.key());
        let rows = picker.panel_rows(session.frame.display.surface.height);
        picker.preview.set_picker_rows(&mut session.navigation, rows);
        picker.preview.select(Target {
            key, landing: Landing::Start, text: None, preparation: None, search: None,
        }, &mut session.navigation);
        picker.preview.wait_loaded();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while picker.preview.waiting() {
            picker.preview.poll(&mut session.navigation);
            assert!(Instant::now() < deadline, "preview settled");
            std::thread::yield_now();
        }
        assert!(session.navigation.app.partial_render);
        assert!(session.navigation.stage_rx.is_none(), "selection starts no full stage");
        let before = session.navigation.app.view.plain_rows().map(str::to_owned).collect::<Vec<_>>();
        session.navigation.app.scroll_preview(1);
        fit_active_view(session.frame.display.requested, &mut session.navigation.app, None,
            &mut session.navigation.stage_rx);
        assert!(session.navigation.stage_rx.is_some());
        assert_eq!(before, session.navigation.app.view.plain_rows().map(str::to_owned).collect::<Vec<_>>());
        while session.navigation.stage_rx.is_some() {
            preparation::advance_stage(&mut session.navigation.stage_rx, &mut session.navigation.app);
            assert!(Instant::now() < deadline, "full stage settled");
            std::thread::yield_now();
        }
        assert!(!session.navigation.app.partial_render);
        assert!(session.navigation.app.view.plain_rows().any(|row| row.contains("Last wheel row")));
        session.navigation.app.scroll_preview(isize::MAX / 2);
        let window = session.navigation.app.window_rows();
        assert!(window.top.max(0) as usize + window.rows() >= window.end);
    }
}

// All acceptance routes share the same monitor and reload continuation.
// The transferred and same-buffer previews differ only in their acceptance.
fn opened_young_preview_after_disk_edit(entry: bool, same_buffer: Option<bool>) {
    use super::super::{
        entry_view::EntryWindow,
        file_picker::{self, FilePicker},
        keymap::Command,
        preview::{Landing, Preview, PreviewOptions, Target},
    };
    let fixture = Fixture::new(if same_buffer == Some(true) {
        "monitor-local-mark-accept"
    } else if same_buffer == Some(false) {
        "monitor-local-buffer-accept"
    } else if entry {
        "monitor-entry-accept"
    } else {
        "monitor-buffer-accept"
    });
    let mut session = session(&fixture, 100);
    let path = fixture.path(if same_buffer.is_some() {
        "a.org"
    } else {
        "b.org"
    });
    let screen = session.frame.display.requested;
    let layout = session
        .frame
        .place_selected_layout(session.navigation.app.frame_layout());
    let changed = "* Changed after preview preparation\nCURRENT_OPEN_CONTENT\n";
    if let Some(mark) = same_buffer {
        let key = session.navigation.key();
        let landing = if mark {
            Landing::Mark(session.navigation.location())
        } else {
            Landing::Start
        };
        let mut preview = Preview::new(PreviewOptions::FILE_MARKS, key.clone());
        let target = Target {
            key: key.clone(),
            landing,
            text: None,
            preparation: None,
            search: None,
        };
        preview.select(target.clone(), &mut session.navigation);
        preview.restore(&mut session.navigation);
        assert!(
            session.navigation.opening_witness.is_none(),
            "cancellation is not an opening"
        );
        preview.select(target.clone(), &mut session.navigation);
        preview.clear(&mut session.navigation);
        assert!(preview.accept(&mut session.navigation).is_none());
        assert!(
            session.navigation.opening_witness.is_none(),
            "no selection is not an opening"
        );
        preview.select(target, &mut session.navigation);
        assert!(preview.ready_for(&key));
        super::super::poll_loop_file_monitor(&mut session);
        fs::write(&path, changed).unwrap();
        assert!(preview.accept(&mut session.navigation).is_none());
        assert!(
            session.navigation.opening_witness.is_some(),
            "same-buffer acceptance must request an opening check"
        );
    } else if entry {
        let source = &DirectorySource { highlighter: highlight_excerpt };
        let policy = EntryPolicy::default();
        let snapshot = source
            .load(
                &fixture.root,
                policy,
                &crate::worker::WorkerPermit::for_test(),
            )
            .unwrap();
        let mut entries = EntryWindow::from_snapshot(
            source,
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(snapshot),
            policy,
            None,
        );
        entries.set_registry(session.registry.clone());
        entries.fit(layout);
        while entries.wait_ready() {}
        entries.command_text(Command::InputSelfInsert, "b.org");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !entries.acceptance_ready() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        entries.preview_for_test().settle_for_test();
        fs::write(&path, changed).unwrap();
        entries.named_command(Command::MenuAccept);
        let (key, buffer) = entries.take_accept(screen.width, screen.height).unwrap();
        assert!(session.navigation.accept_picked(key, buffer));
    } else {
        let origin = session.navigation.key();
        let mut picker =
            FilePicker::marked_buffers(&origin.0, std::slice::from_ref(&path), origin.clone());
        picker.show_selection(
            &mut session.navigation,
            &crate::mode::SessionData::with_log(&session.messages),
            screen.height,
        );
        picker.preview.settle(&mut session.navigation);
        // The preview and accepted provider already share a subscription.
        super::super::poll_loop_file_monitor(&mut session);
        fs::write(&path, changed).unwrap();
        let data = crate::mode::SessionData::with_log(&session.messages);
        let action = picker.handle_command(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Command::MenuAccept),
            &mut session.navigation,
            &data,
            screen,
            layout,
        );
        std::assert_matches!(action, file_picker::Action::Accepted { .. });
    }
    assert_eq!(session.navigation.key().0, path);
    let opened = session.navigation.visible_file_resource().unwrap();
    assert!(
        !opened.text().unwrap().contains("CURRENT_OPEN_CONTENT"),
        "acceptance itself must not reload in this monitor regression"
    );
    // Exercise the monitor and the existing pending-visit reload handoff.
    session.frame.optional_dirty |= FILE_SUBSCRIPTION_DIRTY;
    super::super::poll_loop_file_monitor(&mut session);
    let mut pending = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        session.frame.optional_dirty |= FILE_RESULTS_DIRTY;
        super::super::poll_loop_file_monitor(&mut session);
        super::super::poll_loop_opening_reload(&mut session, &mut pending);
        if let Some(update) = session.navigation.poll_visit(&mut pending, screen)
            && matches!(
                update,
                super::super::navigation::VisitUpdate::Reloaded { installed: true }
            ) {
                break;
            }
        assert!(Instant::now() < deadline, "opening reload did not finish");
        std::thread::yield_now();
    }
    let displayed = session.navigation.visible_file_resource().unwrap();
    assert_eq!(
        displayed.text().unwrap(),
        changed,
        "the opened provider must become current through monitor publication"
    );
}

#[test]
fn covered_entry_retires_speculation_and_does_not_restart_it() {
    let (_fixture, mut runtime, _) = entry_with_prefetched_neighbour("covered-entry-prefetch", 100, "b.org");
    let key = runtime.navigation.key();
    runtime.frame.input.overlay = Overlay::FilePicker(Box::new(
        super::super::file_picker::FilePicker::new(&key.0, &[], key.clone()),
    ));
    super::super::preview::poll_frame_boundary(&mut runtime);
    super::super::after_entry_present(&mut runtime);
    let preview = runtime.navigation.app.entries.as_mut().unwrap().preview_for_test();
    assert!(!preview.prefetch_pending());
    assert!(preview.needs_prefetch());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 { super::super::after_entry_present(&mut runtime); }
    });
    assert_eq!(allocations, 0);
    assert!(!runtime.navigation.entry_prefetch.has_ticket_for_test());
}

#[test]
fn monitor_refreshes_young_preview_opened_through_entry_keyboard() {
    opened_young_preview_after_disk_edit(true, None);
}

#[test]
fn monitor_refreshes_young_preview_opened_through_buffer_picker() {
    opened_young_preview_after_disk_edit(false, None);
}

#[test]
fn opening_check_matches_and_rejects_replaced_resource() {
    let fixture = Fixture::new("opening-check-identity");
    let mut session = session(&fixture, 100);
    session.navigation.record_opening_witness();
    super::super::poll_loop_file_monitor(&mut session);
    let deadline = Instant::now() + Duration::from_secs(10);
    while session.file_monitor.opening_pending() {
        session.frame.optional_dirty |= FILE_RESULTS_DIRTY;
        super::super::poll_loop_file_monitor(&mut session);
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(session.file_monitor.take_reload().is_none());

    session.navigation.record_opening_witness();
    let mut opening = session.navigation.opening_witness.take().unwrap();
    let path = fixture.path("b.org");
    opening.resource =
        crate::resource::ResourceData::from_file(fs::read(&path).unwrap(), None, &path);
    assert!(session
        .navigation
        .reload_opening(super::super::file_monitor::OpeningReload(opening), 100, 30)
        .is_none());
}

#[test]
fn monitor_refreshes_same_buffer_preview_acceptance() {
    for mark in [false, true] {
        opened_young_preview_after_disk_edit(false, Some(mark));
    }
}

#[test]
fn completed_frame_capture_keeps_partial_updates_and_rejects_failed_flush() {
    let fixture = Fixture::new("captured-completed-frame");
    let mut session = session(&fixture, 100);
    let shared = std::rc::Rc::new(std::cell::RefCell::new(TestOutput::new()));
    let mut output = super::super::presenter::UiOutput::memory(std::rc::Rc::clone(&shared));
    present(&mut session, &mut output).unwrap();
    assert!(output.output_witness().is_some());
    let before = shared.borrow().frames.last().unwrap().rows.clone();
    session.frame.echo.notice = Some(("Captured notice".to_owned(), None));
    present(&mut session, &mut output).unwrap();
    let captured = shared.borrow();
    let after = &captured.frames.last().unwrap().rows;
    let written = session.frame.display.presenter.last_written();
    assert!(written.rows > 0 && written.rows < after.len(), "a partial frame was written");
    assert!(after.iter().any(|row| row.contains("Captured notice")));
    assert!(before.iter().zip(after).any(|(a, b)| a == b));
    assert!(before.iter().zip(after).any(|(a, b)| a != b));
    let completed = captured.frames.len();
    drop(captured);
    let (connection, controller) = crate::frontend::test_connection(None);
    let mut service = super::super::frontend::Service::new(connection.client.clone());
    service.barrier = Some(super::super::frontend::Barrier {
        id: "failed-frame".into(),
        frame: session.frame.selection.id(),
        epoch: "input".into(),
        through: 0,
        generation: 1,
        deadline: Instant::now() + std::time::Duration::from_secs(1),
        geometry: None,
    });
    service.accepted_output = Some((1, session.frame.display.surface, "output".into(), 1));
    service.completed_serial = Some(1);
    // A no-op following a changed presentation must still report that the
    // certified image advanced since the preceding barrier.
    service.input_serial = Some(2);
    assert!(service.image_presented(2));
    assert!(!service.image_presented(1));
    session.frame.echo.notice = Some(("Failed notice".to_owned(), None));
    shared.borrow_mut().fail_flush = true;
    assert!(present(&mut session, &mut output).is_err());
    assert_eq!(shared.borrow().frames.len(), completed);
    assert!(output.output_witness().is_none());
    service.frame_published(false, Some(2), session.frame.display.surface, None);
    assert!(service.accepted_output.is_none());
    assert!(service.completed_serial.is_none());
    assert!(service.barrier.is_none());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(controller), &mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], "failed-frame");
    assert_eq!(reply["error"]["message"], "barrier:presentation-failed");
}

#[test]
fn c1030_staged_search_cursor_replays_with_retained_body() {
    let fixture = Fixture::new("staged-search-kept");
    let path = fixture.path("horizontal.go");
    let text = format!("\tprintln(\"horizontal_{}\") // END界\n", "x".repeat(180));
    fs::write(&path, &text).unwrap();
    for width in [100, 54] {
        let mut session = rust_session_from_path(&fixture, width, path.clone());
        session.frame.input.keymap.set_modes(&pere_lang::modes::GO_MODE, &[]);
        super::super::line_wrap::dispatch(&mut session.navigation, ViewCommand::ToggleLineWrap);
        settle_highlighting(&mut session);
        let mut output = TestOutput::new();
        present(&mut session, &mut output).unwrap();
        let view = session.navigation.source_view.as_mut().unwrap();
        view.handle(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
        for ch in "horizontal".chars() {
            view.handle(Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)));
            view.wait_for_search_work();
        }
        view.handle(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        view.wait_for_search_work();
        let before = cursor_hit(&session).unwrap();
        run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
        assert!(session.frame.input.pending_cursor.is_some(), "width {width}");
        let serial = session.frame.display.presenter.presented_serial();
        let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
        assert!(session.frame.display.canvas.replay_kept > 0, "replay keeps body at {width}");
        assert_ne!(cursor_hit(&session), Some(before), "replay moves at {width}");
        assert_eq!(session.frame.display.presenter.presented_serial(), serial);
        output.capture_frames = true;
        publish_draft(&mut session, &mut output, draft);
        assert_eq!(session.frame.display.presenter.presented_serial(), serial.map(|n| n+1));
        let frame = output.frames.last().unwrap();
        assert!(frame.rows.iter().any(|row| row.contains("horizontal")));
        assert_eq!(frame.cursor, session.frame.display.canvas.cursor());
        assert!(frame.cursor.is_some(), "completed frame shows cursor at {width}");
    }
}

/// Hold a document projection after its cursor has been proved in a draft.
fn staged_document_cursor(fixture: &Fixture) -> (SessionRuntime, crate::worker::UiSender<App>, cell_map::Hit, cell_map::Witness) {
    let mut session = session(fixture, 100);
    settle_highlighting(&mut session);
    let mut output = TestOutput::new();
    present(&mut session, &mut output).unwrap();
    session.navigation.app.start_search(1);
    for ch in "Alpha".chars() {
        session.navigation.app.edit_search(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    session.navigation.app.wait_for_search_work();
    session.navigation.app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    super::super::tests::support::settle_document_search(&mut session.navigation.app);
    let hit = cursor_hit(&session).unwrap();
    run_cursor_fixture(&mut session, ViewCommand::ForwardChar, None);
    assert!(session.frame.input.pending_cursor.is_some(), "search hit {hit:?} needs replay");
    let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    session.navigation.stage_rx = Some(receive.into());
    assert!(frame_present::prepare_owned(&mut session, false, false).unwrap().is_none());
    let witness = session.navigation.position_witness(session.frame.display.presented).unwrap();
    let canvas = &session.frame.display.canvas;
    assert_eq!(canvas.cursor_point(), Some(hit));
    assert!(canvas.positions.staged_keyboard().accepted_cursor(&witness, hit).is_some());
    (session, send, hit, witness)
}

#[test]
fn c1030_staged_cursor_rejects_replaced_witnesses_and_cancellation() {
    let fixture = Fixture::new("staged-replacement-cancel");
    let other = session(&fixture, 100);
    let (mut session, _send, hit, witness) = staged_document_cursor(&fixture);
    let other_witness = other.navigation.position_witness(other.frame.display.presented).unwrap();
    let mut owner = witness.clone();
    owner.window.window = window::WindowId::at(1);
    let mut snapshot = witness.clone();
    snapshot.snapshot = other_witness.snapshot;
    let mut layout = witness.clone();
    layout.layout += 1;
    let mut folds = witness.clone();
    folds.folds += 1;
    let mut scope = witness.clone();
    scope.scope = Some(1);
    let mut geometry = witness.clone();
    geometry.body.width -= 1;
    let (x, y) = session.frame.display.canvas.cursor().unwrap();
    for (name, stale) in [("owner", owner), ("snapshot", snapshot), ("layout", layout), ("folds", folds), ("scope", scope), ("geometry", geometry)] {
        let cells = &session.frame.display.canvas.positions;
        assert!(cells.staged_keyboard().accepted_cursor(&stale, hit).is_none(), "{name}");
        assert!(cells.staged_keyboard().cell_for_hit(&stale, hit).is_none(), "{name}");
        assert!(cells.pointer_cell(&stale, y, x).is_none(), "{name}");
    }
    assert!(session.frame.display.canvas.positions.keyboard().accepted_cursor(&witness, hit).is_none());
    let before = cursor_hit(&session);
    assert!(cursor_dispatch::cancel_pending(&mut session));
    assert!(matches!(session.frame.input.cursor_publication, frame_present::CursorPublicationState::None));
    session.navigation.stage_rx = None;
    cursor_dispatch::run(&mut session, ViewCommand::ForwardChar, None);
    assert_eq!(cursor_hit(&session), before);
    assert!(session.frame.input.pending_cursor.is_none());

    for change in ["owner", "snapshot", "projection"] {
        let (mut session, _send, hit, old) = staged_document_cursor(&fixture);
        let (x, y) = session.frame.display.canvas.cursor().unwrap();
        session.navigation.stage_rx = None;
        match change {
            "owner" => {
                let first = session.frame.selection.selected();
                assert!(session.split_window(window::Axis::Columns));
                let second = session.frame.selection.windows().next(first).unwrap();
                assert!(session.select_window(second));
            }
            "snapshot" => show(&mut session, &fixture, "b.org"),
            "projection" => session.navigation.app.reflow(54, 30),
            _ => unreachable!(),
        }
        let layout = session.frame.place_selected_layout(session.navigation.window().frame_layout());
        let current = session.navigation.position_witness(layout).unwrap();
        assert!(old != current, "{change} changes the witness");
        assert!(session.frame.display.canvas.positions.staged_keyboard().accepted_cursor(&current, hit).is_none(), "{change}: no old draft cursor");
        assert!(session.frame.display.canvas.positions.pointer_cell(&current, y, x).is_none(), "{change}: no old pointer");
        let before = cursor_hit(&session);
        assert!(cursor_dispatch::resume_composed(&mut session, layout));
        assert_eq!(cursor_hit(&session), before, "{change}: no stale replay");
        if session.frame.input.pending_cursor.is_some() {
            assert!(cursor_dispatch::cancel_pending(&mut session));
        }
        cursor_dispatch::run(&mut session, ViewCommand::ForwardChar, None);
        assert_eq!(cursor_hit(&session), before, "{change}: no reused permit");
    }
}

#[test]
fn c1030_staged_cursor_failed_output_revokes_pointer_and_permit() {
    let fixture = Fixture::new("staged-failed-output");
    let (mut session, _send, _hit, witness) = staged_document_cursor(&fixture);
    let (x, y) = session.frame.display.canvas.cursor().unwrap();
    session.navigation.stage_rx = None;
    let layout = session.frame.display.presented;
    assert!(cursor_dispatch::resume_composed(&mut session, layout));
    assert!(session.frame.input.pending_cursor.is_none());
    let point = cursor_hit(&session);
    let draft = frame_present::prepare_owned(&mut session, false, false).unwrap().unwrap();
    let mut output = TestOutput::new();
    output.fail_flush = true;
    assert!(frame_present::publish(PresentFacets { navigation: &mut session.navigation, frame: &mut session.frame, messages: &mut session.messages }, &mut output, draft, None).is_err());
    assert!(session.frame.display.canvas.positions.pointer_cell(&witness, y, x).is_none());
    cursor_dispatch::run(&mut session, ViewCommand::ForwardChar, None);
    assert_eq!(cursor_hit(&session), point);
    assert!(session.frame.input.pending_cursor.is_none());
}

/// Switching windows changes only which window is active: retained frames
/// must still equal a full repaint, which paints each parked link preview.
#[test]
fn window_switch_keeps_parked_link_preview_rows() {
    let fixture = Fixture::new("switch-parked-preview");
    let (mut session, other) = parked_link_preview_split(&fixture, 210);
    settle_highlighting(&mut session);
    land_other_window(&mut session);
    for _ in 0..2 {
        publish_checked(&mut session, "warm split with a parked preview");
    }
    let before = preview_pane_text(&session, parked_preview_pane(&session, other));
    assert!(before.iter().any(|row| row.contains("Beta")), "{before:?}");
    session.run_window_command(ViewCommand::OtherWindow);
    land_other_window(&mut session);
    publish_checked(&mut session, "select the previewing window");
    session.run_window_command(ViewCommand::OtherWindow);
    land_other_window(&mut session);
    publish_checked(&mut session, "park the previewing window again");
    assert_eq!(
        preview_pane_text(&session, parked_preview_pane(&session, other)),
        before
    );
}

/// The app of the previewing window: the shown one or the parked one.
fn previewing_app(session: &mut SessionRuntime, selected: bool, other: WindowId) -> &mut App {
    if selected {
        &mut session.navigation.app
    } else {
        parked_app(session, other)
    }
}

/// A reload gives a window previewing a link a new revision; its preview
/// keeps its rows right after the reload and requests the replacement on its
/// own, without its point moving. The case reloads from the selected window
/// (the parked window's preview must survive) and from the previewing window
/// itself (it hands its own preview to the replacement view).
#[test]
fn reload_keeps_the_link_preview_and_refreshes_it() {
    crate::tui::tests::support::each_case(&[("parked", false), ("selected", true)], |name, selected| {
        let fixture = Fixture::new(&format!("reload-{name}-preview"));
        let (mut session, other) = parked_link_preview_split(&fixture, 210);
        if selected {
            session.run_window_command(ViewCommand::OtherWindow);
            assert_eq!(session.frame.selection.selected(), other);
        }
        settle_highlighting(&mut session);
        land_other_window(&mut session);
        for _ in 0..2 {
            publish_checked(&mut session, "warm split with a preview");
        }
        let pane = |session: &SessionRuntime| {
            if selected {
                session.frame.display.presented.link_preview.unwrap()
            } else {
                parked_preview_pane(session, other)
            }
        };
        let before = preview_pane_text(&session, pane(&session));
        assert!(before.iter().any(|row| row.contains("Beta")), "{before:?}");
        let app = previewing_app(&mut session, selected, other);
        let line = app.current_mark().unwrap().source_line;
        let generation = app.link_preview_generation().unwrap();
        fs::write(
            fixture.path("a.org"),
            "#+STARTUP: showall\n* Origin\n[[file:b.org][target]]\nReloaded line.\n",
        )
        .unwrap();
        let screen = session.frame.display.requested;
        let visit = session.navigation.reload(screen.width, screen.height).unwrap();
        session.navigation.finish_visit_for_test(visit, screen.width, screen.height);
        super::super::fit_shown_document(&mut session.navigation, screen);
        land_other_window(&mut session);
        if selected {
            session.navigation.app.poll_link_preview(false, Duration::ZERO);
        } else {
            session.poll_other_windows();
        }
        publish_checked(&mut session, "the frame right after the reload");
        assert_eq!(
            preview_pane_text(&session, pane(&session)),
            before,
            "the {name} preview keeps its rows through the reload"
        );
        let app = previewing_app(&mut session, selected, other);
        assert!(app.source.contains("Reloaded line."));
        assert_eq!(app.current_mark().unwrap().source_line, line);
        assert!(
            app.link_preview_generation().unwrap() > generation,
            "the new revision requests its preview without a point move"
        );
        settle_link_preview(app);
        publish_checked(&mut session, "the refreshed preview");
        assert_eq!(preview_pane_text(&session, pane(&session)), before);
    });
}

/// Text in the link preview pane of the shown window.
fn preview_shows(session: &SessionRuntime, text: &str) -> bool {
    let pane = session.frame.display.presented.link_preview.unwrap();
    preview_pane_text(session, pane)
        .iter()
        .any(|row| row.contains(text))
}

/// Settle the shown window's link preview and end its landing pulse: the
/// pulse fades by wall clock, so a frame drawn mid-fade and its verifying
/// repaint could sample different faces.
fn settle_shown_link_preview(session: &mut SessionRuntime) {
    let app = &mut session.navigation.app;
    settle_link_preview(app);
    app.link_preview
        .as_mut()
        .unwrap()
        .preview_for_test()
        .expire_any_document_pulse_for_test();
}

/// A window previewing `[[*Beta][internal beta]]` whose point then left the
/// link for a plain row, reloaded after `a.org` is rewritten to `reloaded`.
/// Returns the session after the first frame of the new revision, with the
/// request generation from before the reload. That frame still shows the old
/// preview, and point is on no link; replacement loads are held until it has
/// been checked, then released.
fn reload_retained_preview(name: &str, reloaded: &str) -> (Fixture, SessionRuntime, u64) {
    let fixture = Fixture::new(name);
    fs::write(
        fixture.path("a.org"),
        "#+STARTUP: showall\n* Origin\n[[*Beta][internal beta]]\n\nplain row\n\n* Beta\nOld beta body\n",
    )
    .unwrap();
    let mut session = session(&fixture, 210);
    let app = &mut session.navigation.app;
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    settle_shown_link_preview(&mut session);
    settle_highlighting(&mut session);
    for _ in 0..2 {
        publish_checked(&mut session, "settled internal preview");
    }
    assert!(preview_shows(&session, "Old beta body"));
    let app = &mut session.navigation.app;
    let plain = app
        .view
        .plain_rows()
        .position(|row| row.contains("plain row"))
        .unwrap();
    app.set_point_row(plain);
    settle_shown_link_preview(&mut session);
    publish_checked(&mut session, "point on the plain row");
    assert!(
        preview_shows(&session, "Old beta body"),
        "the selection is retained"
    );
    // Hold every replacement load at the preview worker until the first
    // frame of the new revision is checked, so a fast worker cannot deliver
    // the replacement before that frame. The companion, and its preview
    // with this gate, carries over through the reload.
    let (release, _) = session
        .navigation
        .app
        .link_preview
        .as_mut()
        .unwrap()
        .preview_for_test()
        .gate_requests_for_test();
    fs::write(fixture.path("a.org"), reloaded).unwrap();
    let screen = session.frame.display.requested;
    let visit = session.navigation.reload(screen.width, screen.height).unwrap();
    session.navigation.finish_visit_for_test(visit, screen.width, screen.height);
    super::super::fit_shown_document(&mut session.navigation, screen);
    let generation = session.navigation.app.link_preview_generation().unwrap();
    session.navigation.app.poll_link_preview(false, Duration::ZERO);
    publish_checked(&mut session, "the frame right after the reload");
    assert!(
        preview_shows(&session, "Old beta body"),
        "the old preview stays until its replacement is ready"
    );
    let app = &session.navigation.app;
    assert!(app.source.contains(reloaded.lines().last().unwrap()));
    assert!(!app.link_hits().iter().any(|hit| hit.row == app.cursor));
    release.store(true, std::sync::atomic::Ordering::Release);
    (fixture, session, generation)
}

/// A reload that changes the target's text asks again for the selection
/// retained off the link; the new text replaces the old once ready. The
/// second case adds an edit above the link, which moves its prepared offset:
/// the retained selection is found again where the new revision draws it.
#[test]
fn reload_refreshes_the_retained_preview() {
    const BELOW: &str = "#+STARTUP: showall\n* Origin\n[[*Beta][internal beta]]\n\nplain row\n\n* Beta\nNew beta body\n";
    const ABOVE: &str = "#+STARTUP: showall\n* Origin\nA line added above.\n[[*Beta][internal beta]]\n\nplain row\n\n* Beta\nNew beta body\n";
    crate::tui::tests::support::each_case(
        &[("point-off-the-link", (BELOW, true)), ("edit-above-the-link", (ABOVE, false))],
        |name, (reloaded, replaced)| {
            let (_fixture, mut session, generation) =
                reload_retained_preview(&format!("reload-retained-{name}"), reloaded);
            let app = &mut session.navigation.app;
            assert!(
                app.link_preview_generation().unwrap() > generation,
                "the new revision requests the retained selection again"
            );
            settle_shown_link_preview(&mut session);
            publish_checked(&mut session, "the refreshed preview");
            assert!(preview_shows(&session, "New beta body"));
            if replaced {
                assert!(!preview_shows(&session, "Old beta body"));
            } else {
                assert!(!preview_shows(&session, "Preview failed"));
            }
        },
    );
}

/// A reload that deletes the link keeps the last preview as it is: nothing
/// is requested, so no error replaces it.
#[test]
fn reload_keeps_the_retained_preview_when_the_link_is_gone() {
    let (_fixture, mut session, generation) = reload_retained_preview(
        "reload-retained-gone",
        "#+STARTUP: showall\n* Origin\n\nplain row\n\n* Beta\nNew beta body\n",
    );
    let app = &mut session.navigation.app;
    assert_eq!(app.link_preview_generation().unwrap(), generation);
    settle_shown_link_preview(&mut session);
    publish_checked(&mut session, "after the reload settles");
    assert!(preview_shows(&session, "Old beta body"));
    assert!(!preview_shows(&session, "Preview failed"));
}

#[test]
fn presented_hover_selects_hand_pointer_for_document_and_source() {
    for source in [false, true] {
        let fixture = Fixture::new("presented-hover-pointer");
        let mut session = if source {
            let path = fixture.path("hover.rs");
            fs::write(&path, "// https://example.com/hover\nfn main() {}\n").unwrap();
            rust_session_from_path(&fixture, 100, path)
        } else {
            fs::write(fixture.path("a.org"), "* Hover\n[[https://example.com/hover][target]]\n").unwrap();
            session(&fixture, 100)
        };
        settle_highlighting(&mut session);
        publish_checked(&mut session, "pointer hover fixture");
        assert!(!session.frame.display.presenter.pointer_is_hand());
        let needle = if source { "https://example.com/hover" } else { "target" };
        let (column, row) = (0..29).find_map(|row| {
            session.frame.display.canvas.row_text(row).find(needle).map(|column| (column, row))
        }).expect("link is painted");
        let layout = session.frame.display.presented;
        let mouse = MouseEvent { kind: MouseEventKind::Moved, column: column as u16,
            row: row as u16, modifiers: KeyModifiers::NONE };
        assert!(session.navigation.selected_view_mut().hover_link(
            mouse, layout, window::MouseTarget::Window(layout.window)));
        publish_checked(&mut session, "hover pointer frame");
        assert!(session.frame.display.presenter.pointer_is_hand(), "source={source}");
        session.navigation.selected_view_mut().clear_link_hover();
        publish_checked(&mut session, "cleared pointer frame");
        assert!(!session.frame.display.presenter.pointer_is_hand(), "source={source}");
    }
}

/// Count actual region cells, keeping the allocation assertion tied to shading.
fn region_cell_count(session: &SessionRuntime, rect: Rect) -> usize {
    let canvas = &session.frame.display.canvas;
    (rect.y..rect.y + rect.height).map(|row| {
        canvas.row(row)[rect.x..rect.x + rect.width].iter()
            .filter(|cell| canvas.palette.rgb_of(cell.bg) == crate::faces::REGION.bg).count()
    }).sum()
}

/// Exact region cells on a row, including any unwanted trailing shading.
fn assert_region_columns(runtime: &SessionRuntime, needle: &str, expected: Range<usize>) {
    let canvas = &runtime.frame.display.canvas;
    let body = runtime.frame.display.presented.rects.body;
    let row = (body.y..body.y + body.height)
        .find(|row| canvas.row_text(*row).contains(needle)).expect("fixture row is visible");
    let actual: Vec<_> = (body.x..body.x + body.width)
        .filter(|column| canvas.palette.rgb_of(canvas.row(row)[*column].bg) == faces::REGION.bg)
        .collect();
    assert_eq!(actual, expected.collect::<Vec<_>>(), "{needle}");
}

#[test]
fn region_filled_paragraph_newline_does_not_shade_later_text() {
    const TEXT: &str = "* Top\nFirst paragraph.\n\nSecond para one\nsecond para two\n\n* End\nTail.\n";
    for width in [100, 54] {
        let fixture = Fixture::new("region-filled-newline");
        let mut runtime = session_around(document_navigation(TEXT, "filled.org", width), fixture.path(""), width, TEST_MINIMUM);
        let start = TEXT.find("Second para one").unwrap();
        runtime.navigation.selected_view_mut().put_character_point(start);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::SetMark, false);
        runtime.navigation.selected_view_mut().put_character_point(start + "Second para one\n".len());
        publish_checked(&mut runtime, "region ends inside a filled row");
        let body = runtime.frame.display.presented.rects.body;
        assert_region_columns(&runtime, "Second para one second para two", body.x + 2..body.x + 18);
    }
}

#[test]
fn region_frames_follow_point_mark_focus_and_deactivation() {
    for width in [100, 54] {
        for create in [session, rust_session] {
            let fixture = Fixture::new("region-frame");
            let mut runtime = create(&fixture, width);
            settle_highlighting(&mut runtime);
            stable_echo(&mut runtime);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
            publish_checked(&mut runtime, "active byte region");
            let body = runtime.frame.display.presented.rects.body;
            assert!(region_cell_count(&runtime, body) > 0);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::ExchangePointAndMark, false);
            publish_checked(&mut runtime, "reversed region endpoints");
            assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::ExchangePointAndMark, false);
            for command in [ViewCommand::ForwardChar, ViewCommand::LineDown, ViewCommand::BackwardChar] {
                run_cursor_fixture(&mut runtime, command, None);
                publish_checked(&mut runtime, "changed region bounds");
                assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
            }
            assert_eq!(runtime.run_window_command(ViewCommand::SplitWindowBelow), WindowChange::Refit);
            settle_highlighting(&mut runtime);
            publish_checked(&mut runtime, "region split");
            let peer = runtime.frame.display.others[0];
            assert_eq!(region_cell_count(&runtime, peer.rects.body), 0);
            assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
            assert!(runtime.select_window(peer.window));
            settle_highlighting(&mut runtime);
            publish_checked(&mut runtime, "region focus transfer");
            assert_eq!(region_cell_count(&runtime, runtime.frame.display.others[0].rects.body), 0);
            assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::DeactivateMark, false);
            publish_checked(&mut runtime, "inactive region clears retained rows");
            assert_eq!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body), 0);
        }

        const TEXT: &str = "* Top\nFirst 界 row.\n\nLast row tail.\n";
        let fixture = Fixture::new("region-exact-endpoints");
        let mut runtime = session_around(document_navigation(TEXT, "endpoints.org", width), fixture.path(""), width, TEST_MINIMUM);
        runtime.navigation.selected_view_mut().put_character_point(TEXT.find("界").unwrap());
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::SetMark, false);
        runtime.navigation.selected_view_mut().put_character_point(TEXT.find("Last").unwrap() + 4);
        publish_checked(&mut runtime, "partial point and mark rows");
        let body = runtime.frame.display.presented.rects.body;
        assert_region_columns(&runtime, "First 界 row.", body.x + 8..body.x + body.width);
        assert_region_columns(&runtime, "Last row tail.", body.x + 2..body.x + 6);
        run_cursor_fixture(&mut runtime, ViewCommand::ForwardChar, None);
        publish_checked(&mut runtime, "point extends region by one cell");
        assert_region_columns(&runtime, "Last row tail.", body.x + 2..body.x + 7);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::ExchangePointAndMark, false);
        publish_checked(&mut runtime, "wide glyph at point edge after exchange");
        assert_region_columns(&runtime, "First 界 row.", body.x + 8..body.x + body.width);
        assert_region_columns(&runtime, "Last row tail.", body.x + 2..body.x + 7);
    }
}

#[test]
fn region_same_revision_heading_preview_has_no_region() {
    for width in [100, 54] {
        let fixture = Fixture::new("region-heading-preview");
        fs::write(fixture.path("a.org"), "#+STARTUP: showall\n* Origin\n[[*Beta][internal beta]]\nplain row\n* Beta\nBeta body\n").unwrap();
        let mut runtime = session(&fixture, width);
        let app = &mut runtime.navigation.app;
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        settle_shown_link_preview(&mut runtime);
        settle_highlighting(&mut runtime);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
        publish_checked(&mut runtime, "same revision region preview");
        assert!(preview_shows(&runtime, "Beta body"));
        assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
        assert_eq!(region_cell_count(&runtime, runtime.frame.display.presented.link_preview.unwrap()), 0);
    }
}

#[test]
fn region_search_matches_and_full_current_line_take_precedence() {
    for width in [100, 54] {
        for source in [false, true] {
            let fixture = Fixture::new("region-search-layer");
            let mut runtime = if source { rust_session(&fixture, width) } else { session(&fixture, width) };
            settle_highlighting(&mut runtime);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
            runtime.navigation.selected_view_mut().selected_named_command(ViewCommand::IsearchForward);
            for ch in if source { "item" } else { "Alpha" }.chars() {
                runtime.navigation.selected_view_mut().selected_search_command(
                    Some(ViewCommand::InputSelfInsert), Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)), None);
            }
            if let Some(view) = runtime.navigation.source_view.as_mut() { view.wait_for_search_work(); }
            else { runtime.navigation.app.wait_for_search_work(); }
            publish_checked(&mut runtime, "region during native search");
            let layout = runtime.frame.display.presented;
            let canvas = &runtime.frame.display.canvas;
            let point_row = runtime.navigation.selected_view().projected_cursor(layout, canvas.positions.buffer).unwrap().row;
            let cells = &canvas.row(point_row)[layout.rects.body.x..layout.rects.body.x + layout.rects.body.width - 1];
            assert!(cells.iter().all(|cell| canvas.palette.rgb_of(cell.bg) != faces::REGION.bg), "search current line covers region, source={source} width={width}");
            assert!(cells.iter().any(|cell| canvas.palette.rgb_of(cell.bg) == faces::SEARCH_SELECTED_RESULT.bg));
            assert!((layout.rects.body.y..layout.rects.body.y + layout.rects.body.height).any(|row| canvas.row(row).iter().any(|cell| canvas.palette.rgb_of(cell.bg) == faces::SEARCH_MATCH.bg)), "other native matches cover the region");
            assert!(region_cell_count(&runtime, layout.rects.body) > 0);
        }
    }
}

#[test]
fn region_markdown_help_and_comment_link_rows_use_proved_cells() {
    for width in [100, 54] {
        let fixture = Fixture::new("region-providers");
        let mut runtime = session_around(
            document_navigation("# Heading\n\nParagraph with **emphasis**, [label](target.md), and enough ordinary words to wrap over the narrow viewport while the region stays on the visible text.\n\n## Next\nOther paragraph.\n", "region.md", width), fixture.path(""), width, TEST_MINIMUM);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
        publish_checked(&mut runtime, "Markdown region");
        assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 30);
        let (data, navigation, _, display) = runtime.session_data();
        navigation.open_generated(Path::new(HELP_PATH), &data, display.requested.width, display.requested.height);
        runtime.navigation.finish_generated_for_test(width, 30);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
        // Help's generated title is stored after its body; byte order for a
        // whole-buffer mark across that title is C1438. Exercise body bytes here.
        runtime.navigation.selected_view_mut().command_move(0, false);
        publish_checked(&mut runtime, "help region");
        assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 30);

        let path = fixture.path("linked.rs");
        fs::write(&path, "// [[https://example.com][linked label]] with surrounding words\nfn main() { let value = 42; }\n").unwrap();
        let mut runtime = rust_session_from_path(&fixture, width, path);
        settle_highlighting(&mut runtime);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
        publish_checked(&mut runtime, "source comment link region");
        let canvas = &runtime.frame.display.canvas;
        let row = (0..canvas.height()).find(|row| canvas.row_text(*row).contains("linked label")).unwrap();
        let body = runtime.frame.display.presented.rects.body;
        assert!(region_cell_count(&runtime, Rect { y: row, height: 1, ..body }) > 10, "comment-link literal runs shade their copied label");
    }
}

#[test]
fn region_folded_and_narrowed_rows_keep_their_projection_bounds() {
    for width in [100, 54] {
        let fixture = Fixture::new("region-fold-narrow");
        fs::write(fixture.path("a.org"), "#+STARTUP: showall\n* Top\nOpening paragraph.\n** Hidden\nSecret body not on a folded screen.\n** Visible\nVisible paragraph.\n* Outside\nOutside paragraph.\n").unwrap();
        let mut runtime = session(&fixture, width);
        let text = runtime.navigation.app.buffer.prepared_document().to_string();
        runtime.navigation.selected_view_mut().put_character_point(text.find("Visible paragraph.").unwrap() + 4);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::SetMark, false);
        let app = &mut runtime.navigation.app;
        let row = app.view.plain_rows().position(|row| row.contains("Hidden")).unwrap();
        app.set_point_row(row);
        app.set_fold(Some(true));
        runtime.navigation.selected_view_mut().put_character_point(text.find("Hidden").unwrap() + 2);
        publish_checked(&mut runtime, "region across a fold");
        let body = runtime.frame.display.presented.rects.body;
        assert_region_columns(&runtime, "Hidden", body.x + 5..body.x + body.width);
        assert_region_columns(&runtime, "Visible paragraph.", body.x + 3..body.x + 7);
        assert!((body.y..body.y + body.height).all(|row| !runtime.frame.display.canvas.row_text(row).contains("Secret body")));
        let startup = runtime.navigation.app.buffer.prepared_document().whole();
        super::super::run_narrowing(&mut runtime.navigation, &startup, None,
            ViewCommand::NarrowToSubtree, runtime.frame.display.requested);
        if runtime.navigation.staging() { land_stage(&mut runtime); }
        publish_checked(&mut runtime, "region inside narrowing");
        let body = runtime.frame.display.presented.rects.body;
        assert_region_columns(&runtime, "Hidden", body.x + 5..body.x + body.width);
        assert!((body.y..body.y + body.height).all(|row| !runtime.frame.display.canvas.row_text(row).contains("Outside")));
    }
}

#[test]
fn region_covers_generated_appearance_background_and_keeps_foreground() {
    for width in [100, 54] {
        let fixture = Fixture::new("region-appearance");
        let projection = write_blocks(&[OrgBlock::StyledLiteral(vec![
            StyledLine { text: "chart heading".into(), faces: vec![], actions: vec![] },
            StyledLine { text: "appearance target".into(), faces: vec![SourceFace {
                start: 0, end: 17, face: faces::LINK, background: Some(faces::SEARCH_SELECTED_RESULT),
            }], actions: vec![] },
            StyledLine { text: "chart footer".into(), faces: vec![], actions: vec![] },
        ])], width);
        let document = OutlineDocument::from_projection(&INSPECTION_MODE, projection).unwrap();
        let path = fixture.path("chart.org");
        let navigation = Navigation::new(App::from_document(&document, &path, width, 30), None, false, path);
        let mut runtime = session_around(navigation, fixture.path(""), width, TEST_MINIMUM);
        mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::MarkWholeBuffer, false);
        publish_checked(&mut runtime, "region over producer appearance");
        let canvas = &runtime.frame.display.canvas;
        let (row, col) = (0..canvas.height()).find_map(|row| canvas.row_text(row).find("appearance target").map(|col| (row, col))).unwrap();
        for cell in &canvas.row(row)[col..col + 17] {
            assert_eq!(canvas.palette.rgb_of(cell.bg), faces::REGION.bg);
            assert_eq!(canvas.palette.rgb_of(cell.fg), faces::LINK.fg);
        }
    }
}

fn card_region_session(fixture: &Fixture, width: usize) -> SessionRuntime {
    session_around(document_navigation(REGION_CARD, "notes/C9001/index.org", width),
        fixture.path(""), width, TEST_MINIMUM)
}

#[test]
fn generated_title_region_stops_in_the_first_body_paragraph() {
    for width in [100, 54] {
        for drawers in [false, true] {
            let fixture = Fixture::new("region-card-order");
            let mut runtime = card_region_session(&fixture, width);
            runtime.lay_out_windows(ScreenSize { width, height: 48 });
            let app = &mut runtime.navigation.app;
            app.show_drawers = drawers;
            app.reflow(width, 48);
            let document = app.buffer.prepared_document();
            let start = Region::new(document.generated().unwrap()).title().unwrap().key.0;
            let local = REGION_CARD.find("First paragraph.").unwrap() + 5;
            let end = document.prepared_range(local..local).start;
            runtime.navigation.selected_view_mut().put_character_point(start);
            mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::SetMark, false);
            runtime.navigation.selected_view_mut().put_character_point(end);
            for reversed in [false, true] {
                if reversed {
                    mark_state::run(runtime.navigation.selected_view_mut(), ViewCommand::ExchangePointAndMark, false);
                }
                publish_checked(&mut runtime, "generated title into first paragraph");
                assert!(region_cell_count(&runtime, runtime.frame.display.presented.rects.body) > 0);
                assert_region_columns(&runtime, "Later paragraph.", 0..0);
            }
        }
    }
}
