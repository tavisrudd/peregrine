//! Window projection queries and shared header/modeline/title adapters.

use super::position::mark_line_and_visual_row;
use super::App;
use crate::render::{plain_title_text, HeadingRow, RenderOutput};
#[cfg(test)]
use crate::tui::modeline;
use crate::tui::outline_tree::TreeEntries;
use crate::tui::{
    faces, header_line, label_width, shorten_label, HeaderAnchor, HeaderLine, HeaderOutline,
    MajorMode, ModelineData, PositionData, WithHeader,
};
use std::path::Path;
#[cfg(test)]
use std::time::Instant;

impl App {
    pub(in crate::tui) fn visible_heading(&self, offset: usize) -> bool {
        let source_line = self
            .facts
            .source_line_offsets
            .partition_point(|&start| start <= offset);
        let (source_lines, top) = if let Some(preview) = &self.viewport_preview {
            (&preview.source_lines, preview.top.max(0) as usize)
        } else {
            (
                &self.view.source_lines,
                self.frame_layout().content_top(self.top),
            )
        };
        source_lines
            .get(
                top..top
                    .saturating_add(self.viewport_height())
                    .min(source_lines.len()),
            )
            .is_some_and(|rows| rows.contains(&Some(source_line)))
    }

    pub(in crate::tui) fn selected_outline_index(&self) -> Option<usize> {
        if self.tree_only() {
            let offset = self
                .tree_cache
                .as_ref()?
                .source_anchor(self.tree_cache.as_ref()?.cursor)?;
            self.outline
                .binary_search_by_key(&offset, |item| item.offset)
                .ok()
        } else {
            self.contents_outline_index()
        }
    }

    /// The outline entry enclosing the window's top row.
    pub(in crate::tui) fn window_start_outline_index(&self) -> Option<usize> {
        let heading = self.view.headings.get(
            self.view
                .headings
                .partition_point(|heading| heading.row <= self.top)
                .checked_sub(1)?,
        )?;
        self.outline_index_at(heading.offset)
    }

    /// The outline entry that starts at `offset`.
    pub(in crate::tui) fn outline_index_at(&self, offset: usize) -> Option<usize> {
        self.outline
            .partition_point(|item| item.offset <= offset)
            .checked_sub(1)
            .filter(|index| self.outline[*index].offset == offset)
    }

    pub(in crate::tui) fn contents_outline_index(&self) -> Option<usize> {
        let selected_offset = if let Some(preview) = &self.viewport_preview {
            preview
                .source_line()
                .and_then(|line| self.facts.source_line_offsets.get(line - 1))
                .and_then(|offset| {
                    self.outline.get(
                        self.outline
                            .partition_point(|item| item.offset <= *offset)
                            .checked_sub(1)?,
                    )
                })
                .map(|item| item.offset)
        } else {
            self.heading_at_cursor().map(|heading| heading.offset)
        };
        self.outline_index_at(selected_offset?)
    }

    pub(in crate::tui) fn heading_at_cursor(&self) -> Option<&HeadingRow> {
        self.heading_at_row(self.cursor)
    }

    pub(in crate::tui) fn heading_at_row(&self, row: usize) -> Option<&HeadingRow> {
        self.view.headings.get(
            self.view
                .headings
                .partition_point(|heading| heading.row <= row)
                .checked_sub(1)?,
        )
    }

    /// The heading at `offset` in the view, if it shows.
    /// The view's headings are in row order, which is source order, so their
    /// offsets ascend.
    pub(in crate::tui) fn shown_heading(&self, offset: usize) -> Option<&HeadingRow> {
        let headings = &self.view.headings;
        debug_assert!(headings
            .windows(2)
            .all(|pair| pair[0].offset < pair[1].offset));
        headings
            .get(headings.partition_point(|heading| heading.offset < offset))
            .filter(|heading| heading.offset == offset)
    }

    pub(in crate::tui) fn outline_index_at_cursor(&self) -> Option<usize> {
        self.outline_index_at(self.heading_at_cursor()?.offset)
    }

    /// The header row at `columns` as it would be drawn now, and its
    /// segments' columns.
    #[cfg(test)]
    pub(in crate::tui) fn breadcrumb(
        &mut self,
        columns: usize,
    ) -> (String, Vec<header_line::HeaderHit>) {
        self.with_header(|header, app| header.row(app, columns, Instant::now()))
    }

