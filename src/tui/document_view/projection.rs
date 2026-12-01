//! Existing bounded viewport preparation, geometry and relayout methods.
//! Frame policy remains in the existing layout dependencies.

use super::super::keymap::Command;
use super::position::line_at_or_above;
use super::search::DocumentSearchRows;
use super::viewport_preview::PreviewGeometry;
use super::*;
use crate::document::OutlineDocument;
use crate::document::prepared_text::PreparedRevision;
use crate::faces;
use crate::folds::Fold;
use crate::org_scan::{ListItem, fold_hides, indentation};
use crate::position::Affinity;
use crate::render::{RenderInput, RendererImpl, heading_fold_hidden, table_line};
use crate::tui::kill::region::{append, collect_with};
use pere_core::mode::Element;
use std::ops::Range;

/// The largest block a viewport preview extends to keep whole; a larger one
/// is cut as before and the full render supplies it.
const PREVIEW_BLOCK_CAP: usize = 256 * 1024;

pub(super) struct HoverWitness {
    revision: PreparedRevision,
    target: (usize, usize),
    anchor: bool,
    pointer: MouseEvent,
}

/// The inputs of one document render, so a retained render is reused only
/// for identical rows. It names the buffer's prepared revision and section
/// and the window's render width; it holds no point, viewport or window id.
/// The companion tree and link preview reach the rows only through the body
/// width, which `width` already names.
#[derive(Clone, PartialEq)]
pub(in crate::tui) struct RenderKey {
    revision: PreparedRevision,
    /// Byte base and length of the rendered section.
    section: (usize, usize),
    width: usize,
    folds: Folds,
    show_drawers: bool,
    fill_column: usize,
    headings: crate::render::HeadingDisplay,
    theme: u64,
    /// The buffer title, which the leading Org title row shows, hashed.
    title: u64,
}

#[cfg(test)]
pub(in crate::tui) use tests::RenderGate;

/// Window-owned display policy retained across document replacement.
#[derive(Clone)]
pub(in crate::tui) struct WindowSettings {
    frame_id: window::FrameId,
    window_id: window::WindowId,
    source_layout: super::super::line_wrap::Defaults,
    link_preview_space: window::LinkPreviewSpace,
    link_preview_covered: bool,
    link_preview_min_columns: usize,
    recenter: RecenterCycle,
    load_context: Option<Arc<super::super::keymap::registry::Registry>>,
}

impl WindowSettings {
    pub(in crate::tui) fn capture(app: &App) -> Self {
        Self {
            frame_id: app.frame_id,
            window_id: app.window_id,
            source_layout: app.source_layout,
            link_preview_space: app.link_preview_space,
            link_preview_covered: app.link_preview_covered,
            link_preview_min_columns: app.link_preview_min_columns,
            recenter: app.recenter,
            load_context: app.load_context.clone(),
        }
    }

    pub(in crate::tui) fn matches(&self, app: &App) -> bool {
        self.frame_id == app.frame_id
            && self.window_id == app.window_id
            && self.source_layout == app.source_layout
            && self.link_preview_space == app.link_preview_space
            && self.link_preview_covered == app.link_preview_covered
            && self.link_preview_min_columns == app.link_preview_min_columns
            && self.recenter == app.recenter
            && match (&self.load_context, &app.load_context) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }

    pub(in crate::tui) fn apply(&self, app: &mut App) {
        app.frame_id = self.frame_id;
        app.window_id = self.window_id;
        app.configure_source_layout(self.source_layout);
        if let Some(context) = &self.load_context {
            app.configure_registry(context.clone());
        }
        app.link_preview_space = self.link_preview_space;
        app.link_preview_covered = self.link_preview_covered;
        app.link_preview_min_columns = self.link_preview_min_columns;
        app.recenter = self.recenter;
    }
}

/// Window-owned companion and picker settings carried across preparations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) struct CompanionSettings {
    companion_preview: bool,
    tree_share: Option<window::TreeShare>,
    pointer_tree: Option<bool>,
    tree_visible: bool,
    picker_rows: Option<usize>,
    picker_contents_only: bool,
}

impl CompanionSettings {
    pub(in crate::tui) fn capture(app: &App) -> Self {
        Self {
            companion_preview: app.companion_preview,
            tree_share: app.tree_share,
            pointer_tree: app.pointer_tree,
            tree_visible: app.tree_visible,
            picker_rows: app.picker_rows,
            picker_contents_only: app.picker_contents_only,
        }
    }

    pub(in crate::tui) fn apply(self, app: &mut App) {
        app.companion_preview = self.companion_preview;
        app.tree_share = self.tree_share;
        app.pointer_tree = self.pointer_tree;
        app.tree_visible = self.tree_visible;
        app.picker_rows = self.picker_rows;
        app.picker_contents_only = self.picker_contents_only;
    }
}

fn region_rows(
    view: &RenderOutput,
    document: &OutlineDocument,
    base: usize,
    range: &Range<usize>,
) -> Range<usize> {
    let row = |byte, affinity| {
        let point = document.position(byte, affinity)?;
        let point = view
            .nearest_visible_position(document, base, &point)
            .unwrap_or(point);
        view.row_for_position(document, base, &point)
    };
    let first = row(range.start, Affinity::Before).unwrap_or(0);
    let end = row(range.end, Affinity::After).map_or(view.row_count(), |row| row + 1);
    first.min(end)..end
}

