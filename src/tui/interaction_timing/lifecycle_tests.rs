use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::Duration;

fn key(id: u64, started: Instant) -> InputEvent {
    InputEvent::with_stamp(
        Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        Some(Stamp {
            id,
            started,
            kind: Kind::Key,
        }),
    )
}

#[test]
fn preview_lifecycle_capture_enter_and_completion_allocate_nothing() {
    if !crate::test_fixtures::run_isolated(
        "tui::interaction_timing::lifecycle_tests::preview_lifecycle_capture_enter_and_completion_allocate_nothing",
        |_| {},
    ) {
        return;
    }
    let _reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let initiating = Context::root(trace::new_event_id());
    let _context = trace::context_guard(initiating);
    let _command = trace::command_guard(Some(trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "menu-next",
    }));
    let cause = trace::DeferredOwner::current();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for generation in 0..16 {
            let mut event =
                PreviewEvent::begin(super::super::window::WindowRef::PRIMARY, generation, cause)
                    .unwrap();
            {
                let _preview = event.enter();
                assert_eq!(trace::current(), Some(event.context));
                assert_eq!(
                    trace::current_command(),
                    Some(trace::CommandIdentity {
                        namespace: &["core"],
                        mode: None,
                        name: "menu-next",
                    })
                );
            }
            assert_eq!(trace::current(), Some(initiating));
            event.presented(generation, Instant::now());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn resident_observations_admit_only_real_events_without_growing() {
    let mut tracker = Tracker::default();
    assert!(tracker.observed.is_empty());
    assert!(tracker.pending.iter().all(Option::is_none));
    assert!(tracker.current_context().is_none());
    let capacity = tracker.observed.capacity();
    let now = Instant::now();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        // Reuse the placeholder IDs as real input, then churn well past
        // the live-observation bound without growing its allocation.
        for id in 0..(CAPACITY * 4) as u64 {
            tracker.enter(key(id, now), now);
            tracker.feedback(now, true);
            tracker.complete(now, true, false);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(tracker.observed.capacity(), capacity);
    assert!(tracker.observed.is_empty());
    assert_eq!(
        tracker.statistics.count(Kind::Key, Outcome::Presented),
        (CAPACITY * 4) as u64
    );
}

#[test]
fn diagnostic_admission_excludes_only_its_own_lifecycle_without_allocating() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(trace::new_event_id().0, now), now);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        tracker.exclude_statistics_command();
        tracker.feedback(now, true);
        tracker.complete(now, true, false);
    });
    assert_eq!(allocations, 0);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 0);
    tracker.enter(key(trace::new_event_id().0, now), now);
    tracker.feedback(now, true);
    tracker.complete(now, true, false);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
}

#[test]
fn animations_preserve_user_and_functional_timer_results_without_allocating() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    tracker.enter(key(trace::new_event_id().0, start), start);
    tracker.settle(start);
    tracker.timer(start, "functional-timeout");
    let timer = tracker.pending[3];
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        tracker.animation(start, "landing-pulse");
        assert!(tracker.pending[0].is_some());
        assert_eq!(tracker.pending[3], timer);
        tracker.feedback(start, true);
        tracker.complete(start, true, false);
        // Cosmetic cleanup cannot extend or replace either completed sample.
        for _ in 0..100 {
            tracker.animation(start, "link-pulse-expired");
            tracker.feedback(start, true);
            tracker.complete(start, true, false);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
    assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Presented), 1);
    assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Coalesced), 0);
    assert_eq!(trace::RECORD_BYTES, 96);
}

