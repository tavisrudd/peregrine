use super::*;

#[test]
fn command_identity_is_event_local_nested_suppressed_and_zero_alloc() {
    let first = Context::root(new_event_id());
    let second = Context::root(new_event_id());
    let identity = CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "next-line",
    };
    let _context = context_guard(first);
    let _command = command_guard(Some(identity));
    assert_eq!(current_command(), Some(identity));
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        let _other = context_guard(second);
        assert_eq!(current_command(), None);
        {
            let _task = command_guard(Some(identity));
            assert_eq!(current_command(), Some(identity));
            let _suppressed = suppress();
            assert_eq!(current_command(), None);
        }
        assert_eq!(current_command(), None);
    });
    assert_eq!(allocations, 0);
    assert_eq!(current_command(), Some(identity));
    assert_eq!(RECORD_BYTES, 96);
}
#[test]
fn deferred_owner_restores_its_event_and_command_without_allocating() {
    let cause = Context::root(new_event_id());
    let unrelated = Context::root(new_event_id());
    let identity = CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "next-line",
    };
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        let owner = {
            let _context = context_guard(cause);
            let _command = command_guard(Some(identity));
            DeferredOwner::of(current())
        };
        assert_eq!(owner.context(), Some(cause));
        let _ambient = context_guard(unrelated);
        {
            let _owner = owner.enter();
            assert_eq!(current(), Some(cause));
            assert_eq!(current_command(), Some(identity));
        }
        assert_eq!(current(), Some(unrelated));
        assert_eq!(current_command(), None);
        {
            let _none = DeferredOwner::default().enter();
            assert_eq!(current(), None);
        }
        assert_eq!(owner.retarget(Some(cause)), owner);
        assert_eq!(owner.retarget(Some(unrelated)).context(), Some(unrelated));
        {
            // Another event's command is never adopted for `cause`.
            let _command = command_guard(Some(identity));
            let _owner = DeferredOwner::of(Some(cause)).enter();
            assert_eq!(current_command(), None);
        }
    });
    assert_eq!(allocations, 0);
}
fn record() -> Record {
    Record::EventStarted {
        id: EventId(1),
        origin: Origin::Key,
        at: Instant::now(),
    }
}
#[test]
fn an_empty_flush_sends_nothing_and_leaves_the_tls_array_in_place() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    emit_to(&recorder, record());
    flush_to(&recorder);
    drop(reader.try_recv().unwrap());
    let counters = reader.counter_handle();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            flush_to(&recorder);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(counters.published_count(), 1);
    assert_eq!(counters.dropped_count(), 0);
    assert!(matches!(reader.try_recv(), Err(TryRecvError::Empty)));
    // Neither nonempty publication nor empty flushing clears the array.
    BUFFER.with_borrow(|buffer| {
        assert_eq!(buffer.len, 0);
        assert!(matches!(
            buffer.records[0],
            Some(Record::EventStarted { .. })
        ));
    });
}

#[test]
fn many_live_prefix_publications_recycle_without_loss_or_allocation() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for id in 0..4096 {
            for offset in 0..3 {
                emit_to(
                    &recorder,
                    Record::EventStarted {
                        id: EventId(id * 3 + offset),
                        origin: Origin::Key,
                        at: Instant::now(),
                    },
                );
            }
            flush_to(&recorder);
            let batch = reader.try_recv().unwrap();
            assert_eq!(batch.len, 3);
            for (offset, record) in batch.records[..batch.len].iter().enumerate() {
                assert!(
                    matches!(record, Some(Record::EventStarted { id: observed, .. })
                    if observed.0 == id * 3 + offset as u64)
                );
            }
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(reader.counter_handle().published_count(), 4096);
    assert_eq!(reader.counter_handle().dropped_count(), 0);
    assert!(std::mem::size_of::<PublishedBatch>() <= 4 * std::mem::size_of::<usize>());
}

#[test]
fn rejected_publications_return_their_boxes_for_later_frames() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    emit_to(&recorder, record());
    flush_to(&recorder);
    for _ in 0..128 {
        emit_to(&recorder, record());
        flush_to(&recorder);
    }
    assert_eq!(reader.counter_handle().dropped_count(), 128);
    drop(reader.try_recv().unwrap());
    for _ in 0..128 {
        emit_to(&recorder, record());
        flush_to(&recorder);
        assert_eq!(reader.try_recv().unwrap().len, 1);
    }
    assert_eq!(reader.counter_handle().published_count(), 129);
}