impl App {
    pub(in crate::tui) fn region_text(
        &self,
        range: Range<usize>,
        visible: bool,
    ) -> Result<String, String> {
        let document = self.buffer.prepared_document();
        let offsets = &self.facts.source_line_offsets;
        let elements = document.mode().elements();
        let blocks = &self.facts.source_blocks;
        let table_at = |index: usize| {
            let start = offsets[index];
            let end = offsets.get(index + 1).copied().unwrap_or(self.source.len());
            table_line(self.source[start..end].trim())
                && !self.literals.view(start..end).overlaps(0, 1)
                && !blocks
                    .get(
                        blocks
                            .partition_point(|(at, _)| *at <= start)
                            .wrapping_sub(1),
                    )
                    .is_some_and(|(_, end)| start < *end)
        };
        let mut output = String::new();
        let mut cursor = range.start;
        let mut checked_table_end = 0;
        let mut copy = |bytes, classified, context| {
            append(
                &mut output,
                &self.region_text_slice(bytes, visible, classified, context)?,
            )
        };
        let mut item = None;
        let mut drawer = None;
        let mut cursor_context = 0;
        for (index, &start) in offsets
            .iter()
            .enumerate()
            .take_while(|(_, at)| **at + self.source_byte_base < range.end)
        {
            let at = start + self.source_byte_base;
            let mut end = offsets.get(index + 1).copied().unwrap_or(self.source.len());
            if item.is_none_or(|item: ListItem| item.end <= at) {
                item = elements
                    .and_then(|elements| elements.list_items(document, at).first())
                    .copied();
            }
            if elements.is_some_and(|elements| elements.element_at(document, at) == Element::Drawer)
            {
                drawer =
                    fold_hides(&self.source, start, Fold::Drawer).map(|span| (start, span.end));
            }
            let drawer = drawer.filter(|(_, end)| start < *end);
            let context = drawer.map(|(start, _)| start).unwrap_or_else(|| {
                item.map_or(start, |item| {
                    item.offset.saturating_sub(self.source_byte_base)
                })
            });
            if at <= cursor && cursor < end + self.source_byte_base {
                cursor_context = context;
            }
            if end + self.source_byte_base <= cursor {
                continue;
            }
            let table = table_at(index);
            if !table {
                let Some(item) = item else {
                    continue;
                };
                // An unindented single-line item already has complete installed runs.
                if item.end <= end + self.source_byte_base
                    && indentation(&self.source[start..end]).1 == 0
                {
                    continue;
                }
                let item_end = item.end.saturating_sub(self.source_byte_base);
                end = (index + 1..offsets.len())
                    .find(|&next| offsets[next] >= item_end || table_at(next))
                    .map_or(item_end, |next| offsets[next].min(item_end));
            }
            if table && start >= checked_table_end {
                let mut first = index;
                let mut last = index + 1;
                while first > 0 && table_at(first - 1) {
                    first -= 1;
                }
                while last < offsets.len() && table_at(last) {
                    last += 1;
                }
                checked_table_end = offsets.get(last).copied().unwrap_or(self.source.len());
                if checked_table_end - offsets[first] > STAGED_FOLD_BYTES {
                    return Err("Not copied: table exceeds the synchronous render limit".to_owned());
                }
            }
            let selected = (start + self.source_byte_base).max(cursor)
                ..(end + self.source_byte_base).min(range.end);
            if cursor < selected.start {
                copy(cursor..selected.start, false, cursor_context)?;
            }
            copy(
                selected.clone(),
                true,
                if table {
                    drawer.map_or(start, |(start, _)| start)
                } else {
                    context
                },
            )?;
            cursor = selected.end;
        }
        if cursor < range.end {
            copy(cursor..range.end, false, cursor_context)?;
        }
        Ok(output)
    }

    fn region_text_slice(
        &self,
        range: Range<usize>,
        visible: bool,
        classified: bool,
        context: usize,
    ) -> Result<String, String> {
        if self.partial_render {
            return Err("Not copied: document rendering is incomplete".to_owned());
        }
        let document = self.buffer.prepared_document();
        if classified
            && !self.show_drawers
            && document.outline().is_some_and(|outline| {
                let last = |metadata| {
                    outline
                        .range(0..range.start + 1, metadata)
                        .last()
                        .map(|heading| heading.offset)
                };
                last(true) != last(false)
            })
        {
            return Ok(String::new());
        }
        if classified
            && visible
            && self
                .view
                .row_for_line(
                    self.facts
                        .source_line_offsets
                        .partition_point(|at| *at <= context),
                )
                .is_none()
        {
            return Ok(String::new());
        }
        let meets_fold = !visible
            && self.folded.iter().any(|(offset, fold)| {
                let hidden = self
                    .outline
                    .binary_search_by_key(&offset, |heading| heading.offset)
                    .ok()
                    .map(|index| {
                        let end = self
                            .outline
                            .get(self.outline.subtree_end(index))
                            .map_or(self.source.len(), |heading| heading.offset);
                        let body_end = self
                            .outline
                            .get(index + 1)
                            .map_or(end, |heading| heading.offset.min(end));
                        let start = self.source[offset..end]
                            .find('\n')
                            .map_or(end, |at| offset + at + 1);
                        heading_fold_hidden(fold, start.min(body_end)..body_end, end)
                    })
                    .or_else(|| fold_hides(&self.source, offset, fold));
                hidden.is_some_and(|hidden| {
                    hidden.start < hidden.end
                        && hidden.start + self.source_byte_base < range.end
                        && range.start < hidden.end + self.source_byte_base
                })
            });
        let mut expanded = RenderOutput::default();
        let mut base = self.source_byte_base;
        let view = if meets_fold || classified {
            // Complete boundary lines retain inline syntax, as viewport slices do.
            let local = range.start.saturating_sub(base)
                ..range.end.saturating_sub(base).min(self.source.len());
            let mut first = self.source[..local.start]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            let table = classified && table_line(self.source[first..].lines().next().unwrap_or(""));
            first = first.min(context);
            let last = if local.end > first && self.source[..local.end].ends_with('\n') {
                local.end
            } else {
                self.source[local.end..]
                    .find('\n')
                    .map_or(self.source.len(), |at| local.end + at + 1)
            };
            let blocks = &self.facts.source_blocks;
            if let Some(&(start, end)) = blocks.get(
                blocks
                    .partition_point(|(start, _)| *start <= first)
                    .wrapping_sub(1),
            ) && first < end
            {
                first = start;
            }
            let last = self.whole_block_end(first, last, usize::MAX, usize::MAX);
            let last = fold_hides(&self.source, first, Fold::Drawer)
                .map_or(last, |span| last.max(span.end));
            if last - first > STAGED_FOLD_BYTES {
                let context = if classified && !table {
                    "list context"
                } else {
                    "folded region"
                };
                return Err(format!(
                    "Not copied: {context} exceeds the synchronous render limit"
                ));
            }
            base += first;
            let folds = if visible {
                self.folded.window(first..last)
            } else {
                Folds::new()
            };
            let input = RenderInput {
                theme: faces::current(),
                source: &self.source[first..last],
                width: if table {
                    (last - first) * 4 + 16
                } else {
                    window::render_width(self.rendered_width)
                },
                color: true,
                folded: &folds,
                show_drawers: self.show_drawers,
                highlight_source_blocks: false,
                layout: self.paragraph_layout,
                literals: self.literals.view(first..last),
                todo: None,
                meta: self.meta_rows(first == 0 && document.starts_at_body(self.source_byte_base)),
            };
            RendererImpl::<true, true>::default().render_document(
                document,
                base,
                &input,
                &mut expanded,
                None,
                false,
            );
            &expanded
        } else {
            &self.view
        };
        let mut rows = DocumentSearchRows {
            view,
            document,
            base,
            row_range: region_rows(view, document, base, &range),
            permit: None,
        };
        collect_with(&mut rows, document.position_text(), range, |end, start| {
            view.joined_gaps
                .binary_search_by_key(&end, |gap| gap.start)
                .is_ok_and(|index| view.joined_gaps[index].end == start)
        })
    }

    /// Source identity survives relayout; the displayed row tuple does not.
    pub(super) fn capture_link_hover(&self) -> Option<HoverWitness> {
        let (row, start, end) = self.hovered_link?;
        let hit = self
            .view
            .links_on(row)
            .iter()
            .find(|hit| hit.start == start && hit.end == end)?;
        Some(HoverWitness {
            revision: self.buffer.prepared_document().revision(),
            target: (hit.drawn.target.0, hit.drawn.target.1),
            anchor: hit.drawn.anchor,
            pointer: self.hover_pointer?,
        })
    }

