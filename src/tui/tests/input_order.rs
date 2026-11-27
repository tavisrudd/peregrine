fn frame_echo() -> FrameEcho {
    FrameEcho {
        test_clock: Default::default(),
        last_path: None,
        notice: None,
        pulse: None,
        last_position_key: None,
        position_notice: None,
        last_position_phase: 0,
        mtime_notice: None,
        last_mtime_phase: 0,
        position: String::new(),
        position_label: String::new(),
        mtime: String::new(),
        line: String::new(),
    }
}

#[test]
fn input_choice_keeps_event_provenance_command_pair_and_follower_order() {
    let mut runtime = frame(0, 100);
    let original = KeyEvent::new_with_kind(
        KeyCode::Char('o'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
    );
    let mut original = original;
    original.state = crossterm::event::KeyEventState::CAPS_LOCK;
    let paired = Event::Key(original);
    let early = Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    let first_follower = Event::Key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    let second_follower = Event::Key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    runtime.input.deferred_command = Some(ViewCommand::OtherWindow.into());
    runtime.input.deferred_event = Some(InputEvent::synthetic(paired.clone()));
    runtime
        .input
        .typeahead
        .extend([first_follower.clone(), second_follower.clone()].map(InputEvent::synthetic));
    assert!(!runtime.input.release_typeahead_if(true));
    assert_eq!(
        runtime.input.deferred_event,
        Some(InputEvent::synthetic(paired.clone()))
    );

    assert_eq!(
        runtime
            .input
            .take_input(Some((InputEvent::synthetic(early.clone()), false)), None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(early),
            from_deferred: false,
        }
    );
    assert_eq!(
        runtime.input.deferred_event,
        Some(InputEvent::synthetic(paired.clone()))
    );
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(paired.clone()),
            from_deferred: true,
        }
    );
    assert_eq!(
        runtime.input.resolve_key(original, true),
        KeyResolution::Command(ViewCommand::OtherWindow)
    );
    assert!(runtime.input.release_typeahead_if(true));
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(first_follower),
            from_deferred: true,
        }
    );
    assert!(runtime.input.release_typeahead_if(true));
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(second_follower),
            from_deferred: true,
        }
    );
    assert!(!runtime.input.release_typeahead_if(true));
}

#[test]
fn resize_does_not_consume_unkeyed_command_or_held_follower() {
    let mut runtime = frame(0, 100);
    let resize = Event::Resize(54, 30);
    let held = Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    runtime.input.deferred_command = Some(ViewCommand::OtherWindow.into());
    runtime
        .input
        .typeahead
        .push_back(InputEvent::synthetic(held.clone()));

    let super::super::input_orchestration::InputChoice::Event {
        event,
        from_deferred,
    } = runtime.input.take_input(None, Some(resize.clone()))
    else {
        panic!("real resize precedes deferred input");
    };
    assert_eq!(event.event, resize);
    assert_eq!(
        event.stamp.unwrap().kind,
        super::super::interaction_statistics::Kind::Resize
    );
    assert!(!from_deferred);
    assert_eq!(
        runtime.input.deferred_command.map(|d| d.command),
        Some(ViewCommand::OtherWindow)
    );
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Named(ViewCommand::OtherWindow)
    );
    assert!(!runtime.input.release_typeahead_if(false));
    assert!(runtime.input.release_typeahead_if(true));
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(held),
            from_deferred: true,
        }
    );
}

