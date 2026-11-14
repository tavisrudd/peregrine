use super::*;
use crossterm::event::{KeyCode, KeyModifiers};

fn task(context: Context, name: &'static str) -> Record {
    Record::Attribute {
        context,
        key: "pere.task.name",
        value: AttributeValue::Text(name),
    }
}

#[test]
fn task_label_keeps_exact_root_context_and_ignores_nested_attributes() {
    let root = Context {
        trace_id: crate::event_trace::TraceId(0x1234),
        ..Context::root(EventId(4))
    };
    let nested = Context {
        span_id: SpanId(40),
        ..root
    };
    let mut context = EventContext::default();
    context.observe(task(root, "startup-scan"));
    context.observe(task(nested, "nested-task"));
    assert_eq!(record_event_id(task(nested, "nested-task")), None);
    assert_eq!(
        record_event_id(Record::Attribute {
            context: root,
            key: "pere.task.name",
            value: AttributeValue::U64(5),
        }),
        None
    );
    let mut records = VecDeque::new();
    context.append_records(root.event_id, &mut records);
    assert_eq!(records.len(), 1);
    assert!(matches!(records[0], Record::Attribute {
        context: retained, key: "pere.task.name", value: AttributeValue::Text("startup-scan"),
    } if retained == root));
}

#[test]
#[should_panic(expected = "semantic context belongs to one event")]
fn task_label_cannot_cross_event_ownership() {
    let mut context = EventContext::default();
    context.observe(task(Context::root(EventId(4)), "first"));
    context.observe(task(Context::root(EventId(6)), "second"));
}

#[test]
fn root_task_retention_reuses_pending_slots_without_allocating() {
    let mut pending = PendingContexts::with_capacity(4);
    let mut records = VecDeque::with_capacity(1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for id in 0..1024 {
            let root = Context::root(EventId(id));
            pending.observe(root.event_id, task(root, "startup-scan"));
            pending.observe(
                root.event_id,
                task(
                    Context {
                        span_id: SpanId(20_000 + id),
                        ..root
                    },
                    "nested",
                ),
            );
            // Ingestion routes only semantic records into this pool.
            let context = pending.take(root.event_id).unwrap();
            records.clear();
            context.append_records(root.event_id, &mut records);
            assert!(matches!(
                records[0],
                Record::Attribute {
                    context: retained,
                    value: AttributeValue::Text("startup-scan"),
                    ..
                } if retained == root
            ));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(pending.evictions(), 0);
    assert_eq!(crate::event_trace::RECORD_BYTES, 96);
}

#[test]
fn delegated_command_and_implementation_survive_raw_trace_eviction() {
    let context = Context::root(EventId(7));
    let identity = crate::event_trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "menu-accept",
    };
    let owner = Name::core("command-palette-mode");
    let mut evidence = EventContext::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            evidence.observe(Record::CommandTrigger { context, identity });
            evidence.observe(Record::CommandImplementation { context, owner });
            evidence.observe(Record::Command {
                context,
                namespace: &["core"],
                mode: None,
                name: "split-window-right",
            });
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(crate::event_trace::RECORD_BYTES, 96);
    let mut retained = VecDeque::new();
    evidence.append_records(context.event_id, &mut retained);
    assert_eq!(retained.len(), 3);
    assert!(
        matches!(retained[0], Record::CommandTrigger { identity: trigger, .. } if trigger == identity)
    );
    assert!(
        matches!(retained[1], Record::CommandImplementation { owner: observed, .. } if observed == owner)
    );
    assert!(matches!(
        retained[2],
        Record::Command {
            name: "split-window-right",
            ..
        }
    ));
}

#[test]
#[should_panic(expected = "semantic context belongs to one event")]
fn context_cannot_accept_another_events_evidence() {
    let mut context = EventContext::default();
    context.observe(Record::InputKey {
        id: EventId(1),
        key: KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
    });
    context.observe(Record::InputKey {
        id: EventId(2),
        key: KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
    });
}

#[test]
fn wait_and_three_masks_survive_raw_trace_eviction_without_allocating() {
    let id = EventId(27);
    let wait = crate::event_trace::InputWait {
        event: id.0,
        path: crate::event_trace::InputWaitPath::Query,
        kernel_query: 1,
        worker_bits: crate::wake::MODE_RESULTS,
        notification_generation: 7,
        ..Default::default()
    };
    let mut evidence = EventContext::default();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for record in wait.records(id) {
            evidence.observe(record);
        }
        for (kind, mask) in [
            (
                crate::event_trace::WorkKind::Pending,
                crate::wake::MODE_RESULTS,
            ),
            (crate::event_trace::WorkKind::Armed, 1),
            (
                crate::event_trace::WorkKind::Collected,
                crate::wake::COLLECTOR_RESULTS,
            ),
        ] {
            evidence.observe(Record::WorkBits { id, kind, mask });
        }
    });
    assert_eq!(allocations, 0);
    let mut records = VecDeque::new();
    evidence.append_records(id, &mut records);
    let mut retained = crate::event_trace::InputWait::default();
    for record in &records {
        retained.observe(*record);
    }
    assert_eq!(retained, wait);
    assert!(records.iter().any(|record| matches!(record, Record::WorkBits { kind: crate::event_trace::WorkKind::Collected, mask, .. } if *mask == crate::wake::COLLECTOR_RESULTS)));
}