    /// Keep a hover only when the same source link remains under the pointer.
    pub(super) fn restore_link_hover(&mut self, witness: Option<HoverWitness>) {
        let hovered = witness.and_then(|witness| {
            if witness.revision != self.buffer.prepared_document().revision() || self.tree_only() {
                return None;
            }
            let layout = self.frame_layout();
            let hit = self.link_span_at_in(
                witness.pointer,
                layout.body_input(window::MouseTarget::Window(layout.window)),
            )?;
            let target = (hit.drawn.target.0, hit.drawn.target.1);
            (target == witness.target && hit.drawn.anchor == witness.anchor)
                .then_some((hit.row, hit.start, hit.end))
        });
        if hovered.is_none()
            && self.hovered_link.is_some()
            && self
                .echo_message
                .as_ref()
                .is_some_and(|echo| echo.kind() == EchoKind::Transient)
        {
            self.echo_message = None;
        }
        self.hovered_link = hovered;
    }

    /// Render a bounded window around the viewport with the new fold and
    /// drawer state, so the change shows before the background render of the
    /// whole file lands. Refuse an anchor above the window, missing structural
    /// or fold context, or unknown rows needed to fill it. Extending the scan
    /// could cover a huge section on UI; the caller retains the previous
    /// projection and carries the landing to the background render instead.
    pub(in crate::tui) fn prepare_viewport_preview(
        &self,
        show_drawers: bool,
        folded: &Folds,
        anchor_source_line: Option<usize>,
    ) -> Option<ViewportPreview> {
        let theme = faces::current();
        let offsets = &self.facts.source_line_offsets;
        // Keep the validated source position, including on wrapped rows that
        // share a source line. Explicit landings supply their own anchor.
        let held = if anchor_source_line.is_some() {
            None
        } else if let Some(preview) = &self.viewport_preview {
            preview.point.clone()
        } else {
            self.exact_point().cloned()
        };
        let source_line_at = |row: usize| {
            self.view
                .source_lines
                .get(row)
                .copied()
                .flatten()
                .or_else(|| {
                    self.view
                        .source_lines
                        .iter()
                        .skip(row)
                        .copied()
                        .flatten()
                        .next()
                })
        };
        let anchor_line = anchor_source_line
            .or_else(|| {
                let preview = self.viewport_preview.as_ref()?;
                if held.is_some() {
                    line_at_or_above(&preview.source_lines, preview.cursor, preview.first_line)
                } else {
                    preview.source_line()
                }
            })
            .or_else(|| {
                if held.is_some() {
                    line_at_or_above(&self.view.source_lines, self.cursor, 1)
                } else {
                    source_line_at(self.cursor)
                }
            })
            .unwrap_or(1)
            .min(offsets.len());
        let top_line = self
            .viewport_preview
            .as_ref()
            .and_then(ViewportPreview::top_source_line)
            .or_else(|| line_at_or_above(&self.view.source_lines, self.top, 1))
            .unwrap_or(anchor_line)
            .min(offsets.len());
        let earliest = top_line.saturating_sub(160).max(1);
        let heading_line = (earliest..=top_line).rev().find(|line| {
            let start = offsets[line - 1];
            let raw = &self.source[start..];
            let stars = raw.bytes().take_while(|byte| *byte == b'*').count();
            stars > 0 && raw.as_bytes().get(stars) == Some(&b' ')
        });
        let top_byte = offsets[top_line - 1];
        let block_start = self
            .facts
            .source_blocks
            .partition_point(|(start, _)| *start <= top_byte)
            .checked_sub(1)
            .and_then(|index| self.facts.source_blocks.get(index))
            .filter(|(_, end)| top_byte < *end)
            .map(|(start, _)| *start);
        let block_line =
            block_start.map(|start| offsets.partition_point(|offset| *offset <= start));
        let block_heading_line = block_start
            .and_then(|start| {
                self.outline
                    .partition_point(|heading| heading.offset <= start)
                    .checked_sub(1)
                    .and_then(|index| self.outline.get(index))
            })
            .map(|heading| offsets.partition_point(|offset| *offset <= heading.offset))
            .filter(|line| block_line.is_some_and(|block_line| block_line - line <= 64));
        // The preview renders no text outside the narrowing, as the full
        // view shows none.
        let narrowing = self.narrowed_source_range();
        let narrowing_line = offsets.partition_point(|offset| *offset <= narrowing.start);
        let first_line = block_heading_line
            .or(block_line)
            .or(heading_line)
            .or_else(|| {
                // A paragraph/list fragment has neither its structural indent
                // nor its wrapping phase. Only a known document/scope start
                // within the bounded scan can replace a missing opener.
                (top_line.saturating_sub(narrowing_line) <= 160).then_some(narrowing_line)
            })?
            .max(narrowing_line);
        if anchor_line < first_line {
            return None;
        }
        let last_line = anchor_line
            .max(top_line)
            .saturating_add(self.viewport_height() * 5 + 100)
            .min(offsets.len());
        let first_byte = offsets[first_line - 1];
        let last_byte = offsets
            .get(last_line)
            .copied()
            .unwrap_or(self.source.len())
            .min(narrowing.end);
        let last_byte = self.whole_block_end(
            first_byte,
            last_byte,
            top_line + self.viewport_height(),
            PREVIEW_BLOCK_CAP,
        );
        // A slice without an element's opener cannot apply that element's
        // fold. Do not expose its body by dropping an earlier item/drawer
        // fold in the same heading. Without a bounded proof of its end, hold
        // the old frame instead of scanning a potentially huge element here.
        let scope = self
            .outline
            .partition_point(|heading| heading.offset <= first_byte)
            .checked_sub(1)
            .and_then(|index| self.outline.get(index))
            .map_or_default(|heading| heading.offset);
        if folded.iter().any(|(offset, _)| {
            scope <= offset
                && offset < first_byte
                && self
                    .outline
                    .binary_search_by_key(&offset, |heading| heading.offset)
                    .map_or(true, |index| self.outline[index].preamble)
        }) {
            return None;
        }
        let local_folds = folded.window(first_byte..last_byte);
        let starts = self
            .buffer
            .prepared_document()
            .starts_at_body(self.source_byte_base)
            && first_byte == 0;
        let width = window::render_width(self.rendered_width);
        let source = &self.source[first_byte..last_byte];
        let input = crate::render::RenderInput {
            theme,
            source,
            width,
            color: true,
            folded: &local_folds,
            show_drawers,
            highlight_source_blocks: false,
            layout: self.paragraph_layout,
            literals: self.literals.view(first_byte..last_byte),
            todo: None,
            meta: self.meta_rows(starts),
        };
        let mut rendered = crate::render::RenderOutput::default();
        let document = self.buffer.prepared_document();
        let base = self.source_byte_base + first_byte;
        crate::render::PositionRenderer::default().render_document(
            document,
            base,
            &input,
            &mut rendered,
            None,
            false,
        );
        let meta_points = (0..rendered.meta_rows)
            .map_while(|row| rendered.row_boundary_position(document, base, row, false))
            .collect();
        let selected = if let Some(point) = &held {
            // Without the point's row the preview proves no landing.
            let document = self.buffer.prepared_document();
            rendered.row_for_position(document, self.source_byte_base + first_byte, point)?
        } else {
            let local_line = anchor_line - first_line + 1;
            rendered
                .first_row_at_or_after(local_line)
                .unwrap_or(rendered.source_lines.len().saturating_sub(1))
        };
        let screen_offset = self.viewport_preview.as_ref().map_or_else(
            || {
                self.cursor
                    .saturating_sub(self.frame_layout().content_top(self.top))
            },
            ViewportPreview::screen_offset,
        );
        let mut top = selected as isize - screen_offset as isize;
        let mut point_first = false;
        if show_drawers != self.show_drawers {
            let from_start = self
                .viewport_preview
                .as_ref()
                .map_or(self.top == 0, |preview| preview.top <= 0);
            top = self.drawer_toggle_top(from_start, selected, top.max(0) as usize) as isize;
            point_first = from_start && top > 0;
        }
        if first_byte == narrowing.start {
            // The complete view cannot scroll above its document/scope start.
            top = top.max(0);
        } else if top < 0 {
            // Earlier rows are outside this bounded render, not blank padding.
            return None;
        }
        if last_byte == narrowing.end {
            // The bounded render reaches the true end, so use the final
            // window's padding clamp rather than retaining a stale offset.
            top = top.min(super::super::eof_max_top(
                0,
                rendered.source_lines.len(),
                self.viewport_height(),
            ) as isize);
        } else if top + self.viewport_height() as isize > rendered.source_lines.len() as isize {
            // A fold may hide the rest of this slice. Its missing following
            // rows are unknown, not blank viewport padding.
            return None;
        }
        let source_lines: Vec<Option<usize>> = rendered
            .source_lines
            .iter()
            .copied()
            .map(|line| line.map(|line| line + first_line - 1))
            .collect();
        let header_end = self.preview_header_end(
            show_drawers,
            &narrowing,
            first_byte..last_byte,
            &rendered.headings,
            &source_lines,
        );
        Some(ViewportPreview {
            lines: rendered.text.lines().map(str::to_owned).collect(),
            source_lines,
            header_end,
            code_work: super::highlighting::CodeWorkset::with_theme(theme),
            highlighted_code: std::iter::repeat_with(|| None)
                .take(rendered.code_blocks.len())
                .collect(),
            code_blocks: std::mem::take(&mut rendered.code_blocks),
            projection: rendered,
            source_start: first_byte,
            first_line,
            source_end: last_byte,
            render_width: window::render_width(self.rendered_width),
            cursor: selected,
            point: held,
            meta_points,
            top,
            wheel_scrolled: false,
            point_first,
        })
    }

