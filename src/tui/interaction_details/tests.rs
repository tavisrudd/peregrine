use super::*;
use crate::event_trace::{Origin, SpanId, SpanKind, Status};
use crate::org_node::{Spacing, write_document};

#[test]
fn delegation_aggregates_the_executed_command_and_retains_its_trigger() {
    let context = Context::root(EventId(1));
    let records = vec![
        Record::CommandTrigger {
            context,
            identity: crate::event_trace::CommandIdentity {
                namespace: &["core"],
                mode: None,
                name: "menu-accept",
            },
        },
        Record::Command {
            context,
            namespace: &["core"],
            mode: None,
            name: "split-window-right",
        },
    ];
    let text = render_event(records.clone(), sample(1, 1, 1000));
    assert!(text.contains("Command: core/split-window-right"), "{text}");
    assert!(text.contains("Triggered by: core/menu-accept"), "{text}");
    crate::worker::WorkerJob::spawn("Delegated command report", move |permit| {
        let trace = records.into_iter().collect();
        let names = command_names(&trace, permit)?;
        assert_eq!(names.len(), 1);
        assert_eq!(names[&EventId(1)], "core/split-window-right");
        Ok(())
    })
    .wait_result()
    .unwrap();
}

#[test]
fn shared_menu_commands_group_by_their_explicit_implementation_owner() {
    crate::worker::WorkerJob::spawn("Implementation command report", move |permit| {
        let mut trace = VecDeque::new();
        for (id, owner) in [(1, "directory-mode"), (2, "find-file-mode")] {
            let context = Context::root(EventId(id));
            trace.push_back(Record::Command {
                context,
                namespace: &["core"],
                mode: None,
                name: "menu-next",
            });
            trace.push_back(Record::CommandImplementation {
                context,
                owner: crate::command_name::Name::core(owner),
            });
        }
        let names = command_names(&trace, permit)?;
        assert_eq!(names[&EventId(1)], "core/menu-next · core/directory-mode");
        assert_eq!(names[&EventId(2)], "core/menu-next · core/find-file-mode");
        Ok(())
    })
    .wait_result()
    .unwrap();
}

fn sample(id: u64, ordinal: u64, elapsed_us: u64) -> RecentEvent {
    RecentEvent {
        event_id: Some(EventId(id)),
        ordinal,
        kind: Kind::Key,
        outcome: Outcome::Presented,
        elapsed_us,
        memory_kib: 0,
        memory_age_ms: 0,
        presentation: None,
    }
}

fn span(id: u64, number: u64, phase: Phase, epoch: Instant, start_ms: u64, end_ms: u64) -> Record {
    let context = Context::root(EventId(id));
    Record::Span {
        id: context.event_id,
        span: SpanId(number),
        trace_id: context.trace_id,
        kind: SpanKind::Internal,
        status: Status::Ok,
        parent: Some(context.span_id),
        phase,
        start: epoch + Duration::from_millis(start_ms),
        end: epoch + Duration::from_millis(end_ms),
        thread: 1,
    }
}

fn end(id: u64, epoch: Instant) -> Record {
    Record::EventEnded {
        class: crate::event_trace::EventClass::Interaction,
        id: EventId(id),
        origin: Origin::Key,
        outcome: crate::event_trace::Outcome::Presented,
        started: epoch,
        ended: epoch + Duration::from_millis(100),
        first_response: None,
    }
}

fn attribute(context: Context, key: &'static str, value: AttributeValue) -> Record {
    Record::Attribute {
        context,
        key,
        value,
    }
}

