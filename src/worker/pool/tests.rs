#[cfg(target_os = "linux")]
#[test]
fn warm_openers_start_no_additional_workers() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    if let Some(socket) = std::env::var_os("PERE_OPENER_STUB_SOCKET") {
        let mut stream = UnixStream::connect(socket).unwrap();
        writeln!(
            stream,
            "launched {} {}",
            std::process::id(),
            super::super::CpuMask::current().unwrap()
        )
        .unwrap();
        let mut release = [0];
        stream.read_exact(&mut release).unwrap();
        return;
    }
    if !crate::test_fixtures::run_isolated(
        "worker::pool::tests::warm_openers_start_no_additional_workers",
        |_| {},
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    let socket_dir = crate::test_fixtures::socket_fixture();
    let socket = socket_dir.path().join("opener.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    fixture.executable("xdg-open", b"#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$PERE_OPENER_STUB_LOG\"\nexec \"$PERE_OPENER_TEST_EXE\" --exact worker::pool::tests::warm_openers_start_no_additional_workers\n");
    fixture.prepend_to_path();
    let log = fixture.path().join("opened.log");
    // SAFETY: this runs in the run_isolated child, which runs only this test,
    // and no thread that reads the environment has started yet: the worker
    // lane below is created after these writes.
    unsafe {
        std::env::set_var("PERE_OPENER_TEST_EXE", std::env::current_exe().unwrap());
        std::env::set_var("PERE_OPENER_STUB_SOCKET", &socket);
        std::env::set_var("PERE_OPENER_STUB_LOG", &log);
    }
    let inherited = super::super::CpuMask::current().unwrap();
    preserve_startup_affinity(inherited.clone(), |_| {});
    let pool = lane(Lane::Normal);
    fill(pool);
    wait_idle(pool, pool.resident_cap);
    let threads = || -> std::collections::BTreeSet<_> {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    };
    let baseline = threads();
    let mut ui_mask = inherited.clone();
    ui_mask.0.truncate(1);
    ui_mask.apply().unwrap();
    let accept = || {
        let until = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < until, "opener stub did not connect");
                    thread::yield_now();
                }
                Err(error) => panic!("opener startup: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut logged = String::new();
        BufReader::new(&mut stream).read_line(&mut logged).unwrap();
        let fields: Vec<_> = logged.split_whitespace().collect();
        assert_eq!(fields[0], "launched");
        assert_eq!(fields[2], inherited.to_string());
        let pid: libc::pid_t = fields[1].parse().unwrap();
        (pid, stream)
    };
    let reaped = |pid| {
        let until = Instant::now() + Duration::from_secs(5);
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        loop {
            match rustix::process::test_kill_process(pid) {
                Ok(()) => {
                    assert!(Instant::now() < until, "opener child was not reaped");
                    thread::yield_now();
                }
                Err(error) => {
                    assert_eq!(error, rustix::io::Errno::SRCH);
                    break;
                }
            }
        }
        assert_eq!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG).unwrap_err(),
            rustix::io::Errno::CHILD
        );
    };
    let starts = pool.started.load(Ordering::Relaxed);
    TEST_SUBMISSIONS.set(0);
    for _ in 0..4 {
        let mut child_pid = None;
        crate::tui::opener_reuse_fixture("https://example.com/reuse", || {
            let (pid, mut stream) = accept();
            child_pid = Some(pid);
            let additional: Vec<_> = threads().difference(&baseline).cloned().collect();
            // Release even when the assertion fails, so the stub cannot leak.
            stream.write_all(b"x").unwrap();
            assert!(
                additional.is_empty(),
                "additional opener workers: {additional:?}"
            );
        });
        reaped(child_pid.unwrap());
        wait_idle(pool, pool.resident_cap);
        assert_eq!(pool.started.load(Ordering::Relaxed), starts);
    }
    assert_eq!(TEST_SUBMISSIONS.get(), 4);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "https://example.com/reuse\n".repeat(4)
    );
    // Separate overlap: finite work can start overflow threads under load.
    crate::tui::opener_overlap_fixture("https://example.com/overlap", || {
        let (_, mut stream) = accept();
        stream.write_all(b"x").unwrap();
    });
    let (pid, held) = crate::tui::opener_shutdown_fixture("https://example.com/cancel", accept);
    reaped(pid);
    drop(held);
    let mut timeout_pid = None;
    crate::tui::opener_timeout_fixture("https://example.com/timeout", || {
        let (pid, stream) = accept();
        timeout_pid = Some(pid);
        // Keep the blocked child alive until the real launcher deadline.
        (pid, stream)
    });
    reaped(timeout_pid.unwrap());
    inherited.apply().unwrap();
}

