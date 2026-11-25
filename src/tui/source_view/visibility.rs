//! Buffer-owned source folds; each window caches its own visibility projection.
use super::*;
impl super::super::buffer::SharedFreshness for SourceView {
    fn shared_fresh(&self) -> bool {
        self.fold_generation == self.buffer.visibility.layout_generation()
    }
}
impl SourceView {
    /// Borrowed worker preparation may alter its local projection, but cannot
    /// publish buffer edits before successful UI placement and lease return.
    pub(in crate::tui) fn prepare_worker_view(&mut self) {
        self.buffer.marks.suspend_publication();
        self.publish_folds = false;
    }
    pub(in crate::tui) fn commit_worker_view(&mut self) {
        self.resume_origin = None;
        self.publish_folds = true;
        self.refresh_buffer_state();
        if self.adopt_buffer_folds() {
            self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
        }
    }
    pub(super) fn adopt_buffer_folds(&mut self) -> bool {
        let edited = self.folded != self.fold_snapshot;
        if !edited && self.buffer.visibility.layout_generation() == self.fold_generation {
            return false;
        }
        let (generation, folded, canonical, _, _) = self.buffer.visibility.synchronize(
            &self.fold_snapshot,
            &self.folded,
            0,
            self.publish_folds,
            None,
        );
        let changed = folded != self.folded;
        self.folded = folded;
        if edited || changed {
            self.fold_markers = fold_marker_lines(&self.buffer.outline, &self.folded);
        }
        self.fold_snapshot = if self.publish_folds {
            self.folded.clone()
        } else {
            canonical
        };
        self.fold_generation = generation;
        changed
    }
    pub(in crate::tui) fn refresh_buffer_state(&mut self) {
        if self.buffer.visibility.layout_generation() != self.fold_generation
            && self.adopt_buffer_folds()
        {
            self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
        }
    }
}