    #[cfg(test)]
    pub(in crate::tui) fn show_breadcrumb(&mut self) -> bool {
        !self.breadcrumb(self.width).1.is_empty()
    }

    #[cfg(test)]
    pub(in crate::tui) fn position_indicator(&self) -> String {
        let mut label = String::new();
        self.position_indicator_into(&mut label);
        label
    }

    /// Append the position notice's `line/total` (or tree `entry/count`)
    /// to `label` without allocating once `label` has room.
    pub(in crate::tui) fn position_indicator_into(&self, label: &mut String) {
        use std::fmt::Write;
        if self.tree_only() {
            let tree = self.tree_cache.as_ref().unwrap();
            let _ = write!(
                label,
                "{}/{}",
                if tree.range_start == tree.range_end {
                    0
                } else {
                    tree.cursor - tree.range_start + 1
                },
                tree.range_end - tree.range_start,
            );
            return;
        }
        let line =
            mark_line_and_visual_row(&self.view.source_lines, self.cursor, self.leading_rows())
                .map_or(0, |(line, _)| line + self.source_line_base);
        let _ = if self.total_source_lines == 0 {
            write!(label, "{line}/?")
        } else {
            write!(label, "{line}/{}", self.total_source_lines)
        };
    }

    #[cfg(test)]
    pub(in crate::tui) fn modeline(&self, columns: usize) -> String {
        modeline(self, columns)
    }
}

impl WithHeader for App {
    fn header_line(&mut self) -> &mut HeaderLine {
        &mut self.header
    }
}

/// A document's outline for its header: the heading the cursor (or the
/// stand-in's line) is in, and its ancestors.
impl HeaderOutline for App {
    fn header_inputs(&self, anchor: HeaderAnchor) -> Option<header_line::HeaderInputs> {
        // Stand-ins lack the document projection's exact source coordinates.
        if self.viewport_preview.is_some() {
            return None;
        }
        let row = match anchor {
            HeaderAnchor::WindowStart if !self.tree_only() => self.top,
            _ => self.cursor,
        };
        let line = self.view.source_lines.get(row).copied().flatten()?;
        let mut inputs = self.layout_inputs(
            self.layout_request(
                crate::tui::ScreenSize {
                    width: self.width,
                    height: self.height,
                },
                self.tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.shown),
            ),
        );
        inputs.offset = *self.facts.source_line_offsets.get(line.checked_sub(1)?)?;
        Some(inputs)
    }

    fn header_node_range(&self, entry: usize, offset: usize) -> Option<(usize, usize)> {
        let start = self.outline.get(entry)?.offset;
        // A heading's following heading starts either a child or the next
        // sibling/ancestor. The cached interval must stop at that boundary.
        let end = self
            .outline
            .get(entry + 1)
            .map_or(usize::MAX, |node| node.offset);
        (start <= offset && offset < end).then_some((start, end))
    }

    fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize> {
        match anchor {
            HeaderAnchor::WindowStart if !self.tree_only() && self.viewport_preview.is_none() => {
                self.window_start_outline_index()
            }
            _ => self.contents_outline_index(),
        }
    }

    fn outline_parent(&self, entry: usize) -> Option<usize> {
        self.outline[entry].parent
    }

    fn entry_is_preamble(&self, entry: usize) -> bool {
        self.outline[entry].preamble
    }

    fn initial_headerless_end(&self) -> Option<usize> {
        if self.viewport_preview.is_some() {
            return None;
        }
        // A narrowed window measures from its own heading.
        let first = match self.narrowed_to {
            Some(offset) => self
                .view
                .headings
                .iter()
                .find(|heading| heading.offset == offset),
            None => self.view.headings.first(),
        };
        Some(first.map_or(usize::MAX, |heading| heading.row + 1))
    }

    fn entry_on_screen(&self, entry: usize) -> bool {
        self.visible_heading(self.outline[entry].offset)
    }

    fn entry_links(&self, entry: usize) -> Option<header_line::HeaderLinks> {
        self.outline[entry].header_links.clone()
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        let item = &self.outline[entry];
        // The outline's title is the display form, computed once per build.
        let title = item.title();
        if let Some(keyword) = &item.keyword {
            label.push_str(keyword);
            label.push(' ');
        }
        label.push_str(title);
        (item.offset, item.level)
    }
}

