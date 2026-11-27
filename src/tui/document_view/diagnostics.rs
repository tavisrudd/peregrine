//! Once-only render fallback reporting for the displayed document.

use super::App;

impl App {
    /// The refusal of the relayout that fell back, once: the event loop
    /// asks every pass, and only a relayout that fell back makes it look
    /// at the view (the flag is one bool read).
    pub(in crate::tui) fn take_render_fallback(&mut self) -> Option<(&'static str, Option<usize>)> {
        if !std::mem::take(&mut self.fallback_unreported) {
            return None;
        }
        self.render_fallback()
    }

    /// What the fused render refused in the view on screen, which the
    /// reference renderer drew instead: the construct, and its line in
    /// the file when the buffer holds the whole file. Only a content
    /// refusal (the pass stopped at a construct, with an offset) is news;
    /// a whole-render refusal (Markdown, literal spans, drawers shown,
    /// folds other than headings') is not reported.
    pub(in crate::tui) fn render_fallback(&self) -> Option<(&'static str, Option<usize>)> {
        let refused = self.view.fallback?;
        let offset = refused.offset?;
        let line = (self
            .buffer
            .prepared_document()
            .starts_at_body(self.source_byte_base()))
        .then(|| {
            self.facts
                .source_line_offsets
                .partition_point(|start| *start <= offset)
                .max(1)
        });
        Some((refused.what, line))
    }
}
