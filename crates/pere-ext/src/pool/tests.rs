use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex};

use super::*;

/// What the tasks of one `run_each` saw.
#[derive(Default)]
struct Seen {
    running: AtomicUsize,
    most: AtomicUsize,
    threads: Mutex<HashSet<String>>,
    widths: Mutex<HashSet<usize>>,
}

impl Seen {
    fn enter(&self) {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        let name = std::thread::current().name().unwrap_or("").to_owned();
        self.threads.lock().unwrap().insert(name);
        self.widths
            .lock()
            .unwrap()
            .insert(rayon::current_num_threads());
    }

    fn leave(&self) {
        self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn several_compiles_run_side_by_side_on_the_pools_bounded_threads() {
    let pool = CompilePool::new(2, None);
    let seen = Seen::default();
    // The first two tasks meet at the barrier: they can only both pass if
    // they run at the same time.
    let barrier = Barrier::new(2);
    let task = |index: usize| -> Result<usize, String> {
        seen.enter();
        if index < 2 {
            barrier.wait();
        }
        // Nested rayon work, as Wasmtime's parallel compilation does, stays
        // on this pool.
        let sum = rayon::join(|| index, || 1).0;
        seen.leave();
        Ok(sum)
    };
    let mut results = vec![None; 6];
    pool.run_each(6, &task, &|| false, &mut |index, result| {
        results[index] = Some(result.unwrap());
    });
    assert_eq!(results, (0..6).map(Some).collect::<Vec<_>>());
    assert_eq!(seen.most.load(Ordering::SeqCst), 2);
    let threads = seen.threads.into_inner().unwrap();
    assert!(threads.len() <= 2, "{threads:?}");
    assert!(
        threads.iter().all(|name| name.starts_with("pere-ext-cc-")),
        "{threads:?}"
    );
    assert_eq!(seen.widths.into_inner().unwrap(), HashSet::from([2]));
}

#[test]
fn a_task_queued_when_the_job_is_cancelled_never_starts_its_compile() {
    // One thread: the second task waits in the queue while the first runs.
    let pool = CompilePool::new(1, None);
    let (entered, first_running) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let compiles = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let task = |_: usize| -> Result<(), String> {
        if compiles.fetch_add(1, Ordering::SeqCst) == 0 {
            entered.send(()).unwrap();
            released.lock().unwrap().recv().unwrap();
        }
        Ok(())
    };
    let mut reported = Vec::new();
    let flag = &cancelled;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            first_running.recv().unwrap();
            // Cancelled while the first compile runs and the second is
            // queued, then the first is let go.
            flag.store(true, Ordering::SeqCst);
            release.send(()).unwrap();
        });
        pool.run_each(
            2,
            &task,
            &|| cancelled.load(Ordering::SeqCst),
            &mut |index, result| reported.push((index, result)),
        );
    });
    assert_eq!(
        compiles.load(Ordering::SeqCst),
        1,
        "a cancelled task compiled"
    );
    // The admitted compile ran to its end and was reported (and stored, in
    // `ensure_all`).
    assert_eq!(reported.len(), 1);
    assert!(reported[0].1.is_ok());
}

#[test]
fn a_panicking_compile_is_an_error_and_the_others_finish() {
    let pool = CompilePool::new(2, None);
    let task = |index: usize| -> Result<usize, String> {
        if index == 1 {
            panic!("boom");
        }
        Ok(index)
    };
    let mut results = vec![None; 3];
    pool.run_each(3, &task, &|| false, &mut |index, result| {
        results[index] = Some(result);
    });
    assert_eq!(results[0], Some(Ok(0)));
    assert_eq!(results[2], Some(Ok(2)));
    let error = results[1].clone().unwrap().unwrap_err();
    assert!(error.contains("boom"), "{error}");
}

#[test]
fn the_thread_count_is_bounded_and_threads_start_lazily_with_the_hook() {
    assert_eq!(CompilePool::new(0, None).threads(), 1);
    assert_eq!(
        CompilePool::new(64, None).threads(),
        CompilePool::MAX_THREADS
    );
    let started = Arc::new(AtomicUsize::new(0));
    let hook = Arc::clone(&started);
    let pool = CompilePool::new(
        3,
        Some(Arc::new(move || {
            hook.fetch_add(1, Ordering::SeqCst);
        })),
    );
    assert_eq!(
        started.load(Ordering::SeqCst),
        0,
        "threads before first use"
    );
    let name = pool
        .install(|| std::thread::current().name().map(str::to_owned))
        .unwrap();
    assert!(name.unwrap().starts_with("pere-ext-cc-"));
    // The pool starts its threads together; the hook ran on each.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while started.load(Ordering::SeqCst) < 3 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(started.load(Ordering::SeqCst), 3);
}

#[test]
fn nested_work_never_runs_more_compiles_than_threads() {
    for threads in [1, 2] {
        let pool = CompilePool::new(threads, None);
        let seen = Seen::default();
        let task = |index: usize| -> Result<usize, String> {
            seen.enter();
            // Nested work that waits lets rayon run queued jobs on this
            // thread, as Wasmtime's parallel compilation does.
            for _ in 0..8 {
                rayon::join(rayon::yield_now, rayon::yield_now);
                rayon::yield_now();
            }
            seen.leave();
            Ok(index)
        };
        let mut finished = 0;
        pool.run_each(8, &task, &|| false, &mut |_, result| {
            result.unwrap();
            finished += 1;
        });
        assert_eq!(finished, 8);
        assert!(
            seen.most.load(Ordering::SeqCst) <= threads,
            "{} compiles in flight on {threads} threads",
            seen.most.load(Ordering::SeqCst)
        );
    }
}

#[test]
fn an_empty_batch_starts_no_pool() {
    let pool = CompilePool::new(2, None);
    pool.run_each(
        0,
        &|_| Ok(()),
        &|| false,
        &mut |_, _: Result<(), String>| panic!("nothing to report"),
    );
    assert!(!pool.started());
}

#[test]
fn a_panicking_coordinator_releases_tasks_waiting_for_admission() {
    // Run on another thread, so a deadlock fails the test instead of
    // hanging it.
    let (finished, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let pool = CompilePool::new(2, None);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            pool.run_each(
                2,
                &|_| Ok(()),
                &|| {
                    // Both tasks start at once on the two threads; give the
                    // second time to queue its admission request behind the
                    // first, then fail while answering the first.
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    panic!("predicate failed")
                },
                &mut |_, _: Result<(), String>| {},
            )
        }))
        .is_err();
        let _ = finished.send(panicked);
    });
    let panicked = outcome
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("run_each deadlocked after its coordinator panicked");
    assert!(panicked, "the coordinator's panic was not propagated");
}