#[test]
fn default_usage_never_reads_cpu_clock_or_switches_and_allocates_nothing() {
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for id in 0..512 {
            let start =
                ThreadUsage::read_with(false, || panic!("default called full reader")).unwrap();
            let end =
                ThreadUsage::read_with(false, || panic!("default called full reader")).unwrap();
            let record = usage_record(
                Some(start),
                Some(end),
                false,
                EventId(id),
                start.at,
                end.at,
                true,
            );
            std::assert_matches!(
                record,
                Record::ThreadUsage {
                    capture: UsageCapture::NotCaptured,
                    ..
                }
            );
            std::hint::black_box(record);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn full_usage_reads_both_endpoints_and_failure_is_unavailable() {
    let start = ThreadUsage::read_with(true, || Some((100, 2, 3))).unwrap();
    let end = ThreadUsage::read_with(true, || Some((600, 4, 8))).unwrap();
    std::assert_matches!(
        usage_record(
            Some(start),
            Some(end),
            true,
            EventId(1),
            start.at,
            end.at,
            true
        ),
        Record::ThreadUsage {
            capture: UsageCapture::Full,
            cpu_ns: 500,
            involuntary: 2,
            voluntary: 5,
            ..
        }
    );
    let failed = ThreadUsage::read_with(true, || None);
    std::assert_matches!(
        usage_record(
            Some(start),
            failed,
            true,
            EventId(2),
            start.at,
            end.at,
            true
        ),
        Record::ThreadUsage {
            capture: UsageCapture::Unavailable,
            ..
        }
    );
}

#[test]
fn partial_usage_keeps_known_core_and_tracing_off_admission_is_not_captured() {
    let since = Instant::now();
    let start = ThreadUsage {
        at: since + std::time::Duration::from_millis(1),
        cpu_ns: 100,
        involuntary: 0,
        voluntary: 0,
        cpu: 7,
    };
    let until = since + std::time::Duration::from_millis(2);
    let record = usage_record(Some(start), None, true, EventId(1), since, until, true);
    std::assert_matches!(record, Record::ThreadUsage {
        capture: UsageCapture::Unavailable,
        since: at,
        cpu_start: 7,
        cpu_end: u32::MAX,
        ..
    } if at == start.at);
    std::assert_matches!(
        usage_record(None, None, true, EventId(2), since, until, false),
        Record::ThreadUsage {
            capture: UsageCapture::NotCaptured,
            ..
        }
    );
    std::assert_matches!(
        usage_record(None, None, true, EventId(3), since, until, true),
        Record::ThreadUsage {
            capture: UsageCapture::Unavailable,
            ..
        }
    );
    let end = ThreadUsage::read_at(false, until, || panic!("default full read")).unwrap();
    assert_eq!(end.at, until);
}

#[test]
fn thread_usage_reports_the_delta_since_admission() {
    let start = Instant::now();
    let admitted = ThreadUsage {
        at: start,
        cpu_ns: 1_000,
        involuntary: 4,
        voluntary: 9,
        cpu: 2,
    };
    let ended = ThreadUsage {
        at: start + Duration::from_millis(5),
        cpu_ns: 201_000,
        involuntary: 7,
        voluntary: 9,
        cpu: 5,
    };
    std::assert_matches!(
        ended.record_since(admitted, EventId(3), UsageCapture::Full),
        Record::ThreadUsage { id: EventId(3), capture: UsageCapture::Full, since, until, cpu_ns: 200_000, involuntary: 3, voluntary: 0, cpu_start: 2, cpu_end: 5 }
            if since == start && until == start + Duration::from_millis(5)
    );
    #[cfg(target_os = "linux")]
    {
        let first = ThreadUsage::read(true).unwrap();
        let second = ThreadUsage::read(true).unwrap();
        assert!(second.cpu_ns >= first.cpu_ns && second.at >= first.at);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                std::hint::black_box(ThreadUsage::read(true).unwrap());
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn a_lone_esc_starts_with_its_decoder_wait_as_its_own_phase() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    let waited = start + Duration::from_millis(10);
    let dispatch = waited + Duration::from_micros(5);
    tracker.enter(key(1, start).after_escape_wait(waited), dispatch);
    assert_eq!(
        tracker.closed_phases,
        vec![
            (Phase::EscapeWait, start, waited),
            (Phase::Queue, waited, dispatch)
        ]
    );
    tracker.enter(key(2, dispatch), dispatch);
    assert!(
        !tracker.closed_phases[2..]
            .iter()
            .any(|(phase, ..)| *phase == Phase::EscapeWait)
    );
}

#[test]
fn final_phase_closes_at_terminal_outcome_and_retained_input_reenters_queue() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    tracker.enter(key(1, start), start);
    let held = tracker.retain(Event::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::NONE,
    )));
    assert_eq!(tracker.observed[&1].phase, Phase::Queue);
    assert_eq!(held.stamp.as_ref().unwrap().started, start);
    let dispatch = Instant::now();
    tracker.enter(held, dispatch);
    tracker.settle(dispatch);
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(1))));
    let write = dispatch + Duration::from_millis(1);
    let finish = dispatch + Duration::from_millis(2);
    tracker.phase(Phase::Write, write);
    tracker.complete(finish, false, false);
    std::assert_matches!(tracker.last_terminal_phase, Some(Record::Span {phase: Phase::Write, start, end, ..}) if start == write && end == finish
    );
    assert!(tracker.current_context().is_none());
    assert!(tracker.observed.is_empty());
}

