//! Checked installation of worker-prepared document window state.
//! Shared buffer authority survives replacement of the window projection.

use super::*;

impl App {
    /// Install a worker-prepared projection without rebuilding native searches.
    pub(in crate::tui) fn install_prepared_stage(mut self, previous: &mut App, baseline: Folds) {
        let hovered = previous.capture_link_hover();
        if self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
            && self.source_point() == previous.source_point()
            && (self.source_point().is_some() || self.cursor == previous.cursor)
        {
            self.cursor_visibility = previous.cursor_visibility.clone();
            self.visual_point = previous.visual_point.clone();
        }
        // Inspection metadata describes this exact prepared document, not its
        // window geometry or theme. A replacement document must not inherit it.
        if self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
        {
            self.action_preview_point = previous.action_preview_point.take();
            self.action_selection = previous.action_selection.take();
        }
        self.link_preview = previous.link_preview.take();
        self.configure_source_layout(previous.source_layout);
        self.link_preview_space = previous.link_preview_space;
        self.link_preview_covered = previous.link_preview_covered;
        self.link_preview_min_columns = previous.link_preview_min_columns;
        self.frame_id = previous.frame_id;
        self.window_id = previous.window_id;
        self.buffer.share_marks_from(&previous.buffer);
        self.buffer.carry_runtime_from(&previous.buffer);
        self.buffer.share_state_from(&previous.buffer);
        self.buffer.share_renders_from(&previous.buffer);
        self.fold_snapshot = baseline;
        self.drawer_snapshot = previous.show_drawers;
        self.fold_generation = u64::MAX;
        self.synchronize_buffer_state();
        // Unchanged companion rows keep their already-rendered cache. The
        // preparation identity and scalar policies establish the same outline;
        // snapshot identity establishes that its fold projection is still current.
        if self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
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
        // Landing geometry belongs to this preparation, not a reused line number.
        self.link_flash = self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
            .then(|| previous.link_flash.clone())
            .flatten();
        self.echo_message = previous.echo_message.clone();
        self.hovered_link = previous.hovered_link;
        self.hover_pointer = previous.hover_pointer;
        self.header.set_hover(previous.header.hover());
        self.recenter = previous.recenter;
        previous.carry_current_line(&mut self);
        if self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
        {
            self.entries = previous.entries.take();
            let layout = self.frame_layout();
            if let Some(entries) = self.entries.as_mut() {
                entries.fit(layout);
            }
        }
        self.restore_link_hover(hovered);
        // Prepared projections can own a whole buffer's rows and search
        // results. Retire the displaced projection away from input handling.
        std::mem::swap(previous, &mut self);
        drop(super::super::entry_view::Retired::new(self));
    }

    #[cfg(test)]
    pub(in crate::tui) fn adopt_stage(&mut self, next: App) {
        super::super::preparation::StageSlot::adopt_for_test(next, self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::buffer::LineLinks;
    use crate::tui::current_line::CurrentLine;

    fn hover_first(app: &mut App) {
        let hit = app.link_hits()[0].clone();
        let body = app.frame_layout().rects.body;
        assert!(app.mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: (body.x + hit.start) as u16,
            row: (body.y + hit.row - app.top) as u16,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.hovered_link.is_some());
    }

    #[test]
    fn cold_hover_survives_companion_reflow_and_worker_adoption() {
        let path = Path::new("hover-projection.org");
        let mut app = App::new(
            "* Root\nPoint stays here.\n[[file:target.org][Hover target]]\n",
            path,
            100,
            30,
        );
        let point = app.source_point().cloned();
        hover_first(&mut app);
        app.link_preview_space = window::LinkPreviewSpace::RightOrAbove;
        app.reflow(100, 30);
        assert!(app.frame_layout().link_preview.is_some());
        assert!(app.hovered_link.is_some());
        assert_eq!(app.preview_link(true).unwrap().target, "file:target.org");
        let stage = App::from_document_with_runtime(
            app.buffer.prepared_document(),
            path,
            100,
            30,
            app.buffer.runtime().clone(),
        );
        app.adopt_stage(stage);
        assert!(app.hovered_link.is_some());
        assert_eq!(app.preview_link(true).unwrap().target, "file:target.org");
        assert_eq!(app.source_point(), point.as_ref());
    }

    #[test]
    fn geometry_adoption_retains_live_preview_owner() {
        let path = Path::new("preview-geometry.org");
        let mut app = App::new("* Root\n", path, 100, 30);
        app.toggle_link_preview();
        app.poll_link_preview(false, std::time::Duration::ZERO);
        let owner = std::ptr::from_ref(app.link_preview.as_deref().unwrap());
        let stage = App::from_document_with_runtime(
            app.buffer.prepared_document(),
            path,
            54,
            30,
            app.buffer.runtime().clone(),
        );
        app.adopt_stage(stage);
        assert_eq!(
            std::ptr::from_ref(app.link_preview.as_deref().unwrap()),
            owner
        );
        assert!(app.frame_layout().link_preview.is_some());
    }

    #[test]
    fn hover_ends_when_rewrap_moves_the_source_link_off_the_pointer() {
        let mut app = App::new(
            "* Root\nPoint stays here.\nA sufficiently long prefix before [[file:target.org][Hover target]].\n",
            Path::new("hover-wrap.org"),
            100,
            30,
        );
        hover_first(&mut app);
        app.reflow(25, 30);
        assert!(!app.link_hits().is_empty());
        assert!(app.hovered_link.is_none());
        assert!(app.echo_message.is_none());
    }

    #[test]
    fn hover_ends_when_source_is_folded_or_replaced() {
        let source = "* Root\nPoint stays here.\n** Child\n[[file:target.org][Hover target]]\n";
        let path = Path::new("hover-fold.org");
        let mut app = App::new(source, path, 100, 30);
        hover_first(&mut app);
        app.folded.insert(app.outline[1].offset);
        app.reflow(100, 30);
        assert!(app.hovered_link.is_none());
        assert!(app.echo_message.is_none());

        let mut app = App::new(source, path, 100, 30);
        hover_first(&mut app);
        let witness = app.capture_link_hover();
        let mut replacement = App::new(source, path, 100, 30);
        replacement.hovered_link = app.hovered_link;
        replacement.hover_pointer = app.hover_pointer;
        replacement.echo_message = app.echo_message;
        replacement.restore_link_hover(witness);
        assert!(replacement.hovered_link.is_none());
        assert!(replacement.echo_message.is_none());
    }

    #[test]
    fn hover_revalidation_allocates_nothing() {
        let mut app = App::new(
            "* Root\n[[file:target.org][Hover target]]\n",
            Path::new("hover-allocation.org"),
            100,
            30,
        );
        hover_first(&mut app);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                let witness = app.capture_link_hover();
                app.restore_link_hover(witness);
            }
        });
        assert_eq!(allocations, 0);
        assert!(app.hovered_link.is_some());
    }

    #[test]
    fn layout_transfer_stage_observes_movement_before_draw() {
        let path = Path::new("transfer-highlight.org");
        let mut app = App::new("* Heading\nfirst\nsecond\nthird\n", path, 100, 30);
        assert!(app.current_line_frame().background().is_none());
        app.cursor += 1;
        let stage = App::from_document_with_runtime(
            app.buffer.prepared_document(),
            path,
            54,
            30,
            app.buffer.runtime().clone(),
        );
        app.adopt_stage(stage);
        assert!(app.current_line_frame().background().is_some());
    }
}
