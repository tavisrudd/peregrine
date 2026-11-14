use super::*;

#[test]
fn result_progress_handles_early_receipt_empty_probes_and_wrap() {
    let progress = ResultProgress::new();
    let mut consumed = 0;
    assert!(!progress.ready_after(consumed));
    // Receiver already removed envelope 1, before its delayed commit.
    consumed = 1;
    assert!(!progress.ready_after(consumed));
    progress.commit(1);
    assert!(!progress.ready_after(consumed));
    progress.commit(2);
    // Probing cannot acknowledge envelope 2; only its removal can.
    for _ in 0..32 {
        assert!(progress.ready_after(consumed));
    }
    consumed = 2;
    assert!(!progress.ready_after(consumed));
    progress.commit(u64::MAX);
    assert!(progress.ready_after(u64::MAX - 1));
    progress.commit(0);
    assert!(progress.ready_after(u64::MAX));
    assert!(!progress.ready_after(0));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!progress.ready_after(0));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn job_readiness_is_nonconsuming_and_deadlines_are_authoritative() {
    let (release, receive) = mpsc::channel();
    let job = WorkerJob::spawn("One-shot readiness", move |_| {
        receive.recv().unwrap();
        Ok(42)
    });
    assert!(!job.result_ready());
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !job.result_ready() {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(job.result_ready());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(job.poll().unwrap().unwrap(), 42);
    let (expired, _sender) = WorkerJob::<()>::expired_for_test();
    assert!(expired.result_ready());
}

#[test]
fn successful_detached_launcher_preserves_its_background_child() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    let pid_file = fixture.path().join("detached-pids");
    let child_file = pid_file.clone();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"sleep 30 & printf '%s %s' "$$" "$!" >"$1" || exit 7; exit 0"#,
        "sh",
    ]);
    command.arg(child_file);
    assert_eq!(crate::tui::detached_opener_fixture(command), Ok(()));
    let pids = std::fs::read_to_string(pid_file).unwrap();
    let mut pids = pids
        .split_whitespace()
        .map(|pid| pid.parse::<i32>().unwrap());
    let group = pids.next().unwrap();
    let child = pids.next().unwrap();
    // SAFETY: the fixture wrote these identifiers before its leader exited.
    // The still-live descendant reserves the group until the explicit kill.
    struct Cleanup(i32, i32);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let child = rustix::process::Pid::from_raw(self.1).unwrap();
            let group = rustix::process::Pid::from_raw(self.0).unwrap();
            if rustix::process::getpgid(Some(child)) == Ok(group) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
        }
    }
    let cleanup = Cleanup(group, child);
    let live_group = rustix::process::getpgid(rustix::process::Pid::from_raw(child)).unwrap();
    assert_eq!(
        live_group.as_raw_pid(),
        group,
        "successful detached child must survive"
    );
    assert!(!live_groups().contains(&group));
    drop(cleanup);
}

