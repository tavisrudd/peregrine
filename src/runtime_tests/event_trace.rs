//! Event tracing of the document preparation stage.

use crate::event_trace::*;
use std::time::Instant;

#[cfg(target_os = "linux")]
#[test]
fn disabled_stages_allocate_nothing_and_make_no_syscalls() {
    const TEST: &str =
        "runtime_tests::event_trace::disabled_stages_allocate_nothing_and_make_no_syscalls";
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
    const TEST: &str = "runtime_tests::event_trace::document_startup_stage_keeps_the_identity_marker_in_its_parent";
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