#[test]
fn intermediate_flush_ends_write_before_later_task_wait() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    tracker.enter(key(42, start), start);
    tracker.settle(start);
    tracker.phase(Phase::Write, start + Duration::from_micros(10));
    let flushed = start + Duration::from_micros(20);
    tracker.flushed(flushed, true);
    assert_eq!(tracker.observed[&42].phase, Phase::Task);
    assert_eq!(tracker.observed[&42].phase_since, flushed);
    tracker.presentation(
        flushed,
        true,
        super::super::window::FrameId(0),
        1,
        super::super::presenter::Written { rows: 1, bytes: 32 },
        false,
    );
    let finish = start + Duration::from_secs(1);
    tracker.complete(finish, false, false);
    std::assert_matches!(tracker.last_terminal_phase,
        Some(Record::Span { phase: Phase::Task, start, end, .. })
        if start == flushed && end == finish);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
}

#[test]
fn new_user_input_supersedes_notification_without_borrowing_its_future_work() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    tracker.external(EventId(40), Kind::Resize, start, false);
    tracker.external(EventId(41), Kind::Worker, start, false);
    tracker.external_command(EventId(43), start);
    tracker.feedback(start + Duration::from_millis(1), true);
    tracker.enter(
        key(42, start + Duration::from_millis(2)),
        start + Duration::from_millis(2),
    );
    assert_eq!(
        tracker.statistics.count(Kind::Resize, Outcome::Coalesced),
        1
    );
    assert_eq!(
        tracker.statistics.count(Kind::Worker, Outcome::Coalesced),
        1
    );
    assert!(!tracker.observed.contains_key(&40));
    assert!(!tracker.observed.contains_key(&41));
    assert!(
        tracker.observed.contains_key(&43),
        "independent controller request survives"
    );
    tracker.settle(start + Duration::from_millis(3));
    // Replaying that same input is a continuation, not a new request.
    tracker.external(
        EventId(44),
        Kind::Worker,
        start + Duration::from_millis(4),
        false,
    );
    tracker.enter(
        key(42, start + Duration::from_millis(2)),
        start + Duration::from_millis(5),
    );
    assert!(tracker.observed.contains_key(&44));
}

#[test]
fn ignored_inline_pointer_does_not_supersede_pending_notification() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.external(EventId(41), Kind::Worker, now, false);
    tracker.enter(
        InputEvent::with_stamp(
            Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
            Some(Stamp {
                id: 42,
                started: now,
                kind: Kind::Mouse,
            }),
        ),
        now,
    );
    assert!(tracker.observed.contains_key(&41));
    assert_eq!(
        tracker.statistics.count(Kind::Worker, Outcome::Coalesced),
        0
    );
}