#[test]
fn exited_leader_remains_owned_until_group_cleanup() {
    let mut command = Command::new("sh");
    command.args(["-c", "exit 7"]).process_group(0);
    let mut child = OwnedChild::new(command.spawn().unwrap());
    let pid = child.0.as_ref().unwrap().id() as i32;
    let until = Instant::now() + Duration::from_secs(5);
    while !child.leader_exited() {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert!(!child.leader_succeeded());
    assert!(live_groups().contains(&pid));
    assert_eq!(child.finish().unwrap().code(), Some(7));
    assert!(!live_groups().contains(&pid));
}

#[cfg(target_os = "linux")]
#[test]
fn exited_leader_between_exit_and_stop_probes_returns_status() {
    let mut command = Command::new("sh");
    command.args(["-c", "exit 7"]).process_group(0);
    let mut child = OwnedChild::new(command.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(5);
    while !child.leader_exited() {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    // The exit remains waitable while the stop probe sees ECHILD on Linux.
    assert!(child.continue_if_stopped().unwrap());
    assert_eq!(child.finish().unwrap().code(), Some(7));
}

#[test]
fn missing_child_error_from_stop_probe_is_not_suppressed() {
    let mut command = Command::new("sh");
    command.args(["-c", "exit 0"]).process_group(0);
    let mut child = OwnedChild::new(command.spawn().unwrap());
    let pid = child.0.as_ref().unwrap().id() as i32;
    child.0.as_mut().unwrap().wait().unwrap();
    live_groups().retain(|group| *group != pid);
    let result = child.continue_if_stopped();
    child.0.take();
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ECHILD));
}

#[test]
fn stopped_child_resumes_and_exits() {
    let mut command = Command::new("sh");
    command
        .args(["-c", "kill -STOP $$; exit 0"])
        .process_group(0);
    let mut child = OwnedChild::new(command.spawn().unwrap());
    let result = wait_owned_child(
        &mut child,
        Some(Instant::now() + Duration::from_secs(5)),
        &AtomicBool::new(false),
        ExitCleanup::KillGroup,
        true,
    )
    .unwrap();
    assert!(matches!(result, Ended::Exited(status) if status.success()));
}

#[test]
fn stopped_child_resumes_before_cleanup() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    let resumed = fixture.path().join("resumed");
    let mut command = Command::new("sh");
    command
        .args(["-c", "kill -STOP $$; : > \"$1\"; exec sleep 30", "sh"])
        .arg(&resumed)
        .process_group(0);
    let mut child = OwnedChild::new(command.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(5);
    while !resumed.exists() {
        child.continue_if_stopped().unwrap();
        assert!(Instant::now() < until, "stopped child did not resume");
        thread::yield_now();
    }
    assert!(!child.finish().unwrap().success());
}

#[test]
fn service_awaiting_has_no_fixed_deadline_and_remains_cancellable() {
    let (ready, started) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let job = WorkerJob::spawn_service("Await without editing timeout", move |permit| {
        assert!(permit.deadline().is_none());
        ready.send(()).unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let result = permit
            .run_awaiting(&mut command, 64, 64)
            .map_err(|error| error.to_string());
        done.send(result.map(|output| output.ended)).unwrap();
        Ok(())
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(job);
    assert_eq!(
        completed
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap(),
        Ended::Cancelled
    );
}

#[test]
fn worker_capability_cannot_cross_threads_or_be_a_spawnable_job_result() {
    // There is exactly one inferred implementation when the forbidden
    // bound is absent. Implementing that bound makes this expression
    // ambiguous and fails compilation, rather than failing at runtime.
    macro_rules! assert_not_impl {
        ($value:ty: $bound:path) => {{
            trait Ambiguous<Marker> {
                fn check() {}
            }
            impl<T: ?Sized> Ambiguous<()> for T {}
            impl<T: ?Sized + $bound> Ambiguous<u8> for T {}
            let _ = <$value as Ambiguous<_>>::check;
        }};
    }
    assert_not_impl!(WorkerPermit: Send);
    assert_not_impl!(WorkerPermit: Sync);
    assert_not_impl!(&'static WorkerPermit: Send);
    assert_not_impl!(WorkerJob<WorkerPermit>: Send);
    // WorkerJob's constructors require a Send result, so a permit cannot
    // escape to its UI owner through the result channel. Only the shared
    // cancellation/deadline control is transferable to a new worker.
    fn transferable<T: Send + Sync>() {}
    transferable::<Arc<JobControl>>();
}
fn expired_control() -> Arc<JobControl> {
    Arc::new(JobControl {
        cancelled: AtomicBool::new(false),
        result_ready: AtomicBool::new(false),
        producer_ended: AtomicBool::new(false),
        generation: 0,
        deadline: Some(Instant::now() - DEADLINE_GRACE),
        initiating_context: None,
    })
}

#[test]
fn worker_context_propagates_and_parent_context_is_restored() {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let guard = crate::event_trace::context_guard(context);
    let job = WorkerJob::spawn("Trace parent", |_| Ok(crate::event_trace::current()));
    let child = wait_for(&job).unwrap().unwrap();
    assert_eq!(child.event_id, context.event_id);
    assert_eq!(child.trace_id, context.trace_id);
    assert_eq!(crate::event_trace::current(), Some(context));
    drop(guard);
    assert_eq!(crate::event_trace::current(), None);
}

#[test]
fn worker_suppression_is_propagated_without_suppressing_its_parent_afterward() {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let _context = crate::event_trace::context_guard(context);
    let suppressed = crate::event_trace::suppress();
    let job = WorkerJob::spawn("Trace suppressed", |_| {
        Ok((
            crate::event_trace::is_suppressed(),
            crate::event_trace::current(),
        ))
    });
    drop(suppressed);
    assert_eq!(wait_for(&job).unwrap(), (true, None));
    assert!(!crate::event_trace::is_suppressed());
    assert_eq!(crate::event_trace::current(), Some(context));
}

#[test]
fn causal_handoff_and_restore_allocate_nothing() {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let _context = crate::event_trace::context_guard(context);
    let command = crate::event_trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "next-line",
    };
    let _command = crate::event_trace::command_guard(Some(command));
    let _warm = TraceCapture::capture();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let capture = TraceCapture::capture();
            let scope = capture.install(false, "Trace handoff");
            assert_eq!(crate::event_trace::current(), Some(context));
            assert_eq!(crate::event_trace::current_command(), Some(command));
            let nested = TraceCapture::capture();
            let nested_scope = nested.install(false, "Nested handoff");
            assert_eq!(crate::event_trace::current_command(), Some(command));
            drop(nested_scope);
            drop(scope);
            assert_eq!(crate::event_trace::current_command(), Some(command));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn named_worker_subtasks_restore_context_on_success_and_error() {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let _context = crate::event_trace::context_guard(context);
    let permit = WorkerPermit::for_test();
    let result = permit.trace_task("Trace child", || {
        let child = crate::event_trace::current().unwrap();
        assert_eq!(child.event_id, context.event_id);
        assert_eq!(child.trace_id, context.trace_id);
        let nested: Result<(), String> =
            permit.trace_task("Trace nested", || Err("expected failure".to_owned()));
        assert_eq!(nested.unwrap_err(), "expected failure");
        assert_eq!(crate::event_trace::current(), Some(child));
        Ok(42)
    });
    assert_eq!(result.unwrap(), 42);
    assert_eq!(crate::event_trace::current(), Some(context));
    permit.control.cancel();
    let cancelled = permit.trace_task("Trace cancelled", || -> Result<(), String> {
        panic!("cancelled subtasks never execute")
    });
    assert_eq!(cancelled.unwrap_err(), "cancelled");
    assert_eq!(crate::event_trace::current(), Some(context));
}

#[test]
fn warm_named_worker_subtasks_allocate_nothing() {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let _context = crate::event_trace::context_guard(context);
    let permit = WorkerPermit::for_test();
    let extension = ExtensionTask {
        namespace: "demo",
        call: "outline",
    };
    permit.trace_task("Trace phase", || Ok(())).unwrap();
    permit
        .trace_extension_task("Trace guest", extension, || Ok(()))
        .unwrap();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            permit.trace_task("Trace phase", || Ok(())).unwrap();
            permit
                .trace_extension_task("Trace guest", extension, || Ok(()))
                .unwrap();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn extension_tasks_carry_their_extension_and_call() {
    use crate::event_trace::{self as trace, AttributeValue, Context, Record};
    if !crate::test_fixtures::run_isolated(
        "worker::tests::extension_tasks_carry_their_extension_and_call",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let context = Context::root(trace::new_event_id());
    let _context = trace::context_guard(context);
    let permit = WorkerPermit::for_test();
    let extension = ExtensionTask {
        namespace: "demo",
        call: "outline",
    };
    let guest = permit
        .trace_extension_task(
            "Extension call",
            extension,
            || Ok(trace::current().unwrap()),
        )
        .unwrap();
    let plain = permit
        .trace_task("Plain task", || Ok(trace::current().unwrap()))
        .unwrap();
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    let attributes = |span: Context| -> Vec<(&'static str, &'static str)> {
        records
            .iter()
            .filter_map(|record| match *record {
                Record::Attribute {
                    context,
                    key,
                    value: AttributeValue::Text(value),
                } if context.span_id == span.span_id => Some((key, value)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        attributes(guest),
        [
            ("pere.task.name", "Extension call"),
            (TASK_NAMESPACE, "demo"),
            (TASK_CALL, "outline"),
        ]
    );
    assert_eq!(attributes(plain), [("pere.task.name", "Plain task")]);
}

#[test]
fn persistent_worker_installs_each_request_context_independently() {
    let mut worker = LatestWorker::spawn("Trace requests", |_, ()| {
        Ok((
            crate::event_trace::current(),
            crate::event_trace::current_command(),
        ))
    });
    for name in ["next-line", "previous-line"] {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let guard = crate::event_trace::context_guard(context);
        let command = crate::event_trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name,
        };
        let command_guard = crate::event_trace::command_guard(Some(command));
        worker.request(());
        drop(command_guard);
        drop(guard);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(Latest::Current(result)) = worker.poll() {
                let (child, child_command) = result.unwrap();
                let child = child.unwrap();
                assert_eq!(child.event_id, context.event_id);
                assert_eq!(child.trace_id, context.trace_id);
                assert_eq!(child_command, Some(command));
                break;
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        }
    }
    worker.request(());
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(Latest::Current(result)) = worker.poll() {
            assert_eq!(result.unwrap(), (None, None));
            break;
        }
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert_eq!(crate::event_trace::current(), None);
}

#[test]
fn persistent_service_has_owner_cancellation_without_a_job_deadline() {
    let (ready, started) = mpsc::channel();
    let (continue_work, continued) = mpsc::channel();
    let (done, stopped) = mpsc::channel();
    let service = WorkerJob::spawn_service("Fixture service", move |permit| {
        assert_eq!(permit.deadline(), None);
        assert!(permit.check().is_ok());
        ready.send(()).unwrap();
        continued.recv().unwrap();
        assert_eq!(permit.check().unwrap_err(), "cancelled");
        done.send(()).unwrap();
        Ok(())
    });
    started.recv().unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1000 {
            assert!(service.poll().is_none());
        }
    });
    assert_eq!(allocations, 0);
    drop(service);
    continue_work.send(()).unwrap();
    stopped.recv().unwrap();
}

#[test]
fn stuck_open_has_a_ui_visible_deadline() {
    let (_send, result) = ui_channel(crate::wake::WORKER_RESULTS);
    let job: WorkerJob<()> = WorkerJob {
        result,
        control: expired_control(),
        label: "Source preview",
    };
    assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
    assert!(job.control.cancelled.load(Ordering::Relaxed));
}

fn wait_for<T>(job: &WorkerJob<T>) -> Result<T, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll() {
            return result;
        }
        assert!(Instant::now() < deadline, "worker did not finish");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn worker_threads_are_named() {
    let first = WorkerJob::spawn("File preview", |_| Ok(current_thread_name()));
    let second = WorkerJob::spawn("Project scan", |_| Ok(current_thread_name()));
    assert_eq!(
        wait_for(&first).unwrap().as_deref(),
        Some("pere-file-preview")
    );
    assert_eq!(
        wait_for(&second).unwrap().as_deref(),
        Some("pere-project-scan")
    );
    assert_eq!(thread_name("Source open (x)"), "pere-source-open-x-");
    // Detached work runs on a pool thread that carries its name.
    let (send, receive) = mpsc::channel();
    spawn_named("pere-named-test", move || {
        let comm = std::fs::read_to_string("/proc/thread-self/comm").unwrap_or_default();
        let _ = send.send((
            current_thread_name(),
            thread::current().name() == Some("pere-pool"),
            comm,
        ));
    });
    let (name, pooled, comm) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(name.as_deref(), Some("pere-named-test"));
    assert!(pooled, "detached work did not run on a pool thread");
    if cfg!(target_os = "linux") {
        assert_eq!(comm.trim_end(), "pere-named-test");
    }
}

fn process_exists(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn dropping_a_job_kills_and_reaps_its_child() {
    let (pid_send, pid_receive) = mpsc::channel();
    let job = WorkerJob::spawn("Child test", move |permit| {
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$; exec sleep 30"]);
        let output = permit
            .run_streaming(&mut command, Duration::from_secs(30), |chunk| {
                let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                true
            })
            .map_err(|error| error.to_string())?;
        Ok(output.ended)
    });
    let pid: u32 = pid_receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .parse()
        .unwrap();
    assert!(process_exists(pid));
    drop(job);
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "child {pid} outlived its job");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn deadlines_are_enforced_in_process_and_keep_partial_output() {
    let started = Instant::now();
    let mut command = Command::new("sh");
    command.args(["-c", "echo partial; exec sleep 30"]);
    let output = run_command(
        &mut command,
        None,
        Instant::now() + Duration::from_millis(200),
        None,
        crate::worker::CapturePolicy::stdout(1024 * 1024),
        |_| true,
    )
    .unwrap();
    assert_eq!(output.ended, Ended::TimedOut);
    assert_eq!(output.stdout, b"partial\n");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn stopping_a_stream_kills_the_child_and_input_is_fed_concurrently() {
    let input = Arc::new(b"line\n".repeat(100_000));
    let mut command = Command::new("cat");
    let output = run_command(
        &mut command,
        Some(Arc::clone(&input)),
        Instant::now() + Duration::from_secs(10),
        None,
        crate::worker::CapturePolicy::stdout(1024 * 1024),
        |_| true,
    )
    .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout.len(), input.len());
    let mut command = Command::new("yes");
    let output = run_command(
        &mut command,
        None,
        Instant::now() + Duration::from_secs(10),
        None,
        crate::worker::CapturePolicy::stdout(1024 * 1024),
        |_| false,
    )
    .unwrap();
    assert_eq!(output.ended, Ended::Stopped);
}

#[test]
fn a_missing_program_is_a_spawn_error() {
    let error = run_command(
        &mut Command::new("/nonexistent/pere-tool"),
        None,
        Instant::now() + Duration::from_secs(1),
        None,
        crate::worker::CapturePolicy::stdout(1024 * 1024),
        |_| true,
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn bounded_process_output_accepts_exact_caps_and_empty_pipes() {
    let permit = WorkerPermit::for_test();
    let mut command = Command::new("sh");
    command.args(["-c", "printf abc; printf xy >&2"]);
    let output = permit
        .run_bounded(&mut command, Duration::from_secs(2), 3, 2)
        .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout, b"abc");
    assert_eq!(output.stderr, b"xy");
    let output = permit
        .run_bounded(&mut Command::new("true"), Duration::from_secs(2), 0, 0)
        .unwrap();
    assert!(output.success());
}

#[test]
fn rapid_exit_cannot_hide_stdout_overflow() {
    let permit = WorkerPermit::for_test();
    for script in ["printf abcd", "printf abcd; printf abcd >&2"] {
        for _ in 0..12 {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let error = permit
                .run_bounded(&mut command, Duration::from_secs(2), 3, 3)
                .err()
                .expect("overflow must fail even after rapid exit");
            assert_eq!(
                error.to_string(),
                "stdout exceeded capture limit of 3 bytes"
            );
        }
    }
}

#[test]
fn overflow_published_during_exit_drain_overrides_success() {
    struct Gated {
        release: Receiver<()>,
        bytes: std::io::Cursor<Vec<u8>>,
    }
    impl Read for Gated {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.release.recv().unwrap();
            self.bytes.read(buffer)
        }
    }
    let state = Arc::new(PipeState::default());
    let (release, gate) = mpsc::sync_channel(1);
    let receive = spawn_pipe_reader(
        "pere-pipe-stdout",
        Gated {
            release: gate,
            bytes: std::io::Cursor::new(b"abcd".to_vec()),
        },
        Some(3),
        Arc::clone(&state),
        false,
    )
    .unwrap();
    use std::os::unix::process::ExitStatusExt;
    let ended = Ended::Exited(ExitStatus::from_raw(0));
    // The leader's zero exit is already known; the reader has not yet
    // touched its last bytes. Only the exit drain can discover overflow.
    check_stdout_capture(&state, Some(3), true, ended).unwrap();
    release.send(()).unwrap();
    let mut bytes = Vec::new();
    assert!(drain_pipe(
        &receive,
        &mut bytes,
        Instant::now() + Duration::from_secs(5),
        Some(3)
    ));
    assert_eq!(bytes, b"abc");
    let error = check_stdout_capture(&state, Some(3), true, ended).unwrap_err();
    assert_eq!(
        error.to_string(),
        "stdout exceeded capture limit of 3 bytes"
    );
}

#[test]
fn optional_process_results_keep_capture_failures() {
    for (script, expected) in [("printf abc", true), ("printf abc; exit 7", false)] {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let output = ProcessOutput::optional(WorkerPermit::for_test().run_bounded(
            &mut command,
            Duration::from_secs(2),
            3,
            0,
        ))
        .unwrap();
        assert_eq!(output.is_some(), expected);
    }
    assert!(
        ProcessOutput::optional(Err(io::Error::from(io::ErrorKind::NotFound)))
            .unwrap()
            .is_none()
    );
    let mut command = Command::new("sh");
    command.args(["-c", "printf abcd"]);
    let error = ProcessOutput::optional(WorkerPermit::for_test().run_bounded(
        &mut command,
        Duration::from_secs(2),
        3,
        0,
    ))
    .err()
    .expect("optional output must not swallow overflow");
    assert_eq!(
        error.to_string(),
        "stdout exceeded capture limit of 3 bytes"
    );
    assert!(error.get_ref().unwrap().is::<CaptureError>());
    let error = ProcessOutput::optional(Err(io::Error::other(CaptureError::IncompleteStdout)))
        .err()
        .expect("incomplete capture is not optional absence");
    assert_eq!(
        error.to_string(),
        "stdout capture incomplete after child exit"
    );
}

#[test]
fn stderr_excerpt_preserves_exit_status_and_marks_only_excess() {
    for (bytes, status) in [(3, 0), (4, 0), (400_000, 0), (400_000, 7)] {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("head -c {bytes} /dev/zero >&2; printf ok; exit {status}"),
        ]);
        let output = WorkerPermit::for_test()
            .run_bounded(&mut command, Duration::from_secs(2), 2, 3)
            .unwrap();
        assert_eq!(output.code(), Some(status));
        assert_eq!(output.stdout, b"ok");
        assert_eq!(&output.stderr[..3], &[0; 3]);
        if bytes == 3 {
            assert_eq!(output.stderr.len(), 3);
        } else {
            assert_eq!(&output.stderr[3..], b"\n[stderr truncated after 3 bytes]");
        }
    }
}

/// A pipe reader is a named pool job that ends at end of file.
#[test]
fn pipe_readers_run_as_named_pool_jobs() {
    struct Probe(Option<mpsc::Sender<(Option<String>, bool)>>);
    impl Read for Probe {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some(send) = self.0.take() else {
                return Ok(0);
            };
            let pooled = thread::current().name() == Some("pere-pool");
            let _ = send.send((current_thread_name(), pooled));
            buffer[..2].copy_from_slice(b"ok");
            Ok(2)
        }
    }
    let (send, receive) = mpsc::channel();
    let chunks = spawn_pipe_reader(
        "pere-pipe-stdout",
        Probe(Some(send)),
        None,
        Arc::new(PipeState::default()),
        false,
    )
    .unwrap();
    let (name, pooled) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(name.as_deref(), Some("pere-pipe-stdout"));
    assert!(pooled, "the pipe reader did not run on a pool thread");
    assert_eq!(chunks.recv_timeout(Duration::from_secs(5)).unwrap(), b"ok");
    // End of file ends the job and closes its channel.
    assert_eq!(
        chunks.recv_timeout(Duration::from_secs(5)),
        Err(RecvTimeoutError::Disconnected)
    );
}

#[test]
fn stdout_and_combined_floods_fail_without_deadlock() {
    for script in ["exec yes", "yes >&2 & exec yes"] {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let error = WorkerPermit::for_test()
            .run_bounded(&mut command, Duration::from_secs(2), 70_000, 70_000)
            .err()
            .expect("stdout flood must fail");
        assert_eq!(
            error.to_string(),
            "stdout exceeded capture limit of 70000 bytes"
        );
    }
}

#[test]
fn callback_only_stdout_is_complete_without_retained_copy() {
    let mut command = Command::new("sh");
    command.args(["-c", "head -c 2000000 /dev/zero; printf problem >&2"]);
    let mut delivered = 0;
    let output = WorkerPermit::for_test()
        .run_streaming(&mut command, Duration::from_secs(5), |chunk| {
            delivered += chunk.len();
            assert!(chunk.len() <= 64 * 1024);
            assert!(chunk.iter().all(|byte| *byte == 0));
            true
        })
        .unwrap();
    assert!(output.success());
    assert_eq!(delivered, 2_000_000);
    assert!(output.stdout.is_empty());
    assert_eq!(output.stdout.capacity(), 0);
    assert_eq!(output.stderr, b"problem");
}

#[test]
fn dropping_full_pipe_queue_releases_reader() {
    struct Producer {
        reads: usize,
        blocked: mpsc::SyncSender<()>,
        dropped: mpsc::SyncSender<()>,
    }
    impl Read for Producer {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            // Four queued chunks fill the channel. The fifth read can
            // finish, but its send cannot until receive or disconnect.
            if self.reads == 5 {
                self.blocked.send(()).unwrap();
            }
            buffer.fill(0);
            Ok(buffer.len())
        }
    }
    impl Drop for Producer {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }
    let (blocked, blocked_receive) = mpsc::sync_channel(1);
    let (dropped, dropped_receive) = mpsc::sync_channel(1);
    let receive = spawn_pipe_reader(
        "pere-pipe-stdout",
        Producer {
            reads: 0,
            blocked,
            dropped,
        },
        None,
        Arc::new(PipeState::default()),
        false,
    )
    .unwrap();
    blocked_receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    drop(receive);
    dropped_receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
}

#[test]
fn callback_stop_and_cancellation_release_flooding_children() {
    for stop in [true, false] {
        let (entered, receive) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        let job = WorkerJob::spawn("Capture cancellation fixture", move |permit| {
            let mut first = true;
            let mut calls = 0;
            let mut command = Command::new("sh");
            command.args(["-c", "yes >&2 & exec yes"]);
            permit
                .run_streaming(&mut command, Duration::from_secs(10), |_| {
                    calls += 1;
                    if first {
                        first = false;
                        entered.send(()).unwrap();
                        resumed.recv().unwrap();
                    }
                    !stop
                })
                .map(|output| (output.ended, calls))
                .map_err(|error| error.to_string())
        });
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
        if !stop {
            job.control.cancel();
        }
        resume.send(()).unwrap();
        assert_eq!(
            wait_for(&job).unwrap(),
            (
                if stop {
                    Ended::Stopped
                } else {
                    Ended::Cancelled
                },
                1
            )
        );
    }
}

#[test]
fn bounded_stderr_beyond_queue_capacity_is_collected_while_child_runs() {
    let permit = WorkerPermit::for_test();
    let mut command = Command::new("sh");
    command.args(["-c", "head -c 400000 /dev/zero >&2; printf end"]);
    let output = permit
        .run_bounded(&mut command, Duration::from_secs(2), 3, 400_000)
        .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout, b"end");
    assert_eq!(output.stderr.len(), 400_000);
    assert!(output.stdout.capacity() <= 3);
    assert!(output.stderr.capacity() <= 400_000);
}

#[test]
fn bounded_process_preserves_deadline_and_cancellation() {
    let permit = WorkerPermit::for_test();
    let mut command = Command::new("sh");
    command.args(["-c", "printf abc; exec sleep 30"]);
    let output = permit
        .run_bounded(&mut command, Duration::from_secs(1), 3, 0)
        .unwrap();
    assert_eq!(output.ended, Ended::TimedOut);
    assert_eq!(output.stdout, b"abc");
    let (send, receive) = mpsc::channel();
    let job = WorkerJob::spawn("Bounded cancellation fixture", move |permit| {
        send.send(permit.control.clone()).unwrap();
        let mut command = Command::new("sleep");
        command.arg("30");
        permit
            .run_bounded(&mut command, Duration::from_secs(30), 0, 0)
            .map(|output| output.ended)
            .map_err(|error| error.to_string())
    });
    let control = receive.recv_timeout(Duration::from_secs(2)).unwrap();
    control.cancel();
    assert_eq!(wait_for(&job).unwrap(), Ended::Cancelled);
}
/// Every background thread is named `pere-…`: production code starts
/// threads only through a named builder, `spawn_named`, `spawn_dedicated`
/// or `WorkerJob`.
/// Checks the source of every crate in the workspace: no bare
/// `thread::spawn`, no `spawn` imported bare, no scoped threads, and a
/// `.name(` between every `thread::Builder::new()` and its `.spawn(`.
#[test]
fn production_threads_are_all_named() {
    fn sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    let mut files = Vec::new();
    // `cargo test` sets the variable at run time too, and then the
    // sources must be there. A test executable run on its own, such as a
    // retained control, has only the build-time path; when that checkout
    // is gone there is no source to check.
    let workspace = match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(directory) => std::path::PathBuf::from(directory),
        None => {
            let built = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            if !built.join("src").is_dir() {
                return;
            }
            built
        }
    };
    sources(&workspace.join("src"), &mut files);
    for entry in std::fs::read_dir(workspace.join("crates")).unwrap() {
        sources(&entry.unwrap().path().join("src"), &mut files);
    }
    let mut names = Vec::new();
    for file in files {
        // All source guards share the explicit test-only module registry.
        if file.strip_prefix(&workspace).is_ok_and(|relative| {
            relative
                .to_str()
                .is_some_and(crate::test_fixtures::is_test_only_source)
        }) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let production = text
            .find("#[cfg(test)]\nmod tests")
            .map_or(text.as_str(), |end| &text[..end]);
        let file = file.display();
        for forbidden in ["thread::spawn(", "thread::scope(", ".scope(|"] {
            assert!(
                !production.contains(forbidden),
                "{file} starts a thread with {forbidden}"
            );
        }
        for line in production.lines().map(str::trim) {
            if line.starts_with("use ") && line.contains("thread") {
                assert!(!line.contains("spawn"), "{file} imports spawn: {line}");
            }
        }
        // A call `spawn(` that is neither a method, a path (`Job::spawn(`),
        // a definition nor one of the named helpers.
        for (start, _) in production.match_indices("spawn(") {
            let before = production[..start].chars().next_back();
            let bare =
                !matches!(before, Some('.' | ':' | '_')) && !production[..start].ends_with("fn ");
            assert!(!bare, "{file} calls a bare spawn( at byte {start}");
        }
        names.extend(
            named_thread_constructors(production).unwrap_or_else(|error| panic!("{file}: {error}")),
        );
    }
    assert!(names.len() > 5, "{names:?}");
}

fn named_thread_constructors(source: &str) -> Result<Vec<String>, String> {
    // Keep constructor paths inspectable. Imported Builder and renamed or
    // wildcard thread modules would conceal the path this guard checks.
    static IMPORTS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+[^;]*;").unwrap()
    });
    static THREAD_ALIAS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bthread\s+as\b").unwrap());
    for import in IMPORTS.find_iter(source) {
        let compact: String = import
            .as_str()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let direct = compact.contains("thread::Builder")
            || compact.contains("thread::*")
            || THREAD_ALIAS.is_match(import.as_str());
        let grouped = compact.match_indices("thread::{").any(|(at, _)| {
            let rest = &compact[at + "thread::{".len()..];
            let group = &rest[..rest.find('}').unwrap_or(rest.len())];
            group.contains("Builder") || group.contains('*') || group.contains("selfas")
        });
        if direct || grouped {
            return Err("thread constructors must use the qualified thread::Builder path".into());
        }
    }
    // Reuse the workspace's Rust grammar instead of assigning every `.name`
    // token to the next textual `.spawn`. Only receiver-chain methods can
    // name a recognized thread constructor; argument expressions cannot.
    fn literal_name<'a>(source: &'a str, mut argument: tree_sitter::Node<'_>) -> Option<&'a str> {
        loop {
            match argument.kind() {
                "string_literal" | "raw_string_literal" => {
                    let text = &source[argument.byte_range()];
                    let first = text.find('"')?;
                    let last = text.rfind('"')?;
                    return text.get(first + 1..last);
                }
                "parenthesized_expression" | "index_expression" => {
                    argument = argument.named_child(0)?;
                }
                // Preserve the existing leading-literal prefix check for
                // owned names that concatenate a dynamic suffix.
                "binary_expression" => argument = argument.child_by_field_name("left")?,
                "call_expression" => {
                    let function = argument.child_by_field_name("function")?;
                    if function.kind() != "field_expression" {
                        return None;
                    }
                    argument = function.child_by_field_name("value")?;
                }
                _ => return None,
            }
        }
    }
    fn collect_name(source: &str, call: tree_sitter::Node<'_>, names: &mut Vec<String>) {
        if let Some(name) = call
            .child_by_field_name("arguments")
            .and_then(|arguments| arguments.named_child(0))
            .and_then(|argument| literal_name(source, argument))
        {
            names.push(name.to_owned());
        }
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser
        .parse(source, None)
        .ok_or("could not parse thread source")?;
    let mut names = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        // Macro bodies are token trees, not call expressions. Reuse this
        // authority on their contents so macros cannot hide constructors.
        if node.kind() == "token_tree"
            && !node
                .parent()
                .is_some_and(|parent| parent.kind() == "token_tree")
        {
            names.extend(
                named_thread_constructors(&source[node.byte_range()]).map_err(|error| {
                    format!("macro token tree at byte {}: {error}", node.start_byte())
                })?,
            );
        }
        if node.kind() == "call_expression" {
            if let Some(function) = node
                .child_by_field_name("function")
                .filter(|function| matches!(function.kind(), "identifier" | "scoped_identifier"))
            {
                let path: String = source[function.byte_range()]
                    .chars()
                    .filter(|ch| !ch.is_whitespace())
                    .collect();
                if matches!(
                    path.as_str(),
                    "thread::Builder::new"
                        | "std::thread::Builder::new"
                        | "::std::thread::Builder::new"
                ) {
                    let mut receiver = node;
                    let mut named = false;
                    loop {
                        while receiver
                            .parent()
                            .is_some_and(|parent| parent.kind() == "parenthesized_expression")
                        {
                            receiver = receiver.parent().unwrap();
                        }
                        let method = receiver
                            .parent()
                            .filter(|parent| parent.kind() == "field_expression")
                            .and_then(|field| {
                                field
                                    .parent()
                                    .filter(|call| call.kind() == "call_expression")
                                    .map(|call| (field, call))
                            });
                        let Some((field, call)) = method else {
                            return Err(format!(
                                "thread builder without spawn at byte {}",
                                node.start_byte()
                            ));
                        };
                        let name = field.child_by_field_name("field").unwrap();
                        match &source[name.byte_range()] {
                            "name" => {
                                named = true;
                                collect_name(source, call, &mut names);
                            }
                            "spawn" => {
                                if !named {
                                    return Err(format!(
                                        "unnamed thread builder at byte {}",
                                        node.start_byte()
                                    ));
                                }
                                break;
                            }
                            _ => {}
                        }
                        receiver = call;
                    }
                } else if matches!(
                    path.rsplit("::").next(),
                    Some("spawn_named" | "try_spawn_named" | "spawn_dedicated")
                ) {
                    collect_name(source, node, &mut names);
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    for name in &names {
        if !name.starts_with("pere-") {
            return Err(format!("thread name {name:?} must start with pere-"));
        }
    }
    Ok(names)
}

#[test]
fn thread_constructor_guard_distinguishes_other_builders_and_rejects_aliases() {
    for source in [
        "let regex = ParserBuilder::new().build();",
        "let regex = RegexBuilder::new().build();",
        "use crate::threadassertions;",
        "use std::{thread, regex::ParserBuilder};\nlet regex = ParserBuilder::new().build();",
        "thread::Builder::new().name(\"pere-fixture\".into()).spawn(|| {});",
        "std::thread::Builder::new().name(\"pere-fixture\".into()).spawn(|| {});",
    ] {
        assert!(named_thread_constructors(source).is_ok(), "{source}");
    }
    for source in [
        "thread::Builder::new().spawn(|| {});",
        "std::thread::Builder::new().spawn(|| {});",
        "use std::thread::Builder;\nBuilder::new().spawn(|| {});",
        "use std::thread::{\nself,\nBuilder as B\n};\nB::new().spawn(|| {});",
        "use std::thread as background;\nbackground::Builder::new().spawn(|| {});",
        "use std::thread::{self as background};",
        "use std::thread::*;\nBuilder::new().spawn(|| {});",
    ] {
        assert!(named_thread_constructors(source).is_err(), "{source}");
    }
}

#[test]
fn thread_name_guard_ignores_names_owned_by_other_builders() {
    for source in [
        r#"clap::Command::new("pere").name("pere peek");"#,
        r#"thread::Builder::new().name("pere-".to_owned() + suffix).spawn(|| {});"#,
        r#"assert!(clap::Command::new("pere").name("pere peek").valid());"#,
        r#"check!(thread::Builder::new().name("pere-macro".into()).spawn(|| {}));"#,
        r#"OtherBuilder::new().name("plain name").spawn(|| {});"#,
        r#"let text = ".name(\"not a thread\")";"#,
        r#"// .name("not a thread")
                thread::Builder::new().name("pere-fixture".into()).spawn(|| {});"#,
        r#"Command::new("pere").name("pere peek");
                std::thread::Builder::new().stack_size(4096)
                    .name("pere-fixture".to_owned()).spawn(|| {});"#,
        r#"thread::Builder::new()
                .name(make_name(Command::new("pere").name("pere peek")))
                .spawn(|| {});"#,
    ] {
        assert!(named_thread_constructors(source).is_ok(), "{source}");
    }
    let names = named_thread_constructors(
        r#"Command::new("pere").name("pere peek");
                thread::Builder::new().name("pere-thread".into()).spawn(|| {});
                crate::worker::spawn_named("pere-named", || {});
                try_spawn_named("pere-try", || {});
                spawn_dedicated("pere-dedicated", || {});"#,
    )
    .unwrap();
    assert_eq!(
        names,
        ["pere-thread", "pere-named", "pere-try", "pere-dedicated"]
    );
}

#[test]
fn thread_name_guard_rejects_unnamed_or_badly_named_threads() {
    for source in [
        r#"thread::Builder::new().name("ui".into()).spawn(|| {});"#,
        r#"thread::Builder::new().name("ui".to_owned() + suffix).spawn(|| {});"#,
        r#"thread::Builder::new().name("ui"[..].to_owned()).spawn(|| {});"#,
        r#"check!(thread::Builder::new().name("ui".into()).spawn(|| {}));"#,
        r#"check!(thread::Builder::new().spawn(|| {}));"#,
        r#"std::thread::Builder::new().name(r"ui".to_owned()).spawn(|| {});"#,
        r#"Command::new("pere").name("pere-pretend");
                thread::Builder::new().spawn(|| {});"#,
        r#"thread::Builder::new()
                .stack_size(Command::new("pere").name("pere-pretend").size())
                .spawn(|| {});"#,
        r#"thread::Builder::new().spawn(|| {
                Command::new("pere").name("pere-pretend");
            });"#,
        r#"spawn_named("ui", || {});"#,
        r#"crate::worker::spawn_dedicated("ui", || {});"#,
        r#"try_spawn_named("ui", || {});"#,
    ] {
        assert!(named_thread_constructors(source).is_err(), "{source}");
    }
}

/// Polls `worker` until it delivers something.
fn next_latest<R: Send + 'static, T: Send + 'static>(worker: &mut LatestWorker<R, T>) -> Latest<T> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = worker.poll() {
            return result;
        }
        assert!(Instant::now() < deadline, "the worker delivered nothing");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Waits until the worker has started `generation`.
fn wait_started<R, T>(worker: &LatestWorker<R, T>, generation: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.started.load(Ordering::SeqCst) != generation {
        assert!(
            Instant::now() < deadline,
            "request {generation} never started"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// Queue a request without cancelling older queued controls so the drain's
/// newest-request preference is observable independently of cancellation.
fn queue_uncancelled<R: Send + 'static, T>(worker: &mut LatestWorker<R, T>, request: R) -> u64 {
    let control = JobControl::new(OPEN_DEADLINE);
    let generation = control.generation;
    assert!(
        worker
            .requests
            .send((Arc::clone(&control), request, TraceCapture::capture()))
            .is_ok()
    );
    worker.current = Some(control);
    worker.serial.schedule();
    generation
}

#[test]
fn latest_worker_takes_the_newest_waiting_request() {
    let (callbacks, callback_ids) = mpsc::channel();
    let (first_started, first_started_rx) = mpsc::channel();
    let (last_started, last_started_rx) = mpsc::channel();
    let (release_first, release_first_rx) = mpsc::channel();
    let (release_last, release_last_rx) = mpsc::channel();
    let mut worker = LatestWorker::spawn("Latest test", move |_, value: u32| {
        assert_eq!(current_thread_name().as_deref(), Some("pere-latest-test"));
        let _ = callbacks.send(value);
        if value == 0 {
            let _ = first_started.send(());
            release_first_rx
                .recv()
                .map_err(|_| "first callback gate disconnected".to_owned())?;
        } else if value == 49 {
            let _ = last_started.send(());
            release_last_rx
                .recv()
                .map_err(|_| "last callback gate disconnected".to_owned())?;
        }
        Ok(value * 2)
    });
    let first = worker.request(0);
    first_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first callback did not enter");
    let mut latest = first;
    for value in 1..50 {
        latest = queue_uncancelled(&mut worker, value);
    }
    assert!(worker.pending());
    release_first.send(()).expect("first callback gate closed");
    last_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("latest callback did not enter");
    wait_started(&worker, latest);
    assert_eq!(next_latest(&mut worker), Latest::Stale(0));

    release_last.send(()).expect("latest callback gate closed");
    worker.wait_finished();
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(98)));
    assert!(!worker.pending());
    assert_eq!(callback_ids.try_iter().collect::<Vec<_>>(), [0, 49]);
}

#[test]
fn latest_worker_runs_requests_separated_by_completion_acknowledgements() {
    let (callbacks, callback_ids) = mpsc::channel();
    let mut worker = LatestWorker::spawn("Latest interleaved test", move |_, value: u32| {
        let _ = callbacks.send(value);
        Ok(value * 2)
    });
    for value in 0..3 {
        worker.request(value);
        worker.wait_finished();
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(value * 2)));
    }
    assert_eq!(callback_ids.try_iter().collect::<Vec<_>>(), [0, 1, 2]);
    assert!(!worker.pending());
}