#[test]
fn small_publications_wake_once_at_the_completed_frame_boundary() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 4);
    reader.set_current_thread_waker();
    BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for frame in 1..=1024 {
            emit_to(&recorder, record());
            publish_to(&recorder); // The top-of-loop boundary.
            flush_to(&recorder); // An empty worker/handling boundary.
            assert_eq!(
                recorder.shared.notifications.load(Ordering::Relaxed),
                frame - 1
            );
            emit_to(&recorder, record()); // The terminal write has completed.
            flush_after_frame_to(&recorder);
            assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), frame);
            assert_eq!(reader.try_recv().unwrap().len, 1);
            assert_eq!(reader.try_recv().unwrap().len, 1);
            flush_after_frame_to(&recorder);
            assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), frame);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(reader.counter_handle().dropped_count(), 0);
}

#[test]
fn an_empty_frame_boundary_wakes_previously_published_records() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
    reader.set_current_thread_waker();
    BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
    emit_to(&recorder, record());
    publish_to(&recorder);
    assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 0);
    flush_after_frame_to(&recorder);
    assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
    assert_eq!(reader.try_recv().unwrap().len, 1);
}

#[test]
fn half_full_handling_boundaries_wake_without_waiting_for_a_frame() {
    for capacity in [MIN_CAPTURE_CAPACITY, 97, DEFAULT_CAPTURE_CAPACITY] {
        let (recorder, mut reader) = transport(capacity, 2);
        reader.set_current_thread_waker();
        BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
        for _ in 0..capacity.div_ceil(2) - 1 {
            emit_to(&recorder, record());
        }
        post_event_to(&recorder);
        assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 0);
        emit_to(&recorder, record());
        post_event_to(&recorder);
        assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
        assert_eq!(reader.try_recv().unwrap().len, capacity.div_ceil(2));
        flush_after_frame_to(&recorder);
        assert_eq!(recorder.shared.notifications.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn small_publications_wake_a_drain_without_any_frame() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES);
    reader.set_current_thread_waker();
    BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
    let mut notifications = 0;
    let mut received = 0;
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..DEFAULT_QUEUED_BATCHES * 8 {
            emit_to(&recorder, record());
            publish_to(&recorder);
            let current = recorder.shared.notifications.load(Ordering::Relaxed);
            if current != notifications {
                // The parked collector drains only in response to a wake.
                while let Ok(batch) = reader.try_recv() {
                    received += batch.len;
                }
                notifications = current;
            }
        }
        recorder.shared.notify_pending();
        while let Ok(batch) = reader.try_recv() {
            received += batch.len;
        }
    });
    assert_eq!(allocations, 0);
    assert!(notifications > 0);
    assert_eq!(received, DEFAULT_QUEUED_BATCHES * 8);
    assert_eq!(reader.counter_handle().dropped_count(), 0);
    assert_eq!(
        recorder.shared.queued_publications.load(Ordering::Relaxed),
        0
    );
}

#[test]
fn concurrent_producers_recover_a_poisoned_free_pool_without_losing_batches() {
    use std::sync::Barrier;
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 2);
    std::thread::scope(|scope| {
        let recorder = &recorder;
        assert!(
            scope
                .spawn(move || {
                    let _guard = recorder.recycled.lock().unwrap();
                    panic!("test poison while the free channel is still valid");
                })
                .join()
                .is_err()
        );
    });
    let begin = Barrier::new(3);
    let finished = Barrier::new(3);
    let mut complete = true;
    std::thread::scope(|scope| {
        for producer in 0..2 {
            let (recorder, begin, finished) = (&recorder, &begin, &finished);
            scope.spawn(move || {
                for round in 0..1024 {
                    begin.wait();
                    emit_to(
                        recorder,
                        Record::EventStarted {
                            id: EventId(round * 2 + producer),
                            origin: Origin::Key,
                            at: Instant::now(),
                        },
                    );
                    publish_to(recorder);
                    finished.wait();
                }
            });
        }
        for round in 0..1024 {
            begin.wait();
            finished.wait();
            let mut seen = [false; 2];
            while let Ok(batch) = reader.try_recv() {
                complete &= batch.len == 1;
                let Some(Record::EventStarted { id, .. }) = batch.records[0] else {
                    complete = false;
                    continue;
                };
                if let Some(seen) =
                    id.0.checked_sub(round * 2)
                        .and_then(|producer| seen.get_mut(producer as usize))
                {
                    complete &= !*seen;
                    *seen = true;
                } else {
                    complete = false;
                }
            }
            complete &= seen == [true; 2];
        }
    });
    // Check after joining so even a failing transport cannot strand a
    // producer at the next barrier and turn an assertion into a hang.
    assert!(complete);
    assert_eq!(reader.counter_handle().dropped_count(), 0);
    assert_eq!(reader.counter_handle().published_count(), 2048);
}

