use super::*;
use crate::mode::DIRECTORY_MODE;
use crate::tui::cursor_dispatch::{replay_stage_command, run as run_cursor};
use crate::tui::entry_view::Opening;
use crate::tui::frame_present::{self, PresentFacets};
use crate::tui::frame_state::SearchCommandOwner;
use crate::tui::mark_picker::{MarkPicker, Ring};
use crate::tui::navigation::{Leave, Return, Visit};
use crate::tui::presenter::clipboard_sequence;
use crate::tui::visibility_dispatch::run_visibility_command;
use crate::wake::WORKER_RESULTS;
use crate::worker::ui_channel;
use crossterm::event::Event;
use std::time::{Duration, Instant};

#[test]
fn region_commands_share_behavior_in_document_and_source_windows() {
    for create in [session, rust_session] {
        let fixture = Fixture::new("region-commands");
        let mut runtime = create(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        let initial = runtime.navigation.selected_view().command_mark().unwrap();
        locals
            .run(&mut runtime, Command::ExchangePointAndMark, named())
            .unwrap();
        assert_eq!(
            runtime.navigation.selected_view().echo_message().unwrap().0,
            "No mark set in this buffer"
        );
        locals.run(&mut runtime, Command::SetMark, named()).unwrap();
        let marks = runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .clone();
        assert!(marks.active());
        assert_eq!(marks.last(), Some(initial.clone()));
        locals
            .run(
                &mut runtime,
                Command::SetMark,
                Invocation {
                    repeated: true,
                    ..named()
                },
            )
            .unwrap();
        assert!(!marks.active());
        locals
            .run(
                &mut runtime,
                Command::SetMark,
                Invocation {
                    repeated: true,
                    ..named()
                },
            )
            .unwrap();
        assert!(marks.active());
        assert!(
            runtime
                .navigation
                .selected_view_mut()
                .selected_named_command(Command::LineDown)
        );
        assert!(
            !runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&initial)
        );
        locals.run(&mut runtime, Command::End, named()).unwrap();
        let end = runtime.navigation.selected_view().command_mark().unwrap();
        assert!(!end.same_location(&initial));
        assert_eq!(
            marks.last(),
            Some(initial.clone()),
            "automatic jump must keep active anchor"
        );
        locals
            .run(&mut runtime, Command::ExchangePointAndMark, named())
            .unwrap();
        assert!(
            runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&initial)
        );
        assert_eq!(marks.last(), Some(end));
        locals
            .run(&mut runtime, Command::MarkWholeBuffer, named())
            .unwrap();
        assert!(marks.active());
        assert!(
            runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&initial)
        );
        assert!(!marks.last().unwrap().same_location(&initial));
        locals
            .run(&mut runtime, Command::DeactivateMark, named())
            .unwrap();
        assert!(!marks.active());
        let anchor = marks.last();
        locals
            .run(&mut runtime, Command::LineDown, named())
            .unwrap();
        assert!(!marks.active());
        assert_eq!(marks.last(), anchor);
        locals.run(&mut runtime, Command::SetMark, named()).unwrap();
        let target = marks.last().unwrap();
        let history = marks.snapshot();
        let next = history[history.len() - 2].clone();
        locals.run(&mut runtime, Command::PopMark, named()).unwrap();
        assert!(
            runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&target)
        );
        assert_eq!(marks.last(), Some(next));
        assert!(!marks.active());
    }
}

#[test]
fn region_survives_nonpreserving_burial_and_picker_order_stays_stable() {
    let fixture = Fixture::new("region-burial");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let key = runtime.navigation.key();
    locals.run(&mut runtime, Command::End, named()).unwrap();
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    let marks = runtime
        .navigation
        .selected_view()
        .region_marks()
        .unwrap()
        .clone();
    let anchor = marks.last();
    assert!(marks.snapshot().len() > 1);
    assert_eq!(runtime.frame.selection.windows().len(), 1);
    let history = marks.snapshot();
    let before = [Ring::Buffer, Ring::Global].map(|ring| {
        (
            ring,
            MarkPicker::new(&runtime.navigation, &locals.source, ring).candidates,
        )
    });
    show(&mut runtime, &fixture, "b.org");
    assert!(marks.active());
    assert_eq!(
        marks.snapshot(),
        history,
        "burial preserves the current mark and all older local marks"
    );
    let original = runtime.navigation.reuse(&key).unwrap();
    runtime
        .navigation
        .switch_buffer(key.clone(), original, Leave::BACK);
    assert!(
        runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .active()
    );
    assert_eq!(
        runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .last(),
        anchor
    );
    locals
        .run(&mut runtime, Command::DeactivateMark, named())
        .unwrap();
    show(&mut runtime, &fixture, "b.org");
    let original = runtime.navigation.reuse(&key).unwrap();
    runtime
        .navigation
        .switch_buffer(key.clone(), original, Leave::BACK);
    assert!(!marks.active());
    assert_eq!(marks.last(), anchor);
    for (ring, before) in before {
        let after = MarkPicker::new(&runtime.navigation, &locals.source, ring).candidates;
        let relevant: Vec<_> = after
            .into_iter()
            .filter(|saved| saved.path == fixture.path("a.org"))
            .collect();
        assert_eq!(relevant, before);
    }
}

