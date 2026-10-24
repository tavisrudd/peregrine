//! Functional and ignored timing drivers of the production hop paths.

#[cfg(test)]
mod tests {
    use super::super::{ring, Source, Terminal};
    use crate::wake::{MonitoredWait, UiWake};
    use crate::worker::{hop_pool as pool, CpuMask};
    use std::{
        io,
        sync::{mpsc, Arc},
        thread,
        time::{Duration, Instant},
    };

    const LIMIT: Duration = Duration::from_secs(2);
    const SLICE: Duration = Duration::from_micros(250);
    const REST: Duration = Duration::from_micros(50);

    #[derive(serde::Serialize)]
    struct Sample {
        ticks: u64,
        slices: u32,
        rechecks: u32,
        kernel_calls: u32,
    }

    fn worker_ready(wake: &UiWake) -> bool {
        // Listener::worker_ready, with the harness's notification generation
        // already collected between samples. No socket is consumed in a slice.
        wake.notifier.worker_word() != 0 || crate::wake::drain_requested()
    }

    fn ticks() -> u64 {
        // SAFETY: LFENCE/RDTSC are baseline x86-64 instructions. Fences prevent
        // the timestamp from moving across preceding or following measured work.
        unsafe {
            std::arch::x86_64::_mm_lfence();
            let value = std::arch::x86_64::_rdtsc();
            std::arch::x86_64::_mm_lfence();
            value
        }
    }

    fn tid() -> libc::pid_t {
        // SAFETY: gettid has no pointer arguments.
        unsafe { libc::syscall(libc::SYS_gettid) as libc::pid_t }
    }

