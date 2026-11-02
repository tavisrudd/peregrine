//! Buffer-owned source folds; each window caches its own visibility projection.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

impl super::super::buffer::SharedFreshness for SourceView {
    fn shared_fresh(&self) -> bool {
        self.fold_generation == self.buffer.visibility.version()
    }
}
impl super::super::buffer::AcceptedImage for SourceView {}

pub(super) struct SourceVisibility {
    generation: AtomicU64,
    folded: Mutex<Arc<HashSet<usize>>>,
}
impl SourceVisibility {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            folded: Mutex::new(Arc::new(HashSet::new())),
        })
    }
    pub(super) fn version(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub(super) fn snapshot(&self, permit: &WorkerPermit) -> Result<(u64, HashSet<usize>), String> {
        permit.check()?;
        let (generation, folded) = {
            let folded = self.folded.lock().expect("source folds are not poisoned");
            (self.version(), Arc::clone(&folded))
        };
        let result = (generation, folded.as_ref().clone());
        permit.check()?;
        Ok(result)
    }
    pub(super) fn install(
        &self,
        expected: u64,
        proposed: &Arc<HashSet<usize>>,
    ) -> Option<(u64, Arc<HashSet<usize>>)> {
        let mut folded = self.folded.lock().expect("source folds are not poisoned");
        if self.version() != expected {
            return None;
        }
        let previous = std::mem::replace(&mut *folded, Arc::clone(proposed));
        let generation = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        Some((generation, previous))
    }
}
impl SourceView {
    /// Borrowed worker preparation may alter its local projection, but cannot
    /// publish buffer edits before successful UI placement and lease return.
    pub(in crate::tui) fn prepare_worker_view(&mut self) {
        self.publish_folds = false;
    }
    pub(in crate::tui) fn commit_worker_view(&mut self) {
        self.resume_origin = None;
        self.publish_folds = true;
        self.refresh_buffer_state();
        if self.synchronize_folds() {
            self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
        }
    }
    pub(super) fn synchronize_folds(&mut self) -> bool {
        let edited = self.folded != self.fold_snapshot;
        let generation = self.buffer.visibility.generation.load(Ordering::Acquire);
        if !edited && generation == self.fold_generation {
            return false;
        }
        let mut folded = self
            .buffer
            .visibility
            .folded
            .lock()
            .expect("source folds are not poisoned");
        if !self.publish_folds {
            let mut prepared = folded.as_ref().clone();
            super::super::fold_state::merge_edits(
                &mut prepared,
                &self.fold_snapshot,
                &self.folded,
                0,
            );
            let changed = prepared != self.folded;
            self.folded = prepared;
            self.fold_snapshot.clone_from(folded.as_ref());
            self.fold_generation = generation;
            return changed;
        }
        if edited {
            super::super::fold_state::merge_edits(
                Arc::make_mut(&mut folded),
                &self.fold_snapshot,
                &self.folded,
                0,
            );
            self.buffer
                .visibility
                .generation
                .fetch_add(1, Ordering::Release);
        }
        let changed = **folded != self.folded;
        self.folded.clone_from(folded.as_ref());
        self.fold_snapshot.clone_from(folded.as_ref());
        self.fold_generation = self.buffer.visibility.generation.load(Ordering::Acquire);
        changed
    }
    pub(in crate::tui) fn refresh_buffer_state(&mut self) {
        if self.buffer.visibility.generation.load(Ordering::Acquire) != self.fold_generation
            && self.synchronize_folds()
        {
            self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
        }
    }
}
