use super::*;
use crate::worker::WorkerJob;
use std::time::Instant;

type Cache = RetainedCache<usize, String>;

fn produce(width: usize) -> impl FnOnce() -> Result<String, String> {
    move || Ok(format!("rows at {width}"))
}

#[test]
fn retained_cache_is_bounded_and_hit_lookup_never_waits_or_allocates() {
    let cache = Cache::with_capacity(3);
    let permit = WorkerPermit::for_test();
    let first = cache.prepare(40, &permit, produce(40)).unwrap();
    let same = cache
        .prepare(40, &permit, || panic!("ready key prepared twice"))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(Arc::ptr_eq(&first, &cache.get(&40).unwrap()));
        }
        let _held = cache.entries.lock().unwrap();
        for _ in 0..1024 {
            assert!(cache.get(&40).is_none());
        }
    });
    assert_eq!(allocations, 0);
    for width in [41, 42, 43] {
        cache.prepare(width, &permit, produce(width)).unwrap();
    }
    assert!(cache.get(&40).is_none());
    assert_eq!(cache.len(), 3);
    let pair = RetainedCache::<usize, String>::with_capacity(2);
    for width in [100, 54, 100, 80] {
        pair.remember(width, Arc::new(format!("rows at {width}")));
    }
    assert_eq!(pair.len(), 2);
    assert!(
        pair.get(&54).is_none(),
        "retaining 100 again made it recent"
    );
    assert_eq!(pair.get(&100).unwrap().as_str(), "rows at 100");
    assert_eq!(pair.get(&80).unwrap().as_str(), "rows at 80");
}

#[test]
fn unrelated_keys_prepare_independently_and_failed_owner_releases_its_slot() {
    let cache = Cache::with_capacity(3);
    let permit = WorkerPermit::for_test();
    cache.prepare(40, &permit, produce(40)).unwrap();
    let slot = cache.entries.lock().unwrap()[0].1.clone();
    *slot.state.lock().unwrap() = SlotState::Preparing;
    let failed_owner = Preparation {
        cache: &**cache,
        slot: &slot,
        completed: false,
    };
    // Simulate one pending key while another width finishes. Neither the
    // cache-index mutex nor the pending slot mutex is held by its producer.
    cache.prepare(54, &permit, produce(54)).unwrap();
    assert!(cache.get(&40).is_none());
    assert!(cache.get(&54).is_some());
    drop(failed_owner);
    cache.prepare(40, &permit, produce(40)).unwrap();
    assert!(
        cache.get(&40).is_some(),
        "failure does not leave a permanent pending slot"
    );
    let failed = cache.prepare(60, &permit, || Err("cancelled".into()));
    assert_eq!(failed.unwrap_err(), "cancelled");
    cache.prepare(60, &permit, produce(60)).unwrap();
    assert!(cache.get(&60).is_some());
}

#[test]
fn full_inflight_cache_stays_bounded_and_worker_wait_obeys_deadline() {
    let cache = Cache::with_capacity(3);
    for width in [40, 41, 42] {
        cache
            .prepare(width, &WorkerPermit::for_test(), produce(width))
            .unwrap();
    }
    for (_, slot) in cache.entries.lock().unwrap().iter() {
        *slot.state.lock().unwrap() = SlotState::Preparing;
    }
    cache.remember(43, Arc::new("never retained".into()));
    assert_eq!(cache.len(), 3);
    let job_cache = cache.clone();
    let job = WorkerJob::spawn_with_deadline(
        "Projection capacity deadline",
        Duration::from_millis(30),
        move |permit| job_cache.prepare(54, permit, produce(54)).map(|_| ()),
    );
    let until = Instant::now() + Duration::from_secs(5);
    let result = loop {
        if let Some(result) = job.poll() {
            break result;
        }
        assert!(
            Instant::now() < until,
            "capacity wait failed to release at its deadline"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(result.unwrap_err(), "timed out");
    assert_eq!(cache.len(), 3);
    assert!(cache.get(&54).is_none());
}

/// Observe the shared wait boundary while the slot mutex still proves Preparing.
/// Taking it back after the signals fences the consumers' release into wait.
fn observe_waits<V: Send + Sync + 'static>(
    consumer: &ReservedConsumer<usize, V>,
    notified_only: bool,
) -> std::sync::mpsc::Receiver<std::thread::ThreadId> {
    let (send, receive) = std::sync::mpsc::channel();
    *consumer.slot.wait_observer.lock().unwrap() = Some((send, notified_only));
    receive
}

fn fence_waits<V: Send + Sync + 'static>(
    consumer: &ReservedConsumer<usize, V>,
    receive: &std::sync::mpsc::Receiver<std::thread::ThreadId>,
    count: usize,
) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut observed = std::collections::HashSet::new();
    while observed.len() < count {
        observed.insert(
            receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("consumers did not reach the wait boundary"),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(state) = consumer.slot.state.try_lock() {
            assert!(matches!(*state, SlotState::Preparing));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "consumer did not release the slot mutex"
        );
        std::thread::yield_now();
    }
}