#[test]
fn retirement_burst_shares_pool_submission() {
    super::TEST_SUBMISSIONS.set(0);
    crate::tui::entry_view::retirement_submission_burst(|| {
        assert_eq!(super::TEST_SUBMISSIONS.get(), 1);
    });
}

use super::*;
use crate::worker::WorkerJob;
use std::sync::mpsc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// Runs `task` on `pool` and returns the thread it ran on.
fn run_on(pool: &'static LanePool, task: impl FnOnce() + Send + 'static) -> ThreadId {
    let (send, receive) = mpsc::channel();
    submit_to(
        pool,
        Box::new(move || {
            let _ = send.send(thread::current().id());
            task();
        }),
    )
    .unwrap();
    receive.recv_timeout(Duration::from_secs(5)).unwrap()
}

/// A pool of its own with one resident thread, so parallel tests cannot
/// take its thread.
fn private_pool() -> &'static LanePool {
    private_pool_of(Lane::Normal, 1)
}

fn private_pool_of(lane: Lane, resident_cap: usize) -> &'static LanePool {
    Box::leak(Box::new(LanePool::new(lane, resident_cap)))
}

fn wait_parked(pool: &LanePool) {
    wait_idle(pool, 1);
}

/// Waits until at least `count` threads of `pool` are parked.
fn wait_idle(pool: &LanePool, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pool.state.lock().unwrap().idle.len() < count {
        assert!(Instant::now() < deadline, "the pool threads never parked");
        thread::yield_now();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_restoration_keeps_running_jobs_and_reports_once() {
    static WARNINGS: AtomicUsize = AtomicUsize::new(0);
    fn report(_: String) {
        WARNINGS.fetch_add(1, Ordering::Relaxed);
    }
    let pool = private_pool_of(Lane::Normal, 0);
    let invalid = super::super::CpuMask(vec![libc::CPU_SETSIZE as u32]);
    pool.startup_affinity
        .set(Arc::new(super::super::affinity::StartupAffinity::new(
            invalid, report,
        )))
        .unwrap();
    let completed = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let (send, receive) = mpsc::channel();
        let completed = Arc::clone(&completed);
        submit_to(
            pool,
            Box::new(move || {
                completed.fetch_add(1, Ordering::Relaxed);
                send.send(()).unwrap();
            }),
        )
        .unwrap();
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(completed.load(Ordering::Relaxed), 2);
    assert_eq!(WARNINGS.load(Ordering::Relaxed), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn pool_started_after_ui_narrowing_restores_original_placement() {
    // A separate creator thread keeps this test's affinity change away
    // from other tests. An overflow-only private pool leaves no idle thread.
    thread::spawn(|| {
        let original = super::super::CpuMask::current().unwrap();
        super::super::affinity::apply_to_pool_thread();
        let expected = super::super::CpuMask::current().unwrap();
        original.apply().unwrap();
        let pool = private_pool_of(Lane::Normal, 0);
        pool.startup_affinity
            .set(Arc::new(super::super::affinity::StartupAffinity::new(
                original.clone(),
                |_| {},
            )))
            .unwrap();
        let mut narrowed = original.clone();
        narrowed.0.truncate(1);
        narrowed.apply().unwrap();
        let (send, receive) = mpsc::channel();
        submit_to(
            pool,
            Box::new(move || {
                send.send(super::super::CpuMask::current().unwrap())
                    .unwrap();
            }),
        )
        .unwrap();
        let effective = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        // The optional pool override is independent of UI narrowing.
        assert_eq!(effective, expected);
    })
    .join()
    .unwrap();
}

#[test]
fn prewarming_parks_the_resident_threads_for_later_jobs() {
    let pool = private_pool_of(Lane::Normal, 3);
    fill(pool);
    wait_idle(pool, 3);
    assert_eq!(pool.started.load(Ordering::Relaxed), 3);
    assert_eq!(pool.state.lock().unwrap().resident, 3);
    // Filling again starts nothing.
    fill(pool);
    assert_eq!(pool.started.load(Ordering::Relaxed), 3);
    // Three jobs at once all run on prewarmed threads.
    let (release, blocked) = mpsc::channel::<()>();
    let blocked = Arc::new(Mutex::new(blocked));
    let (send, ran) = mpsc::channel();
    for _ in 0..3 {
        let blocked = Arc::clone(&blocked);
        let send = send.clone();
        submit_to(
            pool,
            Box::new(move || {
                let _ = send.send(());
                let _ = blocked.lock().unwrap().recv_timeout(Duration::from_secs(5));
            }),
        )
        .unwrap();
        ran.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(pool.started.load(Ordering::Relaxed), 3);
    drop(release);
    wait_idle(pool, 3);
}

#[test]
fn prewarmed_low_threads_lower_their_priority_before_parking() {
    let pool = private_pool_of(Lane::Low, 1);
    fill(pool);
    wait_idle(pool, 1);
    let (send, receive) = mpsc::channel();
    submit_to(
        pool,
        Box::new(move || {
            let _ = send.send(nice());
        }),
    )
    .unwrap();
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(5)).unwrap(),
        Some(LOW_NICE)
    );
    assert_eq!(pool.started.load(Ordering::Relaxed), 1);
}

#[test]
fn collection_admits_reuse_without_starting_a_job_on_the_collecting_heap() {
    for kind in [Lane::Normal, Lane::Low, Lane::Io] {
        let (entered, collecting) = mpsc::channel();
        let (release, resume) = mpsc::channel::<()>();
        let resume = Mutex::new(resume);
        let calls = AtomicUsize::new(0);
        let active = Arc::new(AtomicBool::new(false));
        let worker_active = Arc::clone(&active);
        let mut pool = LanePool::new(kind, 1);
        pool.collect = Some(Arc::new(move || {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                worker_active.store(true, Ordering::Release);
                entered.send(()).unwrap();
                // Dropping the test's sender also releases this thread
                // if submission or a test assertion unwinds.
                let _ = resume.lock().unwrap().recv();
                return_free_pages();
                worker_active.store(false, Ordering::Release);
            } else {
                return_free_pages();
            }
        }));
        let pool = Box::leak(Box::new(pool));
        let first = run_on(pool, || {});
        collecting.recv().unwrap();
        let (send, receive) = mpsc::channel();
        submit_to(
            pool,
            Box::new(move || {
                send.send((thread::current().id(), active.load(Ordering::Acquire)))
                    .unwrap();
            }),
        )
        .unwrap();
        let started = pool.started.load(Ordering::Relaxed);
        let early = receive.try_recv().ok();
        drop(release);
        let second = early.unwrap_or_else(|| receive.recv().unwrap());
        assert_eq!(started, 1, "{kind:?}: collection caused an overflow start");
        assert!(
            early.is_none(),
            "{kind:?}: a job ran before collection returned"
        );
        assert_eq!(
            second,
            (first, false),
            "{kind:?}: heap collection overlapped a job"
        );
        wait_parked(pool);
    }
}

#[test]
fn a_resident_thread_runs_later_jobs() {
    let pool = private_pool();
    let first = run_on(pool, || {});
    wait_parked(pool);
    assert_eq!(run_on(pool, || {}), first);
}

#[test]
fn a_panicking_task_keeps_its_thread_in_the_pool() {
    let pool = private_pool();
    let thread = run_on(pool, || panic!("pool test panic"));
    wait_parked(pool);
    assert_eq!(
        run_on(pool, || {}),
        thread,
        "the panicked thread left the pool"
    );
}

#[test]
fn a_thread_beyond_the_resident_ones_exits_after_its_job() {
    let pool = private_pool();
    let (release, blocked) = mpsc::channel::<()>();
    let resident = run_on(pool, move || {
        let _ = blocked.recv_timeout(Duration::from_secs(5));
    });
    let overflow = run_on(pool, || {});
    assert_ne!(overflow, resident);
    drop(release);
    wait_parked(pool);
    assert_eq!(pool.state.lock().unwrap().idle.len(), 1);
    assert_eq!(run_on(pool, || {}), resident);
}

#[test]
fn a_panicking_job_still_publishes_its_error() {
    let job = WorkerJob::<()>::spawn("Pool panic test", |_| panic!("pool job panic"));
    let error = job.wait_result().unwrap_err();
    assert!(error.contains("pool job panic"), "{error}");
}

#[test]
fn low_priority_never_carries_over_to_normal_jobs() {
    let (send, receive) = mpsc::channel();
    let low = WorkerJob::spawn_low_priority("Pool low test", move |_| {
        let _ = send.send(nice());
        Ok(())
    });
    low.wait_result().unwrap();
    assert_eq!(receive.recv().unwrap(), Some(LOW_NICE));
    // A normal job that lowers its own priority retires its thread.
    let pool = private_pool();
    let lowered = run_on(pool, || set_nice(LOW_NICE));
    for _ in 0..10 {
        let (send, receive) = mpsc::channel();
        let id = run_on(pool, move || {
            let _ = send.send(nice());
        });
        assert_ne!(id, lowered, "a lowered thread ran a normal job");
        assert_eq!(receive.recv().unwrap(), Some(0));
    }
}

#[test]
fn a_blocked_job_does_not_delay_another() {
    let blockers = resident(Lane::Normal, 64) + 2;
    let (release, blocked) = mpsc::channel::<()>();
    let blocked = Arc::new(Mutex::new(blocked));
    let jobs: Vec<_> = (0..blockers)
        .map(|_| {
            let blocked = Arc::clone(&blocked);
            WorkerJob::spawn("Pool blocked test", move |_| {
                let _ = blocked
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
                Ok(())
            })
        })
        .collect();
    let quick = WorkerJob::spawn("Pool quick test", |_| Ok(7));
    assert_eq!(quick.wait_result(), Ok(7));
    drop(release);
    for job in jobs {
        job.wait_result().unwrap();
    }
}

#[test]
fn running_jobs_carry_their_names() {
    let job = WorkerJob::spawn("Pool name test", |_| {
        // The kernel's copy of the name, truncated to 15 bytes.
        let comm = std::fs::read_to_string("/proc/thread-self/comm").unwrap_or_default();
        set_os_thread_name("short\0ignored");
        let nul_comm = std::fs::read_to_string("/proc/thread-self/comm").unwrap_or_default();
        Ok((current_thread_name(), comm, nul_comm))
    });
    let (name, comm, nul_comm) = job.wait_result().unwrap();
    let expected = "pere-pool-name-test";
    assert_eq!(name.as_deref(), Some(expected));
    if cfg!(target_os = "linux") {
        // Linux keeps 15 bytes of a thread name (TASK_COMM_LEN less the NUL).
        assert_eq!(comm.trim_end(), &expected[..15]);
        assert_eq!(nul_comm.trim_end(), "short");
    }
}

#[test]
fn naming_a_labelled_pool_job_does_not_allocate() {
    let _name = job_name(JobTag::Label("Pool name test"));
    assert_eq!(
        current_thread_name().as_deref(),
        Some("pere-pool-name-test")
    );
    drop(_name);

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        drop(job_name(JobTag::Label("Pool name test")));
    });
    assert_eq!(allocations, 0);
}