impl ModelineData for App {
    fn modeline_stale(&self) -> bool {
        self.buffer.prepared_document().resource().stale()
    }
    fn modeline_path(&self) -> &str {
        self.entries
            .as_ref()
            .map_or(self.buffer.path_label(), |entries| entries.modeline_path())
    }
    fn modeline_details(&self) -> &str {
        self.entries
            .as_ref()
            .map_or("", |entries| entries.modeline_details())
    }

    fn modeline_mode(&self) -> &'static MajorMode {
        self.buffer.major_mode()
    }
}

impl PositionData for App {
    fn position_path(&self) -> &Path {
        self.buffer.path()
    }

    fn position_key(&self) -> (bool, usize) {
        if self.tree_only() {
            (true, self.tree_cache.as_ref().map_or(0, |tree| tree.cursor))
        } else {
            (
                false,
                self.view
                    .source_lines
                    .get(self.cursor)
                    .copied()
                    .flatten()
                    .map_or(0, |line| line + self.source_line_base),
            )
        }
    }

    fn position_label_into(&self, label: &mut String) {
        self.position_indicator_into(label);
    }

    fn modified_label(&self) -> Option<&str> {
        self.buffer.modified_label()
    }

    fn link_pulse_line(&self) -> Option<usize> {
        self.link_flash.as_ref().map(|pulse| pulse.line)
    }
}

/// The document title as plain text, or `None` when there is no title or the
/// first heading already contains it (ignoring case).
pub(in crate::tui) fn distinct_org_title(app: &App) -> Option<String> {
    let title = plain_title_text(app.buffer.title()?).into_owned();
    if title.is_empty() {
        return None;
    }
    let Some(first) = app
        .outline
        .iter()
        .find(|item| !item.preamble)
        .map(|item| item.title())
    else {
        return Some(title);
    };
    (!first.to_lowercase().contains(&title.to_lowercase())).then_some(title)
}

/// The finished "Title:" row for an Org view, or `None` when the view does
/// not start at the top of the whole document or the title is not distinct.
/// The title comes from the whole document (`app.buffer.title()`), so a preview slice
/// and the full render agree on whether the row exists.
pub(in crate::tui) fn org_title_row(
    app: &App,
    starts_document: bool,
    max_width: usize,
) -> Option<String> {
    const LABEL: &str = "Title: ";
    if !starts_document || !app.buffer.major_mode().org_source() {
        return None;
    }
    let title = distinct_org_title(app)?;
    let state = app
        .buffer
        .prepared_document()
        .card_metadata()
        .and_then(|card| card.state);
    let available = max_width.saturating_sub(label_width(LABEL));
    let prefix_width = state.map_or(0, |state| label_width(state).saturating_add(1));
    let title = shorten_label(&title, available.saturating_sub(prefix_width));
    let label_face = faces::ORG_DOCUMENT_INFO_KEYWORD;
    let title_face = faces::ORG_DOCUMENT_TITLE;
    if let Some(state) = state.filter(|_| available > 0) {
        let face =
            crate::render::ParagraphLayout::for_mode(app.buffer.major_mode()).keyword_face(state);
        let separator = if available > 1 { " " } else { "" };
        let display = shorten_label(state, available.saturating_sub(separator.len()));
        Some(format!(
            "{label_face}Title:\x1b[0m {face}{display}\x1b[0m{separator}{title_face}{title}\x1b[0m"
        ))
    } else {
        Some(format!(
            "{label_face}Title:\x1b[0m {title_face}{title}\x1b[0m"
        ))
    }
}

/// Inserts the title row above the rendered document. The row maps to no
/// source line, so "first row at or after line N" lookups skip it and
/// `source_lines` stays monotonic wherever `#+TITLE` sits in the file.
pub(in crate::tui) fn prepend_org_title_row(rendered: &mut RenderOutput, row: &str) {
    let shift = row.len() + 1;
    for run in &mut rendered.provenance {
        run.rendered.start += shift;
        run.rendered.end += shift;
    }
    rendered.shift_position_layout(shift);
    rendered.text.insert_str(0, &format!("{row}\n"));
    rendered.source_first_lines.insert(0, None);
    rendered.source_lines.insert(0, None);
    for heading in &mut rendered.headings {
        heading.row += 1;
    }
    for block in &mut rendered.code_blocks {
        block.start_row += 1;
        block.end_row += 1;
    }
}
