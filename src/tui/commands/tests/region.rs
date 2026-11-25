use super::*;
use crate::mode::DIRECTORY_MODE;
use crate::tui::entry_view::Opening;
use crate::tui::mark_picker::{MarkPicker, Ring};
use crate::tui::navigation::{Leave, Return, Visit};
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
                runtime.activate_key_modes();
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
                        runtime.activate_key_modes();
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