    /// Where the window starts after the metadata toggle (`d`) put point on
    /// `point_row` of the new rows. A window that started at the beginning
    /// of the document (`from_start`) keeps the beginning in view when it
    /// and point both fit; otherwise point's row is the first body row.
    /// `offset_top` is the start that keeping point's screen row would give,
    /// which is what a window farther down the document keeps. The one rule
    /// of the immediate toggle and of the preview of a staged one.
    pub(in crate::tui) fn drawer_toggle_top(
        &self,
        from_start: bool,
        point_row: usize,
        offset_top: usize,
    ) -> usize {
        if !from_start {
            return offset_top;
        }
        if point_row < self.viewport_height() {
            0
        } else {
            point_row
        }
    }

    /// [`ViewportPreview::header_end`] for a preview of the source `slice`,
    /// whose bounded render drew `headings` and `rows` (as source lines of
    /// the whole file): the end of the opening rows of the first heading the
    /// landed window shows, found by the window's own rule
    /// (`initial_headerless_end`): the narrowed heading, or the first
    /// rendered heading. The buffer's headings under `show_drawers` only
    /// say whether one the landed window shows lies above the slice, which
    /// the bounded render cannot see.
    fn preview_header_end(
        &self,
        show_drawers: bool,
        narrowing: &std::ops::Range<usize>,
        slice: std::ops::Range<usize>,
        headings: &[crate::render::HeadingRow],
        rows: &[Option<usize>],
    ) -> Option<usize> {
        let base = self.source_byte_base;
        let above = match self.narrowed_to {
            Some(offset) => offset < slice.start,
            None => self
                .buffer
                .prepared_document()
                .outline()
                .is_some_and(|facts| {
                    facts
                        .range(base + narrowing.start..base + slice.start, show_drawers)
                        .next()
                        .is_some()
                }),
        };
        if above {
            return None;
        }
        let first = match self.narrowed_to {
            Some(offset) => headings
                .iter()
                .find(|heading| heading.offset + slice.start == offset),
            None => headings.first(),
        };
        let Some(first) = first else {
            // Every row of the preview is above the first heading.
            return Some(usize::MAX);
        };
        let line = self
            .facts
            .source_line_offsets
            .partition_point(|&start| start <= first.offset + slice.start);
        Some(super::chrome::opening_rows_end(
            rows,
            first.row,
            line,
            slice.end != narrowing.end,
        ))
    }

    /// Where a viewport preview ending at `last_byte` ends so that no block
    /// is cut in two: before a block that starts below the visible rows
    /// (`visible_end_line` bounds them), after one that starts within them,
    /// as long as that block is no larger than `block_cap`. A block
    /// cut in two would render as plain text, with no code-block frame.
    fn whole_block_end(
        &self,
        first_byte: usize,
        last_byte: usize,
        visible_end_line: usize,
        block_cap: usize,
    ) -> usize {
        let blocks = &self.facts.source_blocks;
        let Some(&(start, end)) = blocks
            .partition_point(|(start, _)| *start < last_byte)
            .checked_sub(1)
            .and_then(|index| blocks.get(index))
            .filter(|(_, end)| last_byte < *end)
        else {
            return last_byte;
        };
        let offsets = &self.facts.source_line_offsets;
        let start_line = offsets.partition_point(|offset| *offset <= start);
        if start_line > visible_end_line && start > first_byte {
            start
        } else if end - start <= block_cap {
            end.min(self.narrowed_source_range().end).max(last_byte)
        } else {
            last_byte
        }
    }

    /// A fold command's `folded` as the change a large buffer stages in the
    /// background, anchored where point lands under them (`landing`), as
    /// when they apply at once; `None` when it changes no fold, or the
    /// buffer is small enough to fold at once.
    pub(in crate::tui) fn staged_fold_change(
        &self,
        folded: Folds,
        landing: FoldLanding,
    ) -> Option<(bool, Folds, Option<usize>)> {
        if self.source.len() <= STAGED_FOLD_BYTES
            || self.search().is_some()
            || folded == self.folded
        {
            return None;
        }
        let source_line = match landing {
            FoldLanding::Heading => {
                let row = self
                    .landing_heading(&folded)
                    .and_then(|index| self.shown_heading(self.outline[index].offset))
                    .map_or(self.cursor, |heading| heading.row);
                self.view.source_lines.get(row)
            }
            // The row's first line: a folded item keeps only that one.
            FoldLanding::Point => self.view.source_first_lines.get(self.cursor),
        }
        .copied()
        .flatten();
        Some((self.show_drawers, folded, source_line))
    }

