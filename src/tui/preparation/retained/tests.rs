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