#[test]
fn coalesced_event_boundaries_publish_before_capture_overflows_without_allocating() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..256 {
            for _ in 0..9 {
                emit_to(&recorder, record());
            }
            post_event_to(&recorder);
        }
        flush_to(&recorder);
    });
    assert_eq!(allocations, 0);
    assert_eq!(recorder.shared.dropped.load(Ordering::Relaxed), 0);
    let mut received = 0;
    while let Ok(batch) = reader.try_recv() {
        received += batch.len;
    }
    assert_eq!(received, 256 * 9);
}

#[test]
fn isolated_batches_count_overflow_and_accepted_batches() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    let counters = reader.counter_handle();
    for _ in 0..RECORDS_PER_BATCH + 2 {
        emit_to(&recorder, record());
    }
    flush_to(&recorder);
    assert_eq!(counters.published_count(), 1);
    assert_eq!(counters.dropped_count(), 2);
    emit_to(&recorder, record());
    flush_to(&recorder);
    assert_eq!(counters.published_count(), 1);
    assert_eq!(counters.dropped_count(), 3);
    let batch = reader.try_recv().unwrap();
    assert_eq!(batch.len, RECORDS_PER_BATCH);
    assert_eq!(reader.received_count(), counters.published_count());
    assert!(matches!(reader.try_recv(), Err(TryRecvError::Empty)));
}
#[test]
fn context_and_nested_spans_restore_the_calling_thread() {
    let previous = current();
    let parent = Context::root(new_event_id());
    let outer = context_guard(parent);
    assert_eq!(current(), Some(parent));
    let span = SpanGuard::begin(parent, Phase::Dispatch, true);
    let child = span.context();
    assert_eq!(current(), Some(child));
    assert!(span.span_id().is_some());
    let nested = SpanGuard::begin(child, Phase::Task, true);
    assert_eq!(current(), Some(nested.context()));
    drop(nested);
    assert_eq!(current(), Some(child));
    drop(span);
    assert_eq!(current(), Some(parent));
    {
        let _guard = suppress();
        assert_eq!(current(), None);
    }
    assert_eq!(current(), Some(parent));
    drop(outer);
    assert_eq!(current(), previous);
}
#[test]
fn wait_and_processing_evidence_capture_allocates_nothing() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    reader.set_current_thread_waker();
    BUFFER.with_borrow_mut(|buffer| buffer.len = 0);
    let id = EventId(95);
    let wait = InputWait {
        event: id.0,
        path: InputWaitPath::Monitored,
        ended: WaitEnd::Store,
        monitored: 1,
        store: 1,
        cpu: Some(3),
        placement: "unpinned",
        read_ns: Some(10),
        publish_ns: Some(20),
        wake_ns: Some(30),
        admission_ns: Some(40),
        ..Default::default()
    };
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..4 {
            for record in wait.records(id) {
                emit_to(&recorder, record);
            }
            record_work_for(id, WorkKind::Pending, crate::wake::MODE_RESULTS);
            record_work_for(id, WorkKind::Armed, 1);
            record_work_for(id, WorkKind::Collected, crate::wake::SOURCE_RESULTS);
        }
        flush_to(&recorder);
        assert!(reader.try_recv().is_ok());
        assert_eq!(
            work_bits(id).unwrap(),
            ProcessingBits {
                pending: crate::wake::MODE_RESULTS,
                armed: 1,
                collected: crate::wake::SOURCE_RESULTS,
            }
        );
    });
    assert_eq!(allocations, 0);
    assert_eq!(RECORD_BYTES, 96);
    record_work_for(EventId(id.0 + 128), WorkKind::Pending, 0);
    assert!(
        work_bits(id).is_none(),
        "evicted integer facts must be unknown"
    );
}

