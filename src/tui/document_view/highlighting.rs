//! Document-window syntax demand and the shared styling/preview capabilities.
//! Worker, runtime and companion lifetimes retain their existing owners.

use super::App;
use super::viewport_preview::ViewportPreview;
use crate::document::mode::runtime;
use crate::render::{CodeHighlightCache, RenderOutput};
use crate::tui::{buffer, entry_view::EntryWindow, window};
use std::time::Duration;

/// Window-owned demand and collection facts beside the existing cache vector.
/// Installation rebuilds these facts once; settled turns inspect no cache slots.
#[derive(Default)]
pub(in crate::tui) struct CodeWorkset {
    pub(super) theme: Option<&'static crate::faces::ResolvedTheme>,
    pending: Vec<usize>,
    requested: Vec<bool>,
    generation: u64,
    visible: Option<VisibleCodeProof>,
    #[cfg(test)]
    pub(in crate::tui) collections: usize,
    #[cfg(test)]
    pub(in crate::tui) demands: usize,
    #[cfg(test)]
    pub(in crate::tui) admission_entries: usize,
}

#[derive(Clone, Copy)]
struct VisibleCodeProof {
    first: usize,
    end: usize,
    waiting: bool,
}

impl CodeWorkset {
    pub(super) fn with_theme(theme: &'static crate::faces::ResolvedTheme) -> Self {
        Self {
            theme: Some(theme),
            ..Default::default()
        }
    }

    pub(super) fn reset(&mut self, caches: &[Option<CodeHighlightCache>]) {
        self.pending.clear();
        self.pending.reserve(caches.len());
        self.requested.clear();
        self.requested.resize(caches.len(), false);
        for (index, cache) in caches.iter().enumerate() {
            if cache.as_ref().is_some_and(CodeHighlightCache::waiting) {
                self.requested[index] = true;
                self.pending.push(index);
            }
        }
        self.generation = self.generation.wrapping_add(1);
        self.visible = None;
    }

    fn ensure(&mut self, caches: &[Option<CodeHighlightCache>]) {
        if self.requested.len() != caches.len() {
            self.reset(caches);
        }
    }

