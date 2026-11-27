//! Buffer-wide fold authority; projections retain only window-local snapshots.
pub(in crate::tui) use super::super::fold_state::SharedFoldState as SharedDocumentState;
use super::*;

impl super::super::buffer::SharedFreshness for App {
    fn shared_fresh(&self) -> bool {
        self.fold_generation == self.buffer.shared_state().layout_generation()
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
        let generation = self.buffer.shared_state().layout_generation();
        if !edited && generation == self.fold_generation && range == self.fold_range {
            return false;
        }
        let drawers = (self.show_drawers != self.drawer_snapshot).then_some(self.show_drawers);
        let (generation, folded, _, show_drawers, fill_column) =
            self.buffer.shared_state().synchronize(
                &self.fold_snapshot,
                &self.folded,
                range.start,
                true,
                drawers,
            );
        let folded = folded.window(range.clone());
        let fill_column = fill_column.unwrap_or_else(|| self.buffer.document.fill_column());
        let filled = fill_column != self.paragraph_layout.fill_column();
        if filled {
            self.paragraph_layout = self.paragraph_layout.with_fill_column(fill_column);
            self.full_plain_lines.clear();
            self.viewport_preview = None;
        }
        let changed = folded != self.folded || show_drawers != self.show_drawers || filled;
        self.folded = folded;
        self.show_drawers = show_drawers;
        self.fold_snapshot = self.folded.clone();
        self.drawer_snapshot = self.show_drawers;
        self.fold_generation = generation;
        self.fold_range = range;
        changed
    }

    pub(in crate::tui) fn refresh_buffer_state(&mut self) {
        if self.buffer.shared_state().layout_generation() != self.fold_generation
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
    ) -> impl FnOnce(usize, usize, Option<std::ops::Range<usize>>) -> App + Send + 'static + use<>
    {
        let buffer = self.buffer.clone();
        let entries = self
            .entries
            .as_ref()
            .map(super::super::entry_view::EntryWindow::attached);
        let source_layout = self.source_layout;
        let load_context = self.load_context.clone();
        move |width, height, range| {
            let document = range.as_ref().map_or_else(
                || buffer.prepared_document().clone(),
                |range| buffer.prepared_document().section_prepared(range.clone()),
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
                view.source_line_base = buffer.prepared_document()[..buffer
                    .prepared_document()
                    .body_offset(range.start)
                    .expect("attached section starts in body")]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count();
                view.total_source_lines = buffer.prepared_document().lines().count();
            }
            view.entries = entries;
            view.configure_source_layout(source_layout);
            if let Some(context) = load_context {
                view.configure_registry(context);
            }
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
        let (_, folded, drawers, _) = self.buffer.shared_state().search_snapshot();
        (folded, drawers)
    }
}

impl super::super::buffer::WindowRestore for App {
    fn capture_return_window(&mut self) -> super::super::navigation::WindowPreparation {
        App::capture_return_window(self)
    }
}
