//! One readiness answer for an unchanged source viewport and cache generation.
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    pub top: usize,
    pub height: usize,
    pub first: usize,
    pub end: usize,
    pub geometry_ready: bool,
    pub tree_without_contents: bool,
}

#[derive(Default)]
pub(super) struct ViewportReadiness {
    generation: u64,
    entry: Cell<Option<(u64, Key, bool)>>,
    #[cfg(test)]
    pub(super) computations: Cell<usize>,
}

impl ViewportReadiness {
    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entry.set(None);
    }

    pub(super) fn get(&self, key: Key, compute: impl FnOnce() -> bool) -> bool {
        if let Some((generation, cached, ready)) = self.entry.get() {
            if generation == self.generation && key == cached {
                return ready;
            }
        }
        #[cfg(test)]
        self.computations.set(self.computations.get() + 1);
        let ready = compute();
        self.entry.set(Some((self.generation, key, ready)));
        ready
    }
}