    fn parked(id: libc::pid_t) -> io::Result<()> {
        let deadline = Instant::now() + LIMIT;
        loop {
            let wait = std::fs::read_to_string(format!("/proc/self/task/{id}/wchan"))?;
            if wait.contains("futex") {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "thread {id} did not park: {wait}"
                )));
            }
            thread::sleep(REST);
        }
    }

    fn stamp_delta(start: u64, end: u64) -> io::Result<u64> {
        end.checked_sub(start)
            .ok_or_else(|| io::Error::other("TSC went backwards across threads; stop"))
    }

    fn tsc_hz() -> io::Result<u64> {
        let flags = std::fs::read_to_string("/proc/cpuinfo")?;
        let clock = std::fs::read_to_string(
            "/sys/devices/system/clocksource/clocksource0/current_clocksource",
        )?;
        // The kernel selects TSC only while it considers it stable/synchronised.
        // Per-sample ordering checks below additionally reject backwards deltas.
        if clock.trim() != "tsc"
            || !flags.contains("constant_tsc")
            || !flags.contains("nonstop_tsc")
        {
            return Err(io::Error::other(
                "invariant synchronised TSC unavailable; stop",
            ));
        }
        let start = Instant::now();
        let before = ticks();
        thread::sleep(Duration::from_millis(20));
        let after = ticks();
        Ok((u128::from(after - before) * 1_000_000_000 / start.elapsed().as_nanos()) as u64)
    }

    fn input_hop(
        samples: usize,
        hardware: Option<MonitoredWait>,
        publisher: CpuMask,
        gap: Duration,
    ) -> io::Result<Vec<Sample>> {
        let wake = UiWake::new()?;
        let (mut producer, mut consumer) = ring::split(Arc::clone(&wake.notifier.lines));
        let notifier = Arc::clone(&wake.notifier);
        let (go, requests) = mpsc::sync_channel::<()>(0);
        let (done, completed) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("ov-hop-publisher".into())
            .spawn(move || -> io::Result<()> {
                publisher.apply()?;
                for _ in 0..samples {
                    requests.recv_timeout(LIMIT).map_err(io::Error::other)?;
                    // Give the receiver time to enter its production wait, without
                    // keeping a busy publisher on an SMT sibling during the idle gap.
                    thread::sleep(gap);
                    assert_eq!(
                        producer.read(
                            |bytes| {
                                bytes[0] = 42;
                                Ok(1)
                            },
                            ticks
                        )?,
                        Some(1)
                    );
                    assert!(producer.publish(ticks));
                    notifier.notify_input();
                    done.send(()).map_err(io::Error::other)?;
                }
                Ok(())
            })?;
        let mut result = Vec::with_capacity(samples);
        let mut bytes = [0; ring::READ_SIZE];
        for _ in 0..samples {
            let initial_tail = wake.notifier.tail();
            go.send(()).map_err(io::Error::other)?;
            let deadline = Instant::now() + LIMIT;
            let mut slices = 0;
            let mut rechecks = 0;
            let mut kernel_calls = 0;
            // Drive the production single-slice API. Every return is stamped,
            // including spurious/timeout returns; none censors a slow publication.
            let (mut returned, record) = loop {
                if Terminal.ended().is_some() || worker_ready(&wake) {
                    return Err(io::Error::other("unexpected terminal/worker readiness"));
                }
                // Match the production between-slice order: consume the socket,
                // recheck ring/worker readiness, then arm on a fresh tail.
                // The socket can race publication. Keep a ready record, then
                // make a production Recheck call to obtain the return stamp.
                while wake.consume()? {}
                let ready = consumer.ready();
                if worker_ready(&wake) {
                    return Err(io::Error::other("unexpected worker readiness"));
                }
                let observed = wake.notifier.tail();
                let returned = if let Some(hardware) = hardware {
                    let until = Instant::now() + SLICE;
                    let (end, _) = wake.monitored_wait(observed, SLICE, hardware, || {
                        Ok(consumer.ready()
                            || worker_ready(&wake)
                            || Terminal.ended().is_some()
                            || Instant::now() >= until)
                    })?;
                    let returned = ticks();
                    if end == crate::wake::MonitoredEnd::Recheck {
                        rechecks += 1;
                    } else {
                        slices += 1;
                    }
                    returned
                } else {
                    // Preserve pre-wait arrivals explicitly. A zero-duration
                    // production poll stamps this already-ready return without
                    // blocking after its socket notification was drained.
                    wake.poll(if ready { Duration::ZERO } else { LIMIT })?;
                    let returned = ticks();
                    kernel_calls += 1;
                    returned
                };
                if let Some(record) = consumer.read(&mut bytes) {
                    break (returned, record);
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other("input hop timed out"));
                }
            };
            // Publication may race the post-return read. Preserve that sample
            // through one actual production Recheck return, rather than using
            // a timestamp from before it existed or dropping its latency.
            if record.published > returned {
                if let Some(hardware) = hardware {
                    let until = Instant::now() + SLICE;
                    wake.monitored_wait(initial_tail, SLICE, hardware, || {
                        Ok(consumer.ready()
                            || worker_ready(&wake)
                            || Terminal.ended().is_some()
                            || Instant::now() >= until)
                    })?;
                    returned = ticks();
                    rechecks += 1;
                } else {
                    wake.poll(LIMIT)?;
                    returned = ticks();
                    kernel_calls += 1;
                }
            }
            assert_eq!((record.len, bytes[0]), (1, 42));
            result.push(Sample {
                ticks: stamp_delta(record.published, returned)?,
                slices,
                rechecks,
                kernel_calls,
            });
            completed.recv_timeout(LIMIT).map_err(io::Error::other)?;
            while wake.consume()? {}
        }
        drop(go);
        worker
            .join()
            .map_err(|_| io::Error::other("publisher panicked"))??;
        Ok(result)
    }

    fn submit_stamp() -> io::Result<(u64, u64, libc::pid_t)> {
        let (send, receive) = mpsc::sync_channel(1);
        // Construct the task/channel before the start stamp. Only the production
        // submit call and dispatch precede the job's very first operation.
        let task = Box::new(move || {
            let end = ticks();
            let _ = send.send((end, tid()));
        });
        let start = ticks();
        pool::submit(task)?;
        let (end, id) = receive.recv_timeout(LIMIT).map_err(io::Error::other)?;
        Ok((start, end, id))
    }

    fn wait_quiescent(mut pending: impl FnMut()) -> io::Result<()> {
        let deadline = Instant::now() + LIMIT;
        loop {
            let (idle, _, residents) = pool::snapshot();
            if idle == residents {
                return Ok(());
            }
            pending();
            if Instant::now() >= deadline {
                return Err(io::Error::other("pool did not become quiescent"));
            }
            thread::sleep(REST);
        }
    }

    fn install_blockers(pending: impl FnMut()) -> io::Result<Vec<mpsc::SyncSender<()>>> {
        // A task's result send precedes its return to the pool. Settle every
        // preceding resident before counting the threads available to block.
        wait_quiescent(pending)?;
        let (initial_idle, initial_started, initial_residents) = pool::snapshot();
        assert_eq!(initial_idle, initial_residents);
        let mut blockers = Vec::new();
        let cap = pool::capacity();
        for _ in 0..cap {
            let (release, held) = mpsc::sync_channel::<()>(0);
            let (entered, ready) = mpsc::sync_channel(0);
            pool::submit(Box::new(move || {
                let _ = entered.send(());
                let _ = held.recv();
            }))?;
            ready.recv_timeout(LIMIT).map_err(io::Error::other)?;
            blockers.push(release);
        }
        // All jobs acknowledged entry and remain held. Exactly the missing
        // residents may have started: an overflow blocker would add a start
        // without increasing the resident count, and fail this assertion.
        assert_eq!(
            pool::snapshot(),
            (0, initial_started + cap - initial_residents, cap)
        );
        Ok(blockers)
    }

    fn pool_hop(samples: usize, fresh: bool, gap: Duration) -> io::Result<Vec<Sample>> {
        let blockers = if fresh {
            install_blockers(|| {})?
        } else {
            Vec::new()
        };
        let (_, _, resident) = submit_stamp()?;
        if !fresh {
            parked(resident)?;
        }
        let mut result = Vec::with_capacity(samples);
        for _ in 0..samples {
            // A stable resident id plus kernel futex state proves the reused arm
            // did not silently measure an overflow/new-thread path.
            if !fresh {
                parked(resident)?;
            }
            thread::sleep(gap);
            let (idle, started, _) = pool::snapshot();
            assert_eq!(idle, usize::from(!fresh), "wrong pool submission path");
            let (start, end, id) = submit_stamp()?;
            assert_eq!(pool::snapshot().1, started + usize::from(fresh));
            if !fresh && id != resident {
                return Err(io::Error::other("resident thread changed"));
            }
            result.push(Sample {
                ticks: stamp_delta(start, end)?,
                slices: 0,
                rechecks: 0,
                kernel_calls: 0,
            });
        }
        drop(blockers);
        Ok(result)
    }

    fn quantiles(mut values: Vec<u64>, hz: u64) -> [u64; 3] {
        values.sort_unstable();
        [500usize, 990, 999].map(|p| {
            let rank = (values.len() * p).div_ceil(1000).saturating_sub(1);
            (u128::from(values[rank]) * 1_000_000_000 / u128::from(hz)) as u64
        })
    }

    fn isolated(name: &str) -> bool {
        if std::env::var("OV_HOP_CONTRACT_CHILD").ok().as_deref() != Some(name) {
            let test = format!("tui::key_input::listener::hop_harness::tests::{name}");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture"])
                .env("OV_HOP_CONTRACT_CHILD", name)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return false;
        }
        true
    }

    #[test]
    fn blockers_wait_for_the_preceding_resident_to_park() {
        if !isolated("blockers_wait_for_the_preceding_resident_to_park") {
            return;
        }
        let (result, received) = mpsc::sync_channel(1);
        let (release_resident, hold_resident) = mpsc::sync_channel::<()>(0);
        pool::submit(Box::new(move || {
            let end = ticks();
            result.send(end).unwrap();
            // Deterministically stop at the preceding timestamp task's race:
            // its caller has the result, but the resident cannot park yet.
            hold_resident.recv_timeout(LIMIT).unwrap();
        }))
        .unwrap();
        received.recv_timeout(LIMIT).unwrap();
        assert_eq!(pool::snapshot(), (0, 1, 1));

        let (pending, observed) = mpsc::sync_channel(0);
        let (resume_setup, held_setup) = mpsc::sync_channel::<()>(0);
        let setup = thread::Builder::new()
            .name("ov-hop-blocker-test".into())
            .spawn(move || {
                let mut first = Some(pending);
                install_blockers(|| {
                    if let Some(pending) = first.take() {
                        pending.send(()).unwrap();
                        held_setup.recv_timeout(LIMIT).unwrap();
                    }
                })
            })
            .unwrap();
        // This acknowledgement comes from inside the failed quiescence check,
        // not a scheduler delay. No blocker may have been submitted yet.
        observed.recv_timeout(LIMIT).unwrap();
        assert_eq!(pool::snapshot(), (0, 1, 1));
        release_resident.send(()).unwrap();
        resume_setup.send(()).unwrap();
        let blockers = setup.join().unwrap().unwrap();
        let cap = pool::capacity();
        assert_eq!(blockers.len(), cap);
        assert_eq!(pool::snapshot(), (0, cap, cap));
        // The blocked jobs occupy residents, leaving the real submit path to
        // start an overflow thread for the next no-op timestamp task.
        submit_stamp().unwrap();
        assert_eq!(pool::snapshot(), (0, cap + 1, cap));
        drop(blockers);
        wait_quiescent(|| {}).unwrap();
    }

    #[test]
    fn hop_harness_contract() {
        if !isolated("hop_harness_contract") {
            return;
        }
        let mask = pool::current_mask().unwrap();
        let values = input_hop(8, None, mask.clone(), REST).unwrap();
        assert_eq!(values.len(), 8);
        assert!(values
            .iter()
            .all(|sample| sample.slices == 0 && sample.kernel_calls > 0));
        if let Some(hardware) = MonitoredWait::detect(Some(0)) {
            let values = input_hop(8, Some(hardware), mask, REST).unwrap();
            assert_eq!(values.len(), 8);
            assert!(values
                .iter()
                .all(|sample| sample.slices + sample.rechecks > 0 && sample.kernel_calls == 0));
        }
        assert_eq!(pool_hop(8, false, REST).unwrap().len(), 8);
        assert_eq!(pool_hop(8, true, REST).unwrap().len(), 8);
        assert_eq!(
            quantiles((1..=1000).collect(), 1_000_000_000),
            [500, 990, 999]
        );
        assert!(stamp_delta(2, 1).is_err());
    }

    fn sample_gap(value: Option<&str>) -> io::Result<Duration> {
        match value {
            None => Ok(REST),
            Some(value) => {
                let micros = value.parse::<u64>().map_err(io::Error::other)?;
                if micros > 1_000_000 {
                    return Err(io::Error::other("sample gap exceeds one second"));
                }
                Ok(Duration::from_micros(micros))
            }
        }
    }

    #[test]
    fn sample_gap_defaults_and_idle_spacing() {
        assert_eq!(sample_gap(None).unwrap(), REST);
        assert_eq!(
            sample_gap(Some("30000")).unwrap(),
            Duration::from_millis(30)
        );
        assert_eq!(sample_gap(Some("0")).unwrap(), Duration::ZERO);
        assert!(sample_gap(Some("-1")).is_err());
        assert!(sample_gap(Some("1000001")).is_err());
        assert!(sample_gap(Some("invalid")).is_err());
    }

    /// RDTSCP carries Linux's CPU identity in TSC_AUX, without a syscall.
    /// Capture both endpoints with the same instruction sequence.
    #[derive(Clone, Copy, serde::Serialize)]
    struct LocatedStamp {
        ticks: u64,
        aux: u32,
    }

    fn rdtscp_available() -> bool {
        // Check the extended leaf before reading its RDTSCP capability bit.
        std::arch::x86_64::__cpuid(0x8000_0000).eax >= 0x8000_0001
            && std::arch::x86_64::__cpuid(0x8000_0001).edx & (1 << 27) != 0
    }

    fn located_stamp() -> LocatedStamp {
        let mut aux = 0;
        // SAFETY: this diagnostic checks RDTSCP support before entering a loop.
        // LFENCE prevents subsequent work from preceding the timestamp.
        let value = unsafe {
            let value = std::arch::x86_64::__rdtscp(&mut aux);
            std::arch::x86_64::_mm_lfence();
            value
        };
        LocatedStamp { ticks: value, aux }
    }

    #[derive(serde::Serialize)]
    struct ClockAnchor {
        before: u64,
        ns: u64,
        after: u64,
    }

    fn clock_anchor() -> io::Result<ClockAnchor> {
        let before = ticks();
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: time is a writable timespec. All clock calls are outside
        // the measured interval; CLOCK_MONOTONIC matches perf --clockid mono.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let after = ticks();
        Ok(ClockAnchor {
            before,
            ns: time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64,
            after,
        })
    }

    #[derive(serde::Serialize)]
    struct PoolObservation {
        before: ClockAnchor,
        start: LocatedStamp,
        submitted: LocatedStamp,
        entry: LocatedStamp,
        after: ClockAnchor,
        worker: libc::pid_t,
    }

    fn pool_observations(samples: usize, gap: Duration) -> io::Result<Vec<PoolObservation>> {
        let (_, _, resident) = submit_stamp()?;
        let mut observations = Vec::with_capacity(samples);
        for _ in 0..samples {
            // Match C914: prove this resident is parked, then leave 30 ms
            // idle before taking the pool snapshot and submitting the task.
            parked(resident)?;
            thread::sleep(gap);
            let (idle, started, residents) = pool::snapshot();
            assert_eq!((idle, residents), (1, 1));
            let (send, receive) = mpsc::sync_channel(1);
            let task = Box::new(move || {
                let entry = located_stamp();
                // Identity lookup and result publication follow the end stamp.
                let _ = send.send((entry, tid()));
            });
            let before = clock_anchor()?;
            let start = located_stamp();
            pool::submit(task)?;
            let submitted = located_stamp();
            let (entry, worker) = receive.recv_timeout(LIMIT).map_err(io::Error::other)?;
            let after = clock_anchor()?;
            assert_eq!(worker, resident);
            assert_eq!(pool::snapshot().1, started);
            stamp_delta(start.ticks, entry.ticks)?;
            observations.push(PoolObservation {
                before,
                start,
                submitted,
                entry,
                after,
                worker,
            });
        }
        Ok(observations)
    }

    #[test]
    fn pool_observation_contract() {
        if !isolated("pool_observation_contract") {
            return;
        }
        assert!(rdtscp_available());
        let values = pool_observations(4, REST).unwrap();
        for value in values {
            assert!(value.before.before <= value.before.after);
            assert!(value.before.after <= value.start.ticks);
            assert!(value.start.ticks <= value.submitted.ticks);
            assert!(value.start.ticks <= value.entry.ticks);
            assert!(value.after.before >= value.entry.ticks);
            assert!(value.after.ns > value.before.ns);
            assert!(value.after.after >= value.after.before);
        }
    }

    #[test]
    #[ignore = "quiet-host timing; supervisor GO required"]
    fn pool_wake_profile() {
        assert!(rdtscp_available());
        let samples: usize = std::env::var("OV_HOP_SAMPLES")
            .unwrap_or_else(|_| "500".into())
            .parse()
            .unwrap();
        assert!((1..=100_000).contains(&samples));
        let gap = sample_gap(std::env::var("OV_HOP_GAP_US").ok().as_deref()).unwrap();
        let original = pool::current_mask().unwrap();
        let mask = |key| {
            std::env::var(key).ok().map_or_else(
                || original.clone(),
                |cpu| pool::single_cpu(cpu.parse().unwrap()),
            )
        };
        let caller = mask("OV_HOP_CALLER_CPU");
        let destination = mask("OV_HOP_DEST_CPU");
        let hz = tsc_hz().unwrap();
        pool::preserve_startup_affinity(destination, |message| panic!("{message}"));
        caller.apply().unwrap();
        let caller_tid = tid();
        let observations = pool_observations(samples, gap).unwrap();
        println!(
            "OV_POOL {}",
            serde_json::json!({
                "samples": samples, "gap_us": gap.as_micros(), "tsc_hz": hz,
                "caller": caller_tid, "observations": observations,
            })
        );
    }

    #[test]
    #[ignore = "quiet-host timing; supervisor GO required"]
    fn hop_profile() {
        // Each arm is a fresh process. Capture all diagnostic input before loops.
        let samples: usize = std::env::var("OV_HOP_SAMPLES")
            .unwrap_or_else(|_| "2000".into())
            .parse()
            .unwrap();
        assert!((500..=100_000).contains(&samples));
        let gap = sample_gap(std::env::var("OV_HOP_GAP_US").ok().as_deref()).unwrap();
        let original = pool::current_mask().unwrap();
        let mask = |key| {
            std::env::var(key).ok().map_or_else(
                || original.clone(),
                |cpu| pool::single_cpu(cpu.parse().unwrap()),
            )
        };
        let caller = mask("OV_HOP_CALLER_CPU");
        let destination = mask("OV_HOP_DEST_CPU");
        let hz = tsc_hz().unwrap();
        let hardware = MonitoredWait::detect(Some(0)).expect("production MWAITX unavailable; stop");
        pool::preserve_startup_affinity(destination.clone(), |message| panic!("{message}"));
        caller.apply().unwrap();
        for (name, values) in [
            (
                "monitored",
                input_hop(samples, Some(hardware), destination.clone(), gap).unwrap(),
            ),
            (
                "kernel",
                input_hop(samples, None, destination, gap).unwrap(),
            ),
            ("resident", pool_hop(samples, false, gap).unwrap()),
            ("thread_start", pool_hop(samples, true, gap).unwrap()),
        ] {
            let q = quantiles(values.iter().map(|sample| sample.ticks).collect(), hz);
            println!(
                "OV_HOP {}",
                serde_json::json!({"path": name, "samples": samples, "gap_us": gap.as_micros(), "tsc_hz": hz,
                "p50_ns": q[0], "p99_ns": q[1], "p999_ns": q[2], "observations": values})
            );
        }
    }
}
