//! Window projection queries and shared header/modeline/title adapters.

use super::App;
use super::position::line_at_or_above;
use crate::document::OutlineView;
use crate::document::literals::LiteralKind;
use crate::document::prepared_text::PreparedRevision;
use crate::faces;
use crate::provenance;

use crate::render::{HeadingRow, RenderOutput};
use crate::tui::header_line::HeaderAccess;
#[cfg(test)]
use crate::tui::header_line::WithHeader;
#[cfg(test)]
use crate::tui::modeline;
use crate::tui::outline_tree::TreeEntries;
use crate::tui::{
    HeaderAnchor, HeaderLine, HeaderOutline, MajorMode, ModelineCache, ModelineData, PositionData,
    header_line,
};
use std::cell::OnceCell;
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
        debug_assert!(
            headings
                .windows(2)
                .all(|pair| pair[0].offset < pair[1].offset)
        );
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
        let line = line_at_or_above(&self.view.source_lines, self.cursor, 1)
            .map_or_default(|line| line + self.source_line_base);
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

struct HeaderItem<'a> {
    offset: usize,
    level: usize,
    title: &'a str,
    keyword: Option<&'a str>,
}

impl App {
    fn header_outline<'a>(
        &'a self,
        context: &OnceCell<Option<OutlineView<'a>>>,
    ) -> Option<OutlineView<'a>> {
        *context.get_or_init(|| self.buffer.prepared_document().outline())
    }

    fn header_item<'a>(
        &'a self,
        entry: usize,
        context: &OnceCell<Option<OutlineView<'a>>>,
    ) -> Option<HeaderItem<'a>> {
        if self.viewport_preview.is_some() {
            let heading = self.header_outline(context)?.get(entry)?;
            Some(HeaderItem {
                offset: heading.offset.checked_sub(self.source_byte_base())?,
                level: heading.level,
                title: heading.title,
                keyword: heading.keyword,
            })
        } else {
            let item = self.outline.get(entry)?;
            Some(HeaderItem {
                offset: item.offset,
                level: item.level,
                title: item.title(),
                keyword: item.keyword.as_deref(),
            })
        }
    }

    fn preview_header_entry<'a>(
        &'a self,
        context: &OnceCell<Option<OutlineView<'a>>>,
    ) -> Option<usize> {
        let preview = self.viewport_preview.as_ref()?;
        let line = preview.source_line()?.checked_sub(1)?;
        let offset = self.source_byte_base() + self.facts.source_line_offsets.get(line)?;
        let headings = self.header_outline(context)?;
        let mut index = headings.lower_bound(offset, true).checked_sub(1)?;
        if !self.show_drawers {
            index = headings.get(index)?.visible_predecessor;
        }
        headings
            .get(index)
            .filter(|heading| heading.offset >= self.source_byte_base())?;
        Some(index)
    }
}

impl HeaderAccess for App {
    fn header(&self) -> &HeaderLine {
        &self.header
    }
    fn header_mut(&mut self) -> &mut HeaderLine {
        &mut self.header
    }
}

/// The row just past the opening rows of the first heading a window shows,
/// which draws from `row` the source line `line`, in `rows`: the window
/// shows no contents header while its top is above it
/// (decision-header-bof). `usize::MAX`, a header that never shows, when
/// `rows` does not start that heading there, or when the rows end inside it
/// and are `partial`.
pub(super) fn opening_rows_end(
    rows: &[Option<usize>],
    row: usize,
    line: usize,
    partial: bool,
) -> usize {
    let Some(opening) = rows
        .get(row..)
        .filter(|rows| rows.first() == Some(&Some(line)))
    else {
        return usize::MAX;
    };
    let end = row + opening.partition_point(|row| *row == Some(line));
    if partial && end == rows.len() {
        return usize::MAX;
    }
    end
}

/// A document's outline for its header: the heading the cursor (or the
/// stand-in's line) is in, and its ancestors.
impl HeaderOutline for App {
    type Context<'a> = OnceCell<Option<OutlineView<'a>>>;

    fn header_inputs(&self, _anchor: HeaderAnchor) -> Option<header_line::HeaderInputs> {
        // Stand-ins lack the document projection's exact source coordinates.
        if self.viewport_preview.is_some() {
            return None;
        }
        let line = self.view.source_lines.get(self.cursor).copied().flatten()?;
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

    fn header_entry<'a>(
        &'a self,
        _anchor: HeaderAnchor,
        context: &Self::Context<'a>,
    ) -> Option<usize> {
        if self.viewport_preview.is_some() {
            self.preview_header_entry(context)
        } else {
            self.contents_outline_index()
        }
    }

