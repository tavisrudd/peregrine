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

    fn entry_face_key(&self, entry: usize) -> Option<(crate::document::PreparedRevision, usize)> {
        Some((
            self.buffer.prepared_document().revision(),
            self.source_byte_base + self.outline[entry].offset,
        ))
    }

    fn entry_faces(&self, entry: usize, label: &str, faces: &mut Vec<header_line::HeaderFace>) {
        let item = &self.outline[entry];
        let document = self.buffer.prepared_document().whole();
        let start = self.source_byte_base + item.offset;
        let Some(tail) = document.get(start..) else {
            return;
        };
        let headings = &document.structure().headings;
        let Some(heading) = headings
            .get(headings.partition_point(|heading| heading.offset < start))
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
            && item.title() == &document[heading.title_range.clone()]
            // Visible markers leave raw/display text equal despite inline faces.
            // This conservative proof runs only on a heading preparation miss.
            && !item.title().bytes().any(|byte| {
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
                .any(|span| matches!(span.kind, crate::document::LiteralKind::Code { .. }))
        {
            return;
        }
        let end = start + tail.find('\n').unwrap_or(tail.len());
        let source = &document[start..end];
        let width = source.len().saturating_add(80);
        // A cold, unwrapped heading uses the ordinary renderer and canonical
        // annotations. Its cache key excludes point, viewport and geometry.
        let mut renderer = crate::render::PositionRenderer::default();
        renderer.set_conversion_facts(document.conversion_facts(), start);
        let mut rows = RenderOutput::default();
        let layout = self.paragraph_layout.with_fill_column(width);
        renderer.render(
            &crate::render::RenderInput {
                source,
                width,
                color: true,
                folded: &crate::folds::Folds::new(),
                show_drawers: true,
                highlight_source_blocks: false,
                layout,
                literals: document.literals().view(start..end),
                todo: Some(document.todo_keywords()),
            },
            &mut rows,
        );
        rows.bind_positions(&document, start);
        rows.index_rows();
        rows.prepare_source_appearance(&document, start);
        if rows.row_count() == 0 {
            return;
        }
        let plain = rows.plain_row(0);
        let mut runs = Vec::new();
        rows.row_position_runs(&document, 0, start, &mut runs);
        let title_min = runs
            .iter()
            .find(|run| {
                run.kind == crate::render::provenance::Kind::Copied
                    && run.source.end > heading.title_range.start
                    && run.source.start < heading.title_range.end
            })
            .map_or(plain.len(), |run| {
                run.rendered.start + heading.title_range.start.saturating_sub(run.source.start)
            });
        let Some(title_start) = plain[title_min..]
            .find(item.title())
            .map(|at| title_min + at)
        else {
            return;
        };
        let mut painted = crate::tui::canvas::Canvas::new(width, 1);
        painted.text_mapped(0, 0, rows.row(0), width);
        for face in rows.row_faces(0) {
            painted.patch_chars(
                0,
                &[(face.start, face.end)],
                crate::tui::canvas::Patch {
                    fg: face.face.fg,
                    bg: face.background.and_then(|background| background.bg),
                    ..Default::default()
                },
            );
        }
        let done = item
            .keyword
            .as_deref()
            .is_some_and(|keyword| matches!(keyword, "DONE" | "CANCELLED"));
        let mut base = crate::tui::canvas::Canvas::new(1, 1);
        // Write a glyph after the face so the baseline includes its channels.
        base.text(
            0,
            0,
            &format!("{}x", crate::render::heading_style(item.level, done)),
            1,
        );
        let base_cell = base.row(0)[0];
        let baseline = (
            base.palette.rgb_of(base_cell.fg),
            base.palette.rgb_of(base_cell.bg),
            base_cell.attrs,
        );
        let prefix = item.keyword.as_ref().map_or(0, |keyword| keyword.len() + 1);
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
        if let Some(keyword) = &item.keyword {
            if let Some(start) = plain[..title_start].find(keyword) {
                append(0, keyword, start);
            }
        }
        append(prefix, &label[prefix..], title_start);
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

/// The "Groups:" and "Depends on:" rows of a card view, each card ID a link
/// that owns its target `file:../C<ID>/index.org` (a sibling card file).
pub(in crate::tui) struct CardLinkRows {
    /// The finished rows, each ended by a newline.
    text: String,
    rows: usize,
    /// One owned link target per ID drawn, in drawing order.
    targets: Vec<String>,
}

/// The card link rows for a view that starts at the top of the whole
/// document, or `None` when it has none. The IDs are only links: no other
/// card is read, so the rows never change after the first render.
pub(in crate::tui) fn org_card_link_rows(
    app: &App,
    starts_document: bool,
    max_width: usize,
) -> Option<CardLinkRows> {
    if !starts_document || !app.buffer.major_mode().org_source() {
        return None;
    }
    let card = app.buffer.prepared_document().card_metadata()?;
    let label_face = faces::ORG_DOCUMENT_INFO_KEYWORD;
    let link_face = faces::LINK.ansi;
    let mut rows = CardLinkRows {
        text: String::new(),
        rows: 0,
        targets: Vec::new(),
    };
    for (label, value) in [("Groups:", card.groups), ("Depends on:", card.depends_on)] {
        let mut ids = value
            .into_iter()
            .flat_map(crate::document::structure::card_ids)
            .peekable();
        if ids.peek().is_none() {
            continue;
        }
        let mut used = label_width(label);
        let mut row = format!("{label_face}{}\x1b[0m", shorten_label(label, max_width));
        let mut first = true;
        for id in ids {
            let separator = if first { " " } else { ", " };
            used = used
                .saturating_add(separator.len())
                .saturating_add(label_width(id));
            if used > max_width {
                break;
            }
            first = false;
            row.push_str(separator);
            row.push_str(&format!("{link_face}{id}\x1b[0m"));
            rows.targets.push(format!("file:../{id}/index.org"));
        }
        rows.text.push_str(&row);
        rows.text.push('\n');
        rows.rows += 1;
    }
    (rows.rows > 0).then_some(rows)
}

/// Inserts the title row and the card link rows above the rendered
/// document, in that order. None of them maps to a source line, so "first
/// row at or after line N" lookups skip them and `source_lines` stays
/// monotonic wherever `#+TITLE` sits in the file. The card
/// links own their targets and come first in the drawing order, ahead of
/// every link the document draws.
pub(in crate::tui) fn prepend_org_leading_rows(
    rendered: &mut RenderOutput,
    title: Option<&str>,
    cards: Option<&CardLinkRows>,
) {
    let mut leading = String::new();
    let mut count = 0;
    if let Some(title) = title {
        leading.push_str(title);
        leading.push('\n');
        count += 1;
    }
    if let Some(cards) = cards {
        leading.push_str(&cards.text);
        count += cards.rows;
        let first = rendered.owned_targets.len() as u32;
        rendered.owned_targets.extend(cards.targets.iter().cloned());
        let drawn = (0..cards.targets.len() as u32).map(|n| crate::render::Drawn::owned(first + n));
        rendered.drawn.splice(0..0, drawn);
    }
    if count == 0 {
        return;
    }
    let shift = leading.len();
    for run in &mut rendered.provenance {
        run.rendered.start += shift;
        run.rendered.end += shift;
    }
    rendered.shift_position_layout(shift);
    rendered.text.insert_str(0, &leading);
    rendered
        .source_first_lines
        .splice(0..0, std::iter::repeat_n(None, count));
    rendered
        .source_lines
        .splice(0..0, std::iter::repeat_n(None, count));
    for heading in &mut rendered.headings {
        heading.row += count;
    }
    for block in &mut rendered.code_blocks {
        block.start_row += count;
        block.end_row += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::canvas::{Canvas, Rect};

    fn draw_header(app: &mut App, width: usize) -> Canvas {
        let row = app
            .view
            .plain_rows()
            .position(|row| row.contains("BODY"))
            .unwrap();
        app.set_point_row(row);
        app.top = row;
        let mut canvas = Canvas::new(width, 1);
        app.with_header(|header, app| {
            header.draw(
                app,
                &mut canvas,
                Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 1,
                },
                Instant::now(),
            )
        });
        canvas
    }

    #[test]
    fn plain_generated_headings_need_no_face_preparation_allocation() {
        let node = crate::org_node::OrgNode::new(None, "Plain generated heading");
        let projection =
            crate::org_node::write_document("", [node], 128, crate::org_node::Spacing::Blank);
        let document =
            crate::document::OutlineDocument::from_projection(&crate::mode::ORG_MODE, projection)
                .unwrap();
        let app = App::from_document(&document, Path::new("*generated*"), 54, 30);
        let mut label = String::new();
        app.entry_segment(0, &mut label);
        let mut faces = Vec::new();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            app.entry_faces(0, &label, &mut faces);
        });
        assert!(faces.is_empty());
        assert_eq!(
            allocations, 0,
            "plain text literals need no renderer or canvas"
        );
    }

    #[test]
    fn prepared_units_keep_their_face_in_a_section_header() {
        use crate::document::{OutlineDocument, Projection};
        use crate::mode::SourceFace;
        let text = format!(
            "* Before\nintro\n** Record 1 · 8.30 ms\n{}",
            "BODY\n".repeat(40)
        );
        let start = text.find("ms").unwrap();
        let mut projection = Projection::generated(text.clone(), Vec::new());
        projection.appearance.push(SourceFace {
            start,
            end: start + 2,
            face: faces::STATS_SUMMARY,
            background: Some(faces::ORG_BLOCK),
        });
        let document =
            OutlineDocument::from_projection(&crate::mode::ORG_MODE, projection).unwrap();
        let base = text.find("**").unwrap();
        for width in [100, 54] {
            let mut app = App::from_document(
                &document.section(base..text.len()),
                Path::new("*stats*"),
                width,
                30,
            );
            app.source_byte_base = base;
            app.reflow(width, 30);
            let canvas = draw_header(&mut app, width);
            let label = canvas.row_text(0);
            assert!(label.contains("Record 1 · 8.30 ms"), "{label}");
            let at = label_width(&label[..label.find("ms").unwrap()]);
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[at].fg),
                faces::STATS_SUMMARY.fg
            );
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[at].bg),
                faces::ORG_BLOCK.bg
            );
            assert_ne!(canvas.row(0)[at].fg, canvas.row(0)[at - 2].fg);
        }
    }

    #[test]
    fn visible_inline_markers_keep_faces_across_a_theme_switch() {
        let (theme, problems) = faces::parse_faces_file(
            r##"[themes.changed]
hide-emphasis-markers = false
org-verbatim = { fg = "#123456" }
org-emphasis-marker = { fg = "#6789ab" }
"##,
        );
        assert!(problems.is_empty(), "{problems:?}");
        for width in [100, 54] {
            faces::show_emphasis_markers();
            let text = format!("* Title _under_ =code= pre界\n{}", "BODY\n".repeat(40));
            let mut app = App::new(&text, Path::new("markers.org"), width, 30);
            for changed in [false, true] {
                if changed {
                    faces::activate(&[&theme.themes["changed"]]);
                }
                let mut canvas = draw_header(&mut app, width);
                let label = canvas.row_text(0);
                assert!(label.contains("Title _under_ =code= pre界"), "{label}");
                let under = label_width(&label[..label.find("under").unwrap()]);
                assert_ne!(canvas.row(0)[under].attrs & ov_render::Face::UNDERLINE, 0);
                for (needle, face) in [
                    ("code", faces::ORG_VERBATIM),
                    ("_under", faces::ORG_EMPHASIS_MARKER),
                    ("_ =", faces::ORG_EMPHASIS_MARKER),
                    ("=code", faces::ORG_EMPHASIS_MARKER),
                    ("= pre", faces::ORG_EMPHASIS_MARKER),
                ] {
                    let at = label_width(&label[..label.find(needle).unwrap()]);
                    assert_eq!(canvas.palette.rgb_of(canvas.row(0)[at].fg), face.fg);
                }
                let rect = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 1,
                };
                let now = Instant::now();
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..20 {
                        app.with_header(|header, app| header.draw(app, &mut canvas, rect, now));
                    }
                });
                assert_eq!(allocations, 0, "warm marker-visible header");
            }
        }
        faces::activate(&[]);
    }

    #[test]
    fn document_headers_keep_inline_code_emphasis_and_links() {
        for (path, heading, emphasis, code_face) in [
            (
                "faces.org",
                "* TODO =code= _emphasis_ [[file:a.org][linked]]",
                ov_render::Face::UNDERLINE,
                faces::ORG_VERBATIM,
            ),
            (
                "faces.md",
                "# `code` *emphasis* [linked](a.org)",
                ov_render::Face::ITALIC,
                faces::ORG_CODE,
            ),
        ] {
            for width in [100, 54] {
                let text = format!("{heading}\n{}", "BODY\n".repeat(40));
                let mut app = App::new(&text, Path::new(path), width, 30);
                let mut canvas = draw_header(&mut app, width);
                let label = canvas.row_text(0);
                for (needle, face) in [("code", code_face), ("linked", faces::LINK)] {
                    let at = label_width(&label[..label.find(needle).unwrap()]);
                    assert_eq!(
                        canvas.palette.rgb_of(canvas.row(0)[at].fg),
                        face.fg,
                        "{path}: {needle}"
                    );
                }
                let at = label_width(&label[..label.find("emphasis").unwrap()]);
                let heading = app.view.headings[0].row;
                let mut body = Canvas::new(width, 1);
                body.text(0, 0, app.view.row(heading), width);
                let plain = app.view.plain_row(heading);
                let body_at = label_width(&plain[..plain.find("emphasis").unwrap()]);
                assert_eq!(
                    canvas.row(0)[at].attrs & emphasis,
                    body.row(0)[body_at].attrs & emphasis,
                    "{path}: header preserves the prepared heading's emphasis"
                );
                let now = Instant::now();
                let rect = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 1,
                };
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..20 {
                        app.with_header(|header, app| header.draw(app, &mut canvas, rect, now));
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    fn card_text(properties: &str) -> String {
        format!(
            "#+TITLE: Review\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C776\n:TODO_STATE: STARTED\n{properties}:END:\n* Section\n{}",
            "BODY\n".repeat(60)
        )
    }

    #[test]
    fn card_link_rows_stay_out_of_the_sticky_header() {
        let text = card_text(":GROUPS: C779\n:DEPENDS_ON: C778 C777\n");
        for width in [100, 54] {
            let mut app = App::new(&text, Path::new("notes/C776/index.org"), width, 30);
            let rows = app.plain_rows();
            assert!(rows[1].starts_with("Groups: C779"), "{rows:?}");
            assert!(rows[2].starts_with("Depends on: C778, C777"), "{rows:?}");
            // Scroll so the title rows are above the viewport.
            let canvas = draw_header(&mut app, width);
            assert!(app.top > 2);
            let header = canvas.row_text(0);
            assert!(!header.contains("Groups:"), "{header}");
            assert!(!header.contains("Depends on:"), "{header}");
            assert!(!header.contains("C779"), "{header}");
        }
    }
}