#[test]
fn external_duplicate_keeps_original_phase_feedback_and_authoritative_start() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    let id = EventId(42);
    tracker.external(id, Kind::Worker, start, true);
    tracker.feedback(start + Duration::from_millis(1), true);
    tracker.phase(Phase::Write, start + Duration::from_millis(2));
    tracker.external(id, Kind::Worker, start + Duration::from_secs(1), true);
    let kept = tracker.observed[&id.0];
    assert_eq!(kept.started, start);
    assert_eq!(kept.phase, Phase::Write);
    assert_eq!(kept.first_response, Some(start + Duration::from_millis(1)));
    assert_eq!(tracker.observed.len(), 1);
    let stamp = Stamp {
        id: 500,
        started: start,
        kind: Kind::Worker,
    };
    assert!(overflow_records(&stamp, true, start)[0].is_none());
    std::assert_matches!(
        overflow_records(&stamp, false, start)[0],
        Some(Record::EventStarted { .. })
    );
    std::assert_matches!(
        overflow_records(&stamp, true, start)[1],
        Some(Record::EventEnded {
            outcome: trace::Outcome::Dropped,
            ..
        })
    );
}

#[test]
fn proved_noop_does_not_inherit_an_autonomous_timer_frame() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    tracker.enter(key(trace::new_event_id().0, start), start);
    tracker.timer(start, "test-deadline");
    tracker.no_change_foreground(start);
    tracker.feedback(start + Duration::from_millis(1), true);
    tracker.complete(start + Duration::from_millis(1), true, false);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 1);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 0);
    assert_eq!(tracker.statistics.count(Kind::Timer, Outcome::Presented), 1);
}

#[test]
fn startup_preserves_main_entry_and_survives_notification_and_input_cohorts() {
    use std::time::Duration;
    let mut tracker = Tracker::default();
    let started = Instant::now() - Duration::from_millis(20);
    let context = Context::root(EventId(10));
    tracker.startup(context, started);
    assert_eq!(tracker.startup_context(), Some(context));
    assert_eq!(tracker.observed[&10].started, started);
    assert_eq!(tracker.observed[&10].phase, Phase::Task);
    assert_eq!(tracker.observed[&10].phase_since, started);
    tracker.no_change_foreground(Instant::now());
    tracker.complete(Instant::now(), false, false);
    assert_eq!(tracker.startup_context(), Some(context));
    let now = Instant::now();
    for (index, kind) in [Kind::File, Kind::Resize, Kind::Worker, Kind::Socket]
        .into_iter()
        .enumerate()
    {
        tracker.external(EventId(100 + index as u64), kind, now, false);
    }
    tracker.external_command(EventId(1000), now);
    tracker.enter(key(2000, now), now);
    tracker.settle(now);
    assert_eq!(tracker.startup_context(), Some(context));
    tracker.feedback(now, true);
    assert_eq!(tracker.observed[&10].first_response, Some(now));
    tracker.ready(now, false, false, false);
    assert_eq!(
        tracker.statistics.count(Kind::Startup, Outcome::Presented),
        0
    );
    let flushed = now + Duration::from_millis(5);
    tracker.ready(flushed, true, true, false);
    tracker.complete(flushed, true, false);
    assert_eq!(tracker.startup_context(), Some(context));
    tracker.complete_startup(flushed);
    assert_eq!(
        tracker.statistics.count(Kind::Startup, Outcome::Presented),
        1
    );
    assert!(tracker.startup_context().is_none());
    assert!(tracker.observed.is_empty());
    tracker.external(EventId(3000), Kind::File, flushed, false);
    tracker.complete(flushed, true, false);
    assert_eq!(
        tracker.statistics.count(Kind::Startup, Outcome::Presented),
        1
    );
}

#[test]
fn startup_registration_and_completion_reuse_preallocated_storage() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        tracker.startup(Context::root(EventId(4000)), now);
        tracker.ready(now, true, true, false);
        tracker.complete(now, true, false);
        tracker.complete_startup(now);
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        tracker.statistics.count(Kind::Startup, Outcome::Presented),
        1
    );
}

#[test]
fn lifecycle_recording_and_noop_completion_allocate_nothing_after_initialization() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for id in 1..=4096 {
            tracker.enter(key(id, start), start);
            tracker.settle(start);
            tracker.no_change_foreground(start);
            tracker.complete(start, false, false);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 4096);
    assert!(tracker.observed.is_empty());
}