#[test]
fn collection_pass_keeps_actual_drains_without_an_ambient_event() {
    let _context = without_context();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        let pass = WorkPass::begin();
        record_work(WorkKind::Collected, crate::wake::MODE_RESULTS);
        record_work(WorkKind::Collected, crate::wake::SOURCE_RESULTS);
        record_work(WorkKind::Armed, 1);
        assert_eq!(
            pass.finish(),
            crate::wake::MODE_RESULTS | crate::wake::SOURCE_RESULTS
        );
        assert_eq!(WorkPass::begin().finish(), 0);
        {
            let _abandoned = WorkPass::begin();
            record_work(WorkKind::Collected, crate::wake::FILE_RESULTS);
        }
        assert_eq!(WorkPass::begin().finish(), 0);
    });
    assert_eq!(allocations, 0);
}

#[test]
fn first_and_warm_capture_and_flush_allocate_nothing() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    reader.set_current_thread_waker();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..4 {
            emit_to(&recorder, record());
            flush_to(&recorder);
            assert_eq!(reader.try_recv().unwrap().len, 1);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn a_late_collector_keeps_the_main_entry_epoch() {
    let main = Instant::now() - std::time::Duration::from_millis(50);
    let before_installation = SystemTime::now();
    let (_, reader) = transport_at(DEFAULT_CAPTURE_CAPACITY, 1, main);
    assert_eq!(reader.epoch(), main);
    assert!(reader.unix_epoch() < before_installation);
}

#[test]
fn atomic_command_identity_keeps_record_size_and_capture_allocation_free() {
    let (recorder, mut reader) = transport(DEFAULT_CAPTURE_CAPACITY, 1);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    let context = Context::root(new_event_id());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        emit_to(
            &recorder,
            Record::Command {
                context,
                namespace: &["extension", "nested"],
                mode: None,
                name: "move",
            },
        );
        flush_to(&recorder);
    });
    assert_eq!(allocations, 0);
    let batch = reader.try_recv().unwrap();
    assert_eq!(batch.len, 1);
    assert!(matches!(batch.records[0], Some(Record::Command {
        context: observed,
        namespace: &["extension", "nested"],
        mode: None,
        name: "move",
    }) if observed == context));
    assert_eq!(RECORD_BYTES, 96);
}

#[test]
fn capture_overflow_drops_a_whole_command_and_next_global_has_no_stale_mode() {
    let (recorder, mut reader) = transport(MIN_CAPTURE_CAPACITY, 1);
    BUFFER.with_borrow_mut(|buffer| buffer.batch = Batch::EMPTY);
    let context = Context::root(new_event_id());
    for _ in 0..MIN_CAPTURE_CAPACITY - 1 {
        emit_to(&recorder, record());
    }
    emit_to(
        &recorder,
        Record::Command {
            context,
            namespace: &["core"],
            mode: Some("directory-search"),
            name: "self-insert",
        },
    );
    let global = Record::Command {
        context,
        namespace: &["core"],
        mode: None,
        name: "forward-char",
    };
    emit_to(&recorder, global);
    flush_to(&recorder);
    assert_eq!(recorder.shared.dropped.load(Ordering::Relaxed), 1);
    let batch = reader.try_recv().unwrap();
    assert!(matches!(
        batch.records[MIN_CAPTURE_CAPACITY - 1],
        Some(Record::Command {
            mode: Some("directory-search"),
            name: "self-insert",
            ..
        })
    ));
    emit_to(&recorder, global);
    flush_to(&recorder);
    let next = reader.try_recv().unwrap();
    assert_eq!(next.len, 1);
    assert!(matches!(
        next.records[0],
        Some(Record::Command {
            mode: None,
            name: "forward-char",
            namespace: &["core"],
            ..
        })
    ));
}
#[test]
fn a_stage_is_a_named_child_span_of_the_current_work() {
    // No recorder is installed in unit tests, so nothing is current to trace.
    assert!(stage("idle").is_none());
    let root = Context::root(new_event_id());
    let _guard = context_guard(root);
    assert!(stage("tracing off").is_none());
    let span = stage_in(root, "source layout").unwrap();
    assert_eq!(current(), Some(span.context()));
    match span.completed_record(Instant::now()).unwrap() {
        Record::Span { phase, parent, .. } => {
            assert_eq!(phase, Phase::Stage);
            assert_eq!(parent, Some(root.span_id));
        }
        _ => panic!("completed span"),
    }
    drop(span);
    assert_eq!(current(), Some(root));
}

