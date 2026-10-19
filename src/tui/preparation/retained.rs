//! One bounded cache of immutable, width-keyed projections retained by a
//! buffer's interpretation: source literal projections and document renders.
//! Entries hold no window state; windows choose one by their own geometry.
//! The UI probes without waiting; only workers may wait for a preparation.
use crate::tui::entry_view::Retired;
use crate::worker::WorkerPermit;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

/// Retained projections of one buffer interpretation, at most `capacity`
/// keys. Every render input belongs in `K`; equal keys mean equal output.
pub(in crate::tui) struct RetainedCache<K, V> {
    entries: Mutex<VecDeque<(K, Arc<Slot<V>>)>>,
    changed: Condvar,
    capacity: usize,
}
struct Slot<V> {
    state: Mutex<SlotState<V>>,
    changed: Condvar,
}
enum SlotState<V> {
    Empty,
    Preparing,
    Ready(Arc<V>),
}
impl<V> Slot<V> {
    fn new(state: SlotState<V>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
        })
    }
}
/// Ownership of one in-flight key; dropping it unfinished frees the slot.
struct Preparation<'a, K, V> {
    cache: &'a RetainedCache<K, V>,
    slot: &'a Slot<V>,
    completed: bool,
}
impl<K, V> Drop for Preparation<'_, K, V> {
    fn drop(&mut self) {
        if !self.completed {
            *self
                .slot
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = SlotState::Empty;
            self.slot.changed.notify_all();
            self.cache.notify_capacity();
        }
    }
}
impl<K, V> RetainedCache<K, V> {
    fn notify_capacity(&self) {
        // Capacity waiters inspect slots while holding the index mutex. Notify
        // under that mutex so their release-and-wait cannot lose this change.
        let _index = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.changed.notify_all();
    }
}
impl<K: PartialEq + Send + 'static, V: Send + Sync + 'static> RetainedCache<K, V> {
    /// A cache owned by one interpretation; the last owner retires it, and
    /// every projection it still holds, on a worker.
    pub(in crate::tui) fn with_capacity(capacity: usize) -> Arc<Retired<Self>> {
        Arc::new(Retired::new(Self {
            entries: Mutex::new(VecDeque::with_capacity(capacity + 1)),
            changed: Condvar::new(),
            capacity: capacity.max(1),
        }))
    }

    /// The ready projection for `key`, without waiting or allocating: a
    /// contended or in-flight key reads as absent.
    pub(in crate::tui) fn get(&self, key: &K) -> Option<Arc<V>> {
        let slot = self
            .entries
            .try_lock()
            .ok()?
            .iter()
            .find(|(stored, _)| stored == key)
            .map(|(_, value)| value.clone())?;
        let state = slot.state.try_lock().ok()?;
        match &*state {
            SlotState::Ready(ready) => Some(ready.clone()),
            _ => None,
        }
    }

    /// The projection for `key`, produced by `produce` unless another worker
    /// already holds or is preparing it. Worker-only: it may wait for an
    /// equal key or for capacity, polling `permit` for cancellation.
    pub(in crate::tui) fn prepare(
        &self,
        key: K,
        permit: &WorkerPermit,
        produce: impl FnOnce() -> Result<V, String>,
    ) -> Result<Arc<V>, String> {
        let slot = loop {
            permit.check()?;
            let mut entries = self
                .entries
                .lock()
                .map_err(|_| "Retained projection cache poisoned")?;
            if let Some((_, slot)) = entries.iter().find(|(stored, _)| *stored == key) {
                let slot = slot.clone();
                let mut state = slot
                    .state
                    .lock()
                    .map_err(|_| "Retained projection slot poisoned")?;
                match &*state {
                    SlotState::Ready(ready) => return Ok(ready.clone()),
                    SlotState::Empty => {
                        *state = SlotState::Preparing;
                        drop(state);
                        break slot;
                    }
                    SlotState::Preparing => {
                        drop(state);
                        drop(entries);
                        let state = slot
                            .state
                            .lock()
                            .map_err(|_| "Retained projection slot poisoned")?;
                        // Check under the same mutex as publication to avoid a
                        // lost notification between observing and waiting.
                        if matches!(*state, SlotState::Preparing) {
                            drop(
                                slot.changed
                                    .wait_timeout(state, Duration::from_millis(5))
                                    .map_err(|_| "Retained projection wait poisoned")?,
                            );
                        }
                        continue;
                    }
                }
            }
            let replace = entries.iter().position(|(_, slot)| {
                !matches!(
                    *slot.state.lock().unwrap_or_else(|error| error.into_inner()),
                    SlotState::Preparing
                )
            });
            if entries.len() < self.capacity || replace.is_some() {
                let evicted = if entries.len() >= self.capacity {
                    entries.remove(replace.expect("available cache slot"))
                } else {
                    None
                };
                let slot = Slot::new(SlotState::Preparing);
                entries.push_back((key, slot.clone()));
                drop(entries);
                drop(evicted);
                break slot;
            }
            // In-flight slots are never evicted. Both the cache and outstanding
            // preparations stay bounded, and cancelled jobs leave this wait.
            drop(
                self.changed
                    .wait_timeout(entries, Duration::from_millis(5))
                    .map_err(|_| "Retained projection capacity wait poisoned")?,
            );
        };
        let mut ownership = Preparation {
            cache: self,
            slot: &slot,
            completed: false,
        };
        // No mutex is held while preparing. Only the identical key waits;
        // distinct keys run concurrently under their existing worker permits.
        let prepared = Arc::new(produce()?);
        permit.check()?;
        *slot
            .state
            .lock()
            .map_err(|_| "Retained projection slot poisoned")? = SlotState::Ready(prepared.clone());
        ownership.completed = true;
        slot.changed.notify_all();
        self.notify_capacity();
        Ok(prepared)
    }

    /// Retain a projection prepared outside [`Self::prepare`], evicting the
    /// least recently retained ready key at capacity; a key already held
    /// becomes the most recent. Never waits: a contended cache or one full of
    /// in-flight keys keeps its entries.
    pub(in crate::tui) fn remember(&self, key: K, ready: Arc<V>) {
        let Ok(mut entries) = self.entries.try_lock() else {
            return;
        };
        if let Some(held) = entries.iter().position(|(stored, _)| *stored == key) {
            if let Some(entry) = entries.remove(held) {
                entries.push_back(entry);
            }
            return;
        }
        let replace = entries.iter().position(|(_, slot)| {
            slot.state
                .try_lock()
                .ok()
                .is_some_and(|state| !matches!(*state, SlotState::Preparing))
        });
        if entries.len() >= self.capacity && replace.is_none() {
            return;
        }
        let evicted = if entries.len() >= self.capacity {
            entries.remove(replace.expect("available cache slot"))
        } else {
            None
        };
        entries.push_back((key, Slot::new(SlotState::Ready(ready))));
        drop(entries);
        drop(evicted);
    }

    #[cfg(test)]
    pub(in crate::tui) fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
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
}
