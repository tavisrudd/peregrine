use super::*;
use crate::worker::WorkerJob;
use std::sync::mpsc;
use std::thread::ThreadId;
use std::time::Duration;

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
    let pool = Box::leak(Box::new(LanePool::new(lane, resident_cap)));
    pool.observe_starts_for_test();
    pool
}

fn wait_parked(pool: &LanePool) {
    wait_idle(pool, 1);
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
    assert_eq!(pool.observe_starts_for_test().load(Ordering::Relaxed), 3);
    assert_eq!(pool.state.lock().unwrap().resident, 3);
    // Filling again starts nothing.
    fill(pool);
    assert_eq!(pool.observe_starts_for_test().load(Ordering::Relaxed), 3);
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
    assert_eq!(pool.observe_starts_for_test().load(Ordering::Relaxed), 3);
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
    assert_eq!(pool.observe_starts_for_test().load(Ordering::Relaxed), 1);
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
        pool.observe_starts_for_test();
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
        let started = pool.observe_starts_for_test().load(Ordering::Relaxed);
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
fn startup_context_does_not_leak_into_resident_tasks() {
    let _context = crate::wake::NotificationContext::capture()
        .observe_workers_for_test()
        .install();
    let pool = private_pool();
    let (send, receive) = mpsc::channel();
    submit_to_with_context(
        pool,
        Box::new(move || {
            send.send(crate::wake::NotificationContext::capture().workers_observed())
                .unwrap();
        }),
        Some(Box::new(crate::wake::NotificationContext::capture())),
    )
    .unwrap();
    assert!(!receive.recv_timeout(Duration::from_secs(5)).unwrap());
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

    let (_, allocations) = pere_test_support::count_allocations(|| {
        drop(job_name(JobTag::Label("Pool name test")));
    });
    assert_eq!(allocations, 0);
}

/// Run only after quiet-host GO: both collection choices on identical
/// parse jobs, isolated processes and an independent forced A/A null.
#[cfg(target_os = "linux")]
#[test]
fn priority_comparison_distinguishes_negative_one_from_errors() {
    let missing = rustix::process::Pid::from_raw(i32::MAX).unwrap();
    assert!(rustix::process::getpriority_process(Some(missing)).is_err());
    assert!(!priority_changed(Some(-1), Some(-1)));
    assert!(priority_changed(Some(-1), None));
    assert!(priority_changed(None, Some(-1)));
    assert!(priority_changed(None, None));
}