#[test]
fn semantic_context_is_fixed_and_observation_allocates_nothing() {
    let id = EventId(9);
    let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    let mut evidence = EventContext::default();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            evidence.observe(Record::InputKey { id, key });
            evidence.observe(Record::OwnerMode {
                id,
                mode: Name::core("markdown-mode"),
            });
            evidence.observe(Record::Resource {
                id,
                role: ResourceRole::OwnerAtDispatch,
                original_len: 64,
                bytes: [b'a'; 64],
                truncated: false,
            });
        }
    });
    assert_eq!(allocations, 0);
    assert!(
        // Fixed trigger and owner snapshots preserve exact span context.
        // Slots remain preallocated and reused; no variable routing stack.
        // The UI phase spans add about 350 bytes per retained sample and
        // the UI thread usage about 50. Wait delivery and processing facts
        // add 200 bounded bytes; they survive raw trace eviction.
        std::mem::size_of::<EventContext>() <= 1792,
        "context stride: {}",
        std::mem::size_of::<EventContext>()
    );
    let mut records = VecDeque::new();
    evidence.append_records(id, &mut records);
    assert_eq!(records.len(), 3);
    assert!(
        records
            .iter()
            .all(|record| record_event_id(*record) == Some(id))
    );
}

#[test]
fn newest_command_is_atomic_and_replayed_map_resets_sequence() {
    let id = EventId(2);
    let mut evidence = EventContext::default();
    evidence.observe(Record::Command {
        context: Context::root(id),
        namespace: &["old"],
        mode: Some("old-mode"),
        name: "old",
    });
    evidence.observe(Record::Command {
        context: Context::root(id),
        namespace: &["new"],
        mode: None,
        name: "new",
    });
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    evidence.observe(Record::KeySequence {
        id,
        offset: 0,
        len: 1,
        total: 1,
        keys: [key; 4],
    });
    evidence.observe(Record::Keymap {
        id,
        kind: "global",
        mode: None,
        sequence_len: 1,
    });
    let mut records = VecDeque::new();
    evidence.append_records(id, &mut records);
    assert!(
        !records
            .iter()
            .any(|record| matches!(record, Record::KeySequence { .. }))
    );
    assert!(records.iter().any(|record| matches!(
        record,
        &Record::Command {
            namespace: &["new"],
            mode: None,
            name: "new",
            ..
        }
    )));
}
#[test]
fn index_removes_collisions_including_wrapped_clusters() {
    let mut index = FixedIndex::with_capacity(4);
    let home = index.slots.len() - 1;
    let ids: Vec<_> = (0..1000)
        .map(EventId)
        .filter(|id| index.home(*id) == home)
        .take(4)
        .collect();
    assert_eq!(ids.len(), 4);
    for (value, id) in ids.iter().enumerate() {
        assert_eq!(index.insert(*id, value as u64), None);
    }
    assert_eq!(index.insert(ids[2], 22), Some(2));
    assert_eq!(index.remove(ids[1]), Some(1));
    assert_eq!(index.remove(ids[1]), None);
    assert_eq!(index.get(ids[0]), Some(0));
    assert_eq!(index.get(ids[2]), Some(22));
    assert_eq!(index.get(ids[3]), Some(3));
    assert_eq!(index.remove(ids[0]), Some(0));
    assert_eq!(index.get(ids[2]), Some(22));
    assert_eq!(index.get(ids[3]), Some(3));
    assert_eq!(index.insert(ids[1], 11), None);
    assert_eq!(index.get(ids[1]), Some(11));
}

