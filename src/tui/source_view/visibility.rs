//! Buffer-owned source folds; each window caches its own visibility projection.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};
pub(super) struct SourceVisibility {
    generation: AtomicU64,
    folded: Mutex<HashSet<usize>>,
}
impl SourceVisibility {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            folded: Mutex::new(HashSet::new()),
        })
    }
}
impl SourceView {
    /// Borrowed worker preparation may alter its local projection, but cannot
    /// publish buffer edits before successful UI placement and lease return.
    pub(in crate::tui) fn prepare_worker_view(&mut self) {
        self.publish_folds = false;
    }
    pub(in crate::tui) fn commit_worker_view(&mut self) {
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
            let mut prepared = folded.clone();
            super::super::fold_state::merge_edits(
                &mut prepared,
                &self.fold_snapshot,
                &self.folded,
                0,
            );
            let changed = prepared != self.folded;
            self.folded = prepared;
            self.fold_snapshot.clone_from(&folded);
            self.fold_generation = generation;
            return changed;
        }
        if edited {
            super::super::fold_state::merge_edits(
                &mut *folded,
                &self.fold_snapshot,
                &self.folded,
                0,
            );
            self.buffer
                .visibility
                .generation
                .fetch_add(1, Ordering::Release);
        }
        let changed = *folded != self.folded;
        self.folded.clone_from(&folded);
        self.fold_snapshot.clone_from(&folded);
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