    fn outline_parent<'a>(&'a self, entry: usize, context: &Self::Context<'a>) -> Option<usize> {
        if self.viewport_preview.is_some() {
            let headings = self.header_outline(context)?;
            headings.get(entry)?.parent.filter(|&parent| {
                headings
                    .get(parent)
                    .is_some_and(|heading| heading.offset >= self.source_byte_base())
            })
        } else {
            self.outline[entry].parent
        }
    }

    fn entry_is_preamble(&self, entry: usize) -> bool {
        self.viewport_preview.is_none() && self.outline[entry].preamble
    }

    fn initial_headerless_end(&self, body_width: usize) -> Option<usize> {
        if let Some(preview) = &self.viewport_preview {
            // The stand-in's rows place the boundary, as the landed rows will.
            return preview.header_end;
        }
        if self.rendered_width != body_width {
            return Some(usize::MAX);
        }
        // Heading rows are in source order. Every row emitted for a heading
        // carries its opening source line, consecutively in the projection.
        let first = match self.narrowed_to {
            Some(offset) => self
                .view
                .headings
                .binary_search_by_key(&offset, |heading| heading.offset)
                .ok()
                .and_then(|index| self.view.headings.get(index)),
            None => self.view.headings.first(),
        };
        let Some(first) = first else {
            return Some(usize::MAX);
        };
        let line = self
            .facts
            .source_line_offsets
            .partition_point(|&start| start <= first.offset);
        Some(opening_rows_end(
            &self.view.source_lines,
            first.row,
            line,
            self.partial_render,
        ))
    }

    fn entry_on_screen<'a>(&'a self, entry: usize, context: &Self::Context<'a>) -> bool {
        self.header_item(entry, context)
            .is_some_and(|item| self.visible_heading(item.offset))
    }

    fn entry_links<'a>(
        &'a self,
        entry: usize,
        context: &Self::Context<'a>,
    ) -> Option<header_line::HeaderLinks> {
        if self.viewport_preview.is_some() {
            let heading = self.header_outline(context)?.get(entry)?;
            heading.title_links.map(|links| header_line::HeaderLinks {
                revision: self.buffer.prepared_document().revision(),
                links: links.clone(),
                label_prefix: heading.keyword.map_or_default(|word| word.len() + 1),
            })
        } else {
            self.outline[entry].header_links.clone()
        }
    }

    fn entry_face_key<'a>(
        &'a self,
        entry: usize,
        context: &Self::Context<'a>,
    ) -> Option<(PreparedRevision, usize)> {
        Some((
            self.buffer.prepared_document().revision(),
            self.source_byte_base() + self.header_item(entry, context)?.offset,
        ))
    }

    fn entry_faces<'a>(
        &'a self,
        entry: usize,
        label: &str,
        faces: &mut Vec<header_line::HeaderFace>,
        context: &Self::Context<'a>,
    ) {
        self.entry_faces_in(entry, label, faces, faces::current(), context);
    }

    fn entry_segment<'a>(
        &'a self,
        entry: usize,
        label: &mut String,
        context: &Self::Context<'a>,
    ) -> (usize, usize) {
        let Some(item) = self.header_item(entry, context) else {
            return (0, 0);
        };
        // The outline's title is the display form, computed once per build.
        let title = item.title;
        if let Some(keyword) = item.keyword {
            label.push_str(keyword);
            label.push(' ');
        }
        label.push_str(title);
        (item.offset, item.level)
    }
}