#[test]
fn a_request_superseded_while_running_is_shown_as_stale() {
    let mut worker = LatestWorker::spawn("Stale test", |_, value: u32| {
        thread::sleep(Duration::from_millis(30));
        Ok(value)
    });
    let first = worker.request(1);
    wait_started(&worker, first);
    let second = worker.request(2);
    assert!(second > first);
    assert_eq!(next_latest(&mut worker), Latest::Stale(1));
    assert!(worker.pending(), "the latest request is still pending");
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
    assert!(!worker.pending());
}

#[test]
fn a_held_key_gets_results_while_it_is_held() {
    // A new request arrives before every load finishes. The test decides
    // when each load finishes, so no scheduler timing is involved:
    // results must arrive while requests keep coming, not only after.
    let (finish, gate) = mpsc::channel::<()>();
    let mut worker = LatestWorker::spawn("Held test", move |_, value: u32| {
        gate.recv().map_err(|error| error.to_string())?;
        Ok(value)
    });
    let mut shown = Vec::new();
    let mut running = worker.request(0);
    wait_started(&worker, running);
    for value in 1..=5 {
        let next = worker.request(value);
        // The load of `value - 1` finishes only now, with a newer
        // request already waiting.
        finish.send(()).unwrap();
        match next_latest(&mut worker) {
            Latest::Stale(stale) => shown.push(stale),
            Latest::Current(result) => panic!("latest delivered early: {result:?}"),
        }
        wait_started(&worker, next);
        running = next;
    }
    assert_eq!(shown, [0, 1, 2, 3, 4], "results shown during the run");
    assert!(worker.pending(), "load {running} still runs");
    finish.send(()).unwrap();
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(5)));
}

