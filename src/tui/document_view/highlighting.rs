//! Document-window syntax demand and the shared styling/preview capabilities.
//! Worker, runtime and companion lifetimes retain their existing owners.

use super::viewport_preview::ViewportPreview;
use super::App;
use crate::render::{CodeHighlightCache, RenderOutput};
use crate::tui::{buffer, window};

/// Window-owned demand and collection facts beside the existing cache vector.
/// Installation rebuilds these facts once; settled turns inspect no cache slots.
#[derive(Default)]
pub(in crate::tui) struct CodeWorkset {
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
        block: crate::render::CodeBlockSpan,
        index: usize,
        width: usize,
        row: usize,
    ) -> Option<&'a str> {
        self.ensure(caches);
        if row > 0 && !self.requested[index] {
            self.requested[index] = true;
            self.pending.push(index);
            self.generation = self.generation.wrapping_add(1);
            self.visible = None;
        }
        caches[index]
            .get_or_insert_with(|| CodeHighlightCache::new(source, block, width))
            .line(source, row)
    }

    pub(super) fn line<'a>(
        &mut self,
        caches: &'a mut [Option<CodeHighlightCache>],
        source: &str,
        blocks: &[crate::render::CodeBlockSpan],
        width: usize,
        row: usize,
    ) -> Option<&'a str> {
        let index = blocks
            .partition_point(|block| block.start_row <= row)
            .checked_sub(1)?;
        let block = blocks[index];
        if row >= block.end_row {
            return None;
        }
        self.line_at(caches, source, block, index, width, row - block.start_row)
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
        if let Some(proof) = self.visible {
            if (proof.first, proof.end) == (first, end) {
                return (proof.waiting, self.generation != before);
            }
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
                block,
                index,
                width,
                block.end_row.min(end) - 1 - block.start_row,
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
        if let Some(proof) = self.visible {
            if (proof.first, proof.end) == (first, end) {
                return proof.waiting;
            }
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
            code_work: Default::default(),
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

    fn settle_code(app: &mut App) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.visible_code_waiting() || app.waiting_for_code_highlighting() {
            app.poll_code_highlighting();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn settled_code_work_does_not_reenter_collection_or_demand() {
        let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
        let mut app = App::new(&source, Path::new("settled-code.org"), 100, 30);
        settle_code(&mut app);
        app.code_work.admission_entries = 0;
        let counts = (app.code_work.collections, app.code_work.demands);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!app.visible_code_waiting());
                assert!(!app.poll_code_highlighting());
                assert!(!app.waiting_for_code_highlighting());
                assert!(!app.interaction_pending());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!((app.code_work.collections, app.code_work.demands), counts);
        assert_eq!(app.code_work.admission_entries, 0, "settled App admission");
        // A changed viewport requests only the newly intersecting blocks.
        app.top = app.view.code_blocks[300].start_row;
        app.visible_code_waiting();
        assert!(app.code_work.demands > counts.1);
        assert!(app.highlighted_code[300].is_some());
        assert!(app.highlighted_code[200].is_none());
        settle_code(&mut app);
    }

    #[test]
    fn settled_viewport_work_does_not_reenter_collection_or_demand() {
        let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
        let app = App::new(&source, Path::new("settled-viewport.org"), 100, 30);
        let mut preview = ViewportPreview {
            lines: app.view.text.lines().map(str::to_owned).collect(),
            source_lines: app.view.source_lines.clone(),
            code_blocks: app.view.code_blocks.clone(),
            code_work: Default::default(),
            highlighted_code: std::iter::repeat_with(|| None)
                .take(app.view.code_blocks.len())
                .collect(),
            source_start: 0,
            source_end: source.len(),
            render_width: window::render_width(app.rendered_width),
            cursor: 0,
            top: 0,
            wheel_scrolled: false,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while preview.admit_visible_code(&source, 0, 30).0
            || preview.waiting_for_code_highlighting()
        {
            preview.poll_code_highlighting();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        preview.code_work.admission_entries = 0;
        let counts = (preview.code_work.collections, preview.code_work.demands);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(preview.admit_visible_code(&source, 0, 30), (false, false));
                assert!(!preview.poll_code_highlighting());
                assert!(!preview.waiting_for_code_highlighting());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            (preview.code_work.collections, preview.code_work.demands),
            counts
        );
        assert_eq!(
            preview.code_work.admission_entries, 0,
            "settled viewport-stand-in admission"
        );
    }

    #[test]
    fn styling_admission_collects_code_without_idle_collection() {
        let source = format!(
            "#+begin_src rust\n{}#+end_src\n",
            "fn example() {}\n".repeat(200)
        );
        let mut app = App::new(&source, Path::new("code-admission.org"), 100, 30);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.visible_code_waiting() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        // No ordinary poll ran: the final admission had to collect the result.
        assert!(app.highlighted_code[0].is_some());
        assert!(!app.waiting_for_code_highlighting());
        let block = app.view.code_blocks[0];
        let styled = app.highlighted_code_line(block.start_row + 1).unwrap();
        assert!(ov_text::strip_ansi(styled).contains("fn example() {}"));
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
