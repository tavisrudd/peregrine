//! Buffer-wide fold authority; projections retain only window-local snapshots.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

pub(in crate::tui) struct SharedDocumentState {
    generation: AtomicU64,
    state: Mutex<FoldState>,
}
struct FoldState {
    folded: Folds,
    show_drawers: bool,
}
impl SharedDocumentState {
    pub(in crate::tui) fn new(folded: Folds, show_drawers: bool) -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            state: Mutex::new(FoldState {
                folded,
                show_drawers,
            }),
        })
    }

    pub(in crate::tui) fn contains_fold(&self, offset: usize) -> bool {
        self.state
            .lock()
            .expect("UI fold state is not poisoned")
            .folded
            .contains(&offset)
    }
}
impl App {
    pub(in crate::tui) fn position_witness(
        &self,
        buffer: buffer_store::BufferId,
        layout: window::FrameLayout,
    ) -> cell_map::Witness {
        cell_map::Witness {
            window: window::WindowRef {
                frame: layout.frame,
                window: layout.window,
            },
            buffer,
            snapshot: cell_map::Snapshot::Prepared(self.buffer.document.revision()),
            body: layout.rects.body,
            top: self.top,
            layout: self.view.position_layout(),
            folds: self.fold_generation,
            scope: self.narrowed_to,
        }
    }

    /// Publish actual fold edits, or refresh a stale projection before layout.
    /// Only changes relative to its last snapshot are merged in canonical coordinates.
    pub(in crate::tui) fn synchronize_buffer_state(&mut self) -> bool {
        let range = self.source_byte_base..self.source_byte_base.saturating_add(self.source.len());
        let edited = self.folded != self.fold_snapshot || self.show_drawers != self.drawer_snapshot;
        let generation = self.buffer.shared.generation.load(Ordering::Acquire);
        if !edited && generation == self.fold_generation && range == self.fold_range {
            return false;
        }
        let mut state = self
            .buffer
            .shared
            .state
            .lock()
            .expect("UI fold state is not poisoned");
        if edited {
            super::super::fold_state::merge_edits(
                &mut state.folded,
                &self.fold_snapshot,
                &self.folded,
                range.start,
            );
            if self.show_drawers != self.drawer_snapshot {
                state.folded.open_drawers();
                state.show_drawers = self.show_drawers;
            }
            self.buffer
                .shared
                .generation
                .fetch_add(1, Ordering::Release);
        }
        let folded = state.folded.window(range.clone());
        let changed = folded != self.folded || state.show_drawers != self.show_drawers;
        self.folded = folded;
        self.show_drawers = state.show_drawers;
        self.fold_snapshot = self.folded.clone();
        self.drawer_snapshot = self.show_drawers;
        self.fold_generation = self.buffer.shared.generation.load(Ordering::Acquire);
        self.fold_range = range;
        changed
    }

    pub(in crate::tui) fn refresh_buffer_state(&mut self) {
        if self.buffer.shared.generation.load(Ordering::Acquire) != self.fold_generation
            && self.synchronize_buffer_state()
        {
            self.reflow(self.width, self.height);
        }
    }

    pub(in crate::tui) fn attached_view(
        &self,
        width: usize,
        height: usize,
        range: Option<std::ops::Range<usize>>,
    ) -> App {
        let document = range.as_ref().map_or_else(
            || self.buffer.document.clone(),
            |range| self.buffer.document.section(range.clone()),
        );
        let mut view = Self::from_document_with_runtime(
            &document,
            &self.buffer.path,
            width,
            height,
            self.buffer.runtime.clone(),
        );
        if let Some(range) = range {
            view.source_byte_base = range.start;
            view.source_line_base = self.buffer.document[..range.start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count();
            view.total_source_lines = self.buffer.document.lines().count();
        }
        view.buffer.shared = self.buffer.shared.clone();
        view.buffer.marks = self.buffer.marks.clone();
        view.fold_generation = u64::MAX;
        view.synchronize_buffer_state();
        view.reflow(width, height);
        view
    }
}

impl App {
    pub(in crate::tui) fn reload_fold_snapshot(&self) -> (Folds, bool) {
        let state = self
            .buffer
            .shared
            .state
            .lock()
            .expect("UI fold state is not poisoned");
        (state.folded.clone(), state.show_drawers)
    }
}
