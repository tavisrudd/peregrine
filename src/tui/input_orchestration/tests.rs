use super::*;
use crate::tui::interaction_input::Stamp;
#[test]
fn burst_followers_are_accounted_and_unmatched_stamp_is_held() {
    let started = Instant::now();
    let down = || Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let observed = |id, event| {
        let kind = match event {
            Event::Resize(..) => super::super::interaction_statistics::Kind::Resize,
            _ => super::super::interaction_statistics::Kind::Key,
        };
        InputEvent::with_stamp(event, Some(Stamp { id, kind, started }))
    };
    let app = App::new("* Heading\nbody\n", Path::new("burst.org"), 100, 24);
    let mut tracker = interaction_timing::Tracker::default();
    tracker.enter(observed(1, down()), started);
    let mut events = [
        observed(2, down()),
        observed(
            3,
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Null,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
        ),
        observed(4, Event::Resize(54, 24)),
    ]
    .into_iter();
    let mut deferred = None;
    let count = collect_scroll_burst_with(
        ScrollBurst::Line(1),
        &mut deferred,
        &mut tracker,
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        app.frame_layout(),
        None,
        || Ok(events.next()),
    )
    .unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        deferred.take().unwrap().stamp.unwrap(),
        Stamp {
            id: 4,
            kind: super::super::interaction_statistics::Kind::Resize,
            started
        }
    );
    assert_eq!(tracker.statistics.snapshot(80).version, 2);
    tracker.complete(Instant::now(), true, false);
    assert_eq!(tracker.statistics.snapshot(80).version, 3);
}

#[test]
fn named_burst_followers_resolve_without_allocating_and_keep_their_event_ids() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
    let started = Instant::now();
    let events = [
        (KeyCode::Down, ViewCommand::LineDown, "next-line"),
        (
            KeyCode::PageDown,
            ViewCommand::HalfPageDown,
            "scroll-up-half-command",
        ),
        (
            KeyCode::PageUp,
            ViewCommand::HalfPageUp,
            "scroll-down-half-command",
        ),
    ];
    let mut tracker = interaction_timing::Tracker::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for (index, (code, expected, name)) in events.into_iter().enumerate() {
            let id = index as u64 + 10;
            let event = InputEvent::with_stamp(
                Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                Some(Stamp {
                    id,
                    kind: interaction_statistics::Kind::Key,
                    started,
                }),
            );
            let resolved = resolved_scroll_command(&keymap, &event.event).unwrap();
            assert_eq!(resolved, expected);
            std::assert_matches!(
                super::super::interaction_context::input_command_record(&event, resolved),
                Some(crate::event_trace::Record::Command { context, name: captured, .. })
                    if context.event_id == crate::event_trace::EventId(id) && captured == name
            );
            super::super::interaction_context::input_command(&event, resolved);
            tracker.absorb(event, started);
            assert_eq!(
                tracker.current_context().unwrap().event_id,
                crate::event_trace::EventId(id)
            );
        }
        tracker.complete(started, true, false);
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        tracker.statistics.count(
            interaction_statistics::Kind::Key,
            interaction_statistics::Outcome::Coalesced
        ),
        2
    );
    assert_eq!(
        tracker.statistics.count(
            interaction_statistics::Kind::Key,
            interaction_statistics::Outcome::Presented
        ),
        1
    );
}
