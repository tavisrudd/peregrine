//! Wall-time evidence for the gate, ignored by default: run each on a quiet
//! host, pinned to one core, with
//! `scripts/guarded-cargo test -p peregrine --lib --features ext --release ext::tests::evidence -- --ignored --nocapture --test-threads 1`.
//! They print figures; none asserts a time.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// The 10th, 50th and 90th percentile and the maximum, in microseconds.
fn spread(mut samples: Vec<f64>) -> String {
    samples.sort_by(f64::total_cmp);
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!(
        "n {} p10 {:.1} p50 {:.1} p90 {:.1} max {:.1} µs",
        samples.len(),
        at(0.1),
        at(0.5),
        at(0.9),
        samples[samples.len() - 1]
    )
}

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

#[test]
#[ignore = "measurement"]
fn evidence_deadline_and_cancellation_overshoot() {
    let (host, _reports, extension) = setup("demo");
    let mut deadline = Vec::new();
    for round in 0..50 {
        // Each deadline is a fault, so each round installs its own namespace
        // to stay clear of quarantine.
        let namespace: &'static str = Box::leak(format!("demo-{round}").into_boxed_str());
        let extension = install(&host, namespace);
        let host = Arc::clone(&host);
        let job =
            WorkerJob::spawn_with_deadline("Evidence", Duration::from_millis(20), move |permit| {
                let error = host
                    .call(
                        permit,
                        &extension,
                        "spin",
                        Policy::Permit,
                        |store, instance| {
                            instance
                                .get_typed_func::<(), ()>(&mut *store, "spin")?
                                .call(&mut *store, ())
                        },
                    )
                    .unwrap_err();
                let returned = Instant::now();
                assert_eq!(error.kind, ErrorKind::Deadline);
                Ok(returned.saturating_duration_since(permit.deadline().unwrap()))
            });
        deadline.push(micros(wait(&job)));
    }
    println!("deadline to return: {}", spread(deadline));

    let mut cancel = Vec::new();
    for _ in 0..50 {
        let returned = Arc::new(Mutex::new(None));
        let job = {
            let host = Arc::clone(&host);
            let extension = Arc::clone(&extension);
            let returned = Arc::clone(&returned);
            WorkerJob::spawn_with_deadline("Evidence", PATIENCE, move |permit| {
                let _ = host.call(
                    permit,
                    &extension,
                    "spin",
                    Policy::Permit,
                    |store, instance| {
                        instance
                            .get_typed_func::<(), ()>(&mut *store, "spin")?
                            .call(&mut *store, ())
                    },
                );
                *returned.lock().unwrap() = Some(Instant::now());
                Ok(())
            })
        };
        wait_until("in flight", || host.ticker().unwrap().in_flight() == 1);
        let cancelled = Instant::now();
        drop(job);
        wait_until("returned", || returned.lock().unwrap().is_some());
        let at = returned.lock().unwrap().unwrap();
        cancel.push(micros(at.saturating_duration_since(cancelled)));
    }
    println!("drop to return: {}", spread(cancel));
}

#[test]
#[ignore = "measurement"]
fn evidence_no_ticks_while_idle() {
    let (host, _reports) = Host::new(SMALL);
    for round in 0..10 {
        // Each deadline is a fault: a namespace per call stays clear of
        // quarantine, so every call runs to its deadline.
        let namespace: &'static str = Box::leak(format!("idle-{round}").into_boxed_str());
        let extension = install(&host, namespace);
        let _ = wait(&spawn_call(
            &host,
            &extension,
            "spin",
            Policy::Permit,
            Duration::from_millis(5),
        ));
    }
    wait_until("parked", || host.ticker().unwrap().parked());
    let before = host.ticker().unwrap().ticks();
    std::thread::sleep(Duration::from_secs(2));
    let after = host.ticker().unwrap().ticks();
    println!(
        "ticks during calls {before}; over a 2 s idle window {}",
        after - before
    );
}

#[test]
#[ignore = "measurement"]
fn evidence_warm_instantiate_and_call() {
    let (host, _reports, extension) = setup("demo");
    let samples = on_worker(move |permit| {
        let mut samples = Vec::with_capacity(2000);
        for round in 0..2200 {
            let start = Instant::now();
            let seven = host
                .call(
                    permit,
                    &extension,
                    "noop",
                    Policy::Permit,
                    |store, instance| {
                        let noop = instance.get_typed_func::<(), (u32,)>(&mut *store, "noop")?;
                        Ok(noop.call(&mut *store, ())?.0)
                    },
                )
                .unwrap();
            let took = start.elapsed();
            assert_eq!(seven, 7);
            if round >= 200 {
                samples.push(micros(took));
            }
        }
        Ok(samples)
    });
    println!(
        "warm instantiate and trivial call through Host::call: {}",
        spread(samples)
    );
}

/// The C1095 harness: a pinger thread stands in for the input listener and
/// sends its send time over a worker-to-UI channel every millisecond; this
/// thread records the receipt lag while a worker runs a runaway guest, a
/// native spin, or nothing.
fn ui_lag(host: &Arc<Host>, arm: &str, round: usize) -> String {
    let window = Duration::from_millis(1200);
    let job: Option<WorkerJob<()>> = match arm {
        "guest" => {
            // Each runaway call is a fault: a namespace per arm keeps every
            // guest arm clear of quarantine, so each one really spins.
            let namespace: &'static str = Box::leak(format!("lag-{round}").into_boxed_str());
            let extension = install(host, namespace);
            let host = Arc::clone(host);
            Some(WorkerJob::spawn_with_deadline(
                "Evidence guest",
                Duration::from_millis(1500),
                move |permit| {
                    let error = host
                        .call(permit, &extension, "spin", Policy::Permit, |s, i| {
                            i.get_typed_func::<(), ()>(&mut *s, "spin")?
                                .call(&mut *s, ())
                        })
                        .unwrap_err();
                    assert_eq!(error.kind, ErrorKind::Deadline, "the guest did not spin");
                    Ok(())
                },
            ))
        }
        "native" => Some(WorkerJob::spawn_with_deadline(
            "Evidence native",
            Duration::from_millis(1500),
            |permit| {
                let mut x = 1u64;
                while permit.check().is_ok() {
                    for _ in 0..10_000 {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                    }
                }
                std::hint::black_box(x);
                Ok(())
            },
        )),
        _ => None,
    };
    let (send, receive) = crate::worker::ui_channel::<Instant>(crate::wake::WORKER_RESULTS);
    let stop = Arc::new(AtomicBool::new(false));
    let pinger = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
                if send.publish(Instant::now()).is_err() {
                    break;
                }
            }
        })
    };
    let started = Instant::now();
    let mut lag = Vec::new();
    while started.elapsed() < window {
        if let Ok(sent) = receive.recv_timeout(Duration::from_millis(50)) {
            lag.push(micros(sent.elapsed()));
        }
    }
    stop.store(true, Ordering::Relaxed);
    pinger.join().unwrap();
    if let Some(job) = job {
        job.wait_result().unwrap();
    }
    spread(lag)
}

#[test]
#[ignore = "measurement"]
fn evidence_ui_lag_under_a_runaway_guest() {
    let (host, _reports) = Host::new(SMALL);
    for round in 0..6 {
        let arms = if round % 2 == 0 {
            ["guest", "native", "none"]
        } else {
            ["native", "guest", "none"]
        };
        for arm in arms {
            println!("round {round} {arm}: {}", ui_lag(&host, arm, round));
        }
    }
}