#[test]
fn input_polling_does_not_read_past_deferred_work_and_idle_path_is_allocation_free() {
    let mut runtime = frame(0, 100);
    let original = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    let held = Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    runtime.input.deferred_command = Some(ViewCommand::OtherWindow.into());
    runtime.input.deferred_event = Some(InputEvent::synthetic(original.clone()));
    runtime
        .input
        .typeahead
        .push_back(InputEvent::synthetic(held.clone()));
    let mut polls = 0;
    let mut reads = 0;

    assert_eq!(
        runtime
            .input
            .poll_input(
                Duration::ZERO,
                |_| {
                    polls += 1;
                    Ok(true)
                },
                || {
                    reads += 1;
                    Ok(InputEvent::synthetic(held.clone()))
                }
            )
            .unwrap(),
        Some((InputEvent::synthetic(original), true))
    );
    assert_eq!((polls, reads), (0, 0));
    assert_eq!(
        runtime
            .input
            .poll_input(
                Duration::ZERO,
                |_| {
                    polls += 1;
                    Ok(true)
                },
                || {
                    reads += 1;
                    Ok(InputEvent::synthetic(held.clone()))
                }
            )
            .unwrap(),
        None,
        "the unkeyed continuation owns the next turn"
    );
    assert_eq!((polls, reads), (0, 0));
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Named(ViewCommand::OtherWindow)
    );

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(runtime
                .input
                .poll_input(
                    Duration::ZERO,
                    |_| Ok(false),
                    || { unreachable!("read follows a false poll") }
                )
                .unwrap()
                .is_none());
        }
    });
    assert_eq!(allocations, 0, "idle input arbitration");
    assert_eq!(
        runtime.input.typeahead.front(),
        Some(&InputEvent::synthetic(held.clone()))
    );

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert_eq!(
                runtime.input.take_input(None, None),
                super::super::input_orchestration::InputChoice::ReadTerminal
            );
        }
    });
    assert_eq!(allocations, 0, "idle input selection");
}

#[test]
fn resize_provenance_tracks_the_event_waiting_before_selection() {
    let mut runtime = frame(0, 100);
    runtime.input.deferred_event = Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
        KeyCode::Char('d'),
        KeyModifiers::CONTROL,
    ))));
    runtime.input.deferred_command = Some(ViewCommand::OtherWindow.into());
    let resize = Event::Resize(54, 30);

    let super::super::input_orchestration::InputChoice::Event {
        event,
        from_deferred,
    } = runtime.input.take_input(None, Some(resize.clone()))
    else {
        panic!("real resize precedes deferred input");
    };
    assert_eq!(event.event, resize);
    assert_eq!(
        event.stamp.unwrap().kind,
        super::super::interaction_statistics::Kind::Resize
    );
    assert!(from_deferred);
    assert_eq!(
        runtime.input.deferred_command.map(|d| d.command),
        Some(ViewCommand::OtherWindow)
    );
    assert!(!runtime.input.release_typeahead_if(true));
    assert!(runtime.input.deferred_event.is_some());
}

#[test]
fn link_preview_poll_precedes_the_longer_notice_wait() {
    let runtime = frame(0, 100);
    let mut echo = frame_echo();
    echo.notice = Some((
        "notice".to_owned(),
        Some(Instant::now() + Duration::from_secs(1)),
    ));
    let mut waits = Vec::new();

    let ready = super::super::input_orchestration::wait_for_input(
        &runtime.input,
        &echo,
        &InputPace::default(),
        super::super::input_orchestration::OwnerWaits {
            link_preview: true,
            startup_buffers: false,
        },
        |timeout| {
            waits.push(timeout);
            Ok(true)
        },
        || None,
        || false,
    )
    .unwrap();

    assert!(ready);
    assert_eq!(waits.len(), 2);
    assert_eq!(waits[0], Duration::from_millis(1));
    assert!(waits[1] <= Duration::from_millis(100));
}

#[test]
fn expired_notice_stops_before_later_readiness_owners() {
    let runtime = frame(0, 100);
    let mut echo = frame_echo();
    echo.notice = Some((
        "expired".to_owned(),
        Some(Instant::now() - Duration::from_millis(1)),
    ));
    let mut polls = 0;

    let ready = super::super::input_orchestration::wait_for_input(
        &runtime.input,
        &echo,
        &InputPace::default(),
        super::super::input_orchestration::OwnerWaits {
            link_preview: false,
            startup_buffers: true,
        },
        |_| {
            polls += 1;
            Ok(true)
        },
        || Some(Duration::from_millis(16)),
        || true,
    )
    .unwrap();

    assert!(!ready);
    assert_eq!(polls, 0, "later owners wait until notice expiry is handled");
}