#[test]
fn results_that_pile_up_between_polls_deliver_only_the_newest() {
    // Loads finish faster than the caller polls (a held key over small
    // files): each poll must take every result ready and deliver the
    // newest, not the oldest one per poll, which trailed the selection
    // and kept showing older previews after the run stopped.
    let (finish, gate) = mpsc::channel::<()>();
    let mut worker = LatestWorker::spawn("Pile test", move |_, value: u32| {
        gate.recv().map_err(|error| error.to_string())?;
        Ok(value)
    });
    let mut running = worker.request(0);
    wait_started(&worker, running);
    for value in 1..=3 {
        let next = worker.request(value);
        finish.send(()).unwrap();
        // The worker sent the result of `value - 1` before it started
        // `value`.
        wait_started(&worker, next);
        running = next;
    }
    assert_eq!(worker.poll(), Some(Latest::Stale(2)));
    assert_eq!(worker.poll(), None, "older results are dropped");
    // The latest result lands behind more stale ones: it alone comes out.
    let next = worker.request(4);
    finish.send(()).unwrap();
    wait_started(&worker, next);
    assert!(running < next);
    finish.send(()).unwrap();
    worker.wait_finished();
    assert_eq!(worker.poll(), Some(Latest::Current(Ok(4))));
    assert_eq!(worker.poll(), None);
}