#[cfg(target_os = "linux")]
#[test]
fn disabled_stages_allocate_nothing_and_make_no_syscalls() {
    const TEST: &str = "event_trace::tests::disabled_stages_allocate_nothing_and_make_no_syscalls";
    if !crate::test_fixtures::run_isolated(TEST, |_| {}) {
        return;
    }
    let root = Context {
        event_id: EventId(1),
        trace_id: TraceId(1),
        span_id: SpanId(1),
    };
    let _context = context_guard(root);
    assert!(!enabled());
    assert!(stage("warm disabled stage").is_none());
    let _ = crate::alloc_count::count_allocations(|| ());

    fn probe(tracing_on: bool) {
        // The forked probe rejects every syscall except exit. It cannot alter the
        // test runner's filter, and its measured region uses only prewarmed TLS.
        // SAFETY: the child performs no allocation or lock-taking after fork;
        // setrlimit, prctl, waitpid and _exit use valid arguments.
        unsafe {
            let child = libc::fork();
            assert!(child >= 0, "fork failed");
            if child == 0 {
                let core_limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &core_limit) != 0 {
                    libc::_exit(2);
                }
                let mut filter = [
                    libc::sock_filter {
                        code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                        jt: 0,
                        jf: 0,
                        k: 0,
                    },
                    libc::sock_filter {
                        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                        jt: 0,
                        jf: 1,
                        k: libc::SYS_exit_group as u32,
                    },
                    libc::sock_filter {
                        code: (libc::BPF_RET | libc::BPF_K) as u16,
                        jt: 0,
                        jf: 0,
                        k: libc::SECCOMP_RET_ALLOW,
                    },
                    libc::sock_filter {
                        code: (libc::BPF_RET | libc::BPF_K) as u16,
                        jt: 0,
                        jf: 0,
                        k: libc::SECCOMP_RET_KILL_PROCESS,
                    },
                ];
                let program = libc::sock_fprog {
                    len: filter.len() as u16,
                    filter: filter.as_mut_ptr(),
                };
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::prctl(
                        libc::PR_SET_SECCOMP,
                        libc::SECCOMP_MODE_FILTER,
                        &program,
                        0,
                        0,
                    ) != 0
                {
                    libc::_exit(2);
                }
                let (inert, allocations) = crate::alloc_count::count_allocations(|| {
                    if tracing_on {
                        std::hint::black_box(crate::tui::document_preparation_stage(false))
                            .is_none()
                            && std::hint::black_box(stage("ordinary stage")).is_some()
                    } else {
                        let mut inert = true;
                        for _ in 0..1024 {
                            inert &= std::hint::black_box(stage("disabled stage")).is_none();
                            inert &=
                                std::hint::black_box(crate::tui::document_preparation_stage(true))
                                    .is_none();
                        }
                        inert
                    }
                });
                libc::_exit(i32::from(!inert || allocations != 0));
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            assert!(
                libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
                "disabled stage made a syscall or allocated (status {status})"
            );
        }
    }

    probe(false);
    let mut reader = start_session(DEFAULT_CAPTURE_CAPACITY, 1, Instant::now()).unwrap();
    drop(stage("warm ordinary stage"));
    flush();
    let _ = reader.try_recv().unwrap();
    probe(true);
}

