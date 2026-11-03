//! Test-only count of outline parses over sources that hold a marker, so a
//! test can tell its own fixture's parses from those of tests running beside
//! it on other threads.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static PROBES: Mutex<Vec<(&'static [u8], Arc<AtomicUsize>)>> = Mutex::new(Vec::new());

/// Counts outline parses, on any thread, of sources containing its marker
/// until it is dropped.
pub(crate) struct ParseCount {
    count: Arc<AtomicUsize>,
}

impl ParseCount {
    pub(crate) fn new(marker: &'static str) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        PROBES
            .lock()
            .unwrap()
            .push((marker.as_bytes(), count.clone()));
        Self { count }
    }

    pub(crate) fn get(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }
}

impl Drop for ParseCount {
    fn drop(&mut self) {
        if let Ok(mut probes) = PROBES.lock() {
            probes.retain(|(_, count)| !Arc::ptr_eq(count, &self.count));
        }
    }
}

/// Record one outline parse of `source`.
pub(super) fn record(source: &[u8]) {
    let probes = PROBES.lock().unwrap();
    for (marker, count) in probes.iter() {
        if source.windows(marker.len()).any(|window| window == *marker) {
            count.fetch_add(1, Ordering::AcqRel);
        }
    }
}
