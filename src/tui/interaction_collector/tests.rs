use super::*;
use crate::event_trace::{AttributeValue, EventId, Milestone, Phase, SpanId, SpanKind, Status};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn a_collector_started_before_input_publishes_to_the_requesting_session() {
    const CASE: &str = "PERE_TEST_COLLECTOR_REQUEST_NOTIFIER";
    if std::env::var_os(CASE).is_none() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "tui::interaction_collector::tests::a_collector_started_before_input_publishes_to_the_requesting_session", "--nocapture"])
            .env(CASE, "1");
        // SAFETY: the isolated process and all its threads inherit blocked
        // SIGWINCH. Only async-signal-safe operations run before exec.
        unsafe {
            child.pre_exec(|| {
                let mut blocked = std::mem::zeroed();
                libc::sigemptyset(&mut blocked);
                libc::sigaddset(&mut blocked, libc::SIGWINCH);
                if libc::sigprocmask(libc::SIG_BLOCK, &blocked, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let reader = event_trace::start_session(
        event_trace::DEFAULT_CAPTURE_CAPACITY,
        event_trace::DEFAULT_QUEUED_BATCHES,
        Instant::now(),
    )
    .unwrap();
    let (mut collector, warning) = Collector::start(reader, Default::default(), None, false);
    assert!(warning.is_none());
    let wake = crate::wake::UiWake::new().unwrap();
    for width in [100, 54] {
        let (reached, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (published, ready) = mpsc::channel();
        collector.reply_gate = Some(ReplyGate {
            reached,
            release: released,
            published,
        });
        assert!(collector.capture(width, Default::default()));
        // Hold this reply while clearing any notification from the prior one.
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(collector.poll().is_none());
        wake.notifier.take_worker_bits();
        release.send(()).unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(
            wake.notifier.take_worker_bits() & crate::wake::COLLECTOR_RESULTS,
            0,
            "collector reply used no direct session notification"
        );
        assert!(matches!(collector.poll(), Some(Reply::Snapshot(_))));
    }
    let service = collector.service.take().unwrap();
    drop(service.request);
    service.job.wait_result().unwrap();
}

fn collect_reports(
    batches: &[&[Record]],
    kinds: impl IntoIterator<Item = RequestKind>,
) -> crate::worker::UiReceiver<Reply> {
    let reader = event_trace::reader_with_deferred_batches(batches);
    let (send, requests) = mpsc::channel();
    let (replies, reply) = crate::worker::ui_sync_channel(1, crate::wake::COLLECTOR_RESULTS);
    for kind in kinds {
        send.send(Request {
            kind,
            catalog: Default::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture(),
            observer: None,
            reply_gate: None,
        })
        .unwrap();
    }
    drop(send);
    let _suppressed = event_trace::suppress();
    collect(
        reader,
        requests,
        Replies::new(replies),
        Default::default(),
        &AtomicBool::new(false),
        false,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    reply
}

#[test]
fn first_explicit_report_includes_deferred_batches_without_another_frame() {
    let at = Instant::now();
    let id = EventId(42);
    let before_frame = [
        Record::EventStarted {
            id,
            origin: Origin::Key,
            at,
        },
        Record::Command {
            context: Context::root(id),
            namespace: &["core"],
            mode: None,
            name: "backward-char",
        },
    ];
    let after_frame = [
        Record::Presentation {
            id,
            frame: 1,
            serial: 1,
            at,
            changed: true,
            rows: 0,
            bytes: 20,
            kept_body_rows: true,
        },
        Record::EventEnded {
            id,
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: at,
            ended: at + Duration::from_micros(261),
            first_response: None,
        },
    ];
    // No frame notification has occurred. A request must drain both accepted
    // batches now, rather than showing an incomplete interaction until input.
    for is_dump in [false, true] {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        let temporary = fixture.path().join("temporary");
        let (completion, completed) = mpsc::channel();
        let kind = if is_dump {
            RequestKind::Dump(super::super::interaction_dump::Transaction::for_test(
                temporary.clone(),
                completion,
            ))
        } else {
            RequestKind::Snapshot(100)
        };
        let reply = collect_reports(&[&before_frame, &after_frame], [kind]);
        if is_dump {
            completed.recv().unwrap().unwrap();
            let text = std::fs::read_to_string(temporary).unwrap();
            let dump: Value = serde_json::from_str(&text).unwrap();
            let samples = dump["recent_samples"].as_array().unwrap();
            assert_eq!(samples.len(), 1);
            assert_eq!(samples[0]["event_id"], 42);
            assert_eq!(samples[0]["outcome"], "presented");
            assert_eq!(samples[0]["rows_written"], 0);
            assert_eq!(samples[0]["kept_body_rows"], true);
        } else {
            match reply.try_recv().unwrap() {
                Reply::Snapshot(snapshot) => assert!(snapshot.projection.contains("backward-char")),
                Reply::Error(error) => panic!("{error}"),
            }
        }
    }
}

#[test]
fn cancelled_dump_does_not_stop_subsequent_snapshot() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    let temporary = fixture.path().join("temporary");
    let destination = fixture.path().join("export");
    let (completion, completed) = mpsc::channel();
    let transaction =
        super::super::interaction_dump::Transaction::for_test(temporary.clone(), completion);
    transaction.cancellation().cancel();
    let reply = collect_reports(
        &[],
        [RequestKind::Dump(transaction), RequestKind::Snapshot(54)],
    );
    assert!(completed.recv().unwrap().is_err());
    assert!(!destination.exists());
    assert!(matches!(reply.try_recv().unwrap(), Reply::Snapshot(_)));
}

fn retained_right(aggregate: &mut Aggregate, id: u64, at: Instant) {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let id = EventId(id);
    let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    aggregate.record(Record::EventStarted {
        id,
        origin: Origin::Key,
        at,
    });
    aggregate.record(Record::InputKey { id, key });
    aggregate.record(Record::OwnerMode {
        id,
        mode: crate::command_name::Name::core("markdown-mode"),
    });
    aggregate.record(Record::Keymap {
        id,
        kind: "global",
        mode: None,
        sequence_len: 1,
    });
    aggregate.record(Record::KeySequence {
        id,
        offset: 0,
        len: 1,
        total: 1,
        keys: [key; 4],
    });
    aggregate.record(Record::Command {
        context: Context::root(id),
        namespace: &["core"],
        mode: None,
        name: "forward-char",
    });
    let mut bytes = [0; 64];
    bytes[..9].copy_from_slice(b"README.md");
    aggregate.record(Record::Resource {
        id,
        role: event_trace::ResourceRole::OwnerAtDispatch,
        original_len: 9,
        bytes,
        truncated: false,
    });
    aggregate.record(Record::EventEnded {
        id,
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Presented,
        started: at,
        ended: at + Duration::from_micros(261),
        first_response: None,
    });
}

#[test]
fn periodic_memory_reads_are_shared_and_age_is_explicit() {
    let now = Instant::now();
    let mut samples = MemorySamples::default();
    let mut reads = 0;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for ms in 0..1000 {
            samples.refresh(now + Duration::from_millis(ms), false, || {
                reads += 1;
                Some(40_000 + reads)
            });
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(reads, 2);
    assert_eq!(
        samples.latest(now + Duration::from_millis(999)),
        Some((40_002, 499, now + MEMORY_INTERVAL))
    );
    assert!(samples.refresh(now + MEMORY_INTERVAL * 2, false, || Some(50_000)));
    assert_eq!(
        samples.latest(now + MEMORY_INTERVAL * 2),
        Some((50_000, 0, now + MEMORY_INTERVAL * 2))
    );
}

#[test]
fn full_memory_reads_each_record_and_failed_periodic_reads_are_rate_limited() {
    let now = Instant::now();
    let mut samples = MemorySamples::default();
    let mut reads = 0;
    for _ in 0..20 {
        assert!(samples.refresh(now, true, || {
            reads += 1;
            Some(30_000)
        }));
    }
    assert_eq!(reads, 20);
    assert!(!samples.refresh(now + MEMORY_INTERVAL, false, || None));
    assert!(!samples.refresh(
        now + MEMORY_INTERVAL + Duration::from_millis(1),
        false,
        || panic!("failed sample retried before 500 ms")
    ));
    assert_eq!(
        samples.latest(now + MEMORY_INTERVAL + Duration::from_millis(1)),
        Some((30_000, 501, now))
    );
}

#[test]
fn usage_status_export_never_invents_zero_cpu_or_switch_counts() {
    let now = Instant::now();
    for capture in [
        event_trace::UsageCapture::NotCaptured,
        event_trace::UsageCapture::Full,
        event_trace::UsageCapture::Unavailable,
    ] {
        let record = Record::ThreadUsage {
            id: EventId(1),
            capture,
            since: now,
            until: now,
            cpu_ns: 123,
            involuntary: 3,
            voluntary: 4,
            cpu_start: 1,
            cpu_end: 2,
        };
        let output = record_json(record, now, &crate::mode::Catalog::default());
        assert_eq!(output["capture"], serde_json::to_value(capture).unwrap());
        if capture == event_trace::UsageCapture::Full {
            assert_eq!(output["cpu_ns"], 123);
            assert_eq!(output["involuntary_context_switches"], 3);
            assert_eq!(output["voluntary_context_switches"], 4);
        } else {
            assert!(output["cpu_ns"].is_null());
            assert!(output["involuntary_context_switches"].is_null());
            assert!(output["voluntary_context_switches"].is_null());
        }
    }
}

#[test]
fn memory_age_survives_export_and_record_details() {
    let mut aggregate = Aggregate::default();
    let now = Instant::now();
    retained_right(&mut aggregate, 1, now);
    aggregate
        .statistics
        .record_memory(44_339, 325, now - Duration::from_millis(325));
    let dump: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
    assert_eq!(dump["recent_samples"][0]["memory_age_ms"], 325);
    assert!(detail_text(&aggregate, 0).contains("sample age 325 ms"));
}

#[test]
fn wasm_memory_pages_use_kib_and_saturate_without_allocating() {
    assert_eq!(wasm_pages_kib(1), 64);
    assert_eq!(wasm_pages_kib(65536), 4 * 1024 * 1024);
    assert_eq!(wasm_pages_kib(usize::MAX), u32::MAX);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for pages in 1..1000 {
            std::hint::black_box(wasm_pages_kib(std::hint::black_box(pages)));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn retained_worker_task_label_survives_raw_ring_eviction() {
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 8,
        recent_capacity: 2,
        ..Default::default()
    });
    let root = Context::root(EventId(4));
    let at = Instant::now();
    aggregate.record(Record::EventStarted {
        id: root.event_id,
        origin: Origin::Worker,
        at,
    });
    aggregate.record(Record::Attribute {
        context: root,
        key: "pere.task.name",
        value: event_trace::AttributeValue::Text("startup-scan"),
    });
    aggregate.record(Record::EventEnded {
        id: root.event_id,
        class: event_trace::EventClass::Interaction,
        origin: Origin::Worker,
        outcome: event_trace::Outcome::Presented,
        started: at,
        ended: at + Duration::from_millis(10),
        first_response: None,
    });
    for _ in 0..16 {
        aggregate.record(Record::Milestone {
            id: EventId(999),
            name: Milestone::Flushed,
            at,
        });
    }
    let nested = Context {
        span_id: event_trace::SpanId(40),
        ..root
    };
    aggregate.record(Record::Attribute {
        context: nested,
        key: "pere.task.name",
        value: event_trace::AttributeValue::Text("inner-worker"),
    });
    assert!(!aggregate.trace.iter().any(|record| matches!(record,
        Record::Attribute { context, key: "pere.task.name", .. } if *context == root
    )));
    let permit = WorkerPermit::for_test();
    let report = aggregate
        .statistics
        .report_trace(&aggregate.trace, &permit)
        .unwrap();
    assert!(
        report.iter().any(|record| matches!(record,
            Record::Attribute { context, key: "pere.task.name", .. } if *context == nested
        )),
        "nested attributes keep their independent raw retention"
    );
    let detail = super::super::interaction_details::event_report(
        &report,
        aggregate.statistics.recent_events()[0],
        &crate::mode::Catalog::default(),
        &permit,
    )
    .unwrap();
    let text =
        crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact).text;
    assert!(text.contains("Cause: startup-scan."));
    assert!(!text.contains("Cause: inner-worker."));
}

#[test]
fn worker_attribution_survives_parent_eviction_without_following_generic_links() {
    for origin in [Origin::Worker, Origin::AsyncPreview] {
        let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
            span_capacity: 16,
            recent_capacity: 2,
            ..Default::default()
        });
        let at = Instant::now();
        retained_right(&mut aggregate, 1, at);
        for id in [2, 3] {
            aggregate.record(Record::EventStarted {
                id: EventId(id),
                origin,
                at,
            });
            aggregate.record(Record::Link {
                context: Context::root(EventId(id)),
                target: Context::root(EventId(1)),
            });
            aggregate.record(Record::EventEnded {
                id: EventId(id),
                class: event_trace::EventClass::Interaction,
                origin,
                outcome: event_trace::Outcome::Presented,
                started: at,
                ended: at + Duration::from_micros(10),
                first_response: None,
            });
        }
        // This typed cause arrives after completion and after the initiating
        // command has left both the sample population and raw trace.
        for _ in 0..16 {
            aggregate.record(Record::Milestone {
                id: EventId(999),
                name: Milestone::Flushed,
                at,
            });
        }
        let command = Some(event_trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "forward-char",
        });
        let initiating = Context::root(EventId(1));
        aggregate.record(if origin == Origin::AsyncPreview {
            Record::PreviewCause {
                id: EventId(2),
                initiating,
                command,
            }
        } else {
            Record::WorkerCause {
                id: EventId(2),
                initiating,
                command,
            }
        });
        if origin == Origin::AsyncPreview {
            aggregate.record(Record::PreviewOwner {
                id: EventId(2),
                frame: 7,
                window: (2, 3),
            });
        }
        // Retained semantic context survives eviction of the cause itself too.
        for _ in 0..16 {
            aggregate.record(Record::Milestone {
                id: EventId(999),
                name: Milestone::Flushed,
                at,
            });
        }
        let permit = WorkerPermit::for_test();
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
        assert_eq!(
            names.get(&EventId(2)).map(String::as_str),
            Some("core/forward-char")
        );
        assert!(
            !names.contains_key(&EventId(3)),
            "a generic link cannot establish a command cause"
        );
        assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
        assert_eq!(
            aggregate.statistics.count(kind(origin), Outcome::Presented),
            2
        );
        let detail = super::super::interaction_details::event_report(
            &report,
            aggregate.statistics.recent_events()[0],
            &crate::mode::Catalog::default(),
            &permit,
        )
        .unwrap();
        let text =
            crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact)
                .text;
        assert!(text.contains("UI command: core/forward-char"), "{text}");
        assert!(!text.contains("key unavailable"), "{text}");
        if origin == Origin::AsyncPreview {
            assert!(text.contains("Host: frame 7, window 2:3"), "{text}");
            let missing = super::super::interaction_details::event_report(
                &report,
                aggregate.statistics.recent_events()[1],
                &crate::mode::Catalog::default(),
                &permit,
            )
            .unwrap();
            let missing = crate::org_node::write_document(
                "",
                [missing],
                4096,
                crate::org_node::Spacing::Compact,
            )
            .text;
            assert!(
                missing.contains("Initiating event: unavailable"),
                "{missing}"
            );
            let dumped: Value =
                serde_json::from_str(&aggregate.dump(at, SystemTime::now(), 0, &permit).unwrap())
                    .unwrap();
            assert!(
                dumped["retained_event_contexts"]
                    .to_string()
                    .contains("preview_cause"),
                "{dumped}"
            );
            assert!(
                dumped["retained_event_contexts"]
                    .to_string()
                    .contains("preview_owner"),
                "{dumped}"
            );
        }
        aggregate.record(Record::Command {
            context: Context::root(EventId(2)),
            namespace: &["core"],
            mode: None,
            name: "actual-dispatch",
        });
        let report = aggregate
            .statistics
            .report_trace(&aggregate.trace, &permit)
            .unwrap();
        let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
        assert_eq!(names[&EventId(2)], "core/actual-dispatch");
    }
}