#[test]
fn split_windows_keep_independent_points_and_one_region_anchor() {
    let fixture = Fixture::new("region-split");
    let mut runtime = session(&fixture, 160);
    let mut locals = Locals::new(&runtime);
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    let marks = runtime
        .navigation
        .selected_view()
        .region_marks()
        .unwrap()
        .clone();
    let anchor = marks.last();
    assert!(marks.active());
    assert!(anchor.is_some());
    locals
        .run(&mut runtime, Command::SplitWindowRight, named())
        .unwrap();
    runtime.navigation.assert_live_mark_writers_bound();
    locals.run(&mut runtime, Command::End, named()).unwrap();
    let first = runtime.navigation.selected_view().command_mark();
    locals
        .run(&mut runtime, Command::OtherWindow, named())
        .unwrap();
    runtime.navigation.assert_live_mark_writers_bound();
    let peer = runtime.navigation.selected_view().region_marks().unwrap();
    assert!(peer.shares_storage(&marks));
    assert_eq!(peer.last(), anchor);
    assert_ne!(runtime.navigation.selected_view().command_mark(), first);
    locals
        .run(&mut runtime, Command::DeactivateMark, named())
        .unwrap();
    assert!(!marks.active());
}

#[test]
fn region_runtime_mode_activation_and_dispatch_allocate_nothing() {
    for create in [session, rust_session] {
        for width in [100, 54] {
            let fixture = Fixture::new("region-runtime-dispatch");
            let mut runtime = create(&fixture, width);
            let mut locals = Locals::new(&runtime);
            locals.run(&mut runtime, Command::SetMark, named()).unwrap();
            let marks = runtime
                .navigation
                .selected_view()
                .region_marks()
                .unwrap()
                .clone();
            for active in [true, false] {
                marks.activate(active);
                let maps = &mut runtime.frame.input;
                activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
                let expected = if active {
                    Command::DeactivateMark
                } else {
                    Command::MenuCancel
                };
                assert_eq!(
                    runtime
                        .frame
                        .input
                        .keymap
                        .resolve_single(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
                    Resolution::Command(expected)
                );
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..100 {
                        let maps = &mut runtime.frame.input;
                        activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
                        std::hint::black_box(runtime.frame.input.keymap.resolve_single(
                            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
                        ));
                    }
                });
                assert_eq!(allocations, 0, "region active={active} at width {width}");
            }
        }
    }
}

#[test]
fn region_commands_refuse_directory_buffers_without_mark_capability() {
    let fixture = Fixture::new("region-directory");
    let mut runtime = session(&fixture, 100);
    let opening = Opening::start(
        &runtime.navigation,
        &DIRECTORY_MODE,
        fixture.path("a.org").parent().unwrap().to_owned(),
        runtime.frame.display.requested,
    )
    .unwrap();
    let due = Instant::now() + Duration::from_secs(10);
    while opening.poll(&mut runtime.navigation).is_none() {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut locals = Locals::new(&runtime);
    for command in [
        Command::SetMark,
        Command::ExchangePointAndMark,
        Command::MarkWholeBuffer,
    ] {
        locals.run(&mut runtime, command, named()).unwrap();
        assert_eq!(
            runtime.navigation.selected_view().echo_message().unwrap().0,
            "No mark set in this buffer"
        );
        assert!(runtime.navigation.selected_view().region_marks().is_none());
    }
}

#[test]
fn global_mark_command_rotates_without_changing_local_marks() {
    let fixture = Fixture::new("global-mark-command");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    let local = runtime
        .navigation
        .selected_view()
        .region_marks()
        .unwrap()
        .clone();
    let local_before = local.capture();
    show(&mut runtime, &fixture, "b.org");
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    fs::write(
        fixture.path("c.org"),
        "* Release checklist\nConfirm parser review and publish the release notes.\n",
    )
    .unwrap();
    show(&mut runtime, &fixture, "c.org");
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    let global = runtime.navigation.global_marks.snapshot();
    assert_eq!(global.len(), 3);
    for expected in [&global[2], &global[1], &global[0], &global[2]] {
        locals
            .run(&mut runtime, Command::PopGlobalMark, named())
            .unwrap();
        if let Some(pending) = locals.pending_visit.take() {
            let size = runtime.frame.display.requested;
            runtime.navigation.finish_visit_for_test(
                Visit::Pending(pending),
                size.width,
                size.height,
            );
        }
        assert_eq!(runtime.navigation.current_path, expected.path);
        assert!(
            runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&expected.mark)
        );
        assert_eq!(runtime.navigation.global_marks.snapshot().len(), 3);
        assert_eq!(local.capture(), local_before);
        assert!(local.active());
    }
}

