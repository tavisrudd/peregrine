//! Existing bounded viewport preparation, geometry and relayout methods.
//! Frame policy remains in the existing layout dependencies.

use super::super::keymap::Command;
use super::*;

/// The largest block a viewport preview extends to keep whole; a larger one
/// is cut as before and the full render supplies it.
const PREVIEW_BLOCK_CAP: usize = 256 * 1024;

pub(super) struct HoverWitness {
    revision: crate::document::PreparedRevision,
    target: (usize, usize),
    /// The text of a link that owns its target, which no range identifies.
    owned: Option<String>,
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
    revision: crate::document::PreparedRevision,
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

impl App {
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
            target: (
                self.source_byte_base.checked_add(hit.drawn.target.0)?,
                self.source_byte_base.checked_add(hit.drawn.target.1)?,
            ),
            owned: hit
                .drawn
                .owned
                .map(|_| self.view.drawn_target(hit.drawn, &self.source)),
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
            let target = (
                self.source_byte_base.checked_add(hit.drawn.target.0)?,
                self.source_byte_base.checked_add(hit.drawn.target.1)?,
            );
            let owned = hit
                .drawn
                .owned
                .map(|_| self.view.drawn_target(hit.drawn, &self.source));
            (target == witness.target
                && owned == witness.owned
                && hit.drawn.anchor == witness.anchor)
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
        let offsets = &self.facts.source_line_offsets;
        let leading = leading_unmapped_rows(&self.view.source_lines);
        let cursor_leading_row = if anchor_source_line.is_some() {
            None
        } else if let Some(preview) = &self.viewport_preview {
            preview.leading_cursor_row()
        } else {
            (self.cursor < leading).then_some(self.cursor)
        };
        let source_line_at = |row: usize| {
            if row < leading {
                return Some(1);
            }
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
                self.viewport_preview
                    .as_ref()
                    .and_then(ViewportPreview::source_line)
            })
            .or_else(|| source_line_at(self.cursor))
            .unwrap_or(1)
            .min(offsets.len());
        let top_line = self
            .viewport_preview
            .as_ref()
            .and_then(ViewportPreview::top_source_line)
            .or_else(|| source_line_at(self.top))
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
        let last_byte =
            self.whole_block_end(first_byte, last_byte, top_line + self.viewport_height());
        // A slice without an element's opener cannot apply that element's
        // fold. Do not expose its body by dropping an earlier item/drawer
        // fold in the same heading. Without a bounded proof of its end, hold
        // the old frame instead of scanning a potentially huge element here.
        let scope = self
            .outline
            .partition_point(|heading| heading.offset <= first_byte)
            .checked_sub(1)
            .and_then(|index| self.outline.get(index))
            .map_or(0, |heading| heading.offset);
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
        let mut rendered = render_view_with_source_highlighting(
            &self.source[first_byte..last_byte],
            window::render_width(self.rendered_width),
            true,
            &local_folds,
            show_drawers,
            false,
            self.paragraph_layout,
            self.literals.view(first_byte..last_byte),
            Some(self.buffer.prepared_document().todo_keywords()),
        );
        let starts = self.source_byte_base == 0 && first_byte == 0;
        let width = window::render_width(self.rendered_width);
        prepend_org_leading_rows(
            &mut rendered,
            org_title_row(self, starts, width).as_deref(),
            org_card_link_rows(self, starts, width).as_ref(),
        );
        let local_line = anchor_line - first_line + 1;
        let selected = cursor_leading_row
            .filter(|row| first_byte == 0 && *row < leading_unmapped_rows(&rendered.source_lines))
            .or_else(|| rendered.first_row_at_or_after(local_line))
            .unwrap_or(rendered.source_lines.len().saturating_sub(1));
        let screen_offset = self.viewport_preview.as_ref().map_or_else(
            || {
                self.cursor
                    .saturating_sub(self.frame_layout().content_top(self.top))
            },
            ViewportPreview::screen_offset,
        );
        let mut top = selected as isize - screen_offset as isize;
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
        Some(ViewportPreview {
            lines: rendered.text.lines().map(str::to_owned).collect(),
            source_lines: rendered
                .source_lines
                .into_iter()
                .map(|line| line.map(|line| line + first_line - 1))
                .collect(),
            code_work: Default::default(),
            highlighted_code: std::iter::repeat_with(|| None)
                .take(rendered.code_blocks.len())
                .collect(),
            code_blocks: rendered.code_blocks,
            source_start: first_byte,
            source_end: last_byte,
            render_width: window::render_width(self.rendered_width),
            cursor: selected,
            top,
            wheel_scrolled: false,
        })
    }

    /// Where a viewport preview ending at `last_byte` ends so that no block
    /// is cut in two: before a block that starts below the visible rows
    /// (`visible_end_line` bounds them), after one that starts within them,
    /// as long as that block is no larger than `PREVIEW_BLOCK_CAP`. A block
    /// cut in two would render as plain text, with no code-block frame.
    fn whole_block_end(
        &self,
        first_byte: usize,
        last_byte: usize,
        visible_end_line: usize,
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
        } else if end - start <= PREVIEW_BLOCK_CAP {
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
                    preview.cursor = index as usize;
                    preview.wheel_scrolled = false;
                }
            }
            _ => return false,
        }
        self.push_mark_if_point_changed(click_mark);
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
        next.frame_id = self.frame_id;
        next.window_id = self.window_id;
        next.configure_source_layout(self.source_layout);
        next.link_preview_space = self.link_preview_space;
        next.link_preview_covered = self.link_preview_covered;
        next.link_preview_min_columns = self.link_preview_min_columns;
        next.recenter = self.recenter;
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
        self.carry_window_settings(next);
        next.companion_preview = self.companion_preview;
        next.tree_share = self.tree_share;
        next.pointer_tree = self.pointer_tree;
        next.tree_visible = self.tree_visible;
        next.picker_rows = self.picker_rows;
        next.picker_contents_only = self.picker_contents_only;
        // The tree moves over whole, with its shown state, origin and
        // selection, and the shared cache refresh rebuilds its rows over the
        // new outline, mapping the selection by source anchor. A generation
        // no outline has makes it stale.
        if let Some(mut tree) = self.tree_cache.take() {
            tree.generation = u64::MAX;
            next.tree_cache = Some(tree);
            next.refresh_tree_cache();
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
        let inputs = self.layout_inputs(request);
        self.layout_cache.get(inputs.into(), || {
            window::ResponsivePolicy::resolve(request)
                .with_initial_header(self.initial_headerless_end(), self.top)
                .with_preview_chrome(inputs.headerless)
        })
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
            theme: super::super::faces::generation(),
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
        let body_width = self
            .layout_for_size(ScreenSize { width, height })
            .rects
            .body
            .width;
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
        let same_theme = self.theme_generation == faces::generation();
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
        self.theme_generation = faces::generation();
        // Only rows rendered here carry a key: a prepared projection's
        // inputs are its producer's to vouch for.
        self.view_key = match prepared {
            Some(prepared) => {
                self.view = prepared;
                None
            }
            None => {
                self.render_rows(render_width);
                Some(self.render_key(render_width))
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
        if let Some(position) = precise_point {
            if let Some(row) = self.view.row_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                &position,
            ) {
                self.cursor = row;
                self.point = Some(position);
            }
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
            theme: faces::generation(),
            title: title.finish(),
        }
    }

    /// Render this window's source at `render_width`, in place: into the
    /// window's own rows and arenas when it alone holds them, otherwise into
    /// fresh rows, leaving the shared render untouched.
    fn render_rows(&mut self, render_width: usize) {
        if Arc::get_mut(&mut self.view).is_none() {
            self.view = super::empty_render();
        }
        let view = Arc::get_mut(&mut self.view).expect("unshared rows");
        self.renderer.set_conversion_facts(
            self.buffer.prepared_document().conversion_facts(),
            self.source_byte_base,
        );
        self.renderer.render(
            &crate::render::RenderInput {
                source: &self.source,
                width: render_width,
                color: true,
                folded: &self.folded,
                show_drawers: self.show_drawers,
                highlight_source_blocks: false,
                layout: self.paragraph_layout,
                literals: self.literals.view(0..self.source.len()),
                todo: Some(self.buffer.prepared_document().todo_keywords()),
            },
            view,
        );
        view.bind_positions(self.buffer.prepared_document(), self.source_byte_base);
        let starts = self.source_byte_base == 0;
        let title = org_title_row(self, starts, render_width);
        let cards = org_card_link_rows(self, starts, render_width);
        let view = Arc::get_mut(&mut self.view).expect("unshared rows");
        prepend_org_leading_rows(view, title.as_deref(), cards.as_ref());
        let view = Arc::get_mut(&mut self.view).expect("unshared rows");
        view.index_rows();
        view.prepare_source_appearance(self.buffer.prepared_document(), self.source_byte_base);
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
        let key = self.render_key(window::render_width(body));
        let Some(ready) = self.buffer.renders.get(&key) else {
            return false;
        };
        let rows = super::reload::GeometryRows::capture(self);
        self.reflow_with_projection(self.width, self.height, Some(ready));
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
mod tests {
    use super::*;
    use crate::mode::SourceFace;

    #[test]
    fn final_row_appearance_stays_with_each_window_after_title_and_resize() {
        let source = "#+title: Chart\n* Plot\n#+begin_example\n⠿界e\u{301}⠇\n#+end_example\n";
        let start = source.find('⠿').unwrap();
        let end = start + "⠿界e\u{301}⠇".len();
        let mut projection = crate::document::Projection::generated(source.into(), Vec::new());
        projection.appearance.push(SourceFace {
            background: None,
            start,
            end,
            face: faces::LINK,
        });
        let document =
            OutlineDocument::from_projection(&crate::mode::ORG_MODE, projection).unwrap();
        for width in [100, 54] {
            let mut app = App::from_document(&document, Path::new("chart.org"), width, 30);
            assert!(app.view.plain_row(0).contains("Chart"));
            assert!(app.view.row_faces(0).is_empty());
            let painted = |app: &App| {
                (0..app.view.row_count())
                    .map(|row| {
                        let plain: Vec<_> = app.view.plain_row(row).chars().collect();
                        app.view
                            .row_faces(row)
                            .iter()
                            .flat_map(|face| plain[face.start..face.end].to_vec())
                            .collect::<String>()
                    })
                    .collect::<String>()
            };
            assert_eq!(painted(&app), "⠿界e\u{301}⠇");
            app.reflow(20, 30);
            assert_eq!(painted(&app), "⠿界e\u{301}⠇");
            assert!(app.view.row_faces(0).is_empty());
        }
    }

    fn retained_text(markdown: bool) -> String {
        let paragraph = "A paragraph long enough to wrap differently at each width, \
            with a [[file:target.org][link]] and *emphasis* in it. "
            .repeat(3);
        (0..12)
            .map(|index| {
                if markdown {
                    format!("# Heading {index}\n\n{paragraph}\n\n## Child {index}\n\nneedle {index} {paragraph}\n\n")
                } else {
                    format!(
                        "* Heading {index}\n{paragraph}\n:PROPERTIES:\n:ID: {index}\n:END:\n\
                         ** Child {index}\nneedle {index} {paragraph}\n"
                    )
                }
            })
            .collect()
    }

    fn retained_source() -> String {
        retained_text(false)
    }

    fn plain(app: &App) -> Vec<String> {
        app.view.plain_rows().map(str::to_owned).collect()
    }

    /// Fit `app` to `width` columns as the event loop does, waiting for a
    /// background render when one starts; whether it adopted retained rows.
    fn fit(app: &mut App, width: usize) -> bool {
        fit_size(app, width, 30)
    }

    fn fit_size(app: &mut App, width: usize, height: usize) -> bool {
        use crate::tui::preparation::{advance_stage, StageStep};
        use crate::tui::{fit_active_view, ScreenSize};
        let mut stage = None;
        assert!(fit_active_view(
            ScreenSize { width, height },
            app,
            None,
            &mut stage
        ));
        let adopted = stage.is_none();
        while stage.is_some() {
            match advance_stage(&mut stage, app) {
                StageStep::Installed { .. } | StageStep::Pending => std::thread::yield_now(),
                step => panic!("current stage ended as {step:?}"),
            }
        }
        assert!(!app.reflow_pending());
        adopted
    }

    /// Render at 100 then 54 columns; both renders stay retained.
    fn two_widths(source: &str, path: &Path) -> (App, SharedRender, SharedRender) {
        let mut app = App::new(source, path, 100, 30);
        let wide = app.view.clone();
        assert!(!fit(&mut app, 54));
        let narrow = app.view.clone();
        assert!(!Arc::ptr_eq(&wide, &narrow));
        (app, wide, narrow)
    }

    #[test]
    fn returning_to_a_width_adopts_retained_rows_equal_to_a_fresh_render() {
        for name in ["retained.org", "retained.md"] {
            let path = Path::new(name);
            let source = retained_text(name.ends_with(".md"));
            let mut app = App::new(&source, path, 100, 30);
            crate::tui::motion::CursorWindow::put_character_point(
                &mut app,
                source.find("needle 7").unwrap(),
            );
            let point = app.source_point().cloned();
            assert!(point.is_some());
            let wide = app.view.clone();
            assert!(!fit(&mut app, 54), "{name}: 54 columns are new");
            let narrow = app.view.clone();
            assert_eq!(app.source_point(), point.as_ref());
            for (width, retained) in [(100, &wide), (54, &narrow), (100, &wide)] {
                assert!(fit(&mut app, width), "{name} at {width}");
                assert!(Arc::ptr_eq(&app.view, retained));
                assert_eq!(plain(&app), plain(&App::new(&source, path, width, 30)));
                assert_eq!(app.source_point(), point.as_ref(), "{name} at {width}");
                let row = app.cursor;
                assert!(
                    app.view.plain_row(row).contains("needle 7"),
                    "{name} at {width}: {:?}",
                    app.view.plain_row(row)
                );
                let shown = app.frame_layout().content_top(app.top);
                assert!((shown..shown + app.viewport_height()).contains(&row));
            }
            assert_eq!(app.buffer.renders.len(), 2);
            // Three widths keep the two latest.
            assert!(!fit(&mut app, 80));
            assert!(fit(&mut app, 100));
            assert!(!fit(&mut app, 54), "{name}: the oldest width was evicted");
            assert_eq!(app.buffer.renders.len(), 2);
        }
    }

    #[test]
    fn a_height_only_shrink_keeps_point_on_screen() {
        for name in ["shrink.org", "shrink.md"] {
            let path = Path::new(name);
            let source = retained_text(name.ends_with(".md"));
            for width in [100, 54] {
                let mut app = App::new(&source, path, width, 30);
                crate::tui::motion::PointMotion::move_point(&mut app, 20);
                let (point, top) = (app.cursor, app.top);
                // Shown, but below the rows a ten-row window keeps.
                assert!((app.top + 10..app.top + app.viewport_height()).contains(&point));
                fit_size(&mut app, width, 10);
                assert_eq!(app.cursor, point, "{name} at {width}: point moved");
                assert!(app.top > top, "{name} at {width}: no scroll");
                // The last drawn row; the header covers the first logical one.
                assert_eq!(
                    app.frame_layout().content_top(app.top) + app.viewport_height() - 1,
                    point,
                    "{name} at {width}"
                );
            }
        }
    }

    #[test]
    fn folds_drawers_theme_and_document_changes_never_reuse_a_stale_render() {
        let path = Path::new("stale.org");
        let source = retained_source();
        // Folds: the rows of the folded window are rendered again.
        let (mut app, wide, _) = two_widths(&source, path);
        app.folded.insert(app.outline[0].offset);
        assert!(!fit(&mut app, 100));
        assert!(!Arc::ptr_eq(&app.view, &wide));
        assert_ne!(plain(&app), plain(&App::new(&source, path, 100, 30)));
        // Drawers.
        let (mut app, _, _) = two_widths(&source, path);
        let shown = app.show_drawers;
        app.stage_show_drawers(!shown);
        app.record_resize(100, 30);
        assert!(!app.adopt_retained_render());
        // Heading display and fill column.
        let (mut app, _, _) = two_widths(&source, path);
        app.paragraph_layout = app
            .paragraph_layout
            .with_fill_column(app.paragraph_layout.fill_column() + 1);
        app.record_resize(100, 30);
        assert!(!app.adopt_retained_render());
        // Theme.
        let (mut app, _, _) = two_widths(&source, path);
        let alternative = faces::Theme {
            name: "retained-render".to_owned(),
            faces: vec![(
                faces::ORG_LEVEL_1,
                faces::FaceAttributes {
                    fg: Some(Some([1, 2, 3])),
                    ..faces::FaceAttributes::default()
                },
            )],
            ..faces::Theme::default()
        };
        faces::activate(&[&alternative]);
        app.record_resize(100, 30);
        let adopted = app.adopt_retained_render();
        faces::activate(&[]);
        assert!(!adopted);
        // Title.
        let (mut app, _, _) = two_widths(&source, path);
        app.buffer.set_title(Some("Another title".into()));
        app.record_resize(100, 30);
        assert!(!app.adopt_retained_render());
        // Document: a replacement preparation shares neither the retained
        // renders nor, if handed them, any of their keys.
        let (app, _, _) = two_widths(&source, path);
        let mut other = App::new(&source.replace("needle", "thread"), path, 54, 30);
        other.buffer.share_renders_from(&app.buffer);
        assert!(!Arc::ptr_eq(&other.buffer.renders, &app.buffer.renders));
        other.buffer.renders = app.buffer.renders.clone();
        other.record_resize(100, 30);
        assert!(!other.adopt_retained_render());
        // A peer window of the same buffer shares them.
        let (app, _, _) = two_widths(&source, path);
        let mut peer = app.attached_view(54, 30, None);
        assert!(Arc::ptr_eq(&peer.buffer.renders, &app.buffer.renders));
        assert!(fit(&mut peer, 100));
    }

    #[test]
    fn showing_and_hiding_the_tree_adopts_retained_rows_without_a_stage() {
        use crate::tui::window::{self, CompanionView};
        use crate::tui::{fit_active_view, ScreenSize};
        let path = Path::new("tree-retained.org");
        let source = retained_source();
        let screen = ScreenSize {
            width: 160,
            height: 40,
        };
        let mut app = App::new(&source, path, 160, 40);
        app.buffer.shared_state().set_fill_column(Some(400));
        app.refresh_buffer_state();
        crate::tui::motion::CursorWindow::put_character_point(
            &mut app,
            source.find("needle 7").unwrap(),
        );
        let hidden = app.view.clone();
        let mut stage = None;
        assert!(window::companion_command(&mut app, Command::ToggleTree));
        assert!(app.companion().unwrap().shown);
        assert!(fit_active_view(screen, &mut app, None, &mut stage));
        assert!(stage.is_some(), "the first tree width renders on a worker");
        while stage.is_some() {
            crate::tui::preparation::advance_stage(&mut stage, &mut app);
            std::thread::yield_now();
        }
        let shown = app.view.clone();
        assert!(!Arc::ptr_eq(&hidden, &shown));
        // Each width keeps one placement of point and the top line across
        // repeated toggles, as the worker geometry stage does.
        let mut placements = std::collections::HashMap::new();
        for (command, retained) in [
            (Command::HideTree, &hidden),
            (Command::ToggleTree, &shown),
            (Command::HideTree, &hidden),
            (Command::ToggleTree, &shown),
            (Command::SelectAndHideTree, &hidden),
        ] {
            let point = app.source_point().cloned();
            window::companion_command(&mut app, command);
            assert!(fit_active_view(screen, &mut app, None, &mut stage));
            assert!(stage.is_none(), "{command:?} waited for a stage");
            assert!(Arc::ptr_eq(&app.view, retained), "{command:?}");
            if command != Command::SelectAndHideTree {
                assert_eq!(app.source_point(), point.as_ref());
                let placed = placement(&app);
                assert_eq!(
                    *placements
                        .entry(Arc::ptr_eq(retained, &hidden))
                        .or_insert(placed),
                    placed,
                    "{command:?}"
                );
            }
            assert!(!fit_active_view(screen, &mut app, None, &mut stage));
        }
    }

    /// Show the tree at `screen` as the event loop does; whether the fit
    /// adopted retained rows rather than waiting for a worker stage.
    fn show_tree(app: &mut App, screen: ScreenSize) -> bool {
        use crate::tui::window;
        let mut stage = None;
        assert!(window::companion_command(app, Command::ToggleTree));
        assert!(crate::tui::fit_active_view(screen, app, None, &mut stage));
        let adopted = stage.is_none();
        while stage.is_some() {
            crate::tui::preparation::advance_stage(&mut stage, app);
            std::thread::yield_now();
        }
        adopted
    }

    /// Wait for the window's tree-width render; false when none started.
    fn wait_tree_width(app: &mut App) -> bool {
        match &mut app.tree_width {
            super::super::TreeWidthRender::Settled { _job: Some(job) } => {
                job.wait_ready();
                job.poll().unwrap().unwrap();
                true
            }
            super::super::TreeWidthRender::Settled { _job: None } => false,
            super::super::TreeWidthRender::Waiting => panic!("the window did not decide"),
        }
    }

    #[test]
    fn a_settled_window_prepares_its_tree_width_and_the_first_show_adopts_it() {
        let screen = ScreenSize {
            width: 160,
            height: 40,
        };
        for name in ["prepared-tree.org", "prepared-tree.md"] {
            let path = Path::new(name);
            let source = retained_text(name.ends_with(".md"));
            let open = || {
                let mut app = App::new(&source, path, screen.width, screen.height);
                crate::tui::motion::CursorWindow::put_character_point(
                    &mut app,
                    source.find("needle 7").unwrap(),
                );
                app
            };
            let mut app = open();
            let full = app.view.clone();
            app.prepare_tree_width();
            assert!(wait_tree_width(&mut app), "{name}: no tree-width render");
            assert!(
                Arc::ptr_eq(&app.view, &full),
                "{name}: the window kept its rows"
            );
            assert!(show_tree(&mut app, screen), "{name}: the first show waited");
            // The adopted rows and placement equal a show rendered on demand.
            let mut fresh = open();
            assert!(!show_tree(&mut fresh, screen));
            assert_eq!(plain(&app), plain(&fresh), "{name}");
            assert_eq!(placement(&app), placement(&fresh), "{name}");
            assert!(app.view.plain_rows().any(|row| row.contains("needle 7")));
            // A shown tree prepares nothing, nor does a width already retained.
            app.record_resize(160, 41);
            app.prepare_tree_width();
            assert!(!wait_tree_width(&mut app), "{name}: shown tree");
            let mut peer = app.attached_view(160, 40, None);
            peer.prepare_tree_width();
            assert!(!wait_tree_width(&mut peer), "{name}: retained width");
        }
    }

    #[test]
    fn tree_width_waits_for_a_settled_window_and_skips_phone_width() {
        let source = retained_source();
        let path = Path::new("unsettled-tree.org");
        // Phone width: the summoned tree takes the whole window.
        let mut phone = App::new(&source, path, 54, 30);
        phone.prepare_tree_width();
        assert!(!wait_tree_width(&mut phone));
        assert_eq!(phone.buffer.renders.len(), 0);
        // A partial load, a pending stage, a search or a picker waits.
        let mut app = App::new(&source, path, 160, 40);
        app.loading = Some((0, source.len()));
        app.prepare_tree_width();
        assert!(matches!(
            app.tree_width,
            super::super::TreeWidthRender::Waiting
        ));
        app.loading = None;
        app.start_search(1);
        app.prepare_tree_width();
        assert!(matches!(
            app.tree_width,
            super::super::TreeWidthRender::Waiting
        ));
        app.cancel_search();
        app.picker_rows = Some(4);
        app.prepare_tree_width();
        assert!(matches!(
            app.tree_width,
            super::super::TreeWidthRender::Waiting
        ));
        app.picker_rows = None;
        app.prepare_tree_width();
        assert!(wait_tree_width(&mut app));
        // A resize decides again for the new width.
        app.record_resize(200, 40);
        assert!(matches!(
            app.tree_width,
            super::super::TreeWidthRender::Waiting
        ));
        // A window opened at phone width prepares once it is wide enough.
        phone.record_resize(160, 40);
        phone.reflow(160, 40);
        phone.prepare_tree_width();
        assert!(wait_tree_width(&mut phone));
    }

    /// Point and the viewport where a geometry fit leaves them: the screen
    /// row of point, the source line on the top row and point.
    fn placement(app: &App) -> (usize, Option<usize>, Option<usize>) {
        (
            app.cursor - app.top,
            app.view.source_lines.get(app.top).copied().flatten(),
            app.source_point().map(|point| point.byte()),
        )
    }

    /// A window at 160 columns with point mid-document, the tree shown once
    /// (rendering the narrower width), optionally wheel-scrolled, then the
    /// tree hidden through a cache hit or through the worker geometry stage.
    fn hide_after_show(stage: bool, wheel: bool) -> (usize, Option<usize>, Option<usize>) {
        use crate::tui::window;
        use crate::tui::{fit_active_view, ScreenSize};
        let source = retained_source();
        let mut app = App::new(&source, Path::new("placement.org"), 160, 40);
        // Paragraphs fill to the window, so rows above point change with width.
        app.buffer.shared_state().set_fill_column(Some(400));
        app.refresh_buffer_state();
        crate::tui::motion::CursorWindow::put_character_point(
            &mut app,
            source.find("needle 7").unwrap(),
        );
        let screen = ScreenSize {
            width: 160,
            height: 40,
        };
        let mut slot = None;
        window::companion_command(&mut app, Command::ToggleTree);
        fit_active_view(screen, &mut app, None, &mut slot);
        while slot.is_some() {
            crate::tui::preparation::advance_stage(&mut slot, &mut app);
            std::thread::yield_now();
        }
        if wheel {
            let body = app.frame_layout().rects.body;
            for _ in 0..3 {
                app.mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: (body.x + 4) as u16,
                    row: (body.y + 4) as u16,
                    modifiers: KeyModifiers::NONE,
                });
            }
        }
        window::companion_command(&mut app, Command::HideTree);
        if stage {
            let mut slot = Some(crate::tui::preparation::spawn_view_update(&app));
            while slot.is_some() {
                crate::tui::preparation::advance_stage(&mut slot, &mut app);
                std::thread::yield_now();
            }
        } else {
            assert!(fit_active_view(screen, &mut app, None, &mut slot));
            assert!(slot.is_none(), "the hidden-tree width was retained");
        }
        assert!(!app.reflow_pending());
        placement(&app)
    }

    #[test]
    fn retained_adoption_places_point_and_viewport_as_the_geometry_stage_does() {
        for wheel in [true, false] {
            assert_eq!(
                hide_after_show(false, wheel),
                hide_after_show(true, wheel),
                "wheel scrolled: {wheel}"
            );
        }
    }

    #[test]
    fn worker_renders_use_the_buffer_fill_column_and_retained_hits_agree() {
        use crate::tui::window;
        use crate::tui::{fit_active_view, ScreenSize};
        let path = Path::new("fill.org");
        let source = retained_source();
        let mut app = App::new(&source, path, 160, 40);
        app.buffer.shared_state().set_fill_column(Some(50));
        app.refresh_buffer_state();
        let widest = |app: &App| {
            app.view
                .plain_rows()
                .filter(|row| row.contains("paragraph") || row.contains("wrap"))
                .map(|row| unicode_width::UnicodeWidthStr::width(row.trim_start()))
                .max()
                .unwrap()
        };
        assert!(widest(&app) <= 50, "{}", widest(&app));
        let screen = ScreenSize {
            width: 160,
            height: 40,
        };
        let mut slot = None;
        for (command, staged) in [
            (Command::ToggleTree, true),
            (Command::HideTree, false),
            (Command::ToggleTree, false),
        ] {
            window::companion_command(&mut app, command);
            assert!(fit_active_view(screen, &mut app, None, &mut slot));
            assert_eq!(slot.is_some(), staged, "{command:?}");
            while slot.is_some() {
                crate::tui::preparation::advance_stage(&mut slot, &mut app);
                std::thread::yield_now();
            }
            assert!(widest(&app) <= 50, "{command:?}: {}", widest(&app));
            assert_eq!(app.paragraph_layout.fill_column(), 50);
        }
    }

    #[test]
    fn retained_render_key_and_probe_hit_allocate_nothing() {
        let (mut app, _, _) = two_widths(&retained_source(), Path::new("probe.org"));
        app.record_resize(100, 30);
        let width = window::render_width(app.frame_layout().rects.body.width);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..256 {
                let key = app.render_key(width);
                assert!(app.buffer.renders.get(&key).is_some());
            }
        });
        assert_eq!(allocations, 0);
    }

    /// Attribution only: the heap one retained render holds, measured as the
    /// allocator's in-use bytes of rendering a second copy of the rows.
    #[test]
    #[ignore = "manual retained render size attribution"]
    fn retained_render_bytes() {
        let path = std::env::var_os("OV_RENDER_FILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"));
        let source = std::fs::read_to_string(&path).unwrap();
        for width in [160, 112, 100, 54] {
            let mut app = App::new(&source, &path, width, 45);
            app.reflow(width, 45);
            let held = app.view.clone();
            // SAFETY: mallinfo2 only reads the allocator's statistics.
            let before = unsafe { libc::mallinfo2() }.uordblks;
            app.reflow(width, 45);
            let after = unsafe { libc::mallinfo2() }.uordblks;
            assert!(!Arc::ptr_eq(&held, &app.view));
            println!(
                "render file={} width={width} rows={} bytes={}",
                path.display(),
                app.view.row_count(),
                after.saturating_sub(before)
            );
        }
    }
}