fn start_reserved_wait<V: Send + Sync + 'static>(
    consumer: ReservedConsumer<usize, V>,
) -> (WorkerJob<()>, std::sync::mpsc::Receiver<Result<(), String>>) {
    let (send, receive) = std::sync::mpsc::channel();
    let job = WorkerJob::spawn("reserved test consumer", move |permit| {
        let outcome = consumer.wait(permit).map(|_| ());
        let _ = send.send(outcome);
        Ok(())
    });
    (job, receive)
}

fn completed(receive: &std::sync::mpsc::Receiver<Result<(), String>>) -> Result<(), String> {
    receive
        .recv_timeout(Duration::from_secs(3))
        .expect("reserved consumer did not finish")
}

#[test]
fn reserved_producer_survives_cancelled_consumer() {
    let cache = Cache::with_capacity(1);
    let (producer, consumer) = Cache::reserve(&cache, 40).unwrap();
    assert!(Cache::reserve(&cache, 41).is_none());
    assert!(cache.get(&40).is_none());
    // Cancellation uses the production timed wait; it does not notify slots.
    let entered = observe_waits(&consumer, false);
    let (cancelled, done) = start_reserved_wait(consumer.clone());
    fence_waits(&consumer, &entered, 1);
    cancelled.cancel();
    assert!(completed(&done).is_err());
    producer.finish(Ok("listed once".to_owned()));
    let (_ready, done) = start_reserved_wait(consumer);
    assert!(completed(&done).is_ok());
    assert_eq!(&*cache.get(&40).unwrap(), "listed once");
}

#[test]
fn reserved_failure_releases_all_waiters() {
    let cache = Cache::with_capacity(1);
    let (producer, consumer) = Cache::reserve(&cache, 40).unwrap();
    // Disable only the test's periodic wake, so omitted notification fails.
    let entered = observe_waits(&consumer, true);
    let (_first, first) = start_reserved_wait(consumer.clone());
    let (_second, second) = start_reserved_wait(consumer.clone());
    fence_waits(&consumer, &entered, 2);
    producer.finish(Err("listing failed".to_owned()));
    assert_eq!(completed(&first).unwrap_err(), "listing failed");
    assert_eq!(completed(&second).unwrap_err(), "listing failed");
    let (_failed, done) = start_reserved_wait(consumer);
    assert_eq!(completed(&done).unwrap_err(), "listing failed");
    let (retry, next) = Cache::reserve(&cache, 54).expect("failure releases capacity");
    retry.finish(Ok("next".into()));
    let (_ready, done) = start_reserved_wait(next);
    assert!(completed(&done).is_ok());
}

#[test]
fn reserved_dropped_producer_releases_waiter() {
    let other = Cache::with_capacity(1);
    let (producer, consumer) = Cache::reserve(&other, 54).unwrap();
    let entered = observe_waits(&consumer, true);
    let (_waiting, done) = start_reserved_wait(consumer.clone());
    fence_waits(&consumer, &entered, 1);
    drop(producer);
    assert_eq!(
        completed(&done).unwrap_err(),
        "Retained preparation stopped"
    );
}

#[test]
fn reserved_wait_retains_cache_until_worker_retirement() {
    struct Tracked(std::sync::mpsc::Sender<String>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            let name = std::thread::current().name().unwrap_or("").to_owned();
            let _ = self.0.send(name);
        }
    }
    let cache = RetainedCache::<usize, Tracked>::with_capacity(1);
    let (producer, consumer) = RetainedCache::reserve(&cache, 40).unwrap();
    let entered = observe_waits(&consumer, true);
    let (dropped, observed) = std::sync::mpsc::channel();
    let (_waiting, done) = start_reserved_wait(consumer.clone());
    fence_waits(&consumer, &entered, 1);
    drop(cache);
    drop(consumer);
    producer.finish(Ok(Tracked(dropped)));
    completed(&done).unwrap();
    let thread = observed
        .recv_timeout(Duration::from_secs(3))
        .expect("retired value was not dropped");
    assert!(thread.starts_with("pere-"), "retired on {thread:?}");
}
