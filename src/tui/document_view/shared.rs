//! Buffer-wide fold authority; projections retain only window-local snapshots.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

impl super::super::buffer::SharedFreshness for App {
    fn shared_fresh(&self) -> bool {
        self.fold_generation == self.buffer.shared_state().layout_generation()
    }
}

impl super::super::buffer::AcceptedImage for App {
    fn accepted_image(&self, facts: super::super::buffer::AcceptedImageFacts) -> Option<bool> {
        self.entries.as_ref().map(|entries| {
            facts.runtime.is_some_and(|runtime| {
                super::super::entry_pointer::current_window(
                    entries,
                    runtime,
                    facts.layout,
                    facts.serial,
                )
            })
        })
    }
}

pub(in crate::tui) struct SharedDocumentState {
    generation: AtomicU64,
    state: Mutex<FoldState>,
}
struct FoldState {
    folded: Folds,
    show_drawers: bool,
    /// The buffer's own fill column; `None` keeps its mode's default. Every
    /// window of the buffer reflows to it when next fitted.
    fill_column: Option<usize>,
}
impl SharedDocumentState {
    pub(in crate::tui) fn new(folded: Folds, show_drawers: bool) -> Arc<Self> {
        Self::with_fill_column(folded, show_drawers, None)
    }

    pub(in crate::tui) fn with_fill_column(
        folded: Folds,
        show_drawers: bool,
        fill_column: Option<usize>,
    ) -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            state: Mutex::new(FoldState {
                folded,
                show_drawers,
                fill_column,
            }),
        })
    }

    /// Cheap immutable input capture; section projection and edit merging run on workers.
    pub(in crate::tui) fn search_snapshot(&self) -> (u64, Folds, bool, Option<usize>) {
        let state = self.state.lock().expect("UI fold state is not poisoned");
        (
            self.layout_generation(),
            state.folded.clone(),
            state.show_drawers,
            state.fill_column,
        )
    }

    /// Explicit fold, drawer and fill changes, independent of projection geometry.
    pub(in crate::tui) fn layout_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The buffer's fill column override, if it has one.
    pub(in crate::tui) fn fill_column(&self) -> Option<usize> {
        self.state
            .lock()
            .expect("UI fold state is not poisoned")
            .fill_column
    }

    /// Sets or clears the buffer's fill column override. Windows pick it up
    /// through the generation, as they do a fold edit.
    pub(in crate::tui) fn set_fill_column(&self, fill_column: Option<usize>) {
        let mut state = self.state.lock().expect("UI fold state is not poisoned");
        if state.fill_column != fill_column {
            state.fill_column = fill_column;
            self.generation.fetch_add(1, Ordering::Release);
        }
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
        self.paint_witness(Some(buffer), layout)
            .proven()
            .expect("buffer supplied")
    }

    pub(in crate::tui) fn paint_witness(
        &self,
        buffer: Option<buffer_store::BufferId>,
        layout: window::FrameLayout,
    ) -> cell_map::PaintWitness {
        cell_map::PaintWitness {
            window: window::WindowRef {
                frame: layout.frame,
                window: layout.window,
            },
            buffer,
            snapshot: cell_map::Snapshot::Prepared(self.buffer.prepared_document().revision()),
            body: layout.rects.body,
            top: layout.content_top(self.top),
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
        let generation = self
            .buffer
            .shared_state()
            .generation
            .load(Ordering::Acquire);
        if !edited && generation == self.fold_generation && range == self.fold_range {
            return false;
        }
        let mut state = self
            .buffer
            .shared_state()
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
                .shared_state()
                .generation
                .fetch_add(1, Ordering::Release);
        }
        let folded = state.folded.window(range.clone());
        let fill_column = state.fill_column.unwrap_or_else(|| {
            crate::render::ParagraphLayout::default_fill_column(self.buffer.major_mode())
        });
        let filled = fill_column != self.paragraph_layout.fill_column();
        if filled {
            self.paragraph_layout = self.paragraph_layout.with_fill_column(fill_column);
            self.full_plain_lines.clear();
            self.viewport_preview = None;
        }
        let changed = folded != self.folded || state.show_drawers != self.show_drawers || filled;
        self.folded = folded;
        self.show_drawers = state.show_drawers;
        self.fold_snapshot = self.folded.clone();
        self.drawer_snapshot = self.show_drawers;
        self.fold_generation = self
            .buffer
            .shared_state()
            .generation
            .load(Ordering::Acquire);
        self.fold_range = range;
        changed
    }

    pub(in crate::tui) fn refresh_buffer_state(&mut self) {
        if self
            .buffer
            .shared_state()
            .generation
            .load(Ordering::Acquire)
            != self.fold_generation
            && self.synchronize_buffer_state()
        {
            self.reflow(self.width, self.height);
        }
    }

    /// Reuse the geometry restoration adapter without publishing fold edits early.
    pub(in crate::tui) fn capture_return_window(
        &mut self,
    ) -> super::super::navigation::WindowPreparation {
        let state = reload::State::capture_geometry(self);
        let parent = self.buffer.clone();
        let drawers = self.show_drawers;
        let create = self.capture_attached_view();
        Box::new(move |width, height, reference, mark, permit| {
            permit.check()?;
            let mut app = create(width, height, None);
            let baseline = state.prepare_geometry(&mut app, None, permit)?;
            super::super::buffer::LandOnMark::restore_on_mark(&mut app, &mark);
            app.frame_id = reference.frame;
            app.window_id = reference.window;
            let source = app.buffer.prepared_document().clone();
            Ok(super::super::navigation::PreparedBuffer {
                view: super::super::navigation::Buffer::Document(Box::new(
                    super::super::navigation::DocumentBuffer::new(app, source),
                )),
                publish: Some(Arc::new(move |view| {
                    if let super::super::navigation::Buffer::Document(document) = view {
                        document
                            .app
                            .adopt_window_authorities(&parent, baseline.clone(), drawers);
                    }
                })),
            })
        })
    }

    pub(super) fn adopt_window_authorities(
        &mut self,
        parent: &DocumentInterpretation,
        baseline: Folds,
        drawers: bool,
    ) {
        self.buffer.share_marks_from(parent);
        self.buffer.carry_runtime_from(parent);
        self.buffer.share_state_from(parent);
        self.buffer.share_renders_from(parent);
        self.fold_snapshot = baseline;
        self.drawer_snapshot = drawers;
        self.fold_generation = u64::MAX;
        self.synchronize_buffer_state();
    }

    pub(in crate::tui) fn attached_view(
        &self,
        width: usize,
        height: usize,
        range: Option<std::ops::Range<usize>>,
    ) -> App {
        self.capture_attached_view()(width, height, range)
    }

    /// Capture shared interpretation facts; constructing rows can run on a worker.
    pub(in crate::tui) fn capture_attached_view(
        &self,
    ) -> impl FnOnce(usize, usize, Option<std::ops::Range<usize>>) -> App + Send + 'static {
        let buffer = self.buffer.clone();
        let entries = self
            .entries
            .as_ref()
            .map(super::super::entry_view::EntryWindow::attached);
        let source_layout = self.source_layout;
        move |width, height, range| {
            let document = range.as_ref().map_or_else(
                || buffer.prepared_document().clone(),
                |range| buffer.prepared_document().section(range.clone()),
            );
            let mut view = Self::from_document_with_runtime(
                &document,
                buffer.path(),
                width,
                height,
                buffer.runtime().clone(),
            );
            if let Some(range) = range {
                view.source_byte_base = range.start;
                view.source_line_base = buffer.prepared_document()[..range.start]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count();
                view.total_source_lines = buffer.prepared_document().lines().count();
            }
            view.entries = entries;
            view.configure_source_layout(source_layout);
            view.buffer.share_state_from(&buffer);
            view.buffer.share_marks_from(&buffer);
            view.buffer.share_renders_from(&buffer);
            view.fold_generation = u64::MAX;
            view.synchronize_buffer_state();
            view.reflow(width, height);
            view
        }
    }
}

impl App {
    pub(in crate::tui) fn reload_fold_snapshot(&self) -> (Folds, bool) {
        let state = self
            .buffer
            .shared_state()
            .state
            .lock()
            .expect("UI fold state is not poisoned");
        (state.folded.clone(), state.show_drawers)
    }
}

impl super::super::buffer::WindowRestore for App {
    fn capture_return_window(&mut self) -> super::super::navigation::WindowPreparation {
        App::capture_return_window(self)
    }
}