#[test]
fn index_sparse_id_churn_never_allocates_or_loses_survivors() {
    let mut index = FixedIndex::with_capacity(64);
    let bytes = index.allocated_bytes();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for cycle in 0..1000u64 {
            let base = cycle * 64;
            for offset in 0..64u64 {
                let id = EventId((base + offset).wrapping_mul(0x100000001));
                assert_eq!(index.insert(id, base + offset), None);
            }
            for offset in (0..64u64).step_by(2) {
                let id = EventId((base + offset).wrapping_mul(0x100000001));
                assert_eq!(index.remove(id), Some(base + offset));
            }
            for offset in (1..64u64).step_by(2) {
                let id = EventId((base + offset).wrapping_mul(0x100000001));
                assert_eq!(index.get(id), Some(base + offset));
                assert_eq!(index.remove(id), Some(base + offset));
            }
            assert_eq!(index.len, 0);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(index.allocated_bytes(), bytes);
}

#[test]
#[should_panic(expected = "event index owner exceeded its fixed capacity")]
fn index_rejects_owner_overflow() {
    let mut index = FixedIndex::with_capacity(1);
    index.insert(EventId(1), 1);
    index.insert(EventId(2), 2);
}
#[test]
fn pending_contexts_reuse_holes_and_evict_only_oldest_live() {
    let mut pending = PendingContexts::with_capacity(3);
    let record = |id| Record::OwnerMode {
        id: EventId(id),
        mode: Name::core("markdown-mode"),
    };
    for id in 1..=3 {
        pending.observe(EventId(id), record(id));
    }
    assert!(pending.take(EventId(1)).is_some());
    pending.observe(EventId(4), record(4));
    assert_eq!(pending.evictions(), 0);
    pending.observe(EventId(5), record(5));
    assert_eq!(pending.evictions(), 1);
    assert!(pending.take(EventId(2)).is_none());
    assert!(pending.take(EventId(3)).is_some());
    assert!(pending.take(EventId(4)).is_some());
    assert!(pending.take(EventId(5)).is_some());
}

#[test]
fn pending_context_churn_and_updates_allocate_nothing() {
    let mut pending = PendingContexts::with_capacity(8);
    let bytes = pending.allocated_bytes();
    let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for cycle in 0..1000u64 {
            let base = cycle * 16;
            for offset in 0..8 {
                let id = EventId(base + offset);
                pending.observe(id, Record::InputKey { id, key });
            }
            for offset in (0..8).step_by(2) {
                assert!(pending.take(EventId(base + offset)).is_some());
            }
            for offset in 8..12 {
                let id = EventId(base + offset);
                pending.observe(
                    id,
                    Record::OwnerMode {
                        id,
                        mode: Name::core("rust-mode"),
                    },
                );
                pending.observe(id, Record::InputKey { id, key });
            }
            // Evict two oldest live entries, then remove all survivors.
            for offset in 12..14 {
                let id = EventId(base + offset);
                pending.observe(id, Record::InputKey { id, key });
            }
            for offset in 0..14 {
                pending.take(EventId(base + offset));
            }
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(pending.allocated_bytes(), bytes);
    assert_eq!(pending.evictions(), 2000);
}
#[test]
fn pending_late_metadata_does_not_revive_an_old_fifo_position() {
    let mut pending = PendingContexts::with_capacity(2);
    let record = |id| Record::OwnerMode {
        id: EventId(id),
        mode: Name::core("markdown-mode"),
    };
    pending.observe(EventId(1), record(1));
    pending.observe(EventId(2), record(2));
    pending.take(EventId(1));
    pending.observe(EventId(1), record(1));
    pending.observe(EventId(3), record(3));
    assert!(pending.take(EventId(2)).is_none());
    assert!(pending.take(EventId(1)).is_some());
    assert!(pending.take(EventId(3)).is_some());
}
#[test]
fn context_roundtrip_keeps_partial_sequences_bounds_and_each_resource_role() {
    let id = EventId(7);
    let mut context = EventContext::default();
    let now = Instant::now();
    context.observe(Record::EventStarted {
        id,
        origin: Origin::Key,
        at: now,
    });
    context.observe(Record::EventStarted {
        id,
        origin: Origin::Key,
        at: now + std::time::Duration::from_millis(1),
    });
    context.observe(Record::EventEnded {
        id,
        class: EventClass::Interaction,
        origin: Origin::Key,
        outcome: Outcome::Presented,
        started: now,
        ended: now + std::time::Duration::from_millis(2),
        first_response: Some(now),
    });
    let key = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
    context.observe(Record::Keymap {
        id,
        kind: "global",
        mode: None,
        sequence_len: 8,
    });
    context.observe(Record::KeySequence {
        id,
        offset: 4,
        len: 4,
        total: 8,
        keys: [key; 4],
    });
    for role in [
        ResourceRole::OwnerAtDispatch,
        ResourceRole::RequestedDestination,
        ResourceRole::Destination,
        ResourceRole::PointerTarget,
    ] {
        context.observe(Record::Resource {
            id,
            role,
            original_len: 65,
            bytes: [b'x'; 64],
            truncated: true,
        });
    }
    let mut records = VecDeque::new();
    context.append_records(id, &mut records);
    assert!(matches!(records.front(), Some(Record::EventStarted { at, .. }) if *at == now));
    assert!(
        matches!(records.back(), Some(Record::EventEnded { ended, .. }) if *ended == now + std::time::Duration::from_millis(2))
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(record, Record::Resource { .. }))
            .count(),
        4
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(record, Record::KeySequence { .. }))
            .count(),
        1
    );
    assert!(records.iter().any(|record| matches!(
        record,
        Record::KeySequence {
            offset: 4,
            total: 8,
            ..
        }
    )));
}