    fn line_at<'a>(
        &mut self,
        caches: &'a mut [Option<CodeHighlightCache>],
        source: &str,
        indexed_block: (usize, crate::render::CodeBlockSpan),
        width: usize,
        row: usize,
        speculative: bool,
    ) -> Option<&'a str> {
        let (index, block) = indexed_block;
        self.ensure(caches);
        if row > 0 && !self.requested[index] {
            self.requested[index] = true;
            self.pending.push(index);
            self.generation = self.generation.wrapping_add(1);
            self.visible = None;
        }
        let cache = caches[index].get_or_insert_with(|| {
            CodeHighlightCache::new_in(
                source,
                block,
                width,
                self.theme.expect("code theme captured with its rows"),
            )
        });
        if speculative {
            cache.line_with_priority(source, row, true)
        } else {
            cache.line(source, row)
        }
    }

    pub(super) fn line<'a>(
        &mut self,
        caches: &'a mut [Option<CodeHighlightCache>],
        source: &str,
        blocks: &[crate::render::CodeBlockSpan],
        width: usize,
        row: usize,
    ) -> Option<&'a str> {
        self.line_with_priority(caches, source, blocks, width, row, false)
    }

    fn line_with_priority<'a>(
        &mut self,
        caches: &'a mut [Option<CodeHighlightCache>],
        source: &str,
        blocks: &[crate::render::CodeBlockSpan],
        width: usize,
        row: usize,
        speculative: bool,
    ) -> Option<&'a str> {
        let index = blocks
            .partition_point(|block| block.start_row <= row)
            .checked_sub(1)?;
        let block = blocks[index];
        if row >= block.end_row {
            return None;
        }
        self.line_at(
            caches,
            source,
            (index, block),
            width,
            row - block.start_row,
            speculative,
        )
    }

    pub(super) fn poll(&mut self, caches: &mut [Option<CodeHighlightCache>]) -> bool {
        #[cfg(test)]
        {
            self.collections += usize::from(!self.pending.is_empty());
        }
        let before = self.pending.len();
        let mut changed = false;
        self.pending.retain(|index| {
            let Some(cache) = caches.get_mut(*index).and_then(Option::as_mut) else {
                return false;
            };
            changed |= cache.poll();
            cache.waiting()
        });
        if changed || self.pending.len() != before {
            self.generation = self.generation.wrapping_add(1);
            self.visible = None;
        }
        changed
    }

    pub(super) fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn admit_visible(
        &mut self,
        caches: &mut [Option<CodeHighlightCache>],
        source: &str,
        blocks: &[crate::render::CodeBlockSpan],
        width: usize,
        first: usize,
        end: usize,
    ) -> (bool, bool) {
        // Every demand, installation and collection mutation revokes this
        // proof. Settled admission reads it alone, before workset collection.
        if self
            .visible
            .is_some_and(|proof| (proof.first, proof.end) == (first, end) && !proof.waiting)
        {
            return (false, false);
        }
        #[cfg(test)]
        {
            self.admission_entries += 1;
        }
        let before = self.generation;
        self.ensure(caches);
        // The final styling admission also collects active jobs: a result
        // published during frame pacing must belong to this frame, even
        // when ordinary idle collection was skipped for queued input.
        self.poll(caches);
        if let Some(proof) = self.visible
            && (proof.first, proof.end) == (first, end)
        {
            return (proof.waiting, self.generation != before);
        }
        #[cfg(test)]
        {
            self.demands += 1;
        }
        let first_index = blocks.partition_point(|block| block.end_row <= first);
        let mut index = first_index;
        while let Some(block) = blocks.get(index).copied() {
            if block.start_row >= end {
                break;
            }
            self.line_at(
                caches,
                source,
                (index, block),
                width,
                block.end_row.min(end) - 1 - block.start_row,
                false,
            );
            index += 1;
        }
        self.poll(caches);
        let waiting = self
            .pending
            .iter()
            .any(|pending| first_index <= *pending && *pending < index);
        self.visible = Some(VisibleCodeProof {
            first,
            end,
            waiting,
        });
        (waiting, self.generation != before)
    }

    fn visible_pending(
        &self,
        caches: &[Option<CodeHighlightCache>],
        blocks: &[crate::render::CodeBlockSpan],
        first: usize,
        end: usize,
    ) -> bool {
        if let Some(proof) = self.visible
            && (proof.first, proof.end) == (first, end)
        {
            return proof.waiting;
        }
        // A changed viewport can be queried before styling admission has
        // submitted its demand. Preserve the existing foreground-only answer.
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

impl App {
    pub(in crate::tui) fn highlighted_code_line(&mut self, row: usize) -> Option<&str> {
        self.code_work.line(
            &mut self.highlighted_code,
            &self.source,
            &self.view.code_blocks,
            window::render_width(self.rendered_width),
            row,
        )
    }

    pub(in crate::tui) fn poll_code_highlighting(&mut self) -> bool {
        let current = self.code_work.poll(&mut self.highlighted_code);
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
        self.code_work.reset(&self.highlighted_code);
        if let Some(preview) = &mut self.viewport_preview {
            preview
                .highlighted_code
                .iter_mut()
                .for_each(|cache| *cache = None);
            preview.code_work.reset(&preview.highlighted_code);
        }
        self.full_plain_lines = Vec::new();
        self.full_view = RenderOutput::default();
    }

    pub(in crate::tui) fn waiting_for_code_highlighting(&self) -> bool {
        self.code_work.waiting()
            || self
                .viewport_preview
                .as_ref()
                .is_some_and(ViewportPreview::waiting_for_code_highlighting)
    }

    /// Start highlighting every code block with a row on screen and report
    /// whether any of them is still waiting for its worker.
    pub(in crate::tui) fn visible_code_waiting(&mut self) -> bool {
        if self.view.code_blocks.is_empty() && self.viewport_preview.is_none() {
            return false;
        }
        if self.tree_only() && self.frame_layout().companion.is_none() {
            return false;
        }
        let viewport = self.viewport_height();
        if let Some(preview) = self.viewport_preview.as_mut() {
            let first = preview.top.max(0) as usize;
            let end = (preview.top + viewport as isize).max(0) as usize;
            let (waiting, changed) = preview.admit_visible_code(&self.source, first, end);
            if changed {
                self.paint_revision = self.paint_revision.wrapping_add(1);
            }
            return waiting;
        }
        let first = self.frame_layout().content_top(self.top);
        let end = first.saturating_add(viewport).min(self.content_range().1);
        let (waiting, changed) = self.code_work.admit_visible(
            &mut self.highlighted_code,
            &self.source,
            &self.view.code_blocks,
            window::render_width(self.rendered_width),
            first,
            end,
        );
        if changed {
            self.paint_revision = self.paint_revision.wrapping_add(1);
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
            self.code_work.line_with_priority(
                &mut self.highlighted_code,
                &self.source,
                &self.view.code_blocks,
                window::render_width(self.rendered_width),
                row,
                true,
            );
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
        if self.view.code_blocks.is_empty() && self.viewport_preview.is_none() {
            return false;
        }
        if self.tree_only() && self.frame_layout().companion.is_none() {
            return false;
        }
        if let Some(preview) = &self.viewport_preview {
            let first = preview.top.max(0) as usize;
            let end = (preview.top + self.viewport_height() as isize).max(0) as usize;
            preview.code_work.visible_pending(
                &preview.highlighted_code,
                &preview.code_blocks,
                first,
                end.min(preview.lines.len()),
            )
        } else {
            let first = self.frame_layout().content_top(self.top);
            let end = first
                .saturating_add(self.viewport_height())
                .min(self.content_range().1);
            self.code_work.visible_pending(
                &self.highlighted_code,
                &self.view.code_blocks,
                first,
                end,
            )
        }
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
    fn preview_runtime(&self) -> &runtime::Runtime {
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
mod interaction_tests;

impl buffer::ViewWork for App {
    fn poll_background(&mut self, interval: Duration) -> bool {
        let entries_changed = if self.entries.as_ref().is_some_and(EntryWindow::pending) {
            let layout = self.frame_layout();
            self.entries
                .as_mut()
                .expect("pending entry owner")
                .poll_fitted(layout, interval)
        } else {
            false
        };
        self.poll_link_preview(false, interval) | self.poll_code_highlighting() | entries_changed
    }
    fn waiting_background(&self, _: bool) -> bool {
        self.waiting_for_code_highlighting()
            || self.link_preview_waiting()
            || self.entries.as_ref().is_some_and(EntryWindow::waiting)
    }
}