#[test]
fn a_cancelled_result_is_never_delivered() {
    let mut worker = LatestWorker::spawn("Cancel test", |_, value: u32| {
        thread::sleep(Duration::from_millis(30));
        Ok(value)
    });
    let first = worker.request(1);
    wait_started(&worker, first);
    worker.cancel();
    assert!(!worker.pending());
    worker.request(2);
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
}

#[test]
fn a_superseded_load_is_cancelled_at_its_next_check() {
    let mut worker = LatestWorker::spawn("Slow test", |permit, value: u32| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while value == 1 && Instant::now() < deadline {
            permit.check()?;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(value)
    });
    let first = worker.request(1);
    wait_started(&worker, first);
    let started = Instant::now();
    worker.request(2);
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "the slow load held the latest one for {:?}",
        started.elapsed()
    );
}

#[test]
fn a_normal_exit_kills_what_the_child_left_running() {
    let started = Instant::now();
    let mut command = Command::new("sh");
    // The background sleep inherits stdout and would hold the pipe open.
    command.args(["-c", "sleep 92 & echo $!"]);
    let output = run_command(
        &mut command,
        None,
        Instant::now() + Duration::from_secs(10),
        None,
        crate::worker::CapturePolicy::stdout(1024 * 1024),
        |_| true,
    )
    .unwrap();
    assert!(output.success());
    assert!(
        started.elapsed() < PIPE_GRACE,
        "waited {:?} for a pipe held by a grandchild",
        started.elapsed()
    );
    let pid: u32 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "grandchild {pid} survived");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_run_that_exited_before_its_deadline_is_not_labelled_timed_out() {
    use std::os::unix::process::ExitStatusExt;
    let exited = ExitStatus::from_raw(0);
    let killed = ExitStatus::from_raw(libc::SIGKILL);
    assert_eq!(
        settled(Ended::TimedOut, Some(exited)),
        Ended::Exited(exited)
    );
    assert_eq!(
        settled(Ended::Cancelled, Some(exited)),
        Ended::Exited(exited)
    );
    assert_eq!(settled(Ended::TimedOut, Some(killed)), Ended::TimedOut);
    assert_eq!(settled(Ended::Stopped, Some(exited)), Ended::Stopped);
    // End to end: a child that has finished by the time the deadline is
    // checked keeps its whole output.
    for _ in 0..20 {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'a\\0b\\0'"]);
        let start = Instant::now();
        let output = run_command(
            &mut command,
            None,
            start,
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| true,
        )
        .unwrap();
        if let Ended::Exited(status) = output.ended {
            assert!(status.success());
            assert_eq!(output.stdout, b"a\0b\0");
        } else {
            assert_eq!(output.ended, Ended::TimedOut);
        }
    }
}

