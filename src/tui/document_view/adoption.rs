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
        previous.carry_window_settings(&mut self);
        self.adopt_window_authorities(&previous.buffer, baseline, previous.show_drawers);
        // Outline identity belongs to the prepared source range and drawer
        // policy, independently of whether companion rows can be reused.
        let same_outline = self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
            && self.source_byte_base == previous.source_byte_base
            && self.source.len() == previous.source.len()
            && self.show_drawers == previous.show_drawers;
        if same_outline {
            self.outline_generation = previous.outline_generation;
            if let Some(tree) = self.tree_cache.as_mut() {
                tree.generation = self.outline_generation;
            }
        }
        // Geometry and styling additionally constrain companion cache reuse.
        if same_outline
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
                    next.transfer_links_from(old);
                    // Keep worker-prepared labels when the old cache is empty;
                    // otherwise retire the worker cache with the displaced view.
                    if next.transfer_labels_from(old) {
                        self.outline = previous.outline.clone();
                    }
                }
            }
        }
        // A compatible prepared stage has complete matches. If the displayed
        // query was still pending, finish the same selection as label delivery.
        if previous
            .tree_cache
            .as_ref()
            .is_some_and(|tree| tree.state.search.is_some() && tree.state.search_pending())
        {
            self.publish_tree_search(true, true);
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
        if self
            .buffer
            .prepared_document()
            .shares_prepared(previous.buffer.prepared_document())
            && previous
                .header
                .hovered_link(&previous.buffer.prepared_document().revision())
                .is_some()
        {
            std::mem::swap(&mut self.header, &mut previous.header);
        } else {
            self.header.set_hover(previous.header.hover());
        }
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
mod tests;