#[test]
fn controller_requests_are_independent_of_latest_socket_notifications() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    for id in 100..104 {
        tracker.external_command(EventId(id), now);
    }
    tracker.external(EventId(200), Kind::Socket, now, true);
    tracker.external(EventId(201), Kind::Socket, now, true);
    assert_eq!(
        tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
        1
    );
    assert_eq!(tracker.observed.len(), 5);
    for id in 100..104 {
        assert!(tracker.observed.contains_key(&id));
    }
    tracker.enter(key(300, now), now);
    tracker.complete_event(EventId(101), Outcome::Failed, now);
    tracker.complete_event(EventId(101), Outcome::Failed, now);
    assert_eq!(tracker.current, Some(300));
    assert_eq!(tracker.observed.len(), 4);
    assert!(!tracker.observed.contains_key(&101));
    assert!(!tracker.observed.contains_key(&201));
    assert_eq!(
        tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
        2
    );
    tracker.complete(now, false, false);
    assert!(tracker.observed.is_empty());
    assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::Failed), 1);
    assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 3);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 1);
}

fn snapshot(version: u64) -> Snapshot {
    let mut statistics = super::super::interaction_statistics::Statistics::default();
    statistics.record(Kind::Key, Outcome::NoChange, Duration::ZERO);
    let mut snapshot = statistics.snapshot(80);
    snapshot.version = version;
    snapshot
}

#[test]
fn diagnostics_wait_only_for_their_own_completion() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(1, now), now);
    tracker.exclude_statistics_command();
    tracker.settle(now);
    tracker.external(EventId(2), Kind::Worker, now, false);
    tracker.ready(now, true, true, true);
    assert!(!tracker.observed[&1].task_done);
    assert!(tracker.observed[&2].task_done);
    tracker.complete(now, false, true);
    assert!(tracker.observed.contains_key(&1));
    assert!(!tracker.observed.contains_key(&2));
    tracker.ready(now, true, true, false);
    tracker.complete(now, false, false);
    assert!(tracker.observed.is_empty());
}

#[test]
fn new_input_and_control_g_revoke_pending_and_ready_snapshots() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(1, now), now);
    tracker.snapshot_request = Some(1);
    tracker.enter(key(2, now), now);
    assert!(!tracker.accept_snapshot(snapshot(1)));
    assert!(!tracker.snapshot_ready);
    tracker.snapshot_request = Some(2);
    assert!(tracker.accept_snapshot(snapshot(2)));
    assert!(tracker.snapshot_ready);
    let cancel = InputEvent::with_stamp(
        Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        Some(Stamp {
            id: 3,
            started: now,
            kind: Kind::Key,
        }),
    );
    tracker.enter(cancel, now);
    assert!(!tracker.snapshot_ready);
    assert!(tracker.snapshot_request.is_none());
    // The old frozen contents may remain, but cannot schedule an open.
    assert_eq!(tracker.snapshot.as_ref().unwrap().version, 2);
    tracker.snapshot_request = Some(3);
    tracker.complete_event(EventId(3), Outcome::Cancelled, now);
    assert!(!tracker.accept_snapshot(snapshot(3)));
}

#[test]
fn synthetic_replay_preserves_snapshot_owner_and_explicit_cancel_is_idempotent() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(1, now), now);
    tracker.snapshot_request = Some(1);
    tracker.enter(
        InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
        now,
    );
    assert!(tracker.accept_snapshot(snapshot(1)));
    assert!(tracker.cancel_snapshot());
    assert!(!tracker.cancel_snapshot());
    tracker.snapshot_request = Some(1);
    assert!(!tracker.cancel_snapshot());
    assert!(tracker.snapshot_request.is_none());
    assert!(!tracker.capture(80, crate::test_fixtures::catalog()));
    assert!(tracker.snapshot_request.is_none());
}