#[cfg(target_os = "linux")]
#[test]
fn document_startup_stage_keeps_the_identity_marker_in_its_parent() {
    const TEST: &str =
        "event_trace::tests::document_startup_stage_keeps_the_identity_marker_in_its_parent";
    if !crate::test_fixtures::run_isolated(TEST, |_| {}) {
        return;
    }
    let mut reader = start_session(DEFAULT_CAPTURE_CAPACITY, 1, Instant::now()).unwrap();
    let root = Context::root(new_event_id());
    let _context = context_guard(root);
    assert!(crate::tui::document_preparation_stage(true).is_none());
    flush();
    assert!(reader.try_recv().is_err());
    reader.enable_startup_diagnostics();
    drop(crate::tui::document_preparation_stage(false).unwrap());
    flush();
    let default = reader.try_recv().unwrap();
    assert!(
        !default.records[..default.len].iter().any(|record| matches!(
            record,
            Some(Record::Attribute {
                key: "pere.startup.os_tid",
                ..
            })
        ))
    );
    let stage = crate::tui::document_preparation_stage(true).unwrap();
    let parent = stage.context().span_id;
    drop(stage);
    flush();
    let batch = reader.try_recv().unwrap();
    let records = &batch.records[..batch.len];
    let tid = rustix::thread::gettid().as_raw_nonzero().get() as u64;
    assert!(records.iter().any(|record| matches!(record,
        Some(Record::Attribute { context, key: "pere.startup.os_tid", value: AttributeValue::U64(value) })
        if context.span_id == parent && *value == tid)));
    let marker = records
        .iter()
        .find_map(|record| match record {
            Some(Record::Attribute {
                context,
                key: "pere.stage.name",
                value: AttributeValue::Text("startup worker thread identity"),
            }) => Some(context.span_id),
            _ => None,
        })
        .expect("identity stage name");
    assert!(records.iter().any(|record| matches!(record,
        Some(Record::Span { span, parent: Some(owner), phase: Phase::Stage, .. })
        if *span == marker && *owner == parent)));
}
#[test]
fn a_transferred_context_preserves_trace_and_parent_without_ending_it() {
    let root = Context::root(new_event_id());
    let guard = context_guard(root);
    let task = SpanGuard::begin(root, Phase::Task, true);
    let parent = task.context();
    let child = std::thread::spawn(move || {
        assert_eq!(current(), None);
        let mut span = SpanGuard::begin(parent, Phase::WorkerTask, true);
        span.set_status(Status::Error);
        let context = span.context();
        match span.completed_record(Instant::now()).unwrap() {
            Record::Span {
                trace_id,
                parent: span_parent,
                status,
                thread,
                ..
            } => {
                assert_eq!(trace_id, parent.trace_id);
                assert_eq!(span_parent, Some(parent.span_id));
                assert_eq!(status, Status::Error);
                assert_ne!(thread, 0);
            }
            _ => panic!("completed span"),
        }
        drop(span);
        assert_eq!(current(), None);
        context
    })
    .join()
    .unwrap();
    assert_eq!(child.trace_id, parent.trace_id);
    assert_ne!(child.span_id, parent.span_id);
    assert_eq!(current(), Some(parent));
    drop(task);
    assert_eq!(current(), Some(root));
    drop(guard);
}

#[test]
fn configured_capture_limits_remain_bounded_and_allocation_free() {
    for capacity in [MIN_CAPTURE_CAPACITY, 97, DEFAULT_CAPTURE_CAPACITY] {
        let (recorder, mut reader) = transport(capacity, 1);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..capacity + 3 {
                emit_to(&recorder, record());
            }
            flush_to(&recorder);
            assert_eq!(reader.try_recv().unwrap().len, capacity);
        });
        assert_eq!(allocations, 0);
        assert_eq!(reader.counter_handle().dropped_count(), 3);
    }
    for (capture, batches) in [(0, 64), (31, 64), (257, 64), (256, 0), (256, 1025)] {
        assert!(validate_capacities(capture, batches).is_err());
    }
    assert!(validate_capacities(DEFAULT_CAPTURE_CAPACITY, DEFAULT_QUEUED_BATCHES).is_ok());
    assert!(validate_capacities(RECORDS_PER_BATCH, MAX_QUEUED_BATCHES).is_ok());
    assert_eq!(RECORD_BYTES, std::mem::size_of::<Record>());
    assert_eq!(BATCH_BYTES, std::mem::size_of::<Batch>());
}

#[test]
fn trace_roots_and_child_spans_have_distinct_typed_identity() {
    let first = Context::root(new_event_id());
    let second = Context::root(new_event_id());
    assert_ne!(first.trace_id, second.trace_id);
    assert_eq!(first.span_id.0, first.event_id.0);
    let mut span = SpanGuard::begin(first, Phase::Task, true);
    assert_eq!(span.context().trace_id, first.trace_id);
    assert_ne!(span.context().span_id, first.span_id);
    assert_ne!(span.context().span_id, second.span_id);
    span.set_status(Status::Ok);
}