fn render(trace: Vec<Record>, recent: &[RecentEvent]) -> String {
    let section = slow_interactions(
        &trace.into(),
        recent,
        Retention::default(),
        &crate::test_fixtures::CATALOG,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    write_document("", [section], 8192, Spacing::Blank).to_string()
}

fn render_event(trace: Vec<Record>, recent: RecentEvent) -> String {
    let trace = trace.into();
    let permit = WorkerPermit::for_test();
    let catalog = crate::test_fixtures::CATALOG.clone();
    let index = TraceIndex::new(&trace, &catalog, &permit).unwrap();
    let details = event_details(recent, &index, &permit).unwrap();
    write_document("", [details], 8192, Spacing::Blank).to_string()
}

#[test]
fn usage_detail_distinguishes_default_full_and_unavailable() {
    let now = Instant::now();
    for capture in [
        UsageCapture::NotCaptured,
        UsageCapture::Full,
        UsageCapture::Unavailable,
    ] {
        let record = Record::ThreadUsage {
            id: EventId(3),
            capture,
            since: now,
            until: now + Duration::from_millis(5),
            cpu_ns: 200_000,
            involuntary: 3,
            voluntary: 0,
            cpu_start: 2,
            cpu_end: 2,
        };
        let text = render_event(vec![record], sample(3, 7, 5000));
        match capture {
            UsageCapture::NotCaptured => {
                assert!(
                    text.contains("| UI thread usage | Not captured (default) |"),
                    "{text}"
                );
                assert!(
                    text.contains("| UI thread on CPU | Not captured |"),
                    "{text}"
                );
                assert!(!text.contains("preempted"));
            }
            UsageCapture::Full => {
                assert!(text.contains("| UI thread usage | Full |"), "{text}");
                assert!(text.contains("200 µs of 5.00 ms from admission"), "{text}");
                assert!(text.contains("preempted 3, blocked 0"), "{text}");
            }
            UsageCapture::Unavailable => {
                assert!(text.contains("| UI thread usage | Unavailable |"), "{text}");
                assert!(!text.contains("preempted"));
            }
        }
        assert!(text.contains("| UI thread core | 2"), "{text}");
    }
}

#[test]
fn last_presentation_evidence_survives_expired_raw_trace_in_details() {
    for (rows, kept) in [(0, true), (30, false)] {
        let mut recent = sample(3, 7, 900);
        recent.presentation = Some(super::super::interaction_statistics::Presentation {
            rows_written: rows,
            kept_body_rows: kept,
        });
        let text = render_event(Vec::new(), recent);
        for (label, expected) in [
            ("Terminal rows written", rows.to_string()),
            ("Kept body rows", if kept { "Yes" } else { "No" }.to_owned()),
        ] {
            let line = text.lines().find(|line| line.contains(label)).expect(&text);
            assert!(
                line.split('|').any(|cell| cell.trim() == expected),
                "{line}"
            );
        }
    }
    let text = render_event(Vec::new(), sample(3, 7, 900));
    assert!(text.lines().filter(|line| line.contains("Unknown")).count() >= 2);
}

#[test]
fn event_details_give_resident_memory_after_the_summary() {
    let with_memory = RecentEvent {
        memory_kib: 44_339,
        ..sample(3, 7, 900)
    };
    let text = render_event(Vec::new(), with_memory);
    let memory = text
        .find("Resident memory 43.3 MiB; sample age 0 ms when the collector processed this record.")
        .expect(&text);
    assert!(text.find("#7").unwrap() < memory, "{text}");
    let without = render_event(Vec::new(), sample(3, 7, 900));
    assert!(!without.contains("Resident memory"));
    let unidentified = render_event(
        Vec::new(),
        RecentEvent {
            event_id: None,
            ..with_memory
        },
    );
    assert!(unidentified.contains("Resident memory 43.3 MiB"));
}

#[test]
fn out_of_order_records_keep_qualified_commands_and_named_tasks() {
    let epoch = Instant::now();
    let root = Context::root(EventId(1));
    let task = Context {
        span_id: SpanId(200),
        ..root
    };
    let text = render(
        vec![
            attribute(task, "pere.task.name", AttributeValue::Text("Read source")),
            end(1, epoch),
            span(1, 200, Phase::WorkerTask, epoch, 10, 90),
            span(1, 201, Phase::Task, epoch, 0, 100),
            Record::Command {
                context: root,
                namespace: &["ext", "nested"],
                mode: Some("source"),
                name: "next-line",
            },
            Record::EventStarted {
                id: EventId(1),
                origin: Origin::Key,
                at: epoch,
            },
        ],
        &[sample(1, 42, 100_000)],
    );
    assert!(text.contains("ext/nested/source-next-line"));
    assert!(text.contains("Read source; 80.00 ms"));
    assert!(text.contains("ordinal 42"));
    assert!(text.contains("event 1, span 200"));
    assert!(!text.contains("first_response"));
}

#[test]
fn overlapping_ui_intervals_use_union_and_workers_are_not_added() {
    let epoch = Instant::now();
    let text = render(
        vec![
            end(1, epoch),
            span(1, 101, Phase::Queue, epoch, 0, 30),
            span(1, 102, Phase::Queue, epoch, 10, 40),
            span(1, 103, Phase::Write, epoch, 20, 80),
            span(1, 200, Phase::WorkerTask, epoch, 0, 100),
            span(1, 201, Phase::WorkerTask, epoch, 50, 120),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("40.00 ms"));
    assert!(text.contains("80.00 ms / 100.00 ms"));
    assert!(text.contains("Largest retained UI phase: Write / flush (60.00 ms)"));
    assert!(text.contains("100.00 ms; event 1, span 200"));
    assert!(text.contains(
        "50.00 ms before completion, follow-up until +120.00 ms (70.00 ms in all); event 1, span 201"
    ));
    assert!(!text.contains("150.00 ms"));
}

#[test]
fn unknown_records_are_distinct_from_observed_zero_duration() {
    let epoch = Instant::now();
    let missing = render_event(vec![], sample(1, 1, 100_000));
    assert!(missing.contains("unknown (event end not retained)"));
    assert!(missing.contains("Command: unknown"));
    let zero = render(
        vec![end(1, epoch), span(1, 100, Phase::Encode, epoch, 50, 50)],
        &[sample(1, 1, 100_000)],
    );
    assert!(zero.contains("0 µs"));
    assert!(zero.contains("unknown"));
    let mut no_id = sample(1, 2, 100_000);
    no_id.event_id = None;
    assert!(render_event(vec![], no_id).contains("Event ID unavailable"));
}

#[test]
fn autonomous_animation_spans_never_enter_slowest_rankings() {
    let epoch = Instant::now();
    let mut animation = end(2, epoch);
    if let Record::EventEnded { class, origin, .. } = &mut animation {
        *class = crate::event_trace::EventClass::Animation;
        *origin = crate::event_trace::Origin::Timer;
    }
    let text = render(
        vec![
            end(1, epoch),
            animation,
            span(1, 100, Phase::Write, epoch, 0, 1),
            span(2, 200, Phase::Write, epoch, 0, 99),
            // An orphan timer span lacks the terminal classification witness.
            Record::EventStarted {
                id: EventId(3),
                origin: crate::event_trace::Origin::Timer,
                at: epoch,
            },
            span(3, 300, Phase::Write, epoch, 0, 98),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("1.00 ms"));
    assert!(!text.contains("event 2, span 200"));
    assert!(!text.contains("event 3, span 300"));
}

#[test]
fn diagnostic_classification_excludes_ranked_spans_after_reordering() {
    let epoch = Instant::now();
    let mut diagnostic = end(2, epoch);
    if let Record::EventEnded { class, .. } = &mut diagnostic {
        *class = crate::event_trace::EventClass::Diagnostic;
    }
    let text = render(
        vec![
            end(1, epoch),
            span(1, 100, Phase::Write, epoch, 0, 1),
            diagnostic,
            Record::EventStarted {
                id: EventId(2),
                origin: Origin::Key,
                at: epoch,
            },
            span(2, 200, Phase::Write, epoch, 0, 99),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("event 1, span 100"));
    assert!(!text.contains("event 2, span 200"));
}

#[test]
fn pending_statistics_command_is_not_ranked_before_its_terminal_classification() {
    let epoch = Instant::now();
    let text = render(
        vec![
            end(1, epoch),
            span(1, 100, Phase::Write, epoch, 0, 1),
            Record::EventStarted {
                id: EventId(2),
                origin: Origin::Key,
                at: epoch,
            },
            Record::Command {
                context: Context::root(EventId(2)),
                namespace: &["core"],
                mode: None,
                name: "interaction-stats",
            },
            span(2, 200, Phase::Dispatch, epoch, 0, 99),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("event 1, span 100"));
    assert!(!text.contains("event 2, span 200"));
}

#[test]
fn resource_evidence_never_borrows_another_events_path_or_invents_missing_context() {
    let path = std::path::Path::new("/retained/project/target.rs");
    let other = super::super::interaction_context::resource_record(
        EventId(2),
        crate::event_trace::ResourceRole::Destination,
        path,
    );
    let text = render_event(vec![other], sample(1, 1, 100_000));
    assert!(text.contains("Resource context unavailable"));
    assert!(!text.contains("/retained/project/target.rs"));
    let own = super::super::interaction_context::resource_record(
        EventId(1),
        crate::event_trace::ResourceRole::Destination,
        path,
    );
    let text = render_event(vec![own], sample(1, 1, 100_000));
    assert!(text.contains("Adopted destination: /retained/project/target.rs"));
    assert!(text.contains("separately from its command identity"));
    let requested = super::super::interaction_context::resource_record(
        EventId(1),
        crate::event_trace::ResourceRole::RequestedDestination,
        path,
    );
    let text = render_event(vec![requested], sample(1, 1, 100_000));
    assert!(text.contains("Requested destination: /retained/project/target.rs"));
    assert!(!text.contains("Adopted destination:"));
}

#[test]
fn socket_event_names_its_controller_message_and_resource() {
    let socket = RecentEvent {
        kind: Kind::Socket,
        ..sample(1, 1, 100_000)
    };
    let text = render_event(Vec::new(), socket);
    assert!(text.contains("Command: unknown"));
    let text = render_event(
        vec![
            Record::Attribute {
                context: Context::root(EventId(1)),
                key: "pere.event.reason",
                value: AttributeValue::Text("fs.changed"),
            },
            crate::event_trace::resource_record(
                EventId(1),
                crate::event_trace::ResourceRole::RequestedDestination,
                b"vfs://cards/C463/index.org",
            ),
        ],
        socket,
    );
    assert!(text.contains("Cause: fs.changed."));
    assert!(text.contains("controller message named in Cause"));
    assert!(text.contains("Requested destination: vfs://cards/C463/index.org"));
    assert!(!text.contains("Command: unknown"));
}

#[test]
fn distribution_commands_keep_exact_event_identity_and_latest_atomic_name() {
    let trace = VecDeque::from([
        Record::Command {
            context: Context::root(EventId(9)),
            namespace: &["ext"],
            mode: Some("source"),
            name: "old",
        },
        Record::Command {
            context: Context::root(EventId(2)),
            namespace: &["core"],
            mode: Some("org-mode"),
            name: "follow-link",
        },
        Record::Command {
            context: Context::root(EventId(9)),
            namespace: &["core"],
            mode: None,
            name: "forward-char",
        },
    ]);
    let names = command_names(&trace, &WorkerPermit::for_test()).unwrap();
    assert_eq!(names.len(), 2);
    assert_eq!(names.get(&EventId(9)).unwrap(), "core/forward-char");
    assert_eq!(names.get(&EventId(2)).unwrap(), "core/org-mode-follow-link");
    assert!(!names.contains_key(&EventId(8)));
}

#[test]
fn latest_atomic_command_does_not_inherit_an_earlier_mode_or_partial_attributes() {
    let epoch = Instant::now();
    let context = Context::root(EventId(1));
    let text = render(
        vec![
            end(1, epoch),
            span(1, 100, Phase::Task, epoch, 0, 100),
            Record::Command {
                context,
                namespace: &["ext"],
                mode: Some("source"),
                name: "old",
            },
            attribute(context, "pere.command.mode", AttributeValue::Text("stale")),
            Record::Command {
                context,
                namespace: &["core"],
                mode: None,
                name: "forward-char",
            },
            attribute(
                context,
                "pere.command.name",
                AttributeValue::Text("partial"),
            ),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("Command: core/forward-char."));
    assert!(!text.contains("source-forward-char"));
    assert!(!text.contains("stale-forward-char"));
    assert!(!text.contains("core/partial"));
}

#[test]
fn missing_phase_intervals_and_nonoverlapping_workers_are_not_zero_cost() {
    let epoch = Instant::now();
    let text = render_event(
        vec![
            end(1, epoch),
            span(1, 200, Phase::WorkerTask, epoch, 200, 300),
        ],
        sample(1, 1, 100_000),
    );
    assert!(text.contains("No intervals retained / 100.00 ms"));
    assert!(text.contains(
        "task name not retained; follow-up after completion, 100.00 ms from +200.00 ms."
    ));
    assert!(!text.contains("0 µs"));
    assert!(!text.contains("task name not retained; 0.00 ms"));
}

#[test]
fn follow_up_work_after_completion_is_named_and_stages_read_in_start_order() {
    let epoch = Instant::now();
    let root = Context::root(EventId(1));
    let named = |number, key, name| {
        attribute(
            Context {
                span_id: SpanId(number),
                ..root
            },
            key,
            AttributeValue::Text(name),
        )
    };
    let text = render_event(
        vec![
            end(1, epoch),
            span(1, 101, Phase::Task, epoch, 0, 100),
            span(1, 200, Phase::WorkerTask, epoch, 40, 300),
            named(200, "pere.task.name", "entry-discovery"),
            span(1, 201, Phase::WorkerTask, epoch, 310, 320),
            named(201, "pere.task.name", "entry-query"),
            // Records arrive in completion order, not start order.
            span(1, 301, Phase::Stage, epoch, 20, 40),
            named(301, "pere.stage.name", "directory prefix scan"),
            span(1, 300, Phase::Stage, epoch, 10, 20),
            named(300, "pere.stage.name", "directory root read"),
            span(1, 302, Phase::Stage, epoch, 315, 318),
            named(302, "pere.stage.name", "directory summary rows"),
        ],
        sample(1, 1, 100_000),
    );
    assert!(text.contains(
        "Worker task: entry-discovery; 60.00 ms before completion, follow-up until +300.00 ms (260.00 ms in all)."
    ));
    assert!(text.contains(
        "Worker task: entry-query; follow-up after completion, 10.00 ms from +310.00 ms."
    ));
    let root_read = text
        .find("Stage: directory root read; 10.00 ms at +10.00 ms.")
        .unwrap();
    let prefix = text
        .find("Stage: directory prefix scan; 20.00 ms at +20.00 ms.")
        .unwrap();
    let rows = text
        .find("Stage: directory summary rows; follow-up after completion, 3.00 ms from +315.00 ms.")
        .unwrap();
    assert!(root_read < prefix && prefix < rows);
    // The event's own latency stays its completed bounds.
    assert!(text.contains("UI phase coverage"));
    assert!(text.contains("100.00 ms / 100.00 ms"));
}

#[test]
fn direct_links_expose_correlation_and_clip_linked_worker_intervals() {
    let epoch = Instant::now();
    let source = Context::root(EventId(1));
    let completion = Context::root(EventId(2));
    let text = render(
        vec![
            end(1, epoch),
            span(1, 100, Phase::Task, epoch, 0, 100),
            Record::Link {
                context: completion,
                target: source,
            },
            Record::EventStarted {
                id: EventId(2),
                origin: crate::event_trace::Origin::Worker,
                at: epoch + Duration::from_millis(90),
            },
            span(2, 200, Phase::WorkerTask, epoch, 90, 150),
            attribute(
                Context {
                    span_id: SpanId(200),
                    ..completion
                },
                "pere.task.name",
                AttributeValue::Text("Linked work"),
            ),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("event 2, span 2 → event 1, span 1"));
    assert!(text.contains("Linked task: Linked work; 10.00 ms"));
    assert!(text.contains("not a proven critical path"));
}

#[test]
fn report_caps_events_links_and_tasks_and_names_retention_loss() {
    let epoch = Instant::now();
    let recent: Vec<_> = (1..=20).map(|id| sample(id, id, id * 1000)).collect();
    let mut trace = VecDeque::new();
    for id in 1..=20 {
        trace.push_back(end(id, epoch));
        trace.push_back(span(id, 1000 + id, Phase::Task, epoch, 0, 100));
    }
    for id in 30..50 {
        trace.push_back(Record::Link {
            context: Context::root(EventId(id)),
            target: Context::root(EventId(20)),
        });
    }
    for number in 100..120 {
        trace.push_back(span(20, number, Phase::WorkerTask, epoch, 0, 10));
    }
    let report = slow_interactions(
        &trace,
        &recent,
        Retention {
            transport_dropped: 7,
            records_evicted: 100,
            unmatched_starts_evicted: 3,
            unmatched_ends_evicted: 4,
        },
        &crate::test_fixtures::CATALOG,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(report.children.len(), MAX_EVENTS + 1);
    let text = write_document("", [report], 8192, Spacing::Blank).to_string();
    assert!(text.contains("Record 20"));
    assert!(!text.contains("* Record 12"));
    assert!(text.contains("16 additional Direct task spans omitted"));
    assert!(text.contains("Additional retained links omitted"));
    assert!(text.contains("7 transport records; 100 retained records evicted"));
}

#[test]
fn cancelled_and_coalesced_outcomes_do_not_rank_as_presented() {
    let mut recent = [sample(1, 1, 999_999), sample(2, 2, 999_999)];
    recent[0].outcome = Outcome::Cancelled;
    recent[1].outcome = Outcome::Coalesced;
    let text = render(vec![], &recent);
    assert!(text.contains("No recent presented results"));
    assert!(!text.contains("* Record"));
}

#[test]
fn longest_span_ranking_clips_known_roots_and_marks_missing_bounds() {
    let epoch = Instant::now();
    let text = render(
        vec![
            end(1, epoch),
            span(1, 100, Phase::Write, epoch, 90, 500),
            Record::EventStarted {
                id: EventId(2),
                origin: crate::event_trace::Origin::Worker,
                at: epoch,
            },
            span(2, 200, Phase::WorkerTask, epoch, 0, 50),
            Record::Milestone {
                id: EventId(1),
                name: Milestone::TaskComplete,
                at: epoch + Duration::from_millis(20),
            },
            Record::Milestone {
                id: EventId(1),
                name: Milestone::FirstResponse,
                at: epoch + Duration::from_millis(5),
            },
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(text.contains("Longest retained phases"));
    let worker = text.find("50.00 ms · Worker task").unwrap();
    let write = text.find("10.00 ms · Write / flush").unwrap();
    assert!(worker < write);
    assert!(text.contains("unclipped: event bounds not retained"));
    assert!(text.contains("Task ready"));
    assert!(!text.contains("First response"));
    assert!(!text.contains("410.00 ms"));
}

#[test]
fn slow_event_ranking_uses_explainable_horizon_and_summarizes_missing_history() {
    let epoch = Instant::now();
    let report = slow_interactions(
        &[end(2, epoch), span(2, 200, Phase::Task, epoch, 0, 100)].into(),
        &[sample(1, 1, 2_000_000), sample(2, 2, 100_000)],
        Retention {
            records_evicted: 99,
            ..Default::default()
        },
        &crate::test_fixtures::CATALOG,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(report.children.len(), 2);
    let text = write_document("", [report], 8192, Spacing::Blank).to_string();
    assert!(text.contains("Record 2"));
    assert!(!text.contains("* Record 1"));
    assert!(text.contains("Without evidence"));
    assert!(text.contains("2.00 s"));
    assert!(text.contains("omitted from detailed ranking"));
}

#[test]
fn startup_has_no_fabricated_input_admission_gap() {
    let epoch = Instant::now();
    let mut recent = sample(1, 1, 100_000);
    recent.kind = Kind::Startup;
    let text = render_event(
        vec![
            Record::EventStarted {
                id: EventId(1),
                origin: Origin::Startup,
                at: epoch,
            },
            end(1, epoch),
            span(1, 100, Phase::Task, epoch, 0, 100),
        ],
        recent,
    );
    assert!(text.contains("Program entry → usable styled viewport flushed"));
    assert!(!text.contains("not an interactive command"));
    assert!(!text.contains("Before UI admission"));
    assert!(text.contains("100.00 ms / 100.00 ms"));
}

#[test]
fn origin_to_queue_gap_is_reported_separately_from_ui_phase_coverage() {
    let epoch = Instant::now();
    let mut recent = sample(1, 1, 100_000);
    recent.kind = Kind::Worker;
    let text = render_event(
        vec![
            Record::EventStarted {
                id: EventId(1),
                origin: Origin::Worker,
                at: epoch,
            },
            end(1, epoch),
            span(1, 100, Phase::Queue, epoch, 20, 30),
            span(1, 101, Phase::Task, epoch, 30, 100),
            attribute(
                Context::root(EventId(1)),
                "pere.task.name",
                AttributeValue::Text("Read source"),
            ),
            Record::Presentation {
                id: EventId(1),
                frame: 1,
                serial: 1,
                at: epoch + Duration::from_millis(40),
                changed: false,
                rows: 0,
                bytes: 20,
                kept_body_rows: false,
            },
            Record::Presentation {
                id: EventId(1),
                frame: 1,
                serial: 2,
                at: epoch + Duration::from_millis(100),
                changed: true,
                rows: 2,
                bytes: 80,
                kept_body_rows: false,
            },
        ],
        recent,
    );
    assert!(text.contains("Before UI admission"));
    assert!(text.contains("20.00 ms"));
    assert!(text.contains("80.00 ms / 100.00 ms"));
    assert!(text.contains("Unattributed time"));
    assert!(text.contains("Cause: Read source"));
    assert!(text.contains("This event is not an interactive command"));
    assert!(text.contains("presentation attempts: 2; changed frames: 1; rows: 2; bytes: 100"));
}
#[test]
fn dispatch_evidence_is_exact_latest_and_preserves_raw_shift_state() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let key = KeyEvent {
        code: KeyCode::Char('A'),
        modifiers: KeyModifiers::SHIFT | KeyModifiers::ALT,
        kind: KeyEventKind::Repeat,
        state: KeyEventState::CAPS_LOCK,
    };
    let records = vec![
        Record::InputKey {
            id: EventId(1),
            key,
        },
        Record::OwnerMode {
            id: EventId(1),
            mode: crate::command_name::Name::core("org-mode"),
        },
        Record::Keymap {
            id: EventId(1),
            kind: "major",
            mode: Some(crate::command_name::Name::core("org-mode")),
            sequence_len: 1,
        },
        Record::OwnerMode {
            id: EventId(2),
            mode: crate::command_name::Name::core("wrong-mode"),
        },
        Record::Keymap {
            id: EventId(1),
            kind: "global",
            mode: None,
            sequence_len: 2,
        },
    ];
    let text = render_event(records.clone(), sample(1, 1, 100));
    assert!(text.contains("Major mode: core/org-mode"));
    assert!(text.contains("global map (2 keys)"));
    assert!(text.contains("SHIFT"));
    assert!(text.contains("ALT"));
    assert!(text.contains("Repeat"));
    assert!(text.contains("CAPS_LOCK"));
    assert!(!text.contains("wrong-mode"));
    let labels = contributor_contexts(&records.into(), &WorkerPermit::for_test()).unwrap();
    assert!(labels[&EventId(1)].mode.contains("core/org-mode"));
    assert!(labels[&EventId(2)].key.contains("key unavailable"));
    let missing = render_event(Vec::new(), sample(3, 3, 100));
    assert!(missing.contains("Decoded key: unavailable"));
    assert!(missing.contains("mode unavailable"));
    assert!(missing.contains("keymap unavailable"));
}

#[test]
fn directory_publications_preserve_exact_identity_and_postcompletion_timestamps() {
    use crate::event_trace::{PublicationReason, PublicationStage};
    let epoch = Instant::now();
    let publication = |id, stage, reason, elapsed, serial| Record::ResultPublication {
        context: Context::root(EventId(id)),
        stage,
        reason,
        generation: 7,
        frame: 2,
        serial,
        at: epoch + Duration::from_millis(elapsed),
    };
    let initial = publication(
        1,
        PublicationStage::InitialContent,
        PublicationReason::Open,
        5,
        17,
    );
    let preview = publication(
        1,
        PublicationStage::Preview,
        PublicationReason::Selection,
        120,
        18,
    );
    let records = vec![
        end(1, epoch),
        initial,
        preview,
        publication(
            2,
            PublicationStage::UpdatedContent,
            PublicationReason::Query,
            1,
            9999,
        ),
    ];
    let text = render_event(records, sample(1, 1, 100));
    assert!(text.contains("Initial content: +5.00 ms from event start"));
    assert!(
        text.contains("Selected preview: +120.00 ms from event start; after command completion")
    );
    assert!(text.contains("reason selection; generation 7; frame 2; serial 18"));
    // Event 2's publication would show as "serial 9999". A bare "9999" is not
    // checked: the trace ID line prints a per-process nonce in hex.
    assert!(!text.contains("serial 9999"));
    let missing = render_event(vec![preview], sample(1, 1, 100));
    assert!(missing.contains("timestamp unavailable"));
    assert!(!missing.contains("+0"));
    let observed = render_event(
        vec![
            Record::EventStarted {
                id: EventId(1),
                origin: Origin::Key,
                at: epoch - Duration::from_millis(2),
            },
            end(1, epoch),
            initial,
        ],
        sample(1, 1, 100),
    );
    assert!(observed.contains("Initial content: +7.00 ms from event start"));
}
#[test]
fn binding_sequences_require_all_exact_event_chunks_and_never_fill_holes_from_input() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let cx = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let cf = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
    let chunk = |id, offset, len, total, keys| Record::KeySequence {
        id: EventId(id),
        offset,
        len,
        total,
        keys,
    };
    let full = chunk(1, 0, 2, 2, [cx, cf, cx, cx]);
    let records = VecDeque::from([
        Record::InputKey {
            id: EventId(1),
            key: cf,
        },
        full,
        // Another event cannot fill event 2's absent first chunk.
        chunk(2, 4, 2, 6, [cx, cf, cx, cx]),
        Record::InputKey {
            id: EventId(2),
            key: cx,
        },
        chunk(3, 0, 4, 10, [cx; 4]),
        chunk(3, 4, 4, 10, [cf; 4]),
        chunk(4, 2, 2, 4, [cx; 4]),
        chunk(5, 0, 4, 6, [cx; 4]),
        chunk(5, 4, 2, 6, [cf; 4]),
    ]);
    let labels = contributor_contexts(&records, &WorkerPermit::for_test()).unwrap();
    assert_eq!(labels[&EventId(1)].key, "C-x C-f");
    assert_eq!(labels[&EventId(2)].key, "C-x");
    assert_eq!(labels[&EventId(3)].key, "key unavailable");
    assert_eq!(labels[&EventId(4)].key, "key unavailable");
    assert_eq!(labels[&EventId(5)].key, "C-x C-x C-x C-x C-f C-f");
    let full_text = render_event(vec![full], sample(1, 1, 100));
    assert!(full_text.contains("Binding sequence: C-x C-f."));
    let partial = render_event(records.iter().copied().collect(), sample(2, 2, 100));
    assert!(partial.contains("partial/truncated (2 of 6 keys retained)"));
    assert!(!partial.contains("Binding sequence: C-x C-f."));
    let truncated = render_event(records.iter().copied().collect(), sample(3, 3, 100));
    assert!(truncated.contains("partial/truncated (8 of 10 keys retained)"));
    let mut evidence = DispatchEvidence::default();
    evidence.observe(&full);
    evidence.observe(&Record::Keymap {
        id: EventId(1),
        kind: "global",
        mode: None,
        sequence_len: 6,
    });
    evidence.observe(&chunk(1, 4, 2, 6, [cx; 4]));
    assert!(evidence.complete_sequence().is_none());
    assert!(evidence.sequence_description().contains("2 of 6"));
}
#[test]
fn shared_frame_publications_require_exact_frame_and_serial_and_keep_causal_owner() {
    use crate::event_trace::{PublicationReason, PublicationStage};
    let epoch = Instant::now();
    let publication = |id, frame, serial| Record::ResultPublication {
        context: Context::root(EventId(id)),
        stage: PublicationStage::UpdatedContent,
        reason: PublicationReason::Discovery,
        generation: 3,
        frame,
        serial,
        at: epoch,
    };
    let presentation = Record::Presentation {
        id: EventId(1),
        frame: 7,
        serial: 11,
        at: epoch,
        changed: true,
        rows: 2,
        bytes: 20,
        kept_body_rows: false,
    };
    let text = render_event(
        vec![
            end(1, epoch),
            presentation,
            presentation,
            publication(2, 7, 11),
            publication(3, 8, 11),
            publication(4, 7, 12),
            publication(1, 7, 11),
        ],
        sample(1, 1, 100),
    );
    assert!(text.contains("Shared frame results"));
    assert_eq!(text.matches("causal owner event 2;").count(), 1);
    assert!(
        text.contains("reason discovery; causal owner event 2; generation 3; frame 7; serial 11")
    );
    assert!(text.contains("Co-presented, not proof of causality for this event"));
    assert!(!text.contains("causal owner event 1;"));
    assert!(!text.contains("causal owner event 3;"));
    assert!(!text.contains("causal owner event 4;"));
    // An explicit causal link is not evidence that the events shared a flush.
    let unpresented = render_event(
        vec![
            end(1, epoch),
            publication(2, 7, 11),
            Record::Link {
                context: Context::root(EventId(1)),
                target: Context::root(EventId(2)),
            },
        ],
        sample(1, 1, 100),
    );
    assert!(!unpresented.contains("Shared frame results"));
}
#[test]
fn mouse_evidence_keeps_raw_screen_coordinates_and_only_proven_exact_targets() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mouse = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 8,
        row: 5,
        modifiers: KeyModifiers::SHIFT | KeyModifiers::META,
    };
    let records = vec![
        Record::InputMouse {
            id: EventId(1),
            mouse,
        },
        Record::PointerTarget {
            id: EventId(1),
            frame: 2,
            window: Some((7, 3)),
            serial: 17,
            region: crate::event_trace::PointerRegion::Contents,
            point_byte: None,
            action: None,
        },
        Record::PointerTarget {
            id: EventId(2),
            frame: 9999,
            window: None,
            serial: 9999,
            region: crate::event_trace::PointerRegion::PreparedAction,
            point_byte: Some(1234),
            action: Some(55),
        },
    ];
    let mut event = sample(1, 1, 100);
    event.kind = Kind::Mouse;
    let text = render_event(records.clone(), event);
    assert!(text.contains("M-S-<drag-mouse-1>"));
    assert!(text.contains("screen column 9, row 6 (one-based)"));
    assert!(text.contains("window 7, generation 3; serial 17"));
    assert!(text.contains("proven source byte unavailable; action unavailable"));
    assert!(text.contains("META"));
    assert!(!text.contains("Decoded key"));
    assert!(!text.contains("Binding sequence"));
    assert!(!text.contains("Resolved keymap"));
    // Event 2's target would show as "frame 9999", "serial 9999" and "source
    // byte 1234". Bare digits are not checked: the trace ID line prints a
    // per-process nonce in hex.
    assert!(!text.contains("frame 9999"));
    assert!(!text.contains("serial 9999"));
    assert!(!text.contains("byte 1234"));
    let missing = render_event(
        vec![Record::InputMouse {
            id: EventId(1),
            mouse,
        }],
        event,
    );
    assert!(missing.contains("Accepted pointer target: unavailable"));
    let evicted = render_event(Vec::new(), event);
    assert!(evicted.contains("Decoded mouse: unavailable"));
    assert!(evicted.contains("Accepted pointer target: unavailable"));
    let labels = contributor_contexts(&records.into(), &WorkerPermit::for_test()).unwrap();
    assert_eq!(
        labels[&EventId(1)].mouse.as_deref(),
        Some("M-S-<drag-mouse-1>")
    );
    assert_eq!(labels[&EventId(1)].target, "contents");
    assert_eq!(labels[&EventId(2)].target, "prepared action");
    let mut other = sample(2, 2, 100);
    other.kind = Kind::Mouse;
    let proven = render_event(
        vec![Record::PointerTarget {
            id: EventId(2),
            frame: 2,
            window: None,
            serial: 3,
            region: crate::event_trace::PointerRegion::PreparedAction,
            point_byte: Some(1234),
            action: Some(55),
        }],
        other,
    );
    assert!(proven.contains("proven source byte 1234; action 55"));
}

#[test]
fn input_disposition_explains_absence_without_inventing_execution_or_outcomes() {
    use crate::event_trace::InputDispositionKind as D;
    for (status, expected) in [
        (D::Prefix, "incomplete key prefix"),
        (D::UndefinedSequence, "undefined key sequence"),
        (D::Unbound, "unbound input"),
        (
            D::HandledByLegacyHandler,
            "without a retained named command",
        ),
        (D::Ignored, "input ignored"),
        (D::Deferred, "input deferred"),
        (
            D::ResolvedCommand,
            "execution metadata not recorded or no longer retained",
        ),
    ] {
        let text = render_event(
            vec![
                Record::InputDisposition {
                    id: EventId(1),
                    status,
                    handler: Some("test-handler"),
                },
                Record::InputDisposition {
                    id: EventId(2),
                    status: D::HandledByLegacyHandler,
                    handler: Some("wrong-handler"),
                },
            ],
            sample(1, 1, 100),
        );
        assert!(text.contains(expected), "{text}");
        assert!(text.contains("test-handler"));
        assert!(!text.contains("wrong-handler"));
        assert!(!text.contains("omission"));
        assert!(!text.contains("not executed"));
    }
    let text = render_event(
        vec![
            Record::InputDisposition {
                id: EventId(1),
                status: D::Unbound,
                handler: None,
            },
            Record::InputDisposition {
                id: EventId(1),
                status: D::HandledByLegacyHandler,
                handler: Some("palette\x1b"),
            },
        ],
        sample(1, 1, 100),
    );
    assert!(text.contains("Handled by legacy handler without a retained named command"));
    assert!(!text.contains("No named command: unbound input"));
    assert!(!text.contains('\x1b'));
    let absent = render_event(Vec::new(), sample(1, 1, 100));
    assert!(absent.contains("Command: unknown"));
    assert!(absent.contains("Input disposition: unavailable"));
    let named = render_event(
        vec![
            Record::Command {
                context: Context::root(EventId(1)),
                namespace: &["core"],
                mode: None,
                name: "actual-command",
            },
            Record::InputDisposition {
                id: EventId(1),
                status: D::HandledByLegacyHandler,
                handler: Some("theme-picker"),
            },
        ],
        sample(1, 1, 100),
    );
    assert!(named.contains("Command: core/actual-command"));
    assert!(named.contains("handled by legacy handler; handler theme-picker"));
    assert!(!named.contains("without a retained named command"));
}
#[test]
fn compact_identity_and_actual_command_precede_trace_and_raw_dispatch_details() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let epoch = Instant::now();
    let cx = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let cf = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
    let text = render_event(
        vec![
            Record::InputKey {
                id: EventId(1),
                key: cf,
            },
            Record::OwnerMode {
                id: EventId(1),
                mode: crate::command_name::Name::core("rust-mode"),
            },
            Record::Keymap {
                id: EventId(1),
                kind: "global",
                mode: None,
                sequence_len: 2,
            },
            Record::KeySequence {
                id: EventId(1),
                offset: 0,
                len: 2,
                total: 2,
                keys: [cx, cf, cx, cx],
            },
            Record::Command {
                context: Context::root(EventId(1)),
                namespace: &["core"],
                mode: None,
                name: "find-file",
            },
            Record::Presentation {
                id: EventId(1),
                frame: 1,
                serial: 2,
                at: epoch,
                changed: true,
                rows: 1,
                bytes: 1,
                kept_body_rows: false,
            },
        ],
        sample(1, 309, 100),
    );
    let summary = text.find("#309 · C-x C-f").unwrap();
    assert!(text.contains("core/rust-mode"));
    assert!(text.contains("Map: global"));
    let command = text.find("Command: core/find-file.").unwrap();
    let trace = text.find("Event 1; trace").unwrap();
    assert!(summary < command && command < trace);
    assert!(trace < text.find("Shared presentation attempts").unwrap());
    assert!(trace < text.find("Input and dispatch").unwrap());
    assert!(text.contains("Decoded key: C-f; code"));
    assert_eq!(text.matches("Command: core/find-file.").count(), 1);
    let evidence = DispatchEvidence {
        map: Some(("global", None, 1)),
        ..Default::default()
    };
    assert_eq!(evidence.map_label(), "global map (1 key)");
}
#[test]
fn location_and_relative_latency_precede_trace_bookkeeping() {
    let epoch = Instant::now();
    let mut bytes = [0; 64];
    let path = b"/project/src/slow.rs";
    bytes[..path.len()].copy_from_slice(path);
    let text = render_event(
        vec![
            end(1, epoch),
            Record::Resource {
                id: EventId(1),
                role: crate::event_trace::ResourceRole::OwnerAtDispatch,
                original_len: path.len() as u64,
                bytes,
                truncated: false,
            },
            attribute(
                Context {
                    span_id: SpanId(102),
                    ..Context::root(EventId(1))
                },
                "pere.task.name",
                AttributeValue::Text("entry-query"),
            ),
            span(1, 102, Phase::WorkerTask, epoch, 10, 70),
            span(1, 101, Phase::Task, epoch, 0, 75),
            Record::Milestone {
                id: EventId(1),
                name: Milestone::TaskComplete,
                at: epoch + Duration::from_millis(75),
            },
            Record::ResultPublication {
                context: Context::root(EventId(1)),
                stage: crate::event_trace::PublicationStage::InitialContent,
                reason: crate::event_trace::PublicationReason::Open,
                generation: 7,
                frame: 2,
                serial: 18,
                at: epoch + Duration::from_millis(80),
            },
        ],
        sample(1, 309, 100_000),
    );
    let summary = text.find("#309").unwrap();
    let location = text
        .find("Owner at dispatch: /project/src/slow.rs")
        .unwrap();
    let slow = text
        .find("Largest retained UI phase: Task / wait (75.00 ms)")
        .unwrap();
    let worker = text.find("Worker task: entry-query; 60.00 ms.").unwrap();
    let phases = text.find("UI phase coverage").unwrap();
    let milestone = text.find("From event start").unwrap();
    let publication = text
        .find("Initial content: +80.00 ms from event start")
        .unwrap();
    let bookkeeping = text.find("Trace details").unwrap();
    let trace = text.find("Event 1; trace").unwrap();
    let raw = text.find("Input and dispatch").unwrap();
    assert!(summary < location && location < slow && slow < worker && worker < phases);
    assert!(phases < milestone && milestone < publication);
    assert!(publication < bookkeeping && bookkeeping < trace && trace < raw);
    assert_eq!(
        text.matches("Owner at dispatch: /project/src/slow.rs")
            .count(),
        1
    );
    assert!(!text.contains("Resource evidence"));
}

#[test]
fn nonkey_events_never_show_incidental_key_fields_or_empty_dispatch_sections() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let records = vec![
        Record::InputKey {
            id: EventId(1),
            key: KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        },
        Record::Keymap {
            id: EventId(1),
            kind: "global",
            mode: None,
            sequence_len: 1,
        },
    ];
    for kind in [
        Kind::Worker,
        Kind::Timer,
        Kind::File,
        Kind::Socket,
        Kind::Resize,
        Kind::Focus,
        Kind::Paste,
    ] {
        let mut event = sample(1, 1, 100);
        event.kind = kind;
        let text = render_event(records.clone(), event);
        for absent in [
            "Decoded key",
            "Binding sequence",
            "Resolved keymap",
            "key unavailable",
            "mode unavailable",
            "Input and dispatch",
            "C-n",
        ] {
            assert!(!text.contains(absent), "{kind:?}: {text}");
        }
    }
}

#[test]
fn summary_appearance_preserves_long_unicode_text_without_phone_clipping_or_backgrounds() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let evidence = DispatchEvidence {
        key: Some(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT)),
        mode: Some(crate::command_name::Name::core("rust-mode")),
        map: Some(("global", None, 1)),
        ..Default::default()
    };
    let command = format!("core/{}", "界é".repeat(40));
    let rows = evidence.summary(sample(1, 309, 100), Some(&command));
    let text = rows.iter().map(|row| row.text.as_str()).collect::<String>();
    assert!(text.contains(&command));
    for row in &rows {
        assert!(unicode_width::UnicodeWidthStr::width(row.text.as_str()) <= 48);
        for face in &row.faces {
            assert!(row.text.is_char_boundary(face.start));
            assert!(row.text.is_char_boundary(face.end));
            assert!(face.start < face.end && face.end <= row.text.len());
            assert!(face.background.is_none());
        }
    }
    for face in [
        crate::faces::STATS_TABLE_HEADER,
        crate::faces::OUTLINE_KEYWORD,
        crate::faces::STATS_SUMMARY,
        crate::faces::MODELINE_FILENAME,
    ] {
        assert!(
            rows.iter()
                .any(|row| row.faces.iter().any(|span| span.face == face))
        );
    }
}

#[test]
fn resource_labels_use_the_buffer_name_a_mode_gives_its_path() {
    let builtin = crate::test_fixtures::CATALOG.clone();
    let label_in = |catalog: &pere_core::mode::Catalog, path: &str, truncated: bool| {
        let mut bytes = [0; 64];
        bytes[..path.len()].copy_from_slice(path.as_bytes());
        resource_label(catalog, path.len() as u64, &bytes, truncated)
    };
    let label = |path: &str, truncated: bool| label_in(&builtin, path, truncated);
    assert_eq!(
        label(crate::mode::INTERACTION_STATS_PATH, false),
        "*interaction-stats*"
    );
    assert_eq!(label(crate::mode::LOG_PATH, false), "*log*");
    assert_eq!(label("/project/README.md", false), "/project/README.md");
    // A kept suffix is not the whole path, so no mode can name it.
    assert!(label("*log*.org", true).starts_with("…*log*.org"));
    // The requesting session's registered special mode names its buffers.
    struct Named;
    impl crate::mode::Special for Named {
        fn buffer_name(&self, _path: &std::path::Path) -> Option<String> {
            Some("*registered*".to_owned())
        }
    }
    fn named(mode: &mut pere_core::mode::MajorMode) {
        static NAMED: Named = Named;
        mode.add_capability::<dyn crate::mode::Special>(&NAMED);
    }
    let (registered, _) = crate::tui::keymap::registry::registered_catalog(
        crate::tui::keymap::registry::DerivedMode {
            adjust: named,
            ..crate::tui::keymap::registry::DerivedMode::of(&pere_syntax::prog::FUNDAMENTAL_MODE)
        },
    );
    assert_eq!(label_in(&registered, "/x.derived", false), "*registered*");
    assert_eq!(label("/x.derived", false), "/x.derived");
}

#[test]
fn cpu_labels_report_known_frequency() {
    let mixed = [Some(5_157_895), Some(3_289_474), None];
    assert_eq!(cpu_label(&mixed, 0), "0 (max 5.16 GHz)");
    assert_eq!(cpu_label(&mixed, 1), "1 (max 3.29 GHz)");
    assert_eq!(cpu_label(&mixed, 2), "2");
    assert_eq!(cpu_label(&mixed, 9), "9");
    assert_eq!(cpu_label(&mixed, u32::MAX), "unknown");
    let uniform = [Some(4_000_000), Some(4_000_000)];
    assert_eq!(cpu_label(&uniform, 1), "1 (max 4.00 GHz)");
    assert_eq!(cpu_label(&[], 1), "1");
}

#[test]
fn guest_code_tasks_are_attributed_to_their_extension() {
    let epoch = Instant::now();
    let root = Context::root(EventId(1));
    let named = |number, key, name| {
        attribute(
            Context {
                span_id: SpanId(number),
                ..root
            },
            key,
            AttributeValue::Text(name),
        )
    };
    let text = render_event(
        vec![
            end(1, epoch),
            span(1, 101, Phase::Task, epoch, 0, 100),
            span(1, 200, Phase::WorkerTask, epoch, 10, 60),
            named(200, "pere.task.name", "Extension call"),
            named(200, crate::worker::TASK_NAMESPACE, "demo"),
            named(200, crate::worker::TASK_CALL, "outline"),
            span(1, 201, Phase::WorkerTask, epoch, 10, 20),
            named(201, "pere.task.name", "Read source"),
        ],
        sample(1, 1, 100_000),
    );
    assert!(
        text.contains("Worker task: Extension call · demo/outline; 50.00 ms."),
        "{text}"
    );
    assert!(text.contains("Worker task: Read source; 10.00 ms."));
    let longest = render(
        vec![
            end(1, epoch),
            span(1, 200, Phase::WorkerTask, epoch, 10, 60),
            named(200, "pere.task.name", "Extension call"),
            named(200, crate::worker::TASK_NAMESPACE, "demo"),
            named(200, crate::worker::TASK_CALL, "outline"),
        ],
        &[sample(1, 1, 100_000)],
    );
    assert!(
        longest.contains("Worker task · Extension call · demo/outline;"),
        "{longest}"
    );
}