#[test]
fn sample_owned_identity_survives_complete_raw_trace_eviction() {
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 256,
        recent_capacity: 64,
        ..Default::default()
    });
    let at = Instant::now();
    for id in 1..=64 {
        retained_right(&mut aggregate, id, at);
    }
    for _ in 0..256 {
        aggregate.record(Record::Milestone {
            id: EventId(9999),
            name: Milestone::Flushed,
            at,
        });
    }
    assert!(
        !aggregate
            .trace
            .iter()
            .any(|record| matches!(record, Record::Command { .. }))
    );
    let permit = WorkerPermit::for_test();
    let report = aggregate
        .statistics
        .report_trace(&aggregate.trace, &permit)
        .unwrap();
    let names = super::super::interaction_details::command_names(&report, &permit).unwrap();
    assert_eq!(names.len(), 64);
    assert!(names.values().all(|name| name == "core/forward-char"));
    let contributors =
        super::super::interaction_details::contributor_contexts(&report, &permit).unwrap();
    for id in 1..=64 {
        let contributor = &contributors[&EventId(id)];
        assert_eq!(contributor.key, "<right>");
        assert_eq!(contributor.mode, "core/markdown-mode");
    }
    let sample = aggregate.statistics.recent_events()[0];
    let detail = super::super::interaction_details::event_report(
        &report,
        sample,
        &crate::mode::Catalog::default(),
        &permit,
    )
    .unwrap();
    let text =
        crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact).text;
    for expected in [
        "<right>",
        "core/forward-char",
        "core/markdown-mode",
        "Map: global",
        "README.md",
        "No intervals retained",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains("event end not retained"));
    assert_eq!(
        aggregate.statistics.count(Kind::Key, Outcome::Presented),
        64
    );
    let dump: Value =
        serde_json::from_str(&aggregate.dump(at, UNIX_EPOCH, 0, &permit).unwrap()).unwrap();
    assert_eq!(dump["recent_samples"].as_array().unwrap().len(), 64);
    assert_eq!(
        dump["retained_event_contexts"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|record| record["type"] == "command")
            .count(),
        64
    );
}

#[test]
fn reordered_and_late_context_updates_only_its_still_retained_sample() {
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 16,
        recent_capacity: 2,
        ..Default::default()
    });
    let at = Instant::now();
    aggregate.record(Record::EventEnded {
        id: EventId(1),
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Presented,
        started: at + Duration::from_micros(2),
        ended: at + Duration::from_micros(10),
        first_response: None,
    });
    aggregate.record(Record::EventStarted {
        id: EventId(1),
        origin: Origin::Key,
        at,
    });
    let command = |id, name| Record::Command {
        context: Context::root(EventId(id)),
        namespace: &["core"],
        mode: None,
        name,
    };
    aggregate.record(command(1, "late-before-eviction"));
    let permit = WorkerPermit::for_test();
    let report = aggregate
        .statistics
        .report_trace(&aggregate.trace, &permit)
        .unwrap();
    assert!(report.iter().any(|record| matches!(record, Record::EventEnded { id: EventId(1), started, .. } if *started == at)));
    retained_right(&mut aggregate, 2, at);
    retained_right(&mut aggregate, 3, at);
    aggregate.record(command(1, "late-after-eviction"));
    let contexts = aggregate.statistics.context_records(&permit).unwrap();
    assert!(!contexts.iter().any(|record| {
        super::super::interaction_event_context::record_event_id(*record) == Some(EventId(1))
    }));
    assert_eq!(
        aggregate
            .statistics
            .recent_events()
            .iter()
            .map(|sample| sample.event_id.unwrap().0)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    let names = super::super::interaction_details::command_names(&contexts, &permit).unwrap();
    assert_eq!(names[&EventId(2)], "core/forward-char");
    assert_eq!(names[&EventId(3)], "core/forward-char");
    assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 3);
}