#[test]
fn running_children_are_registered_until_reaped() {
    let (pid_send, pid_receive) = mpsc::channel();
    let job = WorkerJob::spawn("Registry test", move |permit| {
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$; exec sleep 30"]);
        permit
            .run_streaming(&mut command, Duration::from_secs(30), |chunk| {
                let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                true
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    });
    let pid: i32 = pid_receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .parse()
        .unwrap();
    assert!(live_groups().contains(&pid));
    drop(job);
    let deadline = Instant::now() + Duration::from_secs(5);
    while live_groups().contains(&pid) {
        assert!(Instant::now() < deadline, "group {pid} stayed registered");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn children_started_without_a_permit_obey_the_worker_job() {
    let (pid_send, pid_receive) = mpsc::channel();
    let job = WorkerJob::spawn("Implicit test", move |_| {
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$; exec sleep 30"]);
        // As git show and delta do: no permit, no cancel flag.
        run_command(
            &mut command,
            None,
            Instant::now() + Duration::from_secs(30),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |chunk| {
                let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                true
            },
        )
        .map(|output| output.ended)
        .map_err(|error| error.to_string())
    });
    let pid: u32 = pid_receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .parse()
        .unwrap();
    drop(job);
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "child {pid} outlived its job");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_lone_request_runs_at_once() {
    let mut worker = LatestWorker::spawn("Quiet test", |_, value: u32| Ok(value));
    let started = Instant::now();
    worker.request(7);
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(7)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// Requests sent while a drain is finishing are never left behind, and an
/// idle worker holds no pool thread.
#[test]
fn latest_worker_drains_on_the_pool_and_returns_its_thread() {
    let mut worker = LatestWorker::spawn("Drain test", |_, value: u32| Ok(value));
    for value in 0..500 {
        worker.request(value);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match worker.poll() {
                Some(Latest::Current(result)) => {
                    assert_eq!(result, Ok(value));
                    break;
                }
                Some(Latest::Stale(_)) => panic!("one request at a time cannot be stale"),
                None => {
                    assert!(Instant::now() < deadline, "request {value} was never run");
                    thread::yield_now();
                }
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.serial.running.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the idle worker kept its thread");
        thread::yield_now();
    }
}

/// A panic after the guarded work, here in the wake-up, ends that drain
/// but leaves the worker able to run the next request at once.
#[test]
fn a_panic_outside_the_work_does_not_stall_later_requests() {
    static PANICKED: AtomicBool = AtomicBool::new(false);
    fn notify() {
        if !PANICKED.swap(true, Ordering::SeqCst) {
            panic!("latest notify test panic");
        }
    }
    let mut worker =
        LatestWorker::spawn_notifying("Notify panic test", Some(notify), |_, value: u32| Ok(value));
    worker.request(1);
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(1)));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !PANICKED.load(Ordering::SeqCst) || worker.serial.running.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "the panicked drain kept its flag"
        );
        thread::yield_now();
    }
    let started = Instant::now();
    worker.request(2);
    assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn latest_completion_notification_follows_result_publication() {
    static NOTIFICATIONS: AtomicU64 = AtomicU64::new(0);
    fn notify() {
        NOTIFICATIONS.fetch_add(1, Ordering::Release);
    }
    for expected in [Ok(7), Err("latest request failed".to_owned())] {
        let result = expected.clone();
        let mut worker =
            LatestWorker::spawn_notifying("Latest notification", Some(notify), move |_, (): ()| {
                result.clone()
            });
        let before = NOTIFICATIONS.load(Ordering::Acquire);
        worker.request(());
        let until = Instant::now() + Duration::from_secs(5);
        while NOTIFICATIONS.load(Ordering::Acquire) == before {
            assert!(Instant::now() < until, "latest completion did not notify");
            thread::yield_now();
        }
        assert_eq!(worker.poll(), Some(Latest::Current(expected)));
        assert_eq!(NOTIFICATIONS.load(Ordering::Acquire), before + 1);
    }
}

#[test]
fn completion_notification_observes_an_already_published_result() {
    for result in [
        Ok(7),
        Err("worker failed".to_owned()),
        run_guarded("Panic publication fixture", || -> Result<i32, String> {
            panic!("caught fixture panic")
        }),
        Err("Could not start worker".to_owned()),
    ] {
        let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
        let expected = result.clone();
        let notifications = std::cell::Cell::new(0);
        assert!(publish_result(&send, result, || {
            notifications.set(notifications.get() + 1);
            assert_eq!(receive.try_recv().unwrap(), expected);
        }));
        assert_eq!(notifications.get(), 1);
    }
    let (send, receive) = ui_channel::<Result<i32, String>>(crate::wake::WORKER_RESULTS);
    drop(receive);
    let notified = std::cell::Cell::new(false);
    assert!(!publish_result(&send, Ok(1), || notified.set(true)));
    assert!(!notified.get());
}

#[test]
fn explicit_deadline_notification_preserves_publication_and_owner_cancellation() {
    static NOTIFICATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn notify() {
        NOTIFICATIONS.fetch_add(1, Ordering::Release);
    }
    // Inject the existing notifier seam rather than signalling the test
    // process. This is the same deadline/control/publication path used by
    // spawn_waking_with_deadline, for both successful and failed work.
    for expected in [Ok(7), Err("explicit-deadline failure".to_owned())] {
        let control = JobControl::new(Duration::from_secs(11));
        let due = control.deadline;
        let result = expected.clone();
        let before = NOTIFICATIONS.load(Ordering::Acquire);
        let job = WorkerJob::spawn_notifying(
            "Explicit deadline notification",
            control,
            Some(notify),
            true,
            Some(Lane::Normal),
            move |permit| {
                assert_eq!(permit.deadline(), due);
                result
            },
        );
        let until = Instant::now() + Duration::from_secs(5);
        while NOTIFICATIONS.load(Ordering::Acquire) == before {
            assert!(Instant::now() < until, "completion did not notify");
            thread::yield_now();
        }
        assert_eq!(
            job.poll(),
            Some(expected),
            "notification precedes owner poll"
        );
        assert_eq!(NOTIFICATIONS.load(Ordering::Acquire), before + 1);
    }

    let control = JobControl::new(Duration::from_secs(11));
    let due = control.deadline;
    let (ready, started) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (done, stopped) = mpsc::channel();
    let before = NOTIFICATIONS.load(Ordering::Acquire);
    let job = WorkerJob::spawn_notifying(
        "Cancelled deadline notification",
        Arc::clone(&control),
        Some(notify),
        true,
        Some(Lane::Normal),
        move |permit| {
            assert_eq!(permit.deadline(), due);
            ready.send(()).unwrap();
            released.recv().unwrap();
            let result = permit.check();
            done.send(result.clone()).unwrap();
            result
        },
    );
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(job);
    release.send(()).unwrap();
    assert_eq!(
        stopped.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err("cancelled".to_owned())
    );
    let until = Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&control) != 1 {
        assert!(Instant::now() < until, "cancelled worker did not retire");
        thread::yield_now();
    }
    assert_eq!(
        NOTIFICATIONS.load(Ordering::Acquire),
        before,
        "a cancelled owner has no receiver and must not receive a completion wake"
    );
}

#[test]
fn plain_stage_publication_notifies_only_a_live_receiver_after_sending() {
    let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
    let notifications = std::cell::Cell::new(0);
    // Reserve the channel's first block before measuring notification.
    send.send(0).unwrap();
    receive.recv().unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        publish_result(&send, 7, || {
            notifications.set(notifications.get() + 1);
            assert_eq!(receive.try_recv().unwrap(), 7);
        });
    });
    assert_eq!(allocations, 0);
    assert_eq!(notifications.get(), 1);
    drop(receive);
    publish_result(&send, 8, || notifications.set(notifications.get() + 1));
    assert_eq!(notifications.get(), 1);
}

#[test]
fn low_priority_notification_follows_publication() {
    static NOTIFICATIONS: AtomicU64 = AtomicU64::new(0);
    fn notify() {
        NOTIFICATIONS.fetch_add(1, Ordering::Release);
    }
    let before = NOTIFICATIONS.load(Ordering::Acquire);
    let job = WorkerJob::spawn_low_priority_waking_with("Low notify test", notify, |_| {
        #[cfg(target_os = "linux")]
        {
            assert!(rustix::process::getpriority_process(None).unwrap() >= 10);
        }
        Ok(7)
    });
    let until = Instant::now() + Duration::from_secs(5);
    while NOTIFICATIONS.load(Ordering::Acquire) == before {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    assert_eq!(job.poll(), Some(Ok(7)));
}
