//! The pool under the application's workloads: warm openers and entry-view
//! retirement reuse its threads, and the collection profile parses with the
//! source outline.

use crate::retirement::retirement_submission_burst;
use crate::worker::CpuMask;
use crate::worker::pool::*;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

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
            CpuMask::current().unwrap()
        )
        .unwrap();
        let mut release = [0];
        stream.read_exact(&mut release).unwrap();
        return;
    }
    if !crate::test_fixtures::run_isolated(
        "runtime_tests::pool::warm_openers_start_no_additional_workers",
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
    fixture.executable("xdg-open", b"#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$PERE_OPENER_STUB_LOG\"\nexec \"$PERE_OPENER_TEST_EXE\" --exact runtime_tests::pool::warm_openers_start_no_additional_workers\n");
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
    let inherited = CpuMask::current().unwrap();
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
    let starts = pool.observe_starts_for_test().load(Ordering::Relaxed);
    TEST_SUBMISSIONS.set(Some(0));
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
        assert_eq!(
            pool.observe_starts_for_test().load(Ordering::Relaxed),
            starts
        );
    }
    assert_eq!(TEST_SUBMISSIONS.get(), Some(4));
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
    TEST_SUBMISSIONS.set(Some(0));
    retirement_submission_burst(|| {
        assert_eq!(TEST_SUBMISSIONS.get(), Some(1));
    });
}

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
                    "runtime_tests::pool::collection_profile",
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
    pool.observe_starts_for_test();
    let parse_job = || -> Task {
        Box::new(|| {
            // Install the same worker capability that ordinary WorkerJob
            // parsing owns, without routing into the process-global pool.
            let permit = crate::worker::WorkerPermit::for_test();
            permit.run_as_job(|| {
                let source = ITEM.repeat(SOURCE_BYTES / ITEM.len() + 1);
                let symbols =
                    crate::source_outline::parse(&pere_lang::modes::RUST_MODE, source.as_bytes())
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
    assert_eq!(pool.observe_starts_for_test().load(Ordering::Relaxed), 1);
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