#[test]
fn late_selected_preview_publication_stays_with_its_completed_interaction() {
    use crate::event_trace::{PublicationReason, PublicationStage};
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 64,
        recent_capacity: 8,
        ..Default::default()
    });
    let at = Instant::now();
    let id = EventId(1);
    let publication = |stage, reason, serial, elapsed| Record::ResultPublication {
        context: Context::root(id),
        stage,
        reason,
        generation: 1,
        frame: 0,
        serial,
        at: at + Duration::from_millis(elapsed),
    };
    aggregate.record(Record::EventStarted {
        id,
        origin: Origin::Key,
        at,
    });
    aggregate.record(publication(
        PublicationStage::InitialContent,
        PublicationReason::Open,
        1,
        2,
    ));
    aggregate.record(Record::EventEnded {
        id,
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Presented,
        started: at,
        ended: at + Duration::from_millis(2),
        first_response: None,
    });
    // The asynchronous preview publishes after its command completed.
    aggregate.record(publication(
        PublicationStage::Preview,
        PublicationReason::Selection,
        2,
        15,
    ));
    let events = aggregate.statistics.recent_events();
    assert_eq!(events.len(), 1, "no phantom interaction");
    assert_eq!(events[0].event_id, Some(id));
    assert_eq!(events[0].elapsed_us, 2_000);
    assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
    let permit = WorkerPermit::for_test();
    let report = aggregate
        .statistics
        .report_trace(&aggregate.trace, &permit)
        .unwrap();
    assert!(report.iter().any(|record| matches!(
        record,
        Record::ResultPublication {
            context,
            stage: PublicationStage::Preview,
            serial: 2,
            ..
        } if context.event_id == id
    )));
}

#[test]
fn full_semantic_ingestion_and_repeated_ring_reuse_allocate_nothing() {
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 256,
        recent_capacity: 64,
        ..Default::default()
    });
    let at = Instant::now();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for id in 1..=4096 {
            retained_right(&mut aggregate, id, at);
            let preview = EventId(id + 4096);
            let start = Record::EventStarted {
                id: preview,
                origin: Origin::AsyncPreview,
                at,
            };
            let end = Record::EventEnded {
                id: preview,
                class: event_trace::EventClass::Interaction,
                origin: Origin::AsyncPreview,
                outcome: event_trace::Outcome::Presented,
                started: at,
                ended: at + Duration::from_micros(10),
                first_response: None,
            };
            for record in if id % 2 == 0 {
                [end, start]
            } else {
                [start, end]
            } {
                aggregate.record(record);
            }
            aggregate.record(Record::PreviewOwner {
                id: preview,
                frame: 1,
                window: (2, 3),
            });
            aggregate.record(Record::PreviewCause {
                id: preview,
                initiating: Context::root(EventId(id)),
                command: Some(event_trace::CommandIdentity {
                    namespace: &["core"],
                    mode: None,
                    name: "menu-next",
                }),
            });
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(aggregate.statistics.recent_events().len(), 64);
    assert_eq!(aggregate.pending_contexts.evictions(), 0);
}

#[test]
fn excluded_classes_remain_raw_but_never_enter_interaction_statistics() {
    for reordered in [false, true] {
        let epoch = Instant::now();
        let mut aggregate = Aggregate::default();
        for (id, origin, class) in [
            (1, Origin::Timer, event_trace::EventClass::Animation),
            (2, Origin::Timer, event_trace::EventClass::Interaction),
            (3, Origin::Key, event_trace::EventClass::Interaction),
            (4, Origin::Key, event_trace::EventClass::Diagnostic),
        ] {
            let start = Record::EventStarted {
                id: EventId(id),
                origin,
                at: epoch,
            };
            let end = Record::EventEnded {
                id: EventId(id),
                class,
                origin,
                outcome: event_trace::Outcome::Presented,
                started: epoch,
                ended: epoch + Duration::from_millis(id),
                first_response: Some(epoch + Duration::from_micros(100)),
            };
            if class == event_trace::EventClass::Diagnostic {
                aggregate.record(Record::Command {
                    context: Context::root(EventId(id)),
                    namespace: &["core"],
                    mode: None,
                    name: "interaction-stats",
                });
            }
            if reordered {
                aggregate.record(end);
                aggregate.record(start);
            } else {
                aggregate.record(start);
                aggregate.record(end);
            }
        }
        assert_eq!(
            aggregate.statistics.count(Kind::Timer, Outcome::Presented),
            1
        );
        assert_eq!(aggregate.statistics.count(Kind::Key, Outcome::Presented), 1);
        assert_eq!(aggregate.statistics.recent_events().len(), 2);
        assert!(aggregate.trace.iter().any(|record| matches!(
            record,
            Record::Command {
                name: "interaction-stats",
                ..
            }
        )));
        assert!(aggregate.trace.iter().any(|record| matches!(
            record,
            Record::EventEnded {
                class: event_trace::EventClass::Animation,
                ..
            }
        )));
        let exported = aggregate
            .dump(epoch, SystemTime::now(), 0, &WorkerPermit::for_test())
            .unwrap();
        let exported: Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(
            exported["interaction_population"]["excluded_classes"],
            json!(["animation", "diagnostic"])
        );
        assert!(
            exported["trace"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|record| record["type"] == "event_ended" && record["class"] == "animation")
        );
    }
}

#[test]
fn pending_presentation_evidence_has_a_fixed_bound() {
    let at = Instant::now();
    let mut aggregate = Aggregate::default();
    for id in 0..=MATCH_CAPACITY as u64 {
        aggregate.record(Record::Presentation {
            id: EventId(id),
            frame: 0,
            serial: id,
            at,
            changed: true,
            rows: id,
            bytes: 0,
            kept_body_rows: true,
        });
    }
    assert_eq!(aggregate.pending_presentations.len(), MATCH_CAPACITY);
    assert_eq!(aggregate.presentation_order.len(), MATCH_CAPACITY);
    assert!(!aggregate.pending_presentations.contains_key(&EventId(0)));
    assert!(
        aggregate
            .pending_presentations
            .contains_key(&EventId(MATCH_CAPACITY as u64))
    );
}

#[test]
fn last_presentation_fields_are_retained_and_unknown_stays_unknown() {
    let epoch = Instant::now();
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 1,
        ..super::super::config::Telemetry::default()
    });
    for (id, rows, kept) in [(1, 0, true), (2, 30, false), (3, 0, false)] {
        aggregate.record(Record::EventStarted {
            id: EventId(id),
            origin: Origin::Key,
            at: epoch,
        });
        if id != 3 {
            aggregate.record(Record::Presentation {
                id: EventId(id),
                frame: 0,
                serial: id,
                at: epoch,
                changed: true,
                rows,
                bytes: 100,
                kept_body_rows: kept,
            });
        }
        aggregate.record(Record::EventEnded {
            id: EventId(id),
            class: event_trace::EventClass::Interaction,
            origin: Origin::Key,
            outcome: event_trace::Outcome::Presented,
            started: epoch,
            ended: epoch + Duration::from_micros(10),
            first_response: None,
        });
    }
    let mut exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
    let records = exported["recent_samples"].as_array().unwrap();
    assert_eq!(records[0]["rows_written"], 0);
    assert_eq!(records[0]["kept_body_rows"], true);
    assert_eq!(records[1]["rows_written"], 30);
    assert_eq!(records[1]["kept_body_rows"], false);
    assert!(records[2]["rows_written"].is_null());
    assert!(records[2]["kept_body_rows"].is_null());
    assert!(
        !aggregate
            .trace
            .iter()
            .any(|record| matches!(record, Record::Presentation { .. }))
    );
    // Late presentation evidence updates the exact retained event only.
    aggregate.record(Record::Presentation {
        id: EventId(1),
        frame: 0,
        serial: 4,
        at: epoch,
        changed: true,
        rows: 2,
        bytes: 100,
        kept_body_rows: false,
    });
    exported = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
    assert_eq!(exported["recent_samples"][0]["rows_written"], 2);
    assert_eq!(exported["recent_samples"][0]["kept_body_rows"], false);
    assert_eq!(exported["recent_samples"][1]["rows_written"], 30);
    assert!(aggregate.pending_presentations.is_empty());
}

