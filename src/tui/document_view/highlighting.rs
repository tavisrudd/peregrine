//! Document-window syntax demand and the shared styling/preview capabilities.
//! Worker, runtime and companion lifetimes retain their existing owners.

use super::viewport_preview::ViewportPreview;
use super::App;
use crate::render::{CodeHighlightCache, RenderOutput};
use crate::tui::{buffer, window};

impl App {
    pub(in crate::tui) fn highlighted_code_line(&mut self, row: usize) -> Option<&str> {
        let index = self
            .view
            .code_blocks
            .partition_point(|block| block.start_row <= row)
            .checked_sub(1)?;
        let block = self.view.code_blocks[index];
        if row >= block.end_row {
            return None;
        }
        if self.highlighted_code[index].is_none() {
            self.highlighted_code[index] = Some(CodeHighlightCache::new(
                &self.source,
                block,
                window::render_width(self.rendered_width),
            ));
        }
        self.highlighted_code[index]
            .as_mut()?
            .line(&self.source, row - block.start_row)
    }

    pub(in crate::tui) fn poll_code_highlighting(&mut self) -> bool {
        let current = self
            .highlighted_code
            .iter_mut()
            .filter_map(Option::as_mut)
            .map(|cache| cache.poll())
            .fold(false, |changed, polled| changed | polled);
        let preview = self
            .viewport_preview
            .as_mut()
            .is_some_and(ViewportPreview::poll_code_highlighting);
        let search = self.poll_search_work();
        let changed = current || preview || search;
        if changed {
            self.paint_revision = self.paint_revision.wrapping_add(1);
        }
        changed
    }

    /// Drop highlighted code blocks and the whole-document render of a
    /// buffer the window left; drawing it again rebuilds what is on screen.
    pub(in crate::tui) fn release_code_highlighting(&mut self) {
        self.paint_revision = self.paint_revision.wrapping_add(1);
        self.highlighted_code
            .iter_mut()
            .for_each(|cache| *cache = None);
        if let Some(preview) = &mut self.viewport_preview {
            preview
                .highlighted_code
                .iter_mut()
                .for_each(|cache| *cache = None);
        }
        self.full_plain_lines = Vec::new();
        self.full_view = RenderOutput::default();
    }

    pub(in crate::tui) fn waiting_for_code_highlighting(&self) -> bool {
        self.highlighted_code
            .iter()
            .filter_map(Option::as_ref)
            .any(CodeHighlightCache::waiting)
            || self
                .viewport_preview
                .as_ref()
                .is_some_and(ViewportPreview::waiting_for_code_highlighting)
    }

    /// Start highlighting every code block with a row on screen and report
    /// whether any of them is still waiting for its worker.
    pub(in crate::tui) fn visible_code_waiting(&mut self) -> bool {
        if self.tree_only() && self.frame_layout().companion.is_none() {
            return false;
        }
        let viewport = self.viewport_height();
        if let Some(preview) = self.viewport_preview.as_mut() {
            let first = preview.top.max(0) as usize;
            let end = (preview.top + viewport as isize).max(0) as usize;
            return preview.visible_code_waiting(&self.source, first, end);
        }
        let first = self.frame_layout().content_top(self.top);
        let end = first.saturating_add(viewport).min(self.content_range().1);
        let mut index = self
            .view
            .code_blocks
            .partition_point(|block| block.end_row <= first);
        let mut waiting = false;
        while let Some(block) = self.view.code_blocks.get(index).copied() {
            if block.start_row >= end {
                break;
            }
            // The last row on screen: asking for it starts the worker.
            self.highlighted_code_line(block.end_row.min(end) - 1);
            waiting |= self.highlighted_code[index]
                .as_ref()
                .is_some_and(CodeHighlightCache::waiting);
            index += 1;
        }
        waiting
    }

    // Prepare a single nearby row only while the event queue is empty. The
    // viewport anchor invalidates the remaining work when scrolling changes
    // direction or jumps, so obsolete lookahead never delays input.
    pub(in crate::tui) fn prefetch_code_row(&mut self) -> bool {
        let ahead = self.viewport_height().saturating_mul(2);
        let behind = self.viewport_height() / 4;
        if self.picker_rows.is_some()
            || self.viewport_preview.is_some()
            || self.tree_only()
            || self.view.code_blocks.is_empty()
        {
            return false;
        }
        if self.prefetch_top != self.top {
            if self.prefetch_top != usize::MAX {
                self.prefetch_direction = if self.top < self.prefetch_top { -1 } else { 1 };
            }
            self.prefetch_top = self.top;
            self.prefetch_cursor = 0;
        }
        if self.prefetch_cursor >= ahead + behind {
            return false;
        }
        let index = self.prefetch_cursor;
        self.prefetch_cursor += 1;
        let forward = (index < ahead) == (self.prefetch_direction >= 0);
        let distance = if index < ahead { index } else { index - ahead };
        let row = if forward {
            self.top
                .saturating_add(self.viewport_height())
                .saturating_add(distance)
        } else {
            self.top.saturating_sub(distance + 1)
        };
        if row < self.content_range().1 {
            self.highlighted_code_line(row);
        }
        true
    }
}