#[test]
fn mark_at_point_activates_without_pushing_and_whole_buffer_pushes_twice() {
    for create in [session, rust_session] {
        let fixture = Fixture::new("mark-command-history");
        let mut runtime = create(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        locals.run(&mut runtime, Command::SetMark, named()).unwrap();
        let marks = runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .clone();
        locals
            .run(&mut runtime, Command::DeactivateMark, named())
            .unwrap();
        let before = marks.capture();
        locals.run(&mut runtime, Command::SetMark, named()).unwrap();
        assert_eq!(marks.capture(), before);
        assert!(marks.active());
        let origin = runtime.navigation.selected_view().command_mark().unwrap();
        let count = marks.snapshot().len();
        locals
            .run(&mut runtime, Command::MarkWholeBuffer, named())
            .unwrap();
        let history = marks.snapshot();
        assert_eq!(history.len(), count + 2);
        assert!(history[history.len() - 2].same_location(&origin));
        assert!(!history.last().unwrap().same_location(&origin));
        assert!(marks.active());
    }
}

#[test]
fn failed_and_cancelled_global_visits_restore_ring_order() {
    let fixture = Fixture::new("global-mark-rollback");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    show(&mut runtime, &fixture, "b.org");
    locals.run(&mut runtime, Command::SetMark, named()).unwrap();
    let before = runtime.navigation.global_marks.snapshot();
    let saved = runtime.navigation.global_marks.rotate().unwrap();
    runtime.navigation.return_failed(saved, Return::GlobalMark);
    assert_eq!(runtime.navigation.global_marks.snapshot(), before);
    let saved = runtime.navigation.global_marks.rotate().unwrap();
    runtime.navigation.restore_return(saved, Return::GlobalMark);
    assert_eq!(runtime.navigation.global_marks.snapshot(), before);
    runtime
        .navigation
        .global_marks
        .edit(|ring| ring.truncate(1));
    let singleton = runtime.navigation.global_marks.snapshot();
    locals
        .run(&mut runtime, Command::PopGlobalMark, named())
        .unwrap();
    assert_eq!(runtime.navigation.global_marks.snapshot(), singleton);
}

fn shifted_edge() -> Invocation<'static> {
    Invocation {
        shift_translated: true,
        key: Some(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT)),
        ..named()
    }
}