#[test]
fn presentation_export_preserves_changed_flag_and_shared_output_counts() {
    let epoch = Instant::now();
    let mut aggregate = Aggregate::default();
    aggregate.record(Record::EventStarted {
        id: EventId(1),
        origin: Origin::Key,
        at: epoch,
    });
    aggregate.record(Record::Presentation {
        id: EventId(1),
        frame: 7,
        serial: 42,
        at: epoch + Duration::from_micros(10),
        changed: false,
        rows: 0,
        bytes: 20,
        kept_body_rows: true,
    });
    aggregate.record(Record::EventEnded {
        class: crate::event_trace::EventClass::Interaction,
        id: EventId(1),
        origin: Origin::Key,
        outcome: event_trace::Outcome::NoChange,
        started: epoch,
        ended: epoch + Duration::from_micros(10),
        first_response: None,
    });
    let exported: Value = serde_json::from_str(
        &aggregate
            .dump(epoch, UNIX_EPOCH, 0, &WorkerPermit::for_test())
            .unwrap(),
    )
    .unwrap();
    let record = exported["trace"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["type"] == "presentation")
        .unwrap();
    assert_eq!(record["changed"], false);
    assert_eq!(record["frame"], 7);
    assert_eq!(record["serial"], 42);
    assert_eq!(record["rows"], 0);
    assert_eq!(record["bytes"], 20);
    assert_eq!(record["kept_body_rows"], true);
    let spans = exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    let event = spans[0]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["name"] == "presentation")
        .unwrap();
    assert!(
        event["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| attribute["key"] == "pere.presentation.changed"
                && attribute["value"]["boolValue"] == false)
    );
    for (key, value) in [
        ("pere.presentation.frame", "7"),
        ("pere.presentation.serial", "42"),
    ] {
        assert!(event["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| attribute["key"] == key && attribute["value"]["intValue"] == value));
    }
}

#[test]
fn configured_trace_and_recent_rings_wrap_without_warm_allocations() {
    let settings = super::super::config::Telemetry {
        span_capacity: 256,
        recent_capacity: 64,
        ..Default::default()
    };
    let mut aggregate = Aggregate::with_settings(settings);
    let epoch = Instant::now();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for id in 1..=768 {
            aggregate.record(Record::EventStarted {
                id: EventId(id),
                origin: Origin::Worker,
                at: epoch,
            });
            aggregate.record(Record::EventEnded {
                class: crate::event_trace::EventClass::Interaction,
                id: EventId(id),
                origin: Origin::Worker,
                outcome: event_trace::Outcome::NoChange,
                started: epoch,
                ended: epoch + Duration::from_micros(1),
                first_response: None,
            });
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(aggregate.trace.len(), 256);
    assert_eq!(
        aggregate.statistics.count(Kind::Worker, Outcome::NoChange),
        768
    );
    let output: Value = serde_json::from_str(
        &aggregate
            .dump(epoch, SystemTime::now(), 0, &WorkerPermit::for_test())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(output["trace"]["record_capacity"], 256);
    assert_eq!(output["recent_capacity"], 64);
    assert_eq!(output["recent_samples"].as_array().unwrap().len(), 64);
    let memory = &output["memory_budget"];
    assert_eq!(memory["record_bytes"], std::mem::size_of::<Record>());
    assert_eq!(
        memory["capture_per_thread"]["effective_record_capacity"],
        settings.capture_capacity
    );
    assert_eq!(
        memory["queued_batches"]["payload_budget_bytes"],
        settings.queued_batches * event_trace::BATCH_BYTES
    );
    assert_eq!(
        memory["retained_trace"]["configured_payload_bytes"],
        256 * event_trace::RECORD_BYTES
    );
    assert_eq!(memory["recent_samples"]["configured_samples"], 64);
    println!("Telemetry platform memory budget: {memory}");
}

#[test]
fn aggregation_retains_bounded_correlated_records_without_allocations() {
    let mut aggregate = Aggregate::default();
    let now = Instant::now();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for index in 0..TRACE_CAPACITY * 2 {
            aggregate.record(Record::EventStarted {
                id: EventId(index as u64 + 1),
                origin: Origin::Worker,
                at: now,
            });
            aggregate.record(Record::EventEnded {
                class: crate::event_trace::EventClass::Interaction,
                id: EventId(index as u64 + 1),
                origin: Origin::Worker,
                outcome: event_trace::Outcome::NoChange,
                started: now,
                ended: now + Duration::from_micros(1),
                first_response: None,
            });
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(aggregate.trace.len(), TRACE_CAPACITY);
    assert_eq!(aggregate.records, (TRACE_CAPACITY * 4) as u64);
    assert_eq!(
        aggregate.statistics.count(Kind::Worker, Outcome::NoChange),
        (TRACE_CAPACITY * 2) as u64
    );
    assert!(
        matches!(aggregate.trace.front().unwrap(), Record::EventStarted {id: EventId(id), ..} if *id == (TRACE_CAPACITY * 3 / 2) as u64 + 1)
    );
}

#[test]
fn export_correlates_roots_children_events_links_and_typed_attributes() {
    let mut aggregate = Aggregate::default();
    let epoch = Instant::now();
    let root = Context::root(EventId(2));
    let child = Context {
        span_id: SpanId(3),
        ..root
    };
    let target = Context::root(EventId(77));
    aggregate.record(Record::EventStarted {
        id: root.event_id,
        origin: Origin::Key,
        at: epoch,
    });
    aggregate.record(Record::Span {
        id: root.event_id,
        span: child.span_id,
        trace_id: root.trace_id,
        kind: SpanKind::Internal,
        status: Status::Ok,
        parent: Some(root.span_id),
        phase: Phase::Task,
        start: epoch + Duration::from_millis(10),
        end: epoch + Duration::from_millis(20),
        thread: 8,
    });
    aggregate.record(Record::Milestone {
        id: root.event_id,
        name: Milestone::Flushed,
        at: epoch + Duration::from_millis(21),
    });
    aggregate.record(Record::Attribute {
        context: child,
        key: "pere.rows",
        value: AttributeValue::U64(42),
    });
    aggregate.record(Record::Link {
        context: root,
        target,
    });
    aggregate.record(Record::EventEnded {
        class: crate::event_trace::EventClass::Interaction,
        id: root.event_id,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Coalesced,
        started: epoch,
        ended: epoch + Duration::from_millis(22),
        first_response: Some(epoch + Duration::from_millis(15)),
    });
    let json = aggregate
        .dump(
            epoch,
            UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            7,
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let output: Value = serde_json::from_str(&json).unwrap();
    let spans = output["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(spans.len(), 2);
    let root_span = spans
        .iter()
        .find(|span| span["spanId"] == span_id(root))
        .unwrap();
    let child_span = spans
        .iter()
        .find(|span| span["spanId"] == span_id(child))
        .unwrap();
    assert_eq!(root_span["traceId"].as_str().unwrap().len(), 32);
    assert_eq!(root_span["spanId"].as_str().unwrap().len(), 16);
    assert_eq!(root_span["status"]["code"], "UNSET");
    assert_eq!(root_span["startTimeUnixNano"], "1700000000000000000");
    assert_eq!(root_span["endTimeUnixNano"], "1700000000022000000");
    assert_eq!(root_span["events"][0]["name"], "flushed");
    assert_eq!(root_span["links"][0]["traceId"], trace_id(target));
    assert_eq!(child_span["parentSpanId"], span_id(root));
    assert_eq!(child_span["traceId"], root_span["traceId"]);
    assert!(
        child_span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| attribute["key"] == "pere.rows"
                && attribute["value"]["intValue"] == "42")
    );
    assert_eq!(output["recent_samples"][0]["first_response_us"], 15_000);
    assert!(output["recent_samples"][0]["completed_result_us"].is_null());
    assert_eq!(output["trace"]["transport_records_dropped"], 7);
}

#[test]
fn disabled_fixture_collector_is_idle_and_allocation_free() {
    let mut collector = Collector::default();
    // The session's catalog is shared, so a request only clones its handle.
    let catalog: Arc<crate::mode::Catalog> = Arc::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!collector.capture(54, catalog.clone()));
            assert!(collector.dump_sender(catalog.clone()).is_none());
            assert!(!collector.waiting());
            assert!(collector.poll().is_none());
            assert!(collector.set_memory_sampling(true).is_none());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn reordered_end_waits_for_authoritative_start_without_fabricating_zero_latency() {
    let mut aggregate = Aggregate::default();
    let epoch = Instant::now();
    aggregate.record(Record::EventEnded {
        class: crate::event_trace::EventClass::Interaction,
        id: EventId(9),
        origin: Origin::Worker,
        outcome: event_trace::Outcome::Presented,
        started: epoch + Duration::from_millis(20),
        ended: epoch + Duration::from_millis(20),
        first_response: Some(epoch + Duration::from_millis(15)),
    });
    assert_eq!(
        aggregate.statistics.count(Kind::Worker, Outcome::Presented),
        0
    );
    assert_eq!(aggregate.pending_ends.len(), 1);
    aggregate.record(Record::EventStarted {
        id: EventId(9),
        origin: Origin::Worker,
        at: epoch,
    });
    assert_eq!(aggregate.pending_ends.len(), 0);
    assert_eq!(
        aggregate.statistics.count(Kind::Worker, Outcome::Presented),
        1
    );
    let exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
    assert_eq!(exported["recent_samples"][0]["completed_result_us"], 20_000);
    assert_eq!(exported["recent_samples"][0]["first_response_us"], 15_000);
    assert!(
        matches!(aggregate.trace.back().unwrap(), Record::EventEnded {started, ..} if *started == epoch)
    );
}

#[test]
fn completed_short_events_cannot_evict_an_outstanding_start_or_end() {
    let epoch = Instant::now();
    let started = |id| Record::EventStarted {
        id: EventId(id),
        origin: Origin::Worker,
        at: epoch,
    };
    let ended = |id, outcome, duration| Record::EventEnded {
        class: crate::event_trace::EventClass::Interaction,
        id: EventId(id),
        origin: Origin::Worker,
        outcome,
        started: epoch,
        ended: epoch + duration,
        first_response: None,
    };
    for reordered in [false, true] {
        let mut aggregate = Aggregate::default();
        aggregate.record(if reordered {
            ended(1, event_trace::Outcome::Presented, Duration::from_secs(2))
        } else {
            started(1)
        });
        for id in 2..(MATCH_CAPACITY * 3) as u64 {
            let start = started(id);
            let end = ended(id, event_trace::Outcome::NoChange, Duration::from_micros(1));
            if reordered {
                aggregate.record(end);
                aggregate.record(start);
            } else {
                aggregate.record(start);
                aggregate.record(end);
            }
        }
        assert_eq!(aggregate.starts_evicted, 0);
        assert_eq!(aggregate.ends_evicted, 0);
        if reordered {
            assert!(aggregate.pending_ends.contains_key(&EventId(1)));
            aggregate.record(started(1));
        } else {
            assert!(aggregate.starts.contains_key(&EventId(1)));
            aggregate.record(ended(
                1,
                event_trace::Outcome::Presented,
                Duration::from_secs(2),
            ));
        }
        assert_eq!(
            aggregate.statistics.count(Kind::Worker, Outcome::Presented),
            1
        );
        let exported: Value = serde_json::from_str(&aggregate.statistics.dump_json()).unwrap();
        assert_eq!(
            exported["recent_samples"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["completed_result_us"],
            2_000_000
        );
        assert!(aggregate.starts.is_empty());
        assert!(aggregate.pending_ends.is_empty());
    }
}

#[test]
fn missing_start_retention_is_bounded_and_explicitly_counted() {
    let mut aggregate = Aggregate::default();
    let epoch = Instant::now();
    for index in 0..MATCH_CAPACITY + 1 {
        aggregate.record(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(index as u64 + 1),
            origin: Origin::Socket,
            outcome: event_trace::Outcome::NoChange,
            started: epoch,
            ended: epoch,
            first_response: None,
        });
    }
    assert_eq!(aggregate.pending_ends.len(), MATCH_CAPACITY);
    assert_eq!(aggregate.ends_evicted, 1);
    assert_eq!(
        aggregate.statistics.count(Kind::Socket, Outcome::NoChange),
        0
    );
    let exported: Value = serde_json::from_str(
        &aggregate
            .dump(epoch, UNIX_EPOCH, 0, &WorkerPermit::for_test())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exported["trace"]["ends_missing_start_evicted"], 1);
    assert_eq!(
        exported["trace"]["ends_waiting_for_start"]
            .as_array()
            .unwrap()
            .len(),
        MATCH_CAPACITY
    );
    assert!(
        exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn statm_parse_reads_the_resident_field_only() {
    assert_eq!(
        statm_resident_pages(b"5120 1234 300 10 0 900 0\n"),
        Some(1234)
    );
    assert_eq!(statm_resident_pages(b"5120"), None);
    assert_eq!(statm_resident_pages(b"5120  7"), None);
    assert_eq!(statm_resident_pages(b"5120 12x 3"), None);
}

/// The per-record sample makes no allocation, takes a few microseconds,
/// and follows real resident growth.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn resident_memory_samples_without_allocating_and_follows_growth() {
    if !crate::test_fixtures::run_isolated(
        "tui::interaction_collector::tests::resident_memory_samples_without_allocating_and_follows_growth",
        |_| {},
    ) {
        return;
    }
    let memory = ProcessMemory::open().expect("resident memory source");
    let before = memory.sample_kib().expect("resident sample");
    // The regression peer releases its pages only after this sample.
    // IPC stays outside the per-record allocation and timing assertions.
    if let Some(path) = std::env::var_os("PERE_TEST_RSS_PEER") {
        use std::io::{Read, Write};
        let mut peer = std::os::unix::net::UnixStream::connect(path).unwrap();
        peer.write_all(&[1]).unwrap();
        peer.read_exact(&mut [0]).unwrap();
    }
    assert!(before > 0);
    let rounds = 2000;
    let started = Instant::now();
    let (total, allocations) = crate::alloc_count::count_allocations(|| {
        (0..rounds)
            .map(|_| u64::from(memory.sample_kib().unwrap()))
            .sum::<u64>()
    });
    let per_sample = started.elapsed() / rounds;
    assert_eq!(allocations, 0);
    assert!(total > 0);
    println!("Resident memory sample: {per_sample:?} per record");
    // Generous bound for loaded debug runs; the gate is under 10 µs.
    assert!(per_sample < Duration::from_micros(200), "{per_sample:?}");
    let grown = ResidentPages::new(64 << 20);
    let after = memory.sample_kib().unwrap();
    drop(grown);
    assert!(
        after >= before + (32 << 10),
        "64 MiB of touched pages: {before} → {after} KiB"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ResidentPages {
    address: *mut libc::c_void,
    length: usize,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ResidentPages {
    fn new(length: usize) -> Self {
        // Fresh kernel pages cannot reuse the allocator's resident heap.
        // SAFETY: the checked private mapping is owned until Drop.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(address, libc::MAP_FAILED);
        for offset in (0..length).step_by(4096) {
            // SAFETY: every offset is within this mapping.
            unsafe { address.cast::<u8>().add(offset).write_volatile(1) };
        }
        Self { address, length }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for ResidentPages {
    fn drop(&mut self) {
        // SAFETY: this uniquely owns exactly the mapping made above.
        assert_eq!(unsafe { libc::munmap(self.address, self.length) }, 0);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn resident_memory_growth_ignores_neighbor_unmapping() {
    use std::io::{Read, Write};
    let directory = crate::test_fixtures::socket_fixture();
    if !crate::test_fixtures::run_isolated(
        "tui::interaction_collector::tests::resident_memory_growth_ignores_neighbor_unmapping",
        |command| {
            command.env("PERE_TEST_RSS_PEER", directory.path().join("peer"));
        },
    ) {
        return;
    }
    let path = std::env::var_os("PERE_TEST_RSS_PEER").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let (ready, receive) = std::sync::mpsc::channel();
    let neighbor = std::thread::spawn(move || {
        let pages = ResidentPages::new(128 << 20);
        ready.send(()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.read_exact(&mut [0]).unwrap();
        drop(pages);
        peer.write_all(&[1]).unwrap();
    });
    receive.recv().unwrap();
    resident_memory_samples_without_allocating_and_follows_growth();
    neighbor.join().unwrap();
}

#[test]
fn interaction_records_carry_resident_memory_into_details_and_dump() {
    let mut aggregate = Aggregate {
        memory: ProcessMemory::open(),
        ..Aggregate::default()
    };
    let at = Instant::now();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for id in 1..=200 {
            aggregate.record(Record::EventStarted {
                id: EventId(id),
                origin: Origin::Key,
                at,
            });
            aggregate.record(Record::EventEnded {
                class: event_trace::EventClass::Interaction,
                id: EventId(id),
                origin: Origin::Key,
                outcome: event_trace::Outcome::Presented,
                started: at,
                ended: at + Duration::from_micros(300),
                first_response: None,
            });
        }
    });
    assert_eq!(allocations, 0, "sampling stays allocation-free per record");
    let events = aggregate.statistics.recent_events();
    assert!(events.iter().all(|event| event.memory_kib > 0));
    let permit = WorkerPermit::for_test();
    let output: Value =
        serde_json::from_str(&aggregate.dump(at, SystemTime::now(), 0, &permit).unwrap()).unwrap();
    assert!(output["recent_samples"][0]["memory_kib"].as_u64().unwrap() > 0);
    assert!(output["memory"]["latest_kib"].as_u64().unwrap() > 0);
    assert_eq!(output["memory"]["metric"], "resident_set");
    let snapshot = aggregate.statistics.snapshot(100).projection;
    assert!(snapshot.contains("Resident memory · latest"));
    assert!(snapshot.contains("ms at snapshot"));
    assert!(snapshot.contains(&format!("Process ID {}", std::process::id())));
    assert!(snapshot.contains("● Resident memory"));
}

#[test]
fn idle_memory_samples_take_no_record_or_trace_position() {
    let mut aggregate = Aggregate {
        memory: ProcessMemory::open(),
        ..Aggregate::default()
    };
    retained_right(&mut aggregate, 1, Instant::now());
    let (records, trace, version) = (
        aggregate.records,
        aggregate.trace.len(),
        aggregate.statistics.recent_events().len(),
    );
    let at = Instant::now() + MEMORY_INTERVAL;
    for tick in 0..10 {
        aggregate.idle_memory_sample(
            at + Duration::from_millis(500 * tick),
            Duration::from_millis(500 * tick),
        );
    }
    assert_eq!(aggregate.records, records);
    assert_eq!(aggregate.trace.len(), trace);
    assert_eq!(aggregate.statistics.recent_events().len(), version);
    let output: Value = serde_json::from_str(
        &aggregate
            .dump(
                Instant::now(),
                SystemTime::now(),
                0,
                &WorkerPermit::for_test(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        output["memory"]["idle_samples"].as_array().unwrap().len(),
        10
    );
}

// Oracle: the pre-streaming implementation, building the whole document as
// one `Value`, kept to prove the streamed dump is byte-identical.
impl Aggregate {
    fn legacy_dump(
        &self,
        epoch: Instant,
        unix_epoch: SystemTime,
        dropped: u64,
        permit: &WorkerPermit,
    ) -> Result<String, String> {
        let mut output: Value = serde_json::from_str(&self.statistics.dump_json())
            .map_err(|error| error.to_string())?;
        output["memory_budget"] = json!({
            "record_bytes": event_trace::RECORD_BYTES,
            "batch_bytes": event_trace::BATCH_BYTES,
            "capture_per_thread": {
                "effective_record_capacity": self.settings.capture_capacity,
                "fixed_record_capacity": event_trace::RECORDS_PER_BATCH,
                "fixed_batch_bytes": event_trace::BATCH_BYTES,
            "fixed_capture_bytes": event_trace::CAPTURE_BYTES,
            },
            "queued_batches": {
                "configured_capacity": self.settings.queued_batches,
                "payload_budget_bytes": self.settings.queued_batches * event_trace::BATCH_BYTES,
            },
            "retained_trace": {
                "configured_record_capacity": self.trace_capacity,
                "allocated_record_capacity": self.trace.capacity(),
                "configured_payload_bytes": self.trace_capacity * event_trace::RECORD_BYTES,
                "allocated_payload_bytes": self.trace.capacity() * event_trace::RECORD_BYTES,
            },
            "recent_samples": self.statistics.memory_capacity_report(),
            "pending_event_contexts": {
                "configured_event_capacity": self.pending_contexts.capacity(),
                "allocated_payload_bytes": self.pending_contexts.allocated_bytes(),
                "events_evicted": self.pending_contexts.evictions(),
            },
            "scope": "platform payload sizes; capture is per participating thread; excludes allocator/channel bookkeeping, correlation maps, fixed statistics, and explicit dump serialization",
        });
        let mut records = Vec::with_capacity(self.trace.len());
        for (index, record) in self.trace.iter().enumerate() {
            if index.is_multiple_of(256) {
                permit.check()?;
            }
            records.push(record_json(
                *record,
                epoch,
                &crate::mode::Catalog::default(),
            ));
        }
        let contexts = self.statistics.context_records(permit)?;
        output["retained_event_contexts"] = json!({
            "scope": "latest semantic context owned by each retained interaction; independent of raw span retention",
            "event_capacity": self.settings.recent_capacity,
            "records": contexts.into_iter().map(|record| record_json(record, epoch, &crate::mode::Catalog::default())).collect::<Vec<_>>(),
        });
        output["interaction_population"] = json!({
            "included_class": "interaction",
            "excluded_classes": ["animation", "diagnostic"],
            "raw_trace_includes_animations": true,
        });
        output["trace"] = json!({
            "time_unit": "nanoseconds since program main entry",
            "record_capacity": self.trace_capacity,
            "total_records_received": self.records,
            "old_records_evicted": self.retained_total.saturating_sub(self.trace.len() as u64),
            "transport_records_dropped": dropped,
            "unmatched_start_capacity": MATCH_CAPACITY,
            "unmatched_starts_retained": self.starts.len(),
            "unmatched_starts_evicted": self.starts_evicted,
            "ends_missing_start_evicted": self.ends_evicted,
            "ends_waiting_for_start": self.pending_ends.values().map(|record| match *record {
                Record::EventEnded {id, class, origin, outcome, ended, first_response, ..} => json!({
                    "event_id": id.0, "class": class, "origin": kind(origin), "outcome": outcome_kind(outcome),
                    "start_ns": null,
                    "end_ns": ended.saturating_duration_since(epoch).as_nanos().to_string(),
                    "first_response_ns": first_response.map(|at| at.saturating_duration_since(epoch).as_nanos().to_string()),
                }),
                _ => unreachable!("pending end map contains only event ends"),
            }).collect::<Vec<_>>(),
            "snapshot_cutoff": "bounded accepted batch prefix; concurrent publications may be included or deferred; unpublished TLS records are excluded",
            "correlation": "event_id joins event start/end, spans and milestones; parent_span_id joins nested spans; thread_id identifies span execution",
            "records": records,
        });
        output["resourceSpans"] = json!([{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "peregrine"}}]},
            "scopeSpans": [{"scope": {"name": "peregrine.event_trace"},
                "spans": self.legacy_otel_spans(epoch, unix_epoch, permit)?}],
        }]);
        output["trace_format"] = json!({
            "semantics": "OpenTelemetry-compatible trace/span/event/link model; custom JSON report, not an OTLP wire envelope",
            "incomplete_retention": "root spans without retained event ends are omitted; parents, events and links may be missing after bounded retention or transport loss",
        });
        permit.check()?;
        Ok(output.to_string())
    }

    fn legacy_otel_spans(
        &self,
        epoch: Instant,
        unix_epoch: SystemTime,
        permit: &WorkerPermit,
    ) -> Result<Vec<Value>, String> {
        let unix_ns = |at: Instant| {
            unix_epoch
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .saturating_add(at.saturating_duration_since(epoch).as_nanos())
                .to_string()
        };
        let mut spans = Vec::new();
        let mut indices = HashMap::new();
        for (index, record) in self.trace.iter().enumerate() {
            if index.is_multiple_of(256) {
                permit.check()?;
            }
            let (span_id, value) = match *record {
                Record::EventEnded {
                    id,
                    class,
                    origin,
                    outcome,
                    started,
                    ended,
                    ..
                } => {
                    let context = Context::root(id);
                    let status = match outcome {
                        event_trace::Outcome::Presented | event_trace::Outcome::NoChange => {
                            event_trace::Status::Ok
                        }
                        event_trace::Outcome::Failed => event_trace::Status::Error,
                        _ => event_trace::Status::Unset,
                    };
                    (
                        context.span_id,
                        json!({
                            "traceId": trace_id(context), "spanId": span_id(context),
                            "name": format!("event.{origin:?}"), "kind": "INTERNAL",
                            "startTimeUnixNano": unix_ns(started), "endTimeUnixNano": unix_ns(ended),
                            "attributes": [{"key": "pere.event_id", "value": {"intValue": id.0.to_string()}},
                                {"key": "pere.event.class", "value": {"stringValue": serde_json::to_value(class).unwrap()}},
                                {"key": "pere.origin", "value": {"stringValue": serde_json::to_value(origin).unwrap()}},
                                {"key": "pere.outcome", "value": {"stringValue": serde_json::to_value(outcome).unwrap()}}],
                            "events": [], "links": [], "status": {"code": status_code(status)},
                        }),
                    )
                }
                Record::Span {
                    id,
                    span,
                    trace_id,
                    parent,
                    phase,
                    start,
                    end,
                    thread,
                    status,
                    ..
                } => (
                    span,
                    json!({
                        "traceId": format!("{:032x}", trace_id.0), "spanId": format!("{:016x}", span.0),
                        "parentSpanId": parent.map(|id| format!("{:016x}", id.0)),
                        "name": serde_json::to_value(phase).unwrap(), "kind": "INTERNAL",
                        "startTimeUnixNano": unix_ns(start), "endTimeUnixNano": unix_ns(end),
                        "attributes": [{"key": "pere.event_id", "value": {"intValue": id.0.to_string()}},
                            {"key": "thread.id", "value": {"intValue": thread.to_string()}}],
                        "events": [], "links": [], "status": {"code": status_code(status)},
                    }),
                ),
                _ => continue,
            };
            indices.insert(span_id, spans.len());
            spans.push(value);
        }
        for (index, record) in self.trace.iter().enumerate() {
            if index.is_multiple_of(256) {
                permit.check()?;
            }
            if let Record::Command {
                context,
                namespace,
                mode,
                name,
            } = *record
            {
                if let Some(index) = indices.get(&context.span_id) {
                    let attributes = spans[*index]["attributes"]
                        .as_array_mut()
                        .expect("span attributes");
                    attributes.retain(|value| value["key"] != "pere.command");
                    attributes.push(json!({"key":"pere.command", "value": {"stringValue": super::super::interaction_details::command_label(namespace, mode, name)}}));
                }
                continue;
            }
            let (owner, collection, value) = match *record {
                Record::StartupRequest { id, target } => (
                    Context::root(id).span_id,
                    "attributes",
                    json!({"key":"pere.startup.request","value":{"stringValue":super::super::interaction_details::startup_label(target)}}),
                ),
                Record::Resource {
                    id,
                    role,
                    original_len,
                    bytes,
                    truncated,
                } => (
                    Context::root(id).span_id,
                    "events",
                    json!({"name":"resource evidence", "attributes":[
                        {"key":"pere.resource.role","value":{"stringValue":serde_json::to_value(role).unwrap()}},
                        {"key":"pere.resource.snapshot","value":{"stringValue":super::super::interaction_details::resource_label(&crate::mode::Catalog::default(),original_len,&bytes,truncated)}},
                        {"key":"pere.resource.truncated","value":{"boolValue":truncated}},
                    ]}),
                ),
                Record::Presentation {
                    id,
                    frame,
                    serial,
                    at,
                    changed,
                    rows,
                    bytes,
                    kept_body_rows,
                } => (
                    Context::root(id).span_id,
                    "events",
                    json!({
                        "name": "presentation", "timeUnixNano": unix_ns(at),
                        "attributes": [
                            {"key": "pere.presentation.frame", "value": {"intValue": frame.to_string()}},
                            {"key": "pere.presentation.serial", "value": {"intValue": serial.to_string()}},
                            {"key": "pere.presentation.changed", "value": {"boolValue": changed}},
                            {"key": "pere.presentation.rows", "value": {"intValue": rows.to_string()}},
                            {"key": "pere.presentation.bytes", "value": {"intValue": bytes.to_string()}},
                            {"key": "pere.presentation.kept_body_rows", "value": {"boolValue": kept_body_rows}},
                        ],
                    }),
                ),
                Record::Milestone { id, name, at } => (
                    Context::root(id).span_id,
                    "events",
                    json!({
                        "name": serde_json::to_value(name).unwrap(), "timeUnixNano": unix_ns(at), "attributes": [],
                    }),
                ),
                Record::Link { context, target } => (
                    context.span_id,
                    "links",
                    json!({
                        "traceId": trace_id(target), "spanId": span_id(target), "attributes": [],
                    }),
                ),
                Record::Attribute {
                    context,
                    key,
                    value,
                } => (
                    context.span_id,
                    "attributes",
                    json!({
                        "key": key, "value": attribute_value(value),
                    }),
                ),
                _ => continue,
            };
            if let Some(index) = indices.get(&owner) {
                spans[*index][collection]
                    .as_array_mut()
                    .expect("span collection is an array")
                    .push(value);
            }
        }
        Ok(spans)
    }
}

fn without_capture_time(json: &str) -> String {
    let start = json.find("\"captured_at_unix_ms\":").expect("capture time");
    let end = start + json[start..].find(',').expect("field end");
    format!("{}{}", &json[..start], &json[end..])
}

fn rich_aggregate(epoch: Instant) -> Aggregate {
    let mut aggregate = Aggregate::default();
    for id in 1..=3 {
        retained_right(&mut aggregate, id, epoch + Duration::from_millis(id * 40));
    }
    let root = Context::root(EventId(2));
    let child = Context {
        span_id: SpanId(0xabc),
        ..root
    };
    let at = epoch + Duration::from_millis(100);
    for (span, start) in [(child.span_id, 1), (child.span_id, 2), (SpanId(0xdef), 3)] {
        aggregate.record(Record::Span {
            id: root.event_id,
            span,
            trace_id: root.trace_id,
            kind: SpanKind::Internal,
            status: Status::Ok,
            parent: (start != 3).then_some(root.span_id),
            phase: Phase::Task,
            start: at + Duration::from_millis(start),
            end: at + Duration::from_millis(start + 5),
            thread: 8,
        });
    }
    let other = Context {
        span_id: SpanId(0xdef),
        ..root
    };
    for context in [child, other, Context::root(EventId(999))] {
        aggregate.record(Record::Attribute {
            context,
            key: "pere.command",
            value: AttributeValue::Text("injected"),
        });
        aggregate.record(Record::Command {
            context,
            namespace: &["core"],
            mode: Some("org-mode"),
            name: "next-line",
        });
        aggregate.record(Record::Attribute {
            context,
            key: "pere.rows",
            value: AttributeValue::U64(7),
        });
        aggregate.record(Record::Attribute {
            context,
            key: "pere.flag",
            value: AttributeValue::Bool(true),
        });
        aggregate.record(Record::Link {
            context,
            target: Context::root(EventId(1)),
        });
    }
    aggregate.record(Record::Milestone {
        id: root.event_id,
        name: Milestone::Flushed,
        at,
    });
    aggregate.record(Record::Presentation {
        id: root.event_id,
        frame: 4,
        serial: 5,
        at,
        changed: true,
        rows: 24,
        bytes: 900,
        kept_body_rows: false,
    });
    // An end whose start never arrived waits in the pending map.
    aggregate.record(Record::EventEnded {
        id: EventId(4242),
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Failed,
        started: epoch,
        ended: at,
        first_response: Some(at),
    });
    assert!(!aggregate.pending_ends.is_empty());
    aggregate
}

#[test]
fn streamed_dump_is_byte_identical_to_the_value_tree_it_replaced() {
    let epoch = Instant::now();
    let unix_epoch = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let aggregate = rich_aggregate(epoch);
    let permit = WorkerPermit::for_test();
    let streamed = aggregate.dump(epoch, unix_epoch, 3, &permit).unwrap();
    let tree = aggregate
        .legacy_dump(epoch, unix_epoch, 3, &permit)
        .unwrap();
    assert!(tree.contains("injected") && tree.contains("ends_waiting_for_start"));
    assert_eq!(without_capture_time(&streamed), without_capture_time(&tree));
    // An empty aggregate takes the same path.
    let empty = Aggregate::default();
    assert_eq!(
        without_capture_time(&empty.dump(epoch, unix_epoch, 0, &permit).unwrap()),
        without_capture_time(&empty.legacy_dump(epoch, unix_epoch, 0, &permit).unwrap()),
    );
}

#[test]
fn dump_reaches_bounded_sink_before_preparing_the_trace() {
    struct Refuse;
    impl std::io::Write for Refuse {
        fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("sink closed"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let epoch = Instant::now();
    let mut aggregate = Aggregate::default();
    for id in 1..=2048 {
        retained_right(&mut aggregate, id, epoch);
    }
    let permit = WorkerPermit::for_test();
    let cancelled = super::super::interaction_dump::RequestCancellation::default();
    let check = DumpCheck {
        permit: &permit,
        cancelled: &cancelled,
        catalog: &crate::mode::Catalog::default(),
    };
    let (_, statistics_allocations) =
        crate::alloc_count::count_allocations(|| aggregate.statistics.dump_json());
    let mut sink = std::io::BufWriter::with_capacity(1, Refuse);
    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        aggregate.write_dump(&mut sink, epoch, UNIX_EPOCH, 0, &check)
    });
    assert!(result.is_err());
    // Serialization cannot first build the trace/index or a complete export:
    // the sink rejects its opening bytes before that retained-data work.
    assert!(
        allocations <= statistics_allocations + 200,
        "{allocations} allocations before sink failure, {statistics_allocations} in statistics preparation"
    );
    // Control: the former full-output reply does all trace work before the
    // same sink can reject it, and therefore fails the streaming ceiling.
    let mut control_sink = std::io::BufWriter::with_capacity(1, Refuse);
    let (_, control_allocations) = crate::alloc_count::count_allocations(|| {
        let output = aggregate.dump(epoch, UNIX_EPOCH, 0, &permit).unwrap();
        control_sink.write_all(output.as_bytes())
    });
    assert!(control_allocations > statistics_allocations + 200);
}

#[test]
fn cancelled_dump_reports_the_cancellation() {
    let epoch = Instant::now();
    let aggregate = rich_aggregate(epoch);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (result_tx, result_rx) = mpsc::channel();
    let job = WorkerJob::spawn("Cancelled dump", move |permit| {
        ready_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        result_tx
            .send(aggregate.dump(epoch, UNIX_EPOCH, 0, permit))
            .unwrap();
        Ok(())
    });
    ready_rx.recv().unwrap();
    drop(job);
    go_tx.send(()).unwrap();
    assert_eq!(result_rx.recv().unwrap().unwrap_err(), "cancelled");
}

/// Run under massif to compare dump peaks: `PERE_DUMP_PROBE=none|streamed|tree
/// valgrind --tool=massif <test binary> dump_peak_heap_probe --ignored --nocapture`.
#[test]
#[ignore = "heap probe for valgrind massif"]
fn dump_peak_heap_probe() {
    let epoch = Instant::now();
    let mut aggregate = Aggregate::default();
    let size = std::env::var("PERE_DUMP_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2048u64);
    for id in 1..=size {
        let at = epoch + Duration::from_micros(id * 50);
        retained_right(&mut aggregate, id, at);
        for span in 0..2 {
            aggregate.record(Record::Span {
                id: EventId(id),
                span: SpanId(id * 8 + span),
                trace_id: Context::root(EventId(id)).trace_id,
                kind: SpanKind::Internal,
                status: Status::Ok,
                parent: Some(Context::root(EventId(id)).span_id),
                phase: Phase::Task,
                start: at,
                end: at + Duration::from_micros(20),
                thread: 3,
            });
        }
    }
    let permit = WorkerPermit::for_test();
    let mode = std::env::var("PERE_DUMP_PROBE").unwrap_or_default();
    let bytes = match mode.as_str() {
        "streamed" => {
            let data = aggregate.dump(epoch, UNIX_EPOCH, 0, &permit).unwrap();
            if let Some(path) = std::env::var_os("PERE_DUMP_FILE") {
                std::fs::write(path, &data).unwrap();
            }
            data.len()
        }
        "file" => {
            let path = std::env::var_os("PERE_DUMP_FILE").expect("PERE_DUMP_FILE is required");
            let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            let cancelled = super::super::interaction_dump::RequestCancellation::default();
            let check = DumpCheck {
                permit: &permit,
                cancelled: &cancelled,
                catalog: &crate::mode::Catalog::default(),
            };
            aggregate
                .write_dump(&mut out, epoch, UNIX_EPOCH, 0, &check)
                .unwrap();
            std::io::Write::flush(&mut out).unwrap();
            std::fs::metadata(path).unwrap().len() as usize
        }
        "tree" => aggregate
            .legacy_dump(epoch, UNIX_EPOCH, 0, &permit)
            .unwrap()
            .len(),
        _ => 0,
    };
    eprintln!("probe {mode}: output bytes {bytes}");
}

/// One key interaction as the interaction timer emits it: semantic
/// context, then contiguous UI phase spans tiling origin to end.
fn phased_key(
    aggregate: &mut Aggregate,
    id: u64,
    at: Instant,
    keys: &[crossterm::event::KeyEvent],
    name: &'static str,
) {
    phased_key_with(aggregate, id, at, keys, name, &KEY_PHASES);
}

const KEY_PHASES: [(Phase, u64); 8] = [
    (Phase::Queue, 2),
    (Phase::Dispatch, 5000),
    (Phase::Task, 30),
    (Phase::RenderReady, 1),
    (Phase::Composite, 80),
    (Phase::Encode, 20),
    (Phase::Write, 9),
    (Phase::Task, 0),
];

fn phased_key_with(
    aggregate: &mut Aggregate,
    id: u64,
    at: Instant,
    keys: &[crossterm::event::KeyEvent],
    name: &'static str,
    phases: &[(Phase, u64)],
) {
    let event = EventId(id);
    let root = Context::root(event);
    let last = *keys.last().unwrap();
    let mut chord = [last; 4];
    chord[..keys.len()].copy_from_slice(keys);
    aggregate.record(Record::InputKey {
        id: event,
        key: last,
    });
    aggregate.record(Record::OwnerMode {
        id: event,
        mode: crate::command_name::Name::core("interaction-stats-mode"),
    });
    aggregate.record(Record::Keymap {
        id: event,
        kind: "global",
        mode: None,
        sequence_len: keys.len() as u32,
    });
    aggregate.record(Record::KeySequence {
        id: event,
        offset: 0,
        len: keys.len() as u8,
        total: keys.len() as u32,
        keys: chord,
    });
    aggregate.record(Record::Command {
        context: root,
        namespace: &["core"],
        mode: None,
        name,
    });
    aggregate.record(Record::EventStarted {
        id: event,
        origin: Origin::Key,
        at,
    });
    aggregate.record(Record::Attribute {
        context: root,
        key: "pere.event.id",
        value: AttributeValue::U64(id),
    });
    let mut since = at;
    for (offset, &(phase, micros)) in phases.iter().enumerate() {
        let end = since + Duration::from_micros(micros);
        aggregate.record(Record::Span {
            id: event,
            span: SpanId(id + 1 + offset as u64),
            trace_id: root.trace_id,
            kind: SpanKind::Internal,
            status: Status::Unset,
            parent: Some(root.span_id),
            phase,
            start: since,
            end,
            thread: 1,
        });
        since = end;
    }
    aggregate.record(Record::Milestone {
        id: event,
        name: Milestone::Flushed,
        at: since,
    });
    aggregate.record(Record::EventEnded {
        id: event,
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Presented,
        started: at,
        ended: since,
        first_response: Some(since),
    });
}

fn detail_text(aggregate: &Aggregate, ordinal: usize) -> String {
    let permit = WorkerPermit::for_test();
    let report = aggregate
        .statistics
        .report_trace(&aggregate.trace, &permit)
        .unwrap();
    let detail = super::super::interaction_details::event_report(
        &report,
        aggregate.statistics.recent_events()[ordinal],
        &crate::mode::Catalog::default(),
        &permit,
    )
    .unwrap();
    crate::org_node::write_document("", [detail], 4096, crate::org_node::Spacing::Compact)
        .text
        .into_owned()
}

#[test]
fn phase_spans_outlive_the_raw_trace_ring_for_prefix_and_plain_keys() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 32,
        recent_capacity: 64,
        ..Default::default()
    });
    let at = Instant::now();
    let f7 = KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE);
    let m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
    let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
    phased_key(&mut aggregate, 100, at, &[f7, m], "consult-buffers");
    phased_key(
        &mut aggregate,
        200,
        at + Duration::from_millis(10),
        &[left],
        "backward-char",
    );
    let fresh = detail_text(&aggregate, 1);
    assert!(fresh.contains("Command: core/backward-char."), "{fresh}");
    assert!(!fresh.contains("raw trace has expired"), "{fresh}");
    assert!(fresh.contains("| Frame pacing | not entered |"), "{fresh}");
    // Later interactions push both events' raw records out of the ring.
    for id in 0..8 {
        phased_key(
            &mut aggregate,
            1000 + id * 100,
            at + Duration::from_millis(20 + id * 10),
            &[left],
            "backward-char",
        );
    }
    assert!(!aggregate.trace.iter().any(|record| matches!(record,
        Record::Span { id, .. } | Record::Milestone { id, .. } if id.0 == 100 || id.0 == 200
    )));
    for (ordinal, keys, command) in [
        (0, "<f7> m", "core/consult-buffers"),
        (1, "<left>", "core/backward-char"),
    ] {
        let text = detail_text(&aggregate, ordinal);
        assert!(text.contains(keys), "{text}");
        assert!(text.contains(&format!("Command: {command}.")), "{text}");
        for row in [
            "| Before UI admission | 0 µs |",
            "| Queue | 2 µs |",
            "| Dispatch | 5.00 ms |",
            "| Task / wait | 30 µs |",
            "| Render ready | 1 µs |",
            "| Frame pacing | not entered |",
            "| Composite | 80 µs |",
            "| Encode | 20 µs |",
            "| Write / flush | 9 µs |",
            "| Unattributed time | 0 µs |",
        ] {
            assert!(text.contains(row), "missing {row:?} in {text}");
        }
        assert!(!text.contains("unknown"), "{text}");
        assert!(
            text.contains("raw trace has expired from the span ring"),
            "{text}"
        );
    }
}

#[test]
fn phase_spans_beyond_the_sample_slots_are_merged_or_counted() {
    use super::super::interaction_event_context::PHASE_SPANS;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut aggregate = Aggregate::default();
    let at = Instant::now();
    let id = EventId(7);
    let root = Context::root(id);
    let key = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
    aggregate.record(Record::InputKey { id, key });
    aggregate.record(Record::EventStarted {
        id,
        origin: Origin::Key,
        at,
    });
    let mut since = at;
    // Alternating phases cannot merge into the last slot, so the overflow
    // is counted instead of silently dropped.
    let phases = (0..PHASE_SPANS + 3)
        .map(|index| {
            if index % 2 == 0 {
                Phase::Task
            } else {
                Phase::RenderReady
            }
        })
        .collect::<Vec<_>>();
    for (index, phase) in phases.into_iter().enumerate() {
        let end = since + Duration::from_micros(10);
        aggregate.record(Record::Span {
            id,
            span: SpanId(8 + index as u64),
            trace_id: root.trace_id,
            kind: SpanKind::Internal,
            status: Status::Unset,
            parent: Some(root.span_id),
            phase,
            start: since,
            end,
            thread: 1,
        });
        since = end;
    }
    aggregate.record(Record::EventEnded {
        id,
        class: event_trace::EventClass::Interaction,
        origin: Origin::Key,
        outcome: event_trace::Outcome::Presented,
        started: at,
        ended: since,
        first_response: None,
    });
    let text = detail_text(&aggregate, 0);
    assert!(
        text.contains("| Phase spans not retained | 3 (30 µs) |"),
        "{text}"
    );
    assert!(text.contains("| Unattributed time | 30 µs |"), "{text}");
    assert!(text.contains("| Frame pacing | unknown |"), "{text}");
}

#[test]
fn a_lone_esc_detail_names_its_decoder_wait() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut aggregate = Aggregate::default();
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let mut phases = vec![(Phase::EscapeWait, 10_000)];
    phases.extend_from_slice(&KEY_PHASES);
    phased_key_with(
        &mut aggregate,
        5,
        Instant::now(),
        &[esc],
        "menu-cancel",
        &phases,
    );
    let text = detail_text(&aggregate, 0);
    assert!(text.contains("| Esc wait | 10.00 ms |"), "{text}");
    assert!(text.contains("| Queue | 2 µs |"), "{text}");
    assert!(text.contains("| Before UI admission | 0 µs |"), "{text}");
    assert!(text.contains("| Unattributed time | 0 µs |"), "{text}");
    phased_key(&mut aggregate, 50, Instant::now(), &[esc], "menu-cancel");
    assert!(!detail_text(&aggregate, 1).contains("Esc wait"));
}

#[test]
fn ui_thread_usage_separates_work_from_descheduled_time() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut aggregate = Aggregate::with_settings(super::super::config::Telemetry {
        span_capacity: 32,
        recent_capacity: 64,
        ..Default::default()
    });
    let at = Instant::now();
    let m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
    // The usage record precedes the end, as the interaction timer emits it.
    aggregate.record(Record::ThreadUsage {
        id: EventId(100),
        capture: event_trace::UsageCapture::Full,
        since: at + Duration::from_micros(2),
        until: at + Duration::from_micros(5142),
        cpu_ns: 200_000,
        involuntary: 3,
        voluntary: 0,
        cpu_start: 4,
        cpu_end: 3,
    });
    phased_key(&mut aggregate, 100, at, &[m], "consult-buffers");
    let dump: Value = serde_json::from_str(
        &aggregate
            .dump(at, UNIX_EPOCH, 0, &WorkerPermit::for_test())
            .unwrap(),
    )
    .unwrap();
    let usage = dump["trace"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["type"] == "ui_thread_usage")
        .expect("raw usage record in the dump");
    assert_eq!(usage["cpu_ns"], 200_000);
    assert_eq!(usage["involuntary_context_switches"], 3);
    assert_eq!(usage["cpu_start"], 4);
    assert_eq!(usage["cpu_end"], 3);
    for id in 0..4 {
        phased_key(
            &mut aggregate,
            1000 + id * 100,
            at + Duration::from_millis(10 + id * 10),
            &[m],
            "consult-buffers",
        );
    }
    // Kept with the sample after the raw ring has dropped it.
    let text = detail_text(&aggregate, 0);
    assert!(
        text.contains("| UI thread on CPU | 200 µs of 5.14 ms from admission |"),
        "{text}"
    );
    assert!(
        text.contains("| UI thread off CPU | 4.94 ms; preempted 3, blocked 0 |"),
        "{text}"
    );
    // The frequency class depends on the host; the CPU numbers do not.
    let core = text
        .lines()
        .find(|line| line.starts_with("| UI thread core | 3"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(core.contains(", moved from 4"), "{core}");
    assert!(!detail_text(&aggregate, 1).contains("UI thread on CPU"));
}

#[test]
fn cancelled_full_snapshot_stops_after_first_timeline_column() {
    let (reached_tx, reached_rx) = mpsc::sync_channel(0);
    let (resume_tx, resume_rx) = mpsc::sync_channel(0);
    let observer = Arc::new(super::super::interaction_statistics::SnapshotObserver {
        columns: std::sync::atomic::AtomicUsize::new(0),
        row_groups: std::sync::atomic::AtomicUsize::new(0),
        replies: std::sync::atomic::AtomicUsize::new(0),
        reached: reached_tx,
        resume: std::sync::Mutex::new(resume_rx),
    });
    let reader = event_trace::reader_with_deferred_batches(&[]);
    let (request, requests) = mpsc::channel();
    let (send, reply) = crate::worker::ui_sync_channel(1, crate::wake::COLLECTOR_RESULTS);
    request
        .send(Request {
            kind: RequestKind::Snapshot(100),
            catalog: Default::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture(),
            observer: Some(Arc::clone(&observer)),
            reply_gate: None,
        })
        .unwrap();
    drop(request);
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let job = WorkerJob::spawn_service("snapshot cancellation test", move |permit| {
        let settings = super::super::config::Telemetry {
            recent_capacity: 65_536,
            ..Default::default()
        };
        let result = collect(
            reader,
            requests,
            Replies::new(send),
            settings,
            &AtomicBool::new(false),
            false,
            permit,
        );
        done_tx.send(()).unwrap();
        result
    });
    reached_rx.recv_timeout(Duration::from_secs(20)).unwrap();
    job.cancel();
    resume_tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(observer.columns.load(Ordering::SeqCst), 1);
    assert_eq!(observer.row_groups.load(Ordering::SeqCst), 0);
    assert_eq!(observer.replies.load(Ordering::SeqCst), 0);
    assert!(reply.try_recv().is_err());
}

pub(in crate::tui) fn test_dump_sender() -> (
    DumpSender,
    mpsc::Receiver<super::super::interaction_dump::Transaction>,
) {
    let (sender, requests) = mpsc::sync_channel::<Request>(1);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok(request) = requests.recv() {
            if let RequestKind::Dump(transaction) = request.kind {
                let _ = tx.send(transaction);
            }
        }
    });
    (
        DumpSender {
            catalog: Default::default(),
            sender,
            context: None,
            notification: crate::wake::NotificationContext::capture(),
        },
        rx,
    )
}
