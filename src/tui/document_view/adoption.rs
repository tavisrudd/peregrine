//! Checked installation of worker-prepared document window state.
//! Shared buffer authority survives replacement of the window projection.

use super::*;

impl App {
    /// Install a worker-prepared projection without rebuilding native searches.
    pub(in crate::tui) fn install_prepared_stage(mut self, previous: &mut App, baseline: Folds) {
        if self
            .buffer
            .document
            .shares_prepared(&previous.buffer.document)
        {
            self.cursor_visibility = previous.cursor_visibility.clone();
            self.visual_point = previous.visual_point.clone();
        }
        self.link_preview = previous.link_preview.take();
        self.link_preview_space = previous.link_preview_space;
        self.link_preview_covered = previous.link_preview_covered;
        self.link_preview_min_columns = previous.link_preview_min_columns;
        self.frame_id = previous.frame_id;
        self.window_id = previous.window_id;
        self.buffer.marks = previous.buffer.marks.clone();
        self.buffer.runtime = previous.buffer.runtime.clone();
        self.buffer.shared = previous.buffer.shared.clone();
        self.fold_snapshot = baseline;
        self.drawer_snapshot = previous.show_drawers;
        self.fold_generation = u64::MAX;
        self.synchronize_buffer_state();
        // Unchanged companion rows keep their already-rendered cache. The
        // preparation identity and scalar policies establish the same outline;
        // snapshot identity establishes that its fold projection is still current.
        if self
            .buffer
            .document
            .shares_prepared(&previous.buffer.document)
            && self.source_byte_base == previous.source_byte_base
            && self.source.len() == previous.source.len()
            && self.show_drawers == previous.show_drawers
            && self
                .frame_layout()
                .companion
                .map_or(self.frame_layout().rects.body.width, |tree| tree.body.width)
                == previous
                    .frame_layout()
                    .companion
                    .map_or(previous.frame_layout().rects.body.width, |tree| {
                        tree.body.width
                    })
            && self.paragraph_layout.headings() == previous.paragraph_layout.headings()
            && self.theme_generation == previous.theme_generation
        {
            if let (Some(old), Some(next)) =
                (previous.tree_cache.as_mut(), self.tree_cache.as_mut())
            {
                if old.folded.same_snapshot(&previous.folded) {
                    next.lines = std::mem::take(&mut old.lines);
                    self.outline_generation = previous.outline_generation;
                    next.generation = previous.outline_generation;
                }
            }
        }
        self.link_landing = previous.link_landing.clone();
        self.link_flash = previous.link_flash.clone();
        self.echo_message = previous.echo_message.clone();
        self.header.set_hover(previous.header.hover());
        self.recenter = previous.recenter;
        previous.carry_current_line(&mut self);
        if self
            .buffer
            .document
            .shares_prepared(&previous.buffer.document)
        {
            self.entries = previous.entries.take();
            let layout = self.frame_layout();
            if let Some(entries) = self.entries.as_mut() {
                entries.fit(layout);
            }
        }
        *previous = self;
    }

    #[cfg(test)]
    pub(in crate::tui) fn adopt_stage(&mut self, next: App) {
        super::super::preparation::StageSlot::adopt_for_test(next, self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::current_line::CurrentLine;

    #[test]
    fn layout_transfer_stage_observes_movement_before_draw() {
        let path = Path::new("transfer-highlight.org");
        let mut app = App::new("* Heading\nfirst\nsecond\nthird\n", path, 100, 30);
        assert!(app.current_line_frame().background().is_none());
        app.cursor += 1;
        let stage = App::from_document_with_runtime(
            &app.buffer.document,
            path,
            54,
            30,
            app.buffer.runtime.clone(),
        );
        app.adopt_stage(stage);
        assert!(app.current_line_frame().background().is_some());
    }
}