/// Run only after quiet-host GO: both collection choices on identical
/// parse jobs, isolated processes and an independent forced A/A null.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "resident memory and collection timing require quiet-host approval"]
fn collection_profile() {
    const CHILD: &str = "PERE_POOL_COLLECTION_PROFILE_CHILD";
    if let Some(force) = std::env::var_os(CHILD) {
        let force = match force.to_str() {
            Some("true") => true,
            Some("false") => false,
            _ => panic!("collection profile expects true or false"),
        };
        collection_profile_child(force);
        return;
    }
    let orders = [
        ["true", "false", "null"],
        ["true", "null", "false"],
        ["false", "true", "null"],
        ["false", "null", "true"],
        ["null", "true", "false"],
        ["null", "false", "true"],
    ];
    let deadline = Instant::now() + Duration::from_secs(240);
    for round in -1_i32..6 {
        let order = orders[round.max(0) as usize];
        for arm in order {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "worker::pool::tests::collection_profile",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD, if arm == "false" { "false" } else { "true" })
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let child_deadline = deadline.min(Instant::now() + Duration::from_secs(30));
            loop {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                if Instant::now() >= child_deadline {
                    let _ = child.kill();
                    let output = child.wait_with_output().unwrap();
                    panic!(
                        "collection profile budget exhausted: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                thread::sleep(Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "collection child failed: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let packet = stdout
                .lines()
                .find_map(|line| line.split_once("COLLECTION_CHILD=").map(|(_, value)| value))
                .expect("collection child did not publish its evidence");
            let evidence: serde_json::Value = serde_json::from_str(packet).unwrap();
            println!(
                "COLLECTION_RESULT={}",
                serde_json::json!({
                    "round": round, "arm": arm, "evidence": evidence,
                })
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn resident_kib() -> (usize, usize) {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    let value = |key| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap()
    };
    (value("Rss:"), value("Anonymous:"))
}

#[cfg(target_os = "linux")]
fn collection_profile_child(force: bool) {
    const JOBS: usize = 8;
    const SOURCE_BYTES: usize = 2 << 20;
    const ITEM: &str = "pub struct S<T> { pub v: T }\nimpl<T> S<T> {\n    pub fn get(&self) -> &T { &self.v }\n}\npub fn run(x: usize) -> usize { let y = x * 2; y + 1 }\n";
    let (send, receive) = mpsc::channel();
    let calls = AtomicUsize::new(0);
    let mut pool = LanePool::new(Lane::Normal, 1);
    pool.collect = Some(Arc::new(move || {
        // Warm both arms with a forced collection, then use the selected
        // choice after every parse. The worker remains alive and parked
        // while the controller samples process RSS, including C heaps.
        let index = calls.fetch_add(1, Ordering::Relaxed);
        let cpu = crate::alloc_count::thread_cpu_time();
        let wall = Instant::now();
        collect_free_pages(index == 0 || force);
        let wall_ns = wall.elapsed().as_nanos() as u64;
        let cpu_ns = (crate::alloc_count::thread_cpu_time() - cpu).as_nanos() as u64;
        send.send((wall_ns, cpu_ns, thread::current().id()))
            .unwrap();
    }));
    let pool = Box::leak(Box::new(pool));
    let parse_job = || -> Task {
        Box::new(|| {
            // Install the same worker capability that ordinary WorkerJob
            // parsing owns, without routing into the process-global pool.
            let permit = crate::worker::WorkerPermit::for_test();
            crate::worker::with_job(&permit.control, || {
                let source = ITEM.repeat(SOURCE_BYTES / ITEM.len() + 1);
                let symbols =
                    crate::source_outline::parse(&crate::mode::RUST_MODE, source.as_bytes())
                        .unwrap();
                assert!(symbols.len() > 1000);
                std::hint::black_box(symbols.len());
            });
        })
    };
    submit_to(pool, parse_job()).unwrap();
    let (_, _, resident) = receive.recv().unwrap();
    let baseline = resident_kib();
    let mut wall_ns = Vec::with_capacity(JOBS);
    let mut cpu_ns = Vec::with_capacity(JOBS);
    let mut rss_kib = Vec::with_capacity(JOBS);
    let mut anonymous_kib = Vec::with_capacity(JOBS);
    for _ in 0..JOBS {
        submit_to(pool, parse_job()).unwrap();
        let (wall, cpu, thread) = receive.recv().unwrap();
        assert_eq!(thread, resident, "parse moved to another heap");
        let (rss, anonymous) = resident_kib();
        wall_ns.push(wall);
        cpu_ns.push(cpu);
        rss_kib.push(rss);
        anonymous_kib.push(anonymous);
    }
    assert_eq!(pool.started.load(Ordering::Relaxed), 1);
    println!(
        "COLLECTION_CHILD={}",
        serde_json::json!({
            "force": force, "jobs": JOBS, "source_bytes": ITEM.len() * (SOURCE_BYTES / ITEM.len() + 1),
            "fixture": "source-outline large Rust item; repeated to at least 2 MiB",
            "baseline_rss_kib": baseline.0, "baseline_anonymous_kib": baseline.1,
            "rss_kib": rss_kib, "anonymous_kib": anonymous_kib,
            "collection_wall_ns": wall_ns, "collection_cpu_ns": cpu_ns,
        })
    );
}

#[test]
fn priority_comparison_distinguishes_negative_one_from_errors() {
    let missing = rustix::process::Pid::from_raw(i32::MAX).unwrap();
    assert!(rustix::process::getpriority_process(Some(missing)).is_err());
    assert!(!priority_changed(Some(-1), Some(-1)));
    assert!(priority_changed(Some(-1), None));
    assert!(priority_changed(None, Some(-1)));
    assert!(priority_changed(None, None));
}