#[test]
fn full_controller_cohort_and_queued_inputs_record_without_allocating() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.startup(Context::root(EventId(8)), now);
    for id in STARTUP_GROUP + 1..GROUPS {
        tracker.external_command(EventId(id as u64), now);
    }
    for id in 100..109 {
        assert!(tracker.observe(&key(id, now)));
    }
    assert_eq!(tracker.observed.len(), 32);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            tracker.ready(now, true, true, false);
            tracker.phase(Phase::Composite, now);
            tracker.phase(Phase::Write, now);
            tracker.feedback(now, true);
        }
        tracker.finish(Outcome::Cancelled, now);
    });
    assert_eq!(allocations, 0);
    assert!(tracker.observed.is_empty());
    assert!(tracker.pending.iter().all(Option::is_none));
    assert_eq!(
        tracker.statistics.count(Kind::Socket, Outcome::Cancelled),
        (GROUPS - STARTUP_GROUP - 1) as u64
    );
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Cancelled), 9);
    assert_eq!(
        tracker.statistics.count(Kind::Socket, Outcome::Coalesced),
        0
    );
}

#[test]
fn controller_continuation_owns_synthetic_dispatch_and_statistics_capture() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(1, now), now);
    tracker.settle(now);
    tracker.external_command(EventId(2), now);
    tracker.external_command(EventId(3), now);
    tracker.continue_event(EventId(2));
    tracker.enter(
        InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
        now,
    );
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
    // Seed the accepted background capture, without installing global tracing.
    tracker.snapshot_request = tracker.current_context().map(|context| context.event_id.0);
    assert!(tracker.accept_snapshot(snapshot(2)));
    tracker.complete_event(EventId(3), Outcome::NoChange, now);
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
    tracker.complete_event(EventId(2), Outcome::NoChange, now);
    assert!(tracker.continuation.is_none());
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(1))));
    tracker.continue_event(EventId(999));
    assert!(tracker.continuation.is_none());
}

#[test]
fn controller_continuation_is_bounded_and_new_user_input_revokes_it() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.external_command(EventId(2), now);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            tracker.continue_event(EventId(2));
            assert_eq!(tracker.current_context(), Some(Context::root(EventId(2))));
            tracker.enter(
                InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
                now,
            );
        }
        tracker.enter(key(4, now), now);
    });
    assert_eq!(allocations, 0);
    assert!(tracker.continuation.is_none());
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(4))));
    tracker.continue_event(EventId(2));
    // A real current input has precedence over a continuation.
    assert_eq!(tracker.current_context(), Some(Context::root(EventId(4))));
    tracker.finish(Outcome::Cancelled, now);
    assert!(tracker.continuation.is_none());
    assert!(tracker.current_context().is_none());
}

#[test]
fn synthetic_controller_noop_finishes_only_its_explicit_foreground_owner() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.enter(key(1, now), now);
    tracker.settle(now);
    tracker.external_command(EventId(2), now);
    tracker.continue_event(EventId(2));
    tracker.enter(
        InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))),
        now,
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        tracker.no_change_foreground(now);
    });
    assert_eq!(allocations, 0);
    assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 1);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::NoChange), 0);
    assert_eq!(tracker.pending[0], Some(1));
    assert!(tracker.observed.contains_key(&1));
    assert!(!tracker.observed.contains_key(&2));
    assert!(!tracker.pending.contains(&Some(2)));
    assert!(tracker.continuation.is_none());
    tracker.feedback(now, true);
    tracker.complete(now, true, false);
    assert_eq!(tracker.statistics.count(Kind::Key, Outcome::Presented), 1);
}

#[test]
fn foreground_noop_keeps_a_controller_owner_with_visible_feedback() {
    let mut tracker = Tracker::default();
    let now = Instant::now();
    tracker.external_command(EventId(2), now);
    tracker.continue_event(EventId(2));
    tracker.feedback(now, true);
    tracker.no_change_foreground(now);
    assert!(tracker.observed.contains_key(&2));
    tracker.complete(now, false, false);
    assert_eq!(
        tracker.statistics.count(Kind::Socket, Outcome::Presented),
        1
    );
    assert_eq!(tracker.statistics.count(Kind::Socket, Outcome::NoChange), 0);
}