impl buffer::InteractionReadiness for App {
    fn interaction_task_pending(&self) -> bool {
        if self.search_work_pending() {
            return true;
        }
        self.entries.as_ref().map_or_else(
            // The companion exposes one combined loading/styling fact; retain
            // that conservative boundary rather than guessing a load phase.
            || self.link_preview_waiting(),
            |entries| entries.interaction_task_pending(),
        )
    }
    fn interaction_pending(&self) -> bool {
        if let Some(entries) = self.entries.as_ref() {
            return entries.interaction_pending();
        }
        self.search_work_pending()
            || self.pending_view.is_some()
            || self.stage_start.is_some()
            || self.reflow_pending()
            || self.link_preview_waiting()
            || self.interaction_visible_code_pending()
    }
}

impl App {
    /// Inspect only already requested syntax belonging to rows currently visible.
    fn interaction_visible_code_pending(&self) -> bool {
        if self.tree_only() && self.frame_layout().companion.is_none() {
            return false;
        }
        let (blocks, caches, first, end) = if let Some(preview) = &self.viewport_preview {
            let first = preview.top.max(0) as usize;
            let end = (preview.top + self.viewport_height() as isize).max(0) as usize;
            (&preview.code_blocks, &preview.highlighted_code, first, end)
        } else {
            let first = self.frame_layout().content_top(self.top);
            let end = first
                .saturating_add(self.viewport_height())
                .min(self.content_range().1);
            (&self.view.code_blocks, &self.highlighted_code, first, end)
        };
        let start = blocks.partition_point(|block| block.end_row <= first);
        blocks[start..]
            .iter()
            .enumerate()
            .take_while(|(_, block)| block.start_row < end)
            .any(|(offset, _)| {
                caches
                    .get(start + offset)
                    .and_then(Option::as_ref)
                    .is_some_and(CodeHighlightCache::waiting)
            })
    }
}

impl buffer::StyledRows for App {
    fn visible_rows_styled(&mut self) -> bool {
        !self.visible_code_waiting()
            && !self
                .link_preview
                .as_ref()
                .is_some_and(|preview| preview.holding_frame())
    }
}

impl buffer::PreviewDemand for App {
    fn preview_runtime(&self) -> &crate::mode::runtime::Runtime {
        self.buffer.runtime()
    }
}

impl buffer::Highlighting for App {
    fn pause_highlighting(&mut self) {
        self.suspend_link_preview();
        self.release_code_highlighting();
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use crate::tui::buffer::InteractionReadiness;
    use std::path::Path;

    #[test]
    #[ignore = "pinned per-thread instruction comparison; run retained native tests"]
    fn c905_document_idle_pass_profile() {
        use std::hint::black_box;
        let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
        let mut app = App::new(&source, Path::new("idle.org"), 170, 48);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.visible_code_waiting() || app.waiting_for_code_highlighting() {
            app.poll_code_highlighting();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        crate::tui::preview::profile_idle_pass("document", || {
            black_box(app.visible_code_waiting());
            black_box(app.visible_code_waiting());
            black_box(app.poll_code_highlighting());
            black_box(app.waiting_for_code_highlighting());
        });
        let mut preview = ViewportPreview {
            lines: app.view.text.lines().map(str::to_owned).collect(),
            source_lines: app.view.source_lines.clone(),
            code_blocks: app.view.code_blocks.clone(),
            highlighted_code: std::iter::repeat_with(|| None)
                .take(app.view.code_blocks.len())
                .collect(),
            source_start: 0,
            source_end: source.len(),
            render_width: 170,
            cursor: 0,
            top: 0,
            wheel_scrolled: false,
        };
        while preview.visible_code_waiting(&source, 0, 48)
            || preview.waiting_for_code_highlighting()
        {
            preview.poll_code_highlighting();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        crate::tui::preview::profile_idle_pass("viewport", || {
            black_box(preview.visible_code_waiting(&source, 0, 48));
            black_box(preview.visible_code_waiting(&source, 0, 48));
            black_box(preview.poll_code_highlighting());
            black_box(preview.waiting_for_code_highlighting());
        });
    }

    #[test]
    fn document_interaction_waits_for_layout_without_allocating() {
        let mut app = App::new("* Heading\nbody\n", Path::new("readiness.org"), 100, 30);
        assert!(!app.interaction_pending());
        assert!(!app.interaction_task_pending());
        app.record_resize(54, 30);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(app.interaction_pending());
                assert!(!app.interaction_task_pending());
            }
        });
        assert_eq!(allocations, 0);
    }
}