#[test]
fn shift_selection_temporary_region_keeps_its_origin_and_ends_on_motion() {
    for create in [session, rust_session] {
        let fixture = Fixture::new("shift-region");
        let mut runtime = create(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        let origin = runtime.navigation.selected_view().command_mark().unwrap();
        let marks = runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .clone();
        locals
            .run(&mut runtime, Command::End, shifted_edge())
            .unwrap();
        assert!(marks.active(), "shift motion activates the region");
        assert_eq!(marks.last(), Some(origin.clone()));
        let local_count = marks.len();
        let global_count = runtime.navigation.global_marks.snapshot().len();
        assert_eq!(local_count, 1);
        assert_eq!(global_count, 1);
        locals
            .run(&mut runtime, Command::Start, shifted_edge())
            .unwrap();
        assert!(marks.active());
        assert_eq!(marks.last(), Some(origin.clone()));
        assert_eq!(marks.len(), local_count);
        assert_eq!(
            runtime.navigation.global_marks.snapshot().len(),
            global_count
        );
        locals.run(&mut runtime, Command::PopMark, named()).unwrap();
        assert!(!marks.active());
        assert_eq!(marks.last(), Some(origin));
        locals
            .run(&mut runtime, Command::End, shifted_edge())
            .unwrap();
        locals.run(&mut runtime, Command::Start, named()).unwrap();
        assert!(!marks.active(), "ordinary motion ends a temporary region");
    }
}

#[test]
fn shift_selection_explicit_region_survives_both_motion_kinds() {
    for create in [session, rust_session] {
        let fixture = Fixture::new("shift-explicit-region");
        let mut runtime = create(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        locals.run(&mut runtime, Command::SetMark, named()).unwrap();
        let marks = runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .clone();
        let origin = marks.last();
        for invocation in [shifted_edge(), named()] {
            locals.run(&mut runtime, Command::End, invocation).unwrap();
            assert!(marks.active());
            assert_eq!(marks.last(), origin);
        }
    }
}

#[test]
fn shift_selection_waits_for_the_staged_document_before_activation() {
    for (command, code) in [
        (Command::End, KeyCode::End),
        (Command::LineDown, KeyCode::Down),
    ] {
        let fixture = Fixture::new("shift-stage");
        let mut runtime = session(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        let origin = runtime.navigation.selected_view().command_mark().unwrap();
        let marks = runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .clone();
        let (_sender, receiver) = ui_channel(WORKER_RESULTS);
        runtime.navigation.stage_rx = Some(receiver.into());
        let key = KeyEvent::new(code, KeyModifiers::SHIFT);
        let invocation = Invocation {
            key: Some(key),
            ..shifted_edge()
        };
        runtime.frame.input.admit_controller();
        locals.run(&mut runtime, command, invocation).unwrap();
        assert!(!marks.active(), "no activation against staged preview");
        assert_eq!(
            runtime.navigation.stage_wait.map(|d| d.command),
            Some(command)
        );
        assert!(
            runtime
                .navigation
                .selected_view()
                .command_mark()
                .unwrap()
                .same_location(&origin)
        );
        runtime.navigation.stage_rx = None;
        replay_stage_command(&mut runtime);
        assert!(runtime.navigation.stage_wait.is_none());
        let mut event = runtime.frame.input.deferred_event.take().unwrap();
        assert_eq!(event.event, Event::Key(key));
        runtime.frame.input.admit_input(&mut event);
        assert_eq!(
            runtime.frame.input.resolve_key(key, true),
            Resolution::Command(command)
        );
        let shift_translated = runtime.frame.input.shift_translated;
        assert!(shift_translated, "replay retains translation");
        locals
            .run(
                &mut runtime,
                command,
                Invocation {
                    shift_translated,
                    key: Some(key),
                    ..named()
                },
            )
            .unwrap();
        assert!(marks.active());
        assert_eq!(marks.last(), Some(origin));
    }
}

#[test]
fn shift_selection_focused_tree_does_not_activate_contents() {
    let fixture = Fixture::new("shift-tree");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    runtime.navigation.selected_view_mut().set_tree_focus(true);
    assert!(runtime.navigation.selected_view().tree_focused());
    locals
        .run(&mut runtime, Command::End, shifted_edge())
        .unwrap();
    assert!(
        !runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .active()
    );
}

#[test]
fn shift_selection_page_keys_move_point_through_the_named_motion_path() {
    for create in [session, rust_session] {
        for width in [100, 54] {
            for (code, command) in [
                (KeyCode::PageDown, Command::HalfPageDown),
                (KeyCode::PageUp, Command::HalfPageUp),
            ] {
                let fixture = Fixture::new("shift-page");
                let mut runtime = create(&fixture, width);
                let mut locals = Locals::new(&runtime);
                if code == KeyCode::PageUp {
                    locals.run(&mut runtime, Command::End, named()).unwrap();
                }
                let before = runtime.navigation.selected_view().command_mark().unwrap();
                let key = KeyEvent::new(code, KeyModifiers::SHIFT);
                locals
                    .run(
                        &mut runtime,
                        command,
                        Invocation {
                            key: Some(key),
                            shift_translated: true,
                            ..named()
                        },
                    )
                    .unwrap();
                assert!(
                    !runtime
                        .navigation
                        .selected_view()
                        .command_mark()
                        .unwrap()
                        .same_location(&before),
                    "{command:?} at width {width}"
                );
                assert!(
                    runtime
                        .navigation
                        .selected_view()
                        .region_marks()
                        .unwrap()
                        .active()
                );
            }
        }
    }
}

#[test]
fn unshifted_paragraph_stage_replay_through_execute_keeps_its_landing() {
    for width in [100, 54] {
        for (command, code) in [
            (Command::ForwardParagraph, KeyCode::Down),
            (Command::BackwardParagraph, KeyCode::Up),
        ] {
            let fixture = Fixture::new("paragraph-stage-replay");
            let mut runtime = session(&fixture, width);
            let mut expected = session(&fixture, width);
            let mut locals = Locals::new(&runtime);
            let mut control = Locals::new(&expected);
            if command == Command::BackwardParagraph {
                locals.run(&mut runtime, Command::End, named()).unwrap();
                control.run(&mut expected, Command::End, named()).unwrap();
            }
            let origin = runtime.navigation.selected_view().character_hit();
            let key = KeyEvent::new(code, KeyModifiers::CONTROL);
            control
                .run(
                    &mut expected,
                    command,
                    Invocation {
                        key: Some(key),
                        ..named()
                    },
                )
                .unwrap();
            let landing = expected.navigation.selected_view().character_hit();
            assert_ne!(landing, origin, "the paragraph control must move");
            let (_sender, receiver) = ui_channel(WORKER_RESULTS);
            runtime.navigation.stage_rx = Some(receiver.into());
            let screen = runtime.frame.display.requested;
            assert_eq!(
                run_visibility_command(
                    &mut runtime.navigation,
                    &locals.source,
                    None,
                    command,
                    screen,
                    Some(key)
                ),
                None
            );
            replay_stage_command(&mut runtime);
            assert_eq!(
                runtime.navigation.stage_wait.map(|d| d.command),
                Some(command)
            );
            assert_eq!(runtime.navigation.selected_view().character_hit(), origin);
            assert!(runtime.frame.input.deferred_command.is_none());
            runtime.navigation.stage_rx = None;
            replay_stage_command(&mut runtime);
            assert!(runtime.navigation.stage_wait.is_none());
            let mut event = runtime.frame.input.deferred_event.take().unwrap();
            assert_eq!(event.event, Event::Key(key));
            runtime.frame.input.admit_input(&mut event);
            assert_eq!(
                runtime.frame.input.resolve_key(key, true),
                Resolution::Command(command)
            );
            assert!(!runtime.frame.input.shift_translated);
            locals
                .run(
                    &mut runtime,
                    command,
                    Invocation {
                        key: Some(key),
                        ..named()
                    },
                )
                .unwrap();
            assert_eq!(runtime.navigation.selected_view().character_hit(), landing);
            assert!(
                !runtime
                    .navigation
                    .selected_view()
                    .region_marks()
                    .unwrap()
                    .active()
            );
        }
    }
}

#[test]
fn shift_selection_held_cursor_does_not_stamp_an_absent_stage_wait() {
    let fixture = Fixture::new("held-cursor-shift-stage");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    runtime.frame.input.admit_controller();
    run_cursor(
        &mut runtime,
        Command::LineDown,
        Some(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
    );
    assert!(
        runtime.frame.input.pending_cursor.is_some(),
        "unpainted correspondence holds the cursor run"
    );
    let (_sender, receiver) = ui_channel(WORKER_RESULTS);
    runtime.navigation.stage_rx = Some(receiver.into());
    locals
        .run(
            &mut runtime,
            Command::LineDown,
            Invocation {
                key: Some(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
                ..shifted_edge()
            },
        )
        .unwrap();
    assert!(runtime.frame.input.pending_cursor.is_some());
    assert!(
        runtime.navigation.stage_wait.is_none(),
        "the held run does not create a separate stage wait"
    );
    assert!(
        !runtime
            .navigation
            .stage_wait
            .is_some_and(|d| d.shift_translated),
        "translation belongs only to an actual stage wait"
    );
    assert!(
        !runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .active()
    );
}

fn present_region_selection(runtime: &mut SessionRuntime) {
    let draft = frame_present::prepare_owned(runtime, false, false)
        .unwrap()
        .expect("region frame ready");
    frame_present::publish(
        PresentFacets {
            navigation: &mut runtime.navigation,
            frame: &mut runtime.frame,
            messages: &mut runtime.messages,
        },
        &mut TestOutput::new(),
        draft,
        None,
    )
    .unwrap();
}

#[test]
fn region_copy_alt_w_consumes_a_temporary_shift_selection() {
    for width in [100, 54] {
        for (create, needle, expected) in [
            (
                session as fn(&Fixture, usize) -> SessionRuntime,
                "Bring",
                "Bri",
            ),
            (rust_session, "let item", "let"),
        ] {
            let fixture = Fixture::new("shift-copy");
            fs::write(fixture.path("a.org"), "* Packing\nBring *boots*.\n").unwrap();
            let mut runtime = create(&fixture, width);
            let mut locals = Locals::new(&runtime);
            let view = runtime.navigation.selected_view_mut();
            let byte = view.command_source().unwrap().0.find(needle).unwrap();
            view.command_move(byte, false);
            let marks = view.region_marks().unwrap().clone();
            present_region_selection(&mut runtime);
            let key = KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT);
            for _ in 0..3 {
                runtime.frame.input.admit_controller();
                let maps = &mut runtime.frame.input;
                activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
                let Resolution::Command(command) = runtime.frame.input.resolve_key(key, false)
                else {
                    panic!("shift motion resolves");
                };
                assert!(runtime.frame.input.shift_translated);
                locals
                    .run(
                        &mut runtime,
                        command,
                        Invocation {
                            key: Some(key),
                            shift_translated: true,
                            ..named()
                        },
                    )
                    .unwrap();
                present_region_selection(&mut runtime);
            }
            assert!(marks.temporary());
            let maps = &mut runtime.frame.input;
            activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
            let copy = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT);
            assert_eq!(
                runtime.frame.input.resolve_key(copy, false),
                Resolution::Command(Command::KillRingSave)
            );
            locals
                .run(
                    &mut runtime,
                    Command::KillRingSave,
                    Invocation {
                        key: Some(copy),
                        ..named()
                    },
                )
                .unwrap();
            assert_eq!(
                locals.captured_output.borrow().bytes,
                clipboard_sequence(expected).unwrap()
            );
            assert!(!marks.active());
            assert!(!marks.temporary());
            assert!(marks.last().is_some());
        }
    }
}

#[test]
fn shift_selection_pending_search_release_extends_the_region() {
    for create in [session, rust_session] {
        for width in [100, 54] {
            let fixture = Fixture::new("shift-search-release");
            let mut runtime = create(&fixture, width);
            let mut locals = Locals::new(&runtime);
            let origin = runtime.navigation.selected_view().command_mark().unwrap();
            let marks = runtime
                .navigation
                .selected_view()
                .region_marks()
                .unwrap()
                .clone();
            let owner = SearchCommandOwner {
                runtime: runtime
                    .navigation
                    .displayed_identity
                    .as_ref()
                    .unwrap()
                    .runtime()
                    .unwrap(),
                window: runtime.navigation.selected_window_ref(),
                generation: 1,
            };
            let key = KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT);
            assert_eq!(
                runtime.frame.input.resolve_key(key, false),
                Resolution::Command(Command::End)
            );
            assert!(runtime.frame.input.shift_translated);
            runtime
                .frame
                .input
                .hold_search_command(owner, Command::End, Event::Key(key), false);
            assert!(
                !runtime
                    .frame
                    .input
                    .release_search_command(Some(owner), false)
            );
            assert!(!marks.active());
            let plain = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
            assert_eq!(
                runtime.frame.input.resolve_key(plain, false),
                Resolution::Command(Command::ForwardChar)
            );
            assert!(!runtime.frame.input.shift_translated);
            assert!(
                runtime
                    .frame
                    .input
                    .release_search_command(Some(owner), true)
            );
            let mut event = runtime.frame.input.deferred_event.take().unwrap();
            assert_eq!(event.event, Event::Key(key));
            runtime.frame.input.admit_input(&mut event);
            assert_eq!(
                runtime.frame.input.resolve_key(key, true),
                Resolution::Command(Command::End)
            );
            let shift_translated = runtime.frame.input.shift_translated;
            assert!(shift_translated);
            locals
                .run(
                    &mut runtime,
                    Command::End,
                    Invocation {
                        key: Some(key),
                        shift_translated,
                        ..named()
                    },
                )
                .unwrap();
            assert!(marks.active());
            assert_eq!(marks.last(), Some(origin.clone()));
            assert!(
                !runtime
                    .navigation
                    .selected_view()
                    .command_mark()
                    .unwrap()
                    .same_location(&origin)
            );
        }
    }
}
