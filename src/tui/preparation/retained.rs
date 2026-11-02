//! One bounded cache of immutable worker preparations, including width-keyed
//! projections and independently produced search-session listings.
//! Entries hold no window state. The UI never waits; workers may await a key.
use crate::tui::entry_view::Retired;
use crate::worker::WorkerPermit;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

/// Retained preparations, at most `capacity` keys. Every input belongs in
/// `K`; equal keys mean equal output.
pub(in crate::tui) struct RetainedCache<K, V> {
    entries: Mutex<VecDeque<(K, Arc<Slot<V>>)>>,
    changed: Condvar,
    capacity: usize,
}
#[cfg(test)]
type WaitObserver = (std::sync::mpsc::Sender<std::thread::ThreadId>, bool);
struct Slot<V> {
    state: Mutex<SlotState<V>>,
    changed: Condvar,
    #[cfg(test)]
    wait_observer: Mutex<Option<WaitObserver>>,
}
enum SlotState<V> {
    Empty,
    Preparing,
    Ready(Arc<V>),
    Failed(String),
}
impl<V> Slot<V> {
    fn new(state: SlotState<V>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
            #[cfg(test)]
            wait_observer: Mutex::new(None),
        })
    }
    fn wait<'a>(
        &self,
        state: std::sync::MutexGuard<'a, SlotState<V>>,
    ) -> Result<std::sync::MutexGuard<'a, SlotState<V>>, String> {
        #[cfg(test)]
        let observer = self.wait_observer.lock().unwrap().clone();
        #[cfg(test)]
        if let Some((observer, notified_only)) = observer {
            observer.send(std::thread::current().id()).unwrap();
            if notified_only {
                return self
                    .changed
                    .wait(state)
                    .map_err(|_| "Retained projection wait poisoned".to_owned());
            }
        }
        self.changed
            .wait_timeout(state, Duration::from_millis(5))
            .map(|(state, _)| state)
            .map_err(|_| "Retained projection wait poisoned".to_owned())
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
    fn release_failed(&self, slot: &Arc<Slot<V>>) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let removed = entries
            .iter()
            .position(|(_, held)| Arc::ptr_eq(held, slot))
            .and_then(|position| entries.remove(position));
        self.changed.notify_all();
        drop(entries);
        drop(removed);
    }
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
                    SlotState::Failed(error) => return Err(error.clone()),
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
                            drop(slot.wait(state)?);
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

    /// Reserve a fresh slot before starting an independently owned producer.
    /// Unlike `prepare`, this never evicts and never waits; callers reserve
    /// before exposing the consumer. Both handles retain the cache until they
    /// leave, so its last drop still retires values on a worker.
    pub(in crate::tui) fn reserve(
        cache: &Arc<Retired<Self>>,
        key: K,
    ) -> Option<(ReservedProducer<K, V>, ReservedConsumer<K, V>)> {
        let mut entries = cache.entries.try_lock().ok()?;
        if entries.len() >= cache.capacity || entries.iter().any(|(stored, _)| *stored == key) {
            return None;
        }
        let slot = Slot::new(SlotState::Preparing);
        entries.push_back((key, slot.clone()));
        // A failed reservation leaves the index, but its last waiter can
        // outlive the cache. Retire that final slot and error off-thread too.
        let slot = Arc::new(Retired::new(slot));
        Some((
            ReservedProducer {
                slot: slot.clone(),
                cache: cache.clone(),
                completed: false,
            },
            ReservedConsumer {
                slot,
                cache: cache.clone(),
            },
        ))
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

/// A reserved producer is independent of any consumer's cancellation.
pub(in crate::tui) struct ReservedProducer<K: Send + 'static, V: Send + Sync + 'static> {
    slot: Arc<Retired<Arc<Slot<V>>>>,
    cache: Arc<Retired<RetainedCache<K, V>>>,
    completed: bool,
}

impl<K: Send + 'static, V: Send + Sync + 'static> ReservedProducer<K, V> {
    pub(in crate::tui) fn finish(mut self, result: Result<V, String>) {
        let mut state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let failed = result.is_err();
        *state = match result {
            Ok(value) => SlotState::Ready(Arc::new(value)),
            Err(error) => SlotState::Failed(error),
        };
        self.completed = true;
        drop(state);
        self.slot.changed.notify_all();
        if failed {
            self.cache.release_failed(&self.slot);
        } else {
            self.cache.notify_capacity();
        }
    }
}

impl<K: Send + 'static, V: Send + Sync + 'static> Drop for ReservedProducer<K, V> {
    fn drop(&mut self) {
        if !self.completed {
            *self
                .slot
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner()) =
                SlotState::Failed("Retained preparation stopped".to_owned());
            self.slot.changed.notify_all();
            self.cache.release_failed(&self.slot);
        }
    }
}

/// Consumers wait for the reserved producer but never acquire its slot.
pub(in crate::tui) struct ReservedConsumer<K: Send + 'static, V: Send + Sync + 'static> {
    slot: Arc<Retired<Arc<Slot<V>>>>,
    cache: Arc<Retired<RetainedCache<K, V>>>,
}

impl<K: Send + 'static, V: Send + Sync + 'static> Clone for ReservedConsumer<K, V> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
            cache: self.cache.clone(),
        }
    }
}

impl<K: Send + 'static, V: Send + Sync + 'static> ReservedConsumer<K, V> {
    pub(in crate::tui) fn wait(&self, permit: &WorkerPermit) -> Result<Arc<V>, String> {
        let mut state = self
            .slot
            .state
            .lock()
            .map_err(|_| "Retained projection slot poisoned")?;
        loop {
            permit.check()?;
            match &*state {
                SlotState::Ready(value) => return Ok(value.clone()),
                SlotState::Failed(error) => return Err(error.clone()),
                SlotState::Empty => return Err("Reserved preparation unavailable".to_owned()),
                SlotState::Preparing => {
                    state = self.slot.wait(state)?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