#[test]
fn prefix_deadline_false_poll_prevents_later_owner_polls() {
    let mut runtime = frame(0, 100);
    runtime.input.input_deadline = Some(super::super::frame_state::InputDeadline::Prefix(Instant::now() + Duration::from_secs(1)));
    let mut echo = frame_echo();
    echo.notice = Some((
        "notice".to_owned(),
        Some(Instant::now() + Duration::from_secs(1)),
    ));
    let mut waits = Vec::new();

    let ready = super::super::input_orchestration::wait_for_input(
        &runtime.input,
        &echo,
        &InputPace::default(),
        super::super::input_orchestration::OwnerWaits {
            link_preview: true,
            startup_buffers: true,
        },
        |timeout| {
            waits.push(timeout);
            Ok(waits.len() == 1)
        },
        || Some(Duration::from_millis(16)),
        || true,
    )
    .unwrap();

    assert!(!ready);
    assert_eq!(waits.len(), 2, "prefix expiry short-circuits later waits");
    assert_eq!(waits[0], Duration::from_millis(1));
    assert!(waits[1] > Duration::ZERO);
}

#[test]
fn controller_backlog_uses_zero_poll_to_choose_admit_or_retry() {
    let runtime = frame(0, 100);
    let echo = frame_echo();
    for terminal_ready in [true, false] {
        let mut waits = Vec::new();
        let mut poll_count = 0;
        let ready = super::super::input_orchestration::wait_for_input(
            &runtime.input,
            &echo,
            &InputPace::default(),
            super::super::input_orchestration::OwnerWaits {
                link_preview: false,
                startup_buffers: true,
            },
            |timeout| {
                waits.push(timeout);
                poll_count += 1;
                Ok(poll_count == 1 || terminal_ready)
            },
            || None,
            || true,
        )
        .unwrap();

        assert_eq!(ready, terminal_ready);
        assert_eq!(
            waits,
            [Duration::from_millis(16), Duration::ZERO],
            "controller retries are preceded by a zero-time terminal probe"
        );
    }
}

#[test]
fn idle_wait_with_no_owners_or_echo_allocates_nothing() {
    let runtime = frame(0, 100);
    let echo = frame_echo();
    let pace = InputPace::default();

    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(super::super::input_orchestration::wait_for_input(
                &runtime.input,
                &echo,
                &pace,
                super::super::input_orchestration::OwnerWaits {
                    link_preview: false,
                    startup_buffers: false,
                },
                |_| unreachable!("there are no owners to poll"),
                || None,
                || false,
            )
            .unwrap());
        }
        0
    });

    assert_eq!(result, 0);
    assert_eq!(allocations, 0);
}

#[test]
fn terminal_input_waits_behind_older_typeahead() {
    let mut runtime = frame(0, 100);
    // Nothing queued: a fresh terminal key runs at once.
    assert!(!runtime.input.behind_typeahead(false));
    let older = Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
    runtime
        .input
        .typeahead
        .push_back(InputEvent::synthetic(older.clone()));
    // A key read between two releases of older keys must queue behind them;
    // the released keys themselves run.
    assert!(runtime.input.behind_typeahead(false));
    assert!(!runtime.input.behind_typeahead(true));
    assert!(runtime.input.release_typeahead_if(true));
    assert_eq!(
        runtime.input.take_input(None, None),
        super::super::input_orchestration::InputChoice::Event {
            event: InputEvent::synthetic(older),
            from_deferred: true,
        }
    );
    assert!(!runtime.input.behind_typeahead(false));
}