impl App {
    fn entry_faces_in<'a>(
        &'a self,
        entry: usize,
        label: &str,
        faces: &mut Vec<header_line::HeaderFace>,
        theme: &'static faces::ResolvedTheme,
        context: &OnceCell<Option<OutlineView<'a>>>,
    ) {
        let Some(item) = self.header_item(entry, context) else {
            return;
        };
        let document = self.buffer.prepared_document().whole();
        let start = self.source_byte_base() + item.offset;
        let Some(tail) = document.get(start..) else {
            return;
        };
        let Some(headings) = self.header_outline(context) else {
            return;
        };
        let Some(heading) = headings
            .get(headings.lower_bound(start, false))
            .filter(|heading| heading.offset == start)
        else {
            return;
        };
        let appearance = document.appearance();
        let first = appearance.partition_point(|face| face.end <= heading.title_range.start);
        let annotated = appearance
            .get(first)
            .is_some_and(|face| face.start < heading.title_range.end);
        if item.keyword.is_none()
            && item.title == &document[heading.title_range.clone()]
            // Visible markers leave raw/display text equal despite inline faces.
            // This conservative proof runs only on a heading preparation miss.
            && !item.title.bytes().any(|byte| {
                matches!(
                    byte,
                    b'*' | b'_' | b'=' | b'~' | b'+' | b'`' | b'[' | b']' | b'\\' | b'/'
                        | b'<' | b'>' | b'&'
                )
            })
            && !annotated
            && !document
                .literals()
                .view(0..document.len())
                .intersecting(heading.title_range.clone())
                .any(|span| matches!(span.kind, LiteralKind::Code { .. }))
        {
            return;
        }
        let end = start + tail.find('\n').unwrap_or(tail.len());
        let source = &document[start..end];
        let width = source.len().saturating_add(80);
        // A cold, unwrapped heading uses the ordinary renderer and canonical
        // annotations. Its cache key excludes point, viewport and geometry.
        let mut rows = RenderOutput::default();
        let layout = self.paragraph_layout.with_fill_column(width);
        crate::render::PositionRenderer::default().render_document(
            &document,
            start,
            &crate::render::RenderInput {
                theme,
                source,
                width,
                color: true,
                folded: &crate::folds::Folds::new(),
                show_drawers: true,
                highlight_source_blocks: false,
                layout,
                literals: document.literals().view(start..end),
                todo: None,
                meta: None,
            },
            &mut rows,
            None,
            false,
        );
        rows.prepare_source_appearance(&document, start);
        if rows.row_count() == 0 {
            return;
        }
        let plain = rows.plain_row(0);
        let mut runs = Vec::new();
        rows.row_position_runs::<false>(&document, 0, start, &mut runs);
        let title_min = runs
            .iter()
            .find(|run| {
                run.kind == provenance::Kind::Copied
                    && run.source.end > heading.title_range.start
                    && run.source.start < heading.title_range.end
            })
            .map_or(plain.len(), |run| {
                run.rendered.start + heading.title_range.start.saturating_sub(run.source.start)
            });
        let Some(title_start) = plain[title_min..].find(item.title).map(|at| title_min + at) else {
            return;
        };
        let mut painted = crate::tui::canvas::Canvas::new(width, 1);
        painted.text_mapped(0, 0, rows.row(0), width);
        for face in rows.row_faces(0) {
            painted.patch_chars(
                0,
                &[(face.start, face.end)],
                crate::tui::canvas::Patch {
                    fg: theme.face(face.face).fg,
                    bg: face
                        .background
                        .and_then(|background| theme.face(background).bg),
                    ..Default::default()
                },
            );
        }
        let done = item
            .keyword
            .is_some_and(|keyword| matches!(keyword, "DONE" | "CANCELLED"));
        let mut base = crate::tui::canvas::Canvas::new(1, 1);
        // Write a glyph after the face so the baseline includes its channels.
        base.text(
            0,
            0,
            &format!(
                "{}x",
                crate::render::heading_style_in(item.level, done, theme)
            ),
            1,
        );
        let base_cell = base.row(0)[0];
        let baseline = (
            base.palette.rgb_of(base_cell.fg),
            base.palette.rgb_of(base_cell.bg),
            base_cell.attrs,
        );
        let prefix = item.keyword.map_or_default(|keyword| keyword.len() + 1);
        let mut append = |label_start: usize, text: &str, row_start: usize| {
            for (byte, ch) in text.char_indices() {
                let Some((column, _)) =
                    painted.byte_columns(row_start + byte, row_start + byte + ch.len_utf8())
                else {
                    continue;
                };
                let cell = painted.row(0)[column];
                let fg = painted.palette.rgb_of(cell.fg);
                let bg = painted.palette.rgb_of(cell.bg);
                let face = header_line::HeaderFace {
                    start: label_start + byte,
                    end: label_start + byte + ch.len_utf8(),
                    fg: (fg != baseline.0).then_some(fg).flatten(),
                    bg: (bg != baseline.1).then_some(bg).flatten(),
                    attrs: cell.attrs & !baseline.2,
                };
                if face.fg.is_none() && face.bg.is_none() && face.attrs == 0 {
                    continue;
                }
                if let Some(previous) = faces.last_mut().filter(|previous| {
                    previous.end == face.start
                        && previous.fg == face.fg
                        && previous.bg == face.bg
                        && previous.attrs == face.attrs
                }) {
                    previous.end = face.end;
                } else {
                    faces.push(face);
                }
            }
        };
        if let Some(keyword) = item.keyword
            && let Some(start) = plain[..title_start].find(keyword)
        {
            append(0, keyword, start);
        }
        append(prefix, &label[prefix..], title_start);
    }
}

impl ModelineData for App {
    fn modeline_icon(&self) -> pere_core::mode::Icon {
        self.entries.as_ref().map_or_else(
            || self.buffer.major_mode().icon(),
            |entries| entries.modeline_icon(),
        )
    }
    fn modeline_resource_path(&self) -> Option<&Path> {
        if let Some(entries) = &self.entries {
            return entries.modeline_resource_path();
        }
        self.modeline_spelling()
    }
    fn modeline_revision(&self) -> Option<&str> {
        if self.entries.is_some() {
            return None;
        }
        self.buffer.resource().revision.as_deref()
    }
    fn modeline_cache(&mut self) -> Option<&mut ModelineCache> {
        Some(match &mut self.entries {
            Some(entries) => entries.modeline_cache(),
            None => &mut self.modeline,
        })
    }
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
            .map_or_default(|entries| entries.modeline_details())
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
            (
                true,
                self.tree_cache.as_ref().map_or_default(|tree| tree.cursor),
            )
        } else {
            (
                false,
                self.view
                    .source_lines
                    .get(self.cursor)
                    .copied()
                    .flatten()
                    .map_or_default(|line| line + self.source_line_base),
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

#[cfg(test)]
mod tests;