    #[cfg(test)]
    pub(in crate::tui) fn viewport_change(
        &mut self,
        key: KeyEvent,
    ) -> Option<(bool, Folds, Option<usize>)> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let command = match (key.modifiers, key.code) {
            (KeyModifiers::ALT, KeyCode::Left) => Command::UnfoldChildren,
            (KeyModifiers::ALT, KeyCode::Right) => Command::FoldChildren,
            (KeyModifiers::NONE, KeyCode::Char('d')) => Command::ToggleDrawers,
            (KeyModifiers::NONE, KeyCode::Enter) => Command::ToggleFold,
            (KeyModifiers::NONE, KeyCode::Left) => Command::FoldEntry,
            (KeyModifiers::NONE, KeyCode::Right) => Command::UnfoldEntry,
            _ => return None,
        };
        self.viewport_command(command)
    }

    /// Return a staged visibility change for a named command, using the same
    /// fold and drawer calculations as the key adapter above.
    pub(in crate::tui) fn viewport_command(
        &mut self,
        command: Command,
    ) -> Option<(bool, Folds, Option<usize>)> {
        self.refresh_buffer_state();
        if self.source.len() <= STAGED_FOLD_BYTES || self.search().is_some() {
            return None;
        }
        if matches!(command, Command::FoldChildren | Command::UnfoldChildren) {
            if self.tree_only() {
                return None;
            }
            let folded = self.child_folds(
                self.outline_index_at_cursor(),
                command == Command::FoldChildren,
            )?;
            return self.staged_fold_change(folded, FoldLanding::Heading);
        }
        if command == Command::ToggleDrawers {
            let (show, folded) = self.toggled_drawers();
            return Some((show, folded, None));
        }
        let fold = match command {
            Command::ToggleFold => None,
            Command::FoldEntry => Some(true),
            Command::UnfoldEntry => Some(false),
            _ => return None,
        };
        let mut folded = self.folded.clone();
        let heading = self.heading_at_cursor()?;
        let offset = heading.offset;
        let source_line = self.view.source_lines.get(heading.row).copied().flatten();
        folded
            .toggle(offset, fold)
            .then_some((self.show_drawers, folded, source_line))
    }

    /// Move only the bounded preview while the complete projection prepares.
    pub(in crate::tui) fn preview_command(&mut self, command: Command) -> bool {
        let Some(mut preview) = self.preview_window() else {
            return false;
        };
        let motion = match command {
            Command::Recenter | Command::RecenterOrReload => {
                preview.recenter();
                return true;
            }
            Command::LineDown => Move::Lines(1),
            Command::LineUp => Move::Lines(-1),
            Command::PageDown => Move::Page,
            Command::HalfPageDown => Move::HalfPages(1),
            Command::HalfPageUp => Move::HalfPages(-1),
            Command::Start => Move::Start,
            Command::End => Move::End,
            _ => return false,
        };
        preview.recenter.reset();
        preview.apply_move(motion);
        true
    }

    #[cfg(test)]
    pub(in crate::tui) fn preview_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let Some(mut preview) = self.preview_window() else {
            return false;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
            preview.recenter();
            return true;
        }
        if !key.modifiers.is_empty() {
            return false;
        }
        preview.recenter.reset();
        match key.code {
            KeyCode::Char('k') => preview.move_point(1),
            KeyCode::Char('j') => preview.move_point(-1),
            code => match scroll_key_move(code) {
                Some(motion) => preview.apply_move(motion),
                None => return false,
            },
        }
        true
    }

    pub(in crate::tui) fn preview_mouse_in(
        &mut self,
        mouse: MouseEvent,
        body: Option<window::InputRegion>,
    ) -> bool {
        let click_mark = (mouse.kind == MouseEventKind::Down(MouseButton::Left))
            .then(|| self.current_mark())
            .flatten();
        let offset =
            body.and_then(|body| body.content_offset(mouse.column as usize, mouse.row as usize));
        if let Some(direction) = wheel_direction(mouse.kind) {
            let Some(mut preview) = self.preview_window() else {
                return false;
            };
            preview.scroll(direction);
            return true;
        }
        let Some(preview) = self.viewport_preview.as_mut() else {
            return false;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if offset.is_some() => {
                let index = preview.top + offset.unwrap().1 as isize;
                if index >= 0 && (index as usize) < preview.lines.len() {
                    preview.set_cursor(index as usize);
                    preview.wheel_scrolled = false;
                }
                mark_state::jump_from(self, click_mark);
            }
            _ => return false,
        }
        true
    }

    #[cfg(test)]
    pub(in crate::tui) fn preview_mouse(&mut self, mouse: MouseEvent) -> bool {
        self.preview_mouse_in(
            mouse,
            self.frame_layout()
                .body_input(window::MouseTarget::Window(self.frame_layout().window)),
        )
    }

    /// Every path that replaces this view with a fresh render of its buffer
    /// (a background render, a `*log*` refresh) calls this once `next.cursor`
    /// is placed: the current line is window state and survives the render.
    pub(in crate::tui) fn carry_current_line(&self, next: &mut App) {
        next.current_line_highlight = self
            .current_line_highlight
            .observed_at(self.cursor, self.line_context())
            .carried_to(next.cursor);
    }

    /// Every path that replaces this view in place with a fresh one of the
    /// same buffer calls this or [`App::carry_window_state`]: the window it is
    /// shown in keeps what it owns. A fresh view otherwise names the first
    /// window, and the presented layout would route the window's input to that
    /// one (C675), and it would show default display settings (C680).
    ///
    /// Carried here, because the window owns them and no rebuild changes them:
    /// - `frame_id` and `window_id`: which window this is;
    /// - `source_layout`: the session wrapping defaults, also pushed to the
    ///   entry window and the link companion of `next`, so call this after
    ///   `next.link_preview` is in place;
    /// - `link_preview_space`, `link_preview_covered` and
    ///   `link_preview_min_columns`: where the lower preview goes and
    ///   whether it fits;
    /// - `recenter`: the `C-l` cycle.
    /// - `load_context`: the session snapshot for entry and link companions.
    ///
    /// Not carried: everything derived from the document or its projection
    /// (`source`, `view`, `folded`, outline and tree rows, search state,
    /// `cursor`, `top`, `point` and `visual_point`, `cursor_visibility`, which
    /// follows the point), buffer-owned state (`paragraph_layout` and its fill
    /// column live with the buffer), and state that describes one prepared
    /// document (`link_preview` itself, a companion over the old text, which a
    /// refresh must close; the adoption of a prepared projection hands it over
    /// separately, as it does `action_preview_point`). The point and current
    /// line go through their own paths and [`App::carry_current_line`].
    pub(in crate::tui) fn carry_window_settings(&self, next: &mut App) {
        WindowSettings::capture(self).apply(next);
    }

    /// For rebuilds that start from a fresh view, not a worker-prepared one:
    /// [`App::carry_window_settings`] plus the tree and menu display the
    /// window owns, `companion_preview`, `tree_share`, `pointer_tree`,
    /// `tree_visible`, `picker_rows` and `picker_contents_only`, with the tree
    /// rows built again over the new outline. A prepared projection takes
    /// those from the capture its worker rebuilt them for, which can differ
    /// from this view's by the time it is adopted, so adoption calls only the
    /// settings.
    pub(in crate::tui) fn carry_window_state(&mut self, next: &mut App) {
        self.carry_window_state_checked(next, || Ok(()))
            .expect("synchronous window transfer cannot be cancelled");
    }

    pub(in crate::tui) fn carry_window_state_checked(
        &mut self,
        next: &mut App,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.carry_window_settings(next);
        CompanionSettings::capture(self).apply(next);
        // The tree moves over whole, with its shown state, origin and
        // selection, and the shared cache refresh rebuilds its rows over the
        // new outline, mapping unique identities with source-anchor fallback. A generation
        // no outline has makes it stale.
        if let Some(mut tree) = self.tree_cache.take() {
            let old_keys: Vec<_> = self.outline.iter().map(OutlineItem::identity).collect();
            let new_keys: Vec<_> = next.outline.iter().map(OutlineItem::identity).collect();
            let selected = tree.projection.node(tree.cursor).unwrap_or(old_keys.len());
            let previewed = tree
                .state
                .previewed
                .and_then(|entry| tree.projection.node(entry))
                .unwrap_or(old_keys.len());
            let matches = crate::position::unique_matches_checked(
                &old_keys,
                &new_keys,
                [selected, previewed].into_iter(),
                &mut check,
            )?;
            let mapped = (matches[0], matches[1]);
            tree.generation = u64::MAX;
            next.tree_cache = Some(tree);
            next.refresh_tree_cache_mapped(Some(mapped));
            // A menu over the contents skips the refresh; a tree over the old
            // outline must not stay.
            if next
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.generation == u64::MAX)
            {
                next.tree_cache = None;
            }
            next.prepare_tree_rows();
        }
        Ok(())
    }

    pub(in crate::tui) fn frame_layout(&self) -> window::FrameLayout {
        self.layout_for_size(ScreenSize {
            width: self.width,
            height: self.height,
        })
    }

    pub(in crate::tui) fn layout_for_size(&self, size: ScreenSize) -> window::FrameLayout {
        self.layout_with_tree(
            size,
            self.tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.shown),
        )
    }

    /// [`Self::layout_for_size`] with the tree summoned (`tree_shown`) or not.
    fn layout_with_tree(&self, size: ScreenSize, tree_shown: bool) -> window::FrameLayout {
        let request = self.layout_request(size, tree_shown);
        if let Some(preview) = &self.viewport_preview {
            return self.preview_layout(request, preview);
        }
        let inputs = self.layout_inputs(request);
        self.layout_cache.get(inputs.into(), || {
            let layout = window::ResponsivePolicy::resolve(request);
            layout
                .with_initial_header(
                    self.initial_headerless_end(layout.rects.body.width),
                    self.top,
                )
                .with_preview_chrome(inputs.headerless)
        })
    }

    /// The window's layout while `preview` stands in, uncached: built as
    /// [`Self::layout_with_tree`] builds the window's own, with the
    /// preview's top and header boundary.
    // Cold and out of line, so the common path above stays small enough to
    // inline into every motion primitive (fast-build guard, C1195).
    #[cold]
    #[inline(never)]
    fn preview_layout(
        &self,
        request: window::LayoutRequest,
        preview: &ViewportPreview,
    ) -> window::FrameLayout {
        self.preview_geometry_for(request)
            .frame(usize::try_from(preview.top).unwrap_or_default())
    }

    /// [`PreviewGeometry`] for this window at its current size.
    pub(in crate::tui) fn preview_geometry(&self) -> PreviewGeometry {
        let tree_shown = self
            .tree_cache
            .as_ref()
            .is_some_and(|tree| tree.state.shown);
        self.preview_geometry_for(self.layout_request(
            ScreenSize {
                width: self.width,
                height: self.height,
            },
            tree_shown,
        ))
    }

    fn preview_geometry_for(&self, request: window::LayoutRequest) -> PreviewGeometry {
        let base = window::ResponsivePolicy::resolve(request);
        PreviewGeometry {
            base,
            header_end: self.initial_headerless_end(base.rects.body.width),
            headerless: self.layout_inputs(request).headerless,
        }
    }

    pub(in crate::tui) fn layout_request(
        &self,
        size: ScreenSize,
        tree_shown: bool,
    ) -> window::LayoutRequest {
        let external_menu = self.picker_rows.is_some();
        let mut request = window::LayoutRequest::for_screen(
            size,
            window::PanelSpace {
                active: self.search().is_some() || self.tree_search().is_some() || external_menu,
                capacity: self
                    .picker_rows
                    .map_or_else(|| self.search_capacity(), window::CandidateCapacity::Exact),
            },
            window::BodyMinimum(1),
            !(external_menu && self.picker_contents_only) && (self.companion_preview || tree_shown),
        )
        .focused(self.tree_only());
        request.window = self.window_id;
        request.frame = self.frame_id;
        request.tree_share = self.tree_share;
        request.link_preview_min_columns = self.link_preview_min_columns;
        request.link_preview = if self.link_preview_covered || self.picker_rows.is_some() {
            window::LinkPreviewSpace::Disabled
        } else {
            self.link_preview_space
        };
        request
    }

    pub(in crate::tui) fn layout_inputs(
        &self,
        request: window::LayoutRequest,
    ) -> super::super::header_line::HeaderInputs {
        super::super::header_line::HeaderInputs {
            offset: self.cursor,
            top: self.top,
            projection: self.view.position_layout(),
            outline: self.outline_generation,
            folds: self.fold_generation,
            narrowing: self
                .narrowed_to
                .map(|offset| (offset, self.source_byte_base)),
            theme: crate::faces::generation(),
            geometry: request.into(),
            pending: self.viewport_preview.is_some(),
            headerless: (self.picker_rows.is_some() && self.picker_contents_only)
                || self
                    .entries
                    .as_ref()
                    .is_some_and(super::super::entry_view::EntryWindow::headerless),
        }
    }

    /// The window-local screen row that draws contents row `row`: the
    /// header, when shown, covers the first logical row.
    #[cfg(test)]
    pub(in crate::tui) fn screen_row(&self, row: usize) -> usize {
        let layout = self.frame_layout();
        row - layout.content_top(self.top) + layout.rects.body.y
    }

    pub(in crate::tui) fn viewport_height(&self) -> usize {
        self.frame_layout().rects.body.height
    }

    pub(in crate::tui) fn search_rows(&self) -> usize {
        self.search_rows_for_height(self.height)
    }

    pub(in crate::tui) fn search_rows_for_height(&self, height: usize) -> usize {
        window::ResponsivePolicy::candidate_rows(height, self.search_capacity())
    }

    fn search_capacity(&self) -> window::CandidateCapacity {
        match self.search() {
            Some(search) if search.mode == SearchMode::Headings => {
                window::CandidateCapacity::HalfFrame
            }
            Some(_) => window::CandidateCapacity::LineMatches,
            None => window::CandidateCapacity::Exact(0),
        }
    }

    /// Whether the view was styled with the active theme and the session's
    /// heading display.
    pub(in crate::tui) fn styled_as_session(&self) -> bool {
        self.theme_generation == faces::generation()
            && self.paragraph_layout.headings() == crate::render::heading_display()
    }

    /// Renders the view again at its size if it was styled with another
    /// theme or heading display than the session's. A swap is a user
    /// action: the one synchronous render is its cost; frames without one
    /// compare two numbers.
    pub(in crate::tui) fn restyle(&mut self) -> bool {
        if self.styled_as_session() {
            return false;
        }
        self.viewport_preview = None;
        self.reflow(self.width, self.height);
        true
    }

    pub(in crate::tui) fn reflow(&mut self, width: usize, height: usize) {
        self.reflow_with_projection(width, height, None);
    }

    /// Reuse only a fully indexed, producer-proved worker projection. Geometry
    /// and window bookkeeping still pass through the ordinary reflow path.
    pub(super) fn reflow_with_projection(
        &mut self,
        width: usize,
        height: usize,
        prepared: Option<SharedRender>,
    ) {
        self.reflow_with_projection_in(width, height, prepared, faces::current());
    }

    pub(super) fn reflow_with_projection_in(
        &mut self,
        width: usize,
        height: usize,
        prepared: Option<SharedRender>,
        theme: &'static faces::ResolvedTheme,
    ) {
        self.reflow_with_options(width, height, prepared, false, theme);
    }

    pub(super) fn reflow_preview(&mut self, width: usize, height: usize) {
        self.reflow_with_options(width, height, None, true, faces::current());
    }

    fn reflow_with_options(
        &mut self,
        width: usize,
        height: usize,
        prepared: Option<SharedRender>,
        bounded: bool,
        theme: &'static faces::ResolvedTheme,
    ) {
        let hovered = self.capture_link_hover();
        let precise_point = self.source_point().cloned();
        if let Some(point) = precise_point.as_ref() {
            self.cursor_visibility
                .capture_before_projection(super::super::cell_map::Hit {
                    byte: point.byte(),
                    affinity: point.affinity(),
                });
        }
        self.synchronize_buffer_state();
        let body = self
            .layout_for_size(ScreenSize { width, height })
            .rects
            .body;
        let body_width = body.width;
        let render_width = window::render_width(body_width);
        self.rendered_width = body_width;
        self.rendered_height = height;
        let previous_occurrence = self
            .search()
            .and_then(|search| search.session.selected_anchors.clone());
        let previous_occurrence_state = self.search().map(|search| {
            (
                search.occurrences.state(),
                search.occurrences.occurrences.len(),
            )
        });
        let anchor_line = self.search().and_then(|search| {
            self.view
                .source_lines
                .get(search.line_anchor)
                .copied()
                .flatten()
        });
        let layout = self.paragraph_layout.with_session_headings();
        let same_theme = self.theme_generation == theme.generation();
        // The whole-buffer rows depend on the width, the heading display and
        // the theme's layout settings (hidden emphasis markers).
        if self.width != width
            || self.paragraph_layout.headings() != layout.headings()
            || !same_theme
        {
            self.full_plain_lines.clear();
        }
        #[cfg(test)]
        {
            self.reflows += 1;
        }
        self.paragraph_layout = layout;
        self.width = width;
        self.height = height;
        self.theme_generation = theme.generation();
        // Only rows rendered here carry a key: a prepared projection's
        // inputs are its producer's to vouch for.
        self.view_key = match prepared {
            Some(prepared) => {
                self.view = prepared;
                self.partial_render = false;
                None
            }
            None => {
                self.render_rows(render_width, bounded.then_some(body.height), theme);
                self.partial_render = bounded && self.view.row_count() >= body.height;
                (!bounded).then(|| self.render_key_in(render_width, theme))
            }
        };
        self.fallback_unreported = self
            .view
            .fallback
            .is_some_and(|refused| refused.offset.is_some());
        // A block highlighted before keeps its rows when only its place
        // changed (a fold elsewhere, or of another block): same bytes,
        // width and faces. Both lists are in source order.
        let mut previous = std::mem::take(&mut self.highlighted_code)
            .into_iter()
            .flatten()
            .filter(|_| same_theme)
            .peekable();
        self.highlighted_code = self
            .view
            .code_blocks
            .iter()
            .map(|span| {
                while previous
                    .next_if(|cache| cache.start_byte() < span.start_byte())
                    .is_some()
                {}
                previous
                    .next_if(|cache| cache.start_byte() == span.start_byte())
                    .and_then(|cache| cache.moved(*span, render_width))
            })
            .collect();
        self.code_work.theme = Some(theme);
        self.code_work.reset(&self.highlighted_code);
        self.prefetch_top = usize::MAX;
        self.prefetch_cursor = 0;
        self.layout_matches = None;
        self.cursor = self.cursor.min(self.view.row_count().saturating_sub(1));
        if let Some(mode) = self.search().map(|s| s.mode) {
            if mode == SearchMode::Lines && crate::worker::WorkerPermit::current().is_some() {
                let (start, end) = self.content_range();
                let mut matches = Vec::new();
                let origin = anchor_line
                    .and_then(|line| self.view.first_row_at_or_after(line))
                    .unwrap_or(self.search().unwrap().line_anchor);
                let origin_boundary = precise_point
                    .as_ref()
                    .and_then(|point| {
                        self.view.presented_boundary_for_position(
                            self.buffer.prepared_document(),
                            self.source_byte_base,
                            point,
                        )
                    })
                    .unwrap_or((origin, 0));
                let mut session = std::mem::take(&mut self.search_mut().unwrap().session);
                let mut corpus = super::search::DocumentSearchRows {
                    view: &self.view,
                    document: self.buffer.prepared_document(),
                    base: self.source_byte_base,
                    row_range: start..end,
                    permit: None,
                };
                session
                    .rebuild_from(
                        &mut corpus,
                        origin_boundary,
                        crate::tui::search_ui::RebuildPurpose::ProjectionReplacement,
                        &crate::worker::WorkerPermit::current()
                            .expect("document projection search is worker-owned"),
                    )
                    .expect("document reflow cannot be cancelled");
                matches.clear();
                matches.extend_from_slice(session.candidate_rows());
                if let Some((old_start, old_end)) = previous_occurrence {
                    session
                        .restore_unique_occurrence(
                            &mut corpus,
                            &(old_start, old_end),
                            previous_occurrence_state,
                            || Ok(()),
                        )
                        .expect("document reflow cannot be cancelled");
                }
                let occurrences = &session.occurrences;
                if let Some(selected) = occurrences.selected() {
                    self.cursor = selected.row;
                }
                let search = self.search_mut().unwrap();
                search.matches = matches;
                search.session = session;
                search.line_anchor = origin;
            } else if mode == SearchMode::Lines {
                self.request_search_work();
            } else if let Some(item) = self.search().and_then(|s| s.matches.get(s.selected)) {
                let offset = self.outline[*item].offset;
                if let Some(row) = self.shown_heading(offset).map(|heading| heading.row) {
                    self.cursor = row;
                }
            }
        }
        if let Some(position) = precise_point
            && let Some(row) = self.view.row_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                &position,
            )
        {
            self.cursor = row;
            self.point = Some(position);
        }
        if self.point.is_none() {
            self.set_point_row(self.cursor);
        }
        self.update_narrow_range();
        self.keep_point_visible();
        self.refresh_tree_cache();
        if self.tree_only() {
            self.prepare_tree_rows();
        }
        self.restore_link_hover(hovered);
    }

    /// Every input that decides this window's rows at `render_width`. Equal
    /// keys render equal rows, so a key names a retained render exactly.
    /// Building one allocates nothing.
    pub(in crate::tui) fn render_key(&self, render_width: usize) -> RenderKey {
        self.render_key_in(render_width, faces::current())
    }

    fn render_key_in(
        &self,
        render_width: usize,
        theme: &'static faces::ResolvedTheme,
    ) -> RenderKey {
        use std::hash::{Hash, Hasher};
        let layout = self.paragraph_layout.with_session_headings();
        let mut title = std::collections::hash_map::DefaultHasher::new();
        self.buffer.title().hash(&mut title);
        RenderKey {
            revision: self.buffer.prepared_document().revision(),
            section: (self.source_byte_base, self.source.len()),
            width: render_width,
            folds: self.folded.clone(),
            show_drawers: self.show_drawers,
            fill_column: layout.fill_column(),
            headings: layout.headings(),
            theme: theme.generation(),
            title: title.finish(),
        }
    }

    /// The metadata rows of a render from this buffer's first byte, when
    /// `starts` says it begins there. They read the buffer's generated
    /// text, so a slice of any length shows them.
    fn meta_rows(&self, starts: bool) -> Option<crate::render::MetaRows<'_>> {
        if !starts {
            return None;
        }
        crate::render::MetaRows::of(self.buffer.prepared_document())
    }

    /// Render this window's source at `render_width`, in place: into the
    /// window's own rows and arenas when it alone holds them, otherwise into
    /// fresh rows, leaving the shared render untouched.
    fn render_rows(
        &mut self,
        render_width: usize,
        row_limit: Option<usize>,
        theme: &'static faces::ResolvedTheme,
    ) {
        #[cfg(test)]
        if let Some(gate) = &self.render_gate {
            gate.production();
        }
        let starts = self
            .buffer
            .prepared_document()
            .starts_at_body(self.source_byte_base);
        if Arc::get_mut(&mut self.view).is_none() {
            self.view = super::empty_render();
        }
        // Through the buffer field alone, so the rows may borrow it while
        // the renderer and view are lent mutably.
        let meta = starts
            .then(|| crate::render::MetaRows::of(self.buffer.prepared_document()))
            .flatten();
        let view = Arc::get_mut(&mut self.view).expect("unshared rows");
        self.renderer.render_document(
            self.buffer.prepared_document(),
            self.source_byte_base,
            &crate::render::RenderInput {
                theme,
                source: &self.source,
                width: render_width,
                color: true,
                folded: &self.folded,
                show_drawers: self.show_drawers,
                highlight_source_blocks: false,
                layout: self.paragraph_layout,
                literals: self.literals.view(0..self.source.len()),
                todo: None,
                meta,
            },
            view,
            row_limit,
            true,
        );
        view.prepare_source_appearance(self.buffer.prepared_document(), self.source_byte_base);
    }

    /// Prepare immutable rows once per key on workers, then fit this shell.
    pub(super) fn prepare_retained_render(
        &mut self,
        width: usize,
        height: usize,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<(), String> {
        self.synchronize_buffer_state();
        let body = self
            .layout_for_size(ScreenSize { width, height })
            .rects
            .body
            .width;
        let theme = faces::current();
        let key = self.render_key_in(window::render_width(body), theme);
        let cache = self.buffer.renders.clone();
        #[cfg(test)]
        if let Some(gate) = &self.render_gate {
            gate.attempt();
        }
        let ready = cache.prepare(key.clone(), permit, || {
            self.reflow_with_options(width, height, None, false, theme);
            let rows = std::mem::replace(&mut self.view, super::empty_render());
            Arc::try_unwrap(rows).map_err(|_| "render unexpectedly shared".to_owned())
        })?;
        self.reflow_with_options(width, height, Some(ready), false, theme);
        self.view_key = Some(key);
        Ok(())
    }

    /// Retain this window's rows in the buffer's renders, where a later
    /// geometry fit of any window of the buffer can adopt them.
    pub(in crate::tui) fn retain_render(&self) {
        if let Some(key) = &self.view_key {
            self.buffer.renders.remember(key.clone(), self.view.clone());
        }
    }

    /// Fit this window to its recorded geometry from the buffer's retained
    /// render of the same key, as a worker geometry stage would: point and the
    /// viewport are captured before and placed on the new rows by the same
    /// code (`GeometryRows`), so point keeps its screen row and a
    /// wheel-scrolled viewport its top line. The rows being replaced are retained first, so returning to this
    /// geometry adopts them too. Probes without waiting; false when no ready
    /// render matches.
    pub(in crate::tui) fn adopt_retained_render(&mut self) -> bool {
        self.synchronize_buffer_state();
        self.retain_render();
        let body = self.frame_layout().rects.body.width;
        let theme = faces::current();
        let key = self.render_key_in(window::render_width(body), theme);
        let Some(ready) = self.buffer.renders.get(&key) else {
            return false;
        };
        let rows = super::reload::GeometryRows::capture(self);
        self.reflow_with_projection_in(self.width, self.height, Some(ready), theme);
        rows.restore(self);
        self.view_key = Some(key);
        true
    }

    /// Start rendering, in the background, the rows this window shows once
    /// its tree is summoned beside it, so the first show adopts them as a
    /// later one does. Called after each presented frame of the selected
    /// window; it decides once per settled geometry: when the window is
    /// loaded and has no stage, search or picker in flight. Nothing starts
    /// when the tree is shown, when the window cannot fit it beside the
    /// contents (the tree then takes the whole window), or when the buffer
    /// already retains that render.
    pub(in crate::tui) fn prepare_tree_width(&mut self) {
        if !matches!(self.tree_width, super::TreeWidthRender::Waiting)
            || self.loading.is_some()
            || self.pending_view.is_some()
            || self.viewport_preview.is_some()
            || self.stage_start.is_some()
            || self.search().is_some()
            || self.picker_rows.is_some()
        {
            return;
        }
        self.tree_width = super::TreeWidthRender::Settled { _job: None };
        if self.companion_preview
            || self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.shown)
        {
            return;
        }
        let size = ScreenSize {
            width: self.width,
            height: self.height,
        };
        let layout = self.layout_with_tree(size, true);
        if layout.companion.is_none() {
            return;
        }
        let body = layout.rects.body.width;
        if self
            .buffer
            .renders
            .get(&self.render_key(window::render_width(body)))
            .is_some()
        {
            return;
        }
        self.tree_width = super::TreeWidthRender::Settled {
            _job: Some(super::super::preparation::spawn_tree_width_render(
                self, body,
            )),
        };
    }

    /// Whether the rows on hand were laid out for another body size, so the
    /// view waits for the background stage that [`Self::record_resize`] began.
    pub(in crate::tui) fn reflow_pending(&self) -> bool {
        self.rendered_width != self.frame_layout().rects.body.width
            || self.rendered_height != self.height
    }

    pub(in crate::tui) fn record_resize(&mut self, width: usize, height: usize) {
        // Keep the last complete view until the background stage for this
        // geometry arrives. The old rows are clipped during presentation.
        // A new window size decides the tree width again once it settles,
        // dropping a render for the old size.
        if (width, height) != (self.width, self.height) {
            self.tree_width = super::TreeWidthRender::Waiting;
        }
        self.width = width;
        self.height = height;
        self.prefetch_top = usize::MAX;
        self.prefetch_cursor = 0;
    }
}

#[cfg(test)]
mod tests;
