//! Read-only outline browser over the same renderer used by fzf previews.

use crate::document::OutlineDocument;
use crate::folds::{CycleEntry, Fold, Folds, GlobalCycle};
use crate::mode::{mode_for, Element, MajorMode};
use crate::org_scan::list_item_indent;
use crate::paths::display_home_path;
use crate::render::{
    document_title, heading_style, plain_title_text, render_view_with_source_highlighting,
    visible_source, visible_width, CodeHighlightCache, HeadingRow, RenderOutput,
};
use chrono::{DateTime, Datelike, Local};
use crossterm::{
    event::{
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    terminal,
};
use regex::Regex;
use std::{
    collections::{HashMap, VecDeque},
    io::{self, IsTerminal},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
mod alloc_regression;
mod async_open;
mod buffer;
mod buffer_store;
mod canvas;
mod cell_map;
mod command_palette;
mod config;
mod confirm;
mod current_line;
mod cursor_dispatch;
mod cursor_motion;
#[cfg(test)]
mod cursor_tests;
mod cursor_visibility;
mod disk_log;
mod document_outline;
mod document_view;
mod external;
mod fold_state;
mod mark_ring;
mod visit_ring;
use document_view::App;
use mark_ring::{file_location, promote_mark, FileMark, GlobalMarkRing};
mod entry_pointer;
pub(crate) mod entry_view;
pub(crate) mod faces;
mod fatal_signal;
mod file_info;
mod file_monitor;
mod file_picker;
mod fill_column;
mod frame_state;
mod frame_timing;
mod frontend;
mod header_line;
pub(crate) mod help;
mod input_orchestration;
mod input_pace;
mod key_input;
pub(crate) mod keymap;
mod kill;
mod label;
mod mark_picker;
pub(crate) mod message_log;
mod modeline;
mod motion;
mod narrowing;
mod navigation;
mod orderless;
mod outline_tree;
mod overlay;
pub(crate) mod root_policy;
use crate::panic_report;
mod pick_invocation;
mod position_notice;
mod preparation;
mod presenter;
pub(crate) use presenter::base64 as encode_base64;
mod link_preview;
mod preview;
mod preview_point;
mod resize_events;
mod search_ui;
pub(crate) mod selection;
mod source_view;
pub(crate) use source_view::highlight_excerpt;
mod state_transfer;
mod store_link;
mod survey;
mod text_prompt;
use text_prompt::{Action as TextPromptAction, TextPrompt};
mod theme_picker;
mod visibility_dispatch;
use crate::wake;
mod window;
#[cfg(test)]
mod window_model_spike;
mod xref;
mod zoxide;
pub(crate) use async_open::run_command;
use async_open::{
    prepare_existing_source, prepare_initial_source, prepare_resized_visit, spawn_named, Ended,
    OpenJob, WorkerJob, WorkerPermit,
};
use canvas::{Canvas, Patch};
use command_palette::{Action as PaletteAction, CommandPalette};
use confirm::{Answer, ConfirmAction, Confirmation, Response as ConfirmResponse, Tick};
use current_line::{CurrentLine, CurrentLineHighlight, CurrentLineOptions, LineContext};
pub(crate) use document_outline::org_id_in_file;
use document_outline::{
    buffer_outline_items, build_tree_outline, colored_outline_path, outline_items,
    prepared_outline_items, prepared_outline_items_checked, OutlineItem, TreeOutline,
};
#[cfg(test)]
use document_outline::{clip_outline_path, DocumentTreeLabels};
use file_info::Action as FileInfoAction;
use file_picker::{Action as FilePickerAction, FilePicker};
pub(crate) use frame_timing::LAUNCHED;
use frame_timing::{FrameTimer, Trigger};
use header_line::{HeaderAnchor, HeaderLine, HeaderOutline, WithHeader};
use input_orchestration::{
    active_minor_modes, cancels_pending_open, clears_buffer_echo, clears_echo,
    collect_scroll_burst, ignored_input, override_quits, poll_before_scroll_tail, refreshes_screen,
    select_input_window, typeahead_input, wheel_pane, window_minor_mode, window_motion,
    with_buffer_minor_modes, PageRamp, ScrollBurst, TypeaheadInput, WheelRamp, MAX_TYPEAHEAD,
};
use input_pace::{InputPace, Motion};
use keymap::{
    typed_char, Command as ViewCommand, Keymap, Mode as KeyMode, NameDisplay,
    Resolution as KeyResolution,
};
use label::{label_width, push_elided, shorten_label};
use mark_picker::{open_mark_picker, Action as MarkPickerAction, Ring as MarkRing};
use message_log::{Echo, EchoKind, LinkEvent, MessageLog};
#[cfg(test)]
pub(super) use modeline::buffer_label;
#[cfg(test)]
use modeline::{compact_current_year_prefix, modeline};
use modeline::{modeline_file_label, modeline_filename_hit, ModelineCache, ModelineData};
use motion::{
    entry_after, half_page, scroll_key_move, MotionOptions, Move, Moved, OutlineLevels,
    OutlineMotion, PointMotion, RecenterCycle, WindowRows,
};
use narrowing::Narrowing;
use navigation::{Finished, Follow, Navigation, Opened, PendingVisit, Return};
pub(crate) use orderless::Orderless;
use outline_tree::{
    Companion, OutlineTree, SearchAction, TreeEntries, TreeRows, TreeSearch, TreeViewport,
    TreeWindow,
};
use overlay::{command_overlay, Overlay};
use position_notice::{should_show_position_notice, NoticeFade, PositionData, PositionNotice};
use preparation::{
    fit_active_view, fit_shown_document, run_search_stage, spawn_view_update, stage_view_change,
};
use presenter::{refresh_tmux_clients, resume_screen, ScreenPresenter, TerminalGuard, UiOutput};
use resize_events::{coalesce_ready_resizes, missed_resize, resize_on_size_change, WinchFlag};
#[cfg(test)]
use search_ui::line_result_rows as line_search_result_rows;
use search_ui::{
    char_to_byte, draw_query_prompt, draw_result, first_visible_match, fixed_panel_rows,
    initial_selection as initial_search_selection, line_indicator, match_patch, selection_counter,
    wheel_direction, MatchedRows, SearchSelection, PROMPT_STYLE as SEARCH_PROMPT_STYLE,
};
use source_view::{SourceMark, SourceView};
use theme_picker::Action as ThemeAction;
#[cfg(test)]
use visibility_dispatch::run_org_cycle;
use visibility_dispatch::{
    palette_event, run_visibility_command, run_waiting_command, settle_fold_return,
    FoldCommandState,
};
use xref::{Action as XrefAction, XrefPicker};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchMode {
    Lines,
    Headings,
}

/// Rows above the body: the breadcrumb header, always one row.
const HEADER_ROWS: usize = 1;
const WHICH_KEY_DELAY: Duration = Duration::from_millis(500);
const EOF_VIEWPORT_PADDING: usize = 5;

fn eof_max_top(start: usize, end: usize, viewport: usize) -> usize {
    let blank = EOF_VIEWPORT_PADDING.min(viewport.saturating_sub(1));
    end.saturating_sub(viewport.saturating_sub(blank))
        .max(start)
        .min(end.saturating_sub(1).max(start))
}

pub(super) enum InitialTarget {
    Jump(JumpTarget),
    Search(String),
}

pub(super) enum JumpTarget {
    Line(usize),
    Id(String),
    Heading(String),
    Anchor(String),
}

pub(super) fn parse_jump(input: &str) -> Result<JumpTarget, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("--jump needs a line, Org ID, or heading".to_owned());
    }
    if input.starts_with("<<") && input.ends_with(">>") {
        return (input.len() > 4)
            .then(|| JumpTarget::Anchor(input[2..input.len() - 2].to_owned()))
            .ok_or_else(|| "--jump <<anchor>> needs a name".to_owned());
    }
    if let Some(line) = input.strip_prefix("line:") {
        return line
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|line| *line > 0)
            .map(JumpTarget::Line)
            .ok_or_else(|| "--jump line: needs a positive raw line number".to_owned());
    }
    if let Some(id) = input.strip_prefix("id:") {
        let id = id.trim();
        return (!id.is_empty())
            .then(|| JumpTarget::Id(id.to_owned()))
            .ok_or_else(|| "--jump id: needs an Org ID".to_owned());
    }
    if let Some(heading) = input.strip_prefix("heading:") {
        let heading = heading.trim();
        return (!heading.is_empty())
            .then(|| JumpTarget::Heading(heading.to_owned()))
            .ok_or_else(|| "--jump heading: needs text".to_owned());
    }
    if let Ok(line) = input.parse::<usize>() {
        return (line > 0)
            .then_some(JumpTarget::Line(line))
            .ok_or_else(|| "--jump needs a positive raw line number".to_owned());
    }
    if input.starts_with("org:") {
        return (input.len() > 4)
            .then(|| JumpTarget::Id(input.to_owned()))
            .ok_or_else(|| "--jump needs an Org ID after org:".to_owned());
    }
    Ok(JumpTarget::Heading(input.to_owned()))
}

#[derive(Clone, Copy)]
enum HeadingDepth {
    Exact(usize),
    Greater(usize),
    Less(usize),
}

impl HeadingDepth {
    fn accepts(self, level: usize) -> bool {
        match self {
            Self::Exact(depth) => level == depth,
            Self::Greater(depth) => level > depth,
            Self::Less(depth) => level < depth,
        }
    }
}

fn heading_target(query: &str) -> Result<(Option<HeadingDepth>, &str), String> {
    let query = query.trim();
    let (comparison, rest) = if let Some(rest) = query.strip_prefix('>') {
        ('>', rest)
    } else if let Some(rest) = query.strip_prefix('<') {
        ('<', rest)
    } else {
        ('=', query)
    };
    let stars = rest.bytes().take_while(|byte| *byte == b'*').count();
    if stars > 0 && rest[stars..].starts_with(char::is_whitespace) {
        let text = rest[stars..].trim();
        if text.is_empty() {
            return Err("heading depth selector needs text after the stars".to_owned());
        }
        let depth = match comparison {
            '>' => HeadingDepth::Greater(stars),
            '<' => HeadingDepth::Less(stars),
            _ => HeadingDepth::Exact(stars),
        };
        Ok((Some(depth), text))
    } else if query.is_empty() {
        Err("heading target needs text".to_owned())
    } else {
        Ok((None, query))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Search {
    mode: SearchMode,
    session: search_ui::SearchSession,
    origin: usize,
    origin_top: usize,
    origin_mark: Option<Mark>,
    origin_candidate: usize,
    line_anchor: usize,
    origin_folded: Option<Folds>,
    fold_undo: fold_state::FoldUndo<crate::folds::Fold>,
    matches: Vec<usize>,
    selected: usize,
    wrap_start: usize,
}

impl std::ops::Deref for Search {
    type Target = search_ui::SearchSession;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl std::ops::DerefMut for Search {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl Search {
    fn rebase_if_wrapped(&mut self) {
        if self.mode != SearchMode::Lines {
            return;
        }
        self.session.rebase_if_wrapped();
        if let Some(selected) = self.occurrences.selected() {
            self.line_anchor = selected.row;
        }
    }
}

/// A background stage started for a line search's fold state: the match
/// point goes on when it lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SearchStage {
    /// The selected match's source line (local, one-based).
    landing: Option<usize>,
}

/// A buffer larger than this stages its fold changes in the background
/// instead of reflowing on the UI thread.
const STAGED_FOLD_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    /// Canonical byte and affinity; legacy row hints are only fallback data.
    exact: Option<crate::position::SnapshotPosition>,
    heading_offset: Option<usize>,
    line_in_heading: usize,
    source_line: usize,
    source_column: usize,
    visual_row: usize,
    screen_offset: usize,
}

impl Mark {
    /// Whether both marks name one saved location. Exact byte and affinity
    /// decide when both belong to one snapshot. Otherwise the proof is absent
    /// and physical line and column decide; only a pair with no position at
    /// all also compares the displayed row, the sole distinction such marks
    /// keep between wrapped rows of one line.
    fn same_location(&self, other: &Self) -> bool {
        if let Some(verdict) =
            crate::position::exact_verdict(self.exact.as_ref(), other.exact.as_ref())
        {
            return verdict;
        }
        self.source_line == other.source_line
            && self.source_column == other.source_column
            && (self.exact.is_some()
                || other.exact.is_some()
                || self.visual_row == other.visual_row)
    }
}

impl From<SourceMark> for Mark {
    fn from(mark: SourceMark) -> Self {
        Self {
            exact: mark.exact.map(crate::position::SnapshotPosition::Literal),
            heading_offset: None,
            line_in_heading: 0,
            source_line: mark.line,
            source_column: mark.column,
            visual_row: 0,
            screen_offset: mark.screen_offset,
        }
    }
}

impl SearchSelection for Search {
    fn match_count(&self) -> usize {
        if self.mode == SearchMode::Lines {
            self.occurrences.occurrences.len()
        } else {
            self.matches.len()
        }
    }
    fn selected_index(&self) -> usize {
        if self.mode == SearchMode::Lines {
            self.occurrences.selected
        } else {
            self.selected
        }
    }
    fn select_index(&mut self, index: usize) {
        if self.mode == SearchMode::Lines {
            self.occurrences.selected = index;
        } else {
            self.selected = index;
        }
    }
}

#[derive(Clone)]
struct LinkHit {
    row: usize,
    start: usize,
    end: usize,
    target: String,
    prepared_offset: Option<usize>,
}

struct ViewportPreview {
    lines: Vec<String>,
    source_lines: Vec<Option<usize>>,
    code_blocks: Vec<crate::render::CodeBlockSpan>,
    highlighted_code: Vec<Option<CodeHighlightCache>>,
    source_start: usize,
    source_end: usize,
    render_width: usize,
    cursor: usize,
    top: isize,
    wheel_scrolled: bool,
}

impl ViewportPreview {
    fn poll_code_highlighting(&mut self) -> bool {
        self.highlighted_code
            .iter_mut()
            .filter_map(Option::as_mut)
            .map(|cache| cache.poll())
            .fold(false, |changed, polled| changed | polled)
    }

    fn waiting_for_code_highlighting(&self) -> bool {
        self.highlighted_code
            .iter()
            .filter_map(Option::as_ref)
            .any(CodeHighlightCache::waiting)
    }

    /// `App::visible_code_waiting` for the preview's rows `first..end`.
    fn visible_code_waiting(&mut self, source: &str, first: usize, end: usize) -> bool {
        let end = end.min(self.lines.len());
        let mut index = self
            .code_blocks
            .partition_point(|block| block.end_row <= first);
        let mut waiting = false;
        while let Some(block) = self.code_blocks.get(index).copied() {
            if block.start_row >= end {
                break;
            }
            self.highlighted_code_line(source, block.end_row.min(end) - 1);
            waiting |= self.highlighted_code[index]
                .as_ref()
                .is_some_and(CodeHighlightCache::waiting);
            index += 1;
        }
        waiting
    }

    fn highlighted_code_line(&mut self, source: &str, row: usize) -> Option<&str> {
        let index = self
            .code_blocks
            .partition_point(|block| block.start_row <= row)
            .checked_sub(1)?;
        let block = self.code_blocks[index];
        if row >= block.end_row {
            return None;
        }
        let section = &source[self.source_start..self.source_end];
        if self.highlighted_code[index].is_none() {
            self.highlighted_code[index] =
                Some(CodeHighlightCache::new(section, block, self.render_width));
        }
        self.highlighted_code[index]
            .as_mut()?
            .line(section, row - block.start_row)
    }

    /// Unmapped rows at the top of a preview that starts the document, such as
    /// the title row. They stand for the top of the document (line 1).
    fn leading_rows(&self) -> usize {
        if self.source_start == 0 {
            leading_unmapped_rows(&self.source_lines)
        } else {
            0
        }
    }

    fn leading_cursor_row(&self) -> Option<usize> {
        (self.cursor < self.leading_rows()).then_some(self.cursor)
    }

    fn source_line(&self) -> Option<usize> {
        if self.leading_cursor_row().is_some() {
            return Some(1);
        }
        self.source_lines
            .get(self.cursor)
            .copied()
            .flatten()
            .or_else(|| {
                self.source_lines
                    .iter()
                    .skip(self.cursor)
                    .copied()
                    .flatten()
                    .next()
            })
            .or_else(|| {
                self.source_lines
                    .iter()
                    .take(self.cursor)
                    .rev()
                    .copied()
                    .flatten()
                    .next()
            })
    }

    fn screen_offset(&self) -> usize {
        (self.cursor as isize - self.top).max(0) as usize
    }

    fn top_source_line(&self) -> Option<usize> {
        if (self.top.max(0) as usize) < self.leading_rows() {
            return Some(1);
        }
        self.source_lines
            .iter()
            .skip(self.top.max(0) as usize)
            .copied()
            .flatten()
            .next()
    }
}

/// The quick preview in its window, `height` rows tall, for movement.
struct PreviewWindow<'a> {
    preview: &'a mut ViewportPreview,
    height: usize,
    recenter: &'a mut RecenterCycle,
}

impl PointMotion for PreviewWindow<'_> {
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::PREVIEW
    }

    fn window_rows(&self) -> WindowRows {
        WindowRows {
            point: self.preview.cursor,
            top: self.preview.top,
            start: 0,
            end: self.preview.lines.len(),
            height: self.height,
        }
    }

    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved) {
        self.preview.cursor = rows.point;
        self.preview.top = rows.top;
        self.preview.wheel_scrolled = moved == Moved::Wheel;
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        self.recenter
    }
}

/// The contents interaction state. The companion keeps its own tree search.
// One inline search state per window keeps its hot fields contiguous and
// preserves allocation-free state transfers when exact marks retain snapshots.
#[allow(clippy::large_enum_variant)]
enum ViewMode {
    Contents,
    /// Incremental text or heading search in the contents.
    Search(Search),
}

/// How often a held frame looks for the colour while it waits for input.
/// A frame is held while its rows on screen are not styled yet, at most
/// `buffer::STYLE_HOLD_LIMIT` (see `buffer::hold_for_styling`).
const CODE_HOLD_POLL: Duration = Duration::from_millis(1);

/// Whether to hold the window's next frame, keeping the previous screen
/// whole, because rows on screen are not styled yet, so they are never
/// drawn plain first: a document's code blocks, and a source view's rows
/// after any jump (search, `g e`, marks, links, pages, a picker moving it in
/// place). `source_hold_since` is when a source view's frame was first held
/// (see `buffer::hold_for_styling`); a document keeps its own.
fn hold_window_frame(
    nav: &mut Navigation,
    overlay: &Overlay,
    source_hold_since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if matches!(overlay, Overlay::FileInfo(_) | Overlay::Zoxide(_)) {
        // These overlays cover the window and own their frame preparation.
        return false;
    }
    match &mut nav.source_view {
        Some(view) => buffer::hold_for_styling(view, source_hold_since, now),
        None => {
            *source_hold_since = None;
            nav.app.hold_for_code_highlighting(now)
        }
    }
}

impl App {
    /// The refusal of the relayout that fell back, once: the event loop
    /// asks every pass, and only a relayout that fell back makes it look
    /// at the view (the flag is one bool read).
    fn take_render_fallback(&mut self) -> Option<(&'static str, Option<usize>)> {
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
    fn render_fallback(&self) -> Option<(&'static str, Option<usize>)> {
        let refused = self.view.fallback?;
        let offset = refused.offset?;
        let line = (self.source_byte_base == 0).then(|| {
            self.facts
                .source_line_offsets
                .partition_point(|start| *start <= offset)
                .max(1)
        });
        Some((refused.what, line))
    }

    fn search(&self) -> Option<&Search> {
        match &self.mode {
            ViewMode::Search(search) => Some(search),
            _ => None,
        }
    }

    fn search_mut(&mut self) -> Option<&mut Search> {
        match &mut self.mode {
            ViewMode::Search(search) => Some(search),
            _ => None,
        }
    }

    /// Starts a search in the contents, or with `None` ends one.
    fn set_search(&mut self, search: Option<Search>) {
        match search {
            Some(search) => {
                debug_assert!(matches!(
                    self.mode,
                    ViewMode::Contents | ViewMode::Search(_)
                ));
                self.mode = ViewMode::Search(search);
            }
            None => {
                if matches!(self.mode, ViewMode::Search(_)) {
                    self.mode = ViewMode::Contents;
                }
            }
        }
    }

    fn take_search(&mut self) -> Option<Search> {
        match std::mem::replace(&mut self.mode, ViewMode::Contents) {
            ViewMode::Search(search) => Some(search),
            other => {
                self.mode = other;
                None
            }
        }
    }
}

impl buffer::LineLinks for App {
    fn supports_link_preview(&self) -> bool {
        self.entries.is_none() && self.buffer.document.mode().document().is_some()
    }
    fn preview_link(&self, hover: bool) -> Option<buffer::PreviewLink<'_>> {
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        let hovered = hover
            .then_some(self.hovered_link)
            .flatten()
            .and_then(|(row, start, end)| {
                self.view
                    .links_on(row)
                    .iter()
                    .find(|hit| hit.start == start && hit.end == end)
            });
        let hit = hovered
            .or_else(|| self.point_link_span())
            .or_else(|| self.view.links_on(self.cursor).first())?;
        Some(buffer::PreviewLink {
            target: self.source.get(hit.drawn.target.0..hit.drawn.target.1)?,
            anchor: hit.drawn.anchor,
            minimum_columns: hit.end.saturating_add(1),
            prepared_offset: self.source_byte_base.checked_add(hit.drawn.target.0)?,
        })
    }
    fn link_at_point(&self) -> Option<buffer::SelectedLink> {
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        let hit = self.point_link_span()?;
        let hit = self.link_hit(hit);
        Some(buffer::SelectedLink {
            target: hit.target,
            prepared_offset: hit.prepared_offset,
        })
    }
    fn first_link_on_line(&self) -> Option<buffer::SelectedLink> {
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        self.view.links_on(self.cursor).first().map(|hit| {
            let hit = self.link_hit(hit);
            buffer::SelectedLink {
                target: hit.target,
                prepared_offset: hit.prepared_offset,
            }
        })
    }
}

impl PointMotion for App {
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::TEXT
    }

    fn window_rows(&self) -> WindowRows {
        let (start, end) = self.content_range();
        WindowRows {
            point: self.cursor,
            top: self.top as isize,
            start,
            end,
            height: self.viewport_height(),
        }
    }

    fn set_window_rows(&mut self, rows: WindowRows, _moved: Moved) {
        if self.cursor != rows.point {
            self.set_point_row(rows.point);
        }
        self.top = rows.top.max(0) as usize;
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        &mut self.recenter
    }
}

/// The rendered headings of an Org or Markdown window (and of generated
/// buffers such as `*log*`, one heading per entry) as its outline.
impl OutlineMotion for App {
    fn outline_levels(&self) -> &dyn OutlineLevels {
        &self.view.headings
    }

    fn entry_at_point(&self) -> Option<usize> {
        self.view
            .headings
            .partition_point(|heading| heading.row <= self.cursor)
            .checked_sub(1)
    }

    fn point_on_entry(&self, entry: usize) -> bool {
        self.view.headings[entry].row >= self.cursor
    }

    fn entry_row(&self, entry: usize) -> Option<usize> {
        self.view.headings.get(entry).map(|heading| heading.row)
    }

    fn go_to_entry(&mut self, entry: usize) {
        let row = self.view.headings[entry].row;
        self.point_to_row(row);
    }

    /// Moving up from the heading the window is narrowed to narrows to
    /// its parent instead.
    fn zoom_out_from(&mut self, entry: usize, parent: Option<usize>) -> bool {
        if let Some(parent) = parent {
            if self.narrowed_to == Some(self.view.headings[entry].offset) {
                self.narrowed_to = Some(self.view.headings[parent].offset);
                self.update_narrow_range();
            }
        }
        false
    }
}

impl CurrentLine for App {
    fn current_line_highlight(&mut self) -> &mut CurrentLineHighlight {
        &mut self.current_line_highlight
    }

    fn point_line(&self) -> usize {
        self.cursor
    }

    fn line_context(&self) -> LineContext {
        if self.viewport_preview.is_some() {
            LineContext::Standin
        } else if self.picker_rows.is_some() {
            LineContext::Picker
        } else if self.frame_layout().companion.is_some() {
            LineContext::Companion
        } else if self.tree_only() {
            LineContext::Hidden
        } else {
            LineContext::Normal
        }
    }

    fn contents_searching(&self) -> bool {
        self.search().is_some() && self.picker_rows.is_none()
    }
}

impl motion::CursorWindow for App {
    fn underlying_point(&self) -> Option<cell_map::Hit> {
        self.source_point().map(|point| cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visibility_state(&mut self) -> Option<&mut cursor_visibility::CursorVisibility> {
        Some(&mut self.cursor_visibility)
    }
    fn project_anchor(&self, anchor: cell_map::Hit) -> cursor_visibility::Projection {
        use cursor_visibility::{ProjectedPoint, Projection};
        let Some(position) = self.buffer.document.position(anchor.byte, anchor.affinity) else {
            return Projection::Unavailable;
        };
        if self
            .view
            .row_for_position(&self.buffer.document, self.source_byte_base, &position)
            .is_some()
        {
            return Projection::Visible { cell: None };
        }
        self.view
            .nearest_visible_position(&self.buffer.document, self.source_byte_base, &position)
            .map_or(Projection::Unavailable, |position| Projection::Hidden {
                proxy: ProjectedPoint {
                    hit: cell_map::Hit {
                        byte: position.byte(),
                        affinity: position.affinity(),
                    },
                    cell: None,
                },
            })
    }
    fn install_visibility_anchor(&mut self, hit: cell_map::Hit) {
        let Some(position) = self.buffer.document.position(hit.byte, hit.affinity) else {
            return;
        };
        let Some(row) =
            self.view
                .row_for_position(&self.buffer.document, self.source_byte_base, &position)
        else {
            return;
        };
        self.cursor = row;
        self.point = Some(position);
        self.keep_point_visible();
    }
    fn character_hit(&self) -> Option<cell_map::Hit> {
        if self.tree_visible || self.viewport_preview.is_some() || self.picker_rows.is_some() {
            return None;
        }
        let point = self.source_point()?;
        Some(cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visual_point(&self) -> Option<&motion::VisualPoint> {
        self.visual_point.as_ref()
    }
    fn unproven_content_row(&self) -> Option<usize> {
        let hidden =
            self.tree_visible || self.viewport_preview.is_some() || self.picker_rows.is_some();
        (!hidden && self.source_point().is_none()).then_some(self.cursor)
    }
    fn cell_point_valid(&self, point: &motion::VisualPoint) -> bool {
        let current = self.position_witness(point.witness.buffer, self.frame_layout());
        let Some(row) = point.content_row(&current) else {
            return false;
        };
        let Some(position) = self
            .buffer
            .document
            .position(point.target.hit.byte, point.target.hit.affinity)
        else {
            return false;
        };
        self.view
            .contains_position(&self.buffer.document, self.source_byte_base, row, &position)
    }
    fn put_cell_point(&mut self, point: motion::VisualPoint) {
        if !self.cell_point_valid(&point) {
            return;
        }
        let Some(position) = self
            .buffer
            .document
            .position(point.target.hit.byte, point.target.hit.affinity)
        else {
            return;
        };
        let row = point.witness.top + point.target.row - point.witness.body.y;
        let (start, end) = self.content_range();
        if !(start..end).contains(&row) {
            return;
        }
        self.cursor = row;
        self.point = Some(position);
        self.keep_point_visible();
        self.visual_point = Some(point);
    }
    #[cfg(test)]
    fn character_point(&self) -> Option<(&str, usize)> {
        if self.tree_visible || self.viewport_preview.is_some() {
            return None;
        }
        Some((&self.buffer.document, self.source_point()?.byte()))
    }
    fn put_character_point(&mut self, byte: usize) {
        self.visual_point = None;
        let Some(position) = self
            .buffer
            .document
            .position(byte, crate::document::Affinity::Before)
        else {
            return;
        };
        let Some(row) =
            self.view
                .row_for_position(&self.buffer.document, self.source_byte_base, &position)
        else {
            return;
        };
        let (start, end) = self.content_range();
        if !(start..end).contains(&row) {
            return;
        }
        self.cursor = row;
        self.keep_point_visible();
        self.point = Some(position);
    }
}

impl window::WindowInput for App {
    fn minibuffer_prompt(&self) -> Option<window::MinibufferPrompt<'_>> {
        self.entries
            .as_ref()
            .and_then(entry_view::EntryWindow::minibuffer_prompt)
    }
}

impl window::WindowPaint for App {
    fn reconcile_cursor(
        &mut self,
        layout: window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) {
        if let Some(buffer) = buffer {
            let witness = self.position_witness(buffer, layout);
            motion::reconcile_visibility(self, &witness);
        }
    }
    fn projected_cursor(
        &self,
        layout: window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) -> Option<canvas::CursorRequest> {
        if self.tree_visible || self.picker_rows.is_some() || self.viewport_preview.is_some() {
            return None;
        }
        let position = self.source_point()?;
        let witness = self.position_witness(buffer?, layout);
        let hit = cell_map::Hit {
            byte: position.byte(),
            affinity: position.affinity(),
        };
        if let Some(target) = self
            .visual_point
            .as_ref()
            .and_then(|point| point.projected(&witness, hit))
        {
            return Some(canvas::CursorRequest {
                witness,
                row: target.row,
                point: hit,
                boundary: canvas::CursorBoundary::Cell(target.column),
            });
        }
        let row =
            self.view
                .row_for_position(&self.buffer.document, self.source_byte_base, position)?;
        let relative = row.checked_sub(self.top)?;
        if relative >= layout.rects.body.height {
            return None;
        }
        let boundary = self
            .view
            .presented_boundary_for_position(&self.buffer.document, self.source_byte_base, position)
            .filter(|(mapped_row, _)| *mapped_row == row)
            .map_or(
                canvas::CursorBoundary::Source {
                    byte: position.byte(),
                    affinity: position.affinity(),
                },
                |(_, byte)| canvas::CursorBoundary::Display(byte),
            );
        Some(canvas::CursorRequest {
            witness,
            row: layout.rects.body.y + relative,
            point: cell_map::Hit {
                byte: position.byte(),
                affinity: position.affinity(),
            },
            boundary,
        })
    }
    fn companion_focused(&self) -> bool {
        self.tree_visible
    }
    fn paint_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        self.draw_leaf(canvas, layout, now)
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

impl buffer::PickerPanel for App {
    fn set_picker(&mut self, picker: Option<buffer::PickerRows>) {
        let was_preview = self.picker_rows.is_some() && self.picker_contents_only;
        self.picker_rows = picker.map(|picker| picker.rows);
        self.picker_contents_only = picker.is_none_or(|picker| picker.contents_only);
        self.current_line_highlight.set_picker(picker);
        if was_preview && picker.is_none() {
            self.refresh_tree_cache();
        }
    }
}

impl buffer::Fit for App {
    fn fitted(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn fit(&mut self, width: usize, height: usize) {
        if (self.width, self.height) != (width, height) || !self.styled_as_session() {
            self.reflow(width, height);
        }
    }
}

impl buffer::LandOnMark for App {
    fn land_on_mark(&mut self, mark: &FileMark) -> bool {
        if self.restore_on_mark(mark) {
            self.place_jump();
            true
        } else {
            false
        }
    }
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        let focused = self.tree_visible;
        self.buffer.marks.push(mark.mark.clone());
        let restored = self.pop_mark();
        self.tree_visible = focused;
        if !restored {
            // `pop_mark` keeps a mark it could not reach.
            self.buffer.marks.pop();
        }
        restored
    }
}

impl buffer::BufferMarks for App {
    fn own_marks(&self) -> Vec<Mark> {
        self.buffer.marks.snapshot()
    }

    fn clear_marks(&mut self) {
        self.buffer.marks.clear();
    }
}

impl buffer::PreviewDemand for App {
    fn preview_runtime(&self) -> &crate::mode::runtime::Runtime {
        &self.buffer.runtime
    }
}

impl buffer::Highlighting for App {
    fn pause_highlighting(&mut self) {
        self.suspend_link_preview();
        self.release_code_highlighting();
    }
}

fn source_line_offsets(source: &str) -> Vec<usize> {
    crate::document::source_line_offsets(source)
}

fn format_modified_label(modified: DateTime<Local>, now: DateTime<Local>) -> String {
    let recent = now
        .date_naive()
        .signed_duration_since(modified.date_naive())
        .num_days()
        <= 2;
    let format = match (modified.year() == now.year(), recent) {
        (true, true) => "%m-%d %H:%M",
        (true, false) => "%m-%d",
        (false, true) => "%Y-%m-%d %H:%M",
        (false, false) => "%Y-%m-%d",
    };
    modified.format(format).to_string()
}

impl App {
    fn visible_heading(&self, offset: usize) -> bool {
        let source_line = self
            .facts
            .source_line_offsets
            .partition_point(|&start| start <= offset);
        let (source_lines, top) = if let Some(preview) = &self.viewport_preview {
            (&preview.source_lines, preview.top.max(0) as usize)
        } else {
            (&self.view.source_lines, self.top)
        };
        source_lines
            .get(
                top..top
                    .saturating_add(self.viewport_height())
                    .min(source_lines.len()),
            )
            .is_some_and(|rows| rows.contains(&Some(source_line)))
    }

    fn selected_outline_index(&self) -> Option<usize> {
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
    fn window_start_outline_index(&self) -> Option<usize> {
        let heading = self.view.headings.get(
            self.view
                .headings
                .partition_point(|heading| heading.row <= self.top)
                .checked_sub(1)?,
        )?;
        self.outline_index_at(heading.offset)
    }

    /// The outline entry that starts at `offset`.
    fn outline_index_at(&self, offset: usize) -> Option<usize> {
        self.outline
            .partition_point(|item| item.offset <= offset)
            .checked_sub(1)
            .filter(|index| self.outline[*index].offset == offset)
    }

    fn contents_outline_index(&self) -> Option<usize> {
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

    /// The header row at `columns` as it would be drawn now, and its
    /// segments' columns.
    #[cfg(test)]
    fn breadcrumb(&mut self, columns: usize) -> (String, Vec<header_line::HeaderHit>) {
        self.with_header(|header, app| header.row(app, columns, Instant::now()))
    }

    #[cfg(test)]
    fn show_breadcrumb(&mut self) -> bool {
        !self.breadcrumb(self.width).1.is_empty()
    }

    // Mouse entry points receive window-local coordinates from FrameLayout.
    fn header_mouse_in(
        &mut self,
        mouse: MouseEvent,
        region: Option<window::InputRegion>,
    ) -> (bool, bool) {
        if self.tree_only() {
            return (false, false);
        }
        let hit = if let Some((column, _)) = region
            .and_then(|region| region.content_offset(mouse.column as usize, mouse.row as usize))
        {
            self.header.hit(column)
        } else {
            None
        };
        match mouse.kind {
            MouseEventKind::Moved => {
                let left = self.header.hover().is_some() && hit.is_none();
                let changed = self.header.set_hover(hit);
                if left {
                    // The breadcrumb path shown on hover leaves with the pointer.
                    self.echo_message = None;
                }
                if let Some(offset) = hit {
                    self.echo_message = self
                        .outline
                        .iter()
                        .find(|item| item.offset == offset)
                        .map(|item| Echo::transient(item.path.clone()));
                    (true, changed)
                } else {
                    (false, changed)
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(offset) = hit else {
                    return (false, false);
                };
                self.header.set_hover(Some(offset));
                self.echo_message = None;
                if let Some(index) = self.outline.iter().position(|item| item.offset == offset) {
                    let before = self.current_mark();
                    self.viewport_preview = None;
                    if self.narrowed_to.is_some_and(|root| root != offset) {
                        self.widen_content();
                    }
                    self.preview_outline_candidate(index);
                    self.push_mark_if_point_changed(before);
                }
                (true, true)
            }
            _ => (false, false),
        }
    }

    /// The quick preview in this window, for movement, while it stands in.
    fn preview_window(&mut self) -> Option<PreviewWindow<'_>> {
        let height = self.viewport_height();
        Some(PreviewWindow {
            preview: self.viewport_preview.as_mut()?,
            height,
            recenter: &mut self.recenter,
        })
    }

    fn zoom_content(&mut self) -> io::Result<()> {
        let Some(offset) = self.heading_at_cursor().map(|heading| heading.offset) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "jump target is outside every heading",
            ));
        };
        self.narrowed_to = Some(offset);
        if self.folded.remove(&offset) {
            self.reflow(self.width, self.height);
        } else {
            self.update_narrow_range();
            self.keep_point_visible();
        }
        Ok(())
    }

    fn widen_content(&mut self) {
        self.narrowed_to = None;
        self.narrow_range = None;
        self.keep_point_visible();
    }

    /// Widen when a jump put point outside the narrowed subtree.
    fn widen_to_cursor(&mut self) {
        let (start, end) = self.content_range();
        if self.cursor < start || self.cursor >= end {
            self.widen_content();
            self.place_jump();
        }
    }

    fn update_narrow_range(&mut self) {
        self.narrow_range = self.narrowed_to.and_then(|offset| {
            let position = self
                .view
                .headings
                .iter()
                .position(|heading| heading.offset == offset)?;
            let end = self
                .subtree_end_row(position)
                .unwrap_or(self.view.row_count());
            Some((self.view.headings[position].row, end))
        });
    }

    fn content_range(&self) -> (usize, usize) {
        self.narrow_range.unwrap_or((0, self.view.row_count()))
    }

    /// The source bytes of the narrowed subtree, from its heading to the
    /// next heading outside it: what a render of part of the buffer, such
    /// as the viewport preview, may cover. The whole source when not
    /// narrowed.
    fn narrowed_source_range(&self) -> std::ops::Range<usize> {
        let whole = 0..self.source.len();
        let Some(root) = self.narrowed_to else {
            return whole;
        };
        let Ok(entry) = self.outline.binary_search_by_key(&root, |item| item.offset) else {
            return whole;
        };
        let end = self.outline.subtree_end(entry);
        root..self
            .outline
            .get(end)
            .map_or(self.source.len(), |item| item.offset)
    }

    fn apply_initial_target(&mut self, target: &InitialTarget) -> io::Result<()> {
        let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
        match target {
            InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
                let line = anchor_source_line(&self.source, anchor)?;
                self.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(line)))?;
            }
            InitialTarget::Jump(JumpTarget::Line(line)) => {
                let mut offset = 0;
                let mut found = None;
                for (index, raw) in self.source.split_inclusive('\n').enumerate() {
                    if index + 1 == *line {
                        found = Some(offset);
                        break;
                    }
                    offset += raw.len();
                }
                let offset =
                    found.ok_or_else(|| invalid(format!("raw line {line} is outside the file")))?;
                if let Some(row) = self.view.row_for_line(*line).or_else(|| {
                    (0..self.view.row_count()).find(|row| self.view.row_contains_line(*row, *line))
                }) {
                    let raw_line = self.source[offset..].lines().next().unwrap_or("").trim();
                    let anchor_only = raw_line.starts_with("<<") && raw_line.ends_with(">>");
                    let marker_only = self
                        .view
                        .plain_row(row)
                        .trim()
                        .trim_matches('🏳')
                        .trim()
                        .is_empty();
                    self.set_point_row(if anchor_only && marker_only {
                        (row + 1..self.view.row_count())
                            .find(|next| !self.view.plain_row(*next).trim().is_empty())
                            .unwrap_or(row)
                    } else {
                        row
                    });
                } else {
                    let headings = visible_source(&self.source, &Folds::new(), true).headings;
                    if let Some(heading) = headings.before(offset) {
                        self.jump_to_heading(heading.offset)?;
                    } else {
                        self.set_point_row(self.view.first_row_at_or_after(*line).unwrap_or(0));
                    }
                }
                // The visible landing policy may choose a heading or nearby body
                // row; the requested source position remains the exact target.
                self.point = self.buffer.document.position(
                    self.source_byte_base + offset,
                    crate::document::Affinity::Before,
                );
                self.place_jump();
            }
            InitialTarget::Jump(JumpTarget::Id(id)) => {
                match self.org_id_heading_offset(id)? {
                    Some(offset) => {
                        self.jump_to_heading(offset)?;
                        self.place_jump();
                    }
                    // A file-level ID names the whole file: show its start.
                    None => {
                        self.set_point_row(0);
                        self.top = 0;
                    }
                }
            }
            InitialTarget::Jump(JumpTarget::Heading(query)) => {
                let (depth, text) = heading_target(query).map_err(invalid)?;
                let matcher = Orderless::new(text);
                let offset = self
                    .outline
                    .iter()
                    .find(|item| {
                        if !depth.is_none_or(|depth| depth.accepts(item.level)) {
                            return false;
                        }
                        let own_heading =
                            item.segments.last().map_or("", |(_, title)| title.as_str());
                        let own_heading = item.keyword.as_ref().map_or_else(
                            || own_heading.to_owned(),
                            |keyword| format!("{own_heading} {keyword}"),
                        );
                        matcher.matches(if depth.is_some() {
                            own_heading.as_str()
                        } else {
                            item.path.as_str()
                        })
                    })
                    .map(|item| item.offset)
                    .ok_or_else(|| invalid(format!("no heading matches {query:?}")))?;
                self.jump_to_heading(offset)?;
                self.place_jump();
            }
            InitialTarget::Search(query) => {
                if query.is_empty() {
                    return Err(invalid("--search needs a nonempty query".to_owned()));
                }
                self.start_search(1);
                let search = self.search_mut().unwrap();
                search.query = query.clone();
                search.input_cursor = query.chars().count();
                self.refresh_search();
            }
        }
        Ok(())
    }

    /// Point on the last row, with the rows before it filling the window.
    fn show_tail(&mut self) {
        self.set_point_row(self.content_range().1.saturating_sub(1));
        self.top = self
            .cursor
            .saturating_sub(self.viewport_height().saturating_sub(1));
    }

    /// `top` kept inside the narrowed subtree and short of the padded end:
    /// the one clamp for every jump that places the viewport.
    fn clamp_top(&self, top: usize) -> usize {
        let rows = self.window_rows();
        top.clamp(rows.start, rows.max_top(motion::EndRule::Padded))
    }

    fn jump_to_heading(&mut self, offset: usize) -> io::Result<()> {
        self.cursor_visibility.explicit_motion();
        let local_line = self
            .facts
            .source_line_offsets
            .partition_point(|start| *start <= offset);
        if local_line > 0 && local_line <= self.facts.source_line_offsets.len() {
            self.reveal_mark_ancestors(local_line);
        }
        if !self
            .view
            .headings
            .iter()
            .any(|heading| heading.offset == offset)
        {
            self.set_show_drawers(true);
        }
        let row = self
            .view
            .headings
            .iter()
            .find(|heading| heading.offset == offset)
            .map(|heading| heading.row)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "target heading is hidden")
            })?;
        self.set_point_row(row);
        Ok(())
    }

    fn reveal_link_target(&mut self, target: &InitialTarget) {
        let InitialTarget::Jump(JumpTarget::Line(line)) = target else {
            return;
        };
        if *line == 0 || *line > self.facts.source_line_offsets.len() {
            return;
        }
        self.reveal_mark_ancestors(*line);
        if self.view.row_for_line(*line).is_none() && !self.show_drawers {
            self.set_show_drawers(true);
            self.reveal_mark_ancestors(*line);
        }
    }

    /// `d` (`toggle-drawers`): whether drawers show next, the other way
    /// round from now, and the folds with every drawer's own fold dropped,
    /// so each drawer follows the switch (window plan,
    /// `decision-drawer-folds`).
    fn toggled_drawers(&self) -> (bool, Folds) {
        let mut folded = self.folded.clone();
        folded.open_drawers();
        (!self.show_drawers, folded)
    }

    /// Show or hide drawers and render again. Everything rendered with the
    /// other setting goes: the outline and the whole-document cache that
    /// search reveals matches from.
    fn set_show_drawers(&mut self, show: bool) {
        self.stage_show_drawers(show);
        self.outline = prepared_outline_items(
            &self.buffer.document,
            self.source_byte_base..self.source_byte_base + self.source.len(),
            show,
            self.source_line_base == 0,
        );
        self.outline_generation += 1;
        self.reflow(self.width, self.height);
    }

    /// Set drawer visibility for a render that happens in the background,
    /// dropping the whole-document cache rendered with the other setting.
    fn stage_show_drawers(&mut self, show: bool) {
        if self.show_drawers != show {
            self.full_plain_lines.clear();
        }
        self.show_drawers = show;
    }

    /// The offset of the heading whose drawer sets the ID, or `None` for
    /// an ID in the file's own drawer before the first heading.
    fn org_id_heading_offset(&self, wanted: &str) -> io::Result<Option<usize>> {
        let scope = self.source_byte_base..self.source_byte_base + self.source.len();
        let (section, heading) = self
            .buffer
            .document
            .structure()
            .property_section(wanted, false, scope)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Org ID {wanted:?} not found"),
                )
            })?;
        Ok(heading.then_some(section.start - self.source_byte_base))
    }

    fn highlighted_code_line(&mut self, row: usize) -> Option<&str> {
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

    fn poll_code_highlighting(&mut self) -> bool {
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
        current || preview
    }

    /// Drop highlighted code blocks and the whole-document render of a
    /// buffer the window left; drawing it again rebuilds what is on screen.
    fn release_code_highlighting(&mut self) {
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

    fn waiting_for_code_highlighting(&self) -> bool {
        self.highlighted_code
            .iter()
            .filter_map(Option::as_ref)
            .any(CodeHighlightCache::waiting)
            || self
                .viewport_preview
                .as_ref()
                .is_some_and(ViewportPreview::waiting_for_code_highlighting)
    }

    /// Whether to hold this frame back, keeping the previous screen whole,
    /// because code blocks on screen are still being highlighted (see
    /// `buffer::hold_for_styling`). Starts their workers.
    fn hold_for_code_highlighting(&mut self, now: Instant) -> bool {
        let mut since = self.code_hold_since.take();
        let hold = buffer::hold_for_styling(self, &mut since, now);
        self.code_hold_since = since;
        hold
    }

    /// Start highlighting every code block with a row on screen and report
    /// whether any of them is still waiting for its worker.
    fn visible_code_waiting(&mut self) -> bool {
        if self.tree_only() && self.frame_layout().companion.is_none() {
            return false;
        }
        let viewport = self.viewport_height();
        if let Some(preview) = self.viewport_preview.as_mut() {
            let first = preview.top.max(0) as usize;
            let end = (preview.top + viewport as isize).max(0) as usize;
            return preview.visible_code_waiting(&self.source, first, end);
        }
        let first = self.top;
        let end = self
            .top
            .saturating_add(viewport)
            .min(self.content_range().1);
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
    fn prefetch_code_row(&mut self) -> bool {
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

    fn heading_at_cursor(&self) -> Option<&HeadingRow> {
        self.view.headings.get(
            self.view
                .headings
                .partition_point(|heading| heading.row <= self.cursor)
                .checked_sub(1)?,
        )
    }

    fn mark_for_line(
        &self,
        local_line: usize,
        visual_row: usize,
        screen_offset: usize,
    ) -> Option<Mark> {
        let source_offset = *self
            .facts
            .source_line_offsets
            .get(local_line.checked_sub(1)?)?;
        let heading = self
            .outline
            .partition_point(|item| item.offset <= source_offset)
            .checked_sub(1)
            .and_then(|index| self.outline.get(index));
        let (heading_offset, line_in_heading) = if let Some(heading) = heading {
            let heading_line = self
                .facts
                .source_line_offsets
                .partition_point(|offset| *offset <= heading.offset);
            (
                Some(heading.offset + self.source_byte_base),
                local_line - heading_line,
            )
        } else {
            (None, 0)
        };
        Some(Mark {
            exact: None,
            heading_offset,
            line_in_heading,
            source_line: local_line + self.source_line_base,
            source_column: 1,
            visual_row,
            screen_offset,
        })
    }

    /// Unmapped rows at the top of the full view when it starts the document,
    /// such as the title row. They stand for line 1.
    fn leading_rows(&self) -> usize {
        if self.source_byte_base == 0 {
            leading_unmapped_rows(&self.view.source_lines)
        } else {
            0
        }
    }

    fn mark_at(&self, row: usize, top: usize) -> Option<Mark> {
        let (source_line, visual_row) =
            mark_line_and_visual_row(&self.view.source_lines, row, self.leading_rows())?;
        self.mark_for_line(source_line, visual_row, row.saturating_sub(top))
    }

    fn current_mark(&self) -> Option<Mark> {
        if let Some(preview) = &self.viewport_preview {
            let source_line = preview.source_line()?;
            let visual_row = mark_line_and_visual_row(
                &preview.source_lines,
                preview.cursor,
                preview.leading_rows(),
            )
            .filter(|(line, _)| *line == source_line)
            .map_or(0, |(_, visual_row)| visual_row);
            return self.mark_for_line(source_line, visual_row, preview.screen_offset());
        }
        let mark = self.mark_at(self.cursor, self.top)?;
        if let Some(position) = self.source_point() {
            let (line, column) = self.prepared_line_column(position.byte())?;
            let mut exact = self.mark_for_line(
                line.checked_sub(self.source_line_base)?,
                mark.visual_row,
                mark.screen_offset,
            )?;
            exact.source_column = column;
            exact.exact = Some(crate::position::SnapshotPosition::Prepared(
                position.clone(),
            ));
            return Some(exact);
        }
        Some(mark)
    }
    fn source_point(&self) -> Option<&crate::document::PreparedPosition> {
        self.point
            .as_ref()
            .filter(|position| position.revision() == &self.buffer.document.revision())
    }
    fn exact_point(&self) -> Option<&crate::document::PreparedPosition> {
        let position = self.source_point()?;
        self.view
            .contains_position(
                &self.buffer.document,
                self.source_byte_base,
                self.cursor,
                position,
            )
            .then_some(position)
    }
    fn set_point_row(&mut self, row: usize) {
        self.visual_point = None;
        self.cursor = row;
        self.point = self.view.row_boundary_position(
            &self.buffer.document,
            self.source_byte_base,
            row,
            false,
        );
    }
    fn prepared_line_column(&self, byte: usize) -> Option<(usize, usize)> {
        let document = &self.buffer.document;
        let line = document
            .facts()
            .source_line_offsets
            .partition_point(|start| *start <= byte)
            .max(1);
        let start = document
            .facts()
            .source_line_offsets
            .get(line - 1)
            .copied()
            .unwrap_or(0);
        Some((line, document.get(start..byte)?.chars().count() + 1))
    }
    /// A mapped click or search retains its exact validated preparation byte.
    fn editor_position(&self, line: usize) -> (usize, usize) {
        self.exact_point()
            .and_then(|position| self.prepared_line_column(position.byte()))
            .unwrap_or((line, 1))
    }

    #[cfg(test)]
    fn set_editor_column_from_click(&mut self, row: usize, screen_column: usize) {
        self.point = None;
        let display = self.view.plain_row(row);
        let mut column: usize = 0;
        let mut byte = display.len();
        for (at, ch) in display.char_indices() {
            let width = ch.width().unwrap_or(0);
            if column.saturating_add(width) > screen_column {
                byte = at;
                break;
            }
            column += width;
        }
        self.set_prepared_point_from_row_byte(row, byte);
    }
    #[cfg(test)]
    fn set_prepared_point_from_row_byte(&mut self, row: usize, byte: usize) {
        let Some(position) = self.view.position_at_plain_byte(
            &self.buffer.document,
            self.source_byte_base,
            row,
            byte,
        ) else {
            return;
        };
        self.point = Some(position);
    }
    fn retain_exact_mark(&mut self, mark: &Mark) {
        self.point = None;
        let document = &self.buffer.document;
        if let Some(position) = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
            .filter(|position| position.revision() == &document.revision())
        {
            if let Some(row) = self
                .view
                .row_for_position(document, self.source_byte_base, position)
            {
                self.cursor = row;
            }
            self.point = Some(position.clone());
            return;
        }
        let Some(start) = document
            .facts()
            .source_line_offsets
            .get(mark.source_line.saturating_sub(1))
            .copied()
        else {
            return;
        };
        let Some(line) = document.get(start..).and_then(|text| text.lines().next()) else {
            return;
        };
        let byte = start
            + line
                .char_indices()
                .nth(mark.source_column.saturating_sub(1))
                .map_or(line.len(), |(byte, _)| byte);
        let Some(position) = document.position(byte, crate::document::Affinity::Before) else {
            return;
        };
        if let Some(row) = self
            .view
            .row_for_position(document, self.source_byte_base, &position)
        {
            // A legacy row mark has no exact byte authority. Its default
            // column must not pull a later wrap back to the line's beginning.
            if mark.source_column == 1 && row != self.cursor {
                return;
            }
            self.set_point_row(row);
            self.point = Some(position);
        }
    }

    fn local_line_for_mark(&self, mark: &Mark) -> Option<usize> {
        if let Some(offset) = mark
            .heading_offset
            .and_then(|offset| offset.checked_sub(self.source_byte_base))
        {
            if let Ok(index) = self
                .outline
                .binary_search_by_key(&offset, |item| item.offset)
            {
                let heading_line = self
                    .facts
                    .source_line_offsets
                    .partition_point(|start| *start <= offset);
                if let Some(line) = heading_line.checked_add(mark.line_in_heading) {
                    if let Some(&line_offset) =
                        self.facts.source_line_offsets.get(line.saturating_sub(1))
                    {
                        if self
                            .outline
                            .get(index + 1)
                            .is_none_or(|next| line_offset < next.offset)
                        {
                            return Some(line);
                        }
                    }
                }
            }
        }
        mark.source_line
            .checked_sub(self.source_line_base)
            .filter(|line| *line > 0 && *line <= self.facts.source_line_offsets.len())
    }

    fn row_for_mark(&self, mark: &Mark) -> Option<usize> {
        if let Some(position) = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
        {
            if let Some(row) =
                self.view
                    .row_for_position(&self.buffer.document, self.source_byte_base, position)
            {
                return Some(row);
            }
        }
        let local_line = self.local_line_for_mark(mark)?;
        let leading = self.leading_rows();
        if local_line == 1 && leading > 0 {
            if mark.visual_row < leading {
                return Some(mark.visual_row);
            }
            let mut row = (leading..self.view.source_lines.len())
                .find(|row| self.view.row_contains_line(*row, 1))?;
            for _ in leading..mark.visual_row {
                if !self.view.row_contains_line(row + 1, 1) {
                    break;
                }
                row += 1;
            }
            return Some(row);
        }
        let target_offset = self.facts.source_line_offsets[local_line - 1];
        let heading_index = self
            .view
            .headings
            .partition_point(|heading| heading.offset <= target_offset);
        let first_possible_row = heading_index
            .checked_sub(1)
            .map_or(0, |index| self.view.headings[index].row);
        let mut row = (first_possible_row..self.view.source_lines.len())
            .find(|row| self.view.row_contains_line(*row, local_line))?;
        for _ in 0..mark.visual_row {
            if !self.view.row_contains_line(row + 1, local_line) {
                break;
            }
            row += 1;
        }
        Some(row)
    }

    fn push_mark(&mut self, mark: Mark) {
        if self
            .buffer
            .marks
            .last()
            .is_some_and(|last| last.same_location(&mark))
        {
            return;
        }
        if self.buffer.marks.len() == 64 {
            self.buffer.marks.remove(0);
        }
        self.buffer.marks.push(mark);
    }

    fn push_mark_if_point_changed(&mut self, before: Option<Mark>) {
        if let Some(before) = before {
            if self
                .current_mark()
                .is_some_and(|after| !after.same_location(&before))
            {
                self.push_mark(before);
            }
        }
    }

    fn mark_is_current(&self, mark: &Mark) -> bool {
        self.current_mark()
            .is_some_and(|current| current.same_location(mark))
    }

    fn discard_current_mark(&mut self) {
        if self.buffer.marks.last().is_some_and(|mark| {
            self.link_landing
                .as_ref()
                .is_some_and(|landing| landing.same_location(&mark))
                && self.mark_is_current(&mark)
        }) {
            self.buffer.marks.pop();
            self.link_landing = None;
        }
    }

    fn record_link_landing(&mut self) {
        if let Some(mark) = self.current_mark() {
            self.push_mark(mark.clone());
            self.link_landing = Some(mark);
        }
    }

    fn pulse_mark(&self) -> Option<Mark> {
        if self.viewport_preview.is_some() {
            self.current_mark()
        } else {
            self.mark_at(self.cursor, self.top)
        }
    }

    fn pulse_link_target(&mut self, target: &str) {
        self.link_flash = self.pulse_mark().and_then(|mark| {
            let local_line = self.local_line_for_mark(&mark)?;
            let search = target.rsplit_once("::").map_or(target, |(_, part)| part);
            let heading_title = (search.starts_with("id:") || search.starts_with('#'))
                .then(|| {
                    let offset = self.facts.source_line_offsets[local_line - 1];
                    self.outline
                        .iter()
                        .find(|item| item.offset == offset)
                        .and_then(|item| item.segments.last())
                        .map(|(_, title)| title.clone())
                })
                .flatten();
            let mut start = self.cursor;
            while start > 0 && self.view.row_contains_line(start - 1, local_line) {
                start -= 1;
            }
            let mut end = self.cursor;
            while self.view.row_contains_line(end, local_line) {
                end += 1;
            }
            let rows = (start..end).map(|row| self.view.plain_row(row));
            let exact = heading_title
                .or_else(|| regex_link_match(search, rows.clone()))
                .or_else(|| link_target_needle(target))
                .and_then(|needle| {
                    let anchor = format!("<<{needle}>>");
                    let needle = if rows.clone().any(|line| line.contains(&anchor)) {
                        anchor
                    } else {
                        needle
                    };
                    rows.clone()
                        .any(|line| line.contains(&needle))
                        .then_some(needle)
                });
            Some(LinkPulse::new(mark.source_line, exact.unwrap_or_default()))
        });
    }

    fn link_flash_deadline(&self) -> Option<Instant> {
        self.link_flash.as_ref().map(LinkPulse::next_deadline)
    }

    fn pulse_current_line(&mut self) {
        self.link_flash = self
            .pulse_mark()
            .map(|mark| LinkPulse::new(mark.source_line, String::new()));
    }

    fn expire_link_flash(&mut self, now: Instant) -> bool {
        if let Some(pulse) = &mut self.link_flash {
            if pulse.finished(now) {
                self.link_flash = None;
                return true;
            }
            return pulse.advance(now);
        }
        false
    }

    fn record_link_jump(&mut self, before: Option<Mark>) {
        let changed = before
            .clone()
            .is_some_and(|mark| !self.mark_is_current(&mark));
        self.push_mark_if_point_changed(before);
        if changed {
            self.record_link_landing();
        }
    }

    /// `Home`, `End` and `g s`, `g e`: to an edge of the rows, leaving a
    /// mark where point was.
    fn edge_with_mark(&mut self, edge: Move) {
        let before = self.cursor;
        let mark = self.current_mark();
        self.apply_move(edge);
        if self.cursor != before {
            if let Some(mark) = mark {
                self.push_mark(mark);
            }
        }
    }

    fn jump_with_mark(&mut self, navigate: impl FnOnce(&mut Self)) {
        self.cursor_visibility.explicit_motion();
        let before = self.current_mark();
        navigate(self);
        self.push_mark_if_point_changed(before);
    }

    fn reveal_mark_ancestors(&mut self, local_line: usize) {
        if self.reveal_line_ancestors(local_line, true) {
            self.reflow(self.width, self.height);
        }
    }

    /// Mutate folds without publishing an intermediate layout. Callers can
    /// combine restoration and reveal before reflowing once.
    fn reveal_line_ancestors(&mut self, local_line: usize, reveal_target_heading: bool) -> bool {
        let target_offset = self.facts.source_line_offsets[local_line - 1];
        let mut unfold = false;
        let outline_end = self
            .outline
            .partition_point(|heading| heading.offset <= target_offset);
        let mut next = outline_end.checked_sub(1);
        // The innermost heading holds the target in its body, unless the
        // target is the heading line itself.
        let mut own_body = next.is_some_and(|index| self.outline[index].offset < target_offset);
        if !own_body && !reveal_target_heading {
            next = next.and_then(|index| self.outline[index].parent);
        }
        while let Some(index) = next {
            unfold |= self.folded.reveal(self.outline[index].offset, own_body);
            own_body = false;
            next = self.outline[index].parent;
        }
        unfold | self.reveal_folded_elements(&[local_line])
    }

    fn pop_mark(&mut self) -> bool {
        let Some(mark) = self.buffer.marks.pop() else {
            return false;
        };
        let Some(local_line) = self.local_line_for_mark(&mark) else {
            self.buffer.marks.push(mark);
            return false;
        };
        self.cursor_visibility.explicit_motion();
        self.set_tree_only(false);
        self.set_tree_search(None);
        self.set_search(None);
        self.viewport_preview = None;
        self.reveal_mark_ancestors(local_line);
        if self.row_for_mark(&mark).is_none() && !self.show_drawers {
            self.set_show_drawers(true);
            self.reveal_mark_ancestors(local_line);
        }
        if let Some(row) = self.row_for_mark(&mark) {
            if self
                .link_landing
                .as_ref()
                .is_some_and(|landing| landing.same_location(&mark))
            {
                self.link_landing = None;
            }
            let (start, end) = self.content_range();
            if row < start || row >= end {
                self.widen_content();
            }
            self.set_point_row(row);
            self.retain_exact_mark(&mark);
            self.top = self.clamp_top(
                row.saturating_sub(
                    mark.screen_offset
                        .min(self.viewport_height().saturating_sub(1)),
                ),
            );
            return true;
        }
        self.buffer.marks.push(mark);
        false
    }

    fn select_heading(&mut self, offset: usize) {
        if let Some(heading) = self.shown_heading(offset) {
            self.set_point_row(heading.row);
            self.keep_point_visible();
        }
    }

    /// The heading at `offset` in the view, if it shows.
    fn shown_heading(&self, offset: usize) -> Option<&HeadingRow> {
        self.view
            .headings
            .iter()
            .find(|heading| heading.offset == offset)
    }

    /// The next heading, where `k` finds no next list item.
    fn next_heading(&mut self) {
        self.step_heading(true);
    }

    /// The previous heading, where `j` finds no previous list item.
    fn previous_heading(&mut self) {
        self.step_heading(false);
    }

    fn step_heading(&mut self, forward: bool) {
        let headings = &self.view.headings;
        if let Some(index) = entry_after(
            headings.len(),
            |index| headings[index].row,
            self.cursor,
            forward,
        ) {
            let row = headings[index].row;
            self.point_to_row(row);
        }
    }

    fn list_item(&mut self, forward: bool) -> bool {
        let Some(source_line) = self.view.source_lines.get(self.cursor).copied().flatten() else {
            return false;
        };
        let source_offset = self.facts.source_line_offsets[source_line - 1];
        if self
            .facts
            .source_blocks
            .partition_point(|(start, _)| *start <= source_offset)
            .checked_sub(1)
            .and_then(|index| self.facts.source_blocks.get(index))
            .is_some_and(|(_, end)| source_offset < *end)
        {
            return false;
        }
        let raw_line = |index: usize| {
            let start = self.facts.source_line_offsets[index];
            let end = self
                .facts
                .source_line_offsets
                .get(index + 1)
                .copied()
                .unwrap_or(self.source.len());
            self.source[start..end].trim_end_matches(['\r', '\n'])
        };
        let mut anchor = source_line - 1;
        loop {
            let line = raw_line(anchor);
            if list_item_indent(line).is_some() {
                break;
            }
            if line.trim().is_empty()
                || line
                    .bytes()
                    .next()
                    .is_some_and(|byte| !byte.is_ascii_whitespace())
                || anchor == 0
            {
                return false;
            }
            anchor -= 1;
        }
        let mut index = anchor;
        loop {
            let next = if forward {
                index
                    .checked_add(1)
                    .filter(|next| *next < self.facts.source_line_offsets.len())
            } else {
                index.checked_sub(1)
            };
            let Some(next) = next else { break };
            index = next;
            let line = raw_line(index);
            if line.trim().is_empty() {
                continue;
            }
            if list_item_indent(line).is_some() {
                let target = Some(index + 1);
                let row = if forward {
                    self.view.source_lines[self.cursor + 1..]
                        .iter()
                        .position(|line| *line == target)
                        .map(|delta| self.cursor + 1 + delta)
                } else {
                    self.view.source_lines[..self.cursor]
                        .iter()
                        .rposition(|line| *line == target)
                        .map(|mut row| {
                            while row > 0 && self.view.source_lines[row - 1] == target {
                                row -= 1;
                            }
                            row
                        })
                };
                if let Some(row) = row {
                    self.set_point_row(row);
                    self.keep_point_visible();
                    return true;
                }
                break;
            }
            if line
                .bytes()
                .next()
                .is_some_and(|byte| !byte.is_ascii_whitespace())
            {
                break;
            }
        }
        false
    }

    /// `RET` (`None`), `Left` and `Right` on the heading at point; see
    /// [`Folds::toggle`].
    fn set_fold(&mut self, fold: Option<bool>) {
        let parked_heading = (fold != Some(true))
            .then(|| {
                motion::CursorWindow::character_hit(self)
                    .and_then(|hit| self.cursor_visibility.parked_anchor(hit))
            })
            .flatten()
            .and_then(|anchor| {
                let local_byte = anchor.byte.checked_sub(self.source_byte_base)?;
                if local_byte > self.source.len() {
                    return None;
                }
                self.outline
                    .partition_point(|heading| heading.offset <= local_byte)
                    .checked_sub(1)
                    .map(|index| self.outline[index].offset)
            });
        let Some(offset) =
            parked_heading.or_else(|| self.heading_at_cursor().map(|heading| heading.offset))
        else {
            return;
        };
        self.folded.toggle(offset, fold);
        self.reflow(self.width, self.height);
        self.select_heading(offset);
    }

    /// The buffer's folds after a child-fold command on the outline item at
    /// `index`: `fold` closes every heading below it, at every depth, so it
    /// shows only its direct children, each collapsed; otherwise every
    /// heading below it opens. The heading itself stays open. A top-level
    /// heading with no children, or no heading (point above the first one),
    /// applies to every heading in the document, or in the narrowed subtree.
    /// `None` when `index` is a nested heading with no children.
    fn child_folds(&self, index: Option<usize>, fold: bool) -> Option<Folds> {
        let mut folded = self.folded.clone();
        let mut set = |offset: usize| {
            if fold {
                folded.insert(offset);
            } else {
                folded.remove(&offset);
            }
        };
        let subtree = index.map(|index| {
            let level = self.outline[index].level;
            let end = self.outline[index + 1..]
                .iter()
                .position(|item| item.level <= level)
                .map_or(self.outline.len(), |count| index + 1 + count);
            (index, end)
        });
        match subtree {
            Some((index, end)) if end > index + 1 => {
                for item in &self.outline[index + 1..end] {
                    set(item.offset);
                }
                folded.remove(&self.outline[index].offset);
            }
            Some((index, _)) if self.outline[index].parent.is_some() => return None,
            _ => {
                for (index, item) in self.outline.iter().enumerate() {
                    if self.outline_item_in_narrowing(index) {
                        set(item.offset);
                    }
                }
            }
        }
        Some(folded)
    }

    /// The buffer's folds after a fold depth command (`f <digit>`,
    /// `f <arrow>`): [`Folds::to_depth`] with [`crate::folds::DepthText::Shown`] over the
    /// headings of the whole buffer, or of the narrowed subtree, whose top
    /// heading is level 1. `FoldLevel(n)` shows levels 1 to `n` with their
    /// text, and nothing deeper; `FoldLevel(0)`, or the deepest level or
    /// past it, opens every heading and body. `FoldMoreLevels` and
    /// `FoldFewerLevels` move one level from the depth now, the deepest
    /// level shown ([`Folds::shown_depth`]); one more stops at the deepest
    /// level, which shows everything, and one less at the top level. Showing
    /// everything opens folded list items, blocks and drawers too, as Org's
    /// `org-fold-show-all`. Other commands leave the
    /// folds alone.
    fn depth_folds(&self, command: ViewCommand) -> Result<Folds, &'static str> {
        let headings = self.narrowed_levels()?;
        let folds = outline_tree::fold_depth_plan(&headings, &self.folded, command);
        let mut folded = self.with_folds_of(&headings, &folds);
        if folds.is_empty() {
            // Everything shows, as Org's `org-fold-show-all`: list items,
            // blocks and drawers open too.
            folded.open_within(self.narrowed_source_range(), |_| true);
        }
        Ok(folded)
    }

    /// The offsets and levels of the outline's headings, in order: of the
    /// whole buffer, or of the narrowed subtree, whose top heading is level
    /// 1. What the buffer-wide fold commands (`f`, `S-TAB`) act on.
    fn narrowed_levels(&self) -> Result<Vec<(usize, usize)>, &'static str> {
        let items: Vec<(usize, usize)> = self
            .outline
            .iter()
            .enumerate()
            .filter(|(index, _)| self.outline_item_in_narrowing(*index))
            .map(|(_, item)| (item.offset, item.level))
            .collect();
        let Some(top) = items.iter().map(|(_, level)| *level).min() else {
            return Err("No outline for this buffer");
        };
        Ok(items
            .into_iter()
            .map(|(offset, level)| (offset, level - top + 1))
            .collect())
    }

    /// The buffer's folds with those of `headings` (from
    /// [`App::narrowed_levels`]) replaced by `folds`; headings outside
    /// them keep theirs.
    fn with_folds_of(&self, headings: &[(usize, usize)], folds: &Folds) -> Folds {
        let mut folded = self.folded.clone();
        for (offset, _) in headings {
            folded.remove(offset);
        }
        folded.merge(folds, |_| true);
        folded
    }

    /// `S-TAB` (`org-shifttab`): the buffer's folds for the next view of
    /// [`Folds::global_cycle`] over the whole buffer, or the narrowed
    /// subtree, and that view. SHOW ALL opens the list items and blocks
    /// there too, and leaves drawer folds, as Org's SHOW ALL does.
    fn global_cycle_folds(&self) -> Result<(Folds, GlobalCycle), &'static str> {
        let headings = self.narrowed_levels()?;
        let now = self.folded.rebased(|offset| {
            headings
                .binary_search_by_key(&offset, |(heading, _)| *heading)
                .is_ok()
                .then_some(offset)
        });
        let (folds, view) = now.global_cycle(&headings);
        let mut folded = self.with_folds_of(&headings, &folds);
        if view == GlobalCycle::ShowAll {
            // As Org's SHOW ALL (`org-fold-show-all '(headings blocks)`):
            // drawers keep their folds.
            folded.open_within(self.narrowed_source_range(), |fold| fold != Fold::Drawer);
        }
        Ok((folded, view))
    }

    /// `TAB` (`org-cycle`): what it does at point, by the element the
    /// buffer's mode finds on point's line ([`crate::mode::Elements`]), as
    /// Org's `org-cycle` dispatches in a read-only buffer. On a heading
    /// line it cycles that heading, and on a plain list item's first line
    /// that item and its sub-items (the mode's `list_items`), both with
    /// [`Folds::cycle`]; on a block's `#+begin_` line or a drawer's
    /// `:NAME:` line it folds or opens that element alone
    /// ([`Fold::Block`], [`Fold::Drawer`]), as Org's
    /// `org-fold-hide-block-toggle` and `org-fold-hide-drawer-toggle`; in
    /// other text it moves point to the heading above, as Org's
    /// `org-back-to-heading`.
    fn cycle_at_point(&self) -> CycleAt {
        let Some(elements) = self.buffer.major_mode.elements() else {
            return CycleAt::Message("No outline for this buffer");
        };
        let line = self
            .view
            .source_first_lines
            .get(self.cursor)
            .copied()
            .flatten()
            .and_then(|line| {
                self.facts
                    .source_line_offsets
                    .get(line.checked_sub(1)?)
                    .copied()
            });
        let heading = line.map_or_else(
            || self.outline_index_at_cursor(),
            |line| {
                self.outline
                    .partition_point(|item| item.offset <= line)
                    .checked_sub(1)
            },
        );
        let start = heading.map_or(0, |index| self.outline[index].offset);
        let end = self
            .outline
            .get(heading.map_or(0, |index| index + 1))
            .map_or(self.source.len(), |item| item.offset);
        let element = line.map_or(Element::Text, |line| {
            elements.element_at(&self.source[start..end], line - start)
        });
        match (element, heading) {
            (Element::Heading, Some(index)) if line == Some(start) => {
                let (entries, subtree_end) = self.cycle_entries(index);
                let mut folded = self.folded.clone();
                let state = folded.cycle(&entries, subtree_end);
                CycleAt::Folds(folded, FoldLanding::Heading, state.message())
            }
            (Element::Item, _) => {
                // Only a line has an element other than text.
                let line = line.unwrap_or(start);
                let items = elements.list_items(&self.source[start..end], line - start);
                let entries: Vec<CycleEntry> = items
                    .iter()
                    .map(|item| CycleEntry {
                        offset: start + item.offset,
                        level: item.depth,
                        body: item.body,
                    })
                    .collect();
                let item_end = items.first().map_or(line, |item| start + item.end);
                let mut folded = self.folded.clone();
                let state = folded.cycle(&entries, item_end);
                CycleAt::Folds(folded, FoldLanding::Point, state.message())
            }
            (Element::Block | Element::Drawer, _) => {
                // Only a line has an element other than text.
                let line = line.unwrap_or(start);
                let fold = if element == Element::Block {
                    Fold::Block
                } else {
                    Fold::Drawer
                };
                let mut folded = self.folded.clone();
                let opened = folded.remove(&line);
                if !opened {
                    folded.set(line, Some(fold));
                }
                let state = if opened { "UNFOLDED" } else { "FOLDED" };
                CycleAt::Folds(folded, FoldLanding::Point, state)
            }
            (_, Some(index)) if !self.outline[index].preamble => {
                CycleAt::Heading(self.outline[index].offset)
            }
            (_, Some(_)) => CycleAt::Message("Before first heading"),
            (_, None) => CycleAt::Message("Before first heading"),
        }
    }

    /// The outline item at `index` and every item below it, as
    /// [`Folds::cycle`] reads them, and where its subtree ends.
    fn cycle_entries(&self, index: usize) -> (Vec<CycleEntry>, usize) {
        let level = self.outline[index].level;
        let end = self.outline[index + 1..]
            .iter()
            .position(|item| item.level <= level)
            .map_or(self.outline.len(), |count| index + 1 + count);
        let subtree_end = self
            .outline
            .get(end)
            .map_or(self.source.len(), |item| item.offset);
        let entries = (index..end)
            .map(|at| {
                let item = &self.outline[at];
                let next = self
                    .outline
                    .get(at + 1)
                    .map_or(self.source.len(), |next| next.offset);
                CycleEntry {
                    offset: item.offset,
                    level: item.level,
                    body: crate::org_scan::entry_shows_text(
                        &self.source[item.offset..next],
                        self.show_drawers,
                    ),
                }
            })
            .collect();
        (entries, subtree_end)
    }

    fn outline_index_at_cursor(&self) -> Option<usize> {
        let offset = self.heading_at_cursor()?.offset;
        self.outline.iter().position(|item| item.offset == offset)
    }

    /// `M-<right>` and `M-<left>`: fold or unfold every child heading of
    /// the heading at point; see [`App::child_folds`].
    fn set_child_folds(&mut self, fold: bool) {
        let Some(folded) = self.child_folds(self.outline_index_at_cursor(), fold) else {
            self.echo_message = Some("No child headings".to_owned().into());
            return;
        };
        self.apply_folds(folded, FoldLanding::Heading);
    }

    /// Show the buffer with `folded`. Point goes to where it lands under
    /// them (`landing`).
    fn apply_folds(&mut self, folded: Folds, landing: FoldLanding) {
        let heading = match landing {
            FoldLanding::Heading => self
                .landing_heading(&folded)
                .map(|index| self.outline[index].offset),
            FoldLanding::Point => None,
        };
        // The row's first line: a folded item keeps only that one.
        let line = self
            .view
            .source_first_lines
            .get(self.cursor)
            .copied()
            .flatten();
        if folded != self.folded {
            self.folded = folded;
            self.reflow(self.width, self.height);
        }
        match (landing, heading, line) {
            (FoldLanding::Heading, Some(offset), _) => self.select_heading(offset),
            (FoldLanding::Point, _, Some(line)) => {
                if let Some(row) = self.view.row_for_line(line) {
                    self.set_point_row(row);
                    self.keep_point_visible();
                }
            }
            _ => {}
        }
    }

    /// Where point lands when the buffer shows `folded`: the outline index
    /// of the heading point is in, or of its nearest ancestor that still
    /// shows, the topmost one whose fold hides the headings below it. A
    /// fold change applied at once ([`App::apply_folds`]) and one staged in
    /// the background ([`App::staged_fold_change`]) both put point here.
    fn landing_heading(&self, folded: &Folds) -> Option<usize> {
        let heading = self.outline_index_at_cursor()?;
        let mut landing = heading;
        let mut next = self.outline[heading].parent;
        while let Some(index) = next {
            if folded
                .get(self.outline[index].offset)
                .is_some_and(Fold::hides_headings)
            {
                landing = index;
            }
            next = self.outline[index].parent;
        }
        Some(landing)
    }

    fn position_indicator(&self) -> String {
        if self.tree_only() {
            let tree = self.tree_cache.as_ref().unwrap();
            return format!(
                "{}/{}",
                if tree.range_start == tree.range_end {
                    0
                } else {
                    tree.cursor - tree.range_start + 1
                },
                tree.range_end - tree.range_start,
            );
        }
        format!(
            "{}/{}",
            mark_line_and_visual_row(&self.view.source_lines, self.cursor, self.leading_rows())
                .map_or(0, |(line, _)| line + self.source_line_base),
            if self.total_source_lines == 0 {
                "?".to_owned()
            } else {
                self.total_source_lines.to_string()
            }
        )
    }

    #[cfg(test)]
    fn modeline(&self, columns: usize) -> String {
        modeline(self, columns)
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        self.refresh_buffer_state();
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if self.search().is_none() && window::companion_key(self, key) {
            return false;
        }
        if self.tree_only() {
            let close = self.tree_key(key);
            window::synchronize_companion(self);
            return close;
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
            self.recenter();
            return false;
        }
        self.recenter.reset();
        self.echo_message = None;
        if key.modifiers == KeyModifiers::ALT && key.code == KeyCode::Char('/') {
            return true;
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g') {
            if self.search().is_some() {
                self.cancel_search();
                return false;
            }
            return false;
        }
        if self.search().is_some() {
            if key.modifiers.contains(KeyModifiers::ALT)
                && key.code == KeyCode::Char('t')
                && self
                    .search()
                    .is_some_and(|search| search.mode == SearchMode::Headings)
            {
                let origin_top = self.search().unwrap().origin_top;
                self.cancel_search();
                self.start_outline_search();
                self.top = origin_top;
                return false;
            }
            self.edit_search(key);
            return false;
        }
        // Modifiers match exactly: C-d is not d, and C-q does not quit.
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, KeyCode::Char('t')) => self.start_outline_search(),
            (KeyModifiers::CONTROL, KeyCode::Char('s')) => self.start_search(1),
            (KeyModifiers::CONTROL, KeyCode::Char('r')) => self.start_search(-1),
            (KeyModifiers::ALT, KeyCode::Right) => {
                self.set_child_folds(true);
                return false;
            }
            (KeyModifiers::ALT, KeyCode::Left) => {
                self.set_child_folds(false);
                return false;
            }
            _ => {}
        }
        let code = if let Some(ch) = typed_char(key) {
            KeyCode::Char(ch)
        } else if key.modifiers.is_empty() {
            key.code
        } else {
            return false;
        };
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => return false,
            KeyCode::Char('t') => self.enter_tree(),
            KeyCode::Char('d') => {
                let source_line = self.view.source_lines.get(self.cursor).copied().flatten();
                let screen_offset = self.cursor.saturating_sub(self.top);
                let (show, folded) = self.toggled_drawers();
                self.folded = folded;
                self.set_show_drawers(show);
                if let Some(source_line) = source_line {
                    if let Some(row) = self.view.first_row_at_or_after(source_line) {
                        self.set_point_row(row);
                    }
                }
                self.top = self.clamp_top(self.cursor.saturating_sub(screen_offset));
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Char(' ') => {
                if let Some(motion) = scroll_key_move(code) {
                    self.apply_move(motion);
                }
            }
            KeyCode::Home => self.edge_with_mark(Move::Start),
            KeyCode::Char('G') | KeyCode::End => self.edge_with_mark(Move::End),
            KeyCode::Char('b') => {
                if self.pop_mark() {
                    self.pulse_current_line();
                }
            }
            KeyCode::Char('k') => {
                self.jump_with_mark(|app| {
                    if !app.list_item(true) {
                        app.next_heading();
                    }
                });
            }
            KeyCode::Char('j') => {
                self.jump_with_mark(|app| {
                    if !app.list_item(false) {
                        app.previous_heading();
                    }
                });
            }
            KeyCode::Char('l') | KeyCode::Char('n') => {
                self.jump_with_mark(|app| app.sibling_entry(true));
            }
            KeyCode::Char('h') | KeyCode::Char('p') => {
                self.jump_with_mark(|app| app.sibling_entry(false));
            }
            KeyCode::Char('u') => self.jump_with_mark(Self::up_entry),
            KeyCode::Enter => self.set_fold(None),
            KeyCode::Left => self.set_fold(Some(true)),
            KeyCode::Right => self.set_fold(Some(false)),
            KeyCode::Char('/') => self.start_search(1),
            _ => {}
        }
        false
    }

    #[cfg(test)]
    fn mouse(&mut self, mouse: MouseEvent) -> bool {
        let layout = self.frame_layout();
        let target = layout
            .route_mouse(mouse)
            .map_or(layout.leaf_target(), |routed| routed.target);
        self.mouse_in(mouse, layout, target)
    }

    fn picker_wheel(
        &mut self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
    ) {
        // External menu rows do not grant selection of native candidate data.
        if self.tree_only() {
            self.tree_mouse_in(mouse, layout.body_input(target));
        } else if self.search().is_some() {
            if matches!(target, window::MouseTarget::Window(_)) {
                self.mouse_in(mouse, layout, target);
            }
        } else if let Some(amount) = wheel_direction(mouse.kind) {
            self.recenter.reset();
            self.echo_message = None;
            self.hovered_link = None;
            self.scroll(amount);
        }
    }

    fn mouse_in(
        &mut self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
    ) -> bool {
        self.mouse_in_with_point_input(
            mouse,
            layout,
            target,
            cell_map::PointInput::direct_adapter(),
        )
    }

    fn mouse_in_with_position(
        &mut self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
        hit: Option<motion::VisualPoint>,
    ) -> bool {
        self.mouse_in_with_point_input(mouse, layout, target, cell_map::PointInput::Presented(hit))
    }

    fn mouse_in_with_point_input(
        &mut self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
        point_input: cell_map::PointInput,
    ) -> bool {
        if layout.panel_input(target) {
            if self.tree_only() {
                if wheel_direction(mouse.kind).is_some() {
                    return self.tree_mouse_in(mouse, layout.body_input(target));
                }
                return true;
            }
            if mouse.kind != MouseEventKind::Moved {
                self.recenter.reset();
            }
            if mouse.kind == MouseEventKind::Moved {
                let changed = self.hovered_link.take().is_some();
                if changed
                    && self
                        .echo_message
                        .as_ref()
                        .is_some_and(|echo| echo.kind() == EchoKind::Transient)
                {
                    self.echo_message = None;
                }
                return changed;
            }
            if wheel_direction(mouse.kind).is_some()
                || mouse.kind == MouseEventKind::Down(MouseButton::Left) && self.search().is_some()
            {
                self.echo_message = None;
                self.hovered_link = None;
            }
            if self.search().is_none() {
                if let Some(amount) = wheel_direction(mouse.kind) {
                    self.echo_message = None;
                    self.hovered_link = None;
                    self.scroll(amount);
                }
                return true;
            }
            let panel = layout.frame_panel();
            if let Some(search) = self.search_mut() {
                if search.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                ) {
                    search.rebase_if_wrapped();
                    let candidate = if search.mode == SearchMode::Lines {
                        search
                            .occurrences
                            .selected()
                            .map(|occurrence| occurrence.row)
                    } else {
                        search.matches.get(search.selected).copied()
                    };
                    let mode = search.mode;
                    if let Some(candidate) = candidate {
                        self.preview_search_candidate(mode, candidate);
                    }
                }
            }
            return true;
        }
        if self.tree_only() {
            return self.tree_mouse_in(mouse, layout.body_input(target));
        }
        if mouse.kind != MouseEventKind::Moved {
            self.recenter.reset();
        }
        let body = layout.body_input(target);
        let body_end = body.map_or(0, |body| body.visible.y + body.visible.height);
        let offset =
            body.and_then(|body| body.content_offset(mouse.column as usize, mouse.row as usize));
        let y = mouse.row as usize;
        let link = self.link_at_in(mouse, body);
        match mouse.kind {
            MouseEventKind::Moved => return self.update_hover_in(mouse, body),
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                self.echo_message = None;
                self.hovered_link = None;
                let amount = wheel_direction(mouse.kind).unwrap();
                if self.search().is_none() || y < body_end {
                    self.scroll(amount);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A click is a position too: the hover follows it.
                self.update_hover_in(mouse, body);
                if let Some(target) = link {
                    self.echo_message = Some(Echo::from(match self.follow_link(&target) {
                        Ok(()) => format!("Opened {target}"),
                        Err(error) => format!("Link failed: {error}"),
                    }));
                    return true;
                }
                self.echo_message = None;
                if let Some((_column, offset)) = offset {
                    let row = self.top + offset;
                    if row < self.content_range().1 {
                        if let Some(search) = self.search() {
                            let selected = if search.mode == SearchMode::Lines {
                                search
                                    .matches
                                    .iter()
                                    .position(|match_row| *match_row == row)
                            } else {
                                self.view.headings.iter().find(|h| h.row == row).and_then(
                                    |heading| {
                                        search.matches.iter().position(|index| {
                                            self.outline[*index].offset == heading.offset
                                        })
                                    },
                                )
                            };
                            if let Some(selected) = selected {
                                let search = self.search_mut().unwrap();
                                search.selected = selected;
                                search.rebase_if_wrapped();
                                self.set_point_row(row);
                                self.keep_point_visible();
                            }
                        } else {
                            let position = point_input
                                .validated_hit(|buffer| self.position_witness(buffer, layout))
                                .and_then(|hit| {
                                    self.buffer.document.position(hit.byte, hit.affinity)
                                })
                                .filter(|position| {
                                    self.view.contains_position(
                                        &self.buffer.document,
                                        self.source_byte_base,
                                        row,
                                        position,
                                    )
                                });
                            if position.is_none() && !point_input.fixture() {
                                return true;
                            }
                            let before = self.current_mark();
                            self.set_point_row(row);
                            self.keep_point_visible();
                            #[cfg(test)]
                            if matches!(point_input, cell_map::PointInput::UnpresentedFixture) {
                                self.set_editor_column_from_click(row, _column);
                            }
                            if let Some(position) = position {
                                self.point = Some(position);
                            }
                            self.push_mark_if_point_changed(before);
                        }
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// The same proved displayed-link fact serves Enter and passive preview.
    fn point_link_span(&self) -> Option<&crate::render::RowLink> {
        let position = self.source_point()?;
        let boundary = self.view.plain_boundary_on_row_for_position(
            &self.buffer.document,
            self.source_byte_base,
            position,
            self.cursor,
        );
        let local = position.byte().checked_sub(self.source_byte_base)?;
        self.view.links_on(self.cursor).iter().find(|hit| {
            boundary.is_some_and(|(row, byte)| {
                row == self.cursor && hit.plain.0 <= byte && byte < hit.plain.1
            }) || position.affinity() == crate::document::Affinity::Before
                && hit.drawn.target.0 <= local
                && local < hit.drawn.target.1
        })
    }

    /// The one hover update: the link under the pointer (or none) is
    /// highlighted and its target echoed. Motion and clicks both call it.
    /// Returns true when the highlight or the echo changed.
    fn update_hover_in(&mut self, mouse: MouseEvent, body: Option<window::InputRegion>) -> bool {
        let span = self.link_span_at_in(mouse, body);
        let hovered = span.map(|hit| (hit.row, hit.start, hit.end));
        // Motion over the link already hovered and echoed changes nothing,
        // and builds no echo text.
        if hovered.is_some()
            && hovered == self.hovered_link
            && self
                .echo_message
                .as_ref()
                .is_some_and(|echo| echo.kind() == EchoKind::Transient)
        {
            return false;
        }
        let next = span.map(|hit| Echo::transient(self.link_hit(hit).target));
        let changed = self.echo_message != next || self.hovered_link != hovered;
        self.echo_message = next;
        self.hovered_link = hovered;
        changed
    }

    fn link_at_in(&self, mouse: MouseEvent, body: Option<window::InputRegion>) -> Option<String> {
        self.link_hit_at_in(mouse, body).map(|hit| hit.target)
    }

    fn hovering_link(&self) -> bool {
        self.hovered_link.is_some() || self.header.hover().is_some()
    }

    fn link_hit_at_in(
        &self,
        mouse: MouseEvent,
        body: Option<window::InputRegion>,
    ) -> Option<LinkHit> {
        self.link_span_at_in(mouse, body)
            .map(|hit| self.link_hit(hit))
    }

    /// The drawn link under the pointer, without reading its target.
    fn link_span_at_in(
        &self,
        mouse: MouseEvent,
        body: Option<window::InputRegion>,
    ) -> Option<&crate::render::RowLink> {
        let (col, offset) = body?.content_offset(mouse.column as usize, mouse.row as usize)?;
        let row = self.top + offset;
        self.view
            .links_on(row)
            .iter()
            .find(|hit| col >= hit.start && col < hit.end)
    }

    #[cfg(test)]
    fn header_mouse(&mut self, mouse: MouseEvent) -> (bool, bool) {
        self.header_mouse_in(
            mouse,
            self.frame_layout()
                .header_input(window::MouseTarget::Window(self.frame_layout().window)),
        )
    }
    #[cfg(test)]
    fn link_at(&self, mouse: MouseEvent) -> Option<String> {
        self.link_at_in(
            mouse,
            self.frame_layout()
                .body_input(window::MouseTarget::Window(self.frame_layout().window)),
        )
    }

    /// A drawn link as the pointer and link following read it.
    fn link_hit(&self, hit: &crate::render::RowLink) -> LinkHit {
        LinkHit {
            row: hit.row,
            start: hit.start,
            end: hit.end,
            target: hit.drawn.target_text(&self.source),
            prepared_offset: self.source_byte_base.checked_add(hit.drawn.target.0),
        }
    }

    /// The rows as drawn, copied, for tests.
    #[cfg(test)]
    fn rows(&self) -> Vec<String> {
        (0..self.view.row_count())
            .map(|row| self.view.row(row).to_owned())
            .collect()
    }

    /// The rows without escapes, copied, for tests.
    #[cfg(test)]
    fn plain_rows(&self) -> Vec<String> {
        self.view.plain_rows().map(str::to_owned).collect()
    }

    /// Every link hit of the rows, in row order.
    #[cfg(test)]
    fn link_hits(&self) -> Vec<LinkHit> {
        self.view
            .links()
            .iter()
            .map(|hit| self.link_hit(hit))
            .collect()
    }

    fn source_origin(&self, row: usize) -> Option<crate::document::origins::Origin> {
        if row == self.cursor && self.viewport_preview.is_none() {
            if let Some(position) = self.exact_point() {
                return self.buffer.document.resolve_position(position);
            }
        }
        let line = self.mark_at(row, self.top)?.source_line;
        let document = &self.buffer.document;
        let offset = *document
            .facts()
            .source_line_offsets
            .get(line.saturating_sub(1))?;
        document.origins().resolve(offset)
    }
    fn editor_origin(&self) -> Option<crate::document::origins::Origin> {
        if self.viewport_preview.is_none() {
            if let Some(position) = self.source_point() {
                return self.buffer.document.resolve_position(position);
            }
        }
        let line = self.current_mark()?.source_line;
        let (line, column) = if self.viewport_preview.is_some() {
            (line, 1)
        } else {
            self.editor_position(line)
        };
        let document = &self.buffer.document;
        let start = *document
            .facts()
            .source_line_offsets
            .get(line.checked_sub(1)?)?;
        let text = document.get(start..)?.lines().next().unwrap_or("");
        let byte = text
            .char_indices()
            .nth(column.saturating_sub(1))
            .map_or(text.len(), |(byte, _)| byte);
        let offset = start + byte;
        document.resolve_position(&document.position(offset, crate::document::Affinity::Before)?)
    }
    fn follow_link(&self, target: &str) -> io::Result<()> {
        let origin = self.source_origin(self.cursor);
        if origin.is_none() && link_needs_source_base(target) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "This link has no source file position",
            ));
        }
        follow_link_from_path(
            origin
                .as_ref()
                .map_or(self.buffer.path.as_path(), |origin| {
                    origin.source.path.as_path()
                }),
            target,
        )
    }
}

/// The directory external link handlers resolve `path`'s links against. A
/// bare relative name such as `x.org` has an empty parent: use `.`.
fn link_directory(path: &Path) -> io::Result<PathBuf> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
}

fn follow_link_from_path(path: &Path, target: &str) -> io::Result<()> {
    let directory = link_directory(path)?;
    let mut directory = directory.to_string_lossy().into_owned();
    directory.push('/');
    let expression = format!(
        "(progn (require 'org) (let ((default-directory {})) (org-link-open-from-string {})))",
        elisp_string(&directory),
        elisp_string(&format!("[[{target}]]"))
    );
    let result = Command::new("emacsclient")
        .args(["-n", "--eval", &expression])
        .output()?;
    if result.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(crate::input_safety::external_message(
            &result.stderr,
        )))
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

    fn entry_on_screen(&self, entry: usize) -> bool {
        self.visible_heading(self.outline[entry].offset)
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        let item = &self.outline[entry];
        // The outline's title is the display form, computed once per build.
        let title = item.segments.last().map_or("", |(_, title)| title.as_str());
        if let Some(keyword) = &item.keyword {
            label.push_str(keyword);
            label.push(' ');
        }
        label.push_str(title);
        (item.offset, item.level)
    }
}

/// Remove every escape sequence, using the same sequence grammar as the row
/// backstop (`input_safety::escape_end`).
pub(super) fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|byte| *byte == 0x1B) {
        let start = index + offset;
        out.push_str(&text[copied..start]);
        index = crate::input_safety::escape_end(bytes, start);
        copied = index;
    }
    out.push_str(&text[copied..]);
    out
}

/// The document title as plain text, or `None` when there is no title or the
/// first heading already contains it (ignoring case).
fn distinct_org_title(app: &App) -> Option<String> {
    let title = plain_title_text(app.title.as_ref()?).into_owned();
    if title.is_empty() {
        return None;
    }
    let Some(first) = app
        .outline
        .iter()
        .find(|item| !item.preamble)
        .and_then(|item| item.segments.last())
    else {
        return Some(title);
    };
    (!first.1.to_lowercase().contains(&title.to_lowercase())).then_some(title)
}

/// The finished "Title:" row for an Org view, or `None` when the view does
/// not start at the top of the whole document or the title is not distinct.
/// The title comes from the whole document (`app.title`), so a preview slice
/// and the full render agree on whether the row exists.
fn org_title_row(app: &App, starts_document: bool, max_width: usize) -> Option<String> {
    const LABEL: &str = "Title: ";
    if !starts_document || !app.major_mode.org_source() {
        return None;
    }
    let title = distinct_org_title(app)?;
    let title = shorten_label(&title, max_width.saturating_sub(label_width(LABEL)));
    Some(format!(
        "{}Title:\x1b[0m {}{title}\x1b[0m",
        faces::ORG_DOCUMENT_INFO_KEYWORD,
        faces::ORG_DOCUMENT_TITLE
    ))
}

/// Rows before the first row that maps to a source line. With a title row
/// these stand for the top of the document.
fn leading_unmapped_rows(lines: &[Option<usize>]) -> usize {
    lines.iter().take_while(|line| line.is_none()).count()
}

/// The source line and the visual row within it for a mark at `row`. The
/// first `leading` unmapped rows (the title row) count as the first visual
/// rows of line 1, so rows that render line 1 follow them in numbering and
/// every row keeps a distinct mark.
fn mark_line_and_visual_row(
    lines: &[Option<usize>],
    row: usize,
    leading: usize,
) -> Option<(usize, usize)> {
    if row < leading {
        return Some((1, row));
    }
    let line = lines.get(row).copied().flatten()?;
    let mut visual_row = (0..row)
        .rev()
        .take_while(|index| lines[*index] == Some(line))
        .count();
    if line == 1 && row - visual_row == leading {
        visual_row += leading;
    }
    Some((line, visual_row))
}

/// Inserts the title row above the rendered document. The row maps to no
/// source line, so "first row at or after line N" lookups skip it and
/// `source_lines` stays monotonic wherever `#+TITLE` sits in the file.
fn prepend_org_title_row(rendered: &mut RenderOutput, row: &str) {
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

impl ModelineData for App {
    fn modeline_stale(&self) -> bool {
        self.buffer.document.resource().stale()
    }
    fn modeline_path(&self) -> &str {
        self.entries
            .as_ref()
            .map_or(self.buffer.path_label.as_str(), |entries| {
                entries.modeline_path()
            })
    }
    fn modeline_details(&self) -> &str {
        self.entries
            .as_ref()
            .map_or("", |entries| entries.modeline_details())
    }

    fn modeline_mode(&self) -> &'static MajorMode {
        self.buffer.major_mode
    }
}

impl PositionData for App {
    fn position_path(&self) -> &Path {
        &self.buffer.path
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

    fn position_label(&self) -> String {
        self.position_indicator()
    }

    fn modified_label(&self) -> Option<&str> {
        self.buffer.modified_label.as_deref()
    }

    fn link_pulse_line(&self) -> Option<usize> {
        self.link_flash.as_ref().map(|pulse| pulse.line)
    }
}

#[cfg(test)]
fn echo_with_right(left: Option<&str>, right: Option<&str>, columns: usize) -> Option<String> {
    let mut output = String::new();
    echo_with_right_into(&mut output, left, right, columns).then_some(output)
}

fn echo_with_right_into(
    output: &mut String,
    left: Option<&str>,
    right: Option<&str>,
    columns: usize,
) -> bool {
    output.clear();
    let left = left.unwrap_or("");
    let right = right.unwrap_or("");
    // Empty right notices do not require measuring either text.
    let decision = window::ResponsivePolicy::right_notice(window::RightNoticeRequest {
        allocated_columns: columns,
        left_cells: if right.is_empty() {
            0
        } else {
            visible_width(left)
        },
        right_cells: if right.is_empty() {
            0
        } else {
            visible_width(right)
        },
        has_right: !right.is_empty(),
    });
    let gap = match decision {
        window::RightNoticeDecision::LeftOnly { usable_cells } => {
            push_elided(output, left, usable_cells);
            return !left.is_empty();
        }
        window::RightNoticeDecision::Paired { gap_cells } => gap_cells,
    };
    output.push_str(left);
    for _ in 0..gap {
        output.push(' ');
    }
    output.push_str(right);
    true
}

fn elisp_string(text: &str) -> String {
    let mut result = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '"' => result.push_str("\\\""),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            _ => result.push(ch),
        }
    }
    result.push('"');
    result
}

const LINK_PULSE_DURATION: Duration = Duration::from_millis(800);
const LINK_PULSE_FRAME: Duration = Duration::from_millis(16);

/// Draw the echo area, the frame's last row: the which-key hint while one
/// is shown, else `echo` with its landing pulse, else an empty minibuffer.
#[cfg(test)]
fn draw_echo_area(
    canvas: &mut Canvas,
    which_key: Option<&str>,
    echo: Option<&str>,
    pulse: Option<&LinkPulse>,
) {
    let layout = window::FrameLayout::single(
        ScreenSize {
            width: canvas.width(),
            height: canvas.height(),
        },
        window::PanelRequest::default(),
        0,
    );
    draw_echo_area_in(canvas, layout.echo, which_key, echo, pulse);
}

fn draw_echo_area_in(
    canvas: &mut Canvas,
    rect: canvas::Rect,
    which_key: Option<&str>,
    echo: Option<&str>,
    pulse: Option<&LinkPulse>,
) {
    if rect.height == 0 {
        return;
    }
    let row = rect.y;
    let width = rect.width;
    search_ui::draw_prompt(canvas, row, which_key.or(echo).unwrap_or(""), width);
    if let Some(pulse) = pulse.filter(|_| which_key.is_none() && echo.is_some()) {
        draw_link_pulse(canvas, row, pulse, Instant::now(), None);
    }
}

/// Paint `pulse` over the text last written on `row` of `canvas`.
fn draw_link_pulse(
    canvas: &mut Canvas,
    row: usize,
    pulse: &LinkPulse,
    now: Instant,
    under: Option<[u8; 3]>,
) {
    if let Some((from, to)) = canvas.pulse_columns(&pulse.needle) {
        let to = pulse.max_columns.map_or(to, |limit| to.min(from + limit));
        canvas.pulse(
            row,
            from,
            to,
            pulse.background_rgb(now, under),
            pulse.strength(now),
        );
    }
}

#[derive(Clone)]
struct LinkPulse {
    line: usize,
    needle: String,
    /// Caps the pulse at this many columns from where it starts; `None`
    /// pulses the whole needle, or the whole trimmed row for an empty one.
    max_columns: Option<usize>,
    started: Instant,
    frame: u8,
}

impl LinkPulse {
    fn new(line: usize, needle: String) -> Self {
        Self {
            line,
            needle,
            max_columns: None,
            started: Instant::now(),
            frame: 0,
        }
    }

    /// The pulse of an echo-area `message`: it covers the message only, not
    /// the file time the row may also show at the right.
    fn echo(message: &str) -> Self {
        Self {
            max_columns: Some(visible_width(message)),
            ..Self::new(0, String::new())
        }
    }

    fn active(&self, now: Instant) -> bool {
        now >= self.started && !self.finished(now)
    }

    fn finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= LINK_PULSE_DURATION
    }

    fn next_deadline(&self) -> Instant {
        (self.started + LINK_PULSE_FRAME * (u32::from(self.frame) + 1))
            .min(self.started + LINK_PULSE_DURATION)
    }

    fn advance(&mut self, now: Instant) -> bool {
        let frame = (now.saturating_duration_since(self.started).as_millis() / 16)
            .min(u128::from(u8::MAX)) as u8;
        if frame > self.frame {
            self.frame = frame;
            true
        } else {
            false
        }
    }

    fn strength(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let phase = if elapsed < 0.3 {
            elapsed / 0.3
        } else {
            (0.8 - elapsed).max(0.0) / 0.5
        }
        .clamp(0.0, 1.0);
        phase * phase * (3.0 - 2.0 * phase)
    }

    /// The pulse's background at `now`, fading into `under`, the row's own
    /// background (the current line's), or the pulse's resting colour.
    fn background_rgb(&self, now: Instant, under: Option<[u8; 3]>) -> [u8; 3] {
        let strength = self.strength(now);
        let base = under
            .or(faces::PULSE_REST.bg)
            .unwrap_or_default()
            .map(f32::from);
        let peak = faces::PULSE_START.bg.unwrap_or_default().map(f32::from);
        let channel =
            |index: usize| (base[index] + (peak[index] - base[index]) * strength).round() as u8;
        [channel(0), channel(1), channel(2)]
    }
}

fn link_target_needle(target: &str) -> Option<String> {
    let target = target.rsplit_once("::").map_or(target, |(_, part)| part);
    if let Some(symbol) = target.strip_prefix("symbol:") {
        return symbol
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
    }
    if let Some(label) = target
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
    {
        return (!label.is_empty()).then(|| format!("(ref:{label})"));
    }
    if target.starts_with("<<") && target.ends_with(">>") {
        return Some(target.to_owned());
    }
    if let Some(anchor) = target.strip_prefix('#') {
        return (!anchor.is_empty()).then(|| anchor.to_owned());
    }
    if target.starts_with("line:") || target.parse::<usize>().is_ok() || target.starts_with("id:") {
        return None;
    }
    Some(target.trim_start_matches('*').trim().to_owned()).filter(|value| !value.is_empty())
}

fn regex_link_match<'a>(search: &str, lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let pattern = search.strip_prefix('/')?.strip_suffix('/')?;
    let regex = Regex::new(pattern).ok()?;
    lines
        .filter_map(|line| regex.find(line))
        .find(|found| !found.is_empty())
        .map(|found| found.as_str().to_owned())
}

fn stage_ends(source: &str) -> Vec<usize> {
    if source.len() <= 64 * 1024 {
        return vec![source.len()];
    }
    let bytes = source.as_bytes();
    let mut ends = Vec::new();
    let mut target = 8 * 1024;
    while target < bytes.len() {
        let end = bytes[..target]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        if end > ends.last().copied().unwrap_or(0) && end < bytes.len() {
            ends.push(end);
        }
        target = target.saturating_mul(8);
    }
    ends.push(bytes.len());
    ends
}

/// The heading tree for `--tree`, optionally narrowed (`--zoom`) to the
/// jump target's subtree. The command line never combines `--tree` with
/// `--search`, so only a jump target is taken.
pub(super) fn print_tree(
    source: &OutlineDocument,
    width: usize,
    target: Option<JumpTarget>,
    zoom: bool,
    color: bool,
    decorations: crate::render::Decorations,
) -> io::Result<String> {
    let target_offset = match target {
        Some(jump) => {
            // Without --zoom, a line inside the file that no heading covers
            // prints the whole tree; any other target that cannot be found,
            // and any narrowing to one, is an error.
            let lenient = !zoom
                && matches!(jump, JumpTarget::Line(line)
                    if line > 0 && line <= source.lines().count());
            let section = zoom_source_section(source, &InitialTarget::Jump(jump));
            let section = if lenient {
                section.ok()
            } else {
                Some(section?)
            };
            section.map(|section| section.as_ptr() as usize - source.as_ptr() as usize)
        }
        None => None,
    };
    let mut outline = prepared_outline_items(source, source.canonical_range(), false, false);
    if target_offset.is_some_and(|offset| !outline.iter().any(|item| item.offset == offset)) {
        outline = prepared_outline_items(source, source.canonical_range(), true, false);
    }
    let mut tree = build_tree_outline(
        source,
        source.literals().view(0..source.len()),
        source.todo_keywords(),
        &outline,
        width,
        true,
        decorations,
        crate::render::KeywordMarkers::Off,
    );
    if let Some(offset) = target_offset {
        tree.cursor = tree
            .offsets
            .iter()
            .position(|candidate| *candidate == offset)
            .unwrap_or(0);
    }
    if zoom {
        tree.narrow();
    }
    let mut output = String::new();
    for line in &tree.lines[tree.range_start..tree.range_end] {
        if color {
            output.push_str(line);
        } else {
            output.push_str(&strip_ansi(line));
        }
        output.push('\n');
    }
    Ok(output)
}

pub(super) fn print_zoomed_contents(
    source: &OutlineDocument,
    width: usize,
    target: Option<InitialTarget>,
    color: bool,
    decorations: crate::render::Decorations,
) -> io::Result<String> {
    let target =
        target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--zoom needs --jump"))?;
    let section = zoom_source_section(source, &target)?;
    // Same floor as the full `--print` preview.
    let render_width = width.max(12);
    let layout =
        crate::render::ParagraphLayout::for_mode(source.mode()).with_decorations(decorations);
    let at = section.as_ptr() as usize - source.as_ptr() as usize;
    let literals = source.literals().view(at..at + section.len());
    // The section renders with the whole document's TODO keywords.
    let render = |show_drawers| {
        render_view_with_source_highlighting(
            section,
            render_width,
            color,
            &Folds::new(),
            show_drawers,
            true,
            layout,
            literals,
            Some(source.todo_keywords()),
        )
        .text
    };
    let mut output = render(false);
    if output.trim().is_empty() {
        output = render(true);
    }
    Ok(output)
}

/// Printed `--tree` and `--zoom` output of a source buffer: its symbol tree,
/// or the subtree of the symbol the target selects, or (`--zoom` alone) that
/// symbol's own lines `line..=end_line`. The selection is the viewer's
/// ([`source_view::select_symbol`]).
pub(super) fn print_source_outline(
    mode: &'static crate::mode::MajorMode,
    bytes: &[u8],
    target: Option<&JumpTarget>,
    tree: bool,
    zoom: bool,
) -> Result<Vec<u8>, String> {
    let symbols = crate::source_outline::parse(mode, bytes);
    let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    let selected = if zoom {
        let target = target.ok_or("--zoom needs --jump")?;
        Some(source_view::select_symbol(
            mode,
            &symbols,
            target,
            lines.len(),
        )?)
    } else {
        None
    };
    let mut output = Vec::new();
    if tree {
        let entries = selected.map_or(0..symbols.len(), |index| index..symbols.subtree_end(index));
        for symbol in &symbols[entries] {
            output.extend_from_slice(symbol.tree_row().as_bytes());
            output.push(b'\n');
        }
    } else if let Some(index) = selected {
        let symbol = &symbols[index];
        // The excerpt is the file's own bytes, final newline or not.
        for line in &lines[symbol.line - 1..symbol.end_line.min(lines.len())] {
            output.extend_from_slice(line);
        }
    }
    Ok(output)
}

/// A heading as narrowing selects it.
struct RawHeading {
    offset: usize,
    line: usize,
    level: usize,
}
impl OutlineLevels for Vec<RawHeading> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].level
    }
}
impl outline_tree::OutlineExtents for Vec<RawHeading> {
    fn entry_start(&self, entry: usize) -> usize {
        self[entry].line
    }
    /// A section ends before the next heading of its level or above. Only
    /// a selection's candidate and its ancestors ask, so the scan stays short.
    fn entry_end(&self, entry: usize) -> usize {
        self.get(self.subtree_end(entry))
            .map_or(usize::MAX, |heading| heading.line - 1)
    }
}

/// Whether a block of `kind` holds literal text, where `<<target>>` and
/// `\label{}` are code rather than targets.
fn literal_block(kind: &str) -> bool {
    ["src", "example", "export", "comment"]
        .iter()
        .any(|literal| kind.eq_ignore_ascii_case(literal))
}

/// The line of a `<<anchor>>` target, or else of a `\label{anchor}`, outside
/// literal blocks. `<<<radio>>>` targets and longer bracket runs do not count.
fn anchor_source_line(source: &str, anchor: &str) -> io::Result<usize> {
    let marker = format!("<<{anchor}>>");
    let latex_marker = format!("\\label{{{anchor}}}");
    let outside_literals = || {
        crate::org_scan::lines(source).filter(|line| {
            !matches!(
                line.kind,
                crate::org_scan::LineKind::BlockLine { kind } if literal_block(kind)
            )
        })
    };
    let target = |text: &str| {
        text.match_indices(&marker).any(|(at, _)| {
            !text[..at].ends_with('<') && !text[at + marker.len()..].starts_with('>')
        })
    };
    outside_literals()
        .find(|line| target(line.text))
        .or_else(|| outside_literals().find(|line| line.text.contains(&latex_marker)))
        .map(|line| line.number)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("anchor {marker:?} not found"),
            )
        })
}

fn coderef_source_line(source: &str, target: &str) -> Option<usize> {
    let name = target.strip_prefix('(')?.strip_suffix(')')?;
    if name.is_empty() {
        return None;
    }
    let marker = format!("(ref:{name})");
    crate::org_scan::lines(source)
        .find(|line| {
            matches!(
                line.kind,
                crate::org_scan::LineKind::BlockLine { kind }
                    if kind.eq_ignore_ascii_case("src") || kind.eq_ignore_ascii_case("example")
            ) && line.text.contains(&marker)
        })
        .map(|line| line.number)
}

enum InternalLink {
    Here(InitialTarget),
    IdElsewhere(String),
}

#[derive(Clone)]
struct FileLink {
    path: PathBuf,
    revision: Option<String>,
    line: Option<usize>,
    search: Option<String>,
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn parsed_file_target(target: &str) -> Option<(Option<String>, &str, &str)> {
    let (revision, file) = if let Some(rest) = target.strip_prefix("file-rev:") {
        let (revision, file) = rest.split_once(':')?;
        if revision.len() < 4 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        (Some(revision.to_owned()), file)
    } else {
        (None, target.strip_prefix("file:")?)
    };
    let (filename, search) = file.split_once("::").unwrap_or((file, ""));
    if filename.is_empty() {
        return None;
    }
    Some((revision, filename, search))
}

fn link_needs_source_base(target: &str) -> bool {
    if target.starts_with("file:") || target.starts_with("file-rev:") {
        return parsed_file_target(target).is_none_or(|(_, filename, _)| {
            !Path::new(filename).is_absolute() && !filename.starts_with("~/")
        });
    }
    link_scheme(target).is_none_or(|scheme| matches!(scheme, "id" | "coderef" | "fuzzy" | "radio"))
}

/// A `file-rev:REV:PATH` link names the file at `PATH`: it opens the current
/// file whenever one resolves, and reads `PATH` at `REV` only when none does.
/// The revision keeps the link working after the file moves or goes away; it
/// never asks for historical content in place of a file that exists.
fn file_link_target(current: &Path, target: &str) -> Option<FileLink> {
    file_link_target_in(current, target, None)
}
fn file_link_target_in(
    current: &Path,
    target: &str,
    origin: Option<&crate::resource::OriginDescriptor>,
) -> Option<FileLink> {
    let (revision, filename, search) = parsed_file_target(target)?;
    // Mounted resources retain their presented namespace as the link base.
    // The physical origin remains available for source-relative snapshots.
    let physical_base = origin
        .filter(|origin| current == origin.path)
        .map(|origin| origin.cwd.join(origin.path.file_name().unwrap_or_default()));
    let path = resolve_link_path_in(
        physical_base.as_deref().unwrap_or(current),
        filename,
        revision.as_deref(),
        origin.and_then(|origin| {
            origin
                .link_repository
                .as_deref()
                .or(origin.repository.as_deref())
        }),
    )?;

    let line = search
        .strip_prefix("line:")
        .unwrap_or(search)
        .parse::<usize>()
        .ok()
        .filter(|line| *line > 0);
    // The worker classifies this path before mode dispatch and drops the pin
    // when a working-tree file or directory exists.
    Some(FileLink {
        path: normalize_path(&path),
        revision,
        line,
        search: (!search.is_empty()).then(|| search.to_owned()),
    })
}

fn empty_file_link_path(target: &str) -> bool {
    let file = if let Some(file) = target.strip_prefix("file:") {
        file
    } else if let Some(revision_and_file) = target.strip_prefix("file-rev:") {
        let Some((_, file)) = revision_and_file.split_once(':') else {
            return false;
        };
        file
    } else {
        return false;
    };
    file.split_once("::").unwrap_or((file, "")).0.is_empty()
}

fn unsupported_link_scheme(target: &str) -> Option<&str> {
    let scheme = link_scheme(target)?;
    (!matches!(
        scheme,
        "file" | "file-rev" | "id" | "line" | "coderef" | "http" | "https"
    ))
    .then_some(scheme)
}

fn link_scheme(target: &str) -> Option<&str> {
    let (scheme, _) = target.split_once(':')?;
    (!scheme.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')))
    .then_some(scheme)
}

#[derive(Default)]
struct RelatedMap {
    repos: Vec<PathBuf>,
    paths: Vec<(PathBuf, PathBuf)>,
    alt_root: Option<PathBuf>,
}

fn link_repo_roots(current: &Path) -> Vec<PathBuf> {
    let absolute = if current.is_absolute() {
        current.to_owned()
    } else {
        std::env::current_dir().unwrap_or_default().join(current)
    };
    let mut roots = Vec::new();
    let nearest = link_search_root(&absolute).to_owned();
    roots.push(nearest);
    for ancestor in absolute.parent().into_iter().flat_map(Path::ancestors) {
        if ancestor.join(".git").exists() && !roots.iter().any(|root| root == ancestor) {
            roots.push(ancestor.to_owned());
        }
    }
    roots
}

fn map_path(base: &Path, value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let path = if let Some(rest) = value.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    Some(normalize_path(&path))
}

fn related_map(current: &Path, roots: &[PathBuf]) -> RelatedMap {
    let mut map = RelatedMap::default();
    let absolute = if current.is_absolute() {
        current.to_owned()
    } else {
        std::env::current_dir().unwrap_or_default().join(current)
    };
    let outermost = roots.last().map(PathBuf::as_path);
    for directory in absolute.parent().into_iter().flat_map(Path::ancestors) {
        let file = directory.join(".ov-related-map");
        if !file
            .metadata()
            .is_ok_and(|metadata| metadata.len() <= 64 * 1024)
        {
            if Some(directory) == outermost {
                break;
            }
            continue;
        }
        let contents = std::fs::read_to_string(file).unwrap_or_default();
        for line in contents.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(path) = line
                .strip_prefix("alt-root:")
                .and_then(|value| map_path(directory, value))
                .filter(|path| path.is_dir())
            {
                if map.alt_root.is_none() {
                    map.alt_root = Some(path);
                }
                continue;
            }
            if let Some(path) = line
                .strip_prefix("repo ")
                .and_then(|value| map_path(directory, value))
            {
                if !map.repos.contains(&path) {
                    map.repos.push(path);
                }
            } else if let Some((from, to)) = line
                .strip_prefix("map ")
                .and_then(|value| value.split_once(" => "))
            {
                if let (Some(from), Some(to)) = (map_path(directory, from), map_path(directory, to))
                {
                    map.paths.push((from, to));
                }
            }
        }
        if Some(directory) == outermost {
            break;
        }
    }
    map
}

#[cfg(test)]
fn resolve_link_path(current: &Path, filename: &str, revision: Option<&str>) -> Option<PathBuf> {
    resolve_link_path_in(current, filename, revision, None)
}
fn resolve_link_path_in(
    current: &Path,
    filename: &str,
    revision: Option<&str>,
    repository: Option<&Path>,
) -> Option<PathBuf> {
    let mut roots = link_repo_roots(current);
    if let Some(repository) = repository {
        roots.insert(0, repository.to_owned());
    }
    let related = related_map(current, &roots);
    let mut candidates = Vec::new();
    if filename.starts_with("~/") || Path::new(filename).is_absolute() {
        let original = map_path(Path::new("/"), filename)?;
        candidates.push(original.clone());
        for (from, to) in &related.paths {
            if let Ok(suffix) = original.strip_prefix(from) {
                let mapped = normalize_path(&to.join(suffix));
                if !candidates.contains(&mapped) {
                    candidates.push(mapped);
                }
            }
        }
    } else {
        let absolute = if current.is_absolute() {
            current.to_owned()
        } else {
            std::env::current_dir().ok()?.join(current)
        };
        let parent = absolute.parent().unwrap_or(Path::new("."));
        candidates.push(normalize_path(&parent.join(filename)));
        for root in roots.iter().chain(&related.repos) {
            let candidate = normalize_path(&root.join(filename));
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    // Use the ordinary file-link search across all current candidates first.
    // Historical probes are only needed when that search finds no file.
    candidates
        .iter()
        .find(|path| path.is_file() || path.is_dir())
        .cloned()
        .or_else(|| {
            revision.and_then(|revision| {
                candidates
                    .iter()
                    .find(|path| historical_file_exists(path, revision))
                    .cloned()
            })
        })
        .or_else(|| candidates.into_iter().next())
}

fn internal_link(source: &str, path: &Path, target: &str) -> io::Result<Option<InternalLink>> {
    let target = if let Some(file) = target.strip_prefix("file:") {
        let Some((filename, search)) = file.split_once("::") else {
            return Ok(None);
        };
        let candidate = path.parent().unwrap_or(Path::new(".")).join(filename);
        let same_file = filename.is_empty()
            || match (candidate.canonicalize(), path.canonicalize()) {
                (Ok(candidate), Ok(path)) => candidate == path,
                _ => candidate == path,
            };
        if !same_file {
            return Ok(None);
        }
        search
    } else {
        target
    };
    if let Some(id) = target.strip_prefix("id:") {
        if id.is_empty() {
            return Ok(None);
        }
        return Ok(Some(if id_source_section(source, id)?.is_some() {
            InternalLink::Here(InitialTarget::Jump(JumpTarget::Id(id.to_owned())))
        } else {
            InternalLink::IdElsewhere(id.to_owned())
        }));
    }
    if let Some(line) = target.strip_prefix("line:") {
        return match line.trim().parse::<usize>() {
            Ok(line) if line > 0 => Ok(Some(InternalLink::Here(InitialTarget::Jump(
                JumpTarget::Line(line),
            )))),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("line target {target:?} needs a positive line number"),
            )),
        };
    }
    if let Some(id) = target.strip_prefix('#') {
        let line = if let Some(section) = property_source_section(source, "CUSTOM_ID", id)? {
            source[..section.as_ptr() as usize - source.as_ptr() as usize]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1
        } else {
            anchor_source_line(source, id).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("custom ID or anchor {id:?} not found"),
                )
            })?
        };
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.starts_with('(') && target.ends_with(')') {
        let line = coderef_source_line(source, target).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("code reference {target:?} not found"),
            )
        })?;
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.starts_with('*') {
        let title = target.trim_start_matches('*').trim();
        if title.is_empty() {
            return Ok(None);
        }
        let item = heading_named(source, title).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("heading {title:?} not found"),
            )
        })?;
        let line = source[..item.offset]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if let Ok(line) = anchor_source_line(source, target) {
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.contains(':') || target.contains('/') {
        return Ok(None);
    }
    Ok(heading_named(source, target).map(|item| {
        let line = source[..item.offset]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        InternalLink::Here(InitialTarget::Jump(JumpTarget::Line(line)))
    }))
}

/// The first heading of `source` whose title is `title`, compared as Org
/// compares a link's heading: without statistics cookies or extra spaces.
fn heading_named(source: &str, title: &str) -> Option<OutlineItem> {
    let wanted = crate::org_scan::normalize_heading(title);
    if wanted.is_empty() {
        return None;
    }
    outline_items(source, true).into_iter().find(|item| {
        item.segments
            .last()
            .is_some_and(|(_, own)| crate::org_scan::normalize_heading(own) == wanted)
    })
}

fn search_line_in_bytes(content: &[u8], search: &str) -> io::Result<usize> {
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(line);
        }
    }
    let search = search.strip_prefix("line:").unwrap_or(search);
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(line);
        }
    }
    let search = search
        .strip_prefix("<<")
        .and_then(|value| value.strip_suffix(">>"))
        .unwrap_or(search);
    let search = search.strip_prefix('#').unwrap_or(search);
    let search = search.trim_start_matches('*').trim();
    let expression = search
        .strip_prefix('/')
        .and_then(|value| value.strip_suffix('/'))
        .map(Regex::new)
        .transpose()
        .map_err(|error| {
            let detail = error.to_string();
            let reason = detail
                .lines()
                .last()
                .unwrap_or(&detail)
                .trim_start_matches("error: ");
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid link regular expression: {reason}"),
            )
        })?;
    let found = content
        .split(|byte| *byte == b'\n')
        .enumerate()
        .find(|(_, line)| {
            let line = String::from_utf8_lossy(line);
            expression
                .as_ref()
                .map_or_else(|| line.contains(search), |pattern| pattern.is_match(&line))
        });
    found.map(|(index, _)| index + 1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("search target {search:?} not found"),
        )
    })
}

fn org_file_search_target(source: &str, path: &Path, search: &str) -> io::Result<InitialTarget> {
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(InitialTarget::Jump(JumpTarget::Line(line)));
        }
    }
    let target = search
        .strip_prefix("<<")
        .and_then(|value| value.strip_suffix(">>"))
        .unwrap_or(search);
    match internal_link(source, path, target)? {
        Some(InternalLink::Here(target)) => Ok(target),
        Some(InternalLink::IdElsewhere(_)) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {target:?} not found in {}", display_home_path(path)),
        )),
        None => Ok(InitialTarget::Jump(JumpTarget::Line(search_line_in_bytes(
            source.as_bytes(),
            search,
        )?))),
    }
}

fn id_source_section<'a>(source: &'a str, wanted: &str) -> io::Result<Option<&'a str>> {
    property_source_section(source, "ID", wanted)
}

/// The section whose property drawer sets `property` to `wanted`: the
/// heading's subtree, or the whole file for a drawer before the first
/// heading (an org-roam file node). A value set twice is an error.
fn property_source_section<'a>(
    source: &'a str,
    property: &str,
    wanted: &str,
) -> io::Result<Option<&'a str>> {
    use crate::org_scan::LineKind;
    // The file itself is level 0: no heading closes its section.
    let mut current = (0, 0);
    let mut selected: Option<(usize, usize, Option<usize>)> = None;
    for line in crate::org_scan::lines(source) {
        match line.kind {
            LineKind::Heading(heading) => {
                if let Some((_, level, end)) = &mut selected {
                    if end.is_none() && heading.level <= *level {
                        *end = Some(line.offset);
                    }
                }
                current = (line.offset, heading.level);
            }
            LineKind::Property { key, value }
                if key.eq_ignore_ascii_case(property) && value == wanted =>
            {
                if selected.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("Org ID {wanted:?} occurs more than once"),
                    ));
                }
                selected = Some((current.0, current.1, None));
            }
            _ => {}
        }
    }
    Ok(selected.map(|(start, _, end)| &source[start..end.unwrap_or(source.len())]))
}

/// The subtree of the first heading matching `query`. Titles are split as
/// the renderer splits them (no keyword, priority cookie or tags), so this
/// fast text path selects the same heading as the interactive outline.
fn heading_source_section<'a>(source: &'a str, query: &str) -> io::Result<&'a str> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let (depth, text) = heading_target(query).map_err(invalid)?;
    let matcher = Orderless::new(text);
    let mut parents: Vec<(usize, std::borrow::Cow<'_, str>)> = Vec::new();
    let mut selected: Option<(usize, usize)> = None;
    for line in crate::org_scan::lines(source) {
        let crate::org_scan::LineKind::Heading(heading) = line.kind else {
            continue;
        };
        let level = heading.level;
        if let Some((start, selected_level)) = selected {
            if level <= selected_level {
                return Ok(&source[start..line.offset]);
            }
            continue;
        }
        while parents
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parents.pop();
        }
        let title = plain_title_text(heading.title);
        if depth.is_none_or(|depth| depth.accepts(level)) {
            let candidate = if depth.is_some() {
                heading
                    .keyword
                    .map_or_else(|| title.to_string(), |word| format!("{title} {word}"))
            } else {
                let mut path = parents
                    .iter()
                    .map(|(_, parent)| parent.as_ref())
                    .chain(std::iter::once(title.as_ref()))
                    .collect::<Vec<_>>()
                    .join(" / ");
                if let Some(word) = heading.keyword {
                    path.push(' ');
                    path.push_str(word);
                }
                path
            };
            if matcher.matches(&candidate) {
                selected = Some((line.offset, level));
            }
        }
        parents.push((level, title));
    }
    selected
        .map(|(start, _)| &source[start..])
        .ok_or_else(|| invalid(format!("no heading matches {query:?}")))
}

fn zoom_source_section<'a>(source: &'a str, target: &InitialTarget) -> io::Result<&'a str> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    if let InitialTarget::Jump(JumpTarget::Id(id)) = target {
        return id_source_section(source, id)?
            .ok_or_else(|| invalid(format!("Org ID {id:?} not found")));
    }
    if let InitialTarget::Jump(JumpTarget::Heading(query)) = target {
        return heading_source_section(source, query);
    }
    let headings: Vec<RawHeading> = crate::org_scan::lines(source)
        .filter_map(|line| match line.kind {
            crate::org_scan::LineKind::Heading(heading) => Some(RawHeading {
                offset: line.offset,
                line: line.number,
                level: heading.level,
            }),
            _ => None,
        })
        .collect();
    let selected = match target {
        InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
            let line = anchor_source_line(source, anchor)?;
            outline_tree::containing_entry(&headings, line).ok_or_else(|| {
                invalid(format!(
                    "anchor <<{anchor}>> on line {line} is inside no heading"
                ))
            })?
        }
        InitialTarget::Jump(JumpTarget::Line(line)) => {
            if *line == 0 || *line > source.lines().count() {
                return Err(invalid(format!("raw line {line} is outside the file")));
            }
            outline_tree::containing_entry(&headings, *line)
                .ok_or_else(|| invalid(format!("line {line} is inside no heading")))?
        }
        InitialTarget::Jump(JumpTarget::Id(_) | JumpTarget::Heading(_)) => unreachable!(),
        InitialTarget::Search(_) => return Err(invalid("--zoom needs a jump target".to_owned())),
    };
    let root = &headings[selected];
    let end = headings
        .get(headings.subtree_end(selected))
        .map_or(source.len(), |heading| heading.offset);
    Ok(&source[root.offset..end])
}

/// The section a jump into a large file loads alone, without `--zoom`: the
/// target's subtree, rendered as a section of the whole prepared document so
/// it keeps the document's facts, such as its TODO keywords.
fn large_file_section<'a>(
    source: &'a OutlineDocument,
    target: Option<&InitialTarget>,
    zoom: bool,
) -> io::Result<Option<&'a str>> {
    if zoom || source.len() <= 64 * 1024 {
        return Ok(None);
    }
    Ok(match target {
        Some(target @ InitialTarget::Jump(JumpTarget::Id(_) | JumpTarget::Heading(_))) => {
            Some(zoom_source_section(source, target)?)
        }
        Some(target @ InitialTarget::Jump(_)) => zoom_source_section(source, target).ok(),
        _ => None,
    })
}

/// The fold a fold key asks for, as [`Folds::toggle`] takes it: `RET`
/// toggles, `Left` folds and `Right` opens.
fn fold_key(code: KeyCode) -> Option<bool> {
    match code {
        KeyCode::Left => Some(true),
        KeyCode::Right => Some(false),
        _ => None,
    }
}

#[derive(Clone)]
struct FoldReturn {
    exact: Option<crate::document::PreparedPosition>,
    heading_line: usize,
    point_line: usize,
    visual_row: usize,
    screen_offset: usize,
}

fn pop_mark_unfolds_fold(app: &App, saved: Option<&FoldReturn>) -> bool {
    if app.tree_only() || app.search().is_some() {
        return false;
    }
    let Some(saved) = saved else {
        return false;
    };
    if interaction_position(app).0 != Some(saved.heading_line) {
        return false;
    }
    let Some(local_line) = saved.heading_line.checked_sub(app.source_line_base) else {
        return false;
    };
    let Some(offset) = app
        .facts
        .source_line_offsets
        .get(local_line.saturating_sub(1))
        .and_then(|offset| offset.checked_add(app.source_byte_base))
    else {
        return false;
    };
    app.shared.contains_fold(offset)
}

fn interaction_position(app: &App) -> (Option<usize>, isize, bool) {
    if let Some(preview) = &app.viewport_preview {
        (
            preview
                .source_line()
                .map(|line| line + app.source_line_base),
            preview.top,
            app.tree_only(),
        )
    } else {
        (
            app.view
                .source_lines
                .get(app.cursor)
                .copied()
                .flatten()
                .map(|line| line + app.source_line_base),
            app.top as isize,
            app.tree_only(),
        )
    }
}

fn heading_source_line(app: &App, offset: usize) -> usize {
    app.facts
        .source_line_offsets
        .partition_point(|start| *start <= offset)
        + app.source_line_base
}

fn restore_fold_point(app: &mut App, saved: &FoldReturn) {
    let Some(local_line) = saved.point_line.checked_sub(app.source_line_base) else {
        return;
    };
    if local_line == 0 || local_line > app.facts.source_line_offsets.len() {
        return;
    }
    let screen_offset = saved
        .screen_offset
        .min(app.viewport_height().saturating_sub(1));
    let preview = app
        .viewport_preview
        .is_some()
        .then(|| app.prepare_viewport_preview(app.show_drawers, &app.folded, Some(local_line)))
        .flatten();
    if let Some(mut preview) = preview {
        if preview.source_lines.get(preview.cursor) == Some(&Some(local_line)) {
            for _ in 0..saved.visual_row {
                if preview.source_lines.get(preview.cursor + 1) != Some(&Some(local_line)) {
                    break;
                }
                preview.cursor += 1;
            }
        }
        let max_top = preview.lines.len().saturating_sub(app.viewport_height()) as isize;
        preview.top = (preview.cursor as isize - screen_offset as isize).clamp(0, max_top);
        app.viewport_preview = Some(preview);
    } else if let Some(mut row) = app.view.row_for_line(local_line) {
        if app.view.row_contains_line(row, local_line) {
            for _ in 0..saved.visual_row {
                if !app.view.row_contains_line(row + 1, local_line) {
                    break;
                }
                row += 1;
            }
        }
        app.set_point_row(row);
        if let Some(position) = &saved.exact {
            if position.revision() == &app.buffer.document.revision() {
                app.point = Some(position.clone());
                if let Some(row) =
                    app.view
                        .row_for_position(&app.buffer.document, app.source_byte_base, position)
                {
                    app.cursor = row;
                }
            }
        }
        app.top = app.clamp_top(app.cursor.saturating_sub(screen_offset));
    }
}

fn frame_interval(width: usize) -> Duration {
    // Narrow terminals commonly run over a phone SSH connection. Limit all
    // terminal frames, including menus and background updates, to the same
    // rate so they cannot bypass scroll pacing.
    if width <= 60 {
        Duration::from_micros(33_334)
    } else {
        Duration::from_micros(16_667)
    }
}

/// The frame interval at `now`: the terminal's (`frame_interval`), or
/// `FAST_RUN_FRAME` while a fast run moves a picker that previews
/// (`previewing`). It is asked when a frame waits, not when the previous
/// one was drawn, so the frame after a run ends is not held to the run's
/// slower rate.
fn paced_frame_interval(
    width: usize,
    pace: &input_pace::InputPace,
    previewing: bool,
    now: Instant,
) -> Duration {
    let interval = frame_interval(width);
    if previewing && pace.in_fast_run(now) {
        interval.max(input_pace::FAST_RUN_FRAME)
    } else {
        interval
    }
}

fn frame_wait(deadline: Option<Instant>, now: Instant) -> Duration {
    deadline.map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
}

/// Resizes closer together than this are coalesced with those queued.
const RESIZE_BURST_GAP: Duration = Duration::from_millis(60);

/// Whether `link` is a web link, which opens in the browser after the
/// confirmation window.
fn is_web_link(link: &str) -> bool {
    link.starts_with("https://") || link.starts_with("http://")
}

/// Ask in the confirmation window whether to open `url` in the browser.
/// The window takes the echo area's place, so the link's hover echo goes.
fn ask_to_open_url(
    nav: &mut Navigation,
    overlay: &mut Overlay,
    messages: &mut MessageLog,
    url: String,
) {
    set_echo(&mut nav.app, nav.source_view.as_mut(), None);
    messages.push_link(&url, LinkEvent::AskBrowser);
    *overlay = Overlay::Confirm(Confirmation::new(
        ConfirmAction::OpenUrl(url),
        Instant::now(),
    ));
}

/// Close an answered confirmation: a Yes does what it asked. Every answer
/// is logged with its target and leaves its outcome in the echo area.
fn settle_confirmation(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    confirmation: Confirmation,
    answer: Answer,
) {
    let target = confirmation.shown_target().to_owned();
    let opened = match (confirmation.into_action(), answer) {
        (ConfirmAction::OpenUrl(url), Answer::Yes) => Some(external::open_url(&url)),
        (ConfirmAction::OpenUrl(_), Answer::No | Answer::TimedOut) => None,
    };
    let (event, status) = confirmation_outcome(&target, answer, opened);
    messages.push_link(&target, event);
    // The entry above records the outcome; no INFO copy of the echo.
    messages.mark_echo_logged(&status);
    set_echo(&mut nav.app, nav.source_view.as_mut(), Some(status));
}

/// The `*log*` event and the echo message of a confirmation's `answer`;
/// `opened` is the opener's start result after a Yes.
fn confirmation_outcome(
    target: &str,
    answer: Answer,
    opened: Option<io::Result<()>>,
) -> (LinkEvent, String) {
    match (answer, opened) {
        (Answer::Yes, Some(Err(error))) => (
            LinkEvent::Failed(error.to_string()),
            format!("Browser open failed: {error}"),
        ),
        (Answer::Yes, _) => (LinkEvent::Opened, format!("Opened {target}")),
        (Answer::No, _) => (LinkEvent::Declined, "Browser link cancelled".to_owned()),
        (Answer::TimedOut, _) => (
            LinkEvent::TimedOut,
            format!(
                "Browser link cancelled: no answer in {} s",
                confirm::TIMEOUT.as_secs()
            ),
        ),
    }
}

fn companion_view(nav: &mut Navigation) -> &mut dyn window::CompanionView {
    match &mut nav.source_view {
        Some(view) => view,
        None => &mut nav.app,
    }
}

/// The selected window's link hover.
fn selected_link_hover(nav: &mut Navigation) -> &mut dyn buffer::LinkHover {
    match &mut nav.source_view {
        Some(view) => view,
        None => &mut nav.app,
    }
}

fn run_companion_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
) -> io::Result<bool> {
    let waits_for_layout = nav.staging()
        && match command {
            ViewCommand::AcceptTree => companion_view(nav).tree_focused(),
            ViewCommand::HideTree => companion_view(nav)
                .companion()
                .is_some_and(|tree| tree.shown),
            _ => false,
        };
    if waits_for_layout {
        debug_assert!(nav.stage_wait.is_none());
        nav.stage_wait = Some(command);
        return Ok(true);
    }
    if command == ViewCommand::ToggleTree
        && widen_partial_zoom(
            nav,
            startup,
            target,
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            screen.width,
            screen.height,
        )?
    {
        return Ok(true);
    }
    Ok(window::companion_command(companion_view(nav), command))
}

fn set_echo(app: &mut App, source_view: Option<&mut SourceView>, message: Option<String>) {
    match (source_view, message) {
        (Some(view), Some(message)) => view.set_echo_message(message),
        (Some(view), None) => view.clear_echo_message(),
        (None, message) => app.echo_message = message.map(Echo::from),
    }
}

/// The `*log*` entry for a frame over budget: its timing, plus what was on
/// screen. Runs only for such a frame.
fn frame_report(
    (trigger, budget, total, phases): (Trigger, Duration, Duration, frame_timing::Phases),
    nav: &Navigation,
    keymap: &Keymap,
    screen: ScreenSize,
    written: presenter::Written,
) -> frame_timing::FrameReport {
    let location = nav.location();
    frame_timing::FrameReport {
        trigger,
        budget,
        total,
        phases,
        context: frame_timing::FrameContext {
            // Before the first input no mode is set yet.
            view: keymap.innermost_mode().map_or_else(
                || "first frame".to_owned(),
                |name| name.render(NameDisplay::Qualified),
            ),
            file: frame_timing::report_path(location.path, Some(location.mark.source_line)),
            window: format!("{}x{}", screen.width, screen.height),
            rows_written: written.rows,
            bytes_written: written.bytes,
            held: (!phases.code_hold.is_zero()).then_some("code highlighting"),
        },
    }
}

/// The session's data that generated buffers read (see
/// [`crate::mode::Generator`]), the one place it is gathered; `mode` is
/// the major mode of the buffer on screen.
fn session_data<'a>(
    messages: &'a MessageLog,
    keymap: &'a Keymap,
    mode: &'static MajorMode,
) -> crate::mode::SessionData<'a> {
    crate::mode::SessionData {
        log: messages,
        keymap,
        mode,
    }
}

/// The generated buffer a command shows: `*help*` for help, else `*log*`.
fn generated_path(command: ViewCommand) -> &'static str {
    if command == ViewCommand::Help {
        crate::mode::HELP_PATH
    } else {
        message_log::LOG_PATH
    }
}

/// Whether the window's switch to `path` is logged as an open: the first
/// time the session shows a file, never for the first buffer (logged when
/// it is read), a generated buffer such as `*log*`, a file shown before, or
/// a source file still being read (logged when it lands). This is the only
/// place a buffer switch logs an open, so each open is logged once.
fn logs_open(
    first: bool,
    generated: bool,
    pending_source: bool,
    recent: &[PathBuf],
    path: &Path,
) -> bool {
    !first && !generated && !pending_source && !recent.iter().any(|seen| seen == path)
}

/// Follow an `id:` link from `origin` to the file below its search root
/// that holds `id`. The lookup runs off the UI thread; the file then opens
/// like any followed document link, and a duplicate ID opens the preferred
/// copy, with a short warning in the echo area and the full list in the
/// message log.
fn follow_id_elsewhere(origin: &Path, id: &str) -> OpenJob {
    let root = link_search_root(origin).to_owned();
    let wanted = id.to_owned();
    OpenJob::spawn(format!("id:{id}"), "Org ID lookup", move |permit| {
        navigation::lookup_id(permit, &root, &wanted)
    })
}

/// Show what an open job prepared. A failed link is reported in the echo
/// area; the next stage of an open, such as the file an `id:` link found,
/// comes back as a job to keep pending.
fn finish_open(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    opened: Opened,
    screen: ScreenSize,
) -> io::Result<Option<OpenJob>> {
    match nav.finish_open(opened, screen.width, screen.height)? {
        Finished::Done(duplicate) => {
            fit_shown_document(nav, screen);
            if let Some(duplicate) = duplicate {
                announce_duplicate_id(nav, messages, &duplicate);
            }
            Ok(None)
        }
        Finished::Next(job) => Ok(Some(job)),
    }
}

/// Logs each problem of the faces file and says so in the echo area.
fn announce_face_problems(nav: &mut Navigation, messages: &mut MessageLog, problems: Vec<String>) {
    let Some(first) = problems.first() else {
        return;
    };
    let summary = if problems.len() == 1 {
        format!("Faces: {first} (M-x messages)")
    } else {
        format!("Faces: {} problems (M-x messages)", problems.len())
    };
    for problem in problems {
        messages.push_warning(format!("Faces: {problem}"));
    }
    nav.echo(summary);
}

/// Logs a duplicate ID and shows its one-line summary in the echo area.
fn announce_duplicate_id(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    duplicate: &crate::paths::DuplicateId,
) {
    let echo = format!("{} (M-x messages)", duplicate.summary);
    messages.push_duplicate_id(duplicate);
    messages.mark_echo_logged(&echo);
    nav.echo(echo);
}

fn link_search_root(path: &Path) -> &Path {
    path.ancestors()
        .find(|candidate| {
            candidate.join(".git").exists()
                || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
        })
        .or_else(|| path.parent())
        .unwrap_or(path)
}

/// The short wording for a failed `git show` that git's stderr `message`
/// explains in a few known ways, in the viewer's words; `None` for any other
/// failure. `path` is the file asked for at `revision`, if any.
fn short_git_failure(message: &str, path: Option<&str>, revision: &str) -> Option<String> {
    if message.contains("does not exist in") || message.contains("exists on disk, but not in") {
        path.map(|path| format!("{path} not in {revision}"))
    } else if message.contains("invalid object name")
        || message.contains("bad revision")
        || message.contains("unknown revision")
    {
        Some(format!("unknown revision {revision}"))
    } else if message.contains("not a git repository") {
        Some("not a git repository".to_owned())
    } else {
        None
    }
}

/// A failed `git show` that [`short_git_failure`] recognised: the echo area
/// shows `short` (its `Display`), and `full` is git's own text for `*log*`.
#[derive(Debug)]
struct GitFailure {
    short: String,
    full: String,
}

impl std::fmt::Display for GitFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.short)
    }
}

impl std::error::Error for GitFailure {}

/// The error for a failed `git show` with stderr `stderr`. A recognised
/// failure is a [`GitFailure`]; any other keeps git's wording.
fn git_failure(stderr: &[u8], path: Option<&str>, revision: &str) -> io::Error {
    let full = format!(
        "git show failed: {}",
        crate::input_safety::external_message(stderr)
    );
    match short_git_failure(&full, path, revision) {
        Some(short) => io::Error::other(GitFailure { short, full }),
        None => io::Error::other(full),
    }
}

/// Show a failed link in the echo area. When git failed in a way the echo
/// shortens, git's full text goes to `*log*`; only failures the user sees
/// are logged, never those of background previews.
fn report_link_failure(nav: &mut Navigation, messages: &mut MessageLog, error: &io::Error) {
    if let Some(failure) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<GitFailure>())
    {
        messages.push_error(failure.full.clone());
    }
    nav.echo(format!("Link failed: {error}"));
}

fn historical_file_bytes(path: &Path, revision: &str) -> io::Result<Vec<u8>> {
    let root = link_search_root(path);
    let relative = path.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file-rev path is outside its repository",
        )
    })?;
    let object = format!("{revision}:{}", relative.display());
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(["show", &object]);
    let output = run_command(
        &mut command,
        None,
        Instant::now() + GIT_DEADLINE,
        None,
        |_| true,
    )?;
    if output.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "git show exceeded its deadline",
        ));
    }
    if !output.success() {
        return Err(git_failure(
            &output.stderr,
            Some(&relative.display().to_string()),
            revision,
        ));
    }
    Ok(output.stdout)
}

fn historical_file_exists(path: &Path, revision: &str) -> bool {
    let root = link_search_root(path);
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let object = format!("{revision}:{}", relative.display());
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e", &object]);
    run_command(
        &mut command,
        None,
        Instant::now() + GIT_DEADLINE,
        None,
        |_| true,
    )
    .is_ok_and(|output| output.success())
}

/// The error for a link whose target is a directory. The reason comes first,
/// since the echo area cuts long paths at the edge.
pub(super) fn directory_link_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("target is a directory: {}", display_home_path(path)),
    )
}

/// The text of the buffer `link` names, as its mode loads it.
fn file_link_bytes(link: &FileLink) -> io::Result<Vec<u8>> {
    // The width only lays out a tool's text, such as a commit's stat.
    load_buffer_resource(link, mode_for(&link.path), 120)
        .map(|(resource, _)| resource.bytes.to_vec())
}

/// Shared immutable resource envelope; styled special text remains mode-owned.
fn load_resource_envelope(
    link: &FileLink,
    preferred: Option<&'static MajorMode>,
    width: usize,
) -> io::Result<crate::loading::Envelope> {
    #[cfg(test)]
    if crate::worker::WorkerPermit::current().is_none() && !crate::frontend::is_virtual(&link.path)
    {
        let link = link.clone();
        return crate::worker::WorkerJob::spawn("Test resource load", move |permit| {
            load_resource_envelope_with_permit(&link, preferred, width, Some(permit), || {})
                .map_err(|error| error.to_string())
        })
        .wait_result()
        .map_err(io::Error::other);
    }
    load_resource_envelope_after(link, preferred, width, || {})
}

fn load_resource_envelope_after(
    link: &FileLink,
    preferred: Option<&'static MajorMode>,
    width: usize,
    after_read: impl FnOnce(),
) -> io::Result<crate::loading::Envelope> {
    let permit = crate::worker::WorkerPermit::current();
    load_resource_envelope_with_permit(link, preferred, width, permit.as_ref(), after_read)
}

fn load_resource_envelope_with_permit(
    link: &FileLink,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&crate::worker::WorkerPermit>,
    after_read: impl FnOnce(),
) -> io::Result<crate::loading::Envelope> {
    crate::loading::load_after_snapshot(
        &link.path,
        link.revision.as_deref(),
        preferred,
        width,
        permit,
        after_read,
        |path, pin, mode, width| {
            load_buffer_text(
                &FileLink {
                    path: path.to_owned(),
                    revision: pin.map(str::to_owned),
                    line: None,
                    search: None,
                },
                mode,
                width,
            )
        },
    )
}
fn load_buffer_resource(
    link: &FileLink,
    mode: &'static MajorMode,
    width: usize,
) -> io::Result<(Arc<crate::resource::ResourceData>, Option<Vec<String>>)> {
    let envelope = load_resource_envelope(link, Some(mode), width)?;
    Ok((envelope.resource, envelope.styled))
}

/// The text of the buffer `link` names in `mode`, `width` columns wide:
/// the file at the link's revision, a special buffer's text as its mode
/// loads it (such as a commit through `git show`), or the file's bytes.
fn load_buffer_text(
    link: &FileLink,
    mode: &'static MajorMode,
    width: usize,
) -> io::Result<crate::mode::LoadedText> {
    let plain = |plain| crate::mode::LoadedText {
        plain,
        styled: None,
    };
    if let Some(revision) = &link.revision {
        let bytes = historical_file_bytes(&link.path, revision)?;
        if crate::input_safety::looks_binary(&bytes) {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is a binary file", display_home_path(&link.path)),
            ))
        } else {
            Ok(plain(bytes))
        }
    } else if let Some(loaded) = mode.load_special(&link.path, width) {
        loaded
    } else if link.path.is_file() {
        crate::input_safety::read_text_bytes(&link.path).map(plain)
    } else if link.path.is_dir() {
        Err(directory_link_error(&link.path))
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} does not exist", display_home_path(&link.path)),
        ))
    }
}

/// Environment variables that let a user turn on delta features which break
/// the row layout (side-by-side, line numbers, hyperlinks, navigate markers)
/// even with `--no-gitconfig`.
const DELTA_LAYOUT_ENV: [&str; 3] = ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"];

/// Deadline for each `git` or `delta` run behind a view. These runs pass no
/// cancel flag of their own: on a worker thread `run_command` also obeys the
/// running job's cancellation and deadline, so cancelling an open kills them.
const GIT_DEADLINE: Duration = Duration::from_secs(10);

fn delta_command(width: usize) -> Command {
    let mut command = Command::new("delta");
    command.args([
        // Ignore the user's [delta] gitconfig: hyperlinks, side-by-side
        // and line numbers would break the row layout.
        "--no-gitconfig",
        "--paging=never",
        "--width",
        &width.max(20).to_string(),
    ]);
    // Delta's default file and hunk header colour is dark blue, unreadable
    // here; keep its underline and box decorations in the viewer's colour.
    if let Some([r, g, b]) = faces::HUNK_HEADER.fg {
        let style = format!("#{r:02x}{g:02x}{b:02x}");
        for (option, value) in [
            ("--file-style", style.clone()),
            ("--hunk-header-file-style", style.clone()),
            ("--hunk-header-line-number-style", style.clone()),
            ("--file-decoration-style", format!("{style} ul")),
            ("--hunk-header-decoration-style", format!("{style} box")),
        ] {
            command.arg(option).arg(value);
        }
    }
    for name in DELTA_LAYOUT_ENV {
        command.env_remove(name);
    }
    command
}

pub(crate) fn git_show_content(path: &Path, width: usize) -> io::Result<(Vec<u8>, Vec<String>)> {
    let (root, sha) = crate::mode::git_show_location(path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid commit target"))?;
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args([
        "show",
        "--no-ext-diff",
        "--format=fuller",
        "--color=never",
        &format!("--stat={}", width.max(40)),
        "--patch",
        sha,
    ]);
    let mut shown = run_command(
        &mut command,
        None,
        Instant::now() + GIT_DEADLINE,
        None,
        |_| true,
    )?;
    if shown.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "git show exceeded its 10s deadline",
        ));
    }
    if !shown.success() {
        return Err(git_failure(&shown.stderr, None, sha));
    }
    crate::input_safety::sanitize_bytes(&mut shown.stdout);
    let shown = Arc::new(shown.stdout);
    let colored = match colorize_with_delta(delta_command(width), Arc::clone(&shown))? {
        Some(colored) => colored,
        // Without delta the commit still shows, uncolored.
        None => String::from_utf8_lossy(&shown)
            .lines()
            .map(str::to_owned)
            .collect(),
    };
    let mut plain = String::new();
    for row in &colored {
        plain.push_str(&strip_ansi(row));
        plain.push('\n');
    }
    Ok((plain.into_bytes(), colored))
}

/// Pipe `input` through `delta` (as [`delta_command`] builds it) under a
/// deadline and return its rows, or `None` when delta is not installed.
fn colorize_with_delta(mut delta: Command, input: Arc<Vec<u8>>) -> io::Result<Option<Vec<String>>> {
    // `run_command` feeds the input from its own thread while draining the
    // output, so a large commit cannot fill delta's pipe and deadlock.
    let rendered = match run_command(
        &mut delta,
        Some(input),
        Instant::now() + GIT_DEADLINE,
        None,
        |_| true,
    ) {
        Ok(rendered) => rendered,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if rendered.ended == Ended::TimedOut {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "delta exceeded its 10s deadline",
        ));
    }
    if !rendered.success() {
        return Err(io::Error::other(crate::input_safety::external_message(
            &rendered.stderr,
        )));
    }
    Ok(Some(
        String::from_utf8_lossy(&rendered.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
    ))
}

#[cfg(test)]
fn open_org_file_link(
    link: &FileLink,
    width: usize,
    height: usize,
) -> io::Result<(App, OutlineDocument, Option<String>)> {
    let (source, target) = navigation::load_document_goal(link, None)?;
    let mut app = App::from_prepared(&source, &link.path, width, height);
    if let Some(target) = &target {
        app.reveal_link_target(target);
        app.apply_initial_target(target)?;
    }
    app.pulse_link_target(link.search.as_deref().unwrap_or(""));
    Ok((app, source.document, link.revision.clone()))
}

/// What a `--zoom` view that holds only the zoomed section does once it
/// shows the whole document ([`widen_from_partial_zoom`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterPartialZoom {
    /// Nothing more: `w` and the narrowing toggle.
    Widen,
    /// Show the heading tree: `t`.
    Tree,
    /// Narrow to the zoomed section's parent: `u` on its root.
    Up,
}

/// `u` on the root and `t` in a `--zoom` view that holds only the zoomed
/// section: render the whole document and act on it. Returns whether the key
/// was taken. A minibuffer or the tree keeps its keys. `w` and `z` widen
/// through [`DocumentNarrowing`].
fn widen_partial_zoom(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    key: KeyEvent,
    width: usize,
    height: usize,
) -> io::Result<bool> {
    let app = &nav.app;
    if !nav.partial_zoom
        || !key.modifiers.is_empty()
        || app.search().is_some()
        || app.tree_search().is_some()
        || app.tree_only()
        || key.code == KeyCode::Char('t')
            && app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown)
    {
        return Ok(false);
    }
    let up = key.code == KeyCode::Char('u')
        && app
            .view
            .headings
            .first()
            .is_some_and(|root| root.row == app.cursor && root.level > 1);
    let after = if up {
        AfterPartialZoom::Up
    } else if key.code == KeyCode::Char('t') {
        AfterPartialZoom::Tree
    } else {
        return Ok(false);
    };
    widen_from_partial_zoom(nav, startup, target, after, width, height)?;
    Ok(true)
}

/// Replace a `--zoom` view that holds only the zoomed section with the
/// whole document, keeping the marks, then do `after`.
fn widen_from_partial_zoom(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    after: AfterPartialZoom,
    width: usize,
    height: usize,
) -> io::Result<()> {
    // `--zoom` opens only the startup document, so its target applies.
    let mut full = App::from_document_with_runtime(
        nav.document(startup),
        &nav.current_path,
        width,
        height,
        nav.app.buffer.runtime.clone(),
    );
    full.marks = nav.app.marks.clone();
    if let Some(target) = target {
        full.apply_initial_target(target)?;
    }
    match after {
        AfterPartialZoom::Up => {
            let before = nav.app.current_mark();
            full.zoom_content()?;
            if let Some(root) = full.narrowed_to {
                full.select_heading(root);
            }
            full.up_entry();
            full.push_mark_if_point_changed(before);
        }
        AfterPartialZoom::Tree => {
            window::companion_command(&mut full, ViewCommand::ToggleTree);
        }
        AfterPartialZoom::Widen => {}
    }
    nav.app = full;
    nav.partial_zoom = false;
    Ok(())
}

/// The document window's narrowing: the subtree `z` narrowed to, or the
/// section a `--zoom` view holds, which widens by rendering the whole
/// startup document. While the heading tree shows, its selected entry is
/// the one to narrow to.
struct DocumentNarrowing<'a> {
    nav: &'a mut Navigation,
    startup: &'a OutlineDocument,
    target: Option<&'a InitialTarget>,
    screen: ScreenSize,
}

impl Narrowing for DocumentNarrowing<'_> {
    fn narrowed(&self) -> bool {
        self.nav.partial_zoom || self.nav.app.narrowed_to.is_some()
    }

    fn narrow_to_subtree(&mut self) -> Result<(), String> {
        let app = &mut self.nav.app;
        if app.tree_only() {
            app.exit_tree();
        }
        app.zoom_content()
            .map_err(|_| "No heading at point".to_owned())
    }

    fn widen(&mut self) -> Result<(), String> {
        if self.nav.partial_zoom {
            return widen_from_partial_zoom(
                self.nav,
                self.startup,
                self.target,
                AfterPartialZoom::Widen,
                self.screen.width,
                self.screen.height,
            )
            .map_err(|error| format!("Widen failed: {error}"));
        }
        let app = &mut self.nav.app;
        if app.tree_only() {
            app.exit_tree();
        }
        app.widen_content();
        Ok(())
    }
}

/// `z` (the narrowing toggle), `w` and their `M-x` names: run a narrowing
/// command ([`narrowing::run`]) in the window on screen, a source view or
/// the document, from the buffer or its tree. Called through
/// [`run_visibility_command`], which holds it back while the document
/// stages.
fn run_narrowing(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
) {
    let result = if let Some(view) = nav.source_view.as_mut() {
        narrowing::run(view, command)
    } else {
        narrowing::run(
            &mut DocumentNarrowing {
                nav,
                startup,
                target,
                screen,
            },
            command,
        )
    };
    if let Err(message) = result {
        nav.echo(message);
    }
}

/// Follow a link into a file. Returns the job when the file opens off the
/// UI thread; a failure is reported in the echo area.
fn open_file_link(
    nav: &mut Navigation,
    _messages: &mut MessageLog,
    file: FileLink,
    _screen: ScreenSize,
) -> Option<OpenJob> {
    let origin = nav.key();
    let window = nav.selected_window_ref();
    let path = file.path.clone();
    Some(OpenJob::spawn(
        display_home_path(&path),
        "Link destination",
        move |permit| {
            classify_file_link(permit, file, origin, window)
                .map(|destination| Opened::LinkDestination(Box::new(destination)))
        },
    ))
}

/// Classify a followed path off the UI thread before selecting a mode or
/// starting any buffer open. Current directories take precedence over pins;
/// historical Git trees have no file viewer and are reported to the frame.
fn classify_file_link(
    permit: &WorkerPermit,
    mut file: FileLink,
    origin: navigation::BufferKey,
    window: window::WindowRef,
) -> Result<navigation::LinkDestination, String> {
    permit.check()?;
    if file.path.is_dir() {
        return Ok(navigation::LinkDestination::Directory {
            path: file.path,
            origin,
            window,
        });
    }
    if file.path.is_file() {
        file.revision = None;
        return Ok(navigation::LinkDestination::File {
            link: file,
            origin,
            window,
        });
    }
    if let Some(revision) = file.revision.as_deref() {
        if historical_object_is_tree(permit, &file.path, revision)? {
            return Ok(navigation::LinkDestination::HistoricalDirectory {
                path: file.path,
                revision: revision.to_owned(),
                origin,
                window,
            });
        }
    }
    Ok(navigation::LinkDestination::File {
        link: file,
        origin,
        window,
    })
}

fn historical_object_is_tree(
    permit: &WorkerPermit,
    path: &Path,
    revision: &str,
) -> Result<bool, String> {
    permit.check()?;
    let root = link_search_root(path);
    let relative = path.strip_prefix(root).map_err(|_| {
        format!(
            "file-rev path is outside its repository: {}",
            display_home_path(path)
        )
    })?;
    let object = format!("{revision}:{}", relative.display());
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-t", &object]);
    let output = run_command(
        &mut command,
        None,
        Instant::now() + GIT_DEADLINE,
        None,
        |_| true,
    )
    .map_err(|error| error.to_string())?;
    if output.ended == Ended::TimedOut {
        return Err("git cat-file exceeded its deadline".to_owned());
    }
    permit.check()?;
    Ok(output.success() && output.stdout.starts_with(b"tree\n"))
}

/// Continue the established document or source route after classification.
/// This keeps buffer reuse, point landing and history ownership in Navigation.
fn open_classified_file_link(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    file: FileLink,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let followed = if mode_for(&file.path).document().is_some() {
        Ok(nav.follow_document_link(&file, screen.width, screen.height))
    } else {
        nav.follow_source_link(file, screen.width, screen.height)
    };
    match followed {
        Ok(Follow::Shown) => None,
        Ok(Follow::Open(job)) => {
            if let Some(view) = &mut nav.source_view {
                view.clear_echo_message();
            }
            nav.app.echo_message = None;
            Some(job)
        }
        Err(error) => {
            report_link_failure(nav, messages, &error);
            None
        }
    }
}

fn finish_link_destination(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    destination: navigation::LinkDestination,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let (origin, window) = match &destination {
        navigation::LinkDestination::File { origin, window, .. }
        | navigation::LinkDestination::Directory { origin, window, .. }
        | navigation::LinkDestination::HistoricalDirectory { origin, window, .. } => {
            (origin, window)
        }
    };
    // A completed classification may arrive after the user changed buffers,
    // focused another window or opened an overlay. Discard it in every case.
    if origin != &nav.key() || *window != nav.selected_window_ref() || !overlay.is_none() {
        return None;
    }
    match destination {
        navigation::LinkDestination::File { link, .. } => {
            open_classified_file_link(nav, messages, link, screen)
        }
        navigation::LinkDestination::Directory { path, .. } => {
            let mut picker = FilePicker::from_directory(&path, nav.key());
            picker.adjust_viewport(nav, screen.height);
            *overlay = Overlay::FilePicker(Box::new(picker));
            None
        }
        navigation::LinkDestination::HistoricalDirectory { path, revision, .. } => {
            nav.echo(format!(
                "directory exists only at {revision}: {}",
                display_home_path(&path)
            ));
            None
        }
    }
}

/// One link activation, whether selected by point or by the pointer.
struct LinkActivation {
    link: String,
    prepared_offset: Option<usize>,
    external: bool,
    pointer: Option<(MouseEvent, Option<window::InputRegion>)>,
}

/// The first context-sensitive action of `core/org-enter`.
fn org_enter_link(view: &dyn buffer::LineLinks) -> Option<LinkActivation> {
    view.enter_link().map(|link| LinkActivation {
        link: link.target,
        prepared_offset: link.prepared_offset,
        external: false,
        pointer: None,
    })
}

fn run_org_enter(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let view: &dyn buffer::LineLinks = nav
        .source_view
        .as_ref()
        .map_or(&nav.app as &dyn buffer::LineLinks, |view| {
            view as &dyn buffer::LineLinks
        });
    let activation = org_enter_link(view)?;
    if let Some(origin) = nav
        .source_view
        .as_ref()
        .map(|source| source.link_path().to_owned())
    {
        return activate_source_link(
            nav,
            messages,
            overlay,
            &origin,
            &activation.link,
            activation.external,
            screen,
        );
    }
    activate_document_link(nav, startup, activation, messages, overlay, screen)
}

/// Follow a link in a source buffer. Mouse activation and `core/org-enter`
/// share the same route and use the source view's physical file as the base.
fn activate_source_link(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    origin: &Path,
    link: &str,
    external: bool,
    screen: ScreenSize,
) -> Option<OpenJob> {
    if external {
        messages.push_link(link, LinkEvent::Editor);
        nav.echo(match follow_link_from_path(origin, link) {
            Ok(()) => format!("Opened {link}"),
            Err(error) => format!("Link failed: {error}"),
        });
        return None;
    }
    if is_web_link(link) {
        ask_to_open_url(nav, overlay, messages, link.to_owned());
        return None;
    }
    messages.push_link(link, LinkEvent::Follow);
    if let Some(id) = link.strip_prefix("id:") {
        return Some(follow_id_elsewhere(origin, id));
    }
    if link.starts_with("file:") || link.starts_with("file-rev:") {
        if let Some(file) = file_link_target(origin, link) {
            open_file_link(nav, messages, file, screen)
        } else {
            nav.echo(format!("Cannot follow {link}"));
            None
        }
    } else {
        // Local source searches stay attached to the exact displayed resource.
        // Reclassifying the path would drop a historical revision merely
        // because a working-tree file with the same name exists.
        open_classified_file_link(
            nav,
            messages,
            FileLink {
                path: origin.to_owned(),
                revision: nav.current_revision.clone(),
                line: None,
                search: Some(link.to_owned()),
            },
            screen,
        )
    }
}

/// The document link command shared by clicking and `core/org-enter`.
/// Selection supplies the target and its prepared source byte; history,
/// landing and opening live here.
fn activate_document_link(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    activation: LinkActivation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let LinkActivation {
        link,
        external,
        pointer,
        prepared_offset,
    } = activation;
    let origin =
        prepared_offset.and_then(|offset| nav.app.buffer.document.origins().resolve(offset));
    if !external {
        let target_uri = crate::frontend::accepts(&link).then(|| link.clone());
        let source_uri = origin
            .as_ref()
            .and_then(|origin| {
                origin
                    .source
                    .resource
                    .authority
                    .as_ref()
                    .and_then(|authority| crate::frontend::uri(authority.path()))
            })
            .or_else(|| {
                origin
                    .is_none()
                    .then(|| crate::frontend::uri(&nav.current_path))
                    .flatten()
            });
        if let Some(uri) = target_uri.or_else(|| source_uri.clone()) {
            messages.push_link(&link, LinkEvent::Follow);
            return Some(nav.resolve_resource(
                uri,
                source_uri.map(|_| link),
                None,
                None,
                None,
                screen.width,
            ));
        }
    }
    // Relative resolution requires a known physical source. Generated text may
    // still carry self-contained URLs and absolute file targets.
    if origin.is_none() && link_needs_source_base(&link) {
        nav.app.echo_message = Some("This link has no source file position".to_owned().into());
        return None;
    }
    let origin_path = origin.as_ref().map_or_else(
        || nav.current_path.clone(),
        |origin| origin.source.path.clone(),
    );
    if external {
        messages.push_link(&link, LinkEvent::Editor);
        nav.app.echo_message = Some(Echo::from(
            match follow_link_from_path(&origin_path, &link) {
                Ok(()) => format!("Opened {link}"),
                Err(error) => format!("Link failed: {error}"),
            },
        ));
        return None;
    }
    let full_source = nav.document(startup);
    let member_source = origin
        .as_ref()
        .filter(|origin| origin.source.path != nav.current_path)
        .and_then(|origin| origin.source.resource.text().ok());
    let job = match internal_link(member_source.unwrap_or(full_source), &origin_path, &link) {
        Ok(Some(InternalLink::Here(target))) if origin_path != nav.current_path => {
            messages.push_link(&link, LinkEvent::Follow);
            Some(nav.follow_snapshot_link(
                origin.as_ref().expect("member origin").source.clone(),
                target,
                link.clone(),
                screen.width,
                screen.height,
            ))
        }
        Ok(Some(InternalLink::Here(target))) => {
            messages.push_link(&link, LinkEvent::Follow);
            let before = nav.app.current_mark();
            if nav.app.source_byte_base != 0 || nav.app.source.len() != full_source.len() {
                let mut full = App::from_document_with_runtime(
                    full_source,
                    &nav.current_path,
                    screen.width,
                    screen.height,
                    nav.app.buffer.runtime.clone(),
                );
                full.marks = std::mem::take(&mut nav.app.marks);
                nav.app = full;
                nav.stage_rx = None;
                nav.partial_zoom = false;
            }
            nav.app.reveal_link_target(&target);
            match nav.app.apply_initial_target(&target) {
                Ok(()) => {
                    nav.app.widen_to_cursor();
                    nav.app.record_link_jump(before);
                    nav.app.pulse_link_target(&link);
                    nav.app.echo_message = None;
                    if let Some((mouse, body)) = pointer {
                        nav.app.update_hover_in(mouse, body);
                    }
                }
                Err(error) => nav.app.echo_message = Some(format!("Link failed: {error}").into()),
            }
            None
        }
        Ok(Some(InternalLink::IdElsewhere(id))) => {
            messages.push_link(&link, LinkEvent::Follow);
            Some(follow_id_elsewhere(&origin_path, &id))
        }
        Err(error) => {
            nav.app.echo_message = Some(format!("Link failed: {error}").into());
            None
        }
        Ok(None) => {
            if empty_file_link_path(&link) {
                nav.app.echo_message = Some("Link failed: file path is empty".to_owned().into());
                None
            } else if let Some(file) = file_link_target_in(
                origin
                    .as_ref()
                    .and_then(|origin| origin.source.resource.backing_path.as_deref())
                    .unwrap_or(&origin_path),
                &link,
                origin
                    .as_ref()
                    .and_then(|origin| origin.source.resource.origin.as_deref()),
            ) {
                messages.push_link(&link, LinkEvent::Follow);
                open_file_link(nav, messages, file, screen)
            } else {
                if is_web_link(&link) {
                    ask_to_open_url(nav, overlay, messages, link);
                } else if let Some(scheme) = unsupported_link_scheme(&link) {
                    nav.app.echo_message =
                        Some(format!("Link failed: unsupported link type {scheme:?}").into());
                } else {
                    nav.app.echo_message =
                        Some("Alt-click to open link externally".to_owned().into());
                }
                None
            }
        }
    };
    if let Some(job) = &job {
        messages.push(job.opening_status());
    }
    job
}

/// Follow an `M-.` result, a `file:` link, from the source view on screen.
fn follow_xref(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    link: &str,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let origin = nav.location().path;
    match file_link_target(&origin, link) {
        Some(file) => open_file_link(nav, messages, file, screen),
        None => {
            nav.echo(format!("Cannot follow {link}"));
            None
        }
    }
}

/// Where point goes when a fold change shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FoldLanding {
    /// On the heading point is in, or its nearest ancestor that still
    /// shows; see [`App::landing_heading`].
    Heading,
    /// On point's own line, which the change keeps shown: `TAB` on a
    /// heading or a list item line.
    Point,
}

/// What `TAB` does at point; see [`App::cycle_at_point`].
enum CycleAt {
    /// Show the buffer with these folds, point landing as given, and echo
    /// the state reached.
    Folds(Folds, FoldLanding, &'static str),
    /// Move point to the heading at this offset.
    Heading(usize),
    /// Change nothing; say why.
    Message(&'static str),
}

/// `core/org-toggle-level-numbers`, `core/org-cycle-keyword-markers` and
/// `core/outline-toggle-ids`:
/// change the session's heading display and say so. The buffer on screen
/// restyles on the next frame (`fit_active_view`), every other one when it
/// is fitted to a window again.
fn run_heading_display_command(nav: &mut Navigation, command: ViewCommand) {
    let mut display = crate::render::heading_display();
    let message = match command {
        ViewCommand::OrgToggleLevelNumbers => {
            display.level_numbers = !display.level_numbers;
            format!(
                "Level numbers {}",
                if display.level_numbers { "on" } else { "off" }
            )
        }
        ViewCommand::OrgCycleKeywordMarkers => {
            display.keyword_markers = display.keyword_markers.next();
            format!("Keyword markers: {}", display.keyword_markers.label())
        }
        ViewCommand::OutlineToggleIds => {
            display.tree_ids = !display.tree_ids;
            format!("Tree IDs {}", if display.tree_ids { "on" } else { "off" })
        }
        _ => return,
    };
    crate::render::set_heading_display(display);
    nav.echo(message);
}

pub(super) fn run(
    source: &crate::document::Prepared,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    duplicate: Option<&crate::paths::DuplicateId>,
    extra_files: &[PathBuf],
) -> io::Result<()> {
    run_interactive(
        source,
        path,
        target,
        zoom,
        Startup {
            initial_mode_runtime: Some(source.runtime.clone()),
            duplicate,
            extra_files,
            ..Startup::default()
        },
    )
}

pub(crate) fn run_frontend(uri: String) -> io::Result<()> {
    let path = Path::new("*frontend*");
    let empty = OutlineDocument::from_projection(
        crate::mode::placeholder_mode(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("inert frontend placeholder");
    run_interactive(
        &empty,
        path,
        None,
        false,
        Startup {
            frontend_uri: Some(uri),
            ..Startup::default()
        },
    )
}

/// Make the controlling terminal the viewer's standard input, after
/// standard input was read as the document: keys, the terminal checks and
/// the hangup watcher all use descriptor 0.
pub(super) fn take_terminal_input() -> io::Result<()> {
    key_input::use_controlling_terminal()
}

pub(super) fn run_directory_launcher(launch: entry_view::EntryLaunch) -> io::Result<()> {
    let launcher = launch.invocation_directory.join(crate::mode::LAUNCHER_NAME);
    let empty = OutlineDocument::from_projection(
        crate::mode::placeholder_mode(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty startup projection has no source mappings");
    run_interactive(
        &empty,
        &launcher,
        None,
        false,
        Startup {
            entry_launch: Some(launch),
            ..Startup::default()
        },
    )
}

#[derive(Default)]
struct Startup<'a> {
    initial_mode_runtime: Option<crate::mode::runtime::Runtime>,
    initial_source_job: Option<WorkerJob<SourceView>>,
    entry_launch: Option<entry_view::EntryLaunch>,
    duplicate: Option<&'a crate::paths::DuplicateId>,
    extra_files: &'a [PathBuf],
    frontend_uri: Option<String>,
    pick: Option<crate::pick::Options>,
}

pub(crate) fn run_pick(
    launch: entry_view::EntryLaunch,
    options: crate::pick::Options,
) -> io::Result<crate::pick::Outcome> {
    let path = launch.invocation_directory.join(crate::mode::LAUNCHER_NAME);
    let empty = OutlineDocument::from_projection(
        crate::mode::placeholder_mode(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty picker startup projection");
    run_session(
        &empty,
        &path,
        None,
        false,
        Startup {
            entry_launch: Some(launch),
            pick: Some(options),
            ..Startup::default()
        },
    )
}

fn run_interactive(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    startup: Startup<'_>,
) -> io::Result<()> {
    run_session(source, path, target, zoom, startup).map(|_| ())
}

fn run_session(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    startup: Startup<'_>,
) -> io::Result<crate::pick::Outcome> {
    let mut output = if startup.pick.is_some() {
        UiOutput::controlling_terminal()?
    } else {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interactive Org explorer needs a terminal",
            ));
        }
        UiOutput::stdout()
    };
    let _fatal = fatal_signal::FatalSignals::register();
    key_input::watch_for_hangup();
    let result = panic_report::run_capturing(|| {
        let guard = TerminalGuard::new(&output);
        let result = run_core(source, path, target, zoom, startup, &mut output);
        let cleanup = guard.finish();
        match result {
            Ok(outcome) => cleanup.map(|_| outcome),
            Err(error) => Err(error),
        }
    });
    // Workers may still wait on children (a project scan, git, delta);
    // they must not outlive the viewer, whether it quit or panicked.
    async_open::kill_child_groups();
    // Input ending (the terminal closed, or a fatal signal noticed while the
    // loop waited) is a quit, not a failure to report to a dead terminal.
    let result = match result {
        Err(error) if key_input::is_input_ended(&error) => Ok(crate::pick::Outcome::Cancelled),
        other => other,
    };
    // A fatal signal ended the loop as a quit; now end as the signal would.
    fatal_signal::die();
    result
}

/// The terminal size in cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ScreenSize {
    width: usize,
    height: usize,
}

/// Key bindings and M-x invoke the same major-mode opening behavior.
/// Resolve immutable command eligibility from the selected owners, before the
/// palette replaces their input state. No preparation or text scan occurs here.
fn command_context(runtime: &frame_state::SessionRuntime) -> keymap::CommandContext {
    let nav = &runtime.navigation;
    let mut context = keymap::CommandContext::for_mode(nav.major_mode());
    context.owner = Some(keymap::CommandOwner {
        window: window::WindowRef {
            frame: runtime.frame.selection.id(),
            window: runtime.frame.selection.selected(),
        },
        runtime: nav
            .displayed_identity
            .as_ref()
            .and_then(buffer_store::ProviderIdentity::runtime),
    });
    context.window_input = runtime.frame.input.overlay.is_none()
        && nav
            .input_mode()
            .is_none_or(|mode| matches!(mode, KeyMode::Tree | KeyMode::EntrySearch));
    context.entries_live = nav.source_view.is_none() && nav.app.entries.is_some();
    context.picker_active = nav.primary.selection_session.is_some();
    context.pick_invocation = nav.primary.pick_invocation.is_some();
    context.tree_focused = nav.source_view.as_ref().map_or_else(
        || window::CompanionView::tree_focused(&nav.app),
        window::CompanionView::tree_focused,
    );
    context.tree_visible = nav.source_view.as_ref().map_or_else(
        || window::CompanionView::companion(&nav.app).is_some_and(|tree| tree.shown),
        |view| window::CompanionView::companion(view).is_some_and(|tree| tree.shown),
    );
    context.narrowed = nav.source_view.as_ref().map_or_else(
        || nav.partial_zoom || nav.app.narrowed_to.is_some(),
        SourceView::narrowed,
    );
    context.survey_active = survey::active(nav);
    let survey = survey::support(nav);
    context.survey_readable = survey.readable;
    context.survey_writable = survey.writable;
    let resource = nav
        .source_view
        .as_ref()
        .map_or(&nav.app.buffer.resource, |view| &view.buffer.resource);
    let point: &dyn buffer::StorePoint = nav
        .source_view
        .as_ref()
        .map_or(&nav.app as &dyn buffer::StorePoint, |view| view);
    context.reload_supported = resource.can_reload();
    context.link_supported = point.link_supported();
    context.link_preview_supported =
        nav.source_view.is_none() && buffer::LineLinks::supports_link_preview(&nav.app);
    context.editor_supported = point.editor_supported();
    context.info_supported = file_info::FileInfo::supported(resource);
    context.update_supported = nav
        .source_view
        .as_ref()
        .map_or(&nav.app.buffer.runtime, |view| &view.buffer.runtime)
        .supports_update();
    context.multiple_windows = runtime.frame.selection.windows().len() > 1;
    context.can_split = nav.permits_split()
        && !context.multiple_windows
        && runtime.frame.display.surface.width > 2 * runtime.frame.selection.min_columns();
    context
}

fn run_major_mode_command(
    navigation: &mut Navigation,
    mode: &'static crate::mode::MajorMode,
    size: ScreenSize,
    pending_entries: &mut Option<entry_view::Opening>,
    pending_visit: &mut Option<PendingVisit>,
) {
    if mode.entries().is_some() {
        if let Some(entries) = navigation.app.entries.as_ref() {
            let root_policy = entries.root_policy().cloned();
            let root = root_policy.as_ref().map_or_else(
                || entries.root().to_owned(),
                |policy| policy.initial_root().to_owned(),
            );
            *pending_entries =
                entry_view::Opening::reroot(navigation, mode, root, root_policy, size);
        } else {
            *pending_entries = entry_view::Opening::start_project(navigation, mode, size);
        }
        return;
    }
    let visit = navigation.set_major_mode(mode, size.width, size.height);
    navigation.settle(visit, Return::ModeSwitch, pending_visit);
}

fn finish_zoxide_menu(
    mut menu: Box<zoxide::Menu>,
    action: zoxide::Action,
    runtime: &mut frame_state::SessionRuntime,
    pending_entries: &mut Option<entry_view::Opening>,
) {
    match action {
        zoxide::Action::Keep => runtime.frame.input.overlay = Overlay::Zoxide(menu),
        zoxide::Action::Cancel => {
            runtime.frame.input.overlay = menu
                .previous
                .take()
                .map_or(Overlay::None, Overlay::FilePicker);
        }
        zoxide::Action::Accept { root, policy } => {
            if let Some(mut picker) = menu.previous.take() {
                picker.jump_to(root, policy);
                let session = session_data(
                    &runtime.messages,
                    &runtime.frame.input.keymap,
                    runtime.navigation.major_mode(),
                );
                picker.show_selection(
                    &mut runtime.navigation,
                    &session,
                    runtime.frame.display.requested.height,
                );
                runtime.frame.input.overlay = Overlay::FilePicker(picker);
            } else {
                *pending_entries = entry_view::Opening::jump(
                    &runtime.navigation,
                    root,
                    policy,
                    runtime.frame.display.requested,
                );
                runtime.frame.input.overlay = Overlay::None;
            }
        }
    }
}

fn run_core(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    startup: Startup<'_>,
    mut output: &mut UiOutput,
) -> io::Result<crate::pick::Outcome> {
    let Startup {
        initial_mode_runtime,
        initial_source_job,
        mut entry_launch,
        duplicate,
        extra_files,
        mut frontend_uri,
        pick,
    } = startup;
    // Before the first size query, so a resize from here on is never lost.
    let winch = WinchFlag::register();
    let (width, height) = output.size()?;
    // The one terminal size for this session. Every resize event updates it
    // before dispatch; views, pickers, jobs and the presenter all read it.
    let screen = ScreenSize {
        width: width as usize,
        height: height as usize,
    };
    let fast_section = large_file_section(source, target.as_ref(), zoom)?;
    let stages = if target.is_some() {
        vec![source.len()]
    } else {
        stage_ends(source)
    };
    let first = stages[0];
    let mode_runtime = initial_mode_runtime
        .clone()
        .unwrap_or_else(|| source.mode().create_runtime(path));
    let mut app = if zoom || fast_section.is_some() {
        let target = target
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--zoom needs --jump"))?;
        let section = if let Some(section) = fast_section {
            section
        } else {
            zoom_source_section(source, target)?
        };
        let start = section.as_ptr() as usize - source.as_ptr() as usize;
        let mut app = App::from_document_with_runtime(
            &source.section(start..start + section.len()),
            path,
            width as usize,
            height as usize,
            mode_runtime.clone(),
        );
        app.source_byte_base = start;
        app.source_line_base = source.as_bytes()[..start]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        app.total_source_lines = if zoom { source.lines().count() } else { 0 };
        app.title = document_title(source);
        match target {
            InitialTarget::Jump(JumpTarget::Line(line)) => {
                app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(
                    line - app.source_line_base,
                )))?;
            }
            InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
                app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Anchor(anchor.clone())))?;
            }
            _ => {}
        }
        app
    } else {
        let mut app = App::from_document_with_runtime(
            &source.section(0..first),
            path,
            width as usize,
            height as usize,
            mode_runtime.clone(),
        );
        if stages.len() > 1 {
            app.total_source_lines = 0;
        }
        if let Some(target) = &target {
            app.apply_initial_target(target)?;
        }
        app
    };
    external::enter_terminal(&mut output)?;
    let background_ends: Vec<_> = if fast_section.is_some() {
        vec![source.len()]
    } else {
        stages.into_iter().skip(1).collect()
    };
    let stage_rx = if !background_ends.is_empty() {
        app.loading = Some((if fast_section.is_some() { 0 } else { first }, source.len()));
        let (tx, rx) = mpsc::channel();
        let owned_source = source.clone();
        let owned_path = path.to_owned();
        spawn_named("ov-stage-render", move || {
            for end in background_ends {
                let mut prepared = App::from_document_with_runtime(
                    &owned_source.section(0..end),
                    &owned_path,
                    width as usize,
                    height as usize,
                    mode_runtime.clone(),
                );
                prepared.loading = (end < owned_source.len()).then_some((end, owned_source.len()));
                if tx.send(prepared).is_err() {
                    break;
                }
            }
        });
        Some(rx.into())
    } else {
        None
    };
    let redraw = true;
    let input_burst = 0;
    let frame = Canvas::default();
    let presenter = ScreenPresenter::default();
    // When the latest frame was drawn; the next waits a paced interval.
    let last_frame: Option<Instant> = None;
    let wheel_ramp = WheelRamp::default();
    let wheel_window = None;
    let page_ramp = PageRamp::default();
    let deferred_event: Option<Event> = None;
    let deferred_command: Option<ViewCommand> = None;
    let start_path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let mut root_path = entry_launch.as_ref().map_or_else(
        || start_path.clone(),
        |launch| launch.invocation_directory.clone(),
    );
    // What the window shows, its history and mark ring, and the buffers it
    // has left. Every file switch goes through `Navigation::switch_buffer`.
    let mut nav = Navigation::new_initial(
        app,
        stage_rx,
        zoom,
        start_path.clone(),
        initial_source_job.is_some(),
    );
    let file_monitor = file_monitor::FileMonitor::default();
    let mouse_layout = nav.app.frame_layout();
    let config = config::load();
    let input_frame = window::Frame::with_min_columns(
        mouse_layout.frame,
        mouse_layout.window,
        config.windows_min_width,
    );
    let mut pending_initial_source = initial_source_job;
    let mut startup_buffers: Option<navigation::StartupBuffers> = None;
    let mut extra_files = Some(extra_files);
    // Input given while the first source file opens, or while a command
    // waits for a stage (`Navigation::stage_wait`), replayed in order once
    // the file is shown or the command has run.
    let typeahead: VecDeque<Event> = VecDeque::new();
    // The one minibuffer menu or panel over the window, if any.
    let overlay = Overlay::None;
    let mut pending_source_open: Option<OpenJob> = None;
    // A return by `q` or `b` to a source file that is being read again.
    let mut pending_visit: Option<PendingVisit> = None;
    let mut pending_entries: Option<entry_view::Opening>;
    // When the frame of the source view on screen was first held for its
    // rows' colour (see `buffer::hold_for_styling`).
    let mut source_hold_since: Option<Instant> = None;
    let mut recent_files = if entry_launch.is_some() {
        Vec::new()
    } else {
        vec![root_path.clone()]
    };
    let keymap = Keymap::document_defaults();
    let mut messages = MessageLog::default();
    if let Some(dir) = config.log_dir {
        messages.enable_disk_log(disk_log::DiskLog::start(dir));
    }
    for problem in config.problems {
        messages.push_warning(format!("Config: {problem}"));
    }
    if entry_launch.is_some() {
        messages.push(format!(
            "Choose a file in {}",
            display_home_path(&root_path)
        ));
    } else if pending_initial_source.is_some() {
        messages.push(format!("Opening {}…", display_home_path(&start_path)));
    } else {
        messages.push_opened(&start_path);
    }
    // The warning of the lookup that chose this file, shown on the first frame.
    if let Some(duplicate) = duplicate {
        announce_duplicate_id(&mut nav, &mut messages, duplicate);
    }
    announce_face_problems(&mut nav, &mut messages, faces::take_problems());
    let last_echo_path: Option<PathBuf> = None;
    let echo_notice: Option<(String, Option<Instant>)> = None;
    let echo_pulse: Option<LinkPulse> = None;
    let last_position_key: Option<(PathBuf, bool, usize)> = None;
    let position_notice: Option<PositionNotice> = None;
    let last_position_phase = 13;
    let mtime_notice: Option<PositionNotice> = None;
    let last_mtime_phase = 3;
    let position_echo = String::with_capacity(96);
    let mtime_echo = String::with_capacity(96);
    let echo_line = String::with_capacity(256);
    let which_key_due: Option<Instant> = None;
    let which_key_visible = false;
    // The frame in progress, from its input to its present; the first is
    // measured from launch.
    let frame_timer = FrameTimer::at_launch(Instant::now());
    let initial_resource = if frontend_uri.is_some() {
        frame_state::InitialResource::waiting(
            nav.selected_id.expect("frontend bootstrap is registered"),
            Instant::now(),
        )
    } else {
        frame_state::InitialResource::default()
    };
    let mut runtime = frame_state::SessionRuntime {
        navigation: nav,
        frontend: crate::frontend::active().map(frontend::Service::new),
        messages,
        file_monitor,
        frame: frame_state::FrameRuntime {
            selection: input_frame,
            input: frame_state::FrameInput {
                overlay,
                keymap,
                which_key_due,
                which_key_visible,
                typeahead,
                deferred_event,
                replay_after_present: None,
                window_wait: None,
                deferred_command,
                pending_cursor: None,
                burst: input_burst,
                wheel_ramp,
                wheel_window,
                page_ramp,
                divider_drag: None,
                divider_hover: None,
                hover_window: None,
            },
            display: frame_state::FrameDisplay {
                initial_resource,
                surface: screen,
                requested: screen,
                leaves: Vec::with_capacity(4),
                dividers: Vec::with_capacity(2),
                layout_stack: Vec::with_capacity(8),
                others: Vec::with_capacity(2),
                presented: mouse_layout,
                canvas: frame,
                presenter,
                last_frame,
                timer: frame_timer,
                redraw,
                ghost: false,
            },
            echo: frame_state::FrameEcho {
                last_path: last_echo_path,
                notice: echo_notice,
                pulse: echo_pulse,
                last_position_key,
                position_notice,
                last_position_phase,
                mtime_notice,
                last_mtime_phase,
                position: position_echo,
                mtime: mtime_echo,
                line: echo_line,
            },
        },
    };
    pending_entries = if let Some(launch) = entry_launch.take() {
        match launch.admit(&mut runtime.navigation, runtime.frame.display.requested) {
            Ok(opening) => opening,
            Err(error) if pick.is_some() => return Err(io::Error::other(error)),
            Err(error) => {
                runtime.navigation.echo(error);
                None
            }
        }
    } else {
        None
    };
    if let Some(options) = pick {
        runtime.navigation.primary.pick_invocation =
            Some(pick_invocation::Invocation::new(options));
        pick_invocation::configure(&mut runtime.navigation);
    }
    loop {
        // SIGHUP or SIGTERM: return like a quit, which drops every job and
        // restores the terminal; `run_interactive` then kills the children.
        if fatal_signal::received().is_some() {
            return Ok(crate::pick::Outcome::Cancelled);
        }
        runtime
            .frame
            .display
            .initial_resource
            .observe(runtime.navigation.selected_id);
        if runtime.frame.display.initial_resource.pending()
            && runtime
                .frontend
                .as_ref()
                .is_none_or(|service| service.shutdown_deadline.is_none())
        {
            if runtime
                .frontend
                .as_ref()
                .is_none_or(|service| !service.client.connected())
            {
                return Err(io::Error::other("controller disconnected during startup"));
            }
            if runtime
                .frame
                .display
                .initial_resource
                .deadline()
                .is_some_and(|due| Instant::now() >= due)
            {
                return Err(io::Error::other("provider initialization timed out"));
            }
        }
        let visible_resource = runtime.navigation.visible_file_resource();
        runtime.file_monitor.reconcile(visible_resource.as_slice());
        let freshness = runtime.file_monitor.poll();
        runtime.frame.display.redraw |= freshness.redraw;
        if freshness.stopped {
            let notice = "File monitoring stopped; C-l can still reload the file.".to_owned();
            runtime.messages.push_error(notice.clone());
            runtime.frame.echo.notice =
                Some((notice, Some(Instant::now() + Duration::from_secs(5))));
            runtime.frame.display.redraw = true;
        }
        // A survey answer's own write is not news: its reload follows.
        if freshness.notify && !survey::landing_pending(&runtime.navigation) {
            let local_binding = runtime
                .frame
                .input
                .overlay
                .key_mode()
                .or_else(|| window_minor_mode(&runtime.navigation))
                .and_then(|mode| {
                    runtime.frame.input.keymap.command_in(
                        keymap::Scope::Minor(mode),
                        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
                    )
                })
                .is_some_and(|command| command != ViewCommand::RecenterOrReload);
            let notice = if local_binding {
                "File changed; close the menu, then C-l to reload."
            } else {
                "File changed on disk; press C-l for the newest version."
            }
            .to_owned();
            runtime.messages.push(notice.clone());
            runtime.frame.echo.notice =
                Some((notice, Some(Instant::now() + Duration::from_secs(5))));
            runtime.frame.display.redraw = true;
        }
        if pending_visit.is_none() && survey::reload_again(&mut runtime.navigation) {
            survey::reload(
                &mut runtime.navigation,
                runtime.frame.display.requested,
                &mut pending_visit,
            );
        }
        survey::refresh_lighter(&mut runtime.navigation);
        if pending_entries.as_ref().is_some_and(|opening| {
            !runtime.frame.input.overlay.is_none() || !opening.applicable(&runtime.navigation)
        }) {
            pending_entries = None;
            if let Some(entries) = &mut runtime.navigation.app.entries {
                entries.cancel_opening();
            }
        }
        if pending_entries
            .as_ref()
            .is_some_and(|opening| opening.poll(&mut runtime.navigation).is_some())
        {
            pending_entries = None;
            runtime.frame.display.redraw = true;
        }
        pick_invocation::configure(&mut runtime.navigation);
        if runtime.navigation.primary.pick_invocation.is_some() {
            let Some(entries) = runtime.navigation.app.entries.as_ref() else {
                return Ok(crate::pick::Outcome::Cancelled);
            };
            if let Some(error) = entries.pick_initial_error() {
                return Err(io::Error::other(error));
            }
        }
        if runtime.navigation.source_view.is_none() {
            runtime.frame.display.redraw |= runtime.navigation.app.poll_link_preview(
                !runtime.frame.input.overlay.is_none(),
                frame_interval(runtime.frame.display.requested.width),
            );
        }
        let entry_layout = runtime.navigation.app.frame_layout();
        let entry_frame_interval = paced_frame_interval(
            runtime.frame.display.requested.width,
            &runtime.navigation.pace,
            true,
            Instant::now(),
        );
        if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
            if menu.applicable(&runtime.navigation) {
                menu.fit(menu.layout(runtime.frame.display.surface));
                let changed = menu.poll();
                let action = menu.take_action();
                let completed = !matches!(action, zoxide::Action::Keep);
                finish_zoxide_menu(menu, action, &mut runtime, &mut pending_entries);
                runtime.frame.display.redraw |= changed || completed;
            } else {
                runtime.frame.display.redraw = true;
            }
        }
        if let Some(entries) = &mut runtime.navigation.app.entries {
            entries.set_preview_frame_interval(entry_frame_interval);
            entries.fit(entry_layout);
            runtime.frame.display.redraw |= entries.poll();
            runtime.frame.display.redraw |=
                entries.poll_selection(runtime.navigation.primary.selection_session.as_mut());
            if runtime.frame.input.overlay.is_none()
                && runtime.frame.input.deferred_event.is_none()
                && entries.take_pending_accept()
            {
                runtime.frame.input.deferred_command = Some(ViewCommand::MenuAccept);
                runtime.frame.input.deferred_event =
                    Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
            }
            if !runtime.frame.input.overlay.is_none() {
                entries.cancel_accept();
            } else if let Some((key, buffer)) = entries.take_accept(
                runtime.frame.display.requested.width,
                runtime.frame.display.requested.height,
            ) {
                runtime.navigation.accept_picked(key, buffer);
                runtime.frame.display.redraw = true;
            }
        }
        if runtime
            .navigation
            .primary
            .pick_invocation
            .as_ref()
            .is_some_and(pick_invocation::Invocation::pending)
        {
            let may_finish = runtime.frame.input.overlay.is_none()
                && runtime.frame.input.deferred_event.is_none()
                && runtime.frame.input.typeahead.is_empty()
                && !key_input::poll(Duration::ZERO)?;
            if let Some(outcome) = pick_invocation::poll(&mut runtime.navigation, may_finish) {
                return Ok(outcome);
            }
            if runtime
                .navigation
                .primary
                .pick_invocation
                .as_ref()
                .is_some_and(|invocation| !invocation.pending())
            {
                runtime.frame.display.redraw = true;
            }
        }
        if let Some(root) = runtime.navigation.take_launcher_accepted_root() {
            root_path = root;
        }
        if !runtime.navigation.staging()
            && runtime
                .navigation
                .stage_wait
                .is_some_and(ViewCommand::is_window_command)
        {
            // A window command waited for the stage; run it through the keys.
            runtime.frame.input.deferred_command = runtime.navigation.stage_wait.take();
            runtime.frame.input.deferred_event =
                Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
        }
        if runtime.frame.input.deferred_event.is_none() {
            let (ran, key) = run_waiting_command(
                &mut runtime.navigation,
                source,
                target.as_ref(),
                runtime.frame.display.requested,
            );
            runtime.frame.input.deferred_event = key;
            runtime.frame.display.redraw |= ran;
        }
        if runtime.frame.input.window_wait.is_some()
            && pending_source_open.is_none()
            && pending_visit.is_none()
            && !runtime.navigation.staging()
            && runtime.frame.input.deferred_event.is_none()
        {
            runtime.release_window_wait();
        }
        let launcher_opening = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .is_some_and(|entries| entries.launcher_invocation() && entries.opening_pending());
        let selection_pending = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .is_some_and(entry_view::EntryWindow::selection_pending);
        if !launcher_opening
            && !selection_pending
            && !runtime.frame.display.initial_resource.pending()
            && pending_initial_source.is_none()
            && runtime.navigation.stage_wait.is_none()
            && runtime.frame.input.window_wait.is_none()
            && runtime.frame.input.pending_cursor.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !companion_view(&mut runtime.navigation)
                .companion()
                .is_some_and(|tree| tree.accepting)
        {
            runtime.frame.input.deferred_event = runtime.frame.input.typeahead.pop_front();
        }
        companion_view(&mut runtime.navigation).pointer_window(None);
        let window = runtime.frame.selection.selected();
        let focused = if companion_view(&mut runtime.navigation).tree_focused() {
            window::MouseTarget::Companion(window)
        } else {
            window::MouseTarget::Window(window)
        };
        select_input_window(
            &mut runtime.frame.selection,
            focused,
            &mut runtime.frame.input.keymap,
            &mut runtime.frame.input.which_key_due,
            &mut runtime.frame.input.which_key_visible,
        );
        let now = Instant::now();
        runtime.frame.display.timer.pass(now);
        // A view newly shown in the window takes its kept tree width.
        runtime.apply_tree_share();
        if fit_active_view(
            runtime.frame.display.requested,
            &mut runtime.navigation.app,
            runtime.navigation.source_view.as_mut(),
            &mut runtime.navigation.stage_rx,
        ) {
            runtime.frame.input.burst = 0;
            runtime.frame.display.redraw = true;
        }
        if runtime.navigation.source_view.is_none() && runtime.navigation.app.stage_start.is_some()
        {
            runtime.frame.display.redraw |=
                run_search_stage(&mut runtime.navigation, key_input::poll(Duration::ZERO)?);
        }
        // Input takes priority over a completed background render.
        let input_ready = runtime.navigation.stage_rx.is_some() && key_input::poll(Duration::ZERO)?;
        // A command waiting for the stage holds input back anyway.
        if runtime.navigation.stage_rx.is_some()
            && (!input_ready
                || runtime.frame.input.burst >= 32
                || runtime.navigation.stage_wait.is_some()
                || runtime.frame.input.window_wait.is_some())
        {
            runtime.frame.input.burst = 0;
            match preparation::advance_stage(
                &mut runtime.navigation.stage_rx,
                &mut runtime.navigation.app,
            ) {
                preparation::StageStep::Installed { done } => {
                    if done {
                        settle_fold_return(&mut runtime.navigation);
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                preparation::StageStep::Superseded => continue,
                preparation::StageStep::Failed => {
                    preparation::failed_view_stage(&mut runtime.navigation);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                preparation::StageStep::Pending => {}
            }
        } else if input_ready {
            runtime.frame.input.burst += 1;
        }
        // The other windows' reflows land here too, so a frame held for
        // their geometry is released without waiting for input.
        if runtime.poll_other_window_geometry() {
            runtime.frame.display.redraw = true;
        }
        let diagnostics = runtime.navigation.source_view.as_ref().map_or_else(
            || runtime.navigation.app.buffer.document.claim_diagnostics(),
            |view| view.buffer.diagnostics.claim(),
        );
        if let Some(diagnostics) = diagnostics {
            let first = diagnostics.first().cloned();
            for diagnostic in diagnostics {
                runtime.messages.push_warning(diagnostic.clone());
            }
            if let Some(first) = first {
                runtime.messages.mark_echo_logged(&first);
                set_echo(
                    &mut runtime.navigation.app,
                    runtime.navigation.source_view.as_mut(),
                    Some(first),
                );
                runtime.frame.display.redraw = true;
            }
            continue;
        }
        if let Some(startup) = &mut startup_buffers {
            if let Some(update) = startup.poll(
                &mut runtime.navigation,
                runtime.frame.display.requested.width,
                runtime.frame.display.requested.height,
            ) {
                let list_changed = matches!(
                    &update,
                    navigation::StartupUpdate::Reserved | navigation::StartupUpdate::Failed(_)
                );
                match update {
                    navigation::StartupUpdate::Reserved => {}
                    navigation::StartupUpdate::Opened(path) => runtime.messages.push_opened(&path),
                    navigation::StartupUpdate::Failed(error) => {
                        runtime.messages.push_error(error.clone());
                        runtime.frame.echo.notice =
                            Some((error, Some(Instant::now() + Duration::from_secs(5))));
                        runtime.frame.display.redraw = true;
                    }
                    navigation::StartupUpdate::Finished(paths) => {
                        if !paths.is_empty() {
                            let message = navigation::startup_notice(
                                &paths,
                                runtime.frame.display.surface.width,
                            );
                            runtime.messages.push(message.clone());
                            runtime.messages.mark_echo_logged(&message);
                            runtime.frame.echo.pulse = Some(LinkPulse::echo(&message));
                            runtime.frame.echo.notice =
                                Some((message, Some(Instant::now() + Duration::from_secs(5))));
                            runtime.frame.display.redraw = true;
                        }
                        startup_buffers = None;
                    }
                }
                if list_changed {
                    if let Overlay::FilePicker(picker) = &mut runtime.frame.input.overlay {
                        if picker.refresh_buffers(&runtime.navigation.buffer_paths()) {
                            let session = session_data(
                                &runtime.messages,
                                &runtime.frame.input.keymap,
                                runtime.navigation.major_mode(),
                            );
                            picker.show_selection(
                                &mut runtime.navigation,
                                &session,
                                runtime.frame.display.requested.height,
                            );
                            runtime.frame.display.redraw = true;
                        }
                    }
                }
            }
        }
        if runtime
            .frame
            .input
            .which_key_due
            .is_some_and(|due| now >= due)
        {
            runtime.frame.input.which_key_due = None;
            runtime.frame.input.which_key_visible = true;
            runtime.frame.display.redraw = true;
        }
        if runtime.navigation.source_view.as_mut().map_or_else(
            || runtime.navigation.app.expire_link_flash(now),
            |view| view.expire_link_flash(now),
        ) {
            runtime.frame.display.redraw = true;
        }
        // A held header ends at its hold or with the fast scrolling.
        if runtime.navigation.header_mut().expire(now) {
            runtime.frame.display.redraw = true;
        }
        if let Some(pulse) = &mut runtime.frame.echo.pulse {
            if pulse.finished(now) {
                runtime.frame.echo.pulse = None;
                runtime.frame.display.redraw = true;
            } else if pulse.advance(now) {
                runtime.frame.display.redraw = true;
            }
        }
        if let Some(amount) = runtime
            .frame
            .input
            .wheel_ramp
            .take_due(&mut runtime.navigation.pace, Instant::now())
        {
            let tree = runtime
                .frame
                .input
                .wheel_window
                .map(|target| matches!(target, window::MouseTarget::Companion(_)));
            let other = runtime
                .frame
                .input
                .wheel_window
                .and_then(|target| target.focus())
                .map(window::FocusTarget::window)
                .filter(|window| *window != runtime.frame.selection.selected());
            if let Some(other) = other {
                runtime.scroll_other_window(other, tree, amount);
                continue;
            }
            wheel_pane(companion_view(&mut runtime.navigation), tree, amount);
            runtime.frame.display.redraw = true;
        }
        if let Overlay::Confirm(confirmation) = &mut runtime.frame.input.overlay {
            match confirmation.tick(now) {
                Tick::Unchanged => {}
                Tick::Changed => runtime.frame.display.redraw = true,
                Tick::Expired => {
                    if let Some(confirmation) = runtime.frame.input.overlay.take_confirmation() {
                        settle_confirmation(
                            &mut runtime.navigation,
                            &mut runtime.messages,
                            confirmation,
                            Answer::TimedOut,
                        );
                    }
                    runtime.frame.display.redraw = true;
                }
            }
        }
        if let Overlay::FileInfo(info) = &mut runtime.frame.input.overlay {
            if info.poll() {
                if let Some(error) = info.error() {
                    runtime.frame.echo.notice = Some((
                        format!("File info: {error}"),
                        Some(Instant::now() + Duration::from_secs(5)),
                    ));
                }
                runtime.frame.display.redraw = true;
            }
        }
        if let Some(notice) = &runtime.frame.echo.mtime_notice {
            let phase = notice.phase(Instant::now());
            if phase != runtime.frame.echo.last_mtime_phase {
                runtime.frame.echo.last_mtime_phase = phase;
                if notice.expired(Instant::now()) {
                    runtime.frame.echo.mtime_notice = None;
                }
                runtime.frame.display.redraw = true;
            }
        }
        if let Some(notice) = &runtime.frame.echo.position_notice {
            let phase = notice.phase(Instant::now());
            if phase != runtime.frame.echo.last_position_phase {
                runtime.frame.echo.last_position_phase = phase;
                if notice.expired(Instant::now()) {
                    runtime.frame.echo.position_notice = None;
                }
                runtime.frame.display.redraw = true;
            }
        }
        // Background panics and failed detached programs are drained once
        // per loop pass. Both wake a loop that is waiting for input (see
        // `wake`), so a notice shows at once without idle polling.
        for notice in panic_report::take_background_notices()
            .into_iter()
            .chain(external::take_notices())
        {
            runtime.messages.push_error(notice.clone());
            runtime.frame.echo.notice =
                Some((notice, Some(Instant::now() + Duration::from_secs(5))));
            runtime.frame.display.redraw = true;
        }
        if runtime.messages.disk.is_some() {
            // The disk log's records say where the viewer was.
            runtime.messages.set_disk_context(
                &runtime.navigation.current_path,
                runtime.navigation.major_mode(),
                (
                    runtime.frame.display.surface.width,
                    runtime.frame.display.surface.height,
                ),
            );
            runtime.messages.poll_disk_log();
        }
        // A document the fused render refused is noted in `*log*`, once
        // per file and construct, when its whole text has rendered (not
        // for an earlier stage of a large file, cut mid-element).
        if runtime.navigation.source_view.is_none() && !runtime.navigation.staging() {
            if let Some((what, line)) = runtime.navigation.app.take_render_fallback() {
                runtime.messages.push_render_fallback(
                    &runtime.navigation.app.path,
                    runtime.navigation.app.major_mode,
                    line,
                    what,
                );
            }
        }
        if runtime
            .frame
            .echo
            .notice
            .as_ref()
            .and_then(|(_, until)| *until)
            .is_some_and(|until| Instant::now() >= until)
        {
            runtime.frame.echo.notice = None;
            runtime.frame.display.redraw = true;
        }
        if runtime.frame.echo.last_path.as_ref() != Some(&runtime.navigation.current_path) {
            let current: &dyn PositionData = runtime
                .navigation
                .source_view
                .as_ref()
                .map_or(&runtime.navigation.app as &dyn PositionData, |view| {
                    view as &dyn PositionData
                });
            runtime.frame.echo.mtime_notice =
                current.modified_label().map(|label| PositionNotice {
                    label: label.to_owned(),
                    since: Instant::now(),
                    fade: NoticeFade::Mtime,
                });
            runtime.frame.echo.last_mtime_phase = 0;
            if logs_open(
                runtime.frame.echo.last_path.is_none(),
                runtime.navigation.is_virtual(),
                pending_source_open.is_some(),
                &recent_files,
                &runtime.navigation.current_path,
            ) {
                runtime
                    .messages
                    .push_opened(&runtime.navigation.current_path);
            }
            runtime.frame.echo.last_path = Some(runtime.navigation.current_path.clone());
        }
        if let Some((status, kind)) = runtime
            .frame
            .echo
            .notice
            .as_ref()
            .map(|(message, _)| (message.as_str(), EchoKind::Logged))
            .or_else(|| match &runtime.frame.input.overlay {
                Overlay::FilePicker(picker) => picker.echo().map(|text| (text, EchoKind::Logged)),
                _ => None,
            })
            .or_else(|| {
                runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .and_then(SourceView::echo)
            })
            .or(runtime
                .navigation
                .app
                .echo_message
                .as_ref()
                .map(|echo| (&**echo, echo.kind())))
        {
            runtime.messages.note_echo(status, kind);
        }
        if runtime.navigation.refresh_generated(&session_data(
            &runtime.messages,
            &runtime.frame.input.keymap,
            runtime.navigation.major_mode(),
        )) {
            runtime.frame.display.timer.log_refreshed();
            runtime.frame.display.redraw = true;
        }
        if !matches!(
            runtime.frame.input.overlay,
            Overlay::FilePicker(_)
                | Overlay::Zoxide(_)
                | Overlay::MarkPicker(_)
                | Overlay::CommandPalette(_)
                | Overlay::ThemePicker(_)
        ) {
            let active = file_location(
                &runtime.navigation.app,
                runtime.navigation.source_view.as_ref(),
                &runtime.navigation.current_path,
                runtime.navigation.current_revision.as_deref(),
            )
            .path;
            if recent_files.last() != Some(&active) {
                recent_files.retain(|path| *path != active);
                recent_files.push(active);
            }
        }
        let mut early_event = None;
        if runtime.frame.display.redraw && !runtime.frame.display.initial_resource.pending() {
            let menu_active = runtime.frame.input.overlay.is_menu();
            let panel_active = menu_active
                || runtime.navigation.source_view.as_ref().map_or(
                    runtime.navigation.app.search().is_some()
                        || runtime.navigation.app.tree_search().is_some(),
                    |view| !view.position_notice_allowed(),
                );
            if panel_active {
                runtime.frame.echo.position_notice = None;
            }
            if menu_active {
                runtime.frame.echo.mtime_notice = None;
            }
            let position: &dyn PositionData = runtime
                .navigation
                .source_view
                .as_ref()
                .map_or(&runtime.navigation.app as &dyn PositionData, |view| {
                    view as &dyn PositionData
                });
            let (tree, line) = position.position_key();
            if position.link_pulse_line() == Some(line) {
                runtime.frame.echo.position_notice = None;
            }
            let position_changed = runtime.frame.echo.last_position_key.as_ref().is_none_or(
                |(path, old_tree, old_line)| {
                    path != position.position_path() || *old_tree != tree || *old_line != line
                },
            );
            if position_changed {
                let show_notice = should_show_position_notice(
                    runtime
                        .frame
                        .echo
                        .last_position_key
                        .as_ref()
                        .map(|(path, _, _)| path.as_path()),
                    position,
                    line,
                    panel_active,
                );
                runtime.frame.echo.last_position_key =
                    Some((position.position_path().to_owned(), tree, line));
                if show_notice {
                    runtime.frame.echo.position_notice = Some(PositionNotice {
                        label: position.position_label(),
                        since: Instant::now(),
                        fade: NoticeFade::Position,
                    });
                    runtime.frame.echo.last_position_phase = 0;
                } else {
                    runtime.frame.echo.position_notice = None;
                }
            }
            let previewing = runtime.frame.input.overlay.preview_mut().is_some()
                || (companion_view(&mut runtime.navigation).tree_focused()
                    && runtime.navigation.source_view.as_ref().map_or_else(
                        || runtime.navigation.app.frame_layout().companion.is_some(),
                        |view| view.frame_layout().companion.is_some(),
                    ));
            let frame_deadline = runtime.frame.display.last_frame.map(|drawn| {
                drawn
                    + paced_frame_interval(
                        runtime.frame.display.surface.width,
                        &runtime.navigation.pace,
                        previewing,
                        Instant::now(),
                    )
            });
            let remaining = frame_wait(frame_deadline, Instant::now());
            if !remaining.is_zero() {
                let pacing = Instant::now();
                if let Some(input) = runtime.frame.input.deferred_event.take() {
                    early_event = Some((input, true));
                } else if key_input::poll(remaining)? {
                    early_event = Some((key_input::read()?, false));
                }
                runtime.frame.display.timer.add_paced(pacing.elapsed());
            }
            // A divider drag moves the windows once per frame, to the
            // pointer's latest column; the loop then fits both windows'
            // views to their new columns before this frame is drawn.
            if early_event.is_none() && runtime.apply_divider_drag() {
                continue;
            }
            let companion_pending = companion_view(&mut runtime.navigation).tree_focused()
                && companion_view(&mut runtime.navigation)
                    .companion()
                    .is_some_and(|tree| tree.shown && tree.previewed != Some(tree.cursor))
                && runtime.navigation.source_view.as_ref().map_or_else(
                    || runtime.navigation.app.frame_layout().companion.is_some(),
                    |view| view.frame_layout().companion.is_some(),
                );
            let geometry_pending = (runtime.navigation.source_view.is_none()
                && (runtime.navigation.app.reflow_pending()
                    || runtime
                        .navigation
                        .app
                        .entries
                        .as_ref()
                        .is_some_and(entry_view::EntryWindow::holding_preview_frame)))
                || runtime.other_window_geometry_pending();
            // After a divider drag, a window waiting for its rows shows its
            // old rows as a ghost rather than holding the frame.
            let ghosting = runtime.ghosting();
            let window_held = early_event.is_none()
                && match &mut runtime.frame.input.overlay {
                    Overlay::Zoxide(menu) => menu.entries_mut().holding_preview_frame(),
                    _ => {
                        !ghosting
                            && (companion_pending
                                || geometry_pending
                                || hold_window_frame(
                                    &mut runtime.navigation,
                                    &runtime.frame.input.overlay,
                                    &mut source_hold_since,
                                    Instant::now(),
                                ))
                    }
                };
            if window_held {
                runtime.frame.display.timer.hold(Instant::now());
                if let Some(input) = runtime.frame.input.deferred_event.take() {
                    early_event = Some((input, true));
                } else if key_input::poll(CODE_HOLD_POLL)? {
                    early_event = Some((key_input::read()?, false));
                } else {
                    continue;
                }
            }
            if early_event.is_none() {
                runtime.frame.display.timer.drawing(now);
                runtime.frame.display.timer.canvas(Instant::now());
                // Build a complete frame before touching the terminal, then
                // paint only changed body rows. Fixed rows remain intact.
                let ScreenSize {
                    width: screen_width,
                    height: screen_height,
                } = runtime.frame.display.surface;
                let which_key = (!menu_active && runtime.frame.input.which_key_visible)
                    .then(|| runtime.frame.input.keymap.which_key(screen_width))
                    .flatten();
                let mut layout = runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .map_or_else(
                        || runtime.navigation.app.frame_layout(),
                        SourceView::frame_layout,
                    )
                    .placed(window::Placement {
                        x: runtime.selected_column(),
                        frame_width: screen_width,
                    });
                if let Overlay::Zoxide(menu) = &runtime.frame.input.overlay {
                    layout = menu.layout(runtime.frame.display.surface);
                }
                runtime
                    .frame
                    .display
                    .canvas
                    .begin_frame(screen_width, screen_height);
                if ghosting {
                    // Ghost rows are not the window's projection: a click
                    // waits for the real rows.
                    runtime.frame.display.canvas.positions.buffer = None;
                } else if !menu_active {
                    runtime.frame.display.canvas.positions.buffer = runtime
                        .navigation
                        .displayed_identity
                        .as_ref()
                        .and_then(|identity| identity.runtime())
                        .map(|runtime| runtime.buffer);
                }
                if let Overlay::FileInfo(info) = &mut runtime.frame.input.overlay {
                    // The page covers every window.
                    runtime.frame.display.others.clear();
                    runtime
                        .frame
                        .display
                        .canvas
                        .copy_from(info.cached_canvas(screen_width, screen_height)?);
                } else if let Overlay::Zoxide(menu) = &mut runtime.frame.input.overlay {
                    runtime.frame.display.others.clear();
                    menu.draw(&mut runtime.frame.display.canvas, layout)?;
                    if let Some(identity) = runtime
                        .navigation
                        .displayed_identity
                        .as_ref()
                        .and_then(|identity| identity.runtime())
                    {
                        entry_pointer::stage_window(menu.entries_mut(), identity, layout);
                    }
                } else {
                    let mut layout = layout;
                    layout.input_active = runtime.frame.input.overlay.is_none();
                    let fast_until = runtime
                        .navigation
                        .pace
                        .fast_until(header_line::FAST_SCROLL_GAP);
                    runtime.navigation.header_mut().note_pace(fast_until);
                    if let Some(view) = runtime.navigation.source_view.as_mut() {
                        view.draw_in(&mut runtime.frame.display.canvas, layout, Instant::now())?;
                    } else {
                        runtime
                            .navigation
                            .app
                            .draw_in(&mut runtime.frame.display.canvas, layout)?;
                    }
                    runtime.draw_other_windows(layout)?;
                    runtime.frame.input.overlay.draw(
                        &mut runtime.frame.display.canvas,
                        runtime.frame.display.surface,
                        layout,
                    )?;
                }
                let position_visible =
                    runtime
                        .frame
                        .echo
                        .position_notice
                        .as_ref()
                        .is_some_and(|notice| {
                            notice.render_into(Instant::now(), &mut runtime.frame.echo.position)
                        });
                let mtime_visible =
                    runtime
                        .frame
                        .echo
                        .mtime_notice
                        .as_ref()
                        .is_some_and(|notice| {
                            !menu_active
                                && notice.render_into(Instant::now(), &mut runtime.frame.echo.mtime)
                        });
                let left_echo = match &runtime.frame.input.overlay {
                    Overlay::FilePicker(picker) => picker.echo(),
                    Overlay::Zoxide(menu) => menu.error(),
                    Overlay::Xref(picker) => picker.error_message(),
                    Overlay::MarkPicker(picker) => picker.preview.error.as_deref(),
                    Overlay::CommandPalette(_)
                    | Overlay::ThemePicker(_)
                    | Overlay::Confirm(_)
                    | Overlay::TextPrompt(_) => None,
                    Overlay::None | Overlay::FileInfo(_) => runtime
                        .frame
                        .echo
                        .notice
                        .as_ref()
                        .map(|(message, _)| message.as_str())
                        .or_else(|| {
                            frame_state::other_hover_echo(&runtime.navigation, &runtime.frame)
                        })
                        .or_else(|| {
                            runtime
                                .navigation
                                .source_view
                                .as_ref()
                                .and_then(SourceView::echo_message)
                        })
                        .or(runtime.navigation.app.echo_message.as_deref())
                        .or(position_visible.then_some(runtime.frame.echo.position.as_str())),
                }
                .or_else(|| {
                    runtime
                        .frame
                        .echo
                        .notice
                        .as_ref()
                        .map(|(message, _)| message.as_str())
                });
                let echo_visible = echo_with_right_into(
                    &mut runtime.frame.echo.line,
                    left_echo,
                    mtime_visible.then_some(runtime.frame.echo.mtime.as_str()),
                    screen_width,
                );
                let shown_echo_pulse = runtime.frame.echo.pulse.as_ref().filter(|pulse| {
                    runtime
                        .frame
                        .echo
                        .notice
                        .as_ref()
                        .is_some_and(|(message, _)| left_echo == Some(message.as_str()))
                        && pulse.active(Instant::now())
                });
                let prompt = match &runtime.frame.input.overlay {
                    Overlay::Zoxide(menu) => menu.minibuffer_prompt(),
                    Overlay::None => runtime.navigation.window().minibuffer_prompt(),
                    _ => None,
                };
                if let Some(prompt) = prompt {
                    frame_state::draw_minibuffer_prompt(
                        &mut runtime.frame.display.canvas,
                        layout.echo,
                        prompt,
                        which_key
                            .as_deref()
                            .or(echo_visible.then_some(runtime.frame.echo.line.as_str())),
                    );
                } else {
                    draw_echo_area_in(
                        &mut runtime.frame.display.canvas,
                        layout.echo,
                        which_key.as_deref(),
                        echo_visible.then_some(runtime.frame.echo.line.as_str()),
                        shown_echo_pulse,
                    );
                }
                let writing = Instant::now();
                // Covered entry rows cannot authorize a later click after the
                // overlay closes but before the directory is painted again.
                if runtime.frame.input.overlay.is_none() {
                    entry_pointer::stage(&mut runtime.navigation, layout);
                    runtime.stage_other_entry_rows();
                }
                if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                    preview.stage_window_paint(&runtime.navigation, layout);
                }
                runtime
                    .frame
                    .display
                    .presenter
                    .present(&mut output, &mut runtime.frame.display.canvas)?;
                let serial = runtime.frame.display.presenter.presented_serial();
                if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                    preview.commit_paint(serial);
                }
                if runtime.frame.input.overlay.is_none() {
                    if let Some(entries) = &mut runtime.navigation.app.entries {
                        entries.commit_preview_paint(serial);
                    }
                }

                if let Overlay::Zoxide(menu) = &mut runtime.frame.input.overlay {
                    entry_pointer::commit_window(menu.entries_mut(), serial);
                    menu.entries_mut().commit_preview_paint(serial);
                }
                entry_pointer::commit(
                    &mut runtime.navigation,
                    runtime.frame.display.presenter.presented_serial(),
                );
                runtime.commit_other_entry_rows();
                runtime.frame.display.presented = layout;
                if runtime.frame.input.deferred_event.is_none() {
                    runtime.frame.input.deferred_event =
                        runtime.frame.input.replay_after_present.take();
                }
                if let Some(outlier) = runtime
                    .frame
                    .display
                    .timer
                    .presented(writing, Instant::now())
                {
                    // Over budget: to `*log*` only, never the echo area.
                    runtime.messages.push_frame(frame_report(
                        outlier,
                        &runtime.navigation,
                        &runtime.frame.input.keymap,
                        runtime.frame.display.surface,
                        runtime.frame.display.presenter.last_written(),
                    ));
                }
                let hand_pointer = runtime.frame.input.overlay.is_none()
                    && runtime.navigation.source_view.as_ref().map_or_else(
                        || runtime.navigation.app.hovering_link(),
                        SourceView::hovering_link,
                    );
                runtime
                    .frame
                    .display
                    .presenter
                    .set_pointer_shape(&mut output, hand_pointer)?;
                runtime.frame.display.last_frame = Some(Instant::now());
                if pending_initial_source.is_none() {
                    if let Some(files) = extra_files.take().filter(|files| !files.is_empty()) {
                        startup_buffers =
                            Some(navigation::StartupBuffers::start(files, &start_path));
                    }
                }
                runtime.frame.display.redraw = false;
                if let Some(pending) = runtime.frame.input.pending_cursor.as_ref() {
                    runtime.frame.input.deferred_command = Some(pending.command);
                    runtime.frame.input.deferred_event =
                        Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                }
            }
        } else if !runtime.frame.display.redraw {
            // Nothing to draw: an input that changed nothing ends here.
            runtime.frame.display.timer = FrameTimer::default();
        }
        if let Some(service) = &mut runtime.frontend {
            if service.shutdown_deadline.is_some_and(|deadline| {
                service.client.drained()
                    || !service.client.connected()
                    || Instant::now() >= deadline
            }) {
                return Ok(crate::pick::Outcome::Cancelled);
            }
            if !service.client.connected() && service.pending.is_some() {
                pending_source_open = None;
                pending_visit = None;
                runtime.frame.input.deferred_command = None;
                runtime.frame.input.deferred_event = None;
                service.cancel();
            }
            if service.pending.is_some()
                && pending_source_open.is_none()
                && pending_visit.is_none()
                && runtime.frame.input.deferred_event.is_none()
                && runtime.frame.input.deferred_command.is_none()
            {
                service.finish(&runtime.navigation, &runtime.frame.selection);
            }
            if let Some(request) = service.client.take() {
                use crate::frontend::Control;
                match request.control {
                    Control::Initialize(config) => {
                        let mut snapshot =
                            service.snapshot(&runtime.navigation, &runtime.frame.selection);
                        snapshot["version"] = serde_json::json!(1);
                        snapshot["busy"] = serde_json::json!(true);
                        snapshot["capabilities"] = serde_json::json!([
                            "snapshot", "open", "jump", "execute", "cancel", "shutdown"
                        ]);
                        match service.client.initialize(config, &request.id, snapshot) {
                            Ok(()) => {
                                service.initialized = true;
                                runtime.frame.display.initial_resource.initialized();
                            }
                            Err(error) => service.reply(&request.id, Err(error)),
                        }
                    }
                    Control::Snapshot => {
                        let mut snapshot =
                            service.snapshot(&runtime.navigation, &runtime.frame.selection);
                        snapshot["busy"] = serde_json::json!(
                            runtime.frame.display.initial_resource.pending()
                                || pending_source_open.is_some()
                                || pending_visit.is_some()
                        );
                        service.reply(&request.id, Ok(snapshot));
                    }
                    Control::Shutdown => {
                        service.reply(&request.id, Ok(serde_json::json!({"status":"shutdown"})));
                        service.shutdown_deadline = Some(Instant::now() + Duration::from_secs(2));
                        if runtime.frame.display.initial_resource.pending() {
                            pending_source_open = None;
                            frontend_uri = None;
                            runtime.frame.display.initial_resource.initialized();
                        }
                    }
                    Control::Subscribe(names) => service.reply(
                        &request.id,
                        Err(format!(
                            "subscriptions are not available: {}",
                            names.join(", ")
                        )),
                    ),
                    Control::Cancel(id) => {
                        if service
                            .pending
                            .as_ref()
                            .is_some_and(|pending| pending.id == id)
                        {
                            pending_source_open = None;
                            pending_visit = None;
                            runtime.frame.input.deferred_command = None;
                            runtime.frame.input.deferred_event = None;
                            service.cancel();
                        }
                        service.reply(&request.id, Ok(serde_json::json!({"status":"cancelled"})));
                    }
                    Control::Open {
                        target,
                        uri,
                        revision,
                        search,
                        line,
                    } => {
                        let available = service.initialized
                            && service.valid(
                                &target,
                                &runtime.navigation,
                                &runtime.frame.selection,
                            );
                        if !available {
                            service.reply(&request.id, Err("stale target".into()));
                        } else if runtime.frame.display.initial_resource.pending()
                            || pending_source_open.is_some()
                            || pending_visit.is_some()
                            || service.pending.is_some()
                            || runtime.frame.input.overlay.is_menu()
                            || runtime.navigation.input_mode().is_some()
                        {
                            service.reply(&request.id, Err("viewer is busy".into()));
                        } else {
                            let uri = if uri.is_empty() {
                                crate::frontend::label(&runtime.navigation.current_path)
                                    .unwrap_or_default()
                            } else {
                                uri
                            };
                            pending_source_open = Some(runtime.navigation.resolve_resource(
                                uri,
                                None,
                                revision,
                                search,
                                line,
                                runtime.frame.display.requested.width,
                            ));
                            service.begin(request.id, true);
                        }
                    }
                    Control::Execute { target, command } => {
                        if !service.initialized
                            || !service.valid(
                                &target,
                                &runtime.navigation,
                                &runtime.frame.selection,
                            )
                        {
                            service.reply(&request.id, Err("stale target".into()));
                        } else if runtime.frame.display.initial_resource.pending()
                            || pending_source_open.is_some()
                            || pending_visit.is_some()
                            || runtime.navigation.input_mode().is_some()
                            || runtime.frame.input.overlay.is_menu()
                            || runtime.frame.input.deferred_event.is_some()
                        {
                            service.reply(&request.id, Err("viewer is busy".into()));
                        } else if let Some(command) = keymap::Command::named()
                            .chain(crate::mode::commands().map(keymap::Command::SetMajorMode))
                            .find(|candidate| {
                                candidate.identity().render(NameDisplay::Qualified) == command
                            })
                        {
                            runtime.frame.input.deferred_command = Some(command);
                            runtime.frame.input.deferred_event =
                                Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                            service.begin(request.id, false);
                        } else {
                            service.reply(&request.id, Err("unknown command".into()));
                        }
                    }
                }
            }
            if service.initialized && pending_source_open.is_none() && service.pending.is_none() {
                if let Some(uri) = frontend_uri.take() {
                    pending_source_open = Some(runtime.navigation.resolve_resource(
                        uri,
                        None,
                        None,
                        None,
                        None,
                        runtime.frame.display.requested.width,
                    ));
                }
            }
        }
        let mut mode_updates_allowed = pending_visit.is_none()
            && runtime.frame.input.overlay.is_none()
            && pending_source_open.is_none();
        if mode_updates_allowed {
            if let Some(visit) = runtime.navigation.poll_mode_update(
                runtime.frame.display.requested.width,
                runtime.frame.display.requested.height,
            ) {
                runtime
                    .navigation
                    .settle(visit, Return::Reload, &mut pending_visit);
                mode_updates_allowed = false;
            }
        }
        let controller_backlog = runtime
            .frontend
            .as_ref()
            .is_some_and(|service| service.client.needs_poll());
        let mut deadline_frame = false;
        if early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !controller_backlog
        {
            let pulse_due = runtime.navigation.source_view.as_ref().map_or_else(
                || runtime.navigation.app.link_flash_deadline(),
                SourceView::link_flash_deadline,
            );
            let pulse_due = [
                pulse_due,
                runtime.frame.display.initial_resource.deadline(),
                runtime.frontend.as_ref().and_then(|service| {
                    service
                        .shutdown_deadline
                        .map(|deadline| deadline.min(Instant::now() + Duration::from_millis(20)))
                }),
                runtime
                    .frame
                    .echo
                    .pulse
                    .as_ref()
                    .map(LinkPulse::next_deadline),
                runtime.navigation.header().due(),
                mode_updates_allowed
                    .then(|| runtime.navigation.mode_update_due())
                    .flatten(),
                runtime.frame.input.overlay.due(),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(due) = pulse_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    // Run the ordinary result collection on each animation
                    // deadline. Its waits are disabled for this already-paced
                    // frame, so one pending job cannot delay the others.
                    deadline_frame = true;
                }
            }
            if let Some(job) = &pending_initial_source {
                if let Some(result) = job.poll() {
                    pending_initial_source = None;
                    match result {
                        Ok(view) => {
                            let (width, height, _, _) = view.panel_geometry();
                            if (width, height)
                                != (
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                )
                            {
                                let mark = view.mark();
                                pending_initial_source = Some(prepare_existing_source(
                                    view,
                                    mark,
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                    None,
                                ));
                            } else {
                                runtime.navigation.install_initial_source(view);
                                runtime
                                    .messages
                                    .push_opened(&runtime.navigation.current_path);
                            }
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                if !deadline_frame && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if let Some(job) = &pending_source_open {
                if let Some(opened) = job.poll() {
                    pending_source_open = None;
                    runtime.navigation.app.echo_message = None;
                    match opened {
                        Ok(Opened::LinkDestination(destination)) => {
                            pending_source_open = finish_link_destination(
                                &mut runtime.navigation,
                                &mut runtime.messages,
                                &mut runtime.frame.input.overlay,
                                *destination,
                                runtime.frame.display.requested,
                            );
                            if let Some(job) = &pending_source_open {
                                runtime.messages.push(job.opening_status());
                            }
                            runtime.frame.echo.notice = None;
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        Ok(opened) => {
                            if let Some(service) = &mut runtime.frontend {
                                if service.pending.is_some() {
                                    match &opened {
                                        Opened::Resolved(resolved) => service.resolved((
                                            resolved.link.path.clone(),
                                            resolved.link.revision.clone(),
                                        )),
                                        Opened::Failed(_) => {
                                            service.fail("resource open failed".into())
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            // The switch to it is logged like any other open.
                            pending_source_open = match finish_open(
                                &mut runtime.navigation,
                                &mut runtime.messages,
                                opened,
                                runtime.frame.display.requested,
                            ) {
                                Ok(next) => next,
                                Err(error) if runtime.frame.display.initial_resource.pending() => {
                                    return Err(error);
                                }
                                Err(error) => {
                                    report_link_failure(
                                        &mut runtime.navigation,
                                        &mut runtime.messages,
                                        &error,
                                    );
                                    None
                                }
                            };
                            if let Some(job) = &pending_source_open {
                                runtime.messages.push(job.opening_status());
                            }
                            runtime.frame.echo.notice = None;
                        }
                        Err(error) => {
                            if runtime.frame.display.initial_resource.pending() {
                                return Err(io::Error::other(error));
                            }
                            if let Some(service) = &mut runtime.frontend {
                                if service.pending.is_some() {
                                    service.fail(error.clone());
                                }
                            }
                            runtime.frame.echo.notice =
                                Some((error, Some(Instant::now() + Duration::from_secs(5))));
                        }
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            if let Some(pending) = &pending_visit {
                if let Some(result) = pending.job.poll() {
                    let failure = result
                        .as_ref()
                        .err()
                        .map(|error| pending.failure_message(error));
                    let PendingVisit {
                        saved,
                        route,
                        reload,
                        ..
                    } = pending_visit.take().unwrap();
                    if route == Return::Reload {
                        let result = match result {
                            Ok(Opened::Reload(reloaded)) => {
                                let resize = match &reloaded.primary {
                                    Opened::Source(view) => {
                                        let (width, height, _, _) = view.panel_geometry();
                                        (width, height)
                                            != (
                                                runtime.frame.display.requested.width,
                                                runtime.frame.display.requested.height,
                                            )
                                    }
                                    _ => false,
                                };
                                if resize {
                                    pending_visit = Some(PendingVisit {
                                        saved,
                                        route,
                                        reload,
                                        job: async_open::prepare_resized_reload(
                                            *reloaded,
                                            runtime.frame.display.requested.width,
                                            runtime.frame.display.requested.height,
                                        ),
                                    });
                                    continue;
                                }
                                Ok(Opened::Reload(reloaded))
                            }
                            other => other,
                        };
                        let result = match result {
                            Ok(Opened::Source(view)) => {
                                let (width, height, _, _) = view.panel_geometry();
                                if (width, height)
                                    != (
                                        runtime.frame.display.requested.width,
                                        runtime.frame.display.requested.height,
                                    )
                                {
                                    let mark = view.mark();
                                    pending_visit = Some(PendingVisit {
                                        saved,
                                        route,
                                        reload,
                                        job: prepare_resized_visit(
                                            view,
                                            mark,
                                            runtime.frame.display.requested.width,
                                            runtime.frame.display.requested.height,
                                        ),
                                    });
                                    continue;
                                }
                                Ok(Opened::Source(view))
                            }
                            other => other,
                        };
                        match result {
                            Ok(opened) => {
                                if runtime.navigation.finish_reload(
                                    *reload.expect("reload publication guard"),
                                    opened,
                                ) {
                                    fit_shown_document(
                                        &mut runtime.navigation,
                                        runtime.frame.display.requested,
                                    );
                                    if let Some(command) =
                                        survey::after_reload(&mut runtime.navigation)
                                    {
                                        runtime.frame.input.deferred_command = Some(command);
                                        runtime.frame.input.deferred_event = Some(Event::Key(
                                            KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                                        ));
                                    }
                                    runtime.frame.echo.notice = None;
                                } else if let Some(service) = &mut runtime.frontend {
                                    service.visit_failed(
                                        "prepared resource was superseded before installation"
                                            .into(),
                                    );
                                }
                            }
                            Err(_) => {
                                if let Some(service) = &mut runtime.frontend {
                                    service.visit_failed(failure.clone().unwrap_or_default());
                                }
                                runtime.navigation.fail_reload(
                                    *reload.expect("reload publication guard"),
                                    failure.unwrap_or_default(),
                                );
                                runtime.frame.echo.notice = None;
                            }
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    match result {
                        Ok(Opened::Source(view)) => {
                            let (width, height, _, _) = view.panel_geometry();
                            if (width, height)
                                != (
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                )
                            {
                                let mark = saved.source_mark();
                                pending_visit = Some(PendingVisit {
                                    saved,
                                    route,
                                    reload,
                                    job: prepare_resized_visit(
                                        view,
                                        mark,
                                        runtime.frame.display.requested.width,
                                        runtime.frame.display.requested.height,
                                    ),
                                });
                            } else {
                                runtime.navigation.finish_visit(route, view);
                            }
                        }
                        Ok(Opened::Document(opened)) => {
                            runtime.navigation.finish_visit_document(route, *opened);
                            fit_shown_document(
                                &mut runtime.navigation,
                                runtime.frame.display.requested,
                            );
                        }
                        Ok(_) => {
                            if let Some(service) = &mut runtime.frontend {
                                service.visit_failed("Could not reopen file".into());
                            }
                            runtime.navigation.return_failed(saved, route);
                            runtime.frame.echo.notice = Some((
                                "Could not reopen file".to_owned(),
                                Some(Instant::now() + Duration::from_secs(5)),
                            ));
                        }
                        Err(_) => {
                            if let Some(service) = &mut runtime.frontend {
                                service.visit_failed(failure.clone().unwrap_or_default());
                            }
                            runtime.navigation.return_failed(saved, route);
                            runtime.frame.echo.notice = Some((
                                failure.unwrap_or_default(),
                                Some(Instant::now() + Duration::from_secs(5)),
                            ));
                        }
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if !deadline_frame && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if matches!(&runtime.frame.input.overlay, Overlay::Zoxide(menu) if menu.waiting())
                && !deadline_frame
                && !key_input::poll(Duration::from_millis(16))?
            {
                continue;
            }
            if let Overlay::FilePicker(picker) = &mut runtime.frame.input.overlay {
                if picker.poll_scan() {
                    if let Some(notice) = picker.scan_notice() {
                        runtime.messages.push_warning(notice.to_owned());
                    }
                    // The scan may have changed the selection (in launcher
                    // mode it makes the first one); preview it.
                    let session = session_data(
                        &runtime.messages,
                        &runtime.frame.input.keymap,
                        runtime.navigation.major_mode(),
                    );
                    picker.show_selection(
                        &mut runtime.navigation,
                        &session,
                        runtime.frame.display.requested.height,
                    );
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            if let Overlay::MarkPicker(picker) = &mut runtime.frame.input.overlay {
                if picker.poll_labels() {
                    picker.show_selection(
                        &mut runtime.navigation,
                        runtime.frame.display.requested.height,
                    );
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            // The one preview pipeline of every picker: take a loaded
            // preview, and publish it once its rows are styled.
            if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                if let Some(accept) = preview.poll(&mut runtime.navigation) {
                    if accept {
                        // Enter came while this preview was readied.
                        runtime.frame.input.deferred_event = Some(Event::Key(KeyEvent::new(
                            KeyCode::Enter,
                            KeyModifiers::NONE,
                        )));
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                let interval = preview.poll_interval();
                if preview.waiting() && !deadline_frame && !key_input::poll(interval)? {
                    continue;
                }
            }
            if let Overlay::MarkPicker(picker) = &mut runtime.frame.input.overlay {
                if picker.label_job.is_some()
                    && !deadline_frame
                    && !key_input::poll(Duration::from_millis(16))?
                {
                    continue;
                }
            }
            if pending_source_open.is_some()
                && !deadline_frame
                && !key_input::poll(Duration::from_millis(16))?
            {
                continue;
            }
            if let Overlay::Xref(picker) = &mut runtime.frame.input.overlay {
                if picker.poll() {
                    let unique = picker.unique_result();
                    if let Some(view) = &mut runtime.navigation.source_view {
                        view.set_external_picker_rows(
                            unique
                                .is_none()
                                .then(|| picker.rows(runtime.frame.display.requested.height)),
                        );
                    }
                    if let Some(candidate) = unique {
                        // A unique result is followed at once, like a link.
                        runtime.frame.input.overlay = Overlay::None;
                        if let Some(job) = follow_xref(
                            &mut runtime.navigation,
                            &mut runtime.messages,
                            &candidate.link(),
                            runtime.frame.display.requested,
                        ) {
                            runtime.messages.push(job.opening_status());
                            runtime.frame.echo.notice = None;
                            pending_source_open = Some(job);
                        }
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if picker.waiting()
                    && !deadline_frame
                    && !key_input::poll(Duration::from_millis(16))?
                {
                    continue;
                }
            }
            if let Some(view) = &mut runtime.navigation.source_view {
                if view.poll() {
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if view.waiting() && !deadline_frame && !key_input::poll(Duration::from_millis(16))?
                {
                    continue;
                }
            }
            if runtime.navigation.source_view.is_none()
                && (runtime.navigation.app.stage_drop
                    || runtime.navigation.app.stage_start.is_some())
                && run_search_stage(&mut runtime.navigation, key_input::poll(Duration::ZERO)?)
            {
                runtime.frame.display.redraw = true;
                continue;
            }
            if !deadline_frame
                && runtime.navigation.stage_rx.is_some()
                && !poll_before_scroll_tail(
                    Duration::from_millis(40),
                    &runtime.frame.input.wheel_ramp,
                    &runtime.navigation.pace,
                )?
            {
                runtime.frame.display.redraw = false;
                continue;
            }
            if runtime.navigation.source_view.is_none() && !key_input::poll(Duration::ZERO)? {
                if runtime.navigation.app.poll_code_highlighting() {
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if !deadline_frame
                    && runtime.navigation.app.waiting_for_code_highlighting()
                    && !key_input::poll(Duration::from_millis(16))?
                {
                    continue;
                }
            }
            if runtime.navigation.source_view.is_none()
                && runtime.navigation.stage_rx.is_none()
                && !key_input::poll(Duration::ZERO)?
                && runtime.navigation.app.prefetch_code_row()
            {
                continue;
            }
            // The other window's styling comes after every poll of the
            // selected window, so waiting for it never delays the selected
            // window's own results.
            if runtime.poll_other_windows() {
                runtime.frame.display.redraw = true;
                continue;
            }
            if !deadline_frame
                && (runtime.other_windows_waiting() || runtime.other_window_geometry_pending())
                && !key_input::poll(Duration::from_millis(16))?
            {
                continue;
            }
            if !deadline_frame
                && matches!(&runtime.frame.input.overlay, Overlay::FilePicker(picker) if picker.waiting())
                && !key_input::poll(Duration::from_millis(30))?
            {
                continue;
            }
        }
        // All ready owners have had their ordinary guarded poll. If no input
        // arrived during that work, return to the next deadline instead of
        // entering the notice waits below and stretching the animation frame.
        if deadline_frame && !key_input::poll(Duration::ZERO)? {
            continue;
        }
        if early_event.is_none() && runtime.frame.input.deferred_event.is_none() {
            if let Some(due) = runtime.frame.input.which_key_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            if let Some((_, Some(until))) = &runtime.frame.echo.notice {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero()
                    || !poll_before_scroll_tail(
                        remaining.min(Duration::from_millis(100)),
                        &runtime.frame.input.wheel_ramp,
                        &runtime.navigation.pace,
                    )?
                {
                    continue;
                }
            }
            if let Some(notice) = &runtime.frame.echo.position_notice {
                if !poll_before_scroll_tail(
                    notice.until_next_phase(Instant::now()),
                    &runtime.frame.input.wheel_ramp,
                    &runtime.navigation.pace,
                )? {
                    continue;
                }
            }
            if runtime.frame.echo.mtime_notice.is_some()
                && !poll_before_scroll_tail(
                    Duration::from_millis(100),
                    &runtime.frame.input.wheel_ramp,
                    &runtime.navigation.pace,
                )?
            {
                continue;
            }
            if matches!(&runtime.frame.input.overlay, Overlay::FileInfo(info) if info.waiting())
                && !key_input::poll(Duration::from_millis(30))?
            {
                continue;
            }
        }
        if startup_buffers.is_some()
            && early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !key_input::poll(Duration::from_millis(16))?
        {
            continue;
        }
        if (pending_entries.is_some()
            || runtime
                .navigation
                .app
                .entries
                .as_ref()
                .is_some_and(entry_view::EntryWindow::waiting))
            && early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !key_input::poll(runtime.navigation.app.entries.as_ref().map_or(
                Duration::from_millis(16),
                entry_view::EntryWindow::poll_interval,
            ))?
        {
            continue;
        }
        if runtime.navigation.source_view.is_none()
            && runtime.navigation.app.link_preview_waiting()
            && early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !key_input::poll(Duration::from_millis(1))?
        {
            continue;
        }
        // Coalesced worker wakes are not a count of controller requests.
        // Keep bounded one-request admission running while the queue is ready,
        // while giving already available terminal input its normal turn.
        if early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && runtime
                .frontend
                .as_ref()
                .is_some_and(|service| service.client.needs_poll())
            && !key_input::poll(Duration::ZERO)?
        {
            continue;
        }
        let from_deferred = early_event.as_ref().map_or(
            runtime.frame.input.deferred_event.is_some(),
            |(_, deferred)| *deferred,
        );
        let mut input = if let Some(input) = early_event
            .map(|(event, _)| event)
            .or_else(|| runtime.frame.input.deferred_event.take())
        {
            input
        } else {
            let flash_due = runtime.navigation.source_view.as_ref().map_or_else(
                || runtime.navigation.app.link_flash_deadline(),
                SourceView::link_flash_deadline,
            );
            let flash_due = [
                flash_due,
                runtime
                    .frame
                    .echo
                    .pulse
                    .as_ref()
                    .map(LinkPulse::next_deadline),
                runtime.navigation.header().due(),
                runtime.frame.input.overlay.due(),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(due) = flash_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            if let Some(due) = runtime
                .frame
                .input
                .wheel_ramp
                .tail_due(&runtime.navigation.pace)
            {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            match missed_resize(
                &winch,
                runtime.frame.display.surface,
                || key_input::poll(Duration::ZERO),
                || output.size(),
            )? {
                Some(resize) => resize,
                None => key_input::read()?,
            }
        };
        if wake::is_wake(
            &input,
            runtime.frame.display.surface.width,
            runtime.frame.display.surface.height,
        ) {
            // The loop top already drained what the wake was for.
            runtime
                .frame
                .display
                .timer
                .input(Instant::now(), Trigger::Wake);
            continue;
        }
        runtime
            .frame
            .display
            .timer
            .input(Instant::now(), Trigger::of(&input));
        if ignored_input(&input) {
            continue;
        }
        let changes_pick_request = match &input {
            Event::Key(key) => key.kind != KeyEventKind::Release && key.code != KeyCode::Null,
            Event::Mouse(mouse) => matches!(
                mouse.kind,
                MouseEventKind::Down(_)
                    | MouseEventKind::Drag(_)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
            ),
            Event::Paste(_) => true,
            _ => false,
        };
        if changes_pick_request {
            if let Some(invocation) = runtime.navigation.primary.pick_invocation.as_mut() {
                invocation.cancel_request();
                if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                    entries.cancel_pick_notice();
                }
            }
        }
        if runtime.navigation.app.entries.is_some()
            && runtime
                .frame
                .input
                .interrupt_acceptance(&input, from_deferred)
        {
            if let Some(entries) = &mut runtime.navigation.app.entries {
                entries.cancel_accept();
            }
        }
        // Override keys (`M--` quits) run before startup, overlays, pickers,
        // prompts and searches see the key. Returning drops every job and
        // runtime.frame.input.overlay and restores the terminal, exactly like `x q`.
        if !matches!(
            input,
            Event::Key(KeyEvent {
                code: KeyCode::Null,
                ..
            })
        ) && matches!(input, Event::Key(_) | Event::Mouse(_))
        {
            if let Some(service) = &mut runtime.frontend {
                if service.pending.is_some() && pending_source_open.is_some() {
                    pending_source_open = None;
                    service.fail("superseded by terminal input".into());
                }
            }
        }
        if override_quits(&mut runtime.frame.input.keymap, &input) {
            return Ok(crate::pick::Outcome::Cancelled);
        }
        if let Some(root) = runtime.navigation.take_launcher_accepted_root() {
            root_path = root;
        }
        // C-l repaints the whole runtime.frame.display.requested only in a document or source view;
        // in a minibuffer or picker it keeps its own meaning (the file
        // picker's parent directory, recentering a search).
        let minibuffer_open = !runtime.frame.input.overlay.is_none()
            || runtime.navigation.source_view.as_ref().map_or(
                runtime.navigation.app.search().is_some()
                    || runtime.navigation.app.tree_search().is_some(),
                |view| view.input_mode().is_some_and(|mode| mode != KeyMode::Tree),
            );
        let refreshes =
            matches!(input, Event::FocusGained) || refreshes_screen(&input, minibuffer_open);
        // A size that no longer matches the terminal becomes a resize event
        // here, before anything reads `runtime.frame.display.requested`; the input is replayed next
        // (the read above always leaves `runtime.frame.input.deferred_event` empty), and a
        // replayed C-l refreshes the tmux clients then.
        let checks_size = winch.take() || refreshes;
        let (resized, replay) =
            resize_on_size_change(input, checks_size, runtime.frame.display.surface, || {
                output.size()
            });
        input = resized;
        if replay.is_some() {
            runtime.frame.input.deferred_event = replay;
        } else if refreshes {
            refresh_tmux_clients();
        }
        let focus_gained = matches!(input, Event::FocusGained);
        let manual_refresh = refreshes_screen(&input, minibuffer_open);
        if matches!(input, Event::Key(_) | Event::Mouse(_) | Event::Resize(..)) {
            let now = Instant::now();
            if runtime
                .navigation
                .pace
                .input(now, frame_interval(runtime.frame.display.surface.width))
            {
                // The first input after a pause draws at once, even right
                // after a background frame; only later inputs are paced.
                runtime.frame.display.last_frame = None;
            }
        }
        // The frame takes the terminal's size; the selected window's view
        // takes its own allocation, so every resize path below fits it.
        if let Event::Resize(width, height) = input {
            let size = runtime.lay_out_windows(ScreenSize {
                width: width as usize,
                height: height as usize,
            });
            input = Event::Resize(size.width as u16, size.height as u16);
        }
        if matches!(input, Event::Resize(..)) || focus_gained || manual_refresh {
            runtime.frame.display.presenter.invalidate();
            runtime.frame.display.canvas.positions.failed();
            runtime.frame.display.redraw = true;
        }
        if !matches!(input, Event::Key(_)) {
            if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
                let action = match &input {
                    Event::Paste(text) => menu.command_text(ViewCommand::EntrySelfInsert, text),
                    Event::Mouse(mouse) => {
                        if matches!(
                            mouse.kind,
                            MouseEventKind::Down(_)
                                | MouseEventKind::ScrollUp
                                | MouseEventKind::ScrollDown
                        ) {
                            menu.revoke_validation();
                        }
                        if let Some(identity) = runtime
                            .navigation
                            .displayed_identity
                            .as_ref()
                            .and_then(|identity| identity.runtime())
                        {
                            entry_pointer::dispatch_window(
                                runtime.navigation.major_mode(),
                                menu.entries_mut(),
                                &mut runtime.frame.input.keymap,
                                runtime.frame.display.presented,
                                identity,
                                runtime.frame.display.presenter.presented_serial(),
                                *mouse,
                            );
                        }
                        zoxide::Action::Keep
                    }
                    _ => zoxide::Action::Keep,
                };
                finish_zoxide_menu(menu, action, &mut runtime, &mut pending_entries);
                runtime.frame.display.redraw = true;
                continue;
            }
        }
        let cursor_replay = matches!(input, Event::Key(key) if key.code == KeyCode::Null)
            && runtime
                .frame
                .input
                .pending_cursor
                .as_ref()
                .is_some_and(|pending| {
                    runtime.frame.input.deferred_command == Some(pending.command)
                });
        let launcher_opening = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .is_some_and(|entries| entries.launcher_invocation() && entries.opening_pending());
        if launcher_opening {
            let bury = match &input {
                Event::Key(key) if key.kind != KeyEventKind::Release => runtime
                    .frame
                    .input
                    .keymap
                    .command_in(keymap::Scope::Minor(keymap::Mode::EntrySearch), *key)
                    .is_some_and(|command| {
                        matches!(command, ViewCommand::BuryBuffer | ViewCommand::KillBuffer)
                    }),
                _ => false,
            };
            if bury {
                return Ok(crate::pick::Outcome::Cancelled);
            }
            match typeahead_input(&input) {
                TypeaheadInput::Quit | TypeaheadInput::Queue => {
                    if runtime.frame.input.typeahead.len() < MAX_TYPEAHEAD {
                        runtime.frame.input.typeahead.push_back(input);
                    }
                }
                TypeaheadInput::Resize(width, height) => {
                    runtime
                        .navigation
                        .app
                        .record_resize(width as usize, height as usize);
                    runtime.frame.display.redraw = true;
                }
                TypeaheadInput::Ignore => {}
            }
            continue;
        }
        let selection_pending = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .is_some_and(entry_view::EntryWindow::selection_pending);
        let cancel_selection = selection_pending
            && matches!(&input,
            Event::Key(key) if key.kind != KeyEventKind::Release
                && runtime.frame.input.keymap.command_in(
                    keymap::Scope::Minor(keymap::Mode::EntrySearch), *key
                ) == Some(ViewCommand::BuryBuffer));
        if cancel_selection {
            if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                entries.cancel_selection_input();
            }
            runtime.frame.input.typeahead.clear();
        }
        if selection_pending && !cancel_selection
            || runtime.frame.display.initial_resource.pending()
            || pending_initial_source.is_some()
            || runtime.navigation.stage_wait.is_some()
            || runtime.frame.input.window_wait.is_some()
            || runtime.frame.input.pending_cursor.is_some() && !cursor_replay
            || companion_view(&mut runtime.navigation)
                .companion()
                .is_some_and(|tree| tree.accepting)
        {
            match typeahead_input(&input) {
                TypeaheadInput::Quit
                    if pending_initial_source.is_some()
                        || runtime.frame.display.initial_resource.pending() =>
                {
                    return Ok(crate::pick::Outcome::Cancelled);
                }
                TypeaheadInput::Quit | TypeaheadInput::Queue => {
                    if runtime.frame.input.typeahead.len() < MAX_TYPEAHEAD {
                        runtime.frame.input.typeahead.push_back(input);
                    }
                }
                TypeaheadInput::Resize(width, height) => {
                    runtime
                        .navigation
                        .app
                        .record_resize(width as usize, height as usize);
                    runtime.frame.display.redraw = true;
                }
                TypeaheadInput::Ignore => {}
            }
            continue;
        }
        // Queued terminal input is routed once, after startup waits, through
        // the geometry of the completed frame. All handlers below read local
        // coordinates; the frame's menus retain their own target and origin.
        let mouse_target = if let Event::Mouse(mouse) = input {
            runtime.pointer_at(mouse);
            if runtime.divider_input(mouse) {
                continue;
            }
            // A press in another window selects it, then lands there once
            // the frame showing it selected is presented.
            if (pending_source_open.is_some() || pending_visit.is_some())
                && !runtime.frame.input.overlay.is_menu()
                && runtime.presses_other_window(mouse)
            {
                runtime.frame.input.window_wait = Some(frame_state::WindowWait::Press(input));
                continue;
            }
            match runtime.other_window_input(mouse) {
                frame_state::OtherWindowInput::Consumed => continue,
                frame_state::OtherWindowInput::Selected => {
                    runtime.frame.display.redraw = true;
                    continue;
                }
                frame_state::OtherWindowInput::NotOther => {}
            }
            let Some(routed) = runtime.frame.display.presented.route_mouse(mouse) else {
                if mouse.kind == MouseEventKind::Moved && !runtime.frame.input.overlay.is_menu() {
                    runtime.pointer_left();
                }
                continue;
            };
            debug_assert!(runtime
                .frame
                .selection
                .owns(runtime.frame.display.presented));
            let has_preview = runtime.frame.input.overlay.preview_mut().is_some()
                || (runtime.frame.input.overlay.is_none()
                    && runtime.navigation.app.entries.is_some());
            let preview_command = has_preview
                .then(|| {
                    runtime.frame.input.keymap.mouse_command_for(
                        runtime.navigation.major_mode(),
                        &[keymap::Mode::Minibuffer],
                        keymap::PointerArea::PreviewContent,
                        mouse,
                    )
                })
                .flatten();
            if let Some(command) = preview_command {
                let serial = runtime.frame.display.presenter.presented_serial();
                if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                    // The preview itself validates its committed body allocation.
                    let in_body = runtime.frame.display.presented.rects.body;
                    if mouse.column as usize >= in_body.x
                        && (mouse.column as usize) < in_body.x.saturating_add(in_body.width)
                        && mouse.row as usize >= in_body.y
                        && (mouse.row as usize) < in_body.y.saturating_add(in_body.height)
                    {
                        if let Some(mark) = preview.pointer(
                            &mut runtime.navigation,
                            command,
                            mouse.row as usize,
                            mouse.column as usize,
                            serial,
                        )? {
                            preview.accept_point(&mut runtime.navigation, &mark);
                            runtime.frame.input.overlay = Overlay::None;
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                } else if runtime.frame.input.overlay.is_none() {
                    if let Some(mut entries) = runtime.navigation.app.entries.take() {
                        if entries.preview_contains(
                            runtime.frame.display.presented,
                            mouse.row as usize,
                            mouse.column as usize,
                        ) {
                            if command == ViewCommand::PreviewOpenPoint
                                && runtime.navigation.primary.pick_invocation.is_some()
                            {
                                entries.preview_pick_click(
                                    &mut runtime.navigation,
                                    mouse.row as usize,
                                    mouse.column as usize,
                                    serial,
                                )?;
                                runtime.navigation.app.entries = Some(entries);
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                            let opened = entries.preview_pointer(
                                &mut runtime.navigation,
                                command,
                                mouse.row as usize,
                                mouse.column as usize,
                                serial,
                                (
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                ),
                            )?;
                            runtime.navigation.app.entries = Some(entries);
                            if let Some((key, buffer)) = opened {
                                runtime.navigation.accept_picked(key, buffer);
                            }
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        runtime.navigation.app.entries = Some(entries);
                    }
                }
            }
            if runtime.frame.input.overlay.is_none()
                && runtime.navigation.source_view.is_none()
                && runtime.navigation.app.entries.is_some()
            {
                runtime.activate_key_modes();
                runtime.frame.display.redraw |= entry_pointer::dispatch(
                    &mut runtime.navigation,
                    &mut runtime.frame.input.keymap,
                    runtime.frame.display.presented,
                    runtime.frame.display.presenter.presented_serial(),
                    mouse,
                );
                continue;
            }
            runtime.overlay_motion(routed);
            if matches!(routed.target, window::MouseTarget::Window(_))
                && runtime
                    .frame
                    .display
                    .presented
                    .body_input(routed.target)
                    .is_some_and(|body| body.contains(mouse.column as usize, mouse.row as usize))
                && runtime.navigation.app.viewport_preview.is_none()
                && !runtime.frame.display.presented.tree
                && !runtime.frame.input.overlay.is_menu()
            {
                if let Some(witness) = runtime
                    .navigation
                    .position_witness(runtime.frame.display.presented)
                {
                    if !runtime.frame.display.canvas.positions.current(&witness) {
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                }
            }
            if matches!(routed.target, window::MouseTarget::Companion(_))
                && !runtime.frame.input.overlay.is_menu()
            {
                if let Some(binding) = window::inactive_companion_mouse_in(
                    companion_view(&mut runtime.navigation),
                    routed.event,
                    runtime.frame.display.presented.body_input(routed.target),
                ) {
                    let target = if binding.command == ViewCommand::ToggleTree {
                        routed.target
                    } else {
                        window::MouseTarget::Window(runtime.frame.display.presented.window)
                    };
                    select_input_window(
                        &mut runtime.frame.selection,
                        target,
                        &mut runtime.frame.input.keymap,
                        &mut runtime.frame.input.which_key_due,
                        &mut runtime.frame.input.which_key_visible,
                    );
                    window::run_companion_mouse(companion_view(&mut runtime.navigation), binding);
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            if matches!(mouse.kind, MouseEventKind::Down(_))
                && !runtime.frame.input.overlay.is_menu()
            {
                runtime.frame.display.redraw |= select_input_window(
                    &mut runtime.frame.selection,
                    routed.target,
                    &mut runtime.frame.input.keymap,
                    &mut runtime.frame.input.which_key_due,
                    &mut runtime.frame.input.which_key_visible,
                );
            }
            let local = routed.event;
            if matches!(routed.target, window::MouseTarget::Frame(_))
                && mouse.kind == MouseEventKind::Moved
                && !runtime.frame.input.overlay.is_menu()
            {
                runtime.pointer_left();
            }
            if wheel_direction(mouse.kind).is_some() {
                let target = match routed.target {
                    window::MouseTarget::Frame(_) => None,
                    target => Some(target),
                };
                if runtime.frame.input.wheel_window != target {
                    runtime.frame.input.wheel_ramp = WheelRamp::default();
                    runtime.frame.input.wheel_window = target;
                }
            }
            if !runtime.frame.input.overlay.is_menu() && routed.target.focus().is_some() {
                let tree = matches!(routed.target, window::MouseTarget::Companion(_));
                if matches!(mouse.kind, MouseEventKind::Down(_)) {
                    window::focus_companion(companion_view(&mut runtime.navigation), tree, false);
                }
                runtime.frame.display.redraw |=
                    companion_view(&mut runtime.navigation).pointer_window(Some(tree));
            }
            input = Event::Mouse(local);
            Some(routed.target)
        } else {
            None
        };
        // An input of another kind ends a page or wheel run (and the
        // wheel's tail); arrow, page and wheel input are scroll motions.
        let motion = ScrollBurst::from_event(&input).map_or(
            if matches!(input, Event::Resize(..)) {
                Motion::Resize
            } else {
                Motion::Other
            },
            ScrollBurst::motion,
        );
        runtime.navigation.pace.motion(motion, Instant::now());
        let pending_redraw = runtime.frame.display.redraw;
        if runtime
            .frame
            .echo
            .notice
            .as_ref()
            .is_some_and(|(_, until)| until.is_some())
            && clears_echo(&input)
        {
            runtime.frame.echo.notice = None;
        }
        if pending_source_open.is_some() && cancels_pending_open(&input) {
            let cancelled = pending_source_open.take().unwrap().cancelled_status();
            runtime.frame.echo.notice =
                Some((cancelled, Some(Instant::now() + Duration::from_secs(2))));
            runtime.frame.display.redraw = true;
            continue;
        }
        // A step still being prepared when `[` or `]` arrives: the next step
        // continues from it, so held or repeated keys walk on.
        let mut cancelled_step = None;
        let mut cancelled_mode_toggle = false;
        if pending_visit.is_some() && matches!(input, Event::Key(_) | Event::Mouse(_)) {
            let PendingVisit { saved, route, .. } = pending_visit.take().unwrap();
            if route == Return::Step {
                cancelled_step = Some((saved.path.clone(), saved.revision.clone()));
            }
            cancelled_mode_toggle = route == Return::ModeToggle;
            runtime.navigation.restore_return(saved, route);
        }
        if let Overlay::FileInfo(info) = &mut runtime.frame.input.overlay {
            match info.handle(&input) {
                FileInfoAction::Keep => {}
                FileInfoAction::Skin(skin) => {
                    runtime.frame.echo.notice = Some((
                        format!("File info skin: {skin}"),
                        Some(Instant::now() + Duration::from_secs(2)),
                    ));
                }
                FileInfoAction::Close => runtime.frame.input.overlay = Overlay::None,
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Overlay::Confirm(confirmation) = &runtime.frame.input.overlay {
            // The confirmation window takes every input before any other
            // handler, keys through its mode's map; only a resize or a
            // focus change goes on as usual.
            let response = confirmation.respond(&input, |key| {
                runtime.frame.input.keymap.set_modes(
                    runtime.navigation.major_mode(),
                    &with_buffer_minor_modes(
                        active_minor_modes(
                            &runtime.frame.selection,
                            &runtime.frame.input.overlay,
                            |window| {
                                (window == runtime.frame.selection.selected())
                                    .then(|| window_minor_mode(&runtime.navigation))
                                    .flatten()
                            },
                        ),
                        survey::active(&runtime.navigation),
                        runtime.navigation.primary.selection_session.is_some(),
                    ),
                    &[],
                );
                match runtime.frame.input.keymap.feed(key) {
                    KeyResolution::Command(command) => Some(command),
                    _ => None,
                }
            });
            match response {
                ConfirmResponse::Answer(answer) => {
                    if let Some(confirmation) = runtime.frame.input.overlay.take_confirmation() {
                        settle_confirmation(
                            &mut runtime.navigation,
                            &mut runtime.messages,
                            confirmation,
                            answer,
                        );
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                ConfirmResponse::Keep => continue,
                ConfirmResponse::PassThrough => {}
            }
        }
        if clears_buffer_echo(&input) {
            // The message reported the previous command; the log keeps it.
            set_echo(
                &mut runtime.navigation.app,
                runtime.navigation.source_view.as_mut(),
                None,
            );
        }
        if let Event::Mouse(mouse) = input {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && mouse_target == Some(runtime.frame.display.presented.leaf_target())
                && !runtime.frame.input.overlay.is_menu()
            {
                let modeline_row = runtime.frame.display.presented.rects.modeline.y
                    - runtime.frame.display.presented.rects.total.y;
                let hit = runtime.navigation.source_view.as_ref().map_or_else(
                    || {
                        modeline_filename_hit(
                            &runtime.navigation.app,
                            runtime.frame.display.presented.rects.modeline.width,
                            mouse.row as usize,
                            mouse.column as usize,
                            modeline_row,
                        )
                    },
                    |view| {
                        modeline_filename_hit(
                            view,
                            runtime.frame.display.presented.rects.modeline.width,
                            mouse.row as usize,
                            mouse.column as usize,
                            modeline_row,
                        )
                    },
                );
                if hit {
                    if let Some(opened) = command_overlay(
                        ViewCommand::OpenProjectFile,
                        &mut runtime.navigation,
                        &root_path,
                        &recent_files,
                        runtime.frame.display.requested.height,
                    ) {
                        runtime.frame.input.overlay = opened;
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
        }
        runtime.activate_key_modes();
        let mut picker_command = None;
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release {
                if from_deferred && runtime.frame.input.deferred_command.is_some() {
                    if let Some(service) = &mut runtime.frontend {
                        service.dispatched();
                    }
                }
                let mut resolution = runtime.frame.input.resolve_key(key, from_deferred);
                if runtime.navigation.primary.pick_invocation.is_some() {
                    if let KeyResolution::Command(command) = resolution {
                        if !command.standalone_pick_allowed() {
                            runtime
                                .navigation
                                .echo("This command is unavailable during picking".to_owned());
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        resolution = match command {
                            ViewCommand::PickerAccept => {
                                KeyResolution::Command(ViewCommand::MenuAccept)
                            }
                            ViewCommand::PickerCancel => {
                                KeyResolution::Command(ViewCommand::BuryBuffer)
                            }
                            _ => resolution,
                        };
                    }
                }
                runtime.frame.input.which_key_visible = false;
                runtime.frame.input.which_key_due = matches!(resolution, KeyResolution::Prefix)
                    .then(|| Instant::now() + WHICH_KEY_DELAY);
                if resolution == KeyResolution::Command(ViewCommand::ZoxideJump) {
                    if !matches!(
                        &runtime.frame.input.overlay,
                        Overlay::None | Overlay::Zoxide(_)
                    ) && !matches!(&runtime.frame.input.overlay, Overlay::FilePicker(picker) if picker.is_project_files())
                    {
                        runtime.navigation.echo(
                            "Close the current menu before jumping to a directory".to_owned(),
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    runtime.cancel_entry_acceptance();
                    let previous = if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide()
                    {
                        menu.previous.take()
                    } else {
                        runtime.frame.input.overlay.take_file_picker()
                    };
                    let cwd = previous
                        .as_ref()
                        .map(|picker| picker.root().to_owned())
                        .or_else(|| {
                            runtime
                                .navigation
                                .app
                                .entries
                                .as_ref()
                                .map(|entries| entries.root().to_owned())
                        })
                        .unwrap_or_else(|| PathBuf::from("."));
                    runtime.frame.input.overlay = Overlay::Zoxide(Box::new(zoxide::Menu::new(
                        cwd,
                        runtime.navigation.key(),
                        runtime.navigation.selected_window_ref(),
                        previous,
                        runtime.frame.display.surface,
                    )));
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
                    let action = match resolution {
                        KeyResolution::Command(command) => menu.command(command, key),
                        _ => zoxide::Action::Keep,
                    };
                    finish_zoxide_menu(menu, action, &mut runtime, &mut pending_entries);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if runtime.frame.input.overlay.is_none() {
                    if let KeyResolution::Command(command) = resolution {
                        if runtime
                            .navigation
                            .app
                            .entries
                            .as_ref()
                            .is_some_and(entry_view::EntryWindow::launcher_invocation)
                            && matches!(
                                command,
                                ViewCommand::BuryBuffer
                                    | ViewCommand::KillBuffer
                                    | ViewCommand::Quit
                            )
                        {
                            return Ok(crate::pick::Outcome::Cancelled);
                        }
                        if matches!(
                            command,
                            ViewCommand::MenuCancel
                                | ViewCommand::BuryBuffer
                                | ViewCommand::KillBuffer
                        ) {
                            pending_entries = None;
                        }
                        if runtime.navigation.app.entries.is_some()
                            && matches!(command, ViewCommand::BuryBuffer | ViewCommand::KillBuffer)
                        {
                            runtime.frame.input.cancel_deferred(ViewCommand::MenuAccept);
                        }
                        if command == ViewCommand::MenuAccept
                            && runtime
                                .navigation
                                .primary
                                .pick_invocation
                                .as_ref()
                                .is_some_and(|invocation| {
                                    runtime
                                        .navigation
                                        .app
                                        .entries
                                        .as_ref()
                                        .is_some_and(|entries| {
                                            invocation.handles_enter(
                                                entries,
                                                runtime
                                                    .navigation
                                                    .primary
                                                    .selection_session
                                                    .as_ref(),
                                            )
                                        })
                                })
                        {
                            if let Some(outcome) = pick_invocation::request(&mut runtime.navigation)
                            {
                                return Ok(outcome);
                            }
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        if command == ViewCommand::PickerMode
                            && runtime.navigation.primary.pick_invocation.is_some()
                        {
                            runtime.navigation.echo(
                                "Collection policy belongs to this picker invocation".to_owned(),
                            );
                            continue;
                        }
                        if command == ViewCommand::PickerMode {
                            runtime.navigation.toggle_selection();
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                            if entries.selection_command(
                                command,
                                runtime.navigation.primary.selection_session.as_mut(),
                            ) {
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                        }
                        let action = runtime
                            .navigation
                            .app
                            .entries
                            .as_mut()
                            .map(|entries| entries.command(command, key))
                            .unwrap_or(entry_view::Action::Pass);
                        let enter_directory =
                            matches!(action, entry_view::Action::EnterDirectory(_));
                        match action {
                            entry_view::Action::Pass => {}
                            entry_view::Action::Handled => {
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                            entry_view::Action::Root(root)
                            | entry_view::Action::EnterDirectory(root) => {
                                runtime.cancel_entry_acceptance();
                                let root_policy = runtime
                                    .navigation
                                    .app
                                    .entries
                                    .as_ref()
                                    .and_then(|entries| entries.root_policy().cloned());
                                let open = if enter_directory {
                                    entry_view::Opening::enter_directory
                                } else {
                                    entry_view::Opening::reroot
                                };
                                pending_entries = open(
                                    &runtime.navigation,
                                    runtime.navigation.major_mode(),
                                    root,
                                    root_policy,
                                    runtime.frame.display.requested,
                                );
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                            entry_view::Action::RetryLauncher(launch, policy) => {
                                runtime.cancel_entry_acceptance();
                                pending_entries = launch.retry(
                                    &mut runtime.navigation,
                                    policy,
                                    runtime.frame.display.requested,
                                );
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                            entry_view::Action::ToggleRoot => {
                                runtime.cancel_entry_acceptance();
                                match entry_view::Opening::toggle_root(
                                    &runtime.navigation,
                                    pending_entries.as_ref(),
                                    runtime.frame.display.requested,
                                ) {
                                    Ok(Some(opening)) => pending_entries = Some(opening),
                                    Ok(None) => {}
                                    Err(message) => runtime.navigation.echo(message.to_owned()),
                                }
                                runtime.frame.display.redraw = true;
                                continue;
                            }
                        }
                    }
                }
                match resolution {
                    KeyResolution::Prefix | KeyResolution::Undefined => {
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Quit) => {
                        return Ok(crate::pick::Outcome::Cancelled)
                    }
                    KeyResolution::Command(command) if command.is_window_command() => {
                        if pending_source_open.is_some() || pending_visit.is_some() {
                            // The open lands in the window that asked for it.
                            runtime.frame.input.window_wait =
                                Some(frame_state::WindowWait::Command(command));
                        } else if runtime.navigation.staging() {
                            // The window's stage lands first; later input waits.
                            runtime.navigation.stage_wait = Some(command);
                        } else if runtime.run_window_command(command)
                            == frame_state::WindowChange::Refit
                        {
                            runtime.frame.input.deferred_event =
                                Some(runtime.frame.display.refit_event());
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::OpenProjectFile
                        | ViewCommand::OpenMarkedBuffer
                        | ViewCommand::FileInfo
                        | ViewCommand::LoadTheme
                        | ViewCommand::EnableTheme
                        | ViewCommand::DisableTheme),
                    ) => {
                        if let Some(opened) = command_overlay(
                            command,
                            &mut runtime.navigation,
                            &root_path,
                            &recent_files,
                            runtime.frame.display.requested.height,
                        ) {
                            runtime.frame.input.overlay = opened;
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::SetMajorMode(mode)) => {
                        if mode.entries().is_some() {
                            runtime.cancel_entry_acceptance();
                        }
                        run_major_mode_command(
                            &mut runtime.navigation,
                            mode,
                            runtime.frame.display.requested,
                            &mut pending_entries,
                            &mut pending_visit,
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::ToggleFundamentalMode) => {
                        if !cancelled_mode_toggle {
                            let visit = runtime.navigation.toggle_fundamental_mode(
                                runtime.frame.display.requested.width,
                                runtime.frame.display.requested.height,
                            );
                            runtime.navigation.settle(
                                visit,
                                Return::ModeToggle,
                                &mut pending_visit,
                            );
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Execute) => {
                        if !runtime.frame.input.overlay.is_none() {
                            runtime
                                .navigation
                                .echo("Close the current prompt before M-x".to_owned());
                            runtime.frame.display.redraw = true;
                            continue;
                        }
                        let palette = CommandPalette::for_context(
                            &runtime.frame.input.keymap,
                            &command_context(&runtime),
                        );
                        palette.adjust_viewport(
                            &mut runtime.navigation.app,
                            &mut runtime.navigation.source_view,
                            runtime.frame.display.requested.height,
                        );
                        runtime.frame.input.overlay = Overlay::CommandPalette(palette);
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.is_survey() => {
                        survey::dispatch(
                            &mut runtime.navigation,
                            &mut runtime.frame.input.overlay,
                            command,
                            runtime.frame.display.requested,
                            &mut pending_visit,
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::OrgLinkPreviewMode) => {
                        runtime.navigation.app.toggle_link_preview();
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::OrgEnter) => {
                        if let Some(job) = run_org_enter(
                            &mut runtime.navigation,
                            source,
                            &mut runtime.messages,
                            &mut runtime.frame.input.overlay,
                            runtime.frame.display.requested,
                        ) {
                            runtime.frame.echo.notice = None;
                            pending_source_open = Some(job);
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.companion_action() => {
                        run_companion_command(
                            &mut runtime.navigation,
                            source,
                            target.as_ref(),
                            command,
                            runtime.frame.display.requested,
                        )?;
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    // A fold, drawer or narrowing command, which waits while
                    // the document stages; one the window's key handler
                    // carries out (`RET`, `d`) goes on as its key otherwise.
                    KeyResolution::Command(
                        command @ (ViewCommand::ForwardChar
                        | ViewCommand::BackwardChar
                        | ViewCommand::BeginningOfLine
                        | ViewCommand::EndOfLine
                        | ViewCommand::ForwardWord
                        | ViewCommand::BackwardWord
                        | ViewCommand::LineDown
                        | ViewCommand::LineUp),
                    ) => {
                        cursor_dispatch::run(&mut runtime, command, Some(key));
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command)
                        if command.changes_visibility()
                            && (command != ViewCommand::PopMark
                                || !matches!(
                                    runtime.frame.input.overlay,
                                    Overlay::MarkPicker(_)
                                ))
                            && (runtime.navigation.staging()
                                || !command.passes_key_through()
                                || command == ViewCommand::PopMark
                                    && pop_mark_unfolds_fold(
                                        &runtime.navigation.app,
                                        runtime.navigation.fold_return.as_ref(),
                                    )
                                || command.folds_contents()
                                    && companion_view(&mut runtime.navigation).tree_focused()) =>
                    {
                        if let Some(key) = run_visibility_command(
                            &mut runtime.navigation,
                            source,
                            target.as_ref(),
                            command,
                            runtime.frame.display.requested,
                        ) {
                            runtime.frame.input.deferred_event = Some(key);
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.changes_heading_display() => {
                        run_heading_display_command(&mut runtime.navigation, command);
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.changes_fill_column() => {
                        fill_column::dispatch(
                            &mut runtime.navigation,
                            &mut runtime.frame.input.overlay,
                            command,
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::ShowFileMarks) => {
                        // `g m`: the mark picker over this buffer's marks;
                        // `r` opens it over the global ring.
                        match open_mark_picker(
                            &mut runtime.navigation,
                            source,
                            runtime.frame.display.requested.height,
                            MarkRing::Buffer,
                        ) {
                            Ok(picker) => {
                                runtime.frame.input.overlay = Overlay::MarkPicker(Box::new(picker))
                            }
                            Err(message) => runtime.navigation.echo(message),
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::FindDefinition) => {
                        if let Some(view) = &mut runtime.navigation.source_view {
                            let picker = XrefPicker::new(view);
                            view.set_external_picker_rows(Some(
                                picker.rows(runtime.frame.display.requested.height),
                            ));
                            runtime.frame.input.overlay = Overlay::Xref(picker);
                        } else {
                            runtime.navigation.app.echo_message =
                                Some("Definition search needs a source buffer".to_owned().into());
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::FindFileParentDirectory
                        | ViewCommand::FindFileChildDirectory(_)
                        | ViewCommand::FindFileAnchorDirectory
                        | ViewCommand::FindFileToggleRoot
                        | ViewCommand::FindFileToggleHidden
                        | ViewCommand::FindFilePreviousRoot
                        | ViewCommand::FindFileNextRoot),
                    ) => picker_command = Some(command),
                    KeyResolution::Command(ViewCommand::EditInEditor) => {
                        let mut location = file_location(
                            &runtime.navigation.app,
                            runtime.navigation.source_view.as_ref(),
                            &runtime.navigation.current_path,
                            runtime.navigation.current_revision.as_deref(),
                        );
                        let editor_origin = runtime.navigation.app.editor_origin();
                        let source_resource = runtime
                            .navigation
                            .source_view
                            .as_ref()
                            .map(|view| view.resource.clone());
                        if let Some(origin) = source_resource
                            .as_ref()
                            .and_then(|resource| resource.origin.as_ref())
                        {
                            location.path = origin.path.clone();
                        }

                        if runtime.navigation.source_view.is_none() {
                            if let Some(origin) = &editor_origin {
                                location.path = origin.source.path.clone();
                                location.revision = origin.source.resource.revision.clone();
                                let (line, column) = origin.line_column();
                                location.mark.source_line = line;
                                location.mark.source_column = column;
                            }
                        }
                        let (line, column) = runtime.navigation.source_view.as_ref().map_or_else(
                            || {
                                if editor_origin.is_some() {
                                    (location.mark.source_line, location.mark.source_column)
                                } else {
                                    runtime
                                        .navigation
                                        .app
                                        .editor_position(location.mark.source_line)
                                }
                            },
                            |view| (location.mark.source_line, view.editor_column()),
                        );
                        let launch = if (runtime.navigation.source_view.is_none()
                            && editor_origin.is_none())
                            || source_resource
                                .as_ref()
                                .is_some_and(|resource| !resource.has_physical_origin())
                        {
                            Err(io::Error::new(
                                io::ErrorKind::NotFound,
                                "This row has no source file position",
                            ))
                        } else if crate::paths::is_stdin_buffer(&location.path) {
                            Err(io::Error::new(
                                io::ErrorKind::NotFound,
                                "standard input has no file to edit",
                            ))
                        } else if location.path.is_file() {
                            external::editor_launch(
                                |name| std::env::var(name).ok(),
                                &location.path,
                                line,
                                column,
                            )
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::NotFound,
                                "file is not available locally",
                            ))
                        };
                        let status = match launch.and_then(|launch| {
                            let terminal = launch.terminal;
                            let result = external::run_editor(launch, output);
                            if terminal {
                                resume_screen(
                                    &mut runtime.frame.display.presenter,
                                    runtime.frame.display.surface,
                                    &mut runtime.frame.input.deferred_event,
                                    output,
                                );
                            }
                            result
                        }) {
                            Ok(()) => "Opened in editor".to_owned(),
                            Err(error) => format!("Editor open failed: {error}"),
                        };
                        set_echo(
                            &mut runtime.navigation.app,
                            runtime.navigation.source_view.as_mut(),
                            Some(status),
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Suspend) => {
                        let stopped =
                            external::with_terminal_released(&mut output, external::stop_self)
                                .and_then(|stopped| stopped);
                        resume_screen(
                            &mut runtime.frame.display.presenter,
                            runtime.frame.display.surface,
                            &mut runtime.frame.input.deferred_event,
                            output,
                        );
                        if let Err(error) = stopped {
                            set_echo(
                                &mut runtime.navigation.app,
                                runtime.navigation.source_view.as_mut(),
                                Some(format!("Suspend failed: {error}")),
                            );
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::StoreLink) => {
                        let nav = &runtime.navigation;
                        let place = nav
                            .source_view
                            .as_ref()
                            .map_or(&nav.app as &dyn buffer::StorePoint, |view| {
                                view as &dyn buffer::StorePoint
                            });
                        match store_link::store_link(nav.major_mode(), place.point_place()) {
                            Ok((link, context)) => kill::kill_new(
                                &mut runtime.navigation,
                                &mut runtime.frame.display.presenter,
                                &mut output,
                                &link,
                                &context,
                            ),
                            Err(reason) => runtime.navigation.echo(reason.to_owned()),
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::UpdateModeContent) => {
                        let result = runtime.navigation.request_mode_update();
                        set_echo(
                            &mut runtime.navigation.app,
                            runtime.navigation.source_view.as_mut(),
                            Some(result.message().to_owned()),
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::RecenterOrReload) => {
                        if let Some(visit) = runtime.navigation.recenter_or_reload(
                            runtime.frame.display.requested.width,
                            runtime.frame.display.requested.height,
                        ) {
                            runtime
                                .navigation
                                .settle(visit, Return::Reload, &mut pending_visit);
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::ReloadBuffer) => {
                        if let Some(visit) = runtime.navigation.reload(
                            runtime.frame.display.requested.width,
                            runtime.frame.display.requested.height,
                        ) {
                            runtime
                                .navigation
                                .settle(visit, Return::Reload, &mut pending_visit);
                        } else {
                            runtime.navigation.recenter_current();
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::ShowLog | ViewCommand::Help),
                    ) => {
                        let session = session_data(
                            &runtime.messages,
                            &runtime.frame.input.keymap,
                            runtime.navigation.major_mode(),
                        );
                        runtime.navigation.open_generated(
                            Path::new(generated_path(command)),
                            &session,
                            runtime.frame.display.requested.width,
                            runtime.frame.display.requested.height,
                        );
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::KillBuffer | ViewCommand::BuryBuffer),
                    ) => {
                        if pending_visit.is_some() {
                            continue;
                        }
                        // In a split, `q` on a window's last buffer deletes
                        // the window, as `quit-window` does.
                        if command == ViewCommand::KillBuffer
                            && runtime.frame.selection.windows().len() > 1
                            && !runtime.navigation.has_kill_replacement()
                        {
                            if runtime.quit_window() == frame_state::WindowChange::Refit {
                                runtime.frame.input.deferred_event =
                                    Some(runtime.frame.display.refit_event());
                            }
                            continue;
                        }
                        let visit = if command == ViewCommand::KillBuffer {
                            runtime
                                .navigation
                                .kill_buffer(
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                )
                                .map(|visit| (visit, Return::Kill))
                        } else {
                            runtime
                                .navigation
                                .bury_buffer(
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                )
                                .map(|visit| (visit, Return::History))
                                .or_else(|| {
                                    let session = session_data(
                                        &runtime.messages,
                                        &runtime.frame.input.keymap,
                                        runtime.navigation.major_mode(),
                                    );
                                    runtime
                                        .navigation
                                        .step_buffer(
                                            true,
                                            None,
                                            &session,
                                            runtime.frame.display.requested.width,
                                            runtime.frame.display.requested.height,
                                        )
                                        .map(|visit| (visit, Return::Step))
                                })
                        };
                        let Some((visit, route)) = visit else {
                            if command == ViewCommand::KillBuffer {
                                return Ok(crate::pick::Outcome::Cancelled);
                            }
                            runtime.frame.display.redraw = true;
                            continue;
                        };
                        pending_source_open = None;
                        runtime.navigation.settle(visit, route, &mut pending_visit);
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::PreviousBuffer | ViewCommand::NextBuffer),
                    ) => {
                        let session = session_data(
                            &runtime.messages,
                            &runtime.frame.input.keymap,
                            runtime.navigation.major_mode(),
                        );
                        if let Some(visit) = runtime.navigation.step_buffer(
                            command == ViewCommand::PreviousBuffer,
                            cancelled_step.as_ref(),
                            &session,
                            runtime.frame.display.requested.width,
                            runtime.frame.display.requested.height,
                        ) {
                            // A return supersedes a link still opening.
                            pending_source_open = None;
                            runtime
                                .navigation
                                .settle(visit, Return::Step, &mut pending_visit);
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command @ (ViewCommand::Start | ViewCommand::End)) => {
                        let start = command == ViewCommand::Start;
                        if runtime.navigation.source_view.is_none() {
                            runtime.navigation.app.viewport_preview = None;
                            runtime.navigation.app.pending_view = None;
                        }
                        input = Event::Key(KeyEvent::new(
                            if runtime.navigation.source_view.is_some() {
                                KeyCode::Char(if start { 'g' } else { 'G' })
                            } else if start {
                                KeyCode::Home
                            } else {
                                KeyCode::End
                            },
                            KeyModifiers::NONE,
                        ));
                    }
                    KeyResolution::Command(command) => {
                        if !command.passes_key_through() {
                            if let Some(event) = palette_event(command) {
                                input = event;
                            }
                        }
                    }
                    KeyResolution::Unbound => {}
                }
            }
        }
        if !runtime.frame.input.overlay.is_menu() && runtime.frame.input.deferred_event.is_none() {
            if let Some(burst) = ScrollBurst::from_event(&input) {
                let body = runtime.navigation.source_view.as_ref().map_or_else(
                    || {
                        !runtime.navigation.app.tree_only()
                            && runtime.navigation.app.search().is_none()
                            && runtime.navigation.app.tree_search().is_none()
                            && runtime.navigation.app.viewport_preview.is_none()
                            && match burst {
                                ScrollBurst::Wheel(_, row) => mouse_target
                                    .and_then(|target| {
                                        runtime.frame.display.presented.body_input(target)
                                    })
                                    .is_some_and(|body| {
                                        body.contains(
                                            match input {
                                                Event::Mouse(mouse) => mouse.column as usize,
                                                _ => 0,
                                            },
                                            row as usize,
                                        )
                                    }),
                                _ => runtime.navigation.app.viewport_height() > 0,
                            }
                    },
                    |view| {
                        let (_, _, body_start, viewport) = view.panel_geometry();
                        view.input_mode().is_none()
                            && match burst {
                                ScrollBurst::Wheel(_, row) => mouse_target
                                    .and_then(|target| {
                                        runtime.frame.display.presented.body_input(target)
                                    })
                                    .is_some_and(|body| {
                                        body.contains(
                                            match input {
                                                Event::Mouse(mouse) => mouse.column as usize,
                                                _ => 0,
                                            },
                                            row as usize,
                                        )
                                    }),
                                _ => (body_start..body_start + viewport).contains(&body_start),
                            }
                    },
                );
                if body {
                    let count = collect_scroll_burst(
                        burst,
                        &mut runtime.frame.input.deferred_event,
                        runtime.frame.display.presented,
                        mouse_target,
                    )?;
                    if count > 1 {
                        // The inputs coalesced into this burst came fast.
                        runtime.navigation.pace.scrolled(Instant::now());
                    }
                    if count > 1
                        || burst.wheel_direction().is_some()
                        || matches!(burst, ScrollBurst::Page(_))
                    {
                        let page = window_motion(&mut runtime.navigation).window_rows().height;
                        let amount = match burst {
                            ScrollBurst::Wheel(direction, _) => {
                                runtime.frame.input.wheel_ramp.push(
                                    &mut runtime.navigation.pace,
                                    direction,
                                    count,
                                    Instant::now(),
                                )
                            }
                            ScrollBurst::Page(direction) => runtime.frame.input.page_ramp.push(
                                &mut runtime.navigation.pace,
                                direction,
                                count,
                                page,
                                Instant::now(),
                            ),
                            _ => burst.amount(count, page),
                        };
                        window_motion(&mut runtime.navigation).apply_scroll_burst(burst, amount);
                        window::synchronize_companion(companion_view(&mut runtime.navigation));
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                }
            }
        }
        if let Some(mut picker) = runtime.frame.input.overlay.take_xref() {
            if let Event::Resize(..) = &input {
                if let Some(view) = &mut runtime.navigation.source_view {
                    view.resize(
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    );
                    view.set_external_picker_rows(Some(
                        picker.rows(runtime.frame.display.requested.height),
                    ));
                }
            }
            match picker.handle(input, runtime.frame.display.presented) {
                XrefAction::Keep => {
                    runtime.frame.input.overlay = Overlay::Xref(picker);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                XrefAction::Cancel => {
                    if let Some(view) = &mut runtime.navigation.source_view {
                        view.set_external_picker_rows(None);
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                XrefAction::Open(candidate) => {
                    runtime.navigation.clear_echo();
                    if let Some(view) = &mut runtime.navigation.source_view {
                        view.set_external_picker_rows(None);
                    }
                    if let Some(job) = follow_xref(
                        &mut runtime.navigation,
                        &mut runtime.messages,
                        &candidate.link(),
                        runtime.frame.display.requested,
                    ) {
                        runtime.messages.push(job.opening_status());
                        runtime.frame.echo.notice = None;
                        pending_source_open = Some(job);
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
        }
        if runtime.navigation.source_view.is_some()
            && !matches!(
                runtime.frame.input.overlay,
                Overlay::MarkPicker(_)
                    | Overlay::Zoxide(_)
                    | Overlay::FilePicker(_)
                    | Overlay::CommandPalette(_)
                    | Overlay::ThemePicker(_)
            )
        {
            if let Event::Key(key) = input {
                if runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .unwrap()
                    .accepts_global_mark_keys()
                    && key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('r')
                {
                    match open_mark_picker(
                        &mut runtime.navigation,
                        source,
                        runtime.frame.display.requested.height,
                        MarkRing::Global,
                    ) {
                        Ok(picker) => {
                            runtime.frame.input.overlay = Overlay::MarkPicker(Box::new(picker))
                        }
                        Err(message) => runtime.navigation.echo(message),
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .unwrap()
                    .accepts_global_mark_keys()
                    && key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                {
                    let preserve = runtime.navigation.has_attached_current();
                    let view = runtime.navigation.source_view.as_mut().unwrap();
                    let (path, revision) = view.mark_key();
                    runtime
                        .navigation
                        .global_marks
                        .leave_source_with(view, false, preserve);
                    runtime.navigation.global_marks.discard_current_at(
                        &path,
                        revision.as_deref(),
                        view.mark(),
                    );
                    if let Some(saved) = runtime.navigation.global_marks.take() {
                        let visit = runtime.navigation.visit(
                            saved,
                            Return::MarkRing,
                            runtime.frame.display.requested.width,
                            runtime.frame.display.requested.height,
                        );
                        // A return supersedes a link still opening.
                        pending_source_open = None;
                        runtime
                            .navigation
                            .settle(visit, Return::MarkRing, &mut pending_visit);
                    }
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            if let Event::Key(key) = input {
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('t')
                    && runtime
                        .navigation
                        .source_view
                        .as_ref()
                        .is_some_and(|view| view.input_mode().is_none())
                {
                    if let Some(message) = runtime
                        .navigation
                        .source_view
                        .as_ref()
                        .and_then(SourceView::tree_unavailable_message)
                    {
                        runtime.frame.echo.pulse = Some(LinkPulse::echo(message));
                        runtime.frame.echo.notice = Some((
                            message.to_owned(),
                            Some(Instant::now() + Duration::from_secs(2)),
                        ));
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                }
            }
            let pointer_point = match &input {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    cursor_dispatch::pointer_point(
                        &runtime,
                        mouse.row as usize,
                        mouse.column as usize,
                    )
                }
                _ => None,
            };
            let (close, clicked) = {
                let view = runtime.navigation.source_view.as_mut().unwrap();
                let close = view.handle_in_with_position(
                    input,
                    mouse_target.map(|target| (runtime.frame.display.presented, target)),
                    pointer_point.clone(),
                );
                let clicked = view
                    .take_pending_link()
                    .map(|(link, external)| (view.link_path().to_owned(), link, external));
                if clicked.is_none() && !close && view.input_mode().is_none() {
                    if let Some(point) = pointer_point {
                        cursor_dispatch::install_stop(view, point);
                    }
                }
                (close, clicked)
            };
            if let Some((origin, link, external)) = clicked {
                if let Some(job) = activate_source_link(
                    &mut runtime.navigation,
                    &mut runtime.messages,
                    &mut runtime.frame.input.overlay,
                    &origin,
                    &link,
                    external,
                    runtime.frame.display.requested,
                ) {
                    runtime.messages.push(job.opening_status());
                    runtime.frame.echo.notice = None;
                    pending_source_open = Some(job);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                runtime.frame.display.redraw = true;
                continue;
            } else if close && pending_visit.is_none() {
                // The view's close key invokes the same kill operation as `q`.
                let Some(visit) = runtime.navigation.kill_buffer(
                    runtime.frame.display.requested.width,
                    runtime.frame.display.requested.height,
                ) else {
                    return Ok(crate::pick::Outcome::Cancelled);
                };
                // A return supersedes a link still opening.
                pending_source_open = None;
                runtime
                    .navigation
                    .settle(visit, Return::Kill, &mut pending_visit);
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Some(mut prompt) = runtime.frame.input.overlay.take_text_prompt() {
            if !matches!(input, Event::Key(_) | Event::Mouse(_)) {
                runtime.frame.input.overlay = Overlay::TextPrompt(prompt);
            } else {
                match prompt.handle(&input) {
                    TextPromptAction::Keep => {
                        runtime.frame.input.overlay = Overlay::TextPrompt(prompt);
                    }
                    TextPromptAction::Cancel => TextPrompt::close(
                        &mut runtime.navigation.app,
                        &mut runtime.navigation.source_view,
                    ),
                    TextPromptAction::Accept(text) => {
                        TextPrompt::close(
                            &mut runtime.navigation.app,
                            &mut runtime.navigation.source_view,
                        );
                        if prompt.purpose == text_prompt::Purpose::FillColumn {
                            fill_column::prompt_accepted(&mut runtime.navigation, &text);
                        } else {
                            survey::prompt_accepted(
                                &mut runtime.navigation,
                                prompt.purpose,
                                &text,
                                runtime.frame.display.requested,
                                &mut pending_visit,
                            );
                        }
                    }
                }
                runtime.frame.display.redraw = true;
                continue;
            }
        }
        if let Some(mut palette) = runtime.frame.input.overlay.take_command_palette() {
            let action = palette.handle(
                input,
                &mut runtime.navigation.app,
                &mut runtime.navigation.source_view,
                runtime.frame.display.requested.height,
                runtime.frame.display.presented,
            );
            if let PaletteAction::Run(command) = action {
                if !palette.accepts(command, &command_context(&runtime)) {
                    runtime
                        .navigation
                        .echo("Command is no longer available here".to_owned());
                    runtime.frame.display.redraw = true;
                    continue;
                }
            }
            match action {
                PaletteAction::Keep => {
                    runtime.frame.input.overlay = Overlay::CommandPalette(palette)
                }
                PaletteAction::Cancel => {}
                PaletteAction::Run(command @ (ViewCommand::ShowLog | ViewCommand::Help)) => {
                    let session = session_data(
                        &runtime.messages,
                        &runtime.frame.input.keymap,
                        runtime.navigation.major_mode(),
                    );
                    runtime.navigation.open_generated(
                        Path::new(generated_path(command)),
                        &session,
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    );
                }
                PaletteAction::Run(ViewCommand::UpdateModeContent) => {
                    let result = runtime.navigation.request_mode_update();
                    set_echo(
                        &mut runtime.navigation.app,
                        runtime.navigation.source_view.as_mut(),
                        Some(result.message().to_owned()),
                    );
                }
                PaletteAction::Run(ViewCommand::ReloadBuffer) => {
                    if let Some(visit) = runtime.navigation.reload(
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    ) {
                        runtime
                            .navigation
                            .settle(visit, Return::Reload, &mut pending_visit);
                    } else {
                        runtime.navigation.recenter_current();
                    }
                }
                PaletteAction::Run(ViewCommand::Recenter) => runtime.navigation.recenter_current(),
                PaletteAction::Run(ViewCommand::RecenterOrReload) => {
                    if let Some(visit) = runtime.navigation.recenter_or_reload(
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    ) {
                        runtime
                            .navigation
                            .settle(visit, Return::Reload, &mut pending_visit);
                    }
                }
                PaletteAction::Run(ViewCommand::OrgLinkPreviewMode) => {
                    runtime.navigation.app.toggle_link_preview();
                }
                PaletteAction::Run(ViewCommand::OrgEnter) => {
                    if let Some(job) = run_org_enter(
                        &mut runtime.navigation,
                        source,
                        &mut runtime.messages,
                        &mut runtime.frame.input.overlay,
                        runtime.frame.display.requested,
                    ) {
                        runtime.frame.echo.notice = None;
                        pending_source_open = Some(job);
                    }
                }
                PaletteAction::Run(
                    command @ (ViewCommand::KillBuffer
                    | ViewCommand::BuryBuffer
                    | ViewCommand::StoreLink),
                ) => {
                    runtime.frame.input.deferred_command = Some(command);
                    runtime.frame.input.deferred_event =
                        Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                }
                PaletteAction::Run(command) if command.companion_action() => {
                    if !run_companion_command(
                        &mut runtime.navigation,
                        source,
                        target.as_ref(),
                        command,
                        runtime.frame.display.requested,
                    )? {
                        runtime
                            .navigation
                            .echo("This command works only in core/tree-mode".to_owned());
                    }
                }
                PaletteAction::Run(command)
                    if runtime.navigation.app.entries.is_some()
                        && matches!(
                            command,
                            ViewCommand::LineDown
                                | ViewCommand::LineUp
                                | ViewCommand::PageDown
                                | ViewCommand::HalfPageDown
                                | ViewCommand::HalfPageUp
                                | ViewCommand::SelectionStart
                                | ViewCommand::SelectionEnd
                        ) =>
                {
                    runtime.frame.input.deferred_command = Some(command);
                    runtime.frame.input.deferred_event =
                        Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                }
                PaletteAction::Run(
                    command @ (ViewCommand::ForwardChar
                    | ViewCommand::BackwardChar
                    | ViewCommand::BeginningOfLine
                    | ViewCommand::EndOfLine
                    | ViewCommand::ForwardWord
                    | ViewCommand::BackwardWord
                    | ViewCommand::LineDown
                    | ViewCommand::LineUp),
                ) => {
                    cursor_dispatch::run(&mut runtime, command, None);
                }
                PaletteAction::Run(command) if command.changes_visibility() => {
                    if let Some(key) = run_visibility_command(
                        &mut runtime.navigation,
                        source,
                        target.as_ref(),
                        command,
                        runtime.frame.display.requested,
                    ) {
                        runtime.frame.input.deferred_event = Some(key);
                    }
                }
                PaletteAction::Run(command) if command.changes_heading_display() => {
                    run_heading_display_command(&mut runtime.navigation, command);
                }
                PaletteAction::Run(command) if command.changes_fill_column() => {
                    fill_column::dispatch(
                        &mut runtime.navigation,
                        &mut runtime.frame.input.overlay,
                        command,
                    );
                }
                PaletteAction::Run(ViewCommand::ToggleFundamentalMode) => {
                    let visit = runtime.navigation.toggle_fundamental_mode(
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    );
                    runtime
                        .navigation
                        .settle(visit, Return::ModeToggle, &mut pending_visit);
                }
                PaletteAction::Run(ViewCommand::SetMajorMode(mode)) => {
                    if mode.entries().is_some() {
                        runtime.cancel_entry_acceptance();
                    }
                    run_major_mode_command(
                        &mut runtime.navigation,
                        mode,
                        runtime.frame.display.requested,
                        &mut pending_entries,
                        &mut pending_visit,
                    );
                }
                // Survey commands go through the key dispatch, which checks
                // the mode, as `M-x kill-buffer` does.
                PaletteAction::Run(command)
                    if command.is_survey()
                        || command.is_window_command()
                        || runtime.navigation.app.entries.is_some()
                            && matches!(
                                command,
                                ViewCommand::IsearchForward
                                    | ViewCommand::IsearchReverse
                                    | ViewCommand::SearchHeadings
                            )
                        || matches!(
                            command,
                            ViewCommand::ZoxideJump
                                | ViewCommand::EntrySearch
                                | ViewCommand::EntryNextMatch
                                | ViewCommand::EntryPreviousMatch
                                | ViewCommand::EntrySelectRow
                                | ViewCommand::EntryParent
                                | ViewCommand::EntryToggleRoot
                                | ViewCommand::EntryRefresh
                                | ViewCommand::EntryHidden
                                | ViewCommand::EntryIgnore
                                | ViewCommand::EntryContentScope
                                | ViewCommand::EntryContentView
                                | ViewCommand::PickerMode
                                | ViewCommand::PickerAccept
                                | ViewCommand::PickerCancel
                                | ViewCommand::PickerToggleSelection
                                | ViewCommand::PickerCollectFile
                                | ViewCommand::PickerClearSelection
                                | ViewCommand::PickerReviewSelection
                        ) =>
                {
                    runtime.frame.input.deferred_command = Some(command);
                    runtime.frame.input.deferred_event =
                        Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                }
                PaletteAction::Run(command) if command.identity().mode.is_some() => {
                    // A mode's own command, run from M-x outside the mode.
                    let name = command.identity().render(NameDisplay::Qualified);
                    let mode = command.identity().mode.map_or_else(
                        || "its mode".to_owned(),
                        |mode| mode.name().render(NameDisplay::Qualified),
                    );
                    runtime
                        .navigation
                        .echo(format!("{name} works only in {mode}"));
                }
                PaletteAction::Run(command) => {
                    if let Some(opened) = command_overlay(
                        command,
                        &mut runtime.navigation,
                        &root_path,
                        &recent_files,
                        runtime.frame.display.requested.height,
                    ) {
                        runtime.frame.input.overlay = opened;
                    } else {
                        runtime.frame.input.deferred_event = palette_event(command);
                    }
                }
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Some(mut picker) = runtime.frame.input.overlay.take_theme_picker() {
            match picker.handle(
                input,
                &mut runtime.navigation.app,
                &mut runtime.navigation.source_view,
                runtime.frame.display.requested.height,
                runtime.frame.display.presented,
            ) {
                ThemeAction::Keep => runtime.frame.input.overlay = Overlay::ThemePicker(picker),
                ThemeAction::Cancel => {}
                ThemeAction::Accept(stack) => match faces::save_stack(&stack) {
                    Ok(_) => runtime
                        .navigation
                        .echo(format!("Theme: {}", theme_picker::stack_label(&stack))),
                    Err(problem) => {
                        let warning = format!(
                            "Theme {} not kept for the next start: {problem}",
                            theme_picker::stack_label(&stack)
                        );
                        runtime.messages.push_warning(warning.clone());
                        runtime.navigation.echo(warning);
                    }
                },
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Some(mut picker) = runtime.frame.input.overlay.take_file_picker() {
            let session = session_data(
                &runtime.messages,
                &runtime.frame.input.keymap,
                runtime.navigation.major_mode(),
            );
            match picker.handle(
                input,
                picker_command,
                &mut runtime.navigation,
                &session,
                runtime.frame.display.requested,
                runtime.frame.display.presented,
            ) {
                FilePickerAction::Keep => runtime.frame.input.overlay = Overlay::FilePicker(picker),
                FilePickerAction::Closed => {}
                FilePickerAction::Quit => return Ok(crate::pick::Outcome::Cancelled),
                FilePickerAction::Accepted { new_root } => {
                    if let Some(new_root) = new_root {
                        root_path = new_root;
                    }
                }
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Some(picker) = runtime.frame.input.overlay.take_mark_picker() {
            match picker.handle_in(
                input,
                &mut runtime.navigation,
                runtime.frame.display.requested,
                runtime.frame.display.presented,
                mouse_target,
            ) {
                MarkPickerAction::Keep(picker) => {
                    runtime.frame.input.overlay = Overlay::MarkPicker(picker)
                }
                MarkPickerAction::Closed => {}
                MarkPickerAction::Accepted(visit) => {
                    runtime.navigation.clear_echo();
                    // A return supersedes a link still opening.
                    pending_source_open = None;
                    runtime
                        .navigation
                        .settle(visit, Return::MarkRing, &mut pending_visit);
                }
            }
            runtime.frame.display.redraw = true;
            continue;
        }
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('r')
                && runtime.navigation.app.search().is_none()
                && runtime.navigation.app.tree_search().is_none()
            {
                match open_mark_picker(
                    &mut runtime.navigation,
                    source,
                    runtime.frame.display.requested.height,
                    MarkRing::Global,
                ) {
                    Ok(picker) => {
                        runtime.frame.input.overlay = Overlay::MarkPicker(Box::new(picker))
                    }
                    Err(message) => runtime.navigation.app.echo_message = Some(message.into()),
                }
                runtime.frame.display.redraw = true;
                continue;
            }
        }
        if let Event::Paste(text) = &input {
            if runtime.frame.input.overlay.is_none() {
                match runtime.frame.input.keymap.feed_paste() {
                    keymap::Resolution::Command(command) => {
                        let action = runtime
                            .navigation
                            .app
                            .entries
                            .as_mut()
                            .map_or(entry_view::Action::Pass, |entries| {
                                entries.command_text(command, text)
                            });
                        if matches!(action, entry_view::Action::Pass) {
                            runtime.frame.input.deferred_command = Some(command);
                            runtime.frame.input.deferred_event =
                                Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                        }
                    }
                    keymap::Resolution::Prefix
                    | keymap::Resolution::Unbound
                    | keymap::Resolution::Undefined => {}
                }
                runtime.frame.display.redraw = true;
                continue;
            }
        }
        let resizing = matches!(&input, Event::Resize(..));
        let folding = matches!(
            &input,
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && matches!(key.code, KeyCode::Enter | KeyCode::Left | KeyCode::Right)
        );
        let previous_fold = folding.then(|| FoldCommandState::capture(&runtime.navigation.app));
        let previous_position = interaction_position(&runtime.navigation.app);
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('t')
                && !runtime.navigation.app.tree_only()
                && runtime.navigation.app.search().is_none()
                && runtime.navigation.app.outline.is_empty()
            {
                let message = "No outline for this file";
                runtime.frame.echo.pulse = Some(LinkPulse::echo(message));
                runtime.frame.echo.notice = Some((
                    message.to_owned(),
                    Some(Instant::now() + Duration::from_secs(2)),
                ));
                runtime.frame.display.redraw = true;
                continue;
            }
        }
        match input {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                    && runtime.navigation.app.search().is_none()
                    && runtime.navigation.app.tree_search().is_none()
                {
                    runtime.navigation.app.discard_current_mark();
                }
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                    && runtime.navigation.app.marks.is_empty()
                    && runtime.navigation.app.search().is_none()
                    && runtime.navigation.app.tree_search().is_none()
                    && !runtime.navigation.global_marks.earlier_files.is_empty()
                {
                    let saved = runtime.navigation.global_marks.take().unwrap();
                    let visit = runtime.navigation.visit(
                        saved,
                        Return::MarkRing,
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    );
                    // A return supersedes a link still opening.
                    pending_source_open = None;
                    runtime
                        .navigation
                        .settle(visit, Return::MarkRing, &mut pending_visit);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if widen_partial_zoom(
                    &mut runtime.navigation,
                    source,
                    target.as_ref(),
                    key,
                    runtime.frame.display.requested.width,
                    runtime.frame.display.requested.height,
                )? {
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if runtime.navigation.app.tree_only() {
                    if runtime.navigation.app.key(key) {
                        return Ok(crate::pick::Outcome::Cancelled);
                    }
                    runtime.frame.display.redraw = true;
                } else if runtime.navigation.app.viewport_preview.is_some() {
                    if key.modifiers.is_empty() && key.code == KeyCode::Char('q')
                        || (key.modifiers.contains(KeyModifiers::ALT)
                            && key.code == KeyCode::Char('/'))
                    {
                        return Ok(crate::pick::Outcome::Cancelled);
                    }
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('g')
                    {
                        runtime.navigation.app.viewport_preview = None;
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                    if key.code == KeyCode::Char('b') && key.modifiers.is_empty() {
                        runtime.frame.display.redraw = runtime.navigation.app.pop_mark();
                        if runtime.frame.display.redraw {
                            runtime.navigation.app.pulse_current_line();
                        }
                    } else if key.code == KeyCode::Char('t') && key.modifiers.is_empty() {
                        runtime.navigation.app.key(key);
                        runtime.frame.display.redraw = true;
                    } else {
                        // Fold keys wait for the stage behind the preview
                        // (`run_visibility_command`); the rest move in it.
                        runtime.frame.display.redraw = runtime.navigation.app.preview_key(key);
                    }
                } else if runtime.navigation.stage_rx.is_none() {
                    if let Some(change) = runtime.navigation.app.viewport_change(key) {
                        stage_view_change(&mut runtime.navigation, change);
                        runtime.frame.input.burst = 0;
                        runtime.frame.display.redraw = true;
                    } else if runtime.navigation.app.key(key) {
                        return Ok(crate::pick::Outcome::Cancelled);
                    } else {
                        runtime.frame.display.redraw = true;
                    }
                } else if runtime.navigation.app.key(key) {
                    return Ok(crate::pick::Outcome::Cancelled);
                } else {
                    runtime.frame.display.redraw = true;
                }
            }
            Event::Mouse(mouse) => {
                let target =
                    mouse_target.expect("mouse input was routed against the presented frame");
                let pointer_point = cursor_dispatch::pointer_point(
                    &runtime,
                    mouse.row as usize,
                    mouse.column as usize,
                );
                let hit = pointer_point.clone();
                let panel_input = runtime.frame.display.presented.panel_input(target);
                if !panel_input
                    && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && !runtime.navigation.app.tree_only()
                    && runtime.navigation.app.viewport_preview.is_none()
                {
                    // A click is a position too: the hover follows it.
                    runtime
                        .navigation
                        .app
                        .update_hover_in(mouse, runtime.frame.display.presented.body_input(target));
                    if let Some(link) = runtime
                        .navigation
                        .app
                        .link_hit_at_in(mouse, runtime.frame.display.presented.body_input(target))
                    {
                        let activation = LinkActivation {
                            link: link.target,
                            prepared_offset: link.prepared_offset,
                            external: mouse.modifiers.contains(KeyModifiers::ALT),
                            pointer: Some((
                                mouse,
                                runtime.frame.display.presented.body_input(target),
                            )),
                        };
                        if let Some(job) = activate_document_link(
                            &mut runtime.navigation,
                            source,
                            activation,
                            &mut runtime.messages,
                            &mut runtime.frame.input.overlay,
                            runtime.frame.display.requested,
                        ) {
                            runtime.frame.echo.notice = None;
                            pending_source_open = Some(job);
                        }
                        runtime.frame.display.redraw = true;
                        continue;
                    }
                }
                let (handled, header_redraw) = if panel_input {
                    (false, false)
                } else {
                    runtime.navigation.app.header_mouse_in(
                        mouse,
                        runtime.frame.display.presented.header_input(target),
                    )
                };
                runtime.frame.display.redraw = if handled {
                    header_redraw
                } else if panel_input {
                    runtime.navigation.app.mouse_in_with_position(
                        mouse,
                        runtime.frame.display.presented,
                        target,
                        hit,
                    )
                } else if runtime.navigation.app.tree_only() {
                    let changed = runtime
                        .navigation
                        .app
                        .tree_mouse_in(mouse, runtime.frame.display.presented.body_input(target));
                    window::synchronize_companion(&mut runtime.navigation.app);
                    changed || header_redraw
                } else if !panel_input && runtime.navigation.app.viewport_preview.is_some() {
                    runtime
                        .navigation
                        .app
                        .preview_mouse_in(mouse, runtime.frame.display.presented.body_input(target))
                        || header_redraw
                } else {
                    runtime.navigation.app.mouse_in_with_position(
                        mouse,
                        runtime.frame.display.presented,
                        target,
                        hit,
                    ) || header_redraw
                };
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && !handled
                    && !panel_input
                    && !runtime.navigation.app.tree_only()
                    && runtime.navigation.app.viewport_preview.is_none()
                    && runtime.navigation.app.search().is_none()
                {
                    if let Some(point) = pointer_point {
                        cursor_dispatch::install_stop(&mut runtime.navigation.app, point);
                    }
                }
            }
            Event::Resize(width, height) => {
                let fast = runtime
                    .navigation
                    .pace
                    .resize(Instant::now(), RESIZE_BURST_GAP);
                let size = if fast {
                    let batch = coalesce_ready_resizes(
                        width,
                        height,
                        &mut runtime.frame.input.deferred_event,
                    )?;
                    // The burst may have absorbed a wake's resize.
                    wake::clear();
                    runtime.lay_out_windows(ScreenSize {
                        width: batch.width as usize,
                        height: batch.height as usize,
                    })
                } else {
                    ScreenSize {
                        width: width as usize,
                        height: height as usize,
                    }
                };
                runtime.frame.display.requested = size;
                runtime.navigation.app.record_resize(
                    runtime.frame.display.requested.width,
                    runtime.frame.display.requested.height,
                );
                if runtime.navigation.app.loading.is_none() && runtime.navigation.stage_rx.is_none()
                {
                    runtime.navigation.stage_rx = Some(spawn_view_update(&runtime.navigation.app));
                    runtime.frame.input.burst = 0;
                }
                runtime.frame.display.redraw = true;
            }
            _ => runtime.frame.display.redraw = false,
        }
        if let Some(previous_fold) = previous_fold {
            previous_fold.finish(&mut runtime.navigation);
        } else if !resizing && interaction_position(&runtime.navigation.app) != previous_position {
            runtime.navigation.fold_return = None;
        }
        runtime.frame.display.redraw |= pending_redraw;
    }
}

/// The viewer on a source file, at `target`, or narrowed to it with `zoom`
/// as printed `--zoom` output is ([`print_source_outline`]).
pub(super) fn run_source(
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    extra_files: &[PathBuf],
) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source viewer needs a terminal",
        ));
    }
    let (width, height) = terminal::size()?;
    let mut link = FileLink {
        // The same absolute path as links and pickers use, so the view is
        // one buffer however it is reached later.
        path: path.canonicalize().unwrap_or_else(|_| path.to_owned()),
        revision: None,
        line: None,
        search: None,
    };
    let mut zoom_target = None;
    match target {
        Some(InitialTarget::Jump(jump)) if zoom => zoom_target = Some(jump),
        Some(InitialTarget::Jump(JumpTarget::Line(line))) => link.line = Some(line),
        Some(InitialTarget::Search(query)) => link.search = Some(query),
        Some(InitialTarget::Jump(JumpTarget::Heading(query))) => {
            let bytes = crate::input_safety::read_text_bytes(path)?;
            let symbols = crate::source_outline::parse(mode_for(path), &bytes);
            link.line =
                crate::source_outline::resolve_target(&symbols, &format!("heading:{query}"))
                    .map_err(io::Error::other)?;
        }
        Some(InitialTarget::Jump(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source files support line and heading jump targets",
            ))
        }
        None => {}
    }
    let job = prepare_initial_source(link, zoom_target, width as usize, height as usize);
    let empty = OutlineDocument::from_projection(
        crate::mode::placeholder_mode(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty startup projection has no source mappings");
    run_interactive(
        &empty,
        path,
        None,
        false,
        Startup {
            initial_source_job: Some(job),
            extra_files,
            ..Startup::default()
        },
    )
}

#[cfg(test)]
mod tests {
    mod frame_focus {
        use super::super::*;
        use window::{Frame, FrameId, MouseTarget, WindowId};

        #[test]
        fn focus_change_cancels_prefix_and_both_which_key_states() {
            let mut frame = Frame::new(FrameId(3), WindowId::at(7));
            let mut keymap = Keymap::document_defaults();
            keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
            for visible in [false, true] {
                assert_eq!(
                    keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
                    KeyResolution::Prefix
                );
                let mut due = Some(Instant::now());
                let mut shown = visible;
                // Clicks in the same window or a frame panel retain the prefix.
                for target in [
                    MouseTarget::Window(frame.selected()),
                    MouseTarget::Frame(FrameId(3)),
                ] {
                    assert!(!select_input_window(
                        &mut frame,
                        target,
                        &mut keymap,
                        &mut due,
                        &mut shown,
                    ));
                    assert!(keymap.which_key(200).is_some());
                    assert!(due.is_some());
                    assert_eq!(shown, visible);
                }
                let next = frame.split_selected(window::Axis::Columns).unwrap();
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    assert!(select_input_window(
                        &mut frame,
                        MouseTarget::Window(next),
                        &mut keymap,
                        &mut due,
                        &mut shown,
                    ));
                });
                assert_eq!(allocations, 0);
                assert_eq!(frame.selected(), next);
                assert_eq!(frame.focused(|id| id), next);
                // Identical maps in the new window must not revive the prefix.
                keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
                assert!(keymap.which_key(200).is_none());
                assert!(due.is_none());
                assert!(!shown);
                assert_eq!(
                    keymap.feed(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
                    KeyResolution::Command(ViewCommand::PageDown)
                );
            }
        }

        #[test]
        fn minor_modes_follow_focused_window_and_overlay_precedes_them() {
            let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
            let second = frame.split_selected(window::Axis::Columns).unwrap();
            let modes = |id: WindowId| [Some(KeyMode::Tree), Some(KeyMode::Isearch)][id.slot()];
            assert_eq!(
                active_minor_modes(&frame, &Overlay::None, modes),
                vec![KeyMode::Tree]
            );
            assert!(frame.focus(window::FocusTarget::Window(second)));
            assert!(!frame.focus(window::FocusTarget::Window(WindowId::at(5))));
            assert_eq!(
                active_minor_modes(&frame, &Overlay::None, modes),
                vec![KeyMode::Minibuffer, KeyMode::Isearch]
            );
            let overlay = Overlay::Confirm(Confirmation::new(
                ConfirmAction::OpenUrl("https://example.com".into()),
                Instant::now(),
            ));
            assert_eq!(
                active_minor_modes(&frame, &overlay, |_| panic!("overlay owns input")),
                vec![KeyMode::Confirm]
            );
            assert!(frame.focus(window::FocusTarget::Window(WindowId::FIRST)));
            assert_eq!(
                active_minor_modes(&frame, &Overlay::None, modes),
                vec![KeyMode::Tree]
            );
        }
    }

    use super::eof_max_top;
    use super::{
        canvas, clip_outline_path, colored_outline_path, elisp_string, first_visible_match,
        frame_interval, frame_wait, half_page, input_pace, line_search_result_rows,
        link_target_needle, paced_frame_interval, parse_jump, print_tree, print_zoomed_contents,
        run_org_cycle, stage_ends, strip_ansi, App, Canvas, CycleAt, FoldLanding, InitialTarget,
        JumpTarget, LinkPulse, Orderless, PageRamp, ScrollBurst, SearchMode, ViewportPreview,
        WheelRamp, HEADER_ROWS,
    };
    use crate::folds::{Fold, Folds, GlobalCycle};
    use crate::tui::buffer::STYLE_HOLD_LIMIT as CODE_HOLD_LIMIT;
    use crate::tui::keymap::{Command as ViewCommand, Keymap, Resolution};
    use crate::tui::motion::{OutlineMotion, PointMotion};
    use chrono::{Datelike, Local, TimeZone};
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use std::{
        collections::HashSet,
        path::Path,
        time::{Duration, Instant},
    };
    use unicode_width::UnicodeWidthChar;

    fn wait_for_open_result(job: &super::OpenJob) -> Result<super::Opened, String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "open job did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn finish_classified_link_job(
        nav: &mut super::Navigation,
        messages: &mut super::MessageLog,
        overlay: &mut super::Overlay,
        mut job: super::OpenJob,
        screen: super::ScreenSize,
    ) -> Result<super::Opened, String> {
        loop {
            match wait_for_open_result(&job)? {
                super::Opened::LinkDestination(destination) => {
                    job = super::finish_link_destination(
                        nav,
                        messages,
                        overlay,
                        *destination,
                        screen,
                    )
                    .expect("a classified destination continues to its open result");
                }
                opened => return Ok(opened),
            }
        }
    }

    #[test]
    fn inactive_companion_uses_content_column_for_acceptance() {
        use super::window::{self, InputRegion};
        let mut app = App::new("* A\nbody\n* B\nbody\n", Path::new("offset.org"), 100, 30);
        app.enter_tree();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut canvas = Canvas::new(100, 30);
        app.draw(&mut canvas).unwrap();
        let body = InputRegion {
            origin: (20, 3),
            visible: canvas::Rect {
                x: 20,
                y: 3,
                width: 10,
                height: 3,
            },
        };
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 20,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        let binding = window::inactive_companion_mouse_in(&app, click, Some(body)).unwrap();
        assert_eq!(binding.command, ViewCommand::AcceptTree);
        let outside =
            window::inactive_companion_mouse_in(&app, MouseEvent { row: 6, ..click }, Some(body))
                .unwrap();
        assert_eq!(outside.command, ViewCommand::ToggleTree);
    }

    #[test]
    fn an_unselected_window_draws_an_inactive_modeline_and_current_line() {
        use super::current_line::{cell_background, CurrentLine};
        use super::faces;
        use super::window::Placement;
        let raw = format!("* Root\n{}", "body\n".repeat(20));
        let mut app = App::new(&raw, Path::new("inactive.org"), 50, 12);
        app.current_line_frame();
        app.set_point_row(3);
        let mut canvas = Canvas::new(101, 12);
        for (active, x) in [(true, 0), (false, 51)] {
            let mut layout = app.frame_layout().placed(Placement {
                x,
                frame_width: 101,
            });
            layout.active = active;
            app.draw_in(&mut canvas, layout).unwrap();
            let modeline = layout.rects.modeline;
            assert_eq!(modeline.x, x);
            let band = cell_background(&canvas, modeline.y, modeline.x + modeline.width - 1);
            assert_eq!(
                band == faces::MODELINE_INACTIVE.bg,
                !active,
                "active {active}"
            );
            let line = cell_background(
                &canvas,
                layout.rects.body.y + 3 - app.top,
                layout.rects.body.x + 1,
            );
            let expected = if active {
                faces::SELECTED_LINE.bg
            } else {
                faces::SELECTED_LINE_INACTIVE.bg
            };
            assert_eq!(line, expected, "active {active}");
        }
    }

    #[test]
    fn the_dim_background_mixes_into_blocks_and_leaves_other_backgrounds() {
        use super::current_line::{cell_background, CurrentLine};
        use super::faces;
        use super::visible_width;
        use super::window::Placement;
        let raw = "* Root\nSee [[https://example.com][a link]] here.\n\
                   #+begin_src sh\necho one\n#+end_src\n\nbody\n";
        faces::activate_auto_dim("#0c0c0c");
        let mut app = App::new(raw, Path::new("dim.org"), 50, 12);
        app.current_line_frame();
        app.set_point_row(0);
        let mut canvas = Canvas::new(101, 12);
        let mut layout = app.frame_layout().placed(Placement {
            x: 51,
            frame_width: 101,
        });
        layout.active = false;
        let rows = |app: &mut App| -> Vec<String> {
            let mut plain = Canvas::new(101, 12);
            app.draw_in(&mut plain, layout).unwrap();
            (0..12).map(|y| plain.row_text(y)).collect()
        };
        let text = rows(&mut app);
        let body = layout.rects.body;
        let find = |needle: &str| {
            (body.y..body.y + body.height)
                .find_map(|y| {
                    text[y]
                        .find(needle)
                        .map(|byte| (y, body.x + visible_width(&text[y][body.x..byte])))
                })
                .unwrap_or_else(|| panic!("{needle} in {text:#?}"))
        };
        let (link_y, link_x) = find("a link");
        let (block_y, block_x) = find("echo one");
        app.hovered_link = Some((
            app.top + link_y - body.y,
            link_x - body.x,
            link_x - body.x + 6,
        ));
        app.draw_in(&mut canvas, layout).unwrap();
        let dim = faces::AUTO_DIM.bg.unwrap();
        let block = faces::ORG_BLOCK.bg.unwrap();
        let halfway: [u8; 3] =
            std::array::from_fn(|i| ((u16::from(block[i]) + u16::from(dim[i])) / 2) as u8);
        assert_eq!(cell_background(&canvas, block_y, block_x), Some(halfway));
        assert_eq!(
            cell_background(&canvas, link_y, link_x),
            faces::LINK_HOVER.bg,
            "the hovered link keeps its background"
        );
        let blank_y = body.y + body.height - 1;
        for x in body.x..body.x + body.width {
            assert_eq!(cell_background(&canvas, blank_y, x), Some(dim), "{x}");
        }
        // The text keeps its foreground.
        let mut active = Canvas::new(101, 12);
        layout.active = true;
        app.draw_in(&mut active, layout).unwrap();
        let foreground = |canvas: &Canvas| canvas.palette.rgb_of(canvas.row(link_y)[link_x].fg);
        assert!(foreground(&active).is_some());
        assert_eq!(foreground(&active), foreground(&canvas));
        assert_ne!(cell_background(&active, blank_y, body.x), Some(dim));
        assert_eq!(cell_background(&active, block_y, block_x), Some(block));
    }

    #[test]
    fn by_default_an_inactive_window_keeps_its_body_background() {
        use super::current_line::{cell_background, CurrentLine};
        use super::faces;
        use super::window::Placement;
        let raw = "* Root\nSee [[https://example.com][a link]] here.\n\
                   #+begin_src sh\necho one\n#+end_src\n\nbody\n";
        faces::activate(&[]);
        assert_eq!(faces::AUTO_DIM.bg, None);
        let mut app = App::new(raw, Path::new("nodim.org"), 50, 12);
        app.current_line_frame();
        app.set_point_row(0);
        let mut drawn = |active: bool, x: usize| {
            let mut canvas = Canvas::new(101, 12);
            let mut layout = app.frame_layout().placed(Placement {
                x,
                frame_width: 101,
            });
            layout.active = active;
            app.draw_in(&mut canvas, layout).unwrap();
            (canvas, layout.rects)
        };
        let (active, active_rects) = drawn(true, 0);
        let (inactive, rects) = drawn(false, 51);
        let (active_body, body) = (active_rects.body, rects.body);
        for dy in 0..body.height {
            if dy == 0 {
                // The current line takes its own inactive face.
                continue;
            }
            for dx in 0..body.width {
                assert_eq!(
                    cell_background(&inactive, body.y + dy, body.x + dx),
                    cell_background(&active, active_body.y + dy, active_body.x + dx),
                    "{dx},{dy}"
                );
            }
        }
        // Only the modeline differs.
        assert_ne!(
            cell_background(
                &active,
                active_rects.modeline.y,
                active_rects.modeline.x + 1
            ),
            cell_background(&inactive, rects.modeline.y, rects.modeline.x + 1)
        );
    }

    #[test]
    fn header_preview_and_tree_handlers_consume_supplied_allocations() {
        use super::window::{FrameLayout, MouseTarget, PanelRequest};
        let raw = format!("* Root\n** Child\n{}", "body\n".repeat(40));
        let mut app = App::new(&raw, Path::new("bounds.org"), 54, 12);
        app.top = 3;
        app.set_point_row(5);
        let layout = app.frame_layout();
        let target = MouseTarget::Window(layout.window);
        let mut canvas = Canvas::new(54, 12);
        app.draw_in(&mut canvas, layout).unwrap();
        let column = (0..54)
            .rev()
            .find(|column| app.header.hit(*column).is_some())
            .unwrap();
        app.width = 1;
        app.height = 1;
        let moved = MouseEvent {
            kind: MouseEventKind::Moved,
            column: column as u16,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.header_mouse_in(moved, layout.header_input(target)).0);
        assert!(
            app.header_mouse_in(MouseEvent { row: 1, ..moved }, layout.header_input(target))
                .1
        );
        app.viewport_preview = Some(ViewportPreview {
            lines: (0..40).map(|i| format!("row {i}")).collect(),
            source_lines: vec![Some(1); 40],
            code_blocks: Vec::new(),
            highlighted_code: Vec::new(),
            source_start: 0,
            source_end: 0,
            render_width: 54,
            cursor: 0,
            top: 0,
            wheel_scrolled: false,
        });
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 6,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.preview_mouse_in(click, layout.body_input(target)));
        assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, 5);
        assert!(!app.preview_mouse_in(
            MouseEvent {
                row: layout.echo.y as u16,
                ..click
            },
            layout.body_input(target)
        ));
        app.viewport_preview = None;
        app.width = 54;
        app.height = 12;
        app.enter_tree();
        let tree_layout = FrameLayout::with_tree(
            super::ScreenSize {
                width: 54,
                height: 6,
            },
            PanelRequest {
                active: false,
                rows: 0,
            },
            1,
            true,
        )
        .focused(true);
        let tree_target = MouseTarget::Window(tree_layout.window);
        app.height = 30;
        assert!(!app.tree_mouse_in(
            MouseEvent { row: 8, ..click },
            tree_layout.body_input(tree_target)
        ));
        assert!(app.tree_mouse_in(
            MouseEvent { row: 1, ..click },
            tree_layout.body_input(tree_target)
        ));
    }

    #[test]
    fn document_hits_use_presented_bounds_after_new_geometry_is_requested() {
        use super::window::{FrameLayout, MouseTarget, PanelRequest};
        let source = "* Heading\n[[https://example.com][link]]\nbody\n".repeat(20);
        let mut app = App::new(&source, Path::new("presented.org"), 54, 6);
        let layout = FrameLayout::single(
            super::ScreenSize {
                width: 54,
                height: 6,
            },
            PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        let target = MouseTarget::Window(layout.window);
        let mut canvas = Canvas::new(54, 6);
        app.draw_in(&mut canvas, layout).unwrap();
        app.height = 30;
        app.width = 100;
        let click = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let before = app.cursor;
        for mouse in [click(2, 8), click(54, 2), click(2, layout.echo.y as u16)] {
            app.mouse_in(mouse, layout, target);
            assert_eq!(
                app.cursor, before,
                "unpresented rows/cells cannot move point"
            );
            assert!(app.link_at_in(mouse, layout.body_input(target)).is_none());
        }
        let first = layout.body_input(target).unwrap();
        app.mouse_in(click(20, first.visible.y as u16), layout, target);
        assert_eq!(
            app.cursor, app.top,
            "first body maps to original content origin"
        );
        let large = FrameLayout::single(
            super::ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        app.height = 6;
        app.width = 54;
        app.top = 0;
        app.set_point_row(0);
        app.mouse_in(click(20, 8), large, target);
        assert_eq!(
            app.cursor, 7,
            "old presented body survives a smaller request"
        );
    }

    #[test]
    fn minimum_display_uses_stored_height_and_allocated_body_width() {
        use super::window::{FrameLayout, PanelRequest};
        for (stored, requested, width, allowed) in [
            (4, 30, 12, false),
            (5, 4, 12, true),
            (6, 30, 3, false),
            (5, 30, 4, true),
        ] {
            let mut app = App::new("* Boundary\nbody\n", Path::new("boundary.org"), 40, stored);
            let layout = FrameLayout::single(
                super::ScreenSize {
                    width,
                    height: requested,
                },
                PanelRequest {
                    active: false,
                    rows: 0,
                },
                1,
            );
            let mut canvas = Canvas::new(40, 32);
            app.draw_leaf(&mut canvas, layout, Instant::now()).unwrap();
            assert_eq!(
                canvas.row_text(0).starts_with("Ter"),
                !allowed,
                "stored={stored}, requested={requested}, width={width}"
            );
        }
    }

    #[test]
    fn right_notice_fit_keeps_strict_gap_and_nonempty_zero_cell_text() {
        assert_eq!(
            super::echo_with_right(Some("界"), Some("R"), 4).unwrap(),
            "界"
        );
        assert_eq!(
            super::echo_with_right(Some("界"), Some("R"), 5).unwrap(),
            "界 R"
        );
        assert_eq!(
            strip_ansi(&super::echo_with_right(Some("L"), Some("\x1b[0m"), 3).unwrap()),
            "L "
        );
        assert_eq!(
            super::echo_with_right(Some("left"), Some(""), 3).unwrap(),
            "l…"
        );
    }

    #[test]
    fn document_draw_clips_chrome_body_and_search_at_shifted_origin() {
        use super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
        let source = "* Parent\n** Child\nUnique body with 界 and a long tail.\n".repeat(20);
        let mut app = App::new(&source, Path::new("shifted.org"), 40, 10);
        for searching in [false, true] {
            if searching {
                app.start_search(1);
                app.search_mut().unwrap().query = "Unique".into();
                app.refresh_search();
            }
            let layout = FrameLayout::in_rect(
                FrameId(2),
                WindowId::at(3),
                canvas::Rect {
                    x: 7,
                    y: 3,
                    width: 40,
                    height: 10,
                },
                PanelRequest {
                    active: searching,
                    rows: if searching { app.search_rows() } else { 0 },
                },
                1,
            );
            let mut frame = Canvas::new(60, 18);
            for y in 0..18 {
                frame.text(y, 0, &"X".repeat(60), 60);
            }
            app.draw_in(&mut frame, layout).unwrap();
            for y in 0..18 {
                let text = frame.row_text(y);
                assert_eq!(&text[..7], "XXXXXXX");
                assert!(text.ends_with("XXXXXXXXXXXXX"));
                if !(3..13).contains(&y) {
                    assert_eq!(text, "X".repeat(60));
                }
            }
            assert!(frame
                .row_text(layout.rects.modeline.y)
                .contains("shifted.org"));
            if searching {
                assert!(frame.row_text(layout.panel.prompt.y).contains("Isearch"));
            }
        }
    }

    #[test]
    fn position_flash_requires_movement_within_buffer_away_from_link_pulse() {
        let path = Path::new("sample.org");
        let mut app = App::new("* Heading\nBody\n", path, 80, 24);
        assert!(!super::should_show_position_notice(None, &app, 1, false));
        assert!(!super::should_show_position_notice(
            Some(Path::new("other.org")),
            &app,
            1,
            false
        ));
        assert!(super::should_show_position_notice(
            Some(path),
            &app,
            1,
            false
        ));
        app.link_flash = Some(LinkPulse::new(1, String::new()));
        assert!(!super::should_show_position_notice(
            Some(path),
            &app,
            1,
            false
        ));
        assert!(super::should_show_position_notice(
            Some(path),
            &app,
            2,
            false
        ));
        assert!(!super::should_show_position_notice(
            Some(path),
            &app,
            2,
            true
        ));
    }

    #[test]
    fn all_frames_use_the_width_based_rate_limit() {
        assert_eq!(frame_interval(40), Duration::from_micros(33_334));
        assert_eq!(frame_interval(60), Duration::from_micros(33_334));
        assert_eq!(frame_interval(61), Duration::from_micros(16_667));
        let now = Instant::now();
        assert_eq!(frame_wait(None, now), Duration::ZERO);
        assert_eq!(frame_wait(Some(now), now), Duration::ZERO);
        assert_eq!(
            frame_wait(Some(now + frame_interval(40)), now),
            frame_interval(40)
        );
        assert_eq!(
            frame_wait(Some(now + frame_interval(40)), now + Duration::from_secs(1)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_fast_run_in_a_previewing_picker_draws_thirty_frames_a_second() {
        use input_pace::{InputPace, Motion, FAST_RUN_FRAME, FAST_RUN_GAP};
        let now = Instant::now();
        let mut pace = InputPace::default();
        pace.motion(Motion::Line(1), now);
        pace.motion(Motion::Line(1), now + Duration::from_millis(11));
        let during = now + Duration::from_millis(12);
        assert_eq!(
            paced_frame_interval(100, &pace, true, during),
            FAST_RUN_FRAME
        );
        // Only pickers that preview are capped; phone width is 30 already.
        assert_eq!(
            paced_frame_interval(100, &pace, false, during),
            frame_interval(100)
        );
        assert_eq!(
            paced_frame_interval(54, &pace, true, during),
            FAST_RUN_FRAME
        );
        // The run ends a gap after its last motion: the full rate is back.
        let after = now + Duration::from_millis(11) + FAST_RUN_GAP;
        assert_eq!(
            paced_frame_interval(100, &pace, true, after),
            frame_interval(100)
        );
    }

    #[test]
    fn resize_keeps_the_last_styled_view_until_a_background_stage_arrives() {
        let mut app = App::new(
            "* Heading\nA paragraph long enough to wrap differently at another width.\n",
            Path::new("note.org"),
            80,
            20,
        );
        let previous = app.view.text.clone();
        app.record_resize(32, 12);
        assert_eq!((app.width, app.height), (32, 12));
        assert_eq!(app.view.text, previous);
        app.draw(&mut Canvas::new(200, 60)).unwrap();
        assert_eq!(app.view.text, previous);
    }

    #[test]
    fn arrow_keys_are_one_row_per_event_and_pages_ramp_only_after_repeats() {
        assert_eq!(ScrollBurst::Line(1).amount(8, 17), 8);
        assert_eq!(ScrollBurst::Line(-1).amount(8, 17), -8);
        let now = Instant::now();
        let mut pace = super::InputPace::default();
        let mut ramp = PageRamp::default();
        let mut push = |direction, millis| {
            ramp.push(
                &mut pace,
                direction,
                1,
                17,
                now + Duration::from_millis(millis),
            )
        };
        for tick in 0..3 {
            assert_eq!(push(1, tick * 40), 9);
        }
        assert_eq!(push(1, 120), 13);
        assert_eq!(push(1, 160), 17);
        assert_eq!(push(-1, 200), -9);
        assert_eq!(push(-1, 400), -9);
    }

    #[test]
    fn another_input_ends_a_page_run_as_before_the_pace_tracker() {
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let mut pace = super::InputPace::default();
        let mut ramp = PageRamp::default();
        for tick in 0..4 {
            pace.motion(super::Motion::Page(1), now);
            ramp.push(&mut pace, 1, 1, 17, at(tick * 40));
        }
        // Pages coalesced into one burst ramp per page press.
        assert_eq!(ramp.push(&mut pace, 1, 2, 17, at(200)), 34);
        // A key between two fast presses starts the ramp over.
        pace.motion(super::Motion::Other, now);
        pace.motion(super::Motion::Page(1), now);
        assert_eq!(ramp.push(&mut pace, 1, 1, 17, at(220)), 9);
        // So does a wheel tick.
        pace.motion(super::Motion::Wheel(1), now);
        pace.motion(super::Motion::Page(1), now);
        assert_eq!(ramp.push(&mut pace, 1, 1, 17, at(240)), 9);
    }

    #[test]
    fn trackpad_single_tick_moves_one_row_and_fast_ticks_ramp() {
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let mut pace = super::InputPace::default();
        let mut ramp = WheelRamp::default();
        assert_eq!(ramp.push(&mut pace, 1, 1, now), 1);
        assert_eq!(ramp.push(&mut pace, 1, 1, at(40)), 2);
        assert_eq!(ramp.push(&mut pace, 1, 1, at(80)), 2);
        assert_eq!(ramp.take_due(&mut pace, at(154)), None);
        assert_eq!(ramp.take_due(&mut pace, at(155)), Some(1));
        assert_eq!(ramp.take_due(&mut pace, at(180)), None);
        let mut pace = super::InputPace::default();
        let mut fast = WheelRamp::default();
        assert_eq!(fast.push(&mut pace, 1, 1, now), 1);
        assert_eq!(fast.push(&mut pace, 1, 1, at(10)), 2);
        assert_eq!(fast.push(&mut pace, 1, 1, at(20)), 3);
        assert_eq!(fast.push(&mut pace, 1, 1, at(30)), 4);
        assert_eq!(fast.take_due(&mut pace, at(105)), Some(3));
        assert_eq!(fast.take_due(&mut pace, at(130)), Some(2));
        assert_eq!(fast.take_due(&mut pace, at(155)), Some(1));
        assert_eq!(fast.take_due(&mut pace, at(180)), None);
        assert_eq!(ScrollBurst::Wheel(-1, 2).amount(1, 20), -1);
        let total_for_gap = |gap_ms: u64| {
            let mut pace = super::InputPace::default();
            let mut ramp = WheelRamp::default();
            let total = (0..12_u64)
                .map(|tick| ramp.push(&mut pace, 1, 1, at(tick * gap_ms)))
                .sum::<isize>();
            total + ramp.take_due(&mut pace, at(2000)).unwrap_or(0)
        };
        assert!(total_for_gap(20) > total_for_gap(40));
        assert!(total_for_gap(40) > total_for_gap(90));
        assert_eq!(total_for_gap(90), 12);
    }

    #[test]
    fn another_input_ends_the_wheel_run_and_its_tail() {
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let mut pace = super::InputPace::default();
        let mut ramp = WheelRamp::default();
        for tick in 0..4 {
            pace.motion(super::Motion::Wheel(1), now);
            ramp.push(&mut pace, 1, 1, at(tick * 10));
        }
        assert_eq!(ramp.tail_due(&pace), Some(at(105)));
        // A wheel tick outside the body keeps the run and its tail.
        pace.motion(super::Motion::Wheel(1), now);
        assert_eq!(ramp.tail_due(&pace), Some(at(105)));
        // A key ends both: no tail, and the next tick starts at one row.
        pace.motion(super::Motion::Other, now);
        assert_eq!(ramp.tail_due(&pace), None);
        assert_eq!(ramp.take_due(&mut pace, at(200)), None);
        pace.motion(super::Motion::Wheel(1), now);
        assert_eq!(ramp.push(&mut pace, 1, 1, at(60)), 1);
        // A change of direction starts over too.
        assert_eq!(ramp.push(&mut pace, 1, 1, at(70)), 2);
        assert_eq!(ramp.push(&mut pace, -1, 1, at(80)), -1);
    }

    #[test]
    fn same_direction_scroll_burst_matches_sequential_document_movement() {
        let source = (0..120)
            .map(|index| format!("* Heading {index}\nBody {index}\n"))
            .collect::<String>();
        for burst in [
            ScrollBurst::Line(1),
            ScrollBurst::Page(1),
            ScrollBurst::Wheel(1, 2),
            ScrollBurst::Line(-1),
            ScrollBurst::Page(-1),
            ScrollBurst::Wheel(-1, 2),
        ] {
            let mut sequential = App::new(&source, Path::new("x.org"), 40, 20);
            let mut combined = App::new(&source, Path::new("x.org"), 40, 20);
            sequential.move_point(80);
            combined.move_point(80);
            for _ in 0..8 {
                match burst {
                    ScrollBurst::Line(direction) => sequential.move_point(direction),
                    ScrollBurst::Page(direction) => sequential
                        .move_point(direction * half_page(sequential.viewport_height()) as isize),
                    ScrollBurst::Wheel(direction, _) => {
                        sequential.mouse(MouseEvent {
                            kind: if direction > 0 {
                                MouseEventKind::ScrollDown
                            } else {
                                MouseEventKind::ScrollUp
                            },
                            column: 0,
                            row: 2,
                            modifiers: KeyModifiers::NONE,
                        });
                    }
                }
            }
            combined.apply_scroll_burst(burst, burst.amount(8, combined.viewport_height()));
            assert_eq!(
                (combined.cursor, combined.top),
                (sequential.cursor, sequential.top)
            );
        }
    }

    struct ModelineFixture<'a> {
        path: &'a str,
    }

    impl super::ModelineData for ModelineFixture<'_> {
        fn modeline_path(&self) -> &str {
            self.path
        }

        fn modeline_mode(&self) -> &'static crate::mode::MajorMode {
            crate::mode::mode_for(Path::new(self.path))
        }
    }

    fn test_modeline(path: &str, columns: usize) -> String {
        super::modeline(&ModelineFixture { path }, columns)
    }

    #[test]
    fn strip_ansi_ends_every_escape_at_its_own_end() {
        assert_eq!(strip_ansi("\x1b[0Kabc m x"), "abc m x");
        assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m plain"), "red plain");
        assert_eq!(
            strip_ansi("a\x1b]8;;file:///x\x1b\\link\x1b]8;;\x07b"),
            "alinkb"
        );
        assert_eq!(strip_ansi("lone\x1b"), "lone");
        assert_eq!(strip_ansi("é\x1bé"), "éé");
    }

    #[test]
    fn bare_relative_paths_resolve_links_from_the_working_directory() {
        // `..` exists below every working directory; a named subdirectory
        // would tie the test to running from the checkout.
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(super::link_directory(Path::new("x.org")).unwrap(), cwd);
        assert_eq!(
            super::link_directory(Path::new("../x.org")).unwrap(),
            cwd.parent().unwrap_or(&cwd)
        );
    }

    #[test]
    fn a_stdin_buffer_resolves_relative_links_against_its_directory() {
        let dir = std::env::temp_dir().join(format!("ov-stdin-link-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/other.org"), "* Other\n").unwrap();
        // As `--as DIR/real.md` would: the mode of that name, a real file of
        // that name on disk, and the buffer's own virtual path beside it.
        let real = dir.join("real.md");
        std::fs::write(&real, "# On disk\n").unwrap();
        let path = crate::mode::stdin_path(&dir, crate::mode::mode_for(&real));
        assert_ne!(path, real);
        assert_eq!(crate::mode::mode_for(&path), crate::mode::mode_for(&real));
        let input = format!(
            "# Start\nOpening text.\n\n## Child\nChild text.\n{}\n### Nested\nNested text.\n",
            (0..28)
                .map(|line| format!("Child filler {line}."))
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        let input_bytes = input.as_bytes().to_vec();
        crate::paths::install_stdin_buffer(crate::paths::StdinBuffer::new(
            path.clone(),
            input_bytes.clone(),
        ));
        assert!(crate::paths::is_stdin_buffer(&path));
        assert_eq!(crate::paths::display_path(&path), "*stdin*");
        assert_eq!(
            crate::input_safety::read_text_bytes(&path).unwrap(),
            input_bytes
        );
        assert_eq!(
            super::resolve_link_path(&path, "sub/other.org", None),
            Some(dir.join("sub/other.org"))
        );
        // A link to the real file of the same name reads the disk, not the buffer.
        assert_eq!(
            super::resolve_link_path(&path, "real.md", None),
            Some(real.clone())
        );
        assert_eq!(
            crate::input_safety::read_text_bytes(&real).unwrap(),
            b"# On disk\n"
        );
        let document = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(&path),
            &input,
            &path,
        );
        let mut app = super::App::from_document(&document, &path, 80, 24);
        let nested = app
            .outline
            .iter()
            .find(|item| {
                item.segments
                    .last()
                    .is_some_and(|(_, title)| title == "Nested")
            })
            .expect("nested heading is in the outline")
            .offset;
        app.folded.insert(nested);
        app.set_point_row(
            app.view
                .text
                .lines()
                .position(|line| line.contains("Child filler 27"))
                .expect("child text is rendered"),
        );
        app.keep_point_visible();
        assert!(app.cursor > 0 && app.top > 0, "test state is nondefault");
        let expected_cursor = app.cursor;
        let expected_top = app.top;
        let key = (path.clone(), None);
        let mut buried = super::navigation::BufferList::default();
        buried.bury(
            key.clone(),
            super::navigation::Buffer::Document(Box::new(super::navigation::DocumentBuffer::new(
                app, document,
            ))),
        );
        let restored = buried.take(&key).expect("configured stdin stays virtual");
        let super::navigation::Buffer::Document(restored) = restored.payload() else {
            panic!("stdin Markdown remains a document buffer");
        };
        assert_eq!(restored.app.cursor, expected_cursor);
        assert_eq!(restored.app.top, expected_top);
        assert!(restored.app.folded.contains(&nested));
        assert_eq!(super::navigation::modified_now(&key).unwrap(), None);
        let unrelated = (dir.join("missing.md"), None);
        assert_eq!(
            super::navigation::modified_now(&unrelated)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        let orphan_resource = crate::resource::ResourceData::new(b"# Orphan\n".to_vec(), None);
        let orphan = crate::document::OutlineDocument::prepare_resource(
            crate::mode::mode_for(&unrelated.0),
            orphan_resource,
            &unrelated.0,
            crate::document::Escapes::Dropped,
        )
        .unwrap();
        let orphan_app = super::App::from_prepared(&orphan, &unrelated.0, 80, 24);
        let mut unrelated_buffers = super::navigation::BufferList::default();
        unrelated_buffers.bury(
            unrelated.clone(),
            super::navigation::Buffer::Document(Box::new(super::navigation::DocumentBuffer::new(
                orphan_app,
                orphan.document,
            ))),
        );
        assert!(unrelated_buffers.take(&unrelated).is_none());
        let mut info = super::file_info::FileInfo::open(path.clone(), None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while info.error().is_none() && std::time::Instant::now() < deadline {
            info.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let error = info.error().expect("file info fails").to_owned();
        assert!(
            error.contains("*stdin*") && error.contains("no file"),
            "{error}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_delta_falls_back_to_plain_rows() {
        use std::{process::Command, sync::Arc};
        let missing = Command::new("/nonexistent/ov-delta");
        let input = Arc::new(b"commit abc\n+added line\n".repeat(20_000));
        assert_eq!(
            super::colorize_with_delta(missing, Arc::clone(&input)).unwrap(),
            None
        );
        let cat = Command::new("cat");
        let rows = super::colorize_with_delta(cat, input).unwrap().unwrap();
        assert_eq!(rows.len(), 40_000);
        assert_eq!(rows[1], "+added line");
    }

    #[test]
    fn git_failures_read_short_and_unknown_ones_keep_gits_words() {
        let missing = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
        let error = super::git_failure(missing, Some("a/b.org"), "c18f656");
        assert_eq!(error.to_string(), "a/b.org not in c18f656");
        let unknown = b"fatal: invalid object name '0000000'.\n";
        let error = super::git_failure(unknown, Some("a.org"), "0000000");
        assert_eq!(error.to_string(), "unknown revision 0000000");
        let error = super::git_failure(unknown, None, "0000000");
        assert_eq!(error.to_string(), "unknown revision 0000000");
        let none = b"fatal: not a git repository (or any parent up to mount point /)\nStopping.\n";
        let error = super::git_failure(none, Some("a.org"), "HEAD");
        assert_eq!(error.to_string(), "not a git repository");
        let other = b"error: something odd\n";
        let error = super::git_failure(other, Some("a.org"), "HEAD");
        assert_eq!(error.to_string(), "git show failed: error: something odd");
    }

    #[test]
    fn a_shown_git_failure_logs_gits_full_text_and_echoes_the_short_one() {
        let stderr = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
        let error = super::git_failure(stderr, Some("a/b.org"), "c18f656");
        let path = Path::new("/srv/notes/a.org");
        let app = App::from_document(
            &crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "* One\n", path),
            path,
            80,
            24,
        );
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        let mut messages = super::message_log::MessageLog::default();
        super::report_link_failure(&mut nav, &mut messages, &error);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("Link failed: a/b.org not in c18f656")
        );
        let log = messages.org_source().text;
        assert!(
            log.contains("git show failed: fatal: path 'a/b.org' does not exist in 'c18f656'"),
            "{log}"
        );
        // Any other failure adds nothing but the echo.
        let mut messages = super::message_log::MessageLog::default();
        let other = super::git_failure(b"error: odd\n", None, "HEAD");
        super::report_link_failure(&mut nav, &mut messages, &other);
        assert_eq!(messages.entries().count(), 0);
    }

    #[test]
    fn delta_ignores_user_features_from_the_environment() {
        let command = super::delta_command(80);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        for name in ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"] {
            assert!(removed.iter().any(|removed| removed == name), "{name}");
        }
        assert!(command.get_args().any(|arg| arg == "--no-gitconfig"));
    }

    #[test]
    fn delta_hunk_headers_use_the_hunk_header_face() {
        let args: Vec<_> = super::delta_command(80)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let [r, g, b] = super::faces::HUNK_HEADER.fg.unwrap();
        let colour = format!("#{r:02x}{g:02x}{b:02x}");
        for option in [
            "--hunk-header-line-number-style",
            "--hunk-header-file-style",
            "--file-style",
        ] {
            let at = args.iter().position(|arg| arg == option).unwrap();
            assert_eq!(args[at + 1], colour, "{option}");
        }
        let at = args
            .iter()
            .position(|arg| arg == "--hunk-header-decoration-style")
            .unwrap();
        assert_eq!(args[at + 1], format!("{colour} box"));
    }

    #[test]
    fn position_notice_lingers_for_one_second_then_fades_over_480_ms() {
        let since = Instant::now();
        let notice = super::PositionNotice {
            label: "12/40".to_owned(),
            since,
            fade: super::NoticeFade::Position,
        };
        let mut output = String::new();
        let mut shades = HashSet::new();
        for elapsed in [0, 500, 999] {
            let now = since + Duration::from_millis(elapsed);
            assert_eq!(notice.phase(now), 0);
            assert!(notice.render_into(now, &mut output));
            assert!(output.contains("38;2;128;128;128m"));
        }
        assert_eq!(notice.until_next_phase(since), Duration::from_secs(1));
        for phase in 0..12 {
            let now = since + Duration::from_millis(1000 + phase * 40);
            assert_eq!(notice.phase(now), phase as usize + 1);
            assert!(notice.render_into(now, &mut output));
            shades.insert(output.clone());
        }
        assert_eq!(shades.len(), 12);
        assert!(!notice.render_into(since + Duration::from_millis(1480), &mut output));
    }

    #[test]
    fn pending_source_open_ignores_incidental_input() {
        assert!(!super::cancels_pending_open(&crossterm::event::Event::Key(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        )));
        assert!(!super::cancels_pending_open(
            &crossterm::event::Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: 3,
                row: 4,
                modifiers: KeyModifiers::NONE,
            },)
        ));
        assert!(super::cancels_pending_open(&crossterm::event::Event::Key(
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        )));
    }

    fn app() -> App {
        App::new(
            "* First\nA banana.\n** Child\nA berry.\n* Second\nA banana again.\n",
            Path::new("x.org"),
            80,
            24,
        )
    }

    /// Run a narrowing command (`z`, `w`, `M-x`) in `app`'s window, as the
    /// loop does: through the document window's [`super::Narrowing`].
    fn narrowing_command(app: &mut App, command: ViewCommand) {
        let path = Path::new("x.org");
        let startup =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "", path);
        let shown = std::mem::replace(app, App::new("", path, 80, 24));
        let mut nav = super::navigation::Navigation::new(shown, None, false, path.to_owned());
        let screen = super::ScreenSize {
            width: 80,
            height: 24,
        };
        super::window::synchronize_companion(&mut nav.app);
        if let Some(change) = nav.app.stage_start.take() {
            super::preparation::stage_planned_view_change(&mut nav, change);
        }
        if let Some(rx) = nav.stage_rx.take() {
            nav.app.adopt_stage(rx.recv().unwrap());
            super::window::synchronize_companion(&mut nav.app);
        }
        super::run_narrowing(&mut nav, &startup, None, command, screen);
        *app = nav.app;
    }

    #[test]
    fn narrowing_toggle_narrows_then_widens_a_document() {
        let mut app = app();
        app.next_heading();
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        let toggle = ViewCommand::NarrowToSubtreeToggle;
        narrowing_command(&mut app, toggle);
        let child = outline_offset(&app, "Child");
        assert_eq!(app.narrowed_to, Some(child));
        let (start, end) = app.content_range();
        let shown = app.plain_rows()[start..end].join("\n");
        assert!(
            shown.contains("Child") && shown.contains("A berry."),
            "{shown}"
        );
        assert!(
            !shown.contains("First") && !shown.contains("Second"),
            "{shown}"
        );
        // Narrowed, the toggle widens whatever point is on.
        narrowing_command(&mut app, toggle);
        assert_eq!(app.narrowed_to, None);
        assert_eq!(app.content_range(), (0, app.rows().len()));
        // `M-x outline-narrow-to-subtree` narrows even when narrowed, and
        // `widen` widens.
        narrowing_command(&mut app, ViewCommand::NarrowToSubtree);
        narrowing_command(&mut app, ViewCommand::NarrowToSubtree);
        assert_eq!(app.narrowed_to, Some(child));
        narrowing_command(&mut app, ViewCommand::Widen);
        assert_eq!(app.narrowed_to, None);
        // Above the first heading there is nothing to narrow to.
        let mut app = App::new("Preamble.\n* Heading\n", Path::new("x.org"), 80, 24);
        narrowing_command(&mut app, toggle);
        assert_eq!(app.narrowed_to, None);
        assert_eq!(app.echo_message.as_deref(), Some("No heading at point"));
    }

    #[test]
    fn narrowing_toggle_from_the_tree_narrows_to_the_selection_and_widens() {
        let mut app = app();
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let toggle = ViewCommand::NarrowToSubtreeToggle;
        narrowing_command(&mut app, toggle);
        assert!(!app.tree_only());
        assert_eq!(app.narrowed_to, Some(outline_offset(&app, "Child")));
        // From the tree while narrowed, the toggle widens and leaves it.
        app.enter_tree();
        narrowing_command(&mut app, toggle);
        assert!(!app.tree_only());
        assert_eq!(app.narrowed_to, None);
        assert_eq!(app.content_range(), (0, app.rows().len()));
        // `w` from the tree widens too.
        narrowing_command(&mut app, toggle);
        assert!(app.narrowed_to.is_some());
        app.enter_tree();
        narrowing_command(&mut app, ViewCommand::Widen);
        assert!(!app.tree_only());
        assert_eq!(app.narrowed_to, None);
        assert_eq!(app.content_range(), (0, app.rows().len()));
    }

    /// A document with a short heading (`Short`, two rows) and a long one
    /// (`Long`, taller than any window) between filler.
    fn jump_document() -> String {
        let filler = |name: &str| format!("* {name}\n{}", "filler\n\n".repeat(20));
        format!(
            "{}* Short\none line\n* Long\n{}{}",
            filler("Before"),
            "long body\n\n".repeat(30),
            filler("After"),
        )
    }

    fn heading_row(app: &App, title: &str) -> usize {
        let offset = app
            .outline
            .iter()
            .find(|item| item.path == title)
            .unwrap()
            .offset;
        app.view
            .headings
            .iter()
            .find(|heading| heading.offset == offset)
            .unwrap()
            .row
    }

    /// Point's screen row in the contents window.
    fn point_screen_row(app: &App) -> usize {
        app.cursor - app.top
    }

    /// Where the placement rule puts a heading: centred when its subtree
    /// fits (`fits`), else one fifth down, in a window `rows` tall.
    fn placed_row(rows: usize, fits: bool) -> usize {
        if fits {
            rows / 2
        } else {
            rows / 5
        }
    }

    #[test]
    fn a_link_to_a_heading_centres_it_or_puts_a_long_one_one_fifth_down() {
        for (title, fits) in [("Short", true), ("Long", false)] {
            let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
            app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(title.to_owned())))
                .unwrap();
            assert_eq!(app.cursor, heading_row(&app, title));
            assert_eq!(
                point_screen_row(&app),
                placed_row(app.viewport_height(), fits),
                "{title}"
            );
        }
    }

    #[test]
    fn sibling_and_parent_motion_in_a_document_place_by_the_jump_rule() {
        let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
        let press =
            |app: &mut App, ch| app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        let rows = app.viewport_height();
        press(&mut app, 'l');
        assert_ne!(heading_row(&app, "Before"), heading_row(&app, "Short"));
        assert_eq!(app.cursor, heading_row(&app, "Short"));
        assert_eq!(point_screen_row(&app), placed_row(rows, true));
        press(&mut app, 'l');
        assert_eq!(app.cursor, heading_row(&app, "Long"));
        assert_eq!(point_screen_row(&app), placed_row(rows, false));
        press(&mut app, 'h');
        assert_eq!(app.cursor, heading_row(&app, "Short"));
        assert_eq!(point_screen_row(&app), placed_row(rows, true));
        // From inside a section, `u` goes to its own heading, placed too.
        app.move_point(1);
        press(&mut app, 'u');
        assert_eq!(app.cursor, heading_row(&app, "Short"));
        assert_eq!(point_screen_row(&app), placed_row(rows, true));
    }

    #[test]
    fn jump_placement_measures_wrapped_rows() {
        // Three source lines under the heading: they fit at a wide width,
        // but wrap past the window's height at a narrow one.
        let body = "word ".repeat(150);
        let source = format!(
            "* Before\n{}* Wrapped\n{body}\n* After\n{}",
            "filler\n\n".repeat(20),
            "filler\n\n".repeat(20)
        );
        for (width, fits) in [(500, true), (30, false)] {
            let mut app = App::new(&source, Path::new("x.org"), width, 24);
            app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
                "Wrapped".to_owned(),
            )))
            .unwrap();
            assert_eq!(
                point_screen_row(&app),
                placed_row(app.viewport_height(), fits),
                "width {width}"
            );
        }
    }

    #[test]
    fn heading_search_places_its_match_by_the_jump_rule() {
        for (title, fits) in [("Short", true), ("Long", false)] {
            let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
            for ch in title.chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            assert_eq!(app.cursor, heading_row(&app, title));
            let searching = app.viewport_height();
            assert_eq!(
                point_screen_row(&app),
                placed_row(searching, fits),
                "{title}"
            );
            // Accepting gives the window its full height, placed again.
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(app.search().is_none());
            assert!(app.viewport_height() > searching);
            assert_eq!(
                point_screen_row(&app),
                placed_row(app.viewport_height(), fits),
                "{title} accepted"
            );
        }
    }

    #[test]
    fn landing_on_a_mark_places_it_by_the_jump_rule() {
        use super::buffer::LandOnMark;
        for (title, fits) in [("Short", true), ("Long", false)] {
            let mut app = App::new(&jump_document(), Path::new("x.org"), 80, 24);
            app.set_point_row(heading_row(&app, title));
            // Saved with the heading on the window's top row.
            app.top = app.cursor;
            let mark = super::FileMark {
                path: Path::new("x.org").to_owned(),
                revision: None,
                mark: app.current_mark().unwrap(),
            };
            app.set_point_row(0);
            app.top = 0;
            assert!(app.land_on_mark(&mark));
            assert_eq!(app.cursor, heading_row(&app, title));
            assert_eq!(
                point_screen_row(&app),
                placed_row(app.viewport_height(), fits),
                "{title}"
            );
        }
    }

    #[test]
    fn org_tree_search_places_its_match_by_the_jump_rule() {
        // In the tree a heading's subtree is its child headings' rows.
        let children: String = (0..40).map(|index| format!("** Child {index}\n")).collect();
        let source = format!(
            "{}* Leaf\n* Parent\n{children}{}",
            (0..40)
                .map(|index| format!("* Filler {index}\n"))
                .collect::<String>(),
            (0..40)
                .map(|index| format!("* Tail {index}\n"))
                .collect::<String>(),
        );
        for (query, fits) in [("Leaf", true), ("Parent", false)] {
            let mut app = App::new(&source, Path::new("x.org"), 80, 24);
            app.enter_tree();
            app.tree_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
            for ch in query.chars() {
                app.tree_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let height = app.viewport_height();
            let tree = app.tree_cache.as_ref().unwrap();
            assert!(strip_ansi(&tree.lines[tree.cursor]).contains(query));
            assert_eq!(tree.cursor - tree.top, placed_row(height, fits), "{query}");
        }
    }

    #[test]
    fn a_search_match_in_a_wrapped_heading_lands_on_its_row() {
        let source =
            "* TODO Alpha bravo charlie delta echo foxtrot golf hotel india :tag:\nbody\n* Next\n";
        let view = App::new(source, Path::new("x.org"), 30, 24);
        let row = view
            .plain_rows()
            .iter()
            .position(|line| line.contains("hotel"))
            .unwrap();
        assert!(row > 0, "{:?}", view.plain_rows());
        assert_eq!(view.matches("hotel"), vec![row]);
        assert_eq!(view.view.source_lines[row], Some(1));
        assert_eq!(view.view.headings[0].row, 0);
        // The match's row is the heading's last, with the tag; the body follows.
        assert_eq!(view.view.headings[1].row, row + 2);
    }

    #[test]
    fn editor_location_uses_clicked_source_column() {
        let mut view = app();
        let row = view
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap();
        view.set_point_row(row);
        let text = &view.plain_rows()[row];
        let clicked = text.find("banana").unwrap() + 3;
        view.set_editor_column_from_click(row, clicked);
        assert_eq!(view.current_mark().unwrap().source_line, 2);
        assert_eq!(view.editor_position(2), (2, 6));
    }

    #[test]
    fn editor_location_on_a_reflowed_row_names_the_clicked_source_line() {
        let source = "* Notes\nalpha beta\ngamma delta\nepsilon zeta\n";
        let mut view = App::new(source, Path::new("x.org"), 80, 24);
        // The three body lines reflow into one row.
        let row = view
            .plain_rows()
            .iter()
            .position(|line| line.contains("alpha beta gamma"))
            .unwrap();
        view.set_point_row(row);
        let mark_line = view.current_mark().unwrap().source_line;
        assert_eq!(mark_line, 2);
        let text = view.plain_rows()[row].clone();
        let clicked = text.find("delta").unwrap() + 2;
        view.set_editor_column_from_click(row, clicked);
        assert_eq!(view.editor_position(mark_line), (3, 9));
        let clicked = text.find("alpha").unwrap();
        view.set_editor_column_from_click(row, clicked);
        assert_eq!(view.editor_position(mark_line), (2, 1));
        let clicked = text.find("zeta").unwrap() + 3;
        view.set_editor_column_from_click(row, clicked);
        assert_eq!(view.editor_position(mark_line), (4, 12));
    }

    fn frame_of(rows: &[&str], width: usize, height: usize) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        for (row, text) in rows.iter().enumerate() {
            canvas.text(row, 0, text, width);
        }
        canvas
    }

    #[test]
    fn which_key_uses_minibuffer_below_modeline() {
        let mut frame = frame_of(&["header", "modeline"], 20, 3);
        super::draw_echo_area(&mut frame, Some("x → f files"), Some("echo"), None);
        assert!(frame.row_text(1).contains("modeline"));
        assert!(frame.row_text(2).contains("x → f files"));
    }

    #[test]
    fn idle_echo_area_remains_below_modeline() {
        let mut frame = frame_of(&["header", "modeline"], 20, 3);
        super::draw_echo_area(&mut frame, None, None, None);
        assert!(frame.row_text(1).contains("modeline"));
        assert!(!frame.row_text(2).contains("modeline"));
        // The empty minibuffer is on the terminal's default background.
        assert!(frame
            .row(2)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
    }

    #[test]
    fn echo_row_has_no_background_but_the_landing_pulse_shows() {
        let mut frame = frame_of(&["header", "modeline"], 30, 3);
        super::draw_echo_area(&mut frame, None, Some("Opened note.org"), None);
        assert!(frame
            .row(2)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
        let pulse = super::LinkPulse::new(0, "note.org".to_owned());
        super::draw_echo_area(&mut frame, None, Some("Opened note.org"), Some(&pulse));
        let row = frame.row(2);
        assert_eq!(strip_ansi(&frame.row_text(2)).trim_end(), "Opened note.org");
        assert!(row[..7].iter().all(|cell| cell.bg == canvas::DEFAULT_COLOR));
        assert!(row[7..15]
            .iter()
            .all(|cell| cell.bg != canvas::DEFAULT_COLOR));
        assert!(row[15..]
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
    }

    #[test]
    fn search_candidates_reserve_the_last_row_for_echo() {
        let mut app = app();
        app.start_outline_search();
        let layout = app.frame_layout();
        let panel = layout.frame_panel().candidates;
        assert!(panel.y + panel.height <= layout.echo.y);
        let mut frame = frame_of(&["header"], 40, 24);
        frame.text(23, 0, "stale candidate", 40);
        super::draw_echo_area(&mut frame, None, Some("echo stays last"), None);
        assert!(frame.row_text(23).contains("echo stays last"));
        assert!(!frame.row_text(23).contains("stale candidate"));
    }

    #[test]
    fn modeline_filename_hit_excludes_padding_and_echo() {
        let fixture = ModelineFixture {
            path: "notes/C1222/index.org",
        };
        assert!(super::modeline_filename_hit(&fixture, 40, 18, 3, 18));
        assert!(!super::modeline_filename_hit(&fixture, 40, 18, 30, 18));
        assert!(!super::modeline_filename_hit(&fixture, 40, 19, 3, 18));
    }

    #[test]
    fn modeline_filename_hits_follow_the_painted_shared_row() {
        use super::window::{
            self, BodyMinimum, FrameId, LayoutRequest, MouseTarget, PanelSpace, ResponsivePolicy,
        };
        use super::ScreenSize;
        use crate::test_fixtures::FixtureDir;

        fn check(
            buffer: &impl super::ModelineData,
            frame: &Canvas,
            layout: window::FrameLayout,
            require_beside_delta: bool,
            require_padding: bool,
        ) {
            let rect = layout.rects.modeline;
            let expected = format!(
                "{}{}",
                " ".repeat(rect.x),
                strip_ansi(&super::modeline(buffer, rect.width))
            );
            assert_eq!(frame.row_text(rect.y).trim_end(), expected.trim_end());
            let row = rect.y - layout.rects.total.y;
            let span = (0..rect.width)
                .take_while(|column| {
                    super::modeline_filename_hit(buffer, rect.width, row, *column, row)
                })
                .count();
            assert!(span > 0);
            if require_beside_delta {
                assert!(
                    span > layout.rects.total.width,
                    "long painted label must exercise the miss"
                );
            }
            if require_padding {
                assert!(span < rect.width - 1);
                assert!(
                    expected.contains('('),
                    "short modeline must expose mode-name cells"
                );
            }
            let click = |column: usize, absolute_row: usize| MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (rect.x + column) as u16,
                row: absolute_row as u16,
                modifiers: KeyModifiers::NONE,
            };
            for column in [0, span - 1] {
                let routed = layout.route_mouse(click(column, rect.y)).unwrap();
                assert_eq!(routed.target, layout.leaf_target());
                assert_eq!(routed.event.column as usize, column);
                assert!(super::modeline_filename_hit(
                    buffer,
                    rect.width,
                    routed.event.row as usize,
                    routed.event.column as usize,
                    row,
                ));
            }
            if layout.companion.is_some() && span > layout.rects.total.width {
                // This is a painted filename cell beyond the old fitted hit span,
                // not merely a column beyond the contents rectangle.
                let old_span = (0..rect.width)
                    .take_while(|column| {
                        super::modeline_filename_hit(
                            buffer,
                            layout.rects.total.width,
                            row,
                            *column,
                            row,
                        )
                    })
                    .count();
                assert!(old_span < span);
                let routed = layout.route_mouse(click(span - 1, rect.y)).unwrap();
                assert!(!super::modeline_filename_hit(
                    buffer,
                    layout.rects.total.width,
                    routed.event.row as usize,
                    routed.event.column as usize,
                    row,
                ));
            }
            for column in span..rect.width {
                assert!(!super::modeline_filename_hit(
                    buffer, rect.width, row, column, row
                ));
            }
            let echo = layout.route_mouse(click(0, layout.echo.y)).unwrap();
            assert_eq!(echo.target, MouseTarget::Frame(layout.frame));
            assert!(!super::modeline_filename_hit(
                buffer,
                rect.width,
                echo.event.row as usize,
                echo.event.column as usize,
                row,
            ));
            if layout.panel.prompt.height > 0 {
                let prompt = layout.route_mouse(click(0, layout.panel.prompt.y)).unwrap();
                assert_eq!(prompt.target, MouseTarget::Frame(layout.frame));
                assert!(!super::modeline_filename_hit(
                    buffer,
                    rect.width,
                    prompt.event.row as usize,
                    prompt.event.column as usize,
                    row,
                ));
            }
            if let Some(tree) = layout.companion {
                let other = layout.route_mouse(click(0, tree.header.y)).unwrap();
                assert_eq!(other.target, MouseTarget::Companion(layout.window));
                assert_ne!(other.target, MouseTarget::Window(layout.window));
            }
            if let Some(divider) = layout.divider {
                assert!(layout
                    .route_mouse(MouseEvent {
                        column: divider.x as u16,
                        row: divider.y as u16,
                        ..click(0, rect.y)
                    })
                    .is_none());
            }
        }

        let long = "界-long-modeline-filename-with-many-distinct-visible-cells-abcdefghijklmnopqrstuvwxyz-0123456789";
        let directory = FixtureDir::new(&[
            (&format!("{long}.org"), b"* Heading\nBody\n"),
            (&format!("{long}.rs"), b"fn main() {}\n"),
            ("short.org", b"* Heading\nBody\n"),
            ("short.rs", b"fn main() {}\n"),
        ]);
        for (width, companion, tree, shifted, panel) in [
            (100, false, false, false, false),
            (100, true, false, false, false),
            (54, false, false, false, false),
            (54, true, true, false, false),
            (100, true, false, true, false),
            (100, false, false, false, true),
        ] {
            for basename in [long, "short"] {
                for extension in ["org", "rs"] {
                    let path = directory.path().join(format!("{basename}.{extension}"));
                    let mut request = LayoutRequest::for_screen(
                        ScreenSize { width, height: 30 },
                        PanelSpace::exact(panel, if panel { 3 } else { 0 }),
                        BodyMinimum(usize::from(extension == "org")),
                        companion,
                    );
                    request.frame = FrameId(3);
                    if shifted {
                        request.surface.x = 7;
                        request.surface.y = 3;
                    }
                    let layout = ResponsivePolicy::resolve(request.focused(tree));
                    let mut frame = Canvas::new(width + 7, 33);
                    if extension == "org" {
                        let mut app = App::new("* Heading\nBody\n", &path, width, 30);
                        app.draw_in(&mut frame, layout).unwrap();
                        check(
                            &app,
                            &frame,
                            layout,
                            basename == long && layout.companion.is_some(),
                            basename == "short" && width == 100,
                        );
                    } else {
                        let mut view = super::SourceView::open(
                            &super::FileLink {
                                path,
                                revision: None,
                                line: None,
                                search: None,
                            },
                            width,
                            30,
                        )
                        .unwrap();
                        view.draw_in(&mut frame, layout, std::time::Instant::now())
                            .unwrap();
                        check(
                            &view,
                            &frame,
                            layout,
                            basename == long && layout.companion.is_some(),
                            basename == "short" && width == 100,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn echo_places_mtime_at_right_when_it_fits() {
        let line =
            super::echo_with_right(Some("Opened note.org"), Some("09-27 14:20"), 40).unwrap();
        assert_eq!(super::visible_width(&line), 39);
        assert!(line.starts_with("Opened note.org"));
        assert!(line.ends_with("09-27 14:20"));
    }

    #[test]
    fn a_long_echo_message_keeps_its_reason_and_the_path_tail_at_phone_width() {
        let message = "Link failed: /home/user/notes/C28/a-very-long-directory-name/report--echo.org: not found";
        let line = super::echo_with_right(Some(message), None, 54).unwrap();
        assert!(super::visible_width(&line) <= 53, "{line}");
        assert!(line.starts_with("Link failed: /home/"), "{line}");
        assert!(line.contains('…'), "{line}");
        assert!(line.ends_with("report--echo.org: not found"), "{line}");
        // The path cannot give up enough: the middle of the message goes,
        // keeping the start and the reason at the end.
        let message = "Link failed: path '/home/user/notes/a-very-long-directory-name/report--echo.org' does not exist in 'abc1234'";
        let line = super::echo_with_right(Some(message), None, 54).unwrap();
        assert_eq!(super::visible_width(&line), 53, "{line}");
        assert!(line.starts_with("Link failed: path"), "{line}");
        assert!(line.contains('…'), "{line}");
        assert!(line.ends_with("does not exist in 'abc1234'"), "{line}");
        // A message that fits is left alone, even at the last column.
        let fits = "x".repeat(53);
        assert_eq!(super::echo_with_right(Some(&fits), None, 54).unwrap(), fits);
        let one_over = "x".repeat(54);
        let cut = super::echo_with_right(Some(&one_over), None, 54).unwrap();
        assert_eq!(super::visible_width(&cut), 53);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn the_elision_measures_columns_and_picks_the_longest_path_word() {
        let mut out = String::new();
        super::push_elided(
            &mut out,
            "see a/b and /home/名前/ディレクトリ/ファイル/final.org now",
            34,
        );
        assert!(super::visible_width(&out) <= 34, "{out}");
        assert!(out.starts_with("see a/b and /h"), "{out}");
        assert!(out.ends_with("final.org now"), "{out}");
        assert!(out.contains('…'));
        // No path word: the end is cut with an ellipsis.
        out.clear();
        super::push_elided(&mut out, "a very long message without paths", 12);
        assert_eq!(out, "a very long…");
    }

    #[test]
    fn a_long_duplicate_id_summary_keeps_the_count_and_the_file_name() {
        let message =
            "Duplicate ID in 3 files; opened some/deeply/nested/directory/tree/target-note.org";
        let line = super::echo_with_right(Some(message), None, 54).unwrap();
        assert!(super::visible_width(&line) <= 53, "{line}");
        assert!(
            line.starts_with("Duplicate ID in 3 files; opened some/"),
            "{line}"
        );
        assert!(line.ends_with("target-note.org"), "{line}");
    }

    #[test]
    fn the_echo_pulse_covers_the_message_and_not_the_file_time() {
        let mut frame = frame_of(&["header", "modeline"], 40, 3);
        let line = super::echo_with_right(Some("No outline"), Some("09-27 14:20"), 40).unwrap();
        let pulse = super::LinkPulse::echo("No outline");
        super::draw_echo_area(&mut frame, None, Some(&line), Some(&pulse));
        let row = frame.row(2);
        assert!(row[..10]
            .iter()
            .all(|cell| cell.bg != canvas::DEFAULT_COLOR));
        assert!(row[10..]
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
    }

    #[test]
    fn the_file_time_fades_on_its_own_clock_and_a_longer_message_shows_alone() {
        let started = Instant::now();
        let notice = super::PositionNotice {
            label: "09-27 14:20".to_owned(),
            since: started,
            fade: super::NoticeFade::Mtime,
        };
        let mut shown = String::new();
        assert!(notice.render_into(started + Duration::from_millis(1700), &mut shown));
        assert!(!notice.render_into(started + Duration::from_millis(1900), &mut shown));
        // Once the time is gone the row is the message alone.
        let line = super::echo_with_right(Some("No outline for this file"), None, 60).unwrap();
        assert_eq!(line, "No outline for this file");
    }

    #[test]
    fn commands_clear_the_buffer_echo_but_motion_and_releases_keep_it() {
        use crossterm::event::{Event, KeyEventKind};
        let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let mouse = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        // Movement, `b` (mark ring) and `q` (back) in every view.
        for input in [
            key(KeyCode::Char('j'), KeyModifiers::NONE),
            key(KeyCode::Down, KeyModifiers::NONE),
            key(KeyCode::Char('b'), KeyModifiers::NONE),
            key(KeyCode::Char('q'), KeyModifiers::NONE),
            mouse(MouseEventKind::ScrollDown),
            mouse(MouseEventKind::Down(MouseButton::Left)),
        ] {
            assert!(super::clears_buffer_echo(&input), "{input:?}");
        }
        let mut release = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        for input in [
            key(KeyCode::Char('l'), KeyModifiers::CONTROL),
            Event::Key(release),
            mouse(MouseEventKind::Moved),
            mouse(MouseEventKind::Up(MouseButton::Left)),
        ] {
            assert!(!super::clears_buffer_echo(&input), "{input:?}");
        }

        // A source view's message goes with the next command.
        let path = std::env::temp_dir().join(format!("ov-echo-clear-{}.rs", std::process::id()));
        std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let link = super::FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: Some("symbol:no/such".to_owned()),
        };
        let mut view = super::SourceView::open(&link, 80, 24).unwrap();
        assert_eq!(
            view.echo_message(),
            Some("source symbol \"no/such\" not found")
        );
        let mut app = App::new("", &path, 80, 24);
        let input = key(KeyCode::Char('j'), KeyModifiers::NONE);
        if super::clears_buffer_echo(&input) {
            super::set_echo(&mut app, Some(&mut view), None);
        }
        assert_eq!(view.echo_message(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn distinct_org_title_is_a_scrollable_first_row() {
        let mut distinct = App::new(
            "#+TITLE: Project review\n* Root decision\n",
            Path::new("x.org"),
            80,
            24,
        );
        assert_eq!(
            super::distinct_org_title(&distinct).as_deref(),
            Some("Project review")
        );
        assert!(distinct.rows()[0].contains("\x1b[38;2;137;140;145mTitle:\x1b[0m"));
        assert!(distinct.rows()[0].contains("Project review"));
        assert_eq!(distinct.view.source_lines[0], None);
        assert_eq!(distinct.view.source_first_lines[0], None);
        assert_eq!(distinct.view.headings[0].row, 1);
        distinct.top = 1;
        assert!(!distinct.rows()[distinct.top].contains("Title:"));
        let repeated = App::new(
            "#+TITLE: C1221 Provider diagnostic readout\n* TODO C1221 provider diagnostic readout\n",
            Path::new("x.org"),
            80,
            24,
        );
        assert_eq!(super::distinct_org_title(&repeated), None);
        assert!(!repeated.rows()[0].contains("Title:"));
    }

    #[test]
    fn only_the_first_showing_of_a_file_logs_an_open() {
        use super::logs_open;
        use std::path::PathBuf;
        let file = Path::new("/srv/a.org");
        let recent = [PathBuf::from("/srv/b.org")];
        assert!(logs_open(false, false, false, &recent, file));
        // The first buffer is logged when read, `*log*` never, a file shown
        // before once, and a source file on landing.
        assert!(!logs_open(true, false, false, &recent, file));
        assert!(!logs_open(
            false,
            true,
            false,
            &recent,
            Path::new("*log*.org")
        ));
        assert!(!logs_open(
            false,
            false,
            false,
            &recent,
            Path::new("/srv/b.org")
        ));
        assert!(!logs_open(false, false, true, &recent, file));
    }

    fn plain_rows(app: &App) -> Vec<String> {
        app.rows()
            .iter()
            .map(|line| super::strip_ansi(line))
            .collect()
    }

    fn assert_monotonic(lines: &[Option<usize>]) {
        let known: Vec<_> = lines.iter().copied().flatten().collect();
        assert!(
            known.windows(2).all(|pair| pair[0] <= pair[1]),
            "source lines not monotonic: {known:?}"
        );
    }

    const LATE_TITLE_SOURCE: &str = "Intro paragraph.\n\n#+TITLE: Late title\n\n* Alpha\n:PROPERTIES:\n:ID: alpha\n:END:\nAlpha body.\n#+begin_src sh\necho hi\n#+end_src\nSee [[https://example.com][Example]].\n* Beta\nBeta body.\n";

    #[test]
    fn title_row_after_body_text_keeps_source_lines_monotonic() {
        let mut app = App::new(LATE_TITLE_SOURCE, Path::new("x.org"), 80, 24);
        let rows = plain_rows(&app);
        assert_eq!(rows[0].trim_end(), "Title: Late title");
        assert_eq!(app.view.source_lines[0], None);
        assert_eq!(app.view.source_first_lines[0], None);
        assert_monotonic(&app.view.source_lines);
        assert_monotonic(&app.view.source_first_lines);
        assert_ne!(app.view.row_for_line(3), Some(0));

        let intro = rows
            .iter()
            .position(|row| row.contains("Intro paragraph"))
            .unwrap();
        assert!(intro > 0);
        app.set_point_row(intro);
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.show_drawers);
        assert_eq!(app.cursor, intro);
        assert_eq!(app.view.source_lines[app.cursor], Some(1));
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(app.cursor, intro);

        let beta_body = plain_rows(&app)
            .iter()
            .position(|row| row.contains("Beta body"))
            .unwrap();
        app.set_point_row(beta_body);
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(plain_rows(&app)[app.cursor].contains("Beta body"));
    }

    #[test]
    fn title_row_shifts_headings_code_links_and_folds_together() {
        let (_, source) = crate::test_fixtures::fixture!("tests/fixtures/org-title-phone.org");
        let source = std::str::from_utf8(source).unwrap();
        let mut app = App::new(source, Path::new("phone.org"), 54, 18);
        let check = |app: &App| {
            let rows = plain_rows(app);
            assert!(rows[0].starts_with("Title: "));
            for heading in &app.view.headings {
                assert!(
                    rows[heading.row].contains(&heading.title),
                    "{:?} not on row {}",
                    heading.title,
                    heading.row
                );
            }
            assert_monotonic(&app.view.source_lines);
        };
        check(&app);
        let rows = plain_rows(&app);
        assert!(rows.iter().any(|row| row.contains("Key")));
        let block = &app.view.code_blocks[0];
        assert!(block.start_row > 0);
        assert!(rows[block.start_row..=block.end_row]
            .iter()
            .any(|row| row.contains("echo hi")));
        let mut frame = Canvas::new(54, 18);
        app.draw(&mut frame).unwrap();
        let drawn: Vec<_> = (0..frame.height())
            .map(|row| strip_ansi(&frame.row_text(row)))
            .collect();
        assert!(drawn.iter().any(|row| row.contains("Late title")));
        assert!(drawn.iter().any(|row| row.contains("Key")));
        assert!(drawn.iter().any(|row| row.contains("echo hi")));
        let hit = app
            .link_hits()
            .into_iter()
            .find(|hit| hit.target == "https://example.com")
            .unwrap();
        let label: String = rows[hit.row]
            .chars()
            .skip(hit.start)
            .take(hit.end - hit.start)
            .collect();
        assert_eq!(label, "Example");
        assert!(app.link_hits().into_iter().all(|hit| hit.row > 0));

        let alpha = app
            .view
            .headings
            .iter()
            .find(|heading| heading.title.contains("Alpha"))
            .unwrap()
            .offset;
        app.folded.insert(alpha);
        app.reflow(app.width, app.height);
        check(&app);
        assert!(!plain_rows(&app).iter().any(|row| row.contains("echo hi")));
        assert!(plain_rows(&app).iter().any(|row| row.contains("Beta body")));
    }

    #[test]
    fn title_row_renders_markup_and_shortens_at_narrow_width() {
        let app = App::new(
            "#+TITLE: Read [[https://example.com][the example]] with *bold* and =code=\n* Root\n",
            Path::new("x.org"),
            80,
            24,
        );
        assert_eq!(
            plain_rows(&app)[0].trim_end(),
            "Title: Read the example with bold and code"
        );
        assert!(!app.rows()[0].contains("\x1b[1;4;38;2;81;175;239m"));
        assert!(app.link_hits().into_iter().all(|hit| hit.row > 0));
        assert_eq!(
            super::plain_title_text("* Not a heading"),
            "* Not a heading"
        );
        assert_eq!(super::plain_title_text("- Not a list"), "- Not a list");
        assert_eq!(super::plain_title_text("[[]]"), "");
        assert_eq!(
            super::distinct_org_title(&App::new(
                "#+TITLE: [[]]\n* Root\n",
                Path::new("x.org"),
                80,
                24
            )),
            None
        );

        let wide_title = format!("{}end", "Wide title words ".repeat(8));
        assert!(wide_title.len() > 130);
        let wide = App::new(
            &format!("#+TITLE: {wide_title}\n* Root\n"),
            Path::new("x.org"),
            200,
            18,
        );
        assert_eq!(
            plain_rows(&wide)[0].trim_end(),
            format!("Title: {}", wide_title.trim_end())
        );

        let long = format!(
            "#+TITLE: {}\n* Root\nBody.\n",
            "Long title words ".repeat(8)
        );
        for width in [21, 30, 54] {
            let app = App::new(&long, Path::new("x.org"), width, 18);
            let row = plain_rows(&app)[0].trim_end().to_owned();
            assert!(row.starts_with("Title: Long title"), "{row}");
            assert!(row.ends_with('…'), "{row}");
            assert!(super::label_width(&row) <= super::window::render_width(width));
        }
    }

    #[test]
    fn title_row_preview_and_full_render_agree() {
        let body = "Body text that fills the preview window.\n".repeat(2000);
        let source = format!("* Alpha\n{body}#+TITLE: Far title\n");
        assert!(source.len() > 64 * 1024);
        let app = App::new(&source, Path::new("x.org"), 80, 22);
        assert!(plain_rows(&app)[0].starts_with("Title: Far title"));
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), Some(3))
            .unwrap();
        assert_eq!(preview.lines.len().min(20), 20);
        for row in 0..20 {
            assert_eq!(
                super::strip_ansi(&preview.lines[row]),
                plain_rows(&app)[row],
                "row {row}"
            );
            assert_eq!(preview.source_lines[row], app.view.source_lines[row]);
        }
        assert_eq!(preview.source_lines[preview.cursor], Some(3));

        let earlier = "* Earlier\nEarlier body.\n".repeat(50);
        let section = "* Target\n#+TITLE: Doc title\nTarget body.\n";
        let mut narrowed = App::new(section, Path::new("x.org"), 80, 22);
        narrowed.source_byte_base = earlier.len();
        narrowed.source_line_base = earlier.lines().count();
        narrowed.reflow(narrowed.width, narrowed.height);
        let rows = plain_rows(&narrowed);
        assert!(rows[0].contains("Target"));
        let preview = narrowed
            .prepare_viewport_preview(false, &Default::default(), Some(3))
            .unwrap();
        assert_eq!(
            preview
                .lines
                .iter()
                .map(|line| super::strip_ansi(line))
                .collect::<Vec<_>>(),
            rows
        );
        assert_eq!(preview.source_lines, narrowed.view.source_lines);
    }

    #[test]
    fn viewport_preview_keeps_long_blocks_whole() {
        let block = |name: &str| {
            let mut text = String::from("#+begin_src rust\n");
            for index in 0..1000 {
                text.push_str(&format!("let {name}_{index} = {index};\n"));
            }
            text.push_str("#+end_src\n");
            text
        };
        let prefix = |lines: usize| {
            let mut text = String::from("* Alpha\n");
            for index in 0..lines {
                text.push_str(&format!("Prose {index}.\n"));
            }
            text
        };
        // The preview ends 5 screens and 100 lines below the anchor; a block
        // starting on screen is far longer than that.
        for (lead, on_screen) in [(3, true), (150, false)] {
            let source = format!("{}{}Tail.\n", prefix(lead), block("x"));
            let mut app = App::new(&source, Path::new("blocks.org"), 80, 22);
            app.top = 0;
            let preview = app
                .prepare_viewport_preview(false, &Default::default(), Some(2))
                .unwrap();
            let block_start = source.find("#+begin_src").unwrap();
            let block_end = source.find("Tail.").unwrap();
            if on_screen {
                assert_eq!(preview.source_end, block_end, "extends to the block's end");
                assert_eq!(preview.code_blocks.len(), 1);
            } else {
                assert_eq!(preview.source_end, block_start, "ends before the block");
                assert!(preview.code_blocks.is_empty());
            }
            let rows = preview
                .lines
                .iter()
                .map(|line| super::strip_ansi(line))
                .collect::<Vec<_>>();
            assert!(
                !rows.iter().any(|row| row.contains("begin_src")),
                "no unterminated block marker is drawn as text"
            );
        }
    }

    #[test]
    fn title_row_preview_from_the_top_keeps_title_and_cursor() {
        let body = "Body text that fills the preview window.\n".repeat(2000);
        let source = format!("#+TITLE: Top title\n#+date: 2026-09-28\n\n* About\n{body}");
        assert!(source.len() > 64 * 1024);
        let path = Path::new("x.org");
        let mut app = App::new(&source, path, 80, 22);
        assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
        // A new window starts below the title; a command can still put point on it.
        assert_eq!(app.cursor, 1);
        app.set_point_row(0);
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), None)
            .unwrap();
        assert_eq!(preview.source_start, 0);
        assert_eq!(preview.cursor, 0);
        assert!(super::strip_ansi(&preview.lines[0]).starts_with("Title: Top title"));
        assert_eq!(preview.top_source_line(), Some(1));

        app.set_point_row(1);
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), None)
            .unwrap();
        assert_eq!(preview.cursor, 1);
        assert!(super::strip_ansi(&preview.lines[1]).contains("About"));

        app.set_point_row(0);
        app.viewport_preview = app.prepare_viewport_preview(true, &Default::default(), None);
        let chained = app
            .prepare_viewport_preview(true, &Default::default(), None)
            .unwrap();
        assert_eq!(chained.cursor, 0);
        assert!(super::strip_ansi(&chained.lines[0]).starts_with("Title: Top title"));
        app.show_drawers = true;
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            true,
            Default::default(),
        ));
        assert_eq!(app.cursor, 0);
        assert_eq!(app.top, 0);
        assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
    }

    #[test]
    fn title_row_keeps_marks_and_position() {
        let body = "Body line.\n".repeat(60);
        let source = format!("#+TITLE: Top title\n\n* About\n{body}");
        let mut app = App::new(&source, Path::new("x.org"), 80, 20);
        assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
        app.set_point_row(0);
        assert!(app.position_indicator().starts_with("1/"));
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert!(app.cursor > 0);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.cursor, 0);

        let mut late = App::new(LATE_TITLE_SOURCE, Path::new("x.org"), 80, 24);
        let intro = plain_rows(&late)
            .iter()
            .position(|row| row.contains("Intro paragraph"))
            .unwrap();
        for row in [0, intro] {
            let mark = late.mark_at(row, 0).unwrap();
            assert_eq!(late.row_for_mark(&mark), Some(row), "row {row}");
            late.cursor = row;
            assert!(late.position_indicator().starts_with("1/"));
        }
        late.cursor = intro;
        late.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        late.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(late.cursor, intro);
    }

    #[test]
    fn distinct_org_title_suppression_boundaries() {
        let title = |source: &str| {
            let app = App::new(source, Path::new("x.org"), 80, 24);
            super::distinct_org_title(&app)
        };
        assert_eq!(title("#+TITLE: Alpha\n* Alpha\n"), None);
        assert_eq!(title("#+TITLE: alpha plan\n* ALPHA PLAN\n"), None);
        assert_eq!(title("#+TITLE: Plan\n* TODO The plan for today\n"), None);
        assert_eq!(
            title("#+TITLE: Plan for today\n* Plan\n").as_deref(),
            Some("Plan for today")
        );
        assert_eq!(title("#+TITLE: Notes\nBody.\n").as_deref(), Some("Notes"));
        assert_eq!(
            title("#+TITLE: [[https://example.com][Alpha]]\n* Alpha\n"),
            None
        );
        assert_eq!(title("Body.\n* Alpha\n"), None);
    }

    #[test]
    fn long_org_title_draws_at_narrow_terminal_widths() {
        let source = format!(
            "#+TITLE: {}\n* Root decision\nBody.\n",
            "A proposed rendering architecture with a deliberately long title"
        );
        for width in [20, 54, 80] {
            let mut app = App::new(
                &source,
                Path::new("docs/adr-0001-render-system.org"),
                width,
                18,
            );
            assert!(app.rows()[0].contains("Title:"));
            app.draw(&mut Canvas::new(200, 60)).unwrap();
            app.top = 1;
            app.draw(&mut Canvas::new(200, 60)).unwrap();
        }
    }

    #[test]
    fn current_line_survives_a_background_render_with_new_drawers_or_folds() {
        // A drawer or fold change on a large file lands as a new render
        // (`adopt_stage`); the current line is window state and stays drawn.
        let source = "* First\n:PROPERTIES:\n:ID: first\n:END:\nBody one.\n* Second\nBody two.\n";
        let path = Path::new("x.org");
        let highlighted = |app: &mut App| {
            let mut frame = Canvas::new(200, 60);
            app.draw(&mut frame).unwrap();
            frame.ansi().contains(super::faces::SELECTED_LINE.ansi)
        };
        let mut app = App::new(source, path, 80, 18);
        let document = app.buffer.document.clone();
        let runtime = app.buffer.runtime.clone();
        assert!(!highlighted(&mut app));
        // Not shown yet: a new render keeps it off until point moves.
        app.adopt_stage(App::with_literals(
            document.clone(),
            runtime.clone(),
            path,
            80,
            18,
            true,
            Default::default(),
        ));
        assert!(!highlighted(&mut app));

        app.set_point_row(app.cursor + 1);
        assert!(highlighted(&mut app));
        let line = app.view.source_lines[app.cursor];
        app.show_drawers = false;
        app.adopt_stage(App::with_literals(
            document.clone(),
            runtime.clone(),
            path,
            80,
            18,
            false,
            Default::default(),
        ));
        assert_eq!(app.view.source_lines[app.cursor], line);
        assert!(highlighted(&mut app), "hidden drawers");
        // The bounded stand-in drawn while the new render is not ready.
        app.viewport_preview = app.prepare_viewport_preview(true, &Default::default(), None);
        assert!(app.viewport_preview.is_some());
        assert!(highlighted(&mut app), "stand-in render");
        app.show_drawers = true;
        app.adopt_stage(App::with_literals(
            document.clone(),
            runtime.clone(),
            path,
            80,
            18,
            true,
            Default::default(),
        ));
        assert!(highlighted(&mut app), "shown drawers");
        let folded = Folds::from([0]);
        app.folded = folded.clone();
        app.adopt_stage(App::with_literals(
            document.clone(),
            runtime.clone(),
            path,
            80,
            18,
            true,
            folded,
        ));
        assert!(highlighted(&mut app), "folded");
    }

    #[test]
    fn current_line_highlight_starts_after_navigation_and_stays_off_in_preview() {
        let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 18);
        let mut frame = Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        assert!(!frame.ansi().contains(super::faces::SELECTED_LINE.ansi));

        app.set_point_row(1);
        let mut frame = Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains(super::faces::SELECTED_LINE.ansi));

        app.picker_rows = Some(5);
        let mut frame = Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        assert!(!frame.ansi().contains(super::faces::SELECTED_LINE.ansi));
    }

    /// Org, Markdown, `*log*` and `*help*` draw point's row through the one
    /// highlight: the whole content width takes the line face, the row's
    /// text is unchanged, and a search swaps in the document search face.
    #[test]
    fn every_document_buffer_draws_one_current_line() {
        use super::current_line::cell_background;
        let mut log = super::message_log::MessageLog::default();
        log.push("Opened a.org".to_owned());
        log.push("Opened b.org".to_owned());
        let help = super::help::help_source(
            &super::keymap::Keymap::document_defaults(),
            crate::mode::mode_for(Path::new("a.org")),
        );
        let buffers = [
            (
                "x.org",
                "* First\nBody one.\n* Second\nBody two.\n".to_owned(),
            ),
            ("x.md", "# First\n\nBody one.\n\n# Second\n".to_owned()),
            (
                super::message_log::LOG_PATH,
                log.org_source().text.into_owned(),
            ),
            (crate::mode::HELP_PATH, help.text.into_owned()),
        ];
        let (width, height) = (80, 18);
        for (path, source) in buffers {
            let mut app = App::new(&source, Path::new(path), width, height);
            let draw = |app: &mut App| {
                let mut frame = Canvas::new(width, height);
                app.draw(&mut frame).unwrap();
                frame
            };
            let y = |app: &App| app.cursor - app.top + HEADER_ROWS;
            let frame = draw(&mut app);
            let row = y(&app);
            assert_eq!(cell_background(&frame, row, 0), None, "{path}");
            let before = frame.row_text(row + 1);
            app.set_point_row(app.cursor + 1);
            let frame = draw(&mut app);
            let row = y(&app);
            assert_eq!(frame.row_text(row), before, "{path}: text unchanged");
            for x in [0, width - 2] {
                assert_eq!(
                    cell_background(&frame, row, x),
                    super::faces::SELECTED_LINE.bg,
                    "{path}: column {x}"
                );
            }
            assert_eq!(cell_background(&frame, row, width - 1), None, "{path}");
            app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            assert!(app.search().is_some(), "{path}");
            let frame = draw(&mut app);
            assert_eq!(
                cell_background(&frame, y(&app), 0),
                super::faces::SEARCH_SELECTED_RESULT.bg,
                "{path}: searching"
            );
        }
    }

    /// A picker's `current_line` knob decides the line in its preview of a
    /// document, on point where the view opened.
    #[test]
    fn a_document_preview_draws_the_line_when_the_picker_asks() {
        use super::buffer::{PickerPanel, PickerRows};
        use super::current_line::cell_background;
        for current_line in [false, true] {
            let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 18);
            app.set_picker(Some(PickerRows {
                contents_only: true,
                rows: 5,
                current_line,
            }));
            let mut frame = Canvas::new(80, 18);
            app.draw(&mut frame).unwrap();
            let expected = current_line
                .then_some(super::faces::SELECTED_LINE.bg)
                .flatten();
            assert_eq!(
                cell_background(&frame, app.cursor - app.top + HEADER_ROWS, 0),
                expected
            );
        }
    }

    #[test]
    fn shifted_g_moves_to_last_tree_entry() {
        let mut app = app();
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(tree.cursor, tree.range_end - 1);
        let first = tree.range_start;
        app.tree_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, first);
    }

    #[test]
    fn preview_uses_j_up_and_k_down() {
        let mut app = app();
        app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(2));
        let start = app.viewport_preview.as_ref().unwrap().cursor;
        assert!(app.preview_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE)));
        assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, start + 1);
        assert!(app.preview_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)));
        assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, start);
    }

    #[test]
    fn a_picker_preview_does_not_prefetch_offscreen_code_blocks() {
        use super::buffer::{self, PickerPanel};
        let source = "* Source\n#+begin_src rust\nfn main() {}\n#+end_src\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 10,
            current_line: false,
        }));
        assert!(!app.prefetch_code_row());
        assert!(app.highlighted_code.iter().all(Option::is_none));
        app.set_picker(None);
        assert!(app.prefetch_code_row());
    }

    #[test]
    fn prefetch_discards_old_scroll_direction() {
        let mut source = String::from("* Source\n#+begin_src rust\n");
        for index in 0..80 {
            source.push_str(&format!("let value_{index} = {index};\n"));
        }
        source.push_str("#+end_src\n");
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        assert!(app.prefetch_code_row());
        assert_eq!(app.prefetch_top, 0);
        app.top = 20;
        assert!(app.prefetch_code_row());
        assert_eq!(app.prefetch_direction, 1);
        assert_eq!(app.prefetch_cursor, 1);
        app.top = 10;
        assert!(app.prefetch_code_row());
        assert_eq!(app.prefetch_direction, -1);
        assert_eq!(app.prefetch_cursor, 1);
    }

    #[test]
    fn a_frame_is_held_until_code_on_screen_is_highlighted() {
        // Blocks long enough that no worker can finish before the first ask.
        let mut source = String::from("* Babel\n#+begin_src rust\n");
        for index in 0..100 {
            source.push_str(&format!("let value_{index}: u32 = {index};\n"));
        }
        source.push_str("#+end_src\n#+begin_src python\n");
        for index in 0..100 {
            source.push_str(&format!("value_{index} = {index}  # note\n"));
        }
        source.push_str("#+end_src\n");
        let mut app = App::new(&source, Path::new("x.org"), 80, 24);
        let wait = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.waiting_for_code_highlighting() && Instant::now() < deadline {
                app.poll_code_highlighting();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let now = Instant::now();
        assert!(app.hold_for_code_highlighting(now), "a new view holds");
        assert!(app.highlighted_code[0].is_some(), "on screen: started");
        assert!(app.highlighted_code[1].is_none(), "off screen: not started");
        wait(&mut app);
        assert!(!app.hold_for_code_highlighting(now));
        assert_eq!(app.code_hold_since, None);
        // The frame drawn now has every code row on screen coloured.
        let expected = crate::render::render_view(&source, 79, true, &Default::default(), false);
        let expected: Vec<_> = expected.text.lines().collect();
        let block = app.view.code_blocks[0];
        let on_screen = app.viewport_height();
        for (row, line) in expected
            .iter()
            .enumerate()
            .take(on_screen)
            .skip(block.start_row)
        {
            assert_eq!(app.highlighted_code_line(row), Some(*line));
        }
        let mut frame = Canvas::new(app.width, app.height);
        app.draw(&mut frame).unwrap();
        assert!(frame
            .text_rows()
            .join("\n")
            .contains("let value_3: u32 = 3;"));

        // Scrolling to a block not yet highlighted holds too.
        app.top = app.view.code_blocks[1].start_row;
        let now = Instant::now();
        assert!(app.hold_for_code_highlighting(now));
        assert!(app.highlighted_code[1].is_some());
        wait(&mut app);
        assert!(!app.hold_for_code_highlighting(now));

        // A rebuilt layout holds again, at most CODE_HOLD_LIMIT from its
        // first held frame.
        app.reflow(70, 24);
        let now = Instant::now();
        assert!(app.hold_for_code_highlighting(now));
        assert!(app.hold_for_code_highlighting(now + CODE_HOLD_LIMIT / 2));
        assert!(!app.hold_for_code_highlighting(now + CODE_HOLD_LIMIT));
        wait(&mut app);
        assert!(!app.hold_for_code_highlighting(now + CODE_HOLD_LIMIT));
        assert_eq!(app.code_hold_since, None);

        // So does a viewport preview, over its own rows.
        app.top = 0;
        app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(2));
        assert!(app.hold_for_code_highlighting(Instant::now()));
        let preview = app.viewport_preview.as_ref().unwrap();
        assert!(preview.highlighted_code[0].is_some());
        wait(&mut app);
        assert!(!app.hold_for_code_highlighting(Instant::now()));

        // And a buffer the window left and shows again.
        app.viewport_preview = None;
        app.release_code_highlighting();
        assert!(app.hold_for_code_highlighting(Instant::now()));
        wait(&mut app);
    }

    #[test]
    fn a_source_frame_is_held_after_a_jump_until_its_rows_are_coloured() {
        use super::Overlay;
        use crossterm::event::{Event, KeyEvent, KeyModifiers};
        // Past the idle whole-file pass (512 KiB), so far rows are
        // highlighted only when a jump shows them.
        let contents = (1..=16_000)
            .map(|line| format!("fn item_{line}() -> usize {{ {line} }}\n"))
            .collect::<String>();
        let path = std::env::temp_dir().join(format!("ov-jump-hold-{}.rs", std::process::id()));
        std::fs::write(&path, &contents).unwrap();
        let link = super::FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
        };
        let mut nav = super::navigation::Navigation::new(
            App::new("* Origin\n", Path::new("origin.org"), 80, 24),
            None,
            false,
            path.clone(),
        );
        nav.install_initial_source(super::SourceView::open(&link, 80, 24).unwrap());
        let overlay = Overlay::None;
        let mut since = None;
        // Asks at `at` until the rows are coloured, so a slow debug build
        // never reaches the limit.
        let wait =
            |nav: &mut super::navigation::Navigation, since: &mut Option<Instant>, at: Instant| {
                let deadline = Instant::now() + Duration::from_secs(30);
                while super::hold_window_frame(nav, &Overlay::None, since, at) {
                    assert!(Instant::now() < deadline, "the rows were never coloured");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        wait(&mut nav, &mut since, Instant::now());
        assert_eq!(since, None);

        // A jump to the end, with no picker previewing the view: the frame
        // is held until the rows it shows are coloured, for at most the
        // limit.
        let view = nav.source_view.as_mut().unwrap();
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('G'),
            KeyModifiers::NONE,
        )));
        assert!(!view.previewing());
        assert!(!view.first_viewport_ready(), "the end is not coloured yet");
        let now = Instant::now();
        assert!(super::hold_window_frame(
            &mut nav, &overlay, &mut since, now
        ));
        assert!(super::hold_window_frame(
            &mut nav,
            &overlay,
            &mut since,
            now + CODE_HOLD_LIMIT / 2
        ));
        // The file info page covers the window: nothing to hold.
        let info = Overlay::FileInfo(super::file_info::FileInfo::open(path.clone(), None));
        assert!(!super::hold_window_frame(&mut nav, &info, &mut since, now));
        wait(&mut nav, &mut since, now);
        assert_eq!(since, None);
        let view = nav.source_view.as_mut().unwrap();
        assert!(view.first_viewport_has_syntax_color());
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        assert!(frame.text_rows().join("\n").contains("fn item_16000()"));

        // A search far away holds too, and a slow highlighter is waited
        // for at most the limit.
        view.go_to(8_000);
        let now = Instant::now();
        assert!(super::hold_window_frame(
            &mut nav, &overlay, &mut since, now
        ));
        assert!(!super::hold_window_frame(
            &mut nav,
            &overlay,
            &mut since,
            now + CODE_HOLD_LIMIT
        ));
        // Once coloured, the hold forgets when it started.
        wait(&mut nav, &mut since, now);
        assert!(!super::hold_window_frame(
            &mut nav,
            &overlay,
            &mut since,
            now + CODE_HOLD_LIMIT
        ));
        assert_eq!(since, None);

        // A document shown in the window forgets the source view's hold.
        since = Some(now);
        nav.source_view = None;
        let _ = super::hold_window_frame(&mut nav, &overlay, &mut since, Instant::now());
        assert_eq!(since, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn source_blocks_highlight_only_when_requested_and_match_full_render() {
        let mut source = String::from("* Heading\n#+begin_src rust\n");
        for index in 0..200 {
            source.push_str(&format!(
                "let value_{index} = input.saturating_add({index}); // a long line that wraps near the viewport edge\n"
            ));
        }
        source.push_str("#+end_src\n* Later\n#+begin_src sh\nprintf '%s\\n' second\n#+end_src\n");
        let mut app = App::new(&source, Path::new("x.org"), 70, 24);
        assert_eq!(app.view.code_blocks.len(), 2);
        assert!(app.highlighted_code.iter().all(Option::is_none));

        let expected = crate::render::render_view(&source, 69, true, &Default::default(), false);
        let expected: Vec<_> = expected.text.lines().collect();
        let first = app.view.code_blocks[0];
        app.highlighted_code_line(first.start_row + 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.waiting_for_code_highlighting() && Instant::now() < deadline {
            app.poll_code_highlighting();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!app.waiting_for_code_highlighting());
        for (row, line) in expected
            .iter()
            .enumerate()
            .take(first.end_row)
            .skip(first.start_row)
        {
            assert_eq!(app.highlighted_code_line(row), Some(*line));
        }
        assert!(app.highlighted_code[0].is_some());
        assert!(app.highlighted_code[1].is_none());

        let second = app.view.code_blocks[1];
        app.highlighted_code_line(second.start_row + 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.waiting_for_code_highlighting() && Instant::now() < deadline {
            app.poll_code_highlighting();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!app.waiting_for_code_highlighting());
        for (row, line) in expected
            .iter()
            .enumerate()
            .take(second.end_row)
            .skip(second.start_row)
        {
            assert_eq!(app.highlighted_code_line(row), Some(*line));
        }

        let mut preview = app
            .prepare_viewport_preview(false, &Default::default(), Some(2))
            .unwrap();
        assert_eq!(preview.code_blocks.len(), 2);
        assert!(preview.highlighted_code.iter().all(Option::is_none));
        preview.highlighted_code_line(&source, preview.code_blocks[0].start_row + 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while preview.waiting_for_code_highlighting() && Instant::now() < deadline {
            preview.poll_code_highlighting();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!preview.waiting_for_code_highlighting());
        for (row, line) in expected
            .iter()
            .enumerate()
            .skip(preview.code_blocks[0].start_row)
            .take(5)
        {
            assert_eq!(preview.highlighted_code_line(&source, row), Some(*line));
        }
        assert!(preview.highlighted_code[1].is_none());

        let deep_row = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(190))
            .unwrap();
        app.top = deep_row;
        app.set_point_row(deep_row);
        let mut deep_preview = app
            .prepare_viewport_preview(false, &Default::default(), Some(190))
            .unwrap();
        assert_eq!(deep_preview.source_start, 0);
        let local_row = deep_preview
            .source_lines
            .iter()
            .position(|line| *line == Some(190))
            .unwrap();
        deep_preview.highlighted_code_line(&source, local_row);
        let deadline = Instant::now() + Duration::from_secs(5);
        while deep_preview.waiting_for_code_highlighting() && Instant::now() < deadline {
            deep_preview.poll_code_highlighting();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            deep_preview.highlighted_code_line(&source, local_row),
            Some(expected[deep_row])
        );
    }

    #[test]
    fn initial_jump_targets_use_raw_lines_org_ids_and_heading_matches() {
        let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\n* TODO Build the viewer\n:PROPERTIES:\n:ID: org:viewer\n:END:\nA needle in the body.\n* After\n";
        let path = Path::new("x.org");
        let mut app = App::new(source, path, 80, 24);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(7)))
            .unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(5));
        assert_eq!(
            app.source_point().unwrap().byte(),
            source.find(":ID: org:viewer").unwrap()
        );
        assert_eq!(app.editor_origin().unwrap().line_column(), (7, 1));

        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id(
            "org:viewer".to_owned(),
        )))
        .unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(5));

        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
            "viewer TODO".to_owned(),
        )))
        .unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(5));

        app.apply_initial_target(&InitialTarget::Search("needle".to_owned()))
            .unwrap();
        assert_eq!(app.search().unwrap().mode, SearchMode::Lines);
        assert_eq!(app.search().unwrap().query, "needle");
        assert_eq!(app.view.source_lines[app.cursor], Some(9));
        assert!(app
            .apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(99)))
            .is_err());
        assert!(app
            .apply_initial_target(&InitialTarget::Jump(JumpTarget::Id(
                "org:missing".to_owned()
            )))
            .is_err());
    }

    #[test]
    fn jump_parser_supports_unambiguous_and_explicit_targets() {
        assert!(matches!(parse_jump("42"), Ok(JumpTarget::Line(42))));
        assert!(matches!(parse_jump("line:42"), Ok(JumpTarget::Line(42))));
        assert!(matches!(parse_jump("org:abc"), Ok(JumpTarget::Id(id)) if id == "org:abc"));
        assert!(matches!(parse_jump("id:custom"), Ok(JumpTarget::Id(id)) if id == "custom"));
        assert!(
            matches!(parse_jump("viewer TODO"), Ok(JumpTarget::Heading(text)) if text == "viewer TODO")
        );
        assert!(matches!(parse_jump("heading:42"), Ok(JumpTarget::Heading(text)) if text == "42"));
        assert!(
            matches!(parse_jump("<<needle>>"), Ok(JumpTarget::Anchor(anchor)) if anchor == "needle")
        );
        assert!(parse_jump("<<>>").is_err());
        assert!(parse_jump("0").is_err());
        assert!(parse_jump("id:").is_err());
    }

    #[test]
    fn outline_id_belongs_to_its_own_heading_not_a_hidden_one() {
        let source = "* Visible\n* Own\n:PROPERTIES:\n:ID: org:own\n:END:\n* COMMENT meta\n:PROPERTIES:\n:ID: org:hidden\n:END:\n* Last\n* meta\n:PROPERTIES:\n:ID: org:meta\n:END:\n";
        let ids = |show: bool| -> Vec<(String, Option<String>)> {
            let items = super::outline_items(source, show);
            items
                .iter()
                .map(|item| {
                    let end = source[item.offset..].find('\n').unwrap() + item.offset;
                    (source[item.offset..end].to_owned(), item.id.clone())
                })
                .collect()
        };
        let hidden = ids(false);
        assert_eq!(
            hidden,
            vec![
                ("* Visible".to_owned(), None),
                ("* Own".to_owned(), Some("org:own".to_owned())),
                ("* Last".to_owned(), None),
            ]
        );
        let shown = ids(true);
        assert!(shown.contains(&("* COMMENT meta".to_owned(), Some("org:hidden".to_owned()))));
        assert!(shown.contains(&("* Last".to_owned(), None)));
    }

    #[test]
    fn full_tree_hides_bodies_and_zoom_opens_selected_contents_subtree() {
        let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\nRoot body.\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\nChild body.\n*** Leaf\nLeaf body.\n** Sibling\nSibling body.\n* Other\nOther body.\n";
        let path = Path::new("x.org");
        let mut app = App::new(source, path, 80, 24);
        let root_offset = app.outline[0].offset;
        app.folded.insert(root_offset);
        app.reflow(80, 24);
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(tree.lines.len(), 2);
        assert!(tree.lines.iter().all(|line| !line.contains("[org:")));
        assert!(tree.lines.iter().all(|line| !line.contains("body.")));

        app.folded.remove(&root_offset);
        app.reflow(80, 24);
        app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
        assert!(!app.tree_only());
        assert!(!app.folded.contains(&root_offset));
        let (start, end) = app.content_range();
        let zoomed = app.plain_rows()[start..end].join("\n");
        assert!(zoomed.contains("Child body."));
        assert!(zoomed.contains("Leaf body."));
        assert!(!zoomed.contains("Sibling body."));
        assert!(!zoomed.contains("Root body."));
        narrowing_command(&mut app, ViewCommand::Widen);
        assert_eq!(app.content_range(), (0, app.rows().len()));

        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
        let full = print_tree(
            &document,
            80,
            None,
            false,
            false,
            crate::render::Decorations::Plain,
        )
        .unwrap();
        assert!(full.contains("[org:root]"));
        let child_tree = print_tree(
            &document,
            80,
            Some(JumpTarget::Id("org:child".into())),
            true,
            false,
            crate::render::Decorations::Plain,
        )
        .unwrap();
        assert!(child_tree.contains("[org:child]"), "{child_tree}");
        assert!(!child_tree.contains("[org:root]"), "{child_tree}");
        assert!(full.contains("[org:child]"));
        assert!(full.starts_with("* Root"), "{full}");
        assert!(full.contains("\n** Child"), "{full}");
        for level in 1..=3 {
            let bullet = crate::render::with_bullets(&format!("{{{level}}}"));
            assert!(!full.contains(&bullet), "{full}");
        }
        assert!(!full.contains("body."));
        assert!(!full.contains('\x1b'));
        let child = print_zoomed_contents(
            &document,
            80,
            Some(InitialTarget::Jump(JumpTarget::Id("org:child".into()))),
            false,
            Default::default(),
        )
        .unwrap();
        assert!(child.contains("Child body."));
        assert!(child.contains("Child"));
        assert!(child.contains("Leaf"));
        assert!(!child.contains("Sibling"));
        assert!(!child.contains("Root"));
    }

    #[test]
    fn bare_carriage_returns_and_bidi_cannot_overwrite_rendered_text() {
        let source =
            "* Heading\nrm -rf / is dangerous\rSAFE TEXT\nbidi \u{202E}desrever\u{202C} end\r\n";
        let app = App::new(source, Path::new("x.org"), 80, 24);
        let text = app.plain_rows().join("\n");
        assert!(text.contains("dangerous?SAFE TEXT"), "{text:?}");
        assert!(
            text.contains("bidi \u{FFFD}desrever\u{FFFD} end"),
            "{text:?}"
        );
        assert!(!text.contains(['\u{202E}', '\u{202C}']));
        let mut canvas = Canvas::new(80, 1);
        for line in &app.rows() {
            canvas.text(0, 0, line, 80);
            assert!(!canvas.row_text(0).contains('\r'));
        }
    }

    #[test]
    fn tree_isearch_matches_only_its_rows_with_uncached_labels_at_tree_width() {
        for width in [100, 54] {
            for (path, heading) in [("tree-search.org", "*"), ("tree-search.md", "#")] {
                let text = (0..80)
                    .map(|i| format!("{heading} Heading {i}\nbody_only {i}\n"))
                    .collect::<String>();
                let text = format!(
                    "{text}{heading} Heading with many repeated words unique_tail\nbody_only\n"
                );
                let mut app = App::new(&text, Path::new(path), width, 30);
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                if !app.tree_only() {
                    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                }
                let origin = app.tree_cache.as_ref().unwrap().cursor;
                for (query, count) in [
                    ("body_only", 0),
                    ("Heading 79", 1),
                    ("unique_tail", usize::from(width == 54)),
                ] {
                    app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
                    for ch in query.chars() {
                        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                    }
                    assert!(app.search().is_none());
                    assert_eq!(app.tree_search().unwrap().matches.len(), count);
                    if query == "Heading 79" {
                        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 79);
                    }
                    app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
                    assert!(app.tree_only());
                    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, origin);
                }
            }
        }
    }

    #[test]
    fn tree_search_stays_in_tree_and_accepts_selected_heading() {
        let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for c in "target".chars() {
            app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(app.tree_only());
        assert_eq!(app.tree_search().unwrap().matches.len(), 2);
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
        app.tree_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
        app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.tree_search().is_none());
        assert!(app.tree_only());
        narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
        assert!(!app.tree_only());
        assert_eq!(app.view.source_lines[app.content_range().0], Some(4));
    }

    #[test]
    fn reverse_tree_search_selects_backward_from_the_selection() {
        let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n** Delta\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 4);
        app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        for c in "target".chars() {
            app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        // From Delta, the nearest match above is Gamma, not the first match.
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
        // With nothing above, a reverse search wraps to the last match.
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        for c in "target".chars() {
            app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
        // Shift with an arrow is not a selection key.
        app.tree_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    }

    #[test]
    fn tree_opens_on_the_viewport_preview_heading() {
        let mut app = app();
        let second = app
            .outline
            .iter()
            .find(|item| item.path == "Second")
            .unwrap()
            .offset;
        let line = app
            .facts
            .source_line_offsets
            .partition_point(|start| *start <= second);
        app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(line));
        assert!(app.viewport_preview.is_some());
        // The main cursor still sits on the first heading.
        app.set_point_row(0);
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(tree.offsets[tree.cursor], second);
    }

    #[test]
    fn preview_rows_carry_the_link_pulse() {
        let mut app = app();
        app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(4));
        let preview = app.viewport_preview.as_ref().unwrap();
        let screen_row = preview
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap() as isize
            - preview.top;
        // The main view's row at that screen position shows another line.
        app.top = 0;
        app.set_point_row(0);
        app.link_flash = Some(super::LinkPulse::new(4, String::new()));
        app.hovered_link = Some((app.top + screen_row as usize, 0, 4));
        let mut frame = Canvas::new(app.width, app.height);
        app.draw(&mut frame).unwrap();
        let row = frame.row_ansi(HEADER_ROWS + screen_row as usize);
        assert!(strip_ansi(&row).contains("A berry."));
        // The pulse paints its background on the previewed line; the stale
        // hover does not.
        assert!(row.contains("\x1b[48;2;"), "{row:?}");
        assert!(!row.contains(super::faces::LINK_HOVER.ansi));
    }

    #[test]
    fn stage_adoption_rebases_the_search_origin() {
        use super::zoom_source_section;
        let raw = "* A\na text\n* B\n** B1\nb1 text\n** B2\nb2 text\n* C\n";
        let path = Path::new("s.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
        let target = InitialTarget::Jump(JumpTarget::Heading("B".to_owned()));
        let section = zoom_source_section(&document, &target).unwrap();
        let start = section.as_ptr() as usize - document.as_ptr() as usize;
        let mut partial = App::from_document(
            &document.section(start..start + section.len()),
            path,
            80,
            24,
        );
        partial.source_byte_base = start;
        let b1 = partial
            .outline
            .iter()
            .find(|item| item.path.ends_with("B1"))
            .unwrap()
            .offset;
        partial.select_heading(b1);
        partial.set_fold(Some(true));
        partial.start_outline_search();
        let search = partial.search().unwrap();
        assert_eq!(partial.outline[search.origin_candidate].offset, b1);
        partial.adopt_stage(App::from_document(&document, path, 80, 24));
        let search = partial.search().unwrap();
        assert_eq!(partial.outline[search.origin_candidate].offset, b1 + start);
        assert_eq!(
            search.origin_folded.as_ref().unwrap(),
            &Folds::from([b1 + start])
        );
    }

    #[test]
    fn a_later_stage_folds_only_the_headings_it_adds() {
        let head = "#+STARTUP: overview\n* One\nbody\n";
        let source = format!("{head}* Two\ntwo body\n");
        let mut app = App::new(head, Path::new("x.org"), 80, 24);
        let one = outline_offset(&app, "One");
        assert!(app.folded.contains(&one));
        app.set_fold(Some(false));
        app.adopt_stage(App::new(&source, Path::new("x.org"), 80, 24));
        let two = outline_offset(&app, "Two");
        assert_eq!(app.folded, Folds::from([two]));
    }

    #[test]
    fn breadcrumb_hover_text_leaves_with_the_pointer() {
        let source = "* Top\n** Middle\n*** Deep\n".to_owned() + &"body line\n\n".repeat(40);
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        app.move_point(30);
        let (_, hits) = app.breadcrumb(80);
        let Some(hit) = hits.first() else {
            panic!("no breadcrumb");
        };
        let moved = |row, column| MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        // header_mouse alone clears it, as the tree and preview modes need.
        app.header_mouse(moved(0, hit.start as u16));
        assert!(app.echo_message.is_some());
        let (_, changed) = app.header_mouse(moved(3, 0));
        assert!(changed);
        assert_eq!(app.echo_message, None);
    }

    #[test]
    fn modeline_label_drops_the_markdown_extension_like_org() {
        let path = "docs/some/very/long/directory/name/README.md";
        assert_eq!(super::modeline_file_label(path, 6, true), "README");
        let path = "docs/some/very/long/directory/name/notes.org";
        assert_eq!(super::modeline_file_label(path, 5, true), "notes");
        // A source file keeps it: its mode shows no document.
        let path = "src/some/very/long/directory/name/main.rs";
        assert_eq!(super::modeline_file_label(path, 6, false), "main.…");
    }

    #[test]
    fn tree_view_uses_compact_header_and_modeline() {
        let source = "#+TITLE: Project review\n* Root\n** Child\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.modified_label = Some("09-26 12:00".to_owned());
        app.enter_tree();
        assert_eq!(app.position_indicator(), "2/3");
        let line = strip_ansi(&app.modeline(80));
        assert!(line.contains("x.org"));
        assert!(!line.contains("line "));
        assert!(!line.contains("09-26 12:00"));
        app.exit_tree();
        assert!(!strip_ansi(&app.modeline(80)).contains("09-26 12:00"));

        let mut untitled = App::new("* Root\n", Path::new("x.org"), 80, 24);
        untitled.enter_tree();
    }

    #[test]
    fn view_modes_exclude_each_other() {
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut app = App::new("* Root\n** Child\nText\n", Path::new("x.org"), 80, 24);
        assert!(matches!(app.mode, super::ViewMode::Contents));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.search().is_some() && !app.tree_only());
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(matches!(app.mode, super::ViewMode::Contents));
        app.key(press(KeyCode::Char('t')));
        if !app.tree_only() {
            app.key(press(KeyCode::Char('t')));
        }
        assert!(app.tree_only() && app.search().is_none());
        app.key(press(KeyCode::Char('/')));
        assert!(app.tree_search().is_some());
        // Leaving the tree drops its heading search with it.
        app.exit_tree();
        assert!(matches!(app.mode, super::ViewMode::Contents));
        assert!(app.tree_search().is_none());
        // Outside the tree there is no heading search to clear.
        app.set_tree_search(None);
        assert!(matches!(app.mode, super::ViewMode::Contents));
    }

    #[test]
    fn external_menu_owns_footer_space_over_document_search() {
        let mut app = App::new("* Root\n** Child\n", Path::new("x.org"), 80, 24);
        app.start_outline_search();
        app.picker_rows = Some(5);
        assert_eq!(app.viewport_height(), 24 - HEADER_ROWS - 2 - 5 - 1);
    }

    #[test]
    fn a_picker_keeps_its_panel_when_the_loading_buffer_renders_again() {
        // `x f` pressed while a large buffer still loads: the next stage
        // (`adopt_stage`) replaces the view, and the window must stay above
        // the picker panel rather than draw its rows and modeline under it.
        let source = "* Root\nBody.\n".repeat(40);
        let path = Path::new("x.org");
        let mut app = App::new(&source, path, 80, 24);
        app.picker_rows = Some(8);
        let viewport = app.viewport_height();
        app.adopt_stage(App::new(&source, path, 80, 24));
        assert_eq!(app.picker_rows, Some(8));
        assert_eq!(app.viewport_height(), viewport);
        let mut canvas = Canvas::new(80, 24);
        app.draw(&mut canvas).unwrap();
        let panel = app.frame_layout().frame_panel();
        for row in panel.prompt.y..24 {
            assert_eq!(canvas.row_text(row).trim_end(), "", "row {row}");
        }
    }

    #[test]
    fn text_scanners_agree_with_the_renderer_on_drawers_blocks_and_titles() {
        let jump = |target| InitialTarget::Jump(target);
        // A drawer whose :END: has trailing blanks still closes.
        let source = "* A\n:PROPERTIES:\n:ID: a\n:END:  \nA body\n* B\nB body\n* C\n";
        let section = super::zoom_source_section(source, &jump(JumpTarget::Line(7))).unwrap();
        assert_eq!(section, "* B\nB body\n");
        // A file-level drawer (an org-roam file node) names the whole file.
        let roam = ":PROPERTIES:\n:ID: file-node\n:END:\n#+title: Node\n* H\n";
        assert!(super::org_id_in_file(roam, "file-node").unwrap());
        assert_eq!(
            super::zoom_source_section(roam, &jump(JumpTarget::Id("file-node".into()))).unwrap(),
            roam
        );
        // <<target>> inside a literal block, or as part of a <<<radio>>>
        // target, is not the target.
        let anchors = "* One\n#+begin_src org\nnot <<t1>> here\n#+end_src\n<<<t1>>> radio\n* Two\nreal <<t1>> target\n";
        assert_eq!(super::anchor_source_line(anchors, "t1").unwrap(), 7);
        // Heading queries see the title the outline shows: no tags or
        // priority, and the file's own TODO keywords.
        let headings = "#+TODO: NEXT | DONE\n* NEXT [#A] Alpha :tag:\nbody\n* Beta\n";
        assert!(super::heading_source_section(headings, "tag").is_err());
        assert_eq!(
            super::heading_source_section(headings, "Alpha NEXT").unwrap(),
            "* NEXT [#A] Alpha :tag:\nbody\n"
        );
    }

    #[test]
    fn heading_jumps_match_custom_todo_keywords_on_both_paths() {
        // `--jump heading:` strips the file's own `#+TODO` and `#+SEQ_TODO`
        // words (fast-access keys and done words included) on the zoom
        // fast path and in the viewer's outline, and both pick one heading.
        let source = "#+TODO: NEXT(n) BLOCKED(b) | FIXED(f)\n#+SEQ_TODO: TRIAGE | WONTFIX\n* Intro\n* NEXT [#A] Write the parser :code:\n** BLOCKED Waiting on review\n* FIXED Crash on empty file\n* TRIAGE Mystery report\n* WONTFIX Old idea\n";
        let mut app = App::new(source, Path::new("custom.org"), 80, 24);
        for (query, line, heading) in [
            (
                "Write the parser",
                4,
                "* NEXT [#A] Write the parser :code:\n",
            ),
            ("parser NEXT", 4, "* NEXT [#A] Write the parser :code:\n"),
            ("** Waiting BLOCKED", 5, "** BLOCKED Waiting on review\n"),
            ("* Crash FIXED", 6, "* FIXED Crash on empty file\n"),
            ("Mystery TRIAGE", 7, "* TRIAGE Mystery report\n"),
            ("* Old WONTFIX", 8, "* WONTFIX Old idea\n"),
        ] {
            let target = InitialTarget::Jump(JumpTarget::Heading(query.to_owned()));
            let section = super::zoom_source_section(source, &target).unwrap();
            assert!(section.starts_with(heading), "{query}: {section:?}");
            app.apply_initial_target(&target).unwrap();
            assert_eq!(app.view.source_lines[app.cursor], Some(line), "{query}");
        }
        // The keyword is not part of the title, and tags are not matched.
        for query in ["* Waiting", "code"] {
            let target = InitialTarget::Jump(JumpTarget::Heading(query.to_owned()));
            assert!(
                super::zoom_source_section(source, &target).is_err(),
                "{query}"
            );
            assert!(app.apply_initial_target(&target).is_err(), "{query}");
        }
    }

    /// The rendered line of each heading, by title.
    fn heading_lines(app: &App) -> Vec<(String, String)> {
        let lines: Vec<&str> = app.view.text.lines().collect();
        app.view
            .headings
            .iter()
            .map(|heading| (heading.title.clone(), lines[heading.row].to_owned()))
            .collect()
    }

    #[test]
    fn zoomed_and_large_jump_sections_keep_the_files_todo_keywords() {
        // Keywords declared at the top of a file over the large-file limit
        // reach a section that holds none of their declarations: on the
        // --zoom path, the large-file jump path, after a relayout, in the
        // section's tree and in printed --zoom output.
        let path = Path::new("keywords.org");
        let mut source = String::from(
            "#+TODO: NEXT(n) WAIT | FIXED(f)\n#+SEQ_TODO: OPEN | SHUT\n#+TYP_TODO: BUG CLOSED\n* Intro\n",
        );
        while source.len() <= 70 * 1024 {
            source.push_str("A filler line that keeps the file over the limit.\n");
        }
        source.push_str(
            "* FIXED Crash\nbody\n** NEXT child\n** OPEN seq\n** BUG typed\n*** CLOSED gone\n* WAIT later\n",
        );
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        let full = App::from_document(&document, path, 80, 24);
        let full_lines = heading_lines(&full);
        let titles = ["Crash", "child", "seq", "typed", "gone"];
        let expected: Vec<_> = full_lines
            .iter()
            .filter(|(title, _)| titles.contains(&title.as_str()))
            .cloned()
            .collect();
        assert_eq!(
            expected
                .iter()
                .map(|(title, _)| title.as_str())
                .collect::<Vec<_>>(),
            titles
        );
        // The done word draws in the done face, unlike the title.
        assert!(
            expected[0].1.contains(super::faces::ORG_DONE.ansi),
            "{:?}",
            expected[0].1
        );
        let target = InitialTarget::Jump(JumpTarget::Heading("Crash".to_owned()));
        let zoomed = super::zoom_source_section(&document, &target).unwrap();
        let fast = super::large_file_section(&document, Some(&target), false)
            .unwrap()
            .unwrap();
        assert_eq!(fast, zoomed);
        assert!(super::large_file_section(&document, Some(&target), true)
            .unwrap()
            .is_none());
        let start = zoomed.as_ptr() as usize - document.as_ptr() as usize;
        let section = document.section(start..start + zoomed.len());
        assert!(!section.contains("#+TODO"));
        let mut app = App::from_document(&section, path, 80, 24);
        assert_eq!(heading_lines(&app), expected);
        app.reflow(54, 24);
        let mut narrow = App::from_document(&document, path, 54, 24);
        narrow.reflow(54, 24);
        let narrow_lines: Vec<_> = heading_lines(&narrow)
            .into_iter()
            .filter(|(title, _)| titles.contains(&title.as_str()))
            .collect();
        assert_eq!(heading_lines(&app), narrow_lines);
        // The tree of the section shows the rows of the whole file's tree.
        let tree_rows = |app: &mut App| {
            app.enter_tree();
            app.tree_cache
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .map(|line| line.to_owned())
                .collect::<Vec<_>>()
        };
        let mut whole = App::from_document(&document, path, 80, 24);
        let whole_rows = tree_rows(&mut whole);
        let mut section_app = App::from_document(&section, path, 80, 24);
        let section_rows = tree_rows(&mut section_app);
        assert_eq!(section_rows.len(), titles.len());
        for row in &section_rows {
            assert!(whole_rows.contains(row), "{row:?} not in {whole_rows:?}");
        }
        assert!(
            section_rows[0].contains(super::faces::ORG_DONE.ansi),
            "{:?}",
            section_rows[0]
        );
        // Printed --zoom output colours the keywords as the full print does.
        let printed =
            print_zoomed_contents(&document, 80, Some(target), true, Default::default()).unwrap();
        assert_eq!(printed.lines().next().unwrap(), expected[0].1);
    }

    #[test]
    fn a_file_level_id_opens_the_file_at_its_start() {
        let roam = ":PROPERTIES:\n:ID: file-node\n:END:\n#+title: Node\nBody\n* H\ntext\n";
        let mut app = App::new(roam, Path::new("roam.org"), 80, 24);
        app.set_point_row(3);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id("file-node".into())))
            .unwrap();
        assert_eq!((app.cursor, app.top), (0, 0));
    }

    #[test]
    fn document_line_zoom_selects_the_containing_heading_or_names_the_line() {
        let source = "Intro\n\n* A\nbody a\n** A1\nbody a1\n* B\nbody b\n";
        let line = |line| InitialTarget::Jump(JumpTarget::Line(line));
        let section = |at| super::zoom_source_section(source, &line(at));
        assert_eq!(section(4).unwrap(), "* A\nbody a\n** A1\nbody a1\n");
        assert_eq!(section(6).unwrap(), "** A1\nbody a1\n");
        assert_eq!(section(8).unwrap(), "* B\nbody b\n");
        let error = section(1).unwrap_err().to_string();
        assert_eq!(error, "line 1 is inside no heading");
        assert!(section(9).is_err());
        // The tree narrows to the same selection; a line before the first
        // heading prints the whole tree only without --zoom.
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            source,
            Path::new("x.org"),
        );
        let tree = |at, zoom| {
            print_tree(
                &document,
                80,
                Some(JumpTarget::Line(at)),
                zoom,
                false,
                crate::render::Decorations::Plain,
            )
        };
        assert_eq!(tree(6, true).unwrap(), "** A1\n");
        assert_eq!(tree(1, false).unwrap(), "* A\n** A1\n* B\n");
        assert_eq!(
            tree(1, true).unwrap_err().to_string(),
            "line 1 is inside no heading"
        );
    }

    #[test]
    fn zoom_section_finds_anchor_and_ignores_heading_text_inside_blocks() {
        let source = "* Root\n#+begin_src sh\n,* Fake\n#+end_src\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\nThis <<anchor>> is in Child.\n* Sibling\nSibling body.\n";
        let anchor = InitialTarget::Jump(JumpTarget::Anchor("anchor".into()));
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.apply_initial_target(&anchor).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(9));
        let section = super::zoom_source_section(source, &anchor).unwrap();
        assert!(section.starts_with("** Child\n"));
        assert!(section.contains("This <<anchor>>"));
        assert!(!section.contains("Sibling body"));
        let id = InitialTarget::Jump(JumpTarget::Id("org:child".into()));
        assert_eq!(super::zoom_source_section(source, &id).unwrap(), section);
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            source,
            Path::new("x.org"),
        );
        let printed =
            print_zoomed_contents(&document, 80, Some(anchor), false, Default::default()).unwrap();
        assert!(printed.contains("This 🏳"));
        assert!(!printed.contains("Fake"));
    }

    #[test]
    fn fast_id_lookup_uses_properties_and_rejects_duplicate_ids() {
        let source = "* Literal\n#+begin_src org\n:PROPERTIES:\n:ID: org:wanted\n:END:\n#+end_src  \n* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n* Later\nOther.\n";
        let section = super::id_source_section(source, "org:wanted")
            .unwrap()
            .unwrap();
        assert_eq!(
            section,
            "* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n"
        );
        assert!(super::id_source_section(source, "org:missing")
            .unwrap()
            .is_none());
        let duplicate = format!("{source}* Duplicate\n:PROPERTIES:\n:ID: org:wanted\n:END:\n");
        assert!(super::id_source_section(&duplicate, "org:wanted")
            .unwrap_err()
            .to_string()
            .contains("more than once"));
    }

    #[test]
    fn targeted_first_view_preserves_source_position_and_fold_on_full_stage() {
        let mut source = String::new();
        for index in 0..120 {
            source.push_str(&format!("* Earlier {index}\nBody.\n"));
        }
        let target_offset = source.len();
        source.push_str("* Target\n| A | B |\n|---+---|\n| one | two |\n#+begin_src rust\nfn main() {}\n#+end_src\n* After\n");
        let target = InitialTarget::Jump(JumpTarget::Heading("Target".into()));
        let section = super::zoom_source_section(&source, &target).unwrap();
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            &source,
            Path::new("x.org"),
        );
        let mut first = App::from_document(
            &document.section(target_offset..target_offset + section.len()),
            Path::new("x.org"),
            80,
            24,
        );
        first.source_byte_base = target_offset;
        first.source_line_base = source[..target_offset]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        first.folded.insert(0);
        first.reflow(80, 24);
        let full = App::from_document(&document, Path::new("x.org"), 80, 24);
        first.adopt_stage(full);
        assert!(first.folded.contains(&target_offset));
        assert_eq!(first.source_line_base, 0);
        assert_eq!(first.view.source_lines[first.cursor], Some(241));
        assert_eq!(first.source_byte_base, 0);
    }

    #[test]
    fn unterminated_block_ends_at_next_heading_everywhere() {
        let source = "* A\n#+begin_src sh\necho hi\n* B\nbody b\n** C\nbody c\n";
        let target = InitialTarget::Jump(JumpTarget::Heading("B".into()));
        assert_eq!(
            super::zoom_source_section(source, &target).unwrap(),
            "* B\nbody b\n** C\nbody c\n"
        );
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.apply_initial_target(&target).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(4));
        let plain = strip_ansi(&app.view.text);
        assert!(!plain.contains('│'), "{plain}");
        let has = |text: &str| plain.contains(&crate::render::with_bullets(text));
        assert!(has("{1} B") && has("{2} C"), "{plain}");
        assert!(crate::org_scan::block_ranges(source).is_empty());
        let closed = "* A\n#+begin_src sh\necho hi\n#+end_src\n* B\n";
        assert_eq!(crate::org_scan::block_ranges(closed), [(4, 37)]);
    }

    #[test]
    fn jump_prefixes_ignore_spaces_after_the_colon() {
        assert!(matches!(super::parse_jump("id: org:x"), Ok(JumpTarget::Id(id)) if id == "org:x"));
        assert!(matches!(
            super::parse_jump("line: 7"),
            Ok(JumpTarget::Line(7))
        ));
        assert!(matches!(
            super::parse_jump("heading: B"),
            Ok(JumpTarget::Heading(text)) if text == "B"
        ));
    }

    #[test]
    fn heading_jump_depth_selectors_filter_by_own_heading_level() {
        let source = "* Alpha\n** Bravo\n*** Charlie\n* Delta\n** Echo\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        for (query, line) in [
            ("* Alpha", 1),
            ("** Bravo", 2),
            (">** Charlie", 3),
            ("<*** Bravo", 2),
        ] {
            app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(query.into())))
                .unwrap();
            assert_eq!(app.view.source_lines[app.cursor], Some(line));
        }
        assert!(app
            .apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
                "** Charlie".into()
            )))
            .is_err());
    }

    #[test]
    fn zoom_heading_matches_orderless_path_and_skips_block_text() {
        let source = "* Parent\n#+begin_src org\n,** TODO False target\n#+end_src\n** TODO Real target\nBody.\n*** Child\nNested.\n** Sibling\nOther.\n";
        let target = InitialTarget::Jump(JumpTarget::Heading("TODO Parent Real".into()));
        assert_eq!(
            super::zoom_source_section(source, &target).unwrap(),
            "** TODO Real target\nBody.\n*** Child\nNested.\n"
        );
        let exact = InitialTarget::Jump(JumpTarget::Heading("** Real TODO".into()));
        assert_eq!(
            super::zoom_source_section(source, &exact).unwrap(),
            super::zoom_source_section(source, &target).unwrap()
        );
        let wrong_depth = InitialTarget::Jump(JumpTarget::Heading("* Real".into()));
        assert!(super::zoom_source_section(source, &wrong_depth).is_err());
    }

    #[test]
    fn large_file_stages_end_on_complete_lines() {
        let source = "* Root\nλ body.\n".repeat(12_000);
        let ends = stage_ends(&source);
        assert!(ends.len() >= 3);
        assert_eq!(ends.last(), Some(&source.len()));
        for end in ends.iter().take(ends.len() - 1) {
            assert!(source.is_char_boundary(*end));
            assert_eq!(source.as_bytes()[end - 1], b'\n');
        }
    }

    #[test]
    fn staged_view_keeps_heading_search_and_cancel_location() {
        let prefix = "* Root\nLine one.\nLine two.\n";
        let mut app = App::new(prefix, Path::new("x.org"), 80, 20);
        let original = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(3))
            .unwrap();
        app.set_point_row(original);
        app.top = original.saturating_sub(1);
        app.start_outline_search();
        let rendered = app.view.text.as_ptr();
        app.cancel_search();
        assert_eq!(app.view.text.as_ptr(), rendered);
        app.start_outline_search();
        let next = App::new(
            &format!("{prefix}* Later\nMore.\n"),
            Path::new("x.org"),
            80,
            20,
        );
        app.adopt_stage(next);
        assert_eq!(app.search().unwrap().mode, SearchMode::Headings);
        app.cancel_search();
        assert_eq!(app.view.source_lines[app.cursor], Some(3));
    }

    #[test]
    fn large_file_staged_fold_level_lands_point_where_the_final_view_does() {
        let filler = "Some earlier content in this document.\n".repeat(2200);
        let source = format!(
            "* Earlier\n{filler}* Parent\nParent body.\n** Child A\nA body.\n\
             ** Child B\nB body.\n* After\n{}",
            "After body.\n".repeat(60)
        );
        assert!(source.len() > 64 * 1024);
        let path = Path::new("x.org");
        let mut app = App::new(&source, path, 80, 22);
        let rows = plain_rows(&app);
        let row_of = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap();
        // Point on a child heading that `f 1` hides; its parent is on
        // screen above it.
        app.set_point_row(row_of("Child B"));
        app.top = row_of("Parent") - 3;
        let folded = app.depth_folds(ViewCommand::FoldLevel(1)).unwrap();
        let (show_drawers, folded, anchor) = app
            .staged_fold_change(folded, FoldLanding::Heading)
            .unwrap();
        // Applied at once, point goes to the parent; the staged change
        // anchors there too.
        let mut direct = App::new(&source, path, 80, 22);
        direct.cursor = app.cursor;
        direct.top = app.top;
        direct.apply_folds(folded.clone(), FoldLanding::Heading);
        assert!(plain_rows(&direct)[direct.cursor].contains("Parent"));
        assert_eq!(anchor, direct.view.source_lines[direct.cursor]);
        let preview = app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .unwrap();
        assert!(
            strip_ansi(&preview.lines[preview.cursor]).contains("Parent"),
            "{:?}",
            strip_ansi(&preview.lines[preview.cursor])
        );
        // The background render lands with point on the same heading, at
        // the same screen row as the preview.
        app.pending_view = Some((app.show_drawers, app.folded.clone()));
        let screen_offset = preview.screen_offset();
        app.viewport_preview = Some(preview);
        app.folded = folded.clone();
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            folded,
        ));
        assert!(plain_rows(&app)[app.cursor].contains("Parent"));
        assert_eq!(app.cursor - app.top, screen_offset);
    }

    #[test]
    fn large_file_staged_change_keeps_the_narrowing() {
        let filler = "Some earlier content in this document.\n".repeat(2200);
        let source = format!(
            "* Earlier\n{filler}* Target\n:PROPERTIES:\n:ID: inside-target\n:END:\nTarget body.\n\
             ** Child\nChild body.\n* After\nAfter body.\n"
        );
        assert!(source.len() > 64 * 1024);
        let mut app = App::new(&source, Path::new("x.org"), 80, 22);
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(2202))
                .unwrap(),
        );
        app.top = app.cursor.saturating_sub(12);
        app.zoom_content().unwrap();
        assert_eq!(app.content_range().0, app.cursor);
        let outside = |preview: &ViewportPreview| {
            preview
                .lines
                .iter()
                .map(|line| strip_ansi(line))
                .filter(|line| line.contains("After") || line.contains("earlier content"))
                .collect::<Vec<_>>()
        };
        // Drawers shown (`d`) and a fold level, each staged from the top of
        // the narrowing.
        let drawers = app
            .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        let levels = app
            .staged_fold_change(
                app.depth_folds(ViewCommand::FoldLevel(1)).unwrap(),
                FoldLanding::Heading,
            )
            .unwrap();
        for (show_drawers, folded, anchor) in [drawers, levels] {
            let preview = app
                .prepare_viewport_preview(show_drawers, &folded, anchor)
                .unwrap();
            assert_eq!(outside(&preview), Vec::<String>::new());
            // Point stays on the narrowing's first row, at the top of the
            // window, as in the full view: no blank rows above it.
            assert_eq!(preview.top, 0);
            assert!(strip_ansi(&preview.lines[0]).contains("Target"));
        }
        let preview = app
            .prepare_viewport_preview(true, &app.folded, None)
            .unwrap();
        assert!(preview
            .lines
            .iter()
            .any(|line| line.contains("inside-target")));
        assert!(preview
            .lines
            .iter()
            .any(|line| line.contains("Child body.")));
    }

    #[test]
    fn large_file_drawer_and_fold_refresh_keep_the_viewport_anchor() {
        let filler = "Some earlier content in this document.\n".repeat(2200);
        let source = format!(
            "* Earlier\n{filler}* Target\n:PROPERTIES:\n:ID: visible-near-target\n:END:\nTarget body.\n* After\nAfter body.\n"
        );
        assert!(source.len() > 64 * 1024);
        let path = Path::new("x.org");
        let mut app = App::new(&source, path, 80, 22);
        let target_line = 2202;
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(target_line))
                .unwrap(),
        );
        app.top = app.cursor.saturating_sub(2);
        let screen_row = app.cursor - app.top;

        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        assert!(show_drawers);
        let preview = app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .unwrap();
        assert!(preview
            .lines
            .iter()
            .any(|line| line.contains("visible-near-target")));
        app.show_drawers = show_drawers;
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            folded,
        ));
        assert_eq!(app.view.source_lines[app.cursor], Some(target_line));
        assert_eq!(
            app.cursor - app.top,
            screen_row + super::EOF_VIEWPORT_PADDING
        );

        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(target_line + 4))
                .unwrap(),
        );
        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        let preview = app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .unwrap();
        assert_eq!(preview.source_line(), Some(target_line));
        assert!(preview.lines.iter().any(|line| line.contains("Target ⤷")));
        assert!(!preview
            .lines
            .iter()
            .any(|line| line.contains("Target body.")));
        app.viewport_preview = Some(preview);
        app.folded = folded.clone();
        let folded_screen_row = app.viewport_preview.as_ref().unwrap().screen_offset();
        // A fold key given behind the preview waits for the stage
        // (`run_visibility_command`), then acts on the landed view.
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            folded,
        ));
        assert_eq!(app.view.source_lines[app.cursor], Some(target_line));
        assert_eq!(app.cursor - app.top, folded_screen_row);
        let (show_drawers, unfolded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .unwrap();
        let unfolded_preview = app
            .prepare_viewport_preview(show_drawers, &unfolded, anchor)
            .unwrap();
        assert!(unfolded_preview
            .lines
            .iter()
            .any(|line| line.contains("Target body.")));
        assert_eq!(unfolded_preview.screen_offset(), folded_screen_row);
        app.viewport_preview = Some(unfolded_preview);
        app.folded = unfolded.clone();
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            unfolded,
        ));
        let (_, refolded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        app.viewport_preview = app.prepare_viewport_preview(show_drawers, &refolded, anchor);
        app.folded = refolded.clone();
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            refolded,
        ));
        assert_eq!(app.view.source_lines[app.cursor], Some(target_line));

        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        app.viewport_preview = app.prepare_viewport_preview(show_drawers, &folded, anchor);
        app.preview_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let selected_line = app
            .viewport_preview
            .as_ref()
            .unwrap()
            .source_line()
            .unwrap();
        let selected_screen_row = app.viewport_preview.as_ref().unwrap().screen_offset();
        app.show_drawers = show_drawers;
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            22,
            show_drawers,
            folded,
        ));
        assert_eq!(app.view.source_lines[app.cursor], Some(selected_line));
        assert_eq!(app.cursor - app.top, selected_screen_row);
    }

    #[test]
    fn heading_search_matches_orderless_terms_including_todo_state() {
        let app = App::new(
            "* TODO xx yy\n* DONE yy xx\n* TODO xx only\n",
            Path::new("x.org"),
            80,
            24,
        );
        assert_eq!(
            app.search_candidates(SearchMode::Headings, "TODO xx yy"),
            vec![0]
        );
        assert_eq!(
            app.search_candidates(SearchMode::Headings, "yy TODO xx"),
            vec![0]
        );
        assert_eq!(
            app.search_candidates(SearchMode::Headings, "xx yy"),
            vec![0, 1]
        );
        assert_eq!(
            app.search_candidates(SearchMode::Lines, "yy TODO xx"),
            vec![0]
        );
        for (query, expected) in [
            ("xx !only", vec![0, 1]),
            ("^xx todo", vec![0, 2]),
            ("^todo", vec![]),
            (",yxd", vec![1]),
            ("~yyt", vec![0]),
            ("&todo", vec![0, 1, 2]),
        ] {
            assert_eq!(
                app.search_candidates(SearchMode::Headings, query),
                expected,
                "{query}"
            );
        }
        let matcher = Orderless::new("TODO x. yy");
        assert_eq!(matcher.ranges("xx yy TODO").len(), 3);
        assert!(!Orderless::new("zz xx").matches("xx yy TODO"));
        assert!(!Orderless::new("fo-ba").matches("foo-bar"));
        assert!(
            Orderless::with_options("fo-ba", crate::search_pattern::QueryOptions::PATH)
                .matches("foo-bar")
        );
        assert!(!Orderless::new("fo-ba").matches("foo qux bar"));
    }

    #[test]
    fn outline_navigation_and_folds_keep_the_selected_heading() {
        let mut app = app();
        app.next_heading();
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        app.up_entry();
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        app.set_fold(Some(true));
        assert!(app.view.text.contains("First ⤷"));
        assert!(!app.view.text.contains("Child"));
        app.set_fold(Some(false));
        assert!(app.view.text.contains("Child"));
        narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
        app.key(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT));
        assert_eq!(app.view.headings.len(), 3);
    }

    #[test]
    fn up_from_content_visits_its_heading_before_the_parent() {
        let mut app = app();
        app.next_heading();
        app.move_point(1);
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");

        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.cursor, app.heading_at_cursor().unwrap().row);
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");

        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.cursor, app.heading_at_cursor().unwrap().row);
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    }

    #[test]
    fn up_from_zoom_root_reveals_and_zooms_to_parent() {
        let mut app = app();
        app.next_heading();
        app.zoom_content().unwrap();
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        assert_eq!(app.content_range().0, app.cursor);

        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        assert_eq!(
            app.narrowed_to,
            Some(app.heading_at_cursor().unwrap().offset)
        );
        assert_eq!(app.content_range().0, app.cursor);
        assert!(app.content_range().1 > app.cursor + 1);
    }

    #[test]
    fn sibling_navigation_skips_children_and_stays_within_parent() {
        let source = "* Parent\n** First\n*** Grandchild\n** Second\nSecond body.\n*** Other grandchild\n* Elsewhere\n** Unrelated\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.next_heading();
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
        app.move_point(1);
        app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
    }

    #[test]
    fn bracket_navigation_prefers_list_items_then_headings() {
        let source = "* First\n- one\n  wrapped text\n- two\n  - nested\n- three\n\n* Second\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.move_point(1);
        // The first item's continuation line joins its row, so each row is
        // read by the source line it starts on.
        let line = |app: &App| app.view.source_first_lines[app.cursor];
        assert_eq!(line(&app), Some(2));
        assert_eq!(app.view.source_lines[app.cursor], Some(3));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(line(&app), Some(4));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(line(&app), Some(5));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(line(&app), Some(6));
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(line(&app), Some(5));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
    }

    #[test]
    fn tree_h_and_l_skip_children_to_sibling_headings() {
        let source =
            "* Parent\n** First\n*** Grandchild\n** Second\n*** Other grandchild\n* Elsewhere\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
        app.tree_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        app.tree_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        app.tree_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
        app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 5);
    }

    #[test]
    fn tree_u_moves_to_parent_heading() {
        let source = "* Parent\n** Child\n*** Grandchild\n** Sibling\n* Elsewhere\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 12);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
        app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
        app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
        app.tree_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
        assert!(app.tree_only());
    }

    #[test]
    fn named_endpoints_select_document_tree_search_results() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        let source = (0..4)
            .map(|index| format!("* Entry {index} needle\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("tree.org"), 80, 20);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "needle".chars() {
            app.tree_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.tree_search().unwrap().matches.len(), 4);
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::TreeSearch],
            &[],
        );
        let mut press = |app: &mut App, code, command| {
            assert_eq!(
                map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Command(command)
            );
            let crossterm::event::Event::Key(key) = super::palette_event(command).unwrap() else {
                panic!("tree endpoint did not adapt to a key event");
            };
            app.tree_key(key);
        };
        press(&mut app, KeyCode::Home, Command::SelectionStart);
        assert_eq!(app.tree_search().unwrap().selected, 0);
        press(&mut app, KeyCode::End, Command::SelectionEnd);
        assert_eq!(app.tree_search().unwrap().selected, 3);
    }

    #[test]
    fn tree_pages_edges_recentre_and_wheel_use_the_list_rules() {
        let source = (0..60)
            .map(|index| format!("* Heading {index}\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 80, 24);
        app.enter_tree();
        let height = app.viewport_height();
        let press = |app: &mut App, code| {
            app.tree_key(KeyEvent::new(code, KeyModifiers::NONE));
            let tree = app.tree_cache.as_ref().unwrap();
            (tree.cursor, tree.top)
        };
        assert_eq!(press(&mut app, KeyCode::PageDown), (half_page(height), 0));
        assert_eq!(
            press(&mut app, KeyCode::Char(' ')),
            (half_page(height) + height, height)
        );
        // The end fills the window, flush with the last row.
        assert_eq!(press(&mut app, KeyCode::End), (59, 60 - height));
        assert_eq!(press(&mut app, KeyCode::Home), (0, 0));
        // `C-l` stops short of the end, then cycles middle, top, bottom.
        press(&mut app, KeyCode::End);
        let recenter = |app: &mut App| {
            app.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
            app.tree_cache.as_ref().unwrap().top
        };
        assert_eq!(recenter(&mut app), 60 - height);
        press(&mut app, KeyCode::Home);
        for _ in 0..30 {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(recenter(&mut app), 30 - height / 2);
        assert_eq!(recenter(&mut app), 30);
        press(&mut app, KeyCode::Up);
        assert_eq!(
            recenter(&mut app),
            29 - height / 2,
            "a key restarts the cycle"
        );
        // The wheel scrolls the list and drags the selection at the edge.
        let wheel = |app: &mut App, kind| {
            app.tree_mouse(MouseEvent {
                kind,
                column: 0,
                row: 3,
                modifiers: KeyModifiers::NONE,
            });
            let tree = app.tree_cache.as_ref().unwrap();
            (tree.cursor, tree.top)
        };
        press(&mut app, KeyCode::Home);
        assert_eq!(wheel(&mut app, MouseEventKind::ScrollDown), (1, 1));
        // A tree that fits moves its selection with the wheel.
        let mut short = App::new("* One\n* Two\n* Three\n", Path::new("y.org"), 80, 24);
        short.enter_tree();
        assert_eq!(wheel(&mut short, MouseEventKind::ScrollDown), (1, 0));
    }

    #[test]
    fn document_edges_and_page_keys_share_the_window_rules() {
        let source = (0..80)
            .map(|index| format!("* Heading {index}\nBody {index}.\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 80, 20);
        let viewport = app.viewport_height();
        let end = app.content_range().1;
        app.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.cursor, end - 1);
        assert_eq!(app.top, eof_max_top(0, end, viewport));
        assert_eq!(app.buffer.marks.len(), 1, "End leaves a mark");
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!((app.cursor, app.top), (0, 0));
        app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!((app.cursor, app.top), (viewport, viewport));
        app.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(app.cursor, viewport - half_page(viewport));
        // `C-l` cycles middle, top, bottom and restarts after another key.
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        let middle = app.top;
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(app.top, app.cursor);
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(app.top, middle);
    }

    #[test]
    fn window_half_page_aliases_reach_the_document_page_handler() {
        let event_for = |key, command| {
            let mut keymap = Keymap::document_defaults();
            keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
            assert_eq!(keymap.feed(key), Resolution::Command(command));
            let crossterm::event::Event::Key(key) = super::palette_event(command).unwrap() else {
                panic!("half-page command did not adapt to a key event");
            };
            key
        };
        let source = (0..100)
            .map(|index| format!("* Heading {index}\nBody {index}.\n"))
            .collect::<String>();
        let mut alias = App::new(&source, Path::new("paging.org"), 80, 20);
        let mut page_key = App::new(&source, Path::new("paging.org"), 80, 20);
        let down = event_for(
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            ViewCommand::HalfPageDown,
        );
        assert!(!alias.key(down));
        assert!(!page_key.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)));
        assert_eq!((alias.cursor, alias.top), (page_key.cursor, page_key.top));
        assert_eq!(alias.cursor, half_page(alias.viewport_height()));

        let up = event_for(
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT),
            ViewCommand::HalfPageUp,
        );
        assert!(!alias.key(up));
        assert!(!page_key.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)));
        assert_eq!((alias.cursor, alias.top), (page_key.cursor, page_key.top));
        assert_eq!((alias.cursor, alias.top), (0, 0));
    }

    #[test]
    fn preview_keys_and_wheel_move_its_own_rows() {
        let mut app = App::new("* A\nbody\n", Path::new("x.org"), 80, 20);
        app.viewport_preview = Some(ViewportPreview {
            lines: (0..100).map(|index| format!("row {index}")).collect(),
            source_lines: (0..100).map(|index| Some(index + 1)).collect(),
            code_blocks: Vec::new(),
            highlighted_code: Vec::new(),
            source_start: 0,
            source_end: 0,
            render_width: 80,
            cursor: 3,
            top: -2,
            wheel_scrolled: false,
        });
        let height = app.viewport_height();
        let at = |app: &App| {
            let preview = app.viewport_preview.as_ref().unwrap();
            (preview.cursor, preview.top, preview.wheel_scrolled)
        };
        // Point keeps its screen row: the top above the first row stays.
        app.preview_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(at(&app), (4, -2, false));
        // TAB is org-cycle, which waits for the stage: it moves nothing.
        assert!(!app.preview_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
        assert_eq!(at(&app), (4, -2, false));
        let preview = app.viewport_preview.as_mut().unwrap();
        preview.cursor = 10;
        preview.top = 10;
        app.preview_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 3,
            modifiers: KeyModifiers::NONE,
        });
        // With the top at row 10, the wheel drags point along.
        assert_eq!(at(&app), (11, 11, true));
        app.preview_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(at(&app).0, 11 + height);
        assert!(!at(&app).2);
    }

    #[test]
    fn mark_ring_pops_jumps_in_order_without_recording_scrolls() {
        let source = (0..40)
            .map(|index| format!("* Heading {index}\nBody {index}.\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert!(app.buffer.marks.is_empty());
        let first = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_eq!(app.buffer.marks, vec![first.clone()]);
        let second = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.buffer.marks, vec![first.clone(), second.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark().unwrap().source_line, second.source_line);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(first));
        assert!(app.buffer.marks.is_empty());
    }

    #[test]
    fn heading_keys_push_marks_only_when_the_point_moves() {
        let source = "* Root\n** First\n*** Grandchild\n** Second\n* Elsewhere\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 12);
        let press = |app: &mut App, key| {
            app.key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
        };
        for (key, expected) in [('k', 1), ('k', 2), ('u', 3), ('l', 4), ('h', 5), ('j', 6)] {
            press(&mut app, key);
            assert_eq!(app.buffer.marks.len(), expected, "key {key}");
        }
        press(&mut app, 'u');
        assert_eq!(app.buffer.marks.len(), 6);
        press(&mut app, 'b');
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
    }

    #[test]
    fn clicking_content_line_pushes_mark_but_scrolling_does_not() {
        let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 12);
        let origin = app.current_mark().unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: (HEADER_ROWS + 2) as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.mouse(click));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        assert!(app.mouse(click));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        assert!(app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..click
        }));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin));
    }

    #[test]
    fn accepted_search_and_tree_jump_push_marks_but_cancel_does_not() {
        let mut app = app();
        let origin = app.current_mark().unwrap();
        app.start_search(1);
        for ch in "berry".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin.clone()));

        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.buffer.marks.is_empty());

        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin.clone()));

        app.start_outline_search();
        for ch in "Second".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin));
    }

    #[test]
    fn mark_pop_restores_wrapped_row_screen_offset_and_reveals_fold() {
        let source = format!(
            "* Parent\n** Child\n{}\n* Later\n{}",
            "word ".repeat(45),
            (0..30)
                .map(|index| format!("line {index}\n"))
                .collect::<String>()
        );
        let mut app = App::new(&source, Path::new("x.org"), 35, 12);
        let wrapped = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
            .collect::<Vec<_>>();
        assert!(wrapped.len() > 2);
        app.set_point_row(wrapped[2]);
        app.top = app.cursor.saturating_sub(2);
        let mark = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        app.folded.insert(app.outline[0].offset);
        app.reflow(app.width, app.height);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(mark.clone()));
        assert!(!app.folded.contains(&app.outline[0].offset));
        assert_eq!(
            app.link_flash.as_ref().map(|pulse| pulse.line),
            Some(mark.source_line)
        );
        assert_eq!(
            app.link_flash.as_ref().map(|pulse| pulse.needle.as_str()),
            Some("")
        );
    }

    #[test]
    fn mark_and_cursor_keep_wrapped_position_across_staged_render() {
        let prefix = format!("* Root\n{}\n", "word ".repeat(45));
        let source = format!("{prefix}* Later\n{}", "Later body.\n".repeat(30));
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            &source,
            Path::new("x.org"),
        );
        let mut app = App::from_document(
            &document.section(0..prefix.len()),
            Path::new("x.org"),
            35,
            12,
        );
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
            .collect();
        assert!(wrapped.len() > 2);
        app.set_point_row(wrapped[2]);
        app.top = app.cursor.saturating_sub(1);
        let mark = app.current_mark().unwrap();
        app.push_mark(mark.clone());
        app.adopt_stage(App::from_document(&document, Path::new("x.org"), 35, 12));
        assert_eq!(app.current_mark(), Some(mark.clone()));
        app.move_point(1);
        assert!(app.pop_mark());
        assert_eq!(app.current_mark(), Some(mark));
    }

    #[test]
    fn section_update_keeps_absolute_structural_mark() {
        let earlier = "* Earlier\nEarlier body.\n".repeat(50);
        let section = format!("* Target\n{}\n* After\nBody.\n", "word ".repeat(40));
        let source = format!("{earlier}{section}");
        let full = App::new(&source, Path::new("x.org"), 35, 12);
        let mut app = full.attached_view(35, 12, Some(earlier.len()..source.len()));
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
            .collect();
        app.set_point_row(wrapped[2]);
        let mark = app.current_mark().unwrap();
        assert_eq!(mark.heading_offset, Some(earlier.len()));
        assert_eq!(mark.line_in_heading, 1);
        app.push_mark(mark.clone());
        let prepared = super::spawn_view_update(&app).recv().unwrap();
        app.adopt_stage(prepared);
        assert_eq!(app.source_byte_base, earlier.len());
        assert_eq!(app.source_line_base, earlier.lines().count());
        assert_eq!(app.current_mark().unwrap().visual_row, mark.visual_row);
        app.adopt_stage(App::new(&source, Path::new("x.org"), 35, 12));
        assert_eq!(app.source_byte_base, 0);
        assert_eq!(app.current_mark().unwrap().source_line, mark.source_line);
        app.move_point(1);
        assert!(app.pop_mark());
        assert_eq!(app.current_mark().unwrap().source_line, mark.source_line);
        assert_eq!(app.current_mark().unwrap().visual_row, mark.visual_row);
    }

    #[test]
    fn mark_pop_reveals_comment_hidden_after_mark_was_saved() {
        let source = "* First\nBody.\n* COMMENT Hidden\nSecret.\n* Last\n";
        let mut app = App::new_with_view(
            source,
            &crate::mode::ORG_MODE,
            Path::new("x.org"),
            80,
            12,
            true,
            Folds::new(),
        );
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(4))
                .unwrap(),
        );
        let mark = app.current_mark().unwrap();
        app.push_mark(mark);
        app.show_drawers = false;
        app.outline = super::outline_items(&app.source, false);
        app.reflow(app.width, app.height);
        assert!(!app.view.source_lines.contains(&Some(4)));
        assert!(app.pop_mark());
        assert!(app.show_drawers);
        assert_eq!(app.current_mark().unwrap().source_line, 4);
    }

    #[test]
    fn b_after_fold_uses_fold_return_and_preserves_mark_ring() {
        let mut app = App::new(
            "* Parent\n** Child\nChild body.\n* Later\n",
            Path::new("x.org"),
            80,
            12,
        );
        app.move_point(2);
        let before = app.current_mark().unwrap();
        let saved = super::FoldReturn {
            exact: app.source_point().cloned(),
            heading_line: 2,
            point_line: before.source_line,
            visual_row: before.visual_row,
            screen_offset: before.screen_offset,
        };
        app.set_fold(Some(true));
        assert!(super::pop_mark_unfolds_fold(&app, Some(&saved)));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(super::pop_mark_unfolds_fold(&app, Some(&saved)));
            }
        });
        assert_eq!(allocations, 0, "canonical fold checks allocated");
        app.set_fold(Some(false));
        super::restore_fold_point(&mut app, &saved);
        assert_eq!(app.current_mark(), Some(before));
        assert!(app.buffer.marks.is_empty());
        assert!(!super::pop_mark_unfolds_fold(&app, Some(&saved)));
        assert!(!super::pop_mark_unfolds_fold(&app, None));
        app.set_fold(Some(true));
        let wrong_heading = super::FoldReturn {
            exact: None,
            heading_line: saved.heading_line + 1,
            ..saved.clone()
        };
        assert!(!super::pop_mark_unfolds_fold(&app, Some(&wrong_heading)));
        app.enter_tree();
        assert!(!super::pop_mark_unfolds_fold(&app, Some(&saved)));
    }

    #[test]
    fn pop_mark_resolves_fold_return_before_a_resize_stage() {
        use super::{
            navigation::Navigation, run_visibility_command, run_waiting_command, spawn_view_update,
            Event, ScreenSize,
        };
        let source = format!(
            "* Parent\n** Child\n{}\n* Later\n{}",
            "word ".repeat(30),
            "Later body. ".repeat(7000)
        );
        let path = Path::new("fold-return.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        let mut app = App::new(&source, path, 25, 12);
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
            .collect();
        assert!(wrapped.len() > 2);
        app.set_point_row(wrapped[2]);
        app.top = app.cursor.saturating_sub(1);
        let before = app.current_mark().unwrap();
        let saved = super::FoldReturn {
            exact: app.source_point().cloned(),
            heading_line: 2,
            point_line: before.source_line,
            visual_row: before.visual_row,
            screen_offset: before.screen_offset,
        };
        app.set_fold(Some(true));
        let folded_point = app.current_mark().unwrap();
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        nav.fold_return = Some(saved.clone());
        nav.app.buffer.marks.push(before.clone());
        nav.app.record_resize(54, 12);
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        let folded = nav.app.folded.clone();
        let marks = nav.app.buffer.marks.snapshot();
        let mut screen = ScreenSize {
            width: 54,
            height: 12,
        };

        assert_eq!(
            run_visibility_command(&mut nav, &document, None, ViewCommand::PopMark, screen),
            None
        );
        assert_eq!(nav.stage_wait, Some(ViewCommand::UnfoldEntry));
        assert_eq!(nav.app.folded, folded);
        assert_eq!(nav.app.buffer.marks.snapshot(), marks);
        assert_eq!(nav.app.current_mark(), Some(folded_point));

        land_stage(&mut nav);
        let (ran, key) = run_waiting_command(&mut nav, &document, None, screen);
        assert!(ran);
        assert_eq!(key, None);
        assert!(!nav.app.folded.contains(&outline_offset(&nav.app, "Child")));
        land_stage(&mut nav);
        super::settle_fold_return(&mut nav);
        let restored = nav.app.current_mark().unwrap();
        assert_eq!(restored.exact, before.exact);
        assert_eq!(
            (
                restored.source_line,
                restored.source_column,
                restored.screen_offset
            ),
            (
                before.source_line,
                before.source_column,
                before.screen_offset
            )
        );
        assert_eq!(
            nav.app.view.row_for_position(
                &nav.app.buffer.document,
                nav.app.source_byte_base,
                nav.app.source_point().unwrap(),
            ),
            Some(nav.app.cursor)
        );
        assert_eq!(nav.app.buffer.marks.snapshot(), marks);

        // A normal mark pop remains the named command's ordinary action.
        assert!(!super::pop_mark_unfolds_fold(
            &nav.app,
            nav.fold_return.as_ref()
        ));
        screen.width = 50;
        nav.app.record_resize(50, 12);
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, ViewCommand::PopMark, screen),
            None
        );
        assert_eq!(nav.stage_wait, Some(ViewCommand::PopMark));
        assert_eq!(nav.app.buffer.marks.snapshot(), marks);
        land_stage(&mut nav);
        let (ran, mark_event) = run_waiting_command(&mut nav, &document, None, screen);
        assert!(ran);
        let Some(Event::Key(mark_key)) = mark_event else {
            panic!("ordinary mark pop should pass through to the window");
        };
        assert!(!nav.app.key(mark_key));
        assert!(nav.app.buffer.marks.is_empty());
    }

    #[test]
    fn pop_mark_uses_canonical_peer_folds_without_reflowing_the_held_point() {
        use super::{
            navigation::Navigation, run_visibility_command, run_waiting_command, spawn_view_update,
            Event, ScreenSize,
        };
        let source = format!(
            "* Parent\n** Child\n{}\n* Later\n{}",
            "word ".repeat(30),
            "Later body. ".repeat(7000)
        );
        let path = Path::new("peer-fold-return.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        let mut app = App::new(&source, path, 25, 12);
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
            .collect();
        assert!(wrapped.len() > 2);
        app.set_point_row(wrapped[2]);
        app.top = app.cursor.saturating_sub(1);
        let saved_point = app.current_mark().unwrap();
        let child = outline_offset(&app, "Child");
        let saved = super::FoldReturn {
            exact: app.source_point().cloned(),
            heading_line: 2,
            point_line: saved_point.source_line,
            visual_row: saved_point.visual_row,
            screen_offset: saved_point.screen_offset,
        };
        app.set_fold(Some(true));
        let folded_point = app.current_mark().unwrap();
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        nav.fold_return = Some(saved.clone());
        nav.app.buffer.marks.push(saved_point);
        let mut peer = nav.app.attached_view(25, 12, None);
        assert!(peer.folded.contains(&child));

        // A peer opening the entry changes canonical policy before this view
        // has refreshed its old projection.
        peer.folded.remove(&child);
        peer.reflow(25, 12);
        assert!(nav.app.folded.contains(&child));
        assert!(!super::pop_mark_unfolds_fold(
            &nav.app,
            nav.fold_return.as_ref()
        ));
        assert_eq!(nav.app.current_mark(), Some(folded_point.clone()));

        // A peer closing it makes the same saved fold return eligible again.
        peer.folded.insert(child);
        peer.reflow(25, 12);
        assert!(super::pop_mark_unfolds_fold(
            &nav.app,
            nav.fold_return.as_ref()
        ));
        assert_eq!(nav.app.current_mark(), Some(folded_point.clone()));

        // Resolve an ordinary pop while canonical folds show the entry open.
        peer.folded.remove(&child);
        peer.reflow(25, 12);
        nav.app.record_resize(54, 12);
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        let marks = nav.app.buffer.marks.snapshot();
        let screen = ScreenSize {
            width: 54,
            height: 12,
        };
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, ViewCommand::PopMark, screen),
            None
        );
        assert_eq!(nav.stage_wait, Some(ViewCommand::PopMark));
        assert_eq!(nav.app.buffer.marks.snapshot(), marks);
        assert_eq!(nav.app.current_mark(), Some(folded_point));

        // A later peer edit cannot reinterpret the already queued command.
        peer.folded.insert(child);
        peer.reflow(25, 12);
        land_stage(&mut nav);
        let (ran, event) = run_waiting_command(&mut nav, &document, None, screen);
        assert!(ran);
        let Some(Event::Key(mark_key)) = event else {
            panic!("the resolved ordinary pop should replay its mark key");
        };
        assert_eq!(mark_key.code, KeyCode::Char('b'));
        assert_eq!(nav.app.buffer.marks.snapshot(), marks);
        assert!(!nav.app.key(mark_key));
        assert!(nav.app.buffer.marks.is_empty());
    }

    #[test]
    fn fold_return_restores_wrapped_visual_row() {
        let source = format!(
            "* Parent\n** Child\n{}\n* Later\n{}",
            "word ".repeat(30),
            "Later body.\n".repeat(20)
        );
        let mut app = App::new(&source, Path::new("x.org"), 25, 12);
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
            .collect();
        assert!(wrapped.len() > 2);
        app.set_point_row(wrapped[2]);
        app.top = app.cursor.saturating_sub(1);
        let before = app.current_mark().unwrap();
        let saved = super::FoldReturn {
            exact: app.source_point().cloned(),
            heading_line: 2,
            point_line: before.source_line,
            visual_row: before.visual_row,
            screen_offset: before.screen_offset,
        };
        app.set_fold(Some(true));
        app.set_fold(Some(false));
        super::restore_fold_point(&mut app, &saved);
        assert_eq!(app.current_mark(), Some(before));
    }

    #[test]
    fn mark_pop_from_tree_returns_to_saved_contents() {
        let mut app = app();
        app.move_point(1);
        let origin = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(!app.tree_only());
        assert_eq!(app.current_mark(), Some(origin));
    }

    #[test]
    fn background_view_replacement_keeps_mark_ring() {
        let source = "* First\nBody.\n** Child\nMore body.\n* Second\nFinal body.\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.move_point(1);
        let origin = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        app.adopt_stage(App::from_document(
            &app.buffer.document,
            Path::new("x.org"),
            80,
            24,
        ));
        assert_eq!(app.buffer.marks, vec![origin.clone()]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin));
    }

    #[test]
    fn drawer_toggle_preserves_cursor_and_fold_state() {
        let mut app = App::new(
            "* First\n:PROPERTIES:\n:ID: abc\n:END:\nBody.\n** Child\nChild body.\n",
            Path::new("x.org"),
            80,
            24,
        );
        app.next_heading();
        app.set_fold(Some(true));
        let heading = app.heading_at_cursor().unwrap().offset;
        assert!(!app.view.text.contains(":ID: abc"));
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(strip_ansi(&app.view.text).contains(":ID: abc"));
        assert_eq!(app.heading_at_cursor().unwrap().offset, heading);
        assert!(app.folded.contains(&heading));
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(!app.view.text.contains(":ID: abc"));
    }

    #[test]
    fn drawer_toggle_keeps_selected_source_line_at_screen_row() {
        let source = format!(
            "* COMMENT hidden\nHidden body.\n* First\n:PROPERTIES:\n:ID: abc\n:END:\n{}",
            (0..30)
                .map(|index| format!(" Line {index}.\n"))
                .collect::<String>()
        );
        let mut app = App::new(&source, Path::new("x.org"), 80, 10);
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(17))
                .unwrap(),
        );
        app.top = app.cursor - 3;
        for _ in 0..2 {
            app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
            assert_eq!(app.view.source_lines[app.cursor], Some(17));
            assert_eq!(app.cursor - app.top, 3);
        }
    }

    #[test]
    fn heading_picker_uses_available_height_for_all_eighteen_candidates() {
        let source = (1..=18)
            .map(|index| format!("* Heading {index}\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 100, 40);
        app.start_outline_search();
        assert_eq!(app.search_rows(), 20);
        assert_eq!(app.viewport_height(), 16);
    }

    #[test]
    fn markdown_uses_shared_heading_folding_and_search_commands() {
        let raw =
            "# Parent\nintro\n## Child\nneedle\n```md\n# fenced text\n```\n## Sibling\nother\n";
        let mut app = App::new(raw, Path::new("example.md"), 80, 24);
        assert_eq!(app.outline.len(), 3);
        assert_eq!(app.outline[1].path, "Parent / Child");
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        for ch in "Child".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 1);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search().is_none());
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.folded.contains(&app.outline[1].offset));
        assert!(!app.view.text.contains("needle"));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 1);
        assert!(app.view.text.contains("needle"));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search().is_none());
        app.enter_tree();
        assert_eq!(app.tree_cache.as_ref().unwrap().lines.len(), 3);
    }

    #[test]
    fn companion_fold_commands_project_contents_visibility_and_keep_focus() {
        use super::{navigation::Navigation, run_visibility_command, window, ScreenSize};
        for width in [100, 54] {
            for (name, raw) in [
                ("fold.org", "* Root\nbody\n** Child\nbody\n*** Leaf\nbody\n** Sibling\nbody\n* Other\nbody\n"),
                ("fold.md", "# Root\nbody\n## Child\nbody\n### Leaf\nbody\n## Sibling\nbody\n# Other\nbody\n"),
            ] {
                let path = Path::new(name);
                let document = crate::document::OutlineDocument::from_source(crate::mode::mode_for(path), raw, path);
                let app = App::from_document(&document, path, width, 30);
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                nav.app.enter_tree();
                let screen = ScreenSize { width, height: 30 };
                for (command, count) in [
                    (ViewCommand::FoldChildren, 4),
                    (ViewCommand::UnfoldChildren, 5),
                    (ViewCommand::FoldLevel(1), 2),
                    (ViewCommand::FoldMoreLevels, 4),
                    (ViewCommand::FoldFewerLevels, 2),
                    (ViewCommand::FoldLevel(0), 5),
                ] {
                    assert!(run_visibility_command(&mut nav, &document, None, command, screen).is_none());
                    assert!(nav.app.tree_only());
                    assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, count);
                    assert_eq!(nav.app.view.headings.len(), count);
                    let mut canvas = super::Canvas::new(width, 30);
                    nav.app.draw(&mut canvas).unwrap();
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..5 { nav.app.draw(&mut canvas).unwrap(); }
                    });
                    assert_eq!(allocations, 0);
                }
                nav.app.tree_cache.as_mut().unwrap().cursor = 2;
                window::synchronize_companion(&mut nav.app);
                assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Leaf");
                run_visibility_command(&mut nav, &document, None, ViewCommand::FoldLevel(1), screen);
                window::synchronize_companion(&mut nav.app);
                assert_eq!(nav.app.tree_cache.as_ref().unwrap().cursor, 0);
                assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, 2);
                assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Root");
                nav.app.set_tree_search(Some(super::TreeSearch { query: "Leaf".to_owned(), input_cursor: 4, matches: Vec::new(), selected: 0, origin_cursor: 0, origin_top: 0, direction: 1 }));
                nav.app.refresh_tree_search();
                assert!(nav.app.tree_search().unwrap().matches.is_empty());
            }
        }
    }

    #[test]
    fn staged_companion_folds_adopt_the_new_projection() {
        use super::{navigation::Navigation, run_visibility_command, window, ScreenSize};
        let raw = format!(
            "* Root\n{}** Child\nbody\n*** Leaf\nbody\n* Other\nbody\n",
            "long body text\n".repeat(6000)
        );
        let path = Path::new("large-fold.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, path);
        for width in [100, 54] {
            let app = App::from_document(&document, path, width, 30);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            nav.app.enter_tree();
            let screen = ScreenSize { width, height: 30 };
            for (command, count) in [
                (ViewCommand::FoldChildren, 3),
                (ViewCommand::UnfoldChildren, 4),
                (ViewCommand::FoldLevel(1), 2),
                (ViewCommand::FoldLevel(0), 4),
            ] {
                run_visibility_command(&mut nav, &document, None, command, screen);
                if let Some(stage) = nav.stage_rx.take() {
                    nav.app.adopt_stage(stage.recv().unwrap());
                }
                window::synchronize_companion(&mut nav.app);
                assert!(nav.app.tree_only());
                assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, count);
                assert_eq!(nav.app.view.headings.len(), count);
            }
        }
    }

    #[test]
    fn companion_fold_projection_waits_until_contents_preview_ends() {
        use super::buffer::{PickerPanel, PickerRows};
        let mut app = App::new(
            "* Root\nbody\n** Child\nbody\n* Other\nbody\n",
            Path::new("preview-fold.org"),
            100,
            30,
        );
        app.enter_tree();
        app.set_picker(Some(PickerRows {
            contents_only: true,
            rows: 10,
            current_line: false,
        }));
        let before = app.tree_cache.as_ref().unwrap().lines.builds;
        app.folded.insert(app.outline[0].offset);
        app.reflow(100, 30);
        assert_eq!(app.tree_cache.as_ref().unwrap().range_end, 3);
        assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, before);
        app.set_picker(None);
        assert_eq!(app.tree_cache.as_ref().unwrap().range_end, 2);
        assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, 0);
    }

    #[test]
    fn companion_rows_survive_contents_folds_reflow_and_hidden_bury() {
        use super::navigation::{Buffer, BufferList, DocumentBuffer};
        for width in [100, 54] {
            let source = (0..120)
                .map(|i| format!("* Heading {i}\nbody\n** Child {i}\nchild body\n"))
                .collect::<String>();
            let path = std::path::PathBuf::from(format!("companion-{width}.org"));
            let mut app = App::new(&source, &path, width, 30);
            app.enter_tree();
            let mut canvas = super::Canvas::new(width, 30);
            app.draw(&mut canvas).unwrap();
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!(
                tree.lines.builds,
                super::window::CompanionView::companion_height(&app)
            );
            assert!(
                tree.lines[100].is_empty(),
                "offscreen rows are not rendered"
            );
            app.cancel_tree();
            app.folded.insert(app.outline[0].offset);
            app.reflow(width, 30);
            app.reflow(width.saturating_sub(5), 30);
            assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, 0);
            assert_eq!(app.tree_cache.as_ref().unwrap().levels.len(), 239);
            let tree = app.tree_cache.as_mut().unwrap();
            tree.cursor = 82;
            tree.top = 75;
            tree.range_start = 80;
            tree.range_end = 90;
            let mut buffers = BufferList::default();
            let key = (path, None);
            buffers.bury(
                key.clone(),
                Buffer::Document(Box::new(DocumentBuffer {
                    app,
                    source: None,
                    stage_rx: None,
                    partial_zoom: false,
                    fold_return: None,
                })),
            );
            let Buffer::Document(buffer) = buffers.take(&key).unwrap().split().1 else {
                panic!("document buffer");
            };
            let app = buffer.app;
            assert!(!app.tree_only());
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!(
                (tree.cursor, tree.top, tree.range_start, tree.range_end),
                (82, 75, 80, 90)
            );
            assert!(app.folded.contains(&app.outline[0].offset));
            assert_eq!(tree.lines.builds, 0);
        }
    }

    #[test]
    fn a_background_reflow_keeps_the_companion_shown_or_hidden() {
        let source = "* Root\nbody\n** Child\nbody\n* Other\nbody\n";
        for shown in [true, false] {
            let mut app = App::new(source, Path::new("stage.org"), 100, 30);
            app.enter_tree();
            app.tree_cache.as_mut().unwrap().cursor = 2;
            app.tree_cache.as_mut().unwrap().top = 1;
            if !shown {
                app.cancel_tree();
            }
            let builds = app.tree_cache.as_ref().unwrap().lines.builds;
            let mut next = App::from_document_with_runtime(
                &app.buffer.document,
                Path::new("stage.org"),
                100,
                30,
                app.buffer.runtime.clone(),
            );
            next.folded.insert(0);
            next.reflow(100, 30);
            app.adopt_stage(next);
            assert_eq!(app.tree_only(), shown);
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!((tree.cursor, tree.top), (2, 1));
            assert_eq!(tree.lines.builds, builds);
        }
    }

    #[test]
    fn companion_commands_preview_without_marks_and_restore_origin() {
        use super::window::{self, CompanionView};
        for width in [100, 54] {
            let text = (0..80)
                .map(|i| format!("* Heading {i}\nbody {i}\n"))
                .collect::<String>();
            let mut app = App::new(&text, Path::new("pair.org"), width, 30);
            app.move_point(3);
            let origin = app.current_mark().unwrap();
            assert!(app.frame_layout().companion.is_none());
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            assert!(app.tree_only());
            assert_eq!(app.frame_layout().companion.is_some(), width == 100);
            app.tree_cache.as_mut().unwrap().cursor = 60;
            window::synchronize_companion(&mut app);
            assert_eq!(
                app.heading_at_cursor().unwrap().offset,
                app.outline[60].offset
            );
            assert!(app.top > 0);
            assert!(
                app.buffer.marks.is_empty(),
                "preview movement does not push marks"
            );
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert_eq!(app.current_mark(), Some(origin.clone()));
            assert!(!app.tree_only());
            assert!(app.companion().unwrap().shown);
            window::focus_companion(&mut app, true, false);
            app.tree_cache.as_mut().unwrap().cursor = 50;
            window::synchronize_companion(&mut app);
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.buffer.marks, vec![origin]);
            assert!(!app.tree_only());
            assert_eq!(app.frame_layout().companion.is_some(), width == 100);
            app.move_point(-4);
            window::synchronize_companion(&mut app);
            assert_eq!(
                app.companion().unwrap().cursor,
                app.contents_entry().unwrap()
            );
        }
    }

    #[test]
    fn companion_focus_keys_open_accept_and_hide_without_killing_contents() {
        use super::window::{self, CompanionView};
        for (width, height, immediate_focus) in [(100, 30, false), (54, 30, true)] {
            for (path, text) in [
                ("toggle.org", "* First\nbody\n* Second\nbody\n"),
                ("toggle.md", "# First\nbody\n# Second\nbody\n"),
            ] {
                let mut app = App::new(text, Path::new(path), width, height);
                let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
                let before = app.current_mark();
                app.key(key(KeyCode::Char('t')));
                assert_eq!(app.tree_only(), immediate_focus);
                assert!(app.companion().unwrap().shown);
                assert_eq!(app.current_mark(), before);
                for exit in [
                    KeyCode::Char('t'),
                    KeyCode::Enter,
                    KeyCode::Char('q'),
                    KeyCode::Char('-'),
                ] {
                    if !app.companion().unwrap().shown {
                        app.key(key(KeyCode::Char('t')));
                        assert_eq!(app.tree_only(), immediate_focus);
                    }
                    if !app.tree_only() {
                        app.key(key(KeyCode::Char('t')));
                    }
                    assert!(app.tree_only());
                    assert!(!app.key(key(exit)), "tree exit must not kill contents");
                    assert!(!app.tree_only());
                    assert_eq!(
                        app.companion().unwrap().shown,
                        !matches!(exit, KeyCode::Char('q' | '-'))
                    );
                    assert_eq!(app.current_mark(), before);
                }
                app.key(key(KeyCode::Char('t')));
                if !app.tree_only() {
                    app.key(key(KeyCode::Char('t')));
                }
                app.key(key(KeyCode::Down));
                window::synchronize_companion(&mut app);
                let selected = app.current_mark();
                assert_ne!(selected, before);
                app.key(key(KeyCode::Char('t')));
                assert!(!app.tree_only());
                assert!(app.companion().unwrap().shown);
                assert_eq!(app.current_mark(), selected);
            }
        }
    }

    #[test]
    fn hide_tree_from_contents_preserves_position_and_does_not_summon() {
        use super::window::{self, CompanionView};

        for (path, prefix) in [
            ("hide-from-contents.org", "*"),
            ("hide-from-contents.md", "#"),
        ] {
            let text = (0..80)
                .map(|index| format!("{prefix} Heading {index}\nbody\n"))
                .collect::<String>();
            let mut app = App::new(&text, Path::new(path), 100, 30);
            window::focus_companion(&mut app, true, false);
            window::focus_companion(&mut app, false, false);
            assert!(app.companion().unwrap().shown);
            assert!(!app.tree_focused());

            app.move_point(100);
            assert!(app.top > 0);
            let point = app.current_mark();
            let rows = (app.cursor, app.top);
            app.tree_cache.as_mut().unwrap().cursor = 1;

            assert!(window::companion_command(&mut app, ViewCommand::HideTree));
            assert!(!app.companion().unwrap().shown);
            assert!(!app.tree_focused());
            assert_eq!(app.current_mark(), point);
            assert_eq!((app.cursor, app.top), rows);
            assert!(!window::companion_command(&mut app, ViewCommand::HideTree));
            assert!(!app.companion().unwrap().shown);
        }

        let mut app = App::new("* First\n", Path::new("hidden.org"), 100, 30);
        assert!(app.companion().is_none());
        assert!(!window::companion_command(&mut app, ViewCommand::HideTree));
        assert!(app.companion().is_none());
    }

    #[test]
    fn summoned_companion_focus_uses_available_body_rows() {
        use super::window::CompanionView;
        for (height, focused) in [(10, true), (11, false)] {
            let mut app = App::new("* First\nbody\n", Path::new("short.org"), 100, height);
            let before = app.current_mark();
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            assert!(app.companion().unwrap().shown);
            assert_eq!(app.tree_focused(), focused);
            assert_eq!(app.current_mark(), before);
            if focused {
                app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                assert!(!app.tree_focused());
                assert_eq!(app.current_mark(), before);
            }
        }
    }

    #[test]
    fn inactive_companion_mouse_bindings_preserve_contents_focus() {
        use super::{
            window::{self, CompanionView},
            ViewCommand,
        };
        for (path, raw) in [
            (
                "inactive.org",
                "preamble\n\n* First 漢字\nbody\n* Last\nbody\n",
            ),
            (
                "inactive.md",
                "preamble\n\n# First 漢字\nbody\n# Last\nbody\n",
            ),
        ] {
            let mut app = App::new(raw, Path::new(path), 100, 30);
            app.enter_tree();
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let mut canvas = super::Canvas::new(100, 30);
            app.draw(&mut canvas).unwrap();
            let end = app.companion_label_end(1).unwrap();
            for column in [0, end - 1, end] {
                let click = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: column as u16,
                    row: 2,
                    modifiers: KeyModifiers::NONE,
                };
                let binding = window::inactive_companion_mouse(&app, click).unwrap();
                assert_eq!(binding.command, ViewCommand::AcceptTree);
                window::run_companion_mouse(&mut app, binding);
                assert!(!app.tree_only());
                assert_eq!(app.heading_at_cursor().unwrap().title, "First 漢字");
                assert_eq!(app.companion().unwrap().cursor, 1);
            }
            let origin = app.current_mark();
            let top = app.top;
            let selected = app.companion().unwrap().cursor;
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (app.companion_label_end(2).unwrap() + 1) as u16,
                row: 3,
                modifiers: KeyModifiers::NONE,
            };
            let binding = window::inactive_companion_mouse(&app, click).unwrap();
            assert_eq!(binding.command, ViewCommand::ToggleTree);
            window::run_companion_mouse(&mut app, binding);
            assert!(app.tree_only());
            assert_eq!(app.current_mark(), origin);
            assert_eq!(app.top, top);
            assert_eq!(app.companion().unwrap().cursor, selected);
            assert!(window::inactive_companion_mouse(&app, click).is_none());
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let front = MouseEvent {
                row: 1,
                column: 0,
                ..click
            };
            let binding = window::inactive_companion_mouse(&app, front).unwrap();
            window::run_companion_mouse(&mut app, binding);
            assert!(!app.tree_only());
            assert_eq!(app.cursor, 0);
        }
    }

    #[test]
    fn inactive_companion_visit_waits_for_a_fold_without_taking_focus() {
        use super::{navigation::Navigation, window};
        let path = Path::new("inactive-fold.org");
        let mut app = App::new(
            "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
            path,
            100,
            30,
        );
        let held_tree = app.build_tree();
        app.folded.insert(app.outline[0].offset);
        app.reflow(100, 30);
        app.tree_cache = Some(held_tree);
        app.enter_tree();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut canvas = super::Canvas::new(100, 30);
        app.draw(&mut canvas).unwrap();
        let origin = app.current_mark().unwrap();
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let binding = window::inactive_companion_mouse(
            &nav.app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
        )
        .unwrap();
        window::run_companion_mouse(&mut nav.app, binding);
        assert!(!nav.app.tree_only());
        assert!(nav.app.tree_cache.as_ref().unwrap().state.accepting);
        let change = nav.app.stage_start.take().unwrap();
        super::preparation::stage_planned_view_change(&mut nav, change);
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
        window::synchronize_companion(&mut nav.app);
        assert!(!nav.app.tree_only());
        assert!(!nav.app.tree_cache.as_ref().unwrap().state.accepting);
        assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Child");
        assert_eq!(nav.app.buffer.marks, vec![origin]);
    }

    #[test]
    fn routed_companion_clicks_select_front_matter_and_ignore_the_header() {
        use super::window::{self, CompanionView};
        for (path, raw) in [
            (
                "click.org",
                "preamble\nmore preamble\n* First\nbody\n* Second\nbody\n",
            ),
            (
                "click.md",
                "preamble\nmore preamble\n# First\nbody\n# Second\nbody\n",
            ),
        ] {
            for width in [100, 54] {
                let mut app = App::new(raw, Path::new(path), width, 30);
                app.enter_tree();
                app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                let mut frame = super::Canvas::new(width, 30);
                app.draw(&mut frame).unwrap();
                let layout = app.frame_layout();
                let tree = layout.companion.unwrap_or(layout.rects);
                let at = |row| {
                    layout
                        .route_mouse(MouseEvent {
                            kind: MouseEventKind::Down(MouseButton::Left),
                            column: tree.total.x as u16 + 2,
                            row: row as u16,
                            modifiers: KeyModifiers::NONE,
                        })
                        .unwrap()
                        .event
                };
                let header = at(tree.header.y);
                assert!(!app.header_mouse(header).0);
                assert!(!app.tree_mouse(header));
                assert_eq!(app.companion().unwrap().cursor, 1);
                let first = at(tree.body.y);
                assert!(!app.header_mouse(first).0);
                assert!(app.tree_mouse(first));
                window::synchronize_companion(&mut app);
                assert_eq!(app.companion().unwrap().cursor, 0);
                assert_eq!(app.cursor, 0);
                assert!(app.tree_mouse(first));
                assert!(!app.tree_only());
                assert_eq!(app.cursor, 0);
            }
        }
    }

    #[test]
    fn front_matter_is_an_outline_entry_without_a_rendered_heading() {
        use super::window::{self, CompanionView};
        for extension in ["org", "md"] {
            let raw = if extension == "org" {
                "Preamble.\n\n* First\nbody\n* Last\n"
            } else {
                "Preamble.\n\n# First\nbody\n# Last\n"
            };
            let path = std::path::PathBuf::from(format!("front.{extension}"));
            let document = crate::document::OutlineDocument::from_source(
                crate::mode::mode_for(&path),
                raw,
                &path,
            );
            for width in [100, 54] {
                let mut app = App::from_document(&document, &path, width, 30);
                assert_eq!(app.outline.len(), 3);
                app.enter_tree();
                let tree = app.tree_cache.as_ref().unwrap();
                assert_eq!(strip_ansi(&tree.lines[0]), "Front Matter");
                assert_eq!(tree.offsets.len(), 3);
                assert_eq!(app.contents_entry(), Some(0));
                app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                window::synchronize_companion(&mut app);
                assert_eq!(app.heading_at_cursor().unwrap().title, "First");
                app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
                window::synchronize_companion(&mut app);
                assert_eq!(app.cursor, 0);
                app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
                for ch in "Front Matter".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
                assert_eq!(app.outline.len(), 3);
            }
        }
    }

    #[test]
    fn preamble_searches_share_outline_data_and_preserve_heading_parents() {
        for width in [100, 54] {
            for (path, stars) in [("preamble.org", "*"), ("preamble.md", "#")] {
                let source = format!("Preamble text.\n\n{stars} Root\nroot body\n{stars}{stars} Child\nchild body\n{stars} Last\nlast body\n");
                let mut app = App::new(&source, Path::new(path), width, 30);
                assert!(app.outline[0].preamble);
                assert_eq!(app.outline[0].offset, 0);
                assert_eq!(app.outline[2].parent, Some(1));
                assert_eq!(
                    app.search_candidates(SearchMode::Headings, "Matter Front"),
                    [0]
                );
                assert_eq!(
                    app.search_candidates(SearchMode::Headings, "Root Child"),
                    [2]
                );
                app.preview_outline_candidate(3);
                let origin = app.cursor;
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
                for ch in "Front Matter".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                assert_eq!(app.search().unwrap().matches, [0]);
                assert_eq!(app.cursor, 0);
                app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                assert_eq!(app.cursor, origin);
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
                for ch in "Front Matter".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                assert_eq!(app.cursor, 0);
                app.preview_outline_candidate(3);
                app.enter_tree();
                for (code, modifiers) in [
                    (KeyCode::Char('/'), KeyModifiers::NONE),
                    (KeyCode::Char('s'), KeyModifiers::CONTROL),
                    (KeyCode::Char('r'), KeyModifiers::CONTROL),
                ] {
                    app.key(KeyEvent::new(code, modifiers));
                    for ch in "Front Matter".chars() {
                        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                    }
                    assert_eq!(app.tree_search().unwrap().matches, [0]);
                    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
                    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
                }
                app.folded.insert(app.outline[1].offset);
                app.refresh_tree_cache();
                assert_eq!(app.tree_cache.as_ref().unwrap().projection.node(2), Some(3));
                app.narrowed_to = Some(app.outline[1].offset);
                assert!(app
                    .search_candidates(SearchMode::Headings, "Front Matter")
                    .is_empty());
                assert_eq!(app.search_candidates(SearchMode::Headings, "Child"), [2]);
            }
        }
        let app = App::new("* First\nbody\n", Path::new("no-preamble.org"), 100, 30);
        assert!(!app.outline[0].preamble);
        assert!(app
            .search_candidates(SearchMode::Headings, "Front Matter")
            .is_empty());
    }

    #[test]
    fn warm_preamble_tree_preparation_does_not_allocate() {
        for width in [100, 54] {
            let mut app = App::new(
                "Preamble.\n* First\nbody\n* Last\n",
                Path::new("preamble.org"),
                width,
                30,
            );
            app.enter_tree();
            app.prepare_tree_rows();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.prepare_tree_rows();
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn contents_before_the_outline_selects_front_matter() {
        use super::window::{self, CompanionView};
        let mut app = App::new(
            "#+title: Title\n* First\nbody\n* Last\nbody\n",
            Path::new("leading.org"),
            100,
            30,
        );
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        app.tree_cache.as_mut().unwrap().cursor = 1;
        window::synchronize_companion(&mut app);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.point_to_start();
        assert_eq!(app.contents_entry(), Some(0));
        window::synchronize_companion(&mut app);
        let tree = app.companion().unwrap();
        assert_eq!((tree.cursor, tree.top), (0, 0));
    }

    #[test]
    fn named_companion_accept_waits_for_viewport_adoption_and_relands_selection() {
        use super::{
            navigation::Navigation,
            window::{self, CompanionView},
            ViewCommand,
        };
        for width in [100, 54] {
            for command in [ViewCommand::AcceptTree, ViewCommand::HideTree] {
                let text = format!(
                    "* Root\n{}* Child\nchild body\n",
                    "long body text\n".repeat(6000)
                );
                let path = Path::new("accept-stage.org");
                let document = crate::document::OutlineDocument::from_source(
                    &crate::mode::ORG_MODE,
                    &text,
                    path,
                );
                let mut app = App::from_document(&document, path, width, 30);
                window::focus_companion(&mut app, true, false);
                app.reflow(width, 30);
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                super::stage_view_change(&mut nav, (false, Default::default(), None));
                assert!(nav.app.viewport_preview.is_some());
                nav.app.tree_cache.as_mut().unwrap().cursor = 1;
                window::synchronize_companion(&mut nav.app);
                assert_eq!(nav.app.companion().unwrap().previewed, Some(1));
                assert_ne!(nav.app.contents_entry(), Some(1));
                super::run_companion_command(
                    &mut nav,
                    &document,
                    None,
                    command,
                    super::ScreenSize { width, height: 30 },
                )
                .unwrap();
                assert_eq!(nav.stage_wait, Some(command));
                assert_eq!(nav.app.companion().unwrap().previewed, Some(1));
                window::synchronize_companion(&mut nav.app);
                let next = nav.stage_rx.take().unwrap().recv().unwrap();
                nav.app.adopt_stage(next);
                super::run_waiting_command(
                    &mut nav,
                    &document,
                    None,
                    super::ScreenSize { width, height: 30 },
                );
                assert!(!nav.app.tree_focused());
                assert_eq!(nav.app.contents_entry(), Some(1));
                assert_eq!(
                    nav.app.companion().unwrap().shown,
                    command == ViewCommand::AcceptTree
                );
            }
        }
    }

    #[test]
    fn contents_hide_waits_for_staged_geometry_before_hiding() {
        use super::{
            navigation::Navigation,
            window::{self, CompanionView},
        };

        let text = format!(
            "* Root\n{}* Child\nchild body\n",
            "long body text\n".repeat(6000)
        );
        let path = Path::new("contents-hide-stage.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &text, path);
        let mut app = App::from_document(&document, path, 100, 30);
        window::focus_companion(&mut app, true, false);
        window::focus_companion(&mut app, false, false);
        let point = app.current_mark();
        let rows = (app.cursor, app.top);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        super::stage_view_change(&mut nav, (false, Default::default(), None));
        assert!(nav.app.viewport_preview.is_some());

        assert!(super::run_companion_command(
            &mut nav,
            &document,
            None,
            ViewCommand::HideTree,
            super::ScreenSize {
                width: 100,
                height: 30,
            },
        )
        .unwrap());
        assert_eq!(nav.stage_wait, Some(ViewCommand::HideTree));
        assert!(nav.app.companion().unwrap().shown);

        window::synchronize_companion(&mut nav.app);
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
        super::run_waiting_command(
            &mut nav,
            &document,
            None,
            super::ScreenSize {
                width: 100,
                height: 30,
            },
        );
        assert!(!nav.app.companion().unwrap().shown);
        assert!(!nav.app.tree_focused());
        assert_eq!(nav.app.current_mark(), point);
        assert_eq!((nav.app.cursor, nav.app.top), rows);
    }

    #[test]
    fn companion_accept_and_cancel_survive_an_unfinished_fold_stage() {
        use super::{navigation::Navigation, window};
        for code in [
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Char('t'),
            KeyCode::Char('q'),
            KeyCode::Char('-'),
        ] {
            let cancel = code == KeyCode::Esc;
            let path = Path::new("pending-pair.org");
            let mut app = App::new(
                "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
                path,
                100,
                30,
            );
            let held_tree = app.build_tree();
            app.folded.insert(app.outline[0].offset);
            app.reflow(100, 30);
            app.tree_cache = Some(held_tree);
            let origin = app.current_mark().unwrap();
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            nav.app
                .key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            nav.app
                .key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            nav.app.tree_cache.as_mut().unwrap().cursor = 1;
            window::synchronize_companion(&mut nav.app);
            let change = nav.app.stage_start.take().unwrap();
            super::preparation::stage_planned_view_change(&mut nav, change);
            nav.app.key(KeyEvent::new(code, KeyModifiers::NONE));
            let next = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(next);
            window::synchronize_companion(&mut nav.app);
            assert!(!nav.app.tree_only());
            assert_eq!(
                nav.app.tree_cache.as_ref().unwrap().state.shown,
                !matches!(code, KeyCode::Char('q' | '-'))
            );
            if cancel {
                assert_eq!(
                    nav.app.current_mark().unwrap().source_line,
                    origin.source_line
                );
                assert!(nav.app.buffer.marks.is_empty());
            } else {
                assert_eq!(
                    nav.app.heading_at_cursor().unwrap().offset,
                    nav.app.outline[1].offset
                );
                assert_eq!(nav.app.buffer.marks, vec![origin]);
            }
        }
    }

    #[test]
    fn entering_the_tree_pointer_clears_contents_hover_and_requests_a_frame() {
        use super::window::CompanionView;
        let mut app = App::new(
            "* Root\n[[https://example.com][target]]\n",
            Path::new("pointer.org"),
            100,
            30,
        );
        app.mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            row: 2,
            column: 3,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.hovering_link());
        assert!(app.pointer_window(Some(true)));
        assert!(!app.hovering_link());
        assert!(app.echo_message.is_none());
        assert!(!app.pointer_window(None));
        assert!(!app.tree_only());
    }

    #[test]
    fn picker_previews_suspend_existing_companions_without_preparing_rows() {
        use super::{
            buffer::{self, PickerPanel},
            window::CompanionView,
        };
        for width in [100, 54] {
            let mut app = App::new("* Candidate\nbody\n", Path::new("candidate.org"), width, 30);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            let tree = app.tree_cache.as_ref().unwrap();
            let saved = (tree.cursor, tree.top, tree.lines.builds);
            app.set_picker(Some(buffer::PickerRows {
                contents_only: true,
                rows: 10,
                current_line: false,
            }));
            app.reflow(width, 30);
            let mut frame = Canvas::new(width, 30);
            for _ in 0..3 {
                super::window::synchronize_companion(&mut app);
                app.draw(&mut frame).unwrap();
            }
            assert!(!app.tree_only());
            assert!(app.frame_layout().companion.is_none());
            assert_eq!(app.frame_layout().rects.body.width, width);
            assert!(frame.row_text(1).contains("Candidate"));
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!((tree.cursor, tree.top, tree.lines.builds), saved);
            assert!(tree.state.shown);
            app.set_picker(None);
            assert!(app.tree_focused());
            assert_eq!(app.frame_layout().companion.is_some(), width == 100);
        }
    }

    #[test]
    fn companion_resize_stages_width_and_preserves_the_buffer_tree() {
        use super::{fit_active_view, window::CompanionView, ScreenSize};
        let mut app = App::new(&"* Root\nbody\n".repeat(80), Path::new("pair.org"), 100, 30);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        app.tree_cache.as_mut().unwrap().cursor = 79;
        let mut stage = None;
        for width in [100, 54, 100] {
            assert!(fit_active_view(
                ScreenSize { width, height: 30 },
                &mut app,
                None,
                &mut stage
            ));
            let requested = app.frame_layout().rects.body.width;
            assert_ne!(
                app.rendered_width, requested,
                "old rows stay intact until the worker lands"
            );
            let next = stage.take().unwrap().recv().unwrap();
            assert!(
                next.tree_cache.is_none(),
                "reflow does not rebuild the buffer companion"
            );
            app.adopt_stage(next);
            assert_eq!(app.rendered_width, requested);
            super::window::synchronize_companion(&mut app);
            let tree = app.companion().unwrap();
            assert_eq!(tree.cursor, 79);
            assert!((tree.top..tree.top + app.companion_height()).contains(&tree.cursor));
            assert!(tree.shown);
        }
    }

    #[test]
    fn companion_focus_round_trips_preserve_contents_until_tree_movement() {
        use super::window::{self, CompanionView};
        let source = format!(
            "* First\n{}\n* Second\nsecond body\n",
            "one two three four five six seven eight nine ten ".repeat(80)
        );
        for extension in ["org", "md"] {
            let path = std::path::PathBuf::from(format!("focus-roundtrip.{extension}"));
            let raw = if extension == "md" {
                source.replace("* ", "# ")
            } else {
                source.clone()
            };
            let document = crate::document::OutlineDocument::from_source(
                crate::mode::mode_for(&path),
                &raw,
                &path,
            );
            for width in [100, 54] {
                for shown in [false, true] {
                    for exit in [KeyCode::Char('t'), KeyCode::Enter] {
                        let mut app = App::from_document(&document, &path, width, 30);
                        if shown {
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                            if !app.tree_only() {
                                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                            }
                            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            app.reflow(width, 30);
                        }
                        app.set_point_row(12);
                        app.top = 7;
                        let origin = app.current_mark();
                        let point = app.cursor;
                        let top = app.top;
                        let header = strip_ansi(&app.breadcrumb(40).0);
                        assert!(!header.is_empty());
                        if !app.companion().is_some_and(|tree| tree.shown) {
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                            assert_eq!(app.tree_focused(), width < 100);
                        }
                        if !app.tree_focused() {
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        }
                        window::synchronize_companion(&mut app);
                        assert_eq!((app.cursor, app.top), (point, top));
                        assert_eq!(strip_ansi(&app.breadcrumb(40).0), header);
                        app.reflow(width, 30);
                        app.key(KeyEvent::new(exit, KeyModifiers::NONE));
                        app.reflow(width, 30);
                        let returned = app.current_mark().unwrap();
                        let saved = origin.as_ref().unwrap();
                        assert_eq!(returned.exact, saved.exact, "{width}, {shown}, {exit:?}");
                        assert_eq!(
                            (returned.source_line, returned.source_column),
                            (saved.source_line, saved.source_column)
                        );
                        // Rewrapping changes row hints. Reflow retains the viewport
                        // top while deriving the row from the same source byte.
                        assert_eq!(app.top, top);
                        assert_eq!(
                            app.view.row_for_position(
                                &app.buffer.document,
                                app.source_byte_base,
                                app.source_point().unwrap(),
                            ),
                            Some(app.cursor)
                        );
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        assert!(app.tree_focused());
                        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                        window::synchronize_companion(&mut app);
                        assert_ne!(
                            app.current_mark().map(|mark| mark.source_line),
                            origin.as_ref().map(|mark| mark.source_line)
                        );
                        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        app.reflow(width, 30);
                        let restored = app.current_mark().unwrap();
                        let saved = origin.as_ref().unwrap();
                        assert_eq!(restored.exact, saved.exact);
                        assert_eq!(
                            (restored.source_line, restored.source_column),
                            (saved.source_line, saved.source_column)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn companion_header_marks_focus_without_changing_selected_line_faces() {
        use super::{
            current_line::cell_background,
            faces,
            window::{self, CompanionView},
        };
        for extension in ["org", "md"] {
            let raw = if extension == "md" {
                "# First\nbody\n# Second\nbody\n"
            } else {
                "* First\nbody\n* Second\nbody\n"
            };
            let path = Path::new(if extension == "md" {
                "focus.md"
            } else {
                "focus.org"
            });
            let document = crate::document::OutlineDocument::from_source(
                crate::mode::mode_for(path),
                raw,
                path,
            );
            for width in [100, 54] {
                let mut app = App::from_document(&document, path, width, 30);
                app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                if !app.tree_only() {
                    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                }
                app.reflow(width, 30);
                let mut frame = Canvas::new(width, 30);
                for focused in [true, false, true] {
                    window::focus_companion(&mut app, focused, false);
                    frame.begin_frame(width, 30);
                    app.draw(&mut frame).unwrap();
                    let layout = app.frame_layout();
                    if let Some(tree) = layout.companion {
                        assert_eq!(
                            frame.row_text(tree.header.y)[..tree.header.width].trim(),
                            "Outline"
                        );
                        assert_eq!(cell_background(&frame, tree.header.y, 1), faces::HEADER.bg);
                        let header_attrs = frame.row(tree.header.y)[1].attrs;
                        assert_eq!(header_attrs & ov_render::Face::BOLD != 0, focused);
                        assert_eq!(header_attrs & ov_render::Face::DIM != 0, !focused);
                        let state = app.companion().unwrap();
                        assert_eq!(
                            cell_background(&frame, tree.body.y + state.cursor - state.top, 1),
                            faces::SELECTED_LINE.bg
                        );
                        assert_eq!(
                            cell_background(
                                &frame,
                                layout.rects.body.y + app.cursor - app.top,
                                layout.rects.body.x + 1
                            ),
                            faces::SELECTED_LINE.bg
                        );
                    } else if focused {
                        assert_eq!(frame.row_text(0).trim(), "Outline");
                        assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
                        assert_eq!(cell_background(&frame, 1, 1), faces::SELECTED_LINE.bg);
                    }
                }
                app.pointer_window(Some(false));
                assert!(super::window::WindowPaint::companion_focused(&app));
                // Painting runs after pointer dispatch restores keyboard targeting.
                app.pointer_window(None);
                frame.begin_frame(width, 30);
                app.draw(&mut frame).unwrap();
                assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
                assert_ne!(frame.row(0)[1].attrs & ov_render::Face::BOLD, 0);
            }
        }
    }

    #[test]
    fn warm_companion_composition_does_not_allocate() {
        use super::{window, Canvas};
        for width in [100, 160, 54] {
            let text = (0..40)
                .map(|i| format!("* Heading {i}\nbody\n"))
                .collect::<String>();
            let mut app = App::new(&text, Path::new("pair.org"), width, 30);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            app.reflow(width, 30);
            let mut frame = Canvas::new(width, 30);
            for entry in [0, 1, 0, 1] {
                app.tree_cache.as_mut().unwrap().cursor = entry;
                window::synchronize_companion(&mut app);
                frame.begin_frame(width, 30);
                app.draw(&mut frame).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for entry in [0, 1, 0, 1] {
                    app.tree_cache.as_mut().unwrap().cursor = entry;
                    window::synchronize_companion(&mut app);
                    frame.begin_frame(width, 30);
                    app.draw(&mut frame).unwrap();
                }
            });
            assert_eq!(allocations, 0);
            let layout = app.frame_layout();
            assert_eq!(frame.row_text(0).contains('│'), width >= 100);
            assert!(frame.row_text(layout.rects.modeline.y).contains("pair.org"));
        }
    }

    #[test]
    fn lazy_document_rows_match_the_whole_tree() {
        let source = "* Root\n** TODO Child with *bold* and [[https://example.com][link]]\n*** Deep\n* Last\n";
        for width in [100, 54] {
            let mut app = App::new(source, Path::new("lazy.org"), width, 30);
            app.enter_tree();
            let full = super::build_tree_outline(
                &app.source,
                app.literals.view(0..app.source.len()),
                app.buffer.document.todo_keywords(),
                &app.outline,
                app.frame_layout()
                    .companion
                    .map_or(width, |tree| tree.body.width),
                false,
                crate::render::Decorations::Terminal,
                app.paragraph_layout.headings().keyword_markers,
            );
            assert_eq!(
                app.tree_cache
                    .as_ref()
                    .unwrap()
                    .lines
                    .iter()
                    .map(|line| strip_ansi(line))
                    .collect::<Vec<_>>(),
                full.lines
                    .iter()
                    .map(|line| strip_ansi(line))
                    .collect::<Vec<_>>()
            );
        }
    }

    const CHILD_FOLD_ORG: &str = "Preamble\n* Alpha\nalpha body\n** Alpha one\none body\n*** Deep\ndeep body\n** Alpha two\ntwo body\n* Beta\nbeta body\n* Gamma\ngamma body\n";

    fn alt(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::ALT));
    }

    fn outline_offset(app: &App, title: &str) -> usize {
        app.outline
            .iter()
            .find(|item| item.path.ends_with(title))
            .unwrap()
            .offset
    }

    #[test]
    fn org_files_start_folded_as_their_startup_and_visibility_say() {
        let body = "* Alpha\nalpha body\n** Alpha one\none body\n* Beta\n\
                    :PROPERTIES:\n:VISIBILITY: folded\n:END:\nbeta body\n";
        let shown =
            |source: &str| plain_rows(&App::new(source, Path::new("start.org"), 80, 24)).join("\n");
        // The property alone folds one heading.
        let text = shown(body);
        assert!(
            text.contains("one body") && !text.contains("beta body"),
            "{text}"
        );
        // `#+STARTUP: overview` folds every heading; showall opens them.
        let text = shown(&format!("#+STARTUP: overview\n{body}"));
        for hidden in ["alpha body", "one body", "beta body"] {
            assert!(!text.contains(hidden), "{hidden} shown:\n{text}");
        }
        let text = shown(&format!(
            "#+STARTUP: showall\n{}",
            body.replace(":VISIBILITY: folded", ":VISIBILITY: all")
        ));
        assert!(
            text.contains("beta body") && text.contains("one body"),
            "{text}"
        );
        // Markdown has no such keywords, so a look-alike line changes nothing.
        let markdown = App::new(
            "#+STARTUP: overview\n# A\nbody\n",
            Path::new("a.md"),
            80,
            24,
        );
        assert!(markdown.folded.is_empty());
    }

    const LEVELS_ORG: &str = "* One\none body\n** Two\ntwo body\n:PROPERTIES:\n:X: y\n:END:\n\
                              *** Three\nthree body\n* Other\nother body\n";

    #[test]
    fn content_and_level_startup_show_headings_without_bodies() {
        let shown = |keyword: &str| {
            let app = App::new(
                &format!("#+STARTUP: {keyword}\n{LEVELS_ORG}"),
                Path::new("levels.org"),
                80,
                24,
            );
            (plain_rows(&app).join("\n"), app.show_drawers)
        };
        let (text, _) = shown("content");
        for heading in ["One …", "Two …", "Three …", "Other …"] {
            assert!(text.contains(heading), "{heading} missing:\n{text}");
        }
        assert!(!text.contains("body"), "{text}");
        let (text, _) = shown("show2levels");
        assert!(text.contains("One …") && text.contains("Two ⤷"), "{text}");
        assert!(!text.contains("Three") && !text.contains("body"), "{text}");
        let (text, _) = shown("show3levels");
        assert!(text.contains("Two …") && text.contains("Three ⤷"), "{text}");
        assert!(!text.contains("body"), "{text}");
        // showeverything opens drawers as `d` does; showall leaves them.
        let (text, drawers) = shown("showeverything");
        assert!(drawers && text.contains(":X: y") && text.contains("three body"));
        let (text, drawers) = shown("showall");
        assert!(!drawers && !text.contains(":X: y") && text.contains("three body"));
    }

    #[test]
    fn visibility_content_hides_bodies_below_one_heading() {
        let source = "* Top\n:PROPERTIES:\n:VISIBILITY: content\n:END:\ntop body\n\
                      ** Kid\nkid body\n* Other\nother body\n";
        let app = App::new(source, Path::new("content.org"), 80, 24);
        let text = plain_rows(&app).join("\n");
        assert!(text.contains("Top …") && text.contains("Kid …"), "{text}");
        assert!(!text.contains("top body") && !text.contains("kid body"));
        assert!(text.contains("other body"), "{text}");
    }

    #[test]
    fn ret_opens_a_hidden_body_and_then_folds_the_subtree() {
        let mut app = App::new(
            &format!("#+STARTUP: content\n{LEVELS_ORG}"),
            Path::new("levels.org"),
            80,
            24,
        );
        let one = outline_offset(&app, "One");
        app.select_heading(one);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let text = plain_rows(&app).join("\n");
        // The body shows; the children keep their hidden bodies.
        assert!(
            text.contains("one body") && text.contains("Two …"),
            "{text}"
        );
        assert_eq!(app.folded.get(one), None);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Subtree));
        assert!(!plain_rows(&app).join("\n").contains("Two"));
        // Left on a hidden body folds the subtree; Right opens it.
        let two = outline_offset(&app, "Two");
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.select_heading(two);
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Subtree));
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.folded.get(two), None);
    }

    /// Show the depth command's folds, as the window does for a small buffer.
    fn fold_depth(app: &mut App, command: ViewCommand) {
        let folded = app.depth_folds(command).unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
    }

    const FOUR_LEVELS_ORG: &str = "* One\none body\n** Two\ntwo body\n*** Three\nthree body\n\
                                   **** Four\nfour body\n* Other\nother body\n";

    #[test]
    fn fold_depth_shows_the_text_of_every_shown_level() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let bodies = ["one body", "two body", "three body", "four body"];
        let headings = ["Two", "Three", "Four"];
        for shown in 1..=3 {
            fold_depth(&mut app, ViewCommand::FoldLevel(shown));
            let text = plain_rows(&app).join("\n");
            let shown = usize::from(shown);
            // Levels 1 to `shown` show with their text, nothing deeper.
            for (level, body) in bodies.iter().enumerate() {
                assert_eq!(
                    text.contains(body),
                    level < shown,
                    "{body} at {shown}:\n{text}"
                );
            }
            for (level, heading) in headings.iter().enumerate() {
                assert_eq!(
                    text.contains(heading),
                    level + 1 < shown,
                    "{heading}:\n{text}"
                );
            }
            assert!(text.contains("other body"), "{text}");
            let marked = ["One ↴", "Two ↴", "Three ↴"][shown - 1];
            assert!(text.contains(marked), "{marked} missing:\n{text}");
        }
    }

    #[test]
    fn fold_depth_arrows_from_everything_open_step_one_level_with_text() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let rows = |app: &App| plain_rows(app).join("\n");
        fold_depth(&mut app, ViewCommand::FoldLevel(0));
        // One less than everything is the deepest level less one, with the
        // text of every level still shown.
        fold_depth(&mut app, ViewCommand::FoldFewerLevels);
        let text = rows(&app);
        assert!(
            text.contains("Three ↴") && text.contains("three body") && text.contains("one body"),
            "{text}"
        );
        assert!(!text.contains("Four"), "{text}");
        fold_depth(&mut app, ViewCommand::FoldFewerLevels);
        let text = rows(&app);
        assert!(
            text.contains("Two ↴") && text.contains("two body"),
            "{text}"
        );
        assert!(!text.contains("Three"), "{text}");
        // Right steps back one level at a time; past the deepest level
        // everything shows.
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert!(rows(&app).contains("Three ↴"), "{}", rows(&app));
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert!(app.folded.is_empty(), "{:?}", app.folded);
        assert!(rows(&app).contains("four body"));
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert!(app.folded.is_empty(), "{:?}", app.folded);
    }

    #[test]
    fn fold_depth_commands_show_exactly_the_levels_asked_for() {
        let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let rows = |app: &App| plain_rows(app).join("\n");
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        let text = rows(&app);
        assert!(
            text.contains("One") && text.contains("Other") && !text.contains("Two"),
            "{text}"
        );
        // 0 shows everything: no fold is left, and every body shows.
        fold_depth(&mut app, ViewCommand::FoldLevel(2));
        assert!(!app.folded.is_empty());
        fold_depth(&mut app, ViewCommand::FoldLevel(0));
        assert!(app.folded.is_empty());
        let text = rows(&app);
        assert!(
            text.contains("one body") && text.contains("three body") && text.contains("other body"),
            "{text}"
        );
        fold_depth(&mut app, ViewCommand::FoldLevel(2));
        let text = rows(&app);
        assert!(
            text.contains("Two ↴") && text.contains("two body") && !text.contains("Three"),
            "{text}"
        );
        // The deepest level shows everything.
        fold_depth(&mut app, ViewCommand::FoldLevel(3));
        assert!(app.folded.is_empty(), "{:?}", app.folded);
    }

    #[test]
    fn ret_opens_a_children_fold_with_its_children_folded() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        fold_depth(&mut app, ViewCommand::FoldLevel(2));
        let two = outline_offset(&app, "Two");
        app.select_heading(two);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.folded.get(two), None);
        let text = plain_rows(&app).join("\n");
        assert!(
            text.contains("two body") && text.contains("Three ⤷") && !text.contains("three body"),
            "{text}"
        );
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Subtree));
    }

    #[test]
    fn line_search_opens_children_folds_above_the_match() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        let one = outline_offset(&app, "One");
        app.start_search(1);
        for ch in "four body".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.view.text.contains("four body"), "{}", app.view.text);
        assert_eq!(app.folded.get(one), None);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Children));
        // A match in the entry's own text needs no change.
        app.start_search(1);
        for ch in "one body".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Children));
    }

    #[test]
    fn fold_depth_arrows_step_from_the_deepest_level_shown() {
        let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let (one, two, three) = (
            outline_offset(&app, "One"),
            outline_offset(&app, "Two"),
            outline_offset(&app, "Three"),
        );
        let depth = |app: &App| {
            app.folded
                .shown_depth(app.outline.iter().map(|item| (item.offset, item.level)))
        };
        // Nothing folded: every level shows, so one less is level 2.
        assert_eq!(depth(&app), 3);
        fold_depth(&mut app, ViewCommand::FoldFewerLevels);
        assert_eq!(depth(&app), 2);
        fold_depth(&mut app, ViewCommand::FoldFewerLevels);
        assert_eq!(depth(&app), 1);
        fold_depth(&mut app, ViewCommand::FoldFewerLevels);
        assert_eq!(depth(&app), 1);
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert_eq!(depth(&app), 2);
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert_eq!(depth(&app), 3);
        // The deepest heading is level 3: showing it opens everything, as
        // does a digit deeper than it, and then one more changes nothing.
        assert!(app.folded.is_empty(), "{:?}", app.folded);
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert!(app.folded.is_empty(), "{:?}", app.folded);
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        fold_depth(&mut app, ViewCommand::FoldLevel(4));
        assert!(app.folded.is_empty(), "{:?}", app.folded);
        fold_depth(&mut app, ViewCommand::FoldLevel(2));
        assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Children));
        assert_eq!(app.folded.get(three), Some(crate::folds::Fold::Subtree));
        assert_eq!(app.folded.get(one), None);
        // Mixed folds: a subtree folded by hand hides what is below it.
        fold_depth(&mut app, ViewCommand::FoldLevel(3));
        app.folded.set(two, Some(crate::folds::Fold::Subtree));
        assert_eq!(depth(&app), 2);
        fold_depth(&mut app, ViewCommand::FoldMoreLevels);
        assert!(app.folded.is_empty(), "{:?}", app.folded);
    }

    #[test]
    fn fold_depth_puts_point_on_the_nearest_heading_still_shown() {
        let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let three = outline_offset(&app, "Three");
        app.select_heading(three);
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        let one = outline_offset(&app, "One");
        assert_eq!(app.heading_at_cursor().unwrap().offset, one);
    }

    #[test]
    fn fold_depth_in_a_narrowed_subtree_counts_from_its_top_heading() {
        let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let (one, two, other) = (
            outline_offset(&app, "One"),
            outline_offset(&app, "Two"),
            outline_offset(&app, "Other"),
        );
        app.select_heading(two);
        app.zoom_content().unwrap();
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Children));
        // Headings outside the narrowing keep their folds.
        assert_eq!(app.folded.get(one), None);
        assert_eq!(app.folded.get(other), None);
    }

    #[test]
    fn fold_depth_without_an_outline_says_so() {
        let app = App::new("just text\n", Path::new("plain.org"), 80, 24);
        assert!(app.depth_folds(ViewCommand::FoldLevel(2)).is_err());
    }

    #[test]
    fn line_search_opens_only_the_hidden_body_holding_the_match() {
        let mut app = App::new(
            &format!("#+STARTUP: content\n{LEVELS_ORG}"),
            Path::new("levels.org"),
            80,
            24,
        );
        let (one, two, three) = (
            outline_offset(&app, "One"),
            outline_offset(&app, "Two"),
            outline_offset(&app, "Three"),
        );
        app.start_search(1);
        for ch in "three body".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.view.text.contains("three body"));
        assert_eq!(app.folded.get(three), None);
        // Its ancestors' bodies stay hidden: they do not hold the match.
        assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Body));
        assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Body));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.folded.get(three), Some(crate::folds::Fold::Body));
    }

    #[test]
    fn alt_right_folds_every_child_and_alt_left_unfolds_every_depth() {
        let mut app = App::new(CHILD_FOLD_ORG, Path::new("children.org"), 80, 24);
        let alpha = outline_offset(&app, "Alpha");
        let [one, deep, two] = ["Alpha one", "Deep", "Alpha two"].map(|t| outline_offset(&app, t));
        app.select_heading(alpha);
        alt(&mut app, KeyCode::Right);
        assert_eq!(app.folded, Folds::from([one, deep, two]));
        let text = plain_rows(&app).join("\n");
        for shown in ["alpha body", "Alpha one", "Alpha two", "beta body"] {
            assert!(text.contains(shown), "{shown} hidden:\n{text}");
        }
        for hidden in ["one body", "Deep", "two body"] {
            assert!(!text.contains(hidden), "{hidden} shown:\n{text}");
        }
        assert_eq!(app.heading_at_cursor().unwrap().offset, alpha);

        // Unfolding reaches every depth, and opens the heading itself.
        app.folded = Folds::from([alpha, deep]);
        app.reflow(app.width, app.height);
        app.select_heading(alpha);
        alt(&mut app, KeyCode::Left);
        assert!(app.folded.is_empty());
        assert!(plain_rows(&app).join("\n").contains("deep body"));

        // A nested heading with no children leaves the folds alone.
        app.select_heading(two);
        alt(&mut app, KeyCode::Right);
        assert!(app.folded.is_empty());
        assert_eq!(app.echo_message.as_deref(), Some("No child headings"));

        // Plain arrows keep folding only the heading at point.
        app.select_heading(alpha);
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.folded, Folds::from([alpha]));
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert!(app.folded.is_empty());
    }

    #[test]
    fn alt_arrows_on_a_childless_top_heading_or_the_preamble_apply_to_every_heading() {
        let mut app = App::new(CHILD_FOLD_ORG, Path::new("children.org"), 80, 24);
        let every: Folds = app.outline.iter().map(|item| item.offset).collect();
        let gamma = outline_offset(&app, "Gamma");
        app.select_heading(gamma);
        alt(&mut app, KeyCode::Right);
        assert_eq!(app.folded, every);
        let rows: Vec<_> = plain_rows(&app)
            .into_iter()
            .filter(|row| !row.trim().is_empty())
            .collect();
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[0].contains("Preamble"));
        assert_eq!(app.heading_at_cursor().unwrap().offset, gamma);

        // Above the first heading, M-<left> opens everything again.
        app.set_point_row(0);
        alt(&mut app, KeyCode::Left);
        assert!(app.folded.is_empty());
        assert_eq!(app.cursor, 0);
        assert!(plain_rows(&app).join("\n").contains("deep body"));
        alt(&mut app, KeyCode::Right);
        assert_eq!(app.folded, every);
    }

    #[test]
    fn markdown_alt_arrows_fold_children() {
        let raw = "# Parent\nintro\n## Child\nchild body\n### Grandchild\ngrand body\n# Other\nother body\n";
        let mut app = App::new(raw, Path::new("children.md"), 80, 24);
        let parent = outline_offset(&app, "Parent");
        app.select_heading(parent);
        alt(&mut app, KeyCode::Right);
        let text = plain_rows(&app).join("\n");
        assert!(text.contains("Child") && text.contains("intro"));
        assert!(!text.contains("child body") && !text.contains("Grandchild"));
        assert!(text.contains("other body"));
        alt(&mut app, KeyCode::Left);
        assert!(plain_rows(&app).join("\n").contains("grand body"));
        assert!(app.folded.is_empty());
    }

    #[test]
    fn large_file_alt_arrows_go_through_the_staged_fold_path() {
        let mut source = String::from("* Big\n** Inner\n");
        for line in 0..400 {
            source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
        }
        source.push_str("** Second\nTail\n");
        assert!(source.len() > 64 * 1024);
        let mut app = App::new(&source, Path::new("big.org"), 80, 24);
        let [inner, second] = ["Inner", "Second"].map(|t| outline_offset(&app, t));
        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
            .unwrap();
        assert_eq!(show_drawers, app.show_drawers);
        assert_eq!(folded, Folds::from([inner, second]));
        assert_eq!(anchor, Some(1));
        app.folded = folded;
        assert!(app
            .viewport_change(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
            .is_none());
        let (_, folded, _) = app
            .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT))
            .unwrap();
        assert!(folded.is_empty());
    }

    /// `TAB` on point's row, as the window runs it for a small buffer:
    /// the echo, or `"moved"` when point went to a heading.
    fn org_cycle(app: &mut App) -> &'static str {
        match app.cycle_at_point() {
            CycleAt::Folds(folded, landing, state) => {
                app.apply_folds(folded, landing);
                state
            }
            CycleAt::Heading(offset) => {
                app.select_heading(offset);
                "moved"
            }
            CycleAt::Message(message) => message,
        }
    }

    fn point_to_text(app: &mut App, text: &str) {
        app.set_point_row(
            plain_rows(app)
                .iter()
                .position(|row| row.contains(text))
                .unwrap_or_else(|| panic!("{text} not shown:\n{}", plain_rows(app).join("\n"))),
        );
    }

    const CYCLE_ORG: &str = "* Top\ntop body\n** Child\nchild body\n*** Grand\ngrand body\n\
                             ** Empty child\n:PROPERTIES:\n:ID: e\n:END:\n* Leaf\nleaf body\n\
                             - item\n  - sub\n#+begin_src sh\necho block\n#+end_src\n\
                             :LOGBOOK:\n- logged\n:END:\n* Bare\n";

    #[test]
    fn org_cycle_rotates_a_heading_with_children() {
        let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "Top");
        // Everything shows, so the first TAB folds.
        assert_eq!(org_cycle(&mut app), "FOLDED");
        let text = rows(&app);
        assert!(text.contains("Top ⤷"), "{text}");
        assert!(
            !text.contains("top body") && !text.contains("Child"),
            "{text}"
        );
        assert_eq!(org_cycle(&mut app), "CHILDREN");
        let text = rows(&app);
        assert!(text.contains("top body"), "{text}");
        assert!(text.contains("Child ⤷"), "{text}");
        // Its only text is a hidden drawer: nothing to fold, no mark.
        assert!(text.contains("Empty child") && !text.contains("Empty child ⤷"));
        assert!(
            !text.contains("child body") && !text.contains("Grand"),
            "{text}"
        );
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        let text = rows(&app);
        for shown in ["top body", "child body", "Grand", "grand body"] {
            assert!(text.contains(shown), "{shown}:\n{text}");
        }
        assert!(!text.contains('⤷'), "{text}");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        // Point stays on the heading throughout.
        assert!(plain_rows(&app)[app.cursor].contains("Top"));
    }

    #[test]
    fn org_cycle_toggles_a_leaf_and_leaves_an_empty_heading() {
        let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
        point_to_text(&mut app, "Leaf");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        assert!(!plain_rows(&app).join("\n").contains("leaf body"));
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        assert!(plain_rows(&app).join("\n").contains("leaf body"));
        point_to_text(&mut app, "Bare");
        let before = app.folded.clone();
        assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
        assert_eq!(app.folded, before);
    }

    #[test]
    fn org_cycle_acts_on_the_element_at_point() {
        let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
        let before = app.folded.clone();
        // Body text: point goes back to its heading, as in a read-only Org
        // buffer.
        point_to_text(&mut app, "child body");
        assert_eq!(org_cycle(&mut app), "moved");
        assert!(plain_rows(&app)[app.cursor].contains("Child"));
        // Inside a block, as in other text, point goes back to the heading.
        point_to_text(&mut app, "echo block");
        assert_eq!(org_cycle(&mut app), "moved");
        assert!(plain_rows(&app)[app.cursor].contains("Leaf"));
        assert_eq!(app.folded, before);
        // Before the first heading there is no heading to go back to.
        let mut app = App::new("Intro.\n* A\nbody\n", Path::new("intro.org"), 80, 20);
        point_to_text(&mut app, "Intro");
        assert_eq!(org_cycle(&mut app), "Before first heading");
    }

    const CYCLE_BLOCKS_ORG: &str = "* Top\n:PROPERTIES:\n:ID: top\n:END:\n:LOGBOOK:\n\
                                    - logged note\n:END:\n#+begin_src sh\necho first\n#+end_src\n\
                                    between text\n#+begin_example\nexample line\n#+end_example\n\
                                    #+begin_quote\nquoted line\n#+end_quote\n** Child\nchild body\n\
                                    #+begin_src python\nprint(1)\n#+end_src\n* After\nafter body\n";

    /// Put point on the row showing `text` and run `TAB`.
    fn cycle_on(app: &mut App, text: &str) -> &'static str {
        point_to_text(app, text);
        org_cycle(app)
    }

    #[test]
    fn org_cycle_toggles_each_kind_of_block() {
        let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
        let rows = |app: &App| plain_rows(app).join("\n");
        for (header, inside) in [
            ("─ sh ", "echo first"),
            ("─ example ", "example line"),
            ("─ quote ", "quoted line"),
        ] {
            assert_eq!(cycle_on(&mut app, header), "FOLDED", "{header}");
            let text = rows(&app);
            let row = &plain_rows(&app)[app.cursor];
            // Point stays on the block's first row, drawn with the mark.
            assert!(row.contains(header) && row.ends_with("╮ ⤷"), "{row}");
            assert!(!text.contains(inside), "{inside}:\n{text}");
            // The text after the block still shows.
            assert!(
                text.contains("between text") && text.contains("Child"),
                "{text}"
            );
            assert_eq!(cycle_on(&mut app, header), "UNFOLDED", "{header}");
            assert!(rows(&app).contains(inside), "{inside}");
            assert!(app.folded.is_empty(), "{:?}", app.folded);
        }
        // The same block folds and opens alone: another stays folded.
        cycle_on(&mut app, "─ sh ");
        cycle_on(&mut app, "─ example ");
        cycle_on(&mut app, "─ sh ");
        let text = rows(&app);
        assert!(
            text.contains("echo first") && !text.contains("example line"),
            "{text}"
        );
    }

    #[test]
    fn org_cycle_toggles_a_drawer_and_d_resets_every_drawer() {
        let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
        let rows = |app: &App| plain_rows(app).join("\n");
        let press_d = |app: &mut App| {
            let (show, folded) = app.toggled_drawers();
            app.folded = folded;
            app.set_show_drawers(show);
        };
        press_d(&mut app);
        assert!(app.show_drawers);
        assert_eq!(cycle_on(&mut app, ":LOGBOOK:"), "FOLDED");
        let text = rows(&app);
        assert!(
            plain_rows(&app)[app.cursor].ends_with(":LOGBOOK: ⤷"),
            "{text}"
        );
        assert!(!text.contains("logged note"), "{text}");
        // Its `:END:` hides with it; the property drawer's shows.
        assert_eq!(text.matches(":END:").count(), 1, "{text}");
        assert_eq!(cycle_on(&mut app, ":PROPERTIES:"), "FOLDED");
        assert!(!rows(&app).contains(":ID:"));
        assert_eq!(cycle_on(&mut app, ":PROPERTIES:"), "UNFOLDED");
        assert!(rows(&app).contains(":ID:"));
        // Drawers shown: `d` hides them all, and drops the drawer's fold.
        cycle_on(&mut app, "─ sh ");
        press_d(&mut app);
        assert!(!app.show_drawers);
        assert!(!rows(&app).contains(":LOGBOOK:"));
        // Drawers hidden: `d` shows them all, the folded one included; a
        // block's fold is not a drawer's and stays.
        press_d(&mut app);
        let text = rows(&app);
        assert!(
            text.contains("logged note") && text.contains(":ID:"),
            "{text}"
        );
        assert!(!text.contains("echo first"), "{text}");
        assert_eq!(app.folded.iter().count(), 1, "{:?}", app.folded);
    }

    #[test]
    fn block_and_drawer_folds_follow_orgs_outline_commands_and_search() {
        let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
        let rows = |app: &App| plain_rows(app).join("\n");
        app.set_show_drawers(true);
        let fold_all = |app: &mut App| {
            for header in [":LOGBOOK:", "─ sh ", "─ example ", "─ python "] {
                assert_eq!(cycle_on(app, header), "FOLDED", "{header}");
            }
        };
        fold_all(&mut app);
        // Folds survive a reflow to another width.
        app.reflow(40, 40);
        let text = rows(&app);
        for hidden in ["logged note", "echo first", "example line", "print(1)"] {
            assert!(!text.contains(hidden), "{hidden}:\n{text}");
        }
        // A heading's SUBTREE opens the outline only, as Org's does.
        assert_eq!(cycle_on(&mut app, "Top"), "FOLDED");
        assert_eq!(cycle_on(&mut app, "Top"), "CHILDREN");
        assert_eq!(cycle_on(&mut app, "Top"), "SUBTREE");
        assert!(!rows(&app).contains("echo first"), "{}", rows(&app));
        assert_eq!(app.folded.iter().count(), 4, "{:?}", app.folded);
        // A match inside a folded block or drawer opens that one alone.
        app.reveal_line_matches("example line");
        app.reveal_line_matches("logged note");
        app.reflow(app.width, app.height);
        let text = rows(&app);
        assert!(
            text.contains("example line") && text.contains("logged note"),
            "{text}"
        );
        assert!(!text.contains("echo first"), "{text}");
        // S-TAB's SHOW ALL opens blocks and keeps drawer folds.
        for header in [":LOGBOOK:", "─ example "] {
            assert_eq!(cycle_on(&mut app, header), "FOLDED", "{header}");
        }
        let mut view = GlobalCycle::Overview;
        while view != GlobalCycle::ShowAll {
            let (folded, next) = app.global_cycle_folds().unwrap();
            app.apply_folds(folded, FoldLanding::Heading);
            view = next;
        }
        let text = rows(&app);
        assert!(
            text.contains("echo first") && text.contains("print(1)"),
            "{text}"
        );
        assert!(!text.contains("logged note"), "{text}");
        // `f 0` shows everything, as `org-fold-show-all`: drawers too.
        cycle_on(&mut app, "─ sh ");
        let folded = app.depth_folds(ViewCommand::FoldLevel(0)).unwrap();
        assert!(folded.is_empty(), "{folded:?}");
    }

    #[test]
    fn org_cycle_folds_markdown_fenced_code() {
        let source = "# Code\n\n```sh\necho fenced\n```\n\nafter fence\n";
        let mut app = App::new(source, Path::new("code.md"), 80, 20);
        let rows = |app: &App| plain_rows(app).join("\n");
        assert_eq!(cycle_on(&mut app, "─ sh "), "FOLDED");
        let text = rows(&app);
        assert!(
            !text.contains("echo fenced") && text.contains("after fence"),
            "{text}"
        );
        assert!(plain_rows(&app)[app.cursor].ends_with("╮ ⤷"), "{text}");
        assert_eq!(cycle_on(&mut app, "─ sh "), "UNFOLDED");
        assert!(rows(&app).contains("echo fenced"));
    }

    #[test]
    fn folding_a_block_keeps_the_highlighting_of_the_others() {
        let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
        let python = |app: &App| {
            app.view
                .code_blocks
                .iter()
                .position(|block| plain_rows(app)[block.start_row].contains("─ python "))
                .unwrap()
        };
        let row = app.view.code_blocks[python(&app)].start_row + 1;
        app.highlighted_code_line(row);
        assert!(app.highlighted_code[python(&app)].is_some());
        assert_eq!(cycle_on(&mut app, "─ sh "), "FOLDED");
        // The python block moved up a few rows and kept its cache; a new
        // render's caches start empty.
        let index = python(&app);
        assert_eq!(app.view.code_blocks.len(), 1);
        assert!(app.highlighted_code[index].is_some());
        // A width change highlights again.
        app.reflow(60, 40);
        assert!(app.highlighted_code[python(&app)].is_none());
    }

    #[test]
    fn a_staged_block_fold_keeps_point_on_the_block() {
        let filler = "* Filler\n".to_owned() + &"filler text line\n".repeat(5000);
        let source = format!("{CYCLE_BLOCKS_ORG}{filler}");
        assert!(source.len() > 64 * 1024);
        let mut app = App::new(&source, Path::new("blocks.org"), 80, 30);
        point_to_text(&mut app, "─ example ");
        let line = app.view.source_first_lines[app.cursor];
        let CycleAt::Folds(folded, landing, state) = app.cycle_at_point() else {
            panic!("no fold change");
        };
        assert_eq!((landing, state), (FoldLanding::Point, "FOLDED"));
        let (_, _, anchor) = app.staged_fold_change(folded, landing).unwrap();
        assert_eq!(anchor, line);
    }

    const CYCLE_LIST_ORG: &str = "* Tasks\n- first\n  first text\n  - sub one\n    sub text\n\
                                  \x20 - sub two\n    - deep\n- second\n- third\n  third text\n\
                                  * After\nafter body\n";

    #[test]
    fn org_cycle_rotates_a_list_item_with_sub_items() {
        let mut app = App::new(CYCLE_LIST_ORG, Path::new("list.org"), 80, 30);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        let text = rows(&app);
        assert!(text.contains("first ⤷"), "{text}");
        for hidden in ["first text", "sub one", "sub two", "deep"] {
            assert!(!text.contains(hidden), "{hidden}:\n{text}");
        }
        // The next item and the heading after the list still show.
        assert!(text.contains("second") && text.contains("After"), "{text}");
        assert!(plain_rows(&app)[app.cursor].contains("first"));
        assert_eq!(org_cycle(&mut app), "CHILDREN");
        let text = rows(&app);
        // Its text and its direct sub-items show, each folded.
        assert!(text.contains("first text"), "{text}");
        assert!(
            text.contains("sub one ⤷") && text.contains("sub two ⤷"),
            "{text}"
        );
        assert!(
            !text.contains("sub text") && !text.contains("deep"),
            "{text}"
        );
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        let text = rows(&app);
        for shown in ["first text", "sub text", "deep"] {
            assert!(text.contains(shown), "{shown}:\n{text}");
        }
        assert!(!text.contains('⤷'), "{text}");
        assert!(app.folded.is_empty());
        assert!(plain_rows(&app)[app.cursor].contains("first"));
        // One line: nothing to fold. Text but no sub-items: it toggles.
        point_to_text(&mut app, "second");
        assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
        point_to_text(&mut app, "third");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        assert!(!rows(&app).contains("third text"));
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        assert!(rows(&app).contains("third text"));
    }

    #[test]
    fn org_cycle_folds_an_item_with_indented_body_text() {
        let body = "  Apples are grown in orchards and kept in cold stores\n  over the winter.\n";
        for (name, head, bullet) in [
            ("a.org", "", "- Fruit"),
            ("b.org", "* Food\n", "- Fruit"),
            ("c.md", "", "- Fruit"),
            ("d.md", "# Food\n\n", "- Fruit"),
            ("e.org", "* Food\n", "1. Fruit"),
            ("f.org", "* Food\nIntro text.\n\n", "+ Fruit"),
            (
                "g.org",
                "* Food\n:PROPERTIES:\n:ID: x\n:END:\nIntro.\n",
                "- [ ] Fruit",
            ),
            ("h.org", "* Food\n", "- Fruit :: tasty"),
            ("i.md", "# Food\n\nIntro.\n\n", "* Fruit"),
            ("j.md", "# Food\n\n", "1. Fruit"),
            ("k.org", "* TODO Food :tag:\n", "- Fruit"),
        ] {
            let source = format!("{head}{bullet}\n{body}- Bread\n");
            let mut app = App::new(&source, Path::new(name), 100, 20);
            let rows = |app: &App| plain_rows(app).join("\n");
            point_to_text(&mut app, "Fruit");
            assert_eq!(org_cycle(&mut app), "FOLDED", "{name}:\n{}", rows(&app));
            assert!(!rows(&app).contains("Apples"), "{name}");
            assert_eq!(org_cycle(&mut app), "SUBTREE", "{name}");
            assert!(rows(&app).contains("winter."), "{name}\n{}", rows(&app));
            point_to_text(&mut app, "Bread");
            assert_eq!(org_cycle(&mut app), "EMPTY ENTRY", "{name}");
        }
    }

    #[test]
    fn org_cycle_folds_a_markdown_item_holding_a_fenced_block() {
        let source = "# Food\n\n- Fruit\n  ```sh\n  ls\n  ```\n- Bread\n";
        let mut app = App::new(source, Path::new("food.md"), 100, 20);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "Fruit");
        assert_eq!(org_cycle(&mut app), "FOLDED", "{}", rows(&app));
        assert!(!rows(&app).contains("ls"), "{}", rows(&app));
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        assert!(rows(&app).contains("ls"), "{}", rows(&app));
        point_to_text(&mut app, "Bread");
        assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
    }

    #[test]
    fn org_cycle_folds_markdown_list_items() {
        let source = "# List\n\n- first\n  first text\n  - sub\n    sub text\n- second\n";
        let mut app = App::new(source, Path::new("list.md"), 80, 20);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        let text = rows(&app);
        assert!(
            text.contains("first ⤷") && !text.contains("first text"),
            "{text}"
        );
        assert!(text.contains("second"), "{text}");
        assert_eq!(org_cycle(&mut app), "CHILDREN");
        let text = rows(&app);
        assert!(
            text.contains("first text") && text.contains("sub ⤷"),
            "{text}"
        );
        assert!(!text.contains("sub text"), "{text}");
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        assert!(rows(&app).contains("sub text"));
    }

    #[test]
    fn item_folds_survive_reflow_and_open_for_search_and_show_all() {
        let mut app = App::new(CYCLE_LIST_ORG, Path::new("list.org"), 80, 30);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        app.reflow(40, 30);
        assert!(!rows(&app).contains("sub text"), "{}", rows(&app));
        // A match inside the folded item opens it.
        app.reveal_line_matches("sub text");
        app.reflow(app.width, app.height);
        let text = rows(&app);
        assert!(
            text.contains("sub text") && text.contains("first text"),
            "{text}"
        );
        // A heading's SUBTREE opens the items in it, as Org shows all.
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        point_to_text(&mut app, "Tasks");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        assert_eq!(org_cycle(&mut app), "SUBTREE");
        assert!(app.folded.is_empty(), "{:?}", app.folded);
        // `f 0` shows everything, items included.
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        let folded = app.depth_folds(ViewCommand::FoldLevel(0)).unwrap();
        assert!(folded.is_empty(), "{folded:?}");
        app.apply_folds(folded, FoldLanding::Heading);
        // S-TAB's SHOW ALL opens them too.
        point_to_text(&mut app, "first");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        let mut view = GlobalCycle::Overview;
        while view != GlobalCycle::ShowAll {
            let (folded, next) = app.global_cycle_folds().unwrap();
            app.apply_folds(folded, FoldLanding::Heading);
            view = next;
        }
        assert!(app.folded.is_empty(), "{:?}", app.folded);
    }

    #[test]
    fn a_staged_item_fold_keeps_point_on_the_item() {
        let filler = "* Filler\n".to_owned() + &"filler text line\n".repeat(5000);
        let source = format!("{CYCLE_LIST_ORG}{filler}");
        assert!(source.len() > 64 * 1024);
        let mut app = App::new(&source, Path::new("list.org"), 80, 30);
        point_to_text(&mut app, "first");
        // The row joins the item's first line and its text: it anchors on
        // the first, which stays shown.
        let line = app.view.source_first_lines[app.cursor];
        assert_ne!(line, app.view.source_lines[app.cursor]);
        let CycleAt::Folds(folded, landing, state) = app.cycle_at_point() else {
            panic!("no fold change");
        };
        assert_eq!((landing, state), (FoldLanding::Point, "FOLDED"));
        let (_, _, anchor) = app.staged_fold_change(folded, landing).unwrap();
        assert_eq!(anchor, line);
    }

    #[test]
    fn org_cycle_works_on_markdown_headings() {
        let source = "# Top\n\ntext\n\n## Child\n\nchild text\n";
        let mut app = App::new(source, Path::new("cycle.md"), 80, 20);
        point_to_text(&mut app, "Top");
        assert_eq!(org_cycle(&mut app), "FOLDED");
        assert_eq!(org_cycle(&mut app), "CHILDREN");
        let text = plain_rows(&app).join("\n");
        assert!(
            text.contains("text") && !text.contains("child text"),
            "{text}"
        );
    }

    #[test]
    fn org_shifttab_cycles_overview_contents_show_all() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let rows = |app: &App| plain_rows(app).join("\n");
        let shifttab = |app: &mut App| {
            let (folded, view) = app.global_cycle_folds().unwrap();
            app.apply_folds(folded, FoldLanding::Heading);
            view
        };
        assert_eq!(shifttab(&mut app), GlobalCycle::Overview);
        let text = rows(&app);
        assert!(text.contains("One ⤷") && text.contains("Other ⤷"), "{text}");
        assert!(
            !text.contains("Two") && !text.contains("one body"),
            "{text}"
        );
        assert_eq!(shifttab(&mut app), GlobalCycle::Contents);
        let text = rows(&app);
        for heading in ["One", "Two", "Three", "Four", "Other"] {
            assert!(text.contains(heading), "{heading}:\n{text}");
        }
        assert!(!text.contains("body"), "{text}");
        assert_eq!(shifttab(&mut app), GlobalCycle::ShowAll);
        assert!(rows(&app).contains("four body"));
        assert!(app.folded.is_empty());
        assert_eq!(shifttab(&mut app), GlobalCycle::Overview);
    }

    #[test]
    fn org_shifttab_in_a_narrowed_subtree_keeps_other_folds() {
        let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
        let other = outline_offset(&app, "Other");
        app.folded.insert(other);
        point_to_text(&mut app, "One");
        app.zoom_content().unwrap();
        let (folded, view) = app.global_cycle_folds().unwrap();
        assert_eq!(view, GlobalCycle::Overview);
        // The subtree's top heading is its level 1.
        assert_eq!(folded.get(outline_offset(&app, "One")), Some(Fold::Subtree));
        assert_eq!(folded.get(other), Some(Fold::Subtree));
        app.apply_folds(folded, FoldLanding::Heading);
        let (folded, view) = app.global_cycle_folds().unwrap();
        assert_eq!(view, GlobalCycle::Contents);
        assert_eq!(folded.get(other), Some(Fold::Subtree));
    }

    #[test]
    fn large_file_org_cycle_goes_through_the_staged_fold_path() {
        let mut source = String::from("* Big\n** Inner\n");
        for line in 0..400 {
            source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
        }
        source.push_str("* Second\nTail\n");
        assert!(source.len() > 64 * 1024);
        let app = App::new(&source, Path::new("big.org"), 80, 24);
        let [big, inner, second] = ["Big", "Inner", "Second"].map(|t| outline_offset(&app, t));
        let mut nav =
            super::navigation::Navigation::new(app, None, false, Path::new("big.org").to_owned());
        run_org_cycle(&mut nav, ViewCommand::OrgShifttab);
        assert!(nav.stage_rx.is_some());
        assert_eq!(nav.app.folded, Folds::from([big, inner, second]));
        assert_eq!(nav.app.echo_message.as_deref(), Some("OVERVIEW"));
    }

    /// Land the stage the window waits for, as the event loop does.
    fn land_stage(nav: &mut super::navigation::Navigation) {
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
    }

    /// A folded document of many headings, each with a distinct body line
    /// (`marker<N>`), larger than a buffer that stages its folds.
    fn folded_search_window() -> super::navigation::Navigation {
        let mut source = String::new();
        for index in 0..400 {
            source.push_str(&format!(
                "* Heading {index}\nBody marker{index} {}\n",
                "x".repeat(150)
            ));
        }
        assert!(source.len() > 64 * 1024);
        let path = Path::new("big.org");
        let mut app = App::new(&source, path, 80, 24);
        let (folded, _) = app.global_cycle_folds().unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
        super::navigation::Navigation::new(app, None, false, path.to_owned())
    }

    fn type_query(nav: &mut super::navigation::Navigation, query: &str) {
        for character in query.chars() {
            nav.app
                .edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
    }

    fn cursor_text(app: &App) -> String {
        strip_ansi(&app.rows()[app.cursor])
    }

    #[test]
    fn a_narrowing_isearch_key_on_a_folded_document_does_not_reflow() {
        let mut nav = folded_search_window();
        let shown = nav.app.folded.clone();
        nav.app.start_search(1);
        let reflows = nav.app.reflows;
        type_query(&mut nav, "marker25");
        assert_eq!(nav.app.reflows, reflows, "no layout on the UI thread");
        assert_eq!(nav.app.folded, shown);
        let plan = nav.app.stage_start.clone().unwrap();
        let revealed = plan.folded;
        let landing = plan.landing;
        assert_ne!(revealed, shown);
        assert_eq!(landing, Some(2 * 25 + 2));
        // The prompt state is current: the query is typed.
        assert_eq!(nav.app.search().unwrap().query, "marker25");
        // A burst of keys starts one stage, for the last key.
        assert!(!super::run_search_stage(&mut nav, true));
        assert!(nav.stage_rx.is_none());
        assert!(super::run_search_stage(&mut nav, false));
        assert!(nav.stage_rx.is_some());
        assert_eq!(nav.app.reflows, reflows);
    }

    #[test]
    fn a_longer_query_scans_the_earlier_matches_and_finds_what_a_full_scan_does() {
        let keys = |character: char| match character {
            '<' => KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            character => KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
        };
        // Extending, deleting, extending again, and a widening punctuation.
        let typed = "marker2<<5marker25 b0<<.";
        let mut cached = folded_search_window();
        let mut full = folded_search_window();
        cached.app.start_search(1);
        full.app.start_search(1);
        for character in typed.chars() {
            cached.app.edit_search(keys(character));
            full.app.full_matches = None;
            full.app.layout_matches = None;
            full.app.edit_search(keys(character));
            assert_eq!(
                cached.app.stage_start, full.app.stage_start,
                "after {character:?}"
            );
            let rows = |app: &App| {
                app.search()
                    .map(|search| (search.matches.clone(), search.selected))
            };
            assert_eq!(rows(&cached.app), rows(&full.app), "after {character:?}");
        }
    }

    #[test]
    fn a_newer_isearch_key_drops_the_pending_stage() {
        let mut nav = folded_search_window();
        let shown = nav.app.folded.clone();
        nav.app.start_search(1);
        type_query(&mut nav, "marker2");
        assert!(super::run_search_stage(&mut nav, false));
        assert!(nav.app.pending_view.is_some());
        assert_ne!(nav.app.folded, shown);
        type_query(&mut nav, "5");
        // The layout shown is what the superseded stage started from.
        assert_eq!(nav.app.folded, shown);
        assert!(nav.app.pending_view.is_none());
        assert!(nav.app.stage_drop);
        assert!(nav.app.stage_start.is_some());
        assert!(super::run_search_stage(&mut nav, false));
        assert!(!nav.app.stage_drop);
        assert!(nav.stage_rx.is_some());
        land_stage(&mut nav);
        assert_eq!(nav.app.search().unwrap().query, "marker25");
        assert!(
            cursor_text(&nav.app).trim() == "Body marker25",
            "{:?}",
            (
                cursor_text(&nav.app),
                nav.app.cursor,
                nav.app.search().map(|s| s.matches.clone())
            )
        );
    }

    #[test]
    fn a_query_that_leaves_the_layout_unchanged_drops_the_stage_and_stages_nothing() {
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker25");
        assert!(super::run_search_stage(&mut nav, false));
        // Deleting back to the empty query shows the layout again.
        for _ in 0..8 {
            nav.app
                .edit_search(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        assert!(nav.app.stage_start.is_none());
        assert!(nav.app.stage_drop);
        assert!(!super::run_search_stage(&mut nav, false));
        assert!(nav.stage_rx.is_none());
    }

    #[test]
    fn esc_during_a_pending_isearch_stage_restores_the_folds_and_point() {
        let mut nav = folded_search_window();
        let shown = nav.app.folded.clone();
        let (cursor, top) = (nav.app.cursor, nav.app.top);
        nav.app.start_search(1);
        type_query(&mut nav, "marker250");
        assert!(super::run_search_stage(&mut nav, false));
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(nav.app.search().is_none());
        assert_eq!(nav.app.folded, shown);
        assert_eq!((nav.app.cursor, nav.app.top), (cursor, top));
        assert!(nav.app.pending_view.is_none());
        assert!(!super::run_search_stage(&mut nav, false));
        assert!(nav.stage_rx.is_none());
    }

    #[test]
    fn a_landed_isearch_stage_puts_point_on_the_selected_match() {
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker250");
        assert!(super::run_search_stage(&mut nav, false));
        land_stage(&mut nav);
        assert!(
            cursor_text(&nav.app).trim() == "Body marker250",
            "{:?}",
            (
                cursor_text(&nav.app),
                nav.app.cursor,
                nav.app.search().map(|s| s.matches.clone())
            )
        );
        let search = nav.app.search().unwrap();
        assert_eq!(search.matches.len(), 1);
        assert_eq!(search.matches[search.selected], nav.app.cursor);
        assert!(nav.app.search_stage.is_none());
        // It is what the synchronous layout gives.
        let mut sync = App::new(&nav.app.source, Path::new("big.org"), 80, 24);
        sync.folded = nav.app.folded.clone();
        sync.reflow(80, 24);
        assert_eq!(sync.view.text, nav.app.view.text);
    }

    #[test]
    fn enter_during_a_pending_isearch_stage_lands_the_layout_once_and_keeps_the_match() {
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker250");
        assert!(super::run_search_stage(&mut nav, false));
        let reflows = nav.app.reflows;
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(nav.app.reflows, reflows + 1);
        assert!(nav.app.search().is_none());
        assert!(
            cursor_text(&nav.app).trim() == "Body marker250",
            "{:?}",
            (
                cursor_text(&nav.app),
                nav.app.cursor,
                nav.app.search().map(|s| s.matches.clone())
            )
        );
        assert!(!super::run_search_stage(&mut nav, false));
        assert!(nav.stage_rx.is_none());
    }

    #[test]
    fn isearch_accept_keeps_only_the_selected_context_and_peer_edits() {
        for width in [100, 54] {
            for direction in [1, -1] {
                let source = "* Root\n** First\nA *needle* here.\n** Second\nAnother *needle* here.\n* Peer\nUnrelated body.\n* Closed\nUnrelated body.\n";
                let mut app = App::new(source, Path::new("accept.org"), width, 24);
                let [root, first, second, peer_key, closed] =
                    ["Root", "First", "Second", "Peer", "Closed"]
                        .map(|title| outline_offset(&app, title));
                app.folded.extend([root, first, second, peer_key]);
                app.reflow(width, 24);
                let mut peer = app.attached_view(width, 24, None);
                app.start_search(direction);
                for ch in "needle".chars() {
                    app.edit_search(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                app.move_search_match(1, true);
                let selected = app.source_point().unwrap().clone();
                let selected_heading = if selected.byte() < second {
                    first
                } else {
                    second
                };
                let other = if selected_heading == first {
                    second
                } else {
                    first
                };
                peer.folded.remove(&peer_key);
                peer.folded.insert(closed);
                // A different fold kind on a search-touched key must also survive.
                peer.folded.set(other, Some(crate::folds::Fold::Children));
                peer.synchronize_buffer_state();
                app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                assert!(app.search().is_none());
                assert_eq!(app.source_point(), Some(&selected));
                assert!(!app.folded.contains(&root));
                assert!(!app.folded.contains(&selected_heading));
                assert_eq!(app.folded.get(other), Some(crate::folds::Fold::Children));
                assert!(!app.folded.contains(&peer_key));
                assert!(app.folded.contains(&closed));
                assert!(cursor_text(&app).contains("needle"));
                peer.refresh_buffer_state();
                assert_eq!(peer.folded, app.folded);
            }
        }
    }

    #[test]
    fn isearch_accept_refolds_other_numeric_matches_in_every_stage_state() {
        for stage in [0, 1, 2] {
            let mut nav = folded_search_window();
            let original = nav.app.folded.clone();
            nav.app.start_search(1);
            type_query(&mut nav, "marker25");
            if stage > 0 {
                assert!(super::run_search_stage(&mut nav, false));
                if stage == 2 {
                    land_stage(&mut nav);
                }
            }
            nav.app
                .edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let mut expected = original;
            expected.remove(&outline_offset(&nav.app, "Heading 25"));
            assert_eq!(nav.app.folded, expected, "stage state {stage}");
            assert_eq!(cursor_text(&nav.app).trim(), "Body marker25");
            assert!(nav.app.search().is_none());
            assert!(!super::run_search_stage(&mut nav, false));
            assert!(nav.stage_rx.is_none());
        }
    }

    #[test]
    fn isearch_accept_preserves_heading_body_folds_and_nested_element_landing() {
        let source =
            "* Root\n** First\n- item\n  needle first\n** Second\n- item\n  needle second\n";
        for query in ["First", "needle"] {
            let mut app = App::new(source, Path::new("elements.org"), 54, 24);
            let [root, first, second] =
                ["Root", "First", "Second"].map(|title| outline_offset(&app, title));
            let first_item = source.find("- item").unwrap();
            let second_item = source.rfind("- item").unwrap();
            app.folded
                .extend([root, first, second, first_item, second_item]);
            app.reflow(54, 24);
            app.start_search(1);
            for ch in query.chars() {
                app.edit_search(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let selected = app.source_point().unwrap().clone();
            app.edit_search(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.source_point(), Some(&selected));
            assert!(!app.folded.contains(&root));
            assert!(app.folded.contains(&second));
            assert!(app.folded.contains(&second_item));
            if query == "First" {
                assert_eq!(app.folded.get(first), Some(crate::folds::Fold::Subtree));
                assert!(app.folded.contains(&first_item));
            } else {
                assert!(!app.folded.contains(&first));
                assert!(!app.folded.contains(&first_item));
                assert!(cursor_text(&app).contains("needle first"));
            }
        }
    }

    #[test]
    fn stepping_to_the_next_match_during_a_pending_stage_lands_it_first() {
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker25");
        assert!(super::run_search_stage(&mut nav, false));
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(nav.app.search_stage.is_none());
        assert!(nav.app.stage_drop);
        assert!(nav.app.search().unwrap().matches.len() > 1);
        assert!(
            cursor_text(&nav.app).trim() == "Body marker250",
            "{:?}",
            (
                cursor_text(&nav.app),
                nav.app.cursor,
                nav.app.search().map(|s| s.matches.clone())
            )
        );
    }

    #[test]
    fn endpoint_during_a_pending_search_stage_lands_and_previews_once() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        use crossterm::event::Event;
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker25");
        assert!(super::run_search_stage(&mut nav, false));
        assert!(nav.app.search_stage.is_some());
        let reflows = nav.app.reflows;
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::Isearch],
            &[],
        );
        let Resolution::Command(command) =
            keymap.feed(KeyEvent::new(KeyCode::End, KeyModifiers::NONE))
        else {
            panic!("End did not resolve to a named result command");
        };
        assert_eq!(command, Command::SelectionEnd);
        let Event::Key(key) = super::palette_event(command).unwrap() else {
            panic!("endpoint command did not adapt to the search handler");
        };
        nav.app.edit_search(key);
        let search = nav.app.search().unwrap();
        assert!(search.matches.len() > 1);
        assert_eq!(
            search.occurrences.selected,
            search.occurrences.occurrences.len() - 1
        );
        assert_eq!(nav.app.cursor, search.occurrences.selected().unwrap().row);
        assert_eq!(nav.app.reflows, reflows + 1);
        assert!(nav.app.search_stage.is_none());
        assert!(nav.app.pending_view.is_none());
    }

    #[test]
    fn home_during_a_pending_single_match_stage_previews_the_match() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        use crossterm::event::Event;
        let mut nav = folded_search_window();
        nav.app.start_search(1);
        type_query(&mut nav, "marker250");
        assert!(super::run_search_stage(&mut nav, false));
        assert!(nav.app.search_stage.is_some());
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::Isearch],
            &[],
        );
        let Resolution::Command(command) =
            keymap.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE))
        else {
            panic!("Home did not resolve to a named result command");
        };
        assert_eq!(command, Command::SelectionStart);
        let Event::Key(key) = super::palette_event(command).unwrap() else {
            panic!("endpoint command did not adapt to the search handler");
        };
        nav.app.edit_search(key);
        let search = nav.app.search().unwrap();
        assert_eq!(search.matches.len(), 1);
        assert_eq!(search.selected, 0);
        assert_eq!(nav.app.cursor, search.matches[0]);
        assert_eq!(cursor_text(&nav.app).trim(), "Body marker250");
        assert!(nav.app.search_stage.is_none());
    }

    #[test]
    fn visibility_commands_wait_for_the_stage_then_run() {
        use super::{run_visibility_command, run_waiting_command, spawn_view_update, ScreenSize};
        use crossterm::event::Event;
        let mut source = String::from("* Big\n** Inner\n");
        for line in 0..400 {
            source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
        }
        source.push_str("* Second\nTail\n");
        assert!(source.len() > 64 * 1024);
        let path = Path::new("big.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        let app = App::new(&source, path, 80, 24);
        let [big, second] = ["Big", "Second"].map(|t| outline_offset(&app, t));
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        let screen = ScreenSize {
            width: 54,
            height: 24,
        };
        // A resize restages the whole buffer; `f 1` right after it waits.
        nav.app.record_resize(screen.width, screen.height);
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        let before = nav.app.folded.clone();
        let run = |nav: &mut super::navigation::Navigation, command| {
            run_visibility_command(nav, &document, None, command, screen)
        };
        assert_eq!(run(&mut nav, ViewCommand::FoldLevel(1)), None);
        assert_eq!(nav.stage_wait, Some(ViewCommand::FoldLevel(1)));
        assert_eq!(nav.app.folded, before);
        assert!(nav.app.echo_message.is_none());
        assert_eq!(
            run_waiting_command(&mut nav, &document, None, screen),
            (false, None)
        );
        land_stage(&mut nav);
        assert_eq!(nav.app.width, 54);
        let depth = nav.app.depth_folds(ViewCommand::FoldLevel(1)).unwrap();
        assert_eq!(
            run_waiting_command(&mut nav, &document, None, screen),
            (true, None)
        );
        assert_eq!(nav.stage_wait, None);
        assert_eq!(nav.app.folded, depth);
        // It staged: `TAB` right after it waits for that stage.
        assert!(nav.staging());
        assert_eq!(run(&mut nav, ViewCommand::OrgShifttab), None);
        land_stage(&mut nav);
        run_waiting_command(&mut nav, &document, None, screen);
        assert_eq!(nav.app.echo_message.as_deref(), Some("OVERVIEW"));
        assert_eq!(nav.app.folded.get(big), Some(Fold::Subtree));
        assert_eq!(nav.app.folded.get(second), Some(Fold::Subtree));
        // `z` behind a stage narrows once it lands.
        land_stage(&mut nav);
        nav.app.record_resize(80, 24);
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        assert_eq!(run(&mut nav, ViewCommand::NarrowToSubtreeToggle), None);
        assert_eq!(nav.app.narrowed_to, None);
        land_stage(&mut nav);
        run_waiting_command(&mut nav, &document, None, screen);
        assert_eq!(nav.app.narrowed_to, Some(big));
        // A command the key handler carries out (`d`) comes back as its key.
        nav.stage_rx = Some(spawn_view_update(&nav.app));
        assert_eq!(run(&mut nav, ViewCommand::ToggleDrawers), None);
        land_stage(&mut nav);
        assert_eq!(
            run_waiting_command(&mut nav, &document, None, screen),
            (
                true,
                Some(Event::Key(KeyEvent::new(
                    KeyCode::Char('d'),
                    KeyModifiers::NONE
                )))
            )
        );
        // With no stage, a command runs at once.
        assert_eq!(run(&mut nav, ViewCommand::Widen), None);
        assert_eq!(nav.stage_wait, None);
        assert_eq!(nav.app.narrowed_to, None);
    }

    #[test]
    fn space_pages_down_without_folding() {
        let source = format!(
            "* Root\n{}",
            (0..40).map(|n| format!(" Line {n}.\n")).collect::<String>()
        );
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        let page = app.viewport_height();
        app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(app.cursor, page);
        assert!(app.folded.is_empty());
        assert!(app.view.text.contains("Line 0."));
    }

    #[test]
    fn heading_search_centers_selected_content_even_near_file_end() {
        let source = (1..=30)
            .map(|index| format!("* Heading {index}\nBody {index}.\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 100, 30);
        app.start_outline_search();
        for ch in "Heading 30".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 1);
        assert_eq!(app.cursor - app.top, app.viewport_height() / 2);
    }

    #[test]
    fn link_activation_uses_each_members_target_bytes_across_rows_and_sections() {
        use super::{
            activate_document_link, org_enter_link, LinkActivation, MessageLog, Navigation,
            Overlay, ScreenSize,
        };
        use crate::document::{
            origins::{Mapping, Origins, Run, Snapshot},
            Literals, Projection,
        };
        let root = std::env::temp_dir().join(format!("ov-link-origins-{}", std::process::id()));
        for member in ["first", "second"] {
            std::fs::create_dir_all(root.join(member)).unwrap();
            std::fs::write(
                root.join(member).join("target.org"),
                format!("* {member} destination\n"),
            )
            .unwrap();
        }
        let host = root.join("host.org");
        for table in [false, true] {
            let first = "[[file:target.org][first member link]]";
            let second = "[[file:target.org][second member link]]";
            let prefix = "* Earlier\nearlier text\n\n* Joined\n";
            let body = if table {
                format!("| {first} | {second} |\n")
            } else {
                format!("{first}\n{second}\n")
            };
            let text = format!("{prefix}{body}");
            let ranges = [
                text.find(first).unwrap()..text.find(first).unwrap() + first.len(),
                text.find(second).unwrap()..text.find(second).unwrap() + second.len(),
            ];
            let runs = [first, second]
                .into_iter()
                .enumerate()
                .map(|(index, fragment)| Run {
                    prepared: ranges[index].clone(),
                    source: std::sync::Arc::new(Snapshot {
                        path: root
                            .join(if index == 0 { "first" } else { "second" })
                            .join("member.org"),
                        resource: crate::resource::ResourceData::new(
                            fragment.as_bytes().to_vec(),
                            None,
                        ),
                    }),
                    mapping: Mapping::Copied { start: 0 },
                })
                .collect::<Vec<_>>();
            let document = crate::document::OutlineDocument::from_projection(
                &crate::mode::ORG_MODE,
                Projection {
                    text: std::borrow::Cow::Borrowed(&text),
                    literals: Literals::default(),
                    origins: Some(Origins::new(&text, runs.clone()).unwrap()),
                },
            )
            .unwrap();
            for width in [100, 54, 18] {
                if table && width == 18 {
                    continue;
                } // Both table cells must be visible to click.
                for section in [false, true] {
                    for member in [0, 1] {
                        let whole = App::from_document(&document, &host, width, 30);
                        let start = text.find("* Joined").unwrap();
                        let mut app = if section {
                            whole.attached_view(width, 30, Some(start..text.len()))
                        } else {
                            whole
                        };
                        let hits = app.link_hits();
                        let expected = ranges[member].start + 2;
                        let hit = hits
                            .iter()
                            .find(|hit| hit.prepared_offset == Some(expected))
                            .unwrap()
                            .clone();
                        if !table && width == 100 && member == 1 {
                            assert_eq!(
                                hits[0].row, hit.row,
                                "paragraph joins member links onto one row"
                            );
                        }
                        app.set_point_row(if member == 0 { hit.row } else { 0 }); // Mouse must ignore point's origin.
                        let mut nav = Navigation::new(app, None, false, host.clone());
                        let activation = if member == 0 {
                            org_enter_link(&nav.app).unwrap()
                        } else {
                            let body = nav.app.frame_layout().body_input(
                                super::window::MouseTarget::Window(nav.app.frame_layout().window),
                            );
                            let mouse = MouseEvent {
                                kind: MouseEventKind::Down(MouseButton::Left),
                                column: hit.start as u16,
                                row: (hit.row - nav.app.top + super::HEADER_ROWS) as u16,
                                modifiers: KeyModifiers::NONE,
                            };
                            let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
                            LinkActivation {
                                link: selected.target,
                                prepared_offset: selected.prepared_offset,
                                external: false,
                                pointer: Some((mouse, body)),
                            }
                        };
                        assert_eq!(activation.prepared_offset, Some(expected));
                        let mut messages = MessageLog::default();
                        let mut overlay = Overlay::None;
                        let job = activate_document_link(
                            &mut nav,
                            &document,
                            activation,
                            &mut messages,
                            &mut overlay,
                            ScreenSize { width, height: 30 },
                        )
                        .unwrap();
                        let expected_path = root
                            .join(if member == 0 { "first" } else { "second" })
                            .join("target.org");
                        let opened = finish_classified_link_job(
                            &mut nav,
                            &mut messages,
                            &mut overlay,
                            job,
                            ScreenSize { width, height: 30 },
                        )
                        .unwrap();
                        let super::navigation::Opened::Document(opened) = opened else {
                            panic!("document target")
                        };
                        nav.finish_visit_document(super::navigation::Return::History, *opened);
                        assert_eq!(nav.current_path, expected_path);
                    }
                }
            }
            // A valid rendered target in a mapping gap remains unknown; it must
            // not borrow the first member's source merely because it shares a row.
            let gap = crate::document::OutlineDocument::from_projection(
                &crate::mode::ORG_MODE,
                Projection {
                    text: std::borrow::Cow::Borrowed(&text),
                    literals: Literals::default(),
                    origins: Some(Origins::new(&text, vec![runs[0].clone()]).unwrap()),
                },
            )
            .unwrap();
            let app = App::from_document(&gap, &host, 100, 30);
            let hit = app
                .link_hits()
                .into_iter()
                .find(|hit| hit.prepared_offset == Some(ranges[1].start + 2))
                .unwrap();
            let mut nav = Navigation::new(app, None, false, host.clone());
            assert!(activate_document_link(
                &mut nav,
                &gap,
                LinkActivation {
                    link: hit.target,
                    prepared_offset: hit.prepared_offset,
                    external: false,
                    pointer: None
                },
                &mut MessageLog::default(),
                &mut Overlay::None,
                ScreenSize {
                    width: 100,
                    height: 30
                }
            )
            .is_none());
            assert!(nav.app.echo_message.is_some());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn org_enter_and_click_share_destination_marks_and_landing() {
        use super::{
            activate_document_link, run_org_enter, LinkActivation, MessageLog, Navigation, Overlay,
            ScreenSize,
        };
        let source = "* Origin\n[[* First][first link]] and [[* Second][second link]]\n* First\nFirst body\n* Second\nSecond body\n";
        let path = Path::new("enter.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
        for width in [100, 54] {
            let screen = ScreenSize { width, height: 30 };
            let mut outcomes = Vec::new();
            for enter in [true, false] {
                let mut app = App::from_document(&document, path, width, 30);
                app.set_point_row(app.view.links()[0].row);
                let hit = app.link_hits()[0].clone();
                let mouse = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: hit.start as u16,
                    row: (hit.row - app.top + super::HEADER_ROWS) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                let link = app.link_at(mouse).unwrap();
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                let mut messages = MessageLog::default();
                let mut overlay = Overlay::None;
                let pointer_body =
                    nav.app
                        .frame_layout()
                        .body_input(super::window::MouseTarget::Window(
                            nav.app.frame_layout().window,
                        ));
                let job = if enter {
                    run_org_enter(&mut nav, &document, &mut messages, &mut overlay, screen)
                } else {
                    activate_document_link(
                        &mut nav,
                        &document,
                        LinkActivation {
                            link,
                            prepared_offset: hit.prepared_offset,
                            external: false,
                            pointer: Some((mouse, pointer_body)),
                        },
                        &mut messages,
                        &mut overlay,
                        screen,
                    )
                };
                assert!(job.is_none());
                assert_eq!(nav.app.current_mark().unwrap().source_line, 3);
                assert_eq!(nav.app.link_flash.as_ref().unwrap().line, 3);
                outcomes.push((nav.app.current_mark(), nav.app.buffer.marks.snapshot()));
                nav.app.discard_current_mark();
                assert!(nav.app.pop_mark());
                assert_eq!(nav.app.current_mark().unwrap().source_line, 2);
            }
            assert_eq!(outcomes[0], outcomes[1]);
        }
    }

    #[test]
    fn org_enter_without_a_link_leaves_folds_and_point_unchanged() {
        use super::{run_org_enter, MessageLog, Navigation, Overlay, ScreenSize};
        let source = "* Unlinked heading\nBody without links.\n* Other\nOther body\n";
        let path = Path::new("unlinked.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
        for width in [100, 54] {
            let app = App::new(source, path, width, 30);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let mut messages = MessageLog::default();
            let mut overlay = Overlay::None;
            for row in [0, 1] {
                nav.app.set_point_row(row);
                let point = nav.app.current_mark();
                let folds = nav.app.folded.clone();
                assert!(run_org_enter(
                    &mut nav,
                    &document,
                    &mut messages,
                    &mut overlay,
                    ScreenSize { width, height: 30 }
                )
                .is_none());
                assert_eq!(nav.app.current_mark(), point);
                assert_eq!(nav.app.folded, folds);
                assert!(nav.app.buffer.marks.is_empty());
            }
        }
    }

    #[test]
    fn named_toggle_fold_remains_independent_of_org_enter() {
        use super::{run_visibility_command, Navigation, ScreenSize, ViewCommand};
        let source = "* Heading\nBody\n";
        let path = Path::new("fold.org");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
        let app = App::new(source, path, 54, 30);
        let offset = app.outline[0].offset;
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        for folded in [true, false] {
            assert!(run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::ToggleFold,
                ScreenSize {
                    width: 54,
                    height: 30
                }
            )
            .is_none());
            assert_eq!(nav.app.folded.contains(&offset), folded);
        }
    }

    #[test]
    fn org_enter_uses_the_first_link_on_the_displayed_row() {
        use super::buffer::LineLinks;
        let source = "[[* First][first link]]\n\n[[* Second][second link]]\n";
        let mut app = App::new(source, Path::new("rows.org"), 54, 30);
        let hits = app.link_hits();
        app.set_point_row(hits[0].row);
        assert_eq!(
            app.first_link_on_line().map(|link| link.target).as_deref(),
            Some("* First")
        );
        app.set_point_row(hits[1].row);
        assert_eq!(
            app.first_link_on_line().map(|link| link.target).as_deref(),
            Some("* Second")
        );
    }

    #[test]
    fn link_marks_keep_both_ends_and_skip_current_landing() {
        let source = "* Origin\n[[* Target][go]]\n* Target\nbody\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 16);
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(2))
                .unwrap(),
        );
        let origin = app.current_mark().unwrap();
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Target".into())))
            .unwrap();
        app.record_link_jump(Some(origin));
        app.pulse_link_target("* Target");
        let pulse = app.link_flash.as_ref().unwrap();
        assert_eq!(pulse.line, 3);
        let started = pulse.started;
        assert!(!app.expire_link_flash(started + Duration::from_millis(8)));
        assert!(app.expire_link_flash(started + Duration::from_millis(16)));
        assert!(app.expire_link_flash(started + Duration::from_millis(800)));
        assert_eq!(app.buffer.marks.len(), 2);
        assert_eq!(app.buffer.marks.snapshot()[0].source_line, 2);
        assert_eq!(app.buffer.marks.snapshot()[1].source_line, 3);
        app.discard_current_mark();
        assert!(app.pop_mark());
        assert_eq!(app.current_mark().unwrap().source_line, 2);

        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Target".into())))
            .unwrap();
        let origin = app.mark_for_line(2, 0, 0);
        app.record_link_jump(origin);
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(4))
                .unwrap(),
        );
        assert!(app.pop_mark());
        assert_eq!(app.current_mark().unwrap().source_line, 3);
    }

    #[test]
    fn link_pulse_prefers_visible_destination_text() {
        let source = "* Root\n#+begin_src sh\necho ok # (ref:day)\n#+end_src\nSee <<anchor>> and exact phrase.\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 20);
        for (line, target, needle) in [
            (3, "(day)", "(ref:day)"),
            (5, "anchor", ""),
            (5, "file:x.org::exact phrase", "exact phrase"),
        ] {
            app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(line)))
                .unwrap();
            app.pulse_link_target(target);
            let pulse = app.link_flash.as_ref().unwrap();
            assert_eq!(pulse.line, line);
            assert_eq!(pulse.needle, needle);
        }
        app.pulse_link_target("file:x.org::/exact\\s+phrase/");
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "exact phrase");
        app.pulse_link_target("line:5");
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "");
        assert_eq!(link_target_needle("(day)").as_deref(), Some("(ref:day)"));
    }

    #[test]
    fn org_id_link_pulses_the_landed_headline() {
        let source = "* TODO Target heading\n:PROPERTIES:\n:ID: org:target\n:END:\nBody text.\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 20);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id("org:target".into())))
            .unwrap();
        app.pulse_link_target("id:org:target");
        let pulse = app.link_flash.as_ref().unwrap();
        assert_eq!(pulse.line, 1);
        assert_eq!(pulse.needle, "Target heading");
        assert_eq!(link_target_needle("id:org:target"), None);
    }

    #[test]
    fn custom_id_link_pulses_its_headline() {
        let source = "* TODO Custom heading\n:PROPERTIES:\n:CUSTOM_ID: custom\n:END:\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 20);
        let Some(super::InternalLink::Here(target)) =
            super::internal_link(source, Path::new("x.org"), "#custom").unwrap()
        else {
            panic!("custom ID did not resolve");
        };
        app.apply_initial_target(&target).unwrap();
        app.pulse_link_target("file:x.org::#custom");
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "Custom heading");
    }

    #[test]
    fn file_link_custom_id_pulses_remote_headline() {
        use crate::test_fixtures::{fixture, FixtureDir};
        let dir = FixtureDir::new(&[
            fixture!("examples/link-test/links.org"),
            fixture!("examples/link-test/other.org"),
        ]);
        let fixture = dir.path().join("examples/link-test/links.org");
        let link = super::file_link_target(&fixture, "file:other.org::#remote-custom").unwrap();
        let (app, _, _) = super::open_org_file_link(&link, 80, 24).unwrap();
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "Remote target");
        let link =
            super::file_link_target(&fixture, "file:other.org::/unique\\s+remote\\s+phrase/")
                .unwrap();
        let (app, _, _) = super::open_org_file_link(&link, 80, 24).unwrap();
        assert_eq!(
            app.link_flash.as_ref().unwrap().needle,
            "unique remote phrase"
        );
    }

    /// `line` on a one-row canvas with `pulse` painted over it at `at`.
    fn pulsed(line: &str, pulse: &LinkPulse, at: std::time::Instant) -> Canvas {
        let mut canvas = Canvas::new(40, 1);
        canvas.text_mapped(0, 0, line, 40);
        super::draw_link_pulse(&mut canvas, 0, pulse, at, None);
        canvas
    }

    fn rgb(canvas: &Canvas, id: u16) -> Option<[u8; 3]> {
        canvas.palette.rgb_of(id)
    }

    #[test]
    fn link_pulse_eases_up_and_down_on_only_the_target_span() {
        let mut pulse = LinkPulse::new(1, "target".into());
        let start = pulse.started;
        let line = "before target after";
        let painted = pulsed(line, &pulse, start + Duration::from_millis(300));
        assert_eq!(painted.row_text(0).trim_end(), line);
        let row = painted.row(0);
        assert_eq!(rgb(&painted, row[6].bg), None);
        assert!((7..13).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
        assert_eq!(rgb(&painted, row[13].bg), None);
        let start_bg = pulse.background_rgb(start, None);
        let rising = pulse.background_rgb(start + Duration::from_millis(150), None);
        let peak = pulse.background_rgb(start + Duration::from_millis(300), None);
        let falling = pulse.background_rgb(start + Duration::from_millis(550), None);
        let end_bg = pulse.background_rgb(start + Duration::from_millis(800), None);
        assert_eq!(start_bg, end_bg);
        assert_eq!(rising, falling);
        assert_ne!(start_bg, rising);
        assert_ne!(rising, peak);
        assert_eq!(pulse.next_deadline(), start + Duration::from_millis(16));
        assert!(pulse.advance(start + Duration::from_millis(16)));
        assert_eq!(pulse.next_deadline(), start + Duration::from_millis(32));
        assert!(pulse.active(start));
    }

    #[test]
    fn pulse_composites_over_each_syntax_frame_without_resetting_foreground() {
        let pulse = LinkPulse::new(1, "target".into());
        let first = "\x1b[38;2;81;175;239mtar\x1b[0m\x1b[38;2;201;150;110mget\x1b[0m tail";
        let second = "\x1b[38;2;130;190;90mtar\x1b[0m\x1b[38;2;230;180;120mget\x1b[0m tail";
        // The blue link colour is lightened at the pulse's peak; others stay.
        for (frame, colors) in [
            (first, [[235, 242, 255], [201, 150, 110]]),
            (second, [[130, 190, 90], [230, 180, 120]]),
        ] {
            let painted = pulsed(frame, &pulse, pulse.started + Duration::from_millis(300));
            assert_eq!(painted.row_text(0).trim_end(), "target tail");
            let row = painted.row(0);
            assert_eq!(rgb(&painted, row[0].fg), Some(colors[0]));
            assert_eq!(rgb(&painted, row[3].fg), Some(colors[1]));
            assert!((0..6).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
            assert_eq!(rgb(&painted, row[7].bg), None);
        }
    }

    #[test]
    fn pulse_lightens_only_blue_foreground_and_restores_it_after_target() {
        let pulse = LinkPulse::new(1, "link".into());
        let line = "\x1b[38;2;81;175;239mlink tail\x1b[0m";
        let peak = pulsed(line, &pulse, pulse.started + Duration::from_millis(300));
        assert_eq!(peak.row_text(0).trim_end(), "link tail");
        assert_eq!(rgb(&peak, peak.row(0)[0].fg), Some([235, 242, 255]));
        assert_eq!(rgb(&peak, peak.row(0)[4].fg), Some([81, 175, 239]));
        let beginning = pulsed(line, &pulse, pulse.started);
        assert_eq!(
            rgb(&beginning, beginning.row(0)[0].fg),
            Some([81, 175, 239])
        );
        let red = "\x1b[38;2;230;150;110mlink tail\x1b[0m";
        let red_painted = pulsed(red, &pulse, pulse.started + Duration::from_millis(300));
        assert_eq!(
            rgb(&red_painted, red_painted.row(0)[0].fg),
            Some([230, 150, 110])
        );
    }

    #[test]
    fn line_fallback_pulses_text_without_padding() {
        let pulse = LinkPulse::new(1, String::new());
        let painted = pulsed(
            "  visible text   ",
            &pulse,
            pulse.started + Duration::from_millis(300),
        );
        assert_eq!(painted.row_text(0).trim_end(), "  visible text");
        let row = painted.row(0);
        assert_eq!(rgb(&painted, row[1].bg), None);
        assert!((2..14).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
        assert_eq!(rgb(&painted, row[14].bg), None);
    }

    #[test]
    fn drawer_reveals_drop_the_search_cache_rendered_without_drawers() {
        let source = "* A\n:PROPERTIES:\n:NOTE: drawerword\n:END:\nbody text\n* B\nother\n";
        let mut app = App::new(source, Path::new("d.org"), 80, 24);
        let search = |app: &mut App, query: &str| {
            app.start_search(1);
            for ch in query.chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let found = app.search().unwrap().matches.len();
            app.cancel_search();
            found
        };
        // Fold A, then fill the whole-document cache with a search.
        app.set_fold(Some(true));
        assert_eq!(search(&mut app, "body"), 1);
        assert!(!app.full_plain_lines.is_empty());
        // A link into the drawer shows drawers.
        let target = InitialTarget::Jump(JumpTarget::Line(3));
        app.reveal_link_target(&target);
        assert!(app.show_drawers);
        let a = app.outline[0].offset;
        app.select_heading(a);
        app.set_fold(Some(true));
        assert_eq!(search(&mut app, "drawerword"), 1);
        // A mark in the drawer does the same through pop_mark.
        let mut app = App::new(source, Path::new("d.org"), 80, 24);
        app.set_fold(Some(true));
        assert_eq!(search(&mut app, "body"), 1);
        let mark = app.mark_for_line(3, 0, 0).unwrap();
        app.buffer.marks.push(mark);
        assert!(app.pop_mark());
        let a = app.outline[0].offset;
        app.select_heading(a);
        app.set_fold(Some(true));
        assert_eq!(search(&mut app, "drawerword"), 1);
    }

    #[test]
    fn search_stays_inside_the_narrowed_subtree() {
        let mut source = "* A\nonly under a\n".to_owned();
        for index in 0..20 {
            source.push_str(&format!("filler {index}\n\n"));
        }
        source.push_str("* B\nshared word\n** B child\nshared again\n* C\nshared outside\n");
        let mut app = App::new(&source, Path::new("n.org"), 80, 24);
        let b = app
            .outline
            .iter()
            .find(|item| item.path == "B")
            .unwrap()
            .offset;
        app.select_heading(b);
        app.zoom_content().unwrap();
        let (start, end) = app.content_range();
        let type_query = |app: &mut App, query: &str| {
            for ch in query.chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
        };
        app.start_search(1);
        type_query(&mut app, "only under");
        assert!(app.search().unwrap().matches.is_empty());
        app.cancel_search();
        app.start_search(1);
        type_query(&mut app, "shared");
        let matches = app.search().unwrap().matches.clone();
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().all(|row| (start..end).contains(row)));
        assert!((start..end).contains(&app.top) && (start..end).contains(&app.cursor));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!((start..end).contains(&app.cursor));
        assert_eq!(app.narrowed_to, Some(b));
        // Heading search offers only the subtree, and starts on the heading
        // point is under, counted within the subtree.
        let child = app
            .outline
            .iter()
            .position(|item| item.path.ends_with("B child"))
            .unwrap();
        app.select_heading(app.outline[child].offset);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        let search = app.search().unwrap();
        assert_eq!(search.matches.len(), 2);
        assert_eq!(search.matches[search.selected], child);
        let prompt = strip_ansi(&{
            let mut frame = Canvas::new(200, 60);
            app.draw(&mut frame).unwrap();
            frame.ansi()
        });
        assert!(prompt.contains("2/2"), "{prompt:?}");
        let offered: Vec<_> = app
            .search()
            .unwrap()
            .matches
            .iter()
            .map(|index| app.outline[*index].path.clone())
            .collect();
        assert!(!offered.is_empty());
        assert!(
            offered.iter().all(|path| path.starts_with('B')),
            "{offered:?}"
        );
    }

    #[test]
    fn isearch_centers_selected_content_even_near_file_end() {
        let mut source = "* Notes\n".to_owned();
        for index in 0..30 {
            source.push_str(&format!(" ordinary line {index}\n"));
        }
        source.push_str("final needle\n");
        let mut app = App::new(&source, Path::new("x.org"), 100, 30);
        app.start_search(1);
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 1);
        assert_eq!(app.cursor - app.top, app.viewport_height() / 2);
    }

    #[test]
    fn repeated_heading_key_restores_origin_and_meta_slash_exits() {
        let mut app = app();
        app.set_fold(Some(true));
        let origin = app.cursor;
        let folded = app.folded.clone();
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        for ch in "Child".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_ne!(app.folded, folded);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        let search = app.search().unwrap();
        assert_eq!(search.mode, SearchMode::Headings);
        assert!(search.query.is_empty());
        assert_eq!(search.selected, search.origin_candidate);
        assert_eq!(app.cursor, origin);
        assert_eq!(app.folded, folded);
        assert!(app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT)));
    }

    #[test]
    fn documents_render_at_window_widths_below_the_old_floor() {
        let org = "#+TITLE: Narrow\n* TODO Heading with several words\nA paragraph of words that wraps.\n\
                   - item one that is long\n  - nested item two that is long\n\
                   | a | long header |\n|---+---|\n| 1 | a long cell value |\n\
                   #+begin_src rust\nfn main() { println!(\"a long line\"); }\n#+end_src\n";
        let markdown = "# Heading with several words\n\nA paragraph of words that wraps.\n\n\
                        - item one that is long\n  - nested item two that is long\n\n\
                        | a | long header |\n|---|---|\n| 1 | a long cell value |\n\n\
                        ```rust\nfn main() { println!(\"a long line\"); }\n```\n";
        for (source, path) in [(org, "n.org"), (markdown, "n.md")] {
            for width in 3..=9usize {
                let mut app = App::new(source, Path::new(path), width, 20);
                let mut canvas = Canvas::new(width, 20);
                app.draw(&mut canvas).unwrap();
                for row in canvas.text_rows() {
                    assert!(
                        super::visible_width(&row) <= width,
                        "{path} at {width}: {row:?}"
                    );
                }
                for ch in ['j', 'j', 'j', 'G'] {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                    app.draw(&mut canvas).unwrap();
                }
            }
        }
    }

    #[test]
    fn heading_search_shows_the_whole_keyword_at_any_width() {
        let source = "#+SEQ_TODO: 待办(t) | 已办(d) e\u{301}\n\
                      * TODO A rather long heading title that fills the whole picker row width\n\
                      ** DONE Another long heading title that fills the whole picker row width\n\
                      ** 待办 Wide keyword heading path that fills the whole picker row width\n\
                      ** 已办 Combining e\u{301} keyword heading path that fills the whole picker row width\n\
                      ** e\u{301} Combining keyword badge path that fills the whole picker row width\n";
        for width in [100, 54, 30] {
            let mut app = App::new(source, Path::new("x.org"), width, 20);
            app.start_outline_search();
            for ch in "heading".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            // Put the selected face on a child result while leaving the other
            // badges unselected; every badge should share the same cell edge.
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            let mut canvas = Canvas::new(width, 20);
            app.draw(&mut canvas).unwrap();
            let rows = canvas.text_rows();
            let mut badge_ends = Vec::new();
            for keyword in ["TODO", "DONE", "待办", "已办", "e\u{301}"] {
                let row = rows
                    .iter()
                    .find(|row| row.trim_end().ends_with(keyword))
                    .unwrap_or_else(|| panic!("{keyword} at {width}: {rows:#?}"));
                let trimmed = row.trim_end();
                let badge_start = trimmed.len() - keyword.len();
                badge_ends.push(
                    super::visible_width(&trimmed[..badge_start]) + super::visible_width(keyword),
                );
            }
            let selected = rows
                .iter()
                .find(|row| row.contains('»'))
                .unwrap_or_else(|| panic!("selected result at {width}: {rows:#?}"));
            assert!(
                selected.trim_end().ends_with("DONE"),
                "selected result at {width}: {selected:?}"
            );
            assert!(
                badge_ends.iter().all(|end| *end == badge_ends[0]),
                "badge cell ends at {width}: {badge_ends:?}; {rows:#?}"
            );
        }
    }

    #[test]
    fn the_org_search_prompt_shows_the_match_count_like_the_source_view() {
        let source = "* A\ncommon word common\n* B\nmore common here\ncommon again\n";
        for width in [100, 54] {
            let mut app = App::new(source, Path::new("x.org"), width, 20);
            app.start_search(1);
            for ch in "common".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let count = app.search().unwrap().occurrences.occurrences.len();
            assert!(count > 1);
            let mut canvas = Canvas::new(width, 20);
            app.draw(&mut canvas).unwrap();
            let rows = canvas.text_rows();
            let prompt = rows
                .iter()
                .find(|row| row.contains("Isearch"))
                .unwrap_or_else(|| panic!("{rows:#?}"));
            assert!(
                prompt.trim_start().starts_with(&format!("1/{count}")),
                "{prompt:?}"
            );
        }
    }

    #[test]
    fn repeated_heading_key_restores_the_original_viewport() {
        let source = (1..=30)
            .map(|index| format!("* Heading {index}\nBody {index}.\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 100, 30);
        app.set_point_row(20);
        app.top = 12;
        app.start_outline_search();
        for ch in "Heading 29".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_ne!(app.top, 12);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        assert_eq!(app.cursor, 20);
        assert_eq!(app.top, 12);
        assert!(app.search().unwrap().query.is_empty());
    }

    #[test]
    fn control_g_in_heading_search_matches_escape() {
        for cancel in [KeyCode::Esc, KeyCode::Char('g')] {
            let mut app = app();
            app.set_fold(Some(true));
            let origin = app.cursor;
            let folded = app.folded.clone();
            app.start_outline_search();
            for ch in "Child".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let modifiers = if cancel == KeyCode::Esc {
                KeyModifiers::NONE
            } else {
                KeyModifiers::CONTROL
            };
            assert!(!app.key(KeyEvent::new(cancel, modifiers)));
            assert!(app.search().is_none());
            assert_eq!(app.cursor, origin);
            assert_eq!(app.folded, folded);
        }
    }

    #[test]
    fn tree_search_reveals_folded_descendants_and_cancel_restores_folds() {
        let mut app = app();
        app.set_fold(Some(true));
        let origin = app.cursor;
        assert!(!app.view.text.contains("Child"));
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        assert_eq!(app.search().unwrap().mode, SearchMode::Headings);
        for ch in "Child".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 1);
        assert_eq!(app.outline[1].path, "First / Child");
        assert!(app.view.text.contains("Child"));
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search().is_none());
        assert_eq!(app.cursor, origin);
        assert!(!app.view.text.contains("Child"));
        assert!(app.folded.contains(&app.outline[0].offset));

        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
        for ch in "Child".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search().is_none());
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        assert!(!app.folded.contains(&app.outline[0].offset));
    }

    #[test]
    fn long_heading_paths_keep_the_leaf_visible() {
        let path =
            "C1190 — lowering of admitted Rel programs into Ergodis rules end to end / Next step";
        let clipped = clip_outline_path(path, 36);
        assert!(clipped.starts_with("… "));
        assert!(clipped.ends_with(" / Next step"));
        assert!(
            clipped
                .chars()
                .map(|ch| ch.width().unwrap_or(0))
                .sum::<usize>()
                <= 36
        );
    }

    #[test]
    fn tree_preview_reveals_every_folded_ancestor() {
        let mut app = App::new(
            "* Root\n** Mid\n*** Leaf\nBody.\n* Other\n",
            Path::new("x.org"),
            80,
            24,
        );
        let root = app.outline[0].offset;
        let mid = app.outline[1].offset;
        app.folded.extend([root, mid]);
        app.reflow(80, 24);
        app.start_outline_search();
        for ch in "Leaf".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.heading_at_cursor().unwrap().title, "Leaf");
        assert!(!app.folded.contains(&root));
        assert!(!app.folded.contains(&mid));
        app.cancel_search();
        assert!(app.folded.contains(&root));
        assert!(app.folded.contains(&mid));
    }

    #[test]
    fn incremental_search_accepts_then_uses_normal_navigation() {
        let mut app = app();
        app.start_search(1);
        for ch in "banana".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let first = app.cursor;
        assert!(app.plain_rows()[first].contains("banana"));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.heading_at_cursor().unwrap().title, "Second");
        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search().is_none());
    }

    #[test]
    fn isearch_keeps_its_panel_height_while_query_changes() {
        let mut app = app();
        let original_cursor = app.cursor;
        let normal_viewport = app.viewport_height();
        app.start_search(1);
        assert!(app.search().unwrap().matches.is_empty());
        let search_rows = app.search_rows();
        assert_eq!(search_rows, line_search_result_rows(app.height));
        assert_eq!(app.viewport_height(), normal_viewport - search_rows - 1);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(!app.search().unwrap().matches.is_empty());
        assert_eq!(app.search_rows(), search_rows);
        assert_ne!(app.cursor, original_cursor);
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(app.search().unwrap().matches.is_empty());
        assert_eq!(app.search_rows(), search_rows);
        assert_eq!(app.viewport_height(), normal_viewport - search_rows - 1);
        assert_eq!(app.cursor, original_cursor);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.start_outline_search();
        assert_eq!(app.search().unwrap().matches.len(), app.outline.len());
        assert!(app.search_rows() > 0);
    }

    #[test]
    fn swiper_candidates_preview_and_accept_the_selected_line() {
        let mut app = app();
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        for ch in "banana".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search().unwrap().matches.len(), 2);
        let first = app.cursor;
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(app.cursor > first);
        let second = app.cursor;
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, second);
        assert_eq!(app.search().unwrap().direction, -1);
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, second);
        assert_eq!(app.search().unwrap().direction, 1);
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search().is_none());
        assert_eq!(app.cursor, first);
        assert_eq!(app.active_query(), "");
    }

    #[test]
    fn line_search_reaches_results_on_both_sides_of_origin() {
        let mut app = App::new(
            "* Root\n needle one\n needle two\n needle three\n needle four\n",
            Path::new("x.org"),
            80,
            24,
        );
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(3))
                .unwrap(),
        );
        app.start_search(1);
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let lines = |app: &App| {
            app.search()
                .unwrap()
                .matches
                .iter()
                .map(|row| app.view.source_lines[*row].unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(&app), [2, 3, 4, 5]);
        assert_eq!(
            app.search().unwrap().occurrences.selected().unwrap().row,
            app.view.row_for_line(3).unwrap()
        );
        for _ in 0..3 {
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(app.view.source_lines[app.cursor], Some(2));
        assert_eq!(lines(&app), [2, 3, 4, 5]);
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.view.source_lines[app.cursor], Some(3));
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(lines(&app), [2, 3, 4, 5]);
        assert_eq!(app.view.source_lines[app.cursor], Some(3));
    }

    #[test]
    fn raw_line_jump_finds_a_line_folded_into_a_reflowed_paragraph() {
        let source = "* Root\nA short opening\ncontinued by the next source line.\n";
        let mut app = App::new(source, Path::new("x.org"), 120, 24);
        let row = app.view.row_for_line(2).unwrap();
        assert_eq!(app.view.row_for_line(3), Some(row));
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(2)))
            .unwrap();
        assert_eq!(app.cursor, row);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(3)))
            .unwrap();
        assert_eq!(app.cursor, row);
    }

    #[test]
    fn tab_completes_selected_isearch_word() {
        let mut app = App::new(
            "* Root\nResolve named objects.\n",
            Path::new("x.org"),
            80,
            24,
        );
        app.start_search(1);
        for ch in "reso".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let search = app.search().unwrap();
        assert_eq!(search.query, "Resolve");
        assert_eq!(search.input_cursor, 7);
        assert_eq!(search.matches.len(), 1);
    }

    #[test]
    fn swiper_control_g_cancels_without_exiting_explorer() {
        let mut app = app();
        let origin = app.cursor;
        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_ne!(app.cursor, origin);
        assert!(!app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        assert!(app.search().is_none());
        assert_eq!(app.cursor, origin);
        assert!(!app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        assert!(!app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    }

    #[test]
    fn empty_outline_keeps_contents_visible() {
        let mut app = App::new("plain paragraph\n", Path::new("plain.org"), 80, 24);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        assert!(!app.tree_only());
        assert_eq!(
            app.echo_message.as_deref(),
            Some("No outline for this file")
        );
    }

    #[test]
    fn escape_cancels_tree_and_restores_contents_position() {
        let mut app = app();
        let origin = (app.cursor, app.top);
        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(!app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!app.tree_only());
        assert_eq!((app.cursor, app.top), origin);
    }

    #[test]
    fn line_search_matches_words_in_any_order_and_unicode_case() {
        let app = App::new("One banana again\n\nİstanbul\n", Path::new("x.org"), 80, 24);
        assert_eq!(app.matches("ban aga"), vec![0]);
        assert_eq!(app.matches("aga ban"), vec![0]);
        assert_eq!(app.matches("i"), vec![0]);
        assert_eq!(app.matches("!ban i"), Vec::<usize>::new());
        assert_eq!(app.matches("İ"), vec![2]);
        assert_eq!(app.matches("one"), vec![0]);
        assert_eq!(app.matches("One"), vec![0]);
        assert_eq!(app.matches("ONE"), Vec::<usize>::new());
        assert_eq!(app.matches("^one"), vec![0]);
        assert_eq!(app.matches("^ban"), Vec::<usize>::new());
    }

    #[test]
    fn line_search_reveals_folded_text_and_cancel_restores_folds() {
        let mut app = App::new(
            "* Root\n** Child\nA secret value.\n* Other\nUnrelated.\n",
            Path::new("x.org"),
            80,
            24,
        );
        let root = app.outline[0].offset;
        let child = app.outline[1].offset;
        app.folded.extend([root, child]);
        app.reflow(80, 24);
        app.start_search(1);
        for ch in "secret".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.view.text.contains("secret"));
        assert!(!app.folded.contains(&root));
        assert!(!app.folded.contains(&child));
        assert_eq!(app.search().unwrap().matches.len(), 1);
        app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(app.folded.contains(&root));
        assert!(app.folded.contains(&child));
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(app.view.text.contains("secret"));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.folded.contains(&root));
        assert!(app.folded.contains(&child));
    }

    #[test]
    fn search_word_keys_work_in_both_modes() {
        for mode in [SearchMode::Lines, SearchMode::Headings] {
            let mut app = app();
            if mode == SearchMode::Lines {
                app.start_search(1);
            } else {
                app.start_outline_search();
            }
            for ch in "alpha beta".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
            assert_eq!(app.search().unwrap().input_cursor, 6);
            app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
            assert_eq!(app.search().unwrap().query, "alpha ");
            app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
            assert_eq!(app.search().unwrap().input_cursor, 0);
            app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
            assert_eq!(app.search().unwrap().input_cursor, 5);
        }
    }

    #[test]
    fn named_endpoints_select_native_search_results_without_moving_query_point() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        use crossterm::event::Event;
        let source = (0..5)
            .map(|index| format!("* Row {index}\nneedle\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("search.org"), 80, 18);
        app.start_search(1);
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(app.search().unwrap().matches.len() >= 2);
        app.move_search_match(2, false);
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        let query = app.search().unwrap().query.clone();
        let cursor = app.search().unwrap().input_cursor;
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::Isearch],
            &[],
        );
        let press_command = |app: &mut App, map: &mut Keymap, key: KeyEvent, expected| {
            let Resolution::Command(command) = map.feed(key) else {
                panic!("picker key did not resolve to a named command");
            };
            assert_eq!(command, expected);
            let Event::Key(key) = super::palette_event(command).unwrap() else {
                panic!("picker command did not adapt to a key event");
            };
            app.key(key);
        };
        press_command(
            &mut app,
            &mut map,
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            Command::SelectionStart,
        );
        assert_eq!(app.search().unwrap().occurrences.selected, 0);
        assert_eq!(app.search().unwrap().query, query);
        assert_eq!(app.search().unwrap().input_cursor, cursor);
        let last = app.search().unwrap().occurrences.occurrences.len() - 1;
        press_command(
            &mut app,
            &mut map,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            Command::InputEnd,
        );
        assert_eq!(
            app.search().unwrap().occurrences.selected,
            0,
            "C-e only moves query point"
        );
        assert_eq!(app.search().unwrap().input_cursor, query.chars().count());
        press_command(
            &mut app,
            &mut map,
            KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            Command::SelectionEnd,
        );
        assert_eq!(app.search().unwrap().occurrences.selected, last);
        assert_eq!(app.search().unwrap().query, query);
        press_command(
            &mut app,
            &mut map,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            Command::InputStart,
        );
        assert_eq!(
            app.search().unwrap().occurrences.selected,
            last,
            "C-a only moves query point"
        );
        assert_eq!(app.search().unwrap().input_cursor, 0);
    }

    #[test]
    fn shifted_minus_enters_underscore_in_org_search_modes() {
        let source = "* sample_day\nThe sample_day value.\n";
        for mode in [SearchMode::Lines, SearchMode::Headings] {
            let mut app = App::new(source, Path::new("x.org"), 80, 16);
            if mode == SearchMode::Lines {
                app.start_search(1);
            } else {
                app.start_outline_search();
            }
            for key in [
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('-'), KeyModifiers::SHIFT),
            ] {
                app.key(key);
            }
            assert_eq!(app.search().unwrap().query, "s_");
        }
    }

    #[test]
    fn outline_menu_preamble_uses_the_tree_face_and_keeps_match_italics() {
        let mut app = App::new(
            "Preamble.\n* First\nbody\n",
            Path::new("preamble.org"),
            80,
            24,
        );
        app.start_outline_search();
        let mut frame = Canvas::new(80, 24);
        app.draw(&mut frame).unwrap();
        let panel = app.frame_layout().panel.candidates;
        let column = panel.x + super::search_ui::RESULT_INDENT;
        let cell = frame.row(panel.y)[column];
        assert!(frame.row_text(panel.y).contains("Front Matter"));
        assert_eq!(
            frame.palette.rgb_of(cell.fg),
            super::faces::OUTLINE_FRONT_MATTER.get().fg
        );
        assert_ne!(cell.attrs & ov_render::Face::ITALIC, 0);
        let ordinary = frame.row(panel.y + 1)[column];
        assert_eq!(ordinary.attrs & ov_render::Face::ITALIC, 0);
        app.key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::NONE));
        app.draw(&mut frame).unwrap();
        let cell = frame.row(panel.y)[column];
        assert_eq!(
            frame.palette.rgb_of(cell.fg),
            super::faces::SEARCH_CURRENT_MATCH.get().fg
        );
        assert_ne!(cell.attrs & ov_render::Face::ITALIC, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                colored_outline_path(&app.outline[0], 80);
            }
        });
        assert!(
            allocations <= 40,
            "preamble label formatting allocated {allocations} times"
        );
    }

    #[test]
    fn heading_paths_keep_outline_colors_and_line_highlight() {
        let app = App::new("* TODO Parent\n** DONE Child\n", Path::new("x.org"), 80, 24);
        let path = colored_outline_path(&app.outline[1], 40);
        assert!(path.contains(&format!("{}Parent", super::faces::ORG_LEVEL_1.ansi)));
        assert!(path.contains(&format!("{}Child", super::faces::ORG_LEVEL_2.ansi)));
        assert_eq!(strip_ansi(&path), "Parent / Child");
        assert_eq!(app.outline[1].keyword.as_deref(), Some("DONE"));
        let mut line = Canvas::new(14, 1);
        line.text(
            0,
            0,
            &format!("{}Title\x1b[0m", super::faces::ORG_LEVEL_1.ansi),
            12,
        );
        line.fill_background(0, 0, 12, super::faces::SELECTED_LINE.bg.unwrap());
        let row = line.row(0);
        assert_eq!(rgb(&line, row[0].bg), Some([38, 38, 38]));
        assert_eq!(rgb(&line, row[0].fg), super::faces::ORG_LEVEL_1.get().fg);
        assert_eq!(rgb(&line, row[11].bg), Some([38, 38, 38]));
        assert_eq!(rgb(&line, row[12].bg), None);
    }

    #[test]
    fn shifted_window_mouse_hits_document_links_point_and_modeline() {
        use super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
        let mut app = App::new(
            "* Root\n[[https://example.com][target]]\n\nPlain body\n** Child\nChild body\n",
            Path::new("shifted.org"),
            40,
            10,
        );
        let layout = FrameLayout::in_rect(
            FrameId(2),
            WindowId::at(3),
            super::canvas::Rect {
                x: 7,
                y: 3,
                width: 40,
                height: 10,
            },
            PanelRequest::default(),
            1,
        );
        let mut frame = Canvas::new(60, 18);
        app.draw_in(&mut frame, layout).unwrap();
        let hit = app.link_hits()[0].clone();
        let at = |kind, row: usize, column: usize| {
            layout
                .route_mouse(MouseEvent {
                    kind,
                    row: (3 + row) as u16,
                    column: (7 + column) as u16,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap()
                .event
        };
        app.mouse(at(MouseEventKind::Moved, hit.row + HEADER_ROWS, hit.start));
        assert_eq!(app.hovered_link, Some((hit.row, hit.start, hit.end)));
        let plain_row = app
            .plain_rows()
            .iter()
            .position(|row| row.contains("Plain body"))
            .unwrap();
        app.mouse(at(
            MouseEventKind::Down(MouseButton::Left),
            plain_row + HEADER_ROWS,
            2,
        ));
        assert_eq!(app.cursor, plain_row);
        assert!(app.hovered_link.is_none());
        let modeline = at(MouseEventKind::Down(MouseButton::Left), 8, 2);
        assert!(super::modeline_filename_hit(
            &app,
            40,
            modeline.row as usize,
            modeline.column as usize,
            layout.rects.modeline.y - layout.rects.total.y
        ));
        app.top = plain_row;
        let header_hit = app.breadcrumb(40).1[0];
        let (handled, _) = app.header_mouse(at(
            MouseEventKind::Down(MouseButton::Left),
            0,
            header_hit.start,
        ));
        assert!(handled);
        app.enter_tree();
        app.tree_mouse(at(
            MouseEventKind::Down(MouseButton::Left),
            HEADER_ROWS + 1,
            3,
        ));
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
    }

    #[test]
    fn visible_links_map_to_screen_positions_and_hidden_links_do_not() {
        let mut app = App::new(
            "* COMMENT meta\n[[file:hidden.org][Hidden]]\n* Root\n[[file:shown.org][=Visible=]]\n",
            Path::new("x.org"),
            80,
            24,
        );
        assert_eq!(app.link_hits().len(), 1);
        let hit = &app.link_hits()[0];
        assert_eq!(hit.target, "file:shown.org");
        assert!(app.plain_rows()[hit.row].contains("Visible"));
        let event = MouseEvent {
            kind: MouseEventKind::Moved,
            column: hit.start as u16,
            row: (hit.row + HEADER_ROWS) as u16,
            modifiers: KeyModifiers::NONE,
        };
        let hover = (hit.row, hit.start, hit.end);
        assert!(app.mouse(event));
        assert_eq!(app.hovered_link, Some(hover));
        assert!(app
            .echo_message
            .as_deref()
            .unwrap_or("")
            .contains("file:shown.org"));
        app.folded.insert(app.outline[1].offset);
        app.reflow(80, 24);
        assert!(app.link_hits().is_empty());
        assert_eq!(elisp_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }

    #[test]
    fn click_off_a_link_clears_the_hover() {
        let source = "* Root\n[[file:shown.org][Visible]]\n\nplain text\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        let hit = app.link_hits()[0].clone();
        let at = |kind, column: usize, row: usize| MouseEvent {
            kind,
            column: column as u16,
            row: (row + HEADER_ROWS) as u16,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(at(MouseEventKind::Moved, hit.start, hit.row));
        assert_eq!(app.hovered_link, Some((hit.row, hit.start, hit.end)));
        app.mouse(at(MouseEventKind::Down(MouseButton::Left), 40, hit.row + 2));
        assert_eq!(app.hovered_link, None);
        assert_eq!(app.echo_message, None);
    }

    #[test]
    fn markdown_code_spans_hold_no_mouse_targets() {
        let source = "# Links\n\nCode `[[f:a][fake]]` then [real](https://example.com/r), \
                      code `<<t>>` then a <<here>> target.\n\n\
                      | Form | Real |\n|---|---|\n| `[[f:b][cell]]` | [[f:c][cell link]] |\n";
        let app = App::new(source, Path::new("links.md"), 100, 24);
        let targets: Vec<_> = app.link_hits().into_iter().map(|hit| hit.target).collect();
        assert_eq!(targets, ["https://example.com/r", "#here", "f:c"]);
        let real = &app.link_hits()[0];
        assert_eq!(&app.plain_rows()[real.row][real.start..real.end], "real");
    }

    #[test]
    fn table_cell_links_are_mouse_targets() {
        let source = "* Routes\n| Result | Required route |\n|--------+----------------|\n| Cubic | See [[#sec:proof][the proof section]]. |\n";
        let app = App::new(source, Path::new("routes.org"), 70, 24);
        assert_eq!(drawn_link_targets(source), vec!["#sec:proof"]);
        assert_eq!(app.link_hits().len(), 1);
        assert_eq!(app.link_hits()[0].target, "#sec:proof");
        assert!(app.plain_rows()[app.link_hits()[0].row].contains("the proof section"));
    }

    #[test]
    fn links_in_org_blocks_are_mouse_targets() {
        let source = "* Routes\n#+begin_center\n| Result | [[#proof][the proof]] | [[#empty][]] |\n#+end_center\n#+begin_src sh\necho [[#other][another proof]]\n#+end_src\n";
        let app = App::new(source, Path::new("routes.org"), 90, 24);
        assert_eq!(
            drawn_link_targets(source),
            vec!["#proof", "#empty", "#other"]
        );
        assert_eq!(app.link_hits().len(), 3);
        assert_eq!(app.link_hits()[0].target, "#proof");
        assert_eq!(app.link_hits()[1].target, "#empty");
        assert_eq!(app.link_hits()[2].target, "#other");
    }

    /// The targets of the links `App` found in `source` (opened as `path`),
    /// with the text each one covers on screen.
    fn link_texts(source: &str, path: &str) -> Vec<(String, String)> {
        let app = App::new(source, Path::new(path), 100, 40);
        app.link_hits()
            .into_iter()
            .map(|hit| {
                let shown: String = app.plain_rows()[hit.row]
                    .chars()
                    .skip(hit.start)
                    .take(hit.end - hit.start)
                    .collect();
                (hit.target.clone(), shown)
            })
            .collect()
    }

    #[test]
    fn bare_urls_in_org_prose_are_mouse_targets_at_their_columns() {
        let source = "* See https://a.org/x, now
Text https://b.org/y. And [[#c][label]] then http://d.org/z)
- item *https://e.org* and _under https://f.org_ ok <https://j.org> angle
| cell https://g.org | other |
# comment https://h.org
: fixed https://i.org
";
        // `_under https://f.org_` is no link: the URL would run into the
        // closing marker of the emphasis around it.
        let links = link_texts(source, "urls.org");
        let expected = [
            "https://a.org/x",
            "https://b.org/y",
            "#c",
            "http://d.org/z",
            "https://e.org",
            "https://j.org",
            "https://g.org",
            "https://h.org",
            "https://i.org",
        ];
        let targets: Vec<&str> = links.iter().map(|(target, _)| target.as_str()).collect();
        assert_eq!(targets, expected, "{links:?}");
        for (target, shown) in &links {
            let label = if target == "#c" { "label" } else { target };
            assert_eq!(shown, label);
        }
    }

    #[test]
    fn bare_urls_are_not_links_inside_other_objects_or_blocks() {
        let cases = [
            "=https://a.org= and ~https://b.org~\n",
            "`https://c.org` tick\n",
            "[[https://d.org][see https://e.org]] and [[https://f.org][f]]\n",
            "#+begin_src sh\ncurl https://h.org\n#+end_src\n",
            "#+begin_example\nhttps://i.org\n#+end_example\n",
            "#+begin_quote\nhttps://j.org\n#+end_quote\n",
            ":PROPERTIES:\n:URL: https://k.org\n:END:\n",
            "\\begin{equation}\nhttps://l.org\n\\end{equation}\n",
            "#+title: https://m.org\n",
            "\\[ https://n.org \\]\n",
            "$a https://o.org b$ math\n",
            "xhttps://p.org prefixed\n",
            "ftp://q.org other scheme\n",
        ];
        for case in cases {
            let source = format!("* Head\n{case}");
            // A bracket link shows its label; a bare URL shows its target.
            let bare: Vec<_> = link_texts(&source, "no.org")
                .into_iter()
                .filter(|(target, shown)| target == shown)
                .collect();
            assert!(bare.is_empty(), "{case:?}: {bare:?}");
        }
    }

    #[test]
    fn bare_urls_in_markdown_skip_literal_spans() {
        let source = "# Head\n\nSee https://a.org/x and `https://b.org` and [t](https://d.org) end.\n\n```sh\ncurl https://e.org\n```\n";
        let links = link_texts(source, "urls.md");
        let bare: Vec<&str> = links
            .iter()
            .filter(|(target, shown)| target == shown)
            .map(|(target, _)| target.as_str())
            .collect();
        assert_eq!(bare, ["https://a.org/x"], "{links:?}");
        assert!(links
            .iter()
            .any(|(target, shown)| target == "https://d.org" && shown == "t"));
    }

    #[test]
    fn a_bare_url_wider_than_the_window_is_one_target() {
        let url = "https://example.org/a/very/long/path/that/cannot/fit/on/one/row/of/this/window";
        let source = format!("* Head\nSee {url} then https://b.org\n");
        let app = App::new(&source, Path::new("wrap.org"), 40, 20);
        // The word breaks at the edge, and every row of it is a hit on the
        // same whole target, reading back as the URL.
        let hits: Vec<_> = app
            .link_hits()
            .into_iter()
            .filter(|hit| hit.target == url)
            .collect();
        assert!(hits.len() > 1, "{:?}", app.plain_rows());
        let shown: String = hits
            .iter()
            .map(|hit| app.view.plain_row(hit.row)[hit.start..hit.end].trim())
            .collect();
        assert_eq!(shown, url, "{:?}", app.plain_rows());
        assert!(app
            .link_hits()
            .into_iter()
            .any(|hit| hit.target == "https://b.org"));
    }

    /// The targets of the links and anchors a wide window over `source`
    /// draws, unfolded, each once.
    fn drawn_link_targets(source: &str) -> Vec<String> {
        let mut app = App::new(source, Path::new("links.org"), 200, 30);
        app.folded = Folds::new();
        app.reflow(200, 30);
        let mut links = app.view.links().to_vec();
        links.dedup_by_key(|link| link.drawn);
        links
            .into_iter()
            .map(|link| link.drawn.target_text(&app.source))
            .collect()
    }

    #[test]
    fn links_skip_math_in_linear_time() {
        let source = "* Math\n\\[\n[[#inside]]\n\\]\nAfter [[#outside][out]].\n";
        assert_eq!(drawn_link_targets(source), ["#outside"]);
        // One math kind absent used to make each step rescan to the end.
        crate::alloc_count::assert_linear_time("math link scan", 20_000, |lines| {
            let mut large = String::from("* Math\n");
            for _ in 0..lines {
                large.push_str("Inline \\(x\\) and more text.\n");
            }
            large.push_str("[[#end][end]]\n");
            let targets = drawn_link_targets(&large);
            assert_eq!(targets, ["#end"]);
        });
    }

    #[test]
    fn pandoc_latex_labels_are_link_targets() {
        let source = "* Proof\nA calculation \\[x=1.\\label{eq:sample}\\]\nSee [[#eq:sample][the equation]].\n";
        let path = Path::new("proof.org");
        let target = super::internal_link(source, path, "#eq:sample").unwrap();
        assert!(matches!(target, Some(super::InternalLink::Here(_))));
        let app = App::new(source, path, 80, 18);
        assert!(app
            .link_hits()
            .into_iter()
            .any(|hit| hit.target == "#eq:sample" && app.plain_rows()[hit.row].contains('🏳')));
    }

    #[test]
    fn anchor_sigils_hover_with_their_own_targets() {
        let source = "* Root\nFirst <<first>> then <<second>>.\nSee [[#second][second]].\n";
        let mut app = App::new(source, Path::new("proof.org"), 80, 18);
        assert_eq!(
            app.link_hits()
                .into_iter()
                .map(|hit| hit.target)
                .collect::<Vec<_>>(),
            vec!["#first", "#second", "#second"]
        );
        let hit = app.link_hits()[1].clone();
        let event = MouseEvent {
            kind: MouseEventKind::Moved,
            column: hit.start as u16,
            row: (hit.row + HEADER_ROWS) as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.mouse(event));
        assert_eq!(app.echo_message.as_deref(), Some("#second"));
    }

    /// Hovering a link echoes its target as a transient echo, which the
    /// echo logger skips; an ordinary echo still logs.
    #[test]
    fn a_hover_echo_in_an_org_buffer_is_transient_and_stays_out_of_the_log() {
        let mut log = super::message_log::MessageLog::default();
        let mut app = App::new(
            "* Root\nSee [[#a][label]].\n<<a>>\n",
            Path::new("h.org"),
            80,
            18,
        );
        let hit = app.link_hits()[0].clone();
        assert!(app.mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: hit.start as u16,
            row: (hit.row + HEADER_ROWS) as u16,
            modifiers: KeyModifiers::NONE,
        }));
        let echo = app.echo_message.as_ref().expect("the hover echoes");
        assert_eq!(&**echo, "#a");
        assert_eq!(echo.kind(), super::message_log::EchoKind::Transient);
        log.note_echo(&echo.to_string(), echo.kind());
        assert_eq!(log.entries().count(), 0, "a hover adds nothing to *log*");

        let ordinary = super::message_log::Echo::from("No child headings".to_owned());
        log.note_echo(&ordinary, ordinary.kind());
        assert_eq!(log.entries().count(), 1);
    }

    #[test]
    fn bracketed_pandoc_link_label_targets_the_whole_link() {
        let source = "* Proof\nSee [[#eq:sample][[eq:sample]]].\n";
        let app = App::new(source, Path::new("proof.org"), 80, 18);
        assert_eq!(app.link_hits().len(), 1);
        assert_eq!(app.link_hits()[0].target, "#eq:sample");
    }

    #[test]
    fn hidden_anchor_jump_pulses_following_visible_line() {
        let source = "* Root\nSee [[anchor][go]].\n<<anchor>>\nTarget text.\n";
        let mut app = App::new(source, Path::new("proof.org"), 80, 18);
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(3)))
            .unwrap();
        app.pulse_link_target("anchor");
        assert_eq!(app.view.source_lines[app.cursor], Some(4));
        assert_eq!(app.current_mark().unwrap().source_line, 3);
        assert_eq!(
            app.source_point().unwrap().byte(),
            source.find("<<anchor>>").unwrap()
        );
        assert_eq!(app.editor_origin().unwrap().line_column(), (3, 1));
        assert_eq!(app.link_flash.as_ref().unwrap().line, 4);
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "");
        app.pulse_current_line();
        assert_eq!(app.link_flash.as_ref().unwrap().line, 4);
    }

    #[test]
    fn invisible_literal_link_does_not_shift_hover_targets() {
        let source = "* Root\n~[[#ghost][ghost]]~ and [[#real][real]].\n";
        let app = App::new(source, Path::new("proof.org"), 80, 18);
        assert_eq!(app.link_hits().len(), 1);
        assert_eq!(app.link_hits()[0].target, "#real");
    }

    #[test]
    fn nested_math_brackets_do_not_shift_link_hover_targets() {
        let source = "* Lemma\n\\(R_{Z,\\mathrm{src}}^{\\mathrm{red}}\n=\\mathbf C[[X_d,\\sigma']]_{\\mathrm{gr}}[\\sigma^0]\\) is the ring.\nSee [[#proof][the proof]].\n";
        let app = App::new(source, Path::new("proof.org"), 100, 18);
        assert_eq!(app.link_hits().len(), 1);
        assert_eq!(app.link_hits()[0].target, "#proof");
    }

    #[test]
    fn wrapped_block_link_keeps_the_same_mouse_target() {
        let source = "* Routes\n#+begin_quote\n[[#proof][a long description of the proof and its consequences]]\n#+end_quote\n";
        let app = App::new(source, Path::new("routes.org"), 36, 18);
        assert!(
            app.link_hits().len() >= 2,
            "wrapped link rows must all be clickable"
        );
        assert!(app
            .link_hits()
            .into_iter()
            .all(|link| link.target == "#proof"));
    }

    #[test]
    fn wrapped_paragraph_link_keeps_the_same_mouse_target() {
        let source = "* Revision links\n- Historical project-root-relative Org: [[file-rev:c18f65698:deleted-historical.org][deleted historical.org from project root]]\n";
        let mut app = App::new(source, Path::new("proof.org"), 58, 18);
        let target = "file-rev:c18f65698:deleted-historical.org";
        let hits: Vec<_> = app
            .link_hits()
            .into_iter()
            .filter(|hit| hit.target == target)
            .collect();
        assert!(hits.len() >= 2, "the wrapped link must span multiple rows");
        assert!(hits.windows(2).all(|pair| pair[0].row < pair[1].row));
        let events: Vec<_> = hits
            .into_iter()
            .map(|hit| MouseEvent {
                kind: MouseEventKind::Moved,
                column: hit.start as u16,
                row: (hit.row + HEADER_ROWS) as u16,
                modifiers: KeyModifiers::NONE,
            })
            .collect();
        for event in &events {
            assert_eq!(app.link_at(*event).as_deref(), Some(target));
        }
        app.echo_message = Some("Link failed: target missing".to_owned().into());
        for event in events {
            assert!(app.mouse(event));
            assert_eq!(app.echo_message.as_deref(), Some(target));
            app.echo_message = Some("Link failed: target missing".to_owned().into());
        }
    }

    #[test]
    fn reflowed_multiline_paragraph_link_keeps_target_on_each_visual_row() {
        let source = "* Finding\npatient and doctor (billed to org 144) and renamed that patient with a form\nPOST. Group users can pull whole lists; 20-35 office-subtree controllers\nrender another customer's record. Only a browser URL edit is needed, and\non this branch the GET search forms drop the argument for the user (see\n[[id:85f6c711-3f72-4cd3-9730-4444feff69f0][Scoped search pages return unscoped results]]). The top-level /order/ lists stay scoped.\n";
        for width in 55..130 {
            let app = App::new(source, Path::new("review.org"), width, 20);
            let hits: Vec<_> = app
                .link_hits()
                .into_iter()
                .filter(|hit| hit.target.starts_with("id:85f6"))
                .collect();
            let label = hits
                .iter()
                .map(|hit| app.view.plain_row(hit.row)[hit.start..hit.end].trim())
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(
                label,
                "Scoped search pages return unscoped results",
                "width {width}: {:?} {:?}",
                app.plain_rows(),
                app.link_hits()
                    .into_iter()
                    .map(|hit| (hit.row, hit.start, hit.end, hit.target))
                    .collect::<Vec<_>>()
            );
            for hit in hits {
                let event = MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: hit.start as u16,
                    row: (hit.row + HEADER_ROWS) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                assert_eq!(
                    app.link_at(event).as_deref(),
                    Some(hit.target.as_str()),
                    "width {width}"
                );
            }
        }
    }

    #[test]
    fn source_block_regex_does_not_hide_later_link_targets() {
        let source = "* Earlier\n#+begin_src sh\ngrep -E \"^\\(foo\" file\n#+end_src\n* Later\n[[file-rev:abcd1234:src/target.py::5][target]] and [[#anchor][anchor]]\n";
        let app = App::new(source, Path::new("review.org"), 80, 20);
        assert_eq!(
            app.link_hits()
                .into_iter()
                .map(|hit| hit.target)
                .collect::<Vec<_>>(),
            vec!["file-rev:abcd1234:src/target.py::5", "#anchor"]
        );
    }

    #[test]
    fn end_of_file_keeps_five_blank_viewport_rows_without_blank_cursor_rows() {
        let source = (1..=60)
            .map(|line| format!("Line {line}\n\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("notes.org"), 80, 24);
        let (start, end) = app.content_range();
        let viewport = app.viewport_height();
        app.move_point(1000);
        assert_eq!(app.cursor, end - 1);
        assert_eq!(app.top, super::eof_max_top(start, end, viewport));
        assert_eq!(app.top + viewport - end, 5);
        assert!(app.cursor < end);
    }

    #[test]
    fn wrapped_centered_table_link_keeps_the_same_mouse_target() {
        let source = "* Routes\n#+begin_center\n| Result | Route |\n|--------+-------|\n| Cubic | [[#proof][a long description of the proof and its consequences]] |\n#+end_center\n";
        let app = App::new(source, Path::new("routes.org"), 48, 20);
        assert!(
            app.link_hits().len() >= 2,
            "wrapped link rows must all be clickable"
        );
        assert!(app
            .link_hits()
            .into_iter()
            .all(|link| link.target == "#proof"));
    }

    /// A wrapped table row shows its cells side by side, so the anchor a
    /// right-hand cell draws on the row's first line comes before the one a
    /// left-hand cell draws on its second: each hit goes to its own name.
    #[test]
    fn wrapped_table_row_anchors_go_to_their_own_targets() {
        let words = "one two three four five six seven eight nine ten eleven twelve \
            thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
        let source = format!(
            "* Anchors\n| {words} {words} <<alpha>> | <<beta>> x |\n\
             | [[#alpha][to alpha]] | [[#beta][to beta]] |\n"
        );
        for width in [100, 54] {
            let app = App::new(&source, Path::new("anchors.org"), width, 30);
            let hits = app.link_hits();
            let place = |target: &str| {
                let hit = hits
                    .iter()
                    .find(|hit| hit.target == target)
                    .unwrap_or_else(|| panic!("{target} at {width}: {:?}", app.plain_rows()));
                (hit.row, hit.start)
            };
            let (alpha, beta) = (place("#alpha"), place("#beta"));
            assert!(beta.0 < alpha.0, "{alpha:?} {beta:?} at {width}");
            assert!(beta.1 > alpha.1, "{alpha:?} {beta:?} at {width}");
            assert_eq!(
                app.view.plain_row(beta.0).chars().nth(beta.1),
                Some('🏳'),
                "{:?}",
                app.plain_rows()
            );
        }
    }

    #[test]
    fn wrapped_table_row_links_open_their_own_targets() {
        let source = "* Routes\n\
| Name | Sources | Notes |\n\
|------+---------+-------|\n\
| one | [[https://one.example/a][first alpha link text]] then https://one.example/bare-url-that-wraps?q=1 and [[https://one.example/b][second beta link text]] | [[https://two.example/c][gamma link text in notes]] plus https://two.example/d?q=2 |\n\
| two | [[https://three.example/e][epsilon]] | plain |\n";
        for width in [100, 54] {
            let app = App::new(source, Path::new("routes.org"), width, 30);
            // Every hit's drawn text must belong to its own target.
            let expected = [
                ("https://one.example/a", "first alpha link text"),
                (
                    "https://one.example/bare-url-that-wraps?q=1",
                    "https://one.example/bare-url-that-wraps?q=1",
                ),
                ("https://one.example/b", "second beta link text"),
                ("https://two.example/c", "gamma link text in notes"),
                ("https://two.example/d?q=2", "https://two.example/d?q=2"),
                ("https://three.example/e", "epsilon"),
            ];
            for (target, text) in expected {
                let mut drawn = String::new();
                for hit in app
                    .link_hits()
                    .into_iter()
                    .filter(|hit| hit.target == target)
                {
                    let row: Vec<char> = app.view.plain_row(hit.row).chars().collect();
                    let mut columns = 0;
                    for ch in row {
                        let next = columns + ch.width().unwrap_or(0);
                        if columns >= hit.start && next <= hit.end {
                            drawn.push(ch);
                        }
                        columns = next;
                    }
                }
                let squeezed = |text: &str| text.split_whitespace().collect::<String>();
                assert_eq!(
                    squeezed(&drawn),
                    squeezed(text),
                    "{target} at width {width}"
                );
            }
        }
    }

    #[test]
    fn property_drawer_links_are_rendered_and_mouse_targetable() {
        let source =
            "* Root\n:PROPERTIES:\n:ORIGINAL: [[* Target][Target link]]\n:END:\n* Target\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        assert!(app.link_hits().is_empty());
        app.show_drawers = true;
        app.reflow(80, 24);
        assert_eq!(app.link_hits().len(), 1);
        let hit = &app.link_hits()[0];
        assert_eq!(hit.target, "* Target");
        assert!(app.plain_rows()[hit.row].contains("Target link"));
        let event = MouseEvent {
            kind: MouseEventKind::Moved,
            column: hit.start as u16,
            row: (hit.row + HEADER_ROWS) as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.mouse(event));
        assert_eq!(app.echo_message.as_deref(), Some("* Target"));
    }

    #[test]
    fn mouse_wheel_scrolls_and_candidate_click_selects() {
        let source = format!(
            "* Root\n{}",
            (0..30).map(|n| format!("- item {n}\n")).collect::<String>()
        );
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        assert!(app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: (HEADER_ROWS + 1) as u16,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.top, 1);
        assert_eq!(app.cursor, 1);
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: (HEADER_ROWS + 1) as u16,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.cursor, 2);
        app.start_search(1);
        for ch in "item".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let panel = app.frame_layout().frame_panel();
        let search = app.search().unwrap();
        let first = first_visible_match(
            super::SearchSelection::match_count(search),
            super::SearchSelection::selected_index(search),
            app.search_rows(),
        );
        let click = |row: usize| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        };
        // The prompt row is not a result.
        let before = super::SearchSelection::selected_index(app.search().unwrap());
        app.mouse(click(panel.prompt.y));
        assert_eq!(
            super::SearchSelection::selected_index(app.search().unwrap()),
            before
        );
        // The first painted result row selects the first visible match.
        app.mouse(click(panel.candidates.y));
        assert_eq!(
            super::SearchSelection::selected_index(app.search().unwrap()),
            first
        );
        app.mouse(click(panel.candidates.y + 1));
        assert_eq!(
            super::SearchSelection::selected_index(app.search().unwrap()),
            first + 1
        );
        // The drawn result rows match these rows.
        let mut frame = Canvas::new(app.width, app.height);
        app.draw(&mut frame).unwrap();
        let painted = frame.row_text(panel.candidates.y + 1);
        let selected = app.search().unwrap().occurrences.at(first + 1).unwrap().row;
        assert!(
            painted.contains(app.plain_rows()[selected].trim()),
            "{painted:?} vs {:?}",
            app.plain_rows()[selected]
        );
        app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: panel.candidates.y as u16,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            super::SearchSelection::selected_index(app.search().unwrap()),
            first + 2
        );
    }

    #[test]
    fn tree_wheel_keeps_point_visible() {
        let source = (0..30)
            .map(|index| format!("* Heading {index}\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("x.org"), 80, 12);
        app.enter_tree();
        assert!(app.tree_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: HEADER_ROWS as u16,
            modifiers: KeyModifiers::NONE,
        }));
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(tree.top, 1);
        assert_eq!(tree.cursor, 1);
    }

    #[test]
    fn tree_double_click_opens_selected_heading() {
        let mut app = App::new(
            "#+TITLE: Review\n* Root\nRoot body.\n** Child\nBody.\n",
            Path::new("x.org"),
            80,
            12,
        );
        app.enter_tree();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: (HEADER_ROWS + 2) as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.tree_mouse(click));
        assert!(app.tree_only());
        assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
        assert!(app.tree_mouse(click));
        assert!(!app.tree_only());
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");

        app.enter_tree();
        let root = MouseEvent {
            row: (HEADER_ROWS + 1) as u16,
            ..click
        };
        assert!(app.tree_mouse(root));
        assert!(app.tree_mouse(root));
        assert!(!app.tree_only());
        assert_eq!(app.heading_at_cursor().unwrap().title, "Root");

        app.move_point(1);
        assert_eq!(app.view.source_lines[app.cursor], Some(3));
        app.enter_tree();
        assert!(app.tree_mouse(root));
        assert!(app.tree_mouse(root));
        assert_eq!(app.view.source_lines[app.cursor], Some(2));
    }

    #[test]
    fn c307_included_occurrences_keep_member_snapshot_and_do_not_leak_to_another_wrap() {
        use crate::document::{
            origins::{Mapping, Origins, Run, Snapshot},
            Literals, Projection,
        };
        let text = "* Host\nmember-selected λ界 body\nmember-selected λ界 body\n";
        let raw = "ignored\nmember-selected λ界 body\n";
        let member = std::sync::Arc::new(Snapshot {
            path: std::path::PathBuf::from("member.org"),
            resource: crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None),
        });
        let first = text.find("member-selected").unwrap();
        let second = text.rfind("member-selected").unwrap();
        let length = "member-selected λ界 body\n".len();
        let origins = Origins::new(
            text,
            vec![
                Run {
                    prepared: first..first + length,
                    source: member.clone(),
                    mapping: Mapping::Copied { start: 8 },
                },
                Run {
                    prepared: second..second + length,
                    source: member.clone(),
                    mapping: Mapping::Copied { start: 8 },
                },
            ],
        )
        .unwrap();
        assert!(origins
            .locate(&crate::document::origins::Origin {
                source: member.clone(),
                offset: 8
            })
            .is_none());
        let document = crate::document::OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection {
                text: std::borrow::Cow::Borrowed(text),
                literals: Literals::default(),
                origins: Some(origins),
            },
        )
        .unwrap();
        for width in [100, 54] {
            let mut app = App::from_document(&document, Path::new("host.org"), width, 30);
            app.start_search(1);
            app.search_mut().unwrap().query = "member-selected".to_owned();
            app.select_search_match(false);
            let origin = app.editor_origin().unwrap();
            assert!(std::sync::Arc::ptr_eq(
                &origin.source.resource,
                &member.resource
            ));
            assert_eq!(origin.line_column(), (2, 16));
            let point = app.exact_point().unwrap();
            assert_eq!(point.byte(), first + "member-selected".len());
            assert_ne!(
                point,
                &document
                    .position(second, crate::document::Affinity::Before)
                    .unwrap()
            );
        }
        let mut app = App::new(
            "* H\naaaaa bbbbb ccccc selected ddddd eeeee fffff ggggg hhhhh iiiii jjjjj\n",
            Path::new("wrap.org"),
            24,
            30,
        );
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".to_owned();
        app.select_search_match(false);
        let saved = app.editor_origin().unwrap().offset;
        app.set_point_row(app.cursor + 1);
        assert_ne!(app.source_point().unwrap().byte(), saved);
        assert_ne!(app.editor_origin().unwrap().offset, saved);
    }

    #[test]
    fn c307_persistent_point_survives_search_cancel_fold_return_and_reflow() {
        for width in [100, 54] {
            let text = "* Heading\nfirst λ界 selected text\nother result elsewhere\n";
            let mut app = App::new(text, Path::new("point.org"), width, 30);
            app.start_search(1);
            app.search_mut().unwrap().query = "selected".to_owned();
            app.select_search_match(false);
            app.take_search();
            let original = app.current_mark().unwrap();
            assert_eq!(app.editor_origin().unwrap().line_column(), (2, 18));
            app.start_search(1);
            app.search_mut().unwrap().query = "other".to_owned();
            app.select_search_match(false);
            assert_eq!(app.editor_origin().unwrap().line_column(), (3, 6));
            app.cancel_search();
            assert_eq!(app.current_mark().unwrap().exact, original.exact);
            let saved = super::FoldReturn {
                exact: app.source_point().cloned(),
                heading_line: 1,
                point_line: original.source_line,
                visual_row: original.visual_row,
                screen_offset: original.screen_offset,
            };
            app.set_fold(Some(true));
            app.set_fold(Some(false));
            super::restore_fold_point(&mut app, &saved);
            assert_eq!(app.editor_origin().unwrap().line_column(), (2, 18));
            app.reflow(if width == 100 { 54 } else { 100 }, 30);
            assert_eq!(app.current_mark().unwrap().exact, original.exact);
            use super::motion::CursorWindow;
            let before = app.source_point().unwrap().byte();
            app.move_character(true);
            assert_eq!(app.source_point().unwrap().byte(), before + 1);
            app.move_character(false);
            let returned = app.source_point().unwrap();
            assert_eq!(
                returned.byte(),
                original.exact.as_ref().unwrap().prepared().unwrap().byte()
            );
            assert_eq!(returned.affinity(), crate::document::Affinity::Before);
        }
    }

    #[test]
    fn c307_character_motion_and_projection_use_validated_unicode_point() {
        use super::{motion::CursorWindow, window::WindowPaint};
        let mut app = App::new("* H\nλ界 body\n", Path::new("unicode.org"), 54, 30);
        app.point = app
            .buffer
            .document
            .position("* H\n".len(), crate::document::Affinity::Before);
        app.set_point_row(
            app.view
                .row_for_position(&app.buffer.document, 0, app.source_point().unwrap())
                .unwrap(),
        );
        let byte = app.source_point().unwrap().byte();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                app.move_character(true);
                app.move_character(false);
            }
        });
        assert_eq!(allocations, 0);
        app.move_character(true);
        assert_eq!(app.source_point().unwrap().byte(), byte + "λ".len());
        let mut nav =
            super::Navigation::new(app, None, false, std::path::PathBuf::from("unicode.org"));
        let id = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let layout = nav.app.frame_layout();
        assert!(nav.app.projected_cursor(layout, Some(id)).is_some());
        let mut keys = super::Keymap::document_defaults();
        let command = match keys.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)) {
            super::keymap::Resolution::Command(command) => command,
            _ => panic!("character key is not named"),
        };
        assert_eq!(command, super::ViewCommand::ForwardChar);
        let old_byte = nav.app.source_point().unwrap().byte();
        let mut canvas = super::Canvas::new(54, 30);
        canvas.begin_frame(54, 30);
        canvas.positions.buffer = Some(id);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        let mut presenter = super::ScreenPresenter::default();
        presenter
            .present(&mut std::io::sink(), &mut canvas)
            .unwrap();
        let witness = nav.app.position_witness(id, layout);
        let hit = nav.app.character_hit().unwrap();
        let original_cell = canvas.positions.cell_for_hit(&witness, hit).unwrap();
        assert!(super::motion::move_presented_cell(
            &mut nav.app,
            &canvas.positions,
            witness.clone(),
            canvas.positions.accepted_cursor(&witness, hit),
            true,
        ));
        // A wide glyph's second cell has the same exact source position.
        assert_eq!(nav.app.source_point().unwrap().byte(), old_byte);
        assert_eq!(
            nav.app.visual_point.as_ref().unwrap().target.column,
            original_cell.column + 1
        );
        nav.app.enter_tree();
        assert!(nav
            .app
            .projected_cursor(nav.app.frame_layout(), Some(id))
            .is_none());
    }

    #[test]
    fn c307_paragraph_whitespace_motion_keeps_real_source_point() {
        use super::{motion::CursorWindow, window::WindowPaint};
        for width in [18, 100] {
            for (text, start, end, next) in [
                ("Alpha  \nBeta\n", 0, 7, 8),
                ("- alpha\n  beta\n", 8, 14, 15),
            ] {
                let app = App::new(text, Path::new("whitespace.org"), width, 30);
                let mut nav = super::Navigation::new(
                    app,
                    None,
                    false,
                    std::path::PathBuf::from("whitespace.org"),
                );
                let id = nav
                    .displayed_identity
                    .as_ref()
                    .unwrap()
                    .runtime()
                    .unwrap()
                    .buffer;
                nav.app.put_character_point(start);
                assert_eq!(nav.app.source_point().unwrap().byte(), start);
                nav.app.move_line_boundary(true);
                assert_eq!(nav.app.source_point().unwrap().byte(), end);
                assert!(nav
                    .app
                    .projected_cursor(nav.app.frame_layout(), Some(id))
                    .is_some());
                if next < text.len() {
                    nav.app.move_character(true);
                    assert_eq!(nav.app.source_point().unwrap().byte(), next);
                    nav.app.move_character(false);
                    assert_eq!(nav.app.source_point().unwrap().byte(), end);
                }
                nav.app.move_line_boundary(false);
                assert_eq!(nav.app.source_point().unwrap().byte(), start);
                assert!(nav
                    .app
                    .projected_cursor(nav.app.frame_layout(), Some(id))
                    .is_some());
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..16 {
                        nav.app.move_character(true);
                        assert_eq!(nav.app.source_point().unwrap().byte(), start + 1);
                        nav.app.move_character(false);
                        assert_eq!(nav.app.source_point().unwrap().byte(), start);
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    #[test]
    fn c307_character_motion_refuses_unprojected_scope_and_closed_fold_bytes() {
        use super::motion::CursorWindow;
        let text = "* Before\nearlier body\n* Focus\ninside selected body\n* After\nlater body\n";
        let mut app = App::new(text, Path::new("scope.org"), 100, 30);
        app.select_heading(text.find("* Focus").unwrap());
        app.zoom_content().unwrap();
        let point = app.source_point().unwrap().clone();
        app.put_character_point(text.find("earlier").unwrap());
        assert_eq!(app.source_point(), Some(&point));
        app.put_character_point(text.find("later").unwrap());
        assert_eq!(app.source_point(), Some(&point));
        app.set_fold(Some(true));
        let folded = app.source_point().unwrap().clone();
        app.put_character_point(text.find("selected").unwrap());
        assert_eq!(app.source_point(), Some(&folded));
        app.enter_tree();
        app.move_character(true);
        assert_eq!(app.source_point(), Some(&folded));
    }

    #[test]
    fn c307_preview_editor_handoff_does_not_reuse_installed_point() {
        let mut app = App::new(
            "* H\nfirst body\n\nlast selected line\n",
            Path::new("preview.org"),
            54,
            30,
        );
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".into();
        app.select_search_match(false);
        app.take_search();
        assert_eq!(app.editor_origin().unwrap().line_column(), (4, 14));
        app.viewport_preview = app.prepare_viewport_preview(app.show_drawers, &app.folded, Some(2));
        assert_eq!(app.current_mark().unwrap().source_line, 2);
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 1));
    }

    #[test]
    fn c307_joined_search_and_click_preserve_exact_physical_line() {
        let source = "* Heading\nrepeat first line\nrepeat λ界 selected text\nrepeat final line\n";
        for width in [100, 54] {
            let mut app = App::new(source, std::path::Path::new("joined.org"), width, 30);
            app.start_search(1);
            app.search_mut().unwrap().query = "selected".to_owned();
            app.select_search_match(false);
            assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
            assert_eq!(app.current_mark().unwrap().source_line, 3);
            let candidate = app.cursor;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    app.preview_search_candidate(SearchMode::Lines, candidate);
                    assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
                }
            });
            assert_eq!(allocations, 0);
            app.take_search();
            app.reflow(if width == 100 { 54 } else { 100 }, 30);
            assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
            let row = app.cursor;
            let byte = app.view.plain_row(row).find("selected").unwrap();
            let column = super::visible_width(&app.view.plain_row(row)[..byte]);
            app.set_editor_column_from_click(row, column);
            assert_eq!(app.editor_origin().unwrap().line_column(), (3, 11));
        }
    }

    #[test]
    fn source_position_agrees_with_heading_picker_and_wrapped_rows() {
        let app = App::new(
            "* Parent\nA long line with enough words to wrap across multiple display rows.\n** Child\n",
            Path::new("x.org"),
            24,
            20,
        );
        let child = &app.view.headings[1];
        assert_eq!(app.view.source_lines[child.row], Some(3));
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter(|(_, source)| **source == Some(2))
            .map(|(row, _)| row)
            .collect();
        assert!(wrapped.len() > 1);
        assert!(wrapped
            .iter()
            .all(|row| app.view.source_lines[*row] == Some(2)));
    }

    #[test]
    fn control_l_cycles_middle_top_bottom_and_navigation_resets() {
        let source = format!(
            "* Root\n{}",
            (0..60).map(|n| format!("- item {n}\n")).collect::<String>()
        );
        let mut app = App::new(&source, Path::new("x.org"), 80, 14);
        app.set_point_row(30);
        let viewport = app.viewport_height();
        let key = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        app.key(key);
        assert_eq!(app.top, 30 - viewport / 2);
        app.key(key);
        assert_eq!(app.top, 30);
        app.key(key);
        assert_eq!(app.top, 30 - viewport + 1);
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.key(key);
        assert_eq!(app.top, app.cursor - viewport / 2);
    }

    #[test]
    fn modeline_is_full_width_and_distinguishes_path_faces() {
        let footer = test_modeline("notes/example.org", 80);
        assert_eq!(super::visible_width(&footer), 79);
        assert!(footer.contains("\x1b[48;2;34;34;34m"));
        assert!(!footer.contains("\x1b[53m"));
        assert!(footer.contains("\x1b[38;2;197;123;219m "));
        assert!(footer.contains("\x1b[38;2;160;160;160mnotes/\x1b[1;38;2;231;231;231mexample.org"));
        assert!(!footer.contains("\x1b[7m"));
        let plain = strip_ansi(&footer);
        assert!(plain.starts_with(" notes/example.org"));
        assert!(!plain.contains("28/50"));
        assert!(!plain.contains("2026-09-26 10:30"));
        assert!(!plain.contains('◆'));
        assert!(!plain.contains(" Org "));
        assert_eq!(
            super::modeline_file_label("notes/cards/C1222/index.org", 18, true),
            "C1222/index.org"
        );
        assert_eq!(
            super::modeline_file_label("notes/cards/C1222/index.org", 12, true),
            "C1222/index"
        );
        assert_eq!(
            super::modeline_file_label("notes/C1234/background/index.org", 20, true),
            "C1234/index.org"
        );
        assert_eq!(
            super::modeline_file_label("notes/cards/C1222/c1222-plan.org", 20, true),
            "c1222-plan.org"
        );
        assert_eq!(
            super::modeline_file_label("notes/team/readme.org", 12, true),
            "readme.org"
        );
    }

    #[test]
    fn kept_modeline_follows_path_mode_and_width_without_allocating() {
        use crate::alloc_count::count_allocations;
        let mut kept = super::ModelineCache::default();
        let org = crate::mode::mode_for(Path::new("notes/example.org"));
        let rust = crate::mode::mode_for(Path::new("src/main.rs"));
        for (path, mode, columns) in [
            ("notes/example.org", org, 80),
            ("notes/example.org", org, 40),
            ("notes/other.org", org, 40),
            ("src/main.rs", rust, 40),
            ("src/main.rs", rust, 12),
        ] {
            assert_eq!(
                kept.text(path, mode, columns, false, ""),
                test_modeline(path, columns),
                "{path} at {columns}"
            );
            // Unchanged, the next frame reuses the text.
            let (text, count) =
                count_allocations(|| kept.text(path, mode, columns, false, "").len());
            assert_eq!(text, test_modeline(path, columns).len());
            assert_eq!(count, 0, "{path} at {columns}");
        }
    }

    #[test]
    fn modeline_compacts_current_year_filename_only_when_needed() {
        let year = Local::now().year();
        let path = format!("notes/{year}-09-25-architecture.org");
        let compact = "..09-25-architecture.org";
        assert_eq!(super::modeline_file_label(&path, path.len(), true), path);
        assert_eq!(
            super::modeline_file_label(&path, compact.len(), true),
            compact
        );
        let older = format!("{}-09-25-architecture.org", year - 1);
        assert!(super::compact_current_year_prefix(&older).is_none());
    }

    #[test]
    fn modeline_uses_available_width_for_filename_without_mtime() {
        let year = Local::now().year();
        let path = format!("notes/{year}-09-25-architecture-review.org");
        let line = strip_ansi(&test_modeline(&path, 50));
        assert_eq!(super::visible_width(&line), 49);
        assert!(line.starts_with(&format!(" {path}")));
        assert!(!line.contains("09-26 12:00"));
    }

    #[test]
    fn modeline_glyphs_follow_file_type_and_yield_to_narrow_paths() {
        // The icon is the buffer's mode's, whatever its label says.
        let log = strip_ansi(&super::modeline(
            &ModelineFixture {
                path: crate::mode::LOG_PATH,
            },
            40,
        ));
        assert!(log.starts_with("󰍩 "), "{log}");
        // The mode's name sits at the right end while it fits.
        let wide = strip_ansi(&test_modeline("notes/card.org", 40));
        assert!(wide.ends_with(" (Org) "), "{wide:?}");
        assert_eq!(super::visible_width(&wide), 39);
        let rust = strip_ansi(&test_modeline("src/main.rs", 40));
        assert!(rust.ends_with(" (Rust) "), "{rust:?}");
        let narrow = strip_ansi(&test_modeline("notes/card.org", 16));
        assert!(!narrow.contains("(Org)"), "{narrow:?}");
        assert_eq!(
            crate::mode::mode_for(Path::new("src/main.rs")).icon().glyph,
            ""
        );
        assert_eq!(
            crate::mode::mode_for(Path::new("README.md")).icon().glyph,
            ""
        );
        assert_eq!(
            crate::mode::mode_for(Path::new("notes/card.org"))
                .icon()
                .glyph,
            ""
        );
        assert_eq!(
            crate::mode::mode_for(Path::new("README.md")).icon().face.fg,
            Some([84, 166, 219])
        );
        let narrow = strip_ansi(&test_modeline("x.rs", 5));
        assert!(!narrow.contains(''));
    }

    #[test]
    fn modified_label_omits_current_year_and_old_time() {
        let at = |year, month, day, hour, minute| {
            Local
                .with_ymd_and_hms(year, month, day, hour, minute, 0)
                .single()
                .unwrap()
        };
        let now = at(2026, 9, 26, 12, 0);
        assert_eq!(
            super::format_modified_label(at(2026, 9, 26, 9, 5), now),
            "09-26 09:05"
        );
        assert_eq!(
            super::format_modified_label(at(2026, 9, 24, 9, 5), now),
            "09-24 09:05"
        );
        assert_eq!(
            super::format_modified_label(at(2026, 9, 23, 9, 5), now),
            "09-23"
        );
        assert_eq!(
            super::format_modified_label(at(2025, 9, 23, 9, 5), now),
            "2025-09-23"
        );
        assert_eq!(
            super::format_modified_label(at(2025, 12, 31, 9, 5), at(2026, 1, 1, 12, 0)),
            "2025-12-31 09:05"
        );
    }

    #[test]
    fn document_header_holds_a_shrinking_breadcrumb_only_while_scrolling_fast() {
        use super::header_line::{WithHeader, HEADER_HOLD};
        for (path, heading) in [("hold.org", "* "), ("hold.md", "# ")] {
            let mut source = format!("{heading}Alpha\n");
            for index in 0..80 {
                source.push_str(&format!(" Alpha body {index}\n"));
            }
            source.push_str(&format!("{heading}Beta\n Beta body\n"));
            let mut app = App::new(&source, Path::new(path), 80, 20);
            let now = Instant::now();
            let at = |millis| now + Duration::from_millis(millis);
            let refresh =
                |app: &mut App, at: Instant| app.with_header(|header, app| header.refresh(app, at));
            let labels = |app: &App| {
                app.header
                    .segments()
                    .iter()
                    .map(|segment| strip_ansi(&segment.2))
                    .collect::<Vec<_>>()
            };
            app.move_point(50);
            assert!(refresh(&mut app, now));
            assert_eq!(labels(&app), ["Alpha"]);
            // Slow motion: the heading's row scrolls into view and the header
            // empties at once.
            app.move_point(-50);
            assert!(refresh(&mut app, at(10)));
            assert!(labels(&app).is_empty());
            app.move_point(50);
            assert!(refresh(&mut app, at(20)));
            // Fast scrolling: held for the hold, then current.
            app.header.note_pace(Some(at(10_000)));
            app.move_point(-50);
            assert!(!refresh(&mut app, at(30)));
            assert_eq!(labels(&app), ["Alpha"]);
            assert!(refresh(&mut app, at(30) + HEADER_HOLD));
            assert!(labels(&app).is_empty());
        }
    }

    #[test]
    fn document_header_follows_the_top_row_only_while_scrolling_fast() {
        use super::header_line::WithHeader;
        for (path, heading) in [("anchor.org", "* "), ("anchor.md", "# ")] {
            let mut source = format!("{heading}Alpha\n");
            for index in 0..80 {
                source.push_str(&format!(" Alpha body {index}\n"));
            }
            source.push_str(&format!("{heading}Beta\n"));
            for index in 0..80 {
                source.push_str(&format!(" Beta body {index}\n"));
            }
            let mut app = App::new(&source, Path::new(path), 80, 20);
            let now = Instant::now();
            let at = |millis| now + Duration::from_millis(millis);
            let row_of = |app: &App, line: usize| {
                app.view
                    .source_lines
                    .iter()
                    .position(|candidate| *candidate == Some(line))
                    .unwrap()
            };
            let labels = |app: &App| {
                app.header
                    .segments()
                    .iter()
                    .map(|segment| strip_ansi(&segment.2))
                    .collect::<Vec<_>>()
            };
            // Point in Beta's body, the top row in Alpha's body (scrolling
            // up leaves point on the bottom row).
            app.cursor = row_of(&app, 120);
            app.top = row_of(&app, 40);
            app.header.note_pace(None);
            app.with_header(|header, app| header.refresh(app, now));
            assert_eq!(labels(&app), ["Beta"], "at rest follows point");
            app.header.note_pace(Some(at(100)));
            app.with_header(|header, app| header.refresh(app, at(10)));
            assert_eq!(
                labels(&app),
                ["Alpha"],
                "fast scrolling follows the top row"
            );
            assert_eq!(app.header.due(), Some(at(100)));
            assert!(app.header.expire(at(100)));
            app.with_header(|header, app| header.refresh(app, at(100)));
            assert_eq!(labels(&app), ["Beta"], "stopping returns to point");
        }
    }

    #[test]
    fn header_breadcrumb_fits_and_clicks_ancestors() {
        let source = "#+TITLE: Project review\n* Root decision\n** Very long intermediate phase\n*** Current detailed heading\nBody.\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.next_heading();
        app.next_heading();
        assert_eq!(app.title.as_deref(), Some("Project review"));
        assert!(!app.show_breadcrumb());
        app.top = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap();
        assert!(app.show_breadcrumb());
        let header = app.breadcrumb(80).0;
        assert!(strip_ansi(&header).contains("Root decision"));
        assert_eq!(super::visible_width(&header), 80);
        let (wide, hits) = app.breadcrumb(80);
        assert_eq!(hits.len(), 2);
        assert!(strip_ansi(&wide).contains("Root decision › Very long intermediate phase"));
        assert!(!strip_ansi(&wide).contains("Current detailed heading"));
        assert_eq!(super::visible_width(&wide), 80);
        let (narrow, narrow_hits) = app.breadcrumb(24);
        let narrow_text = strip_ansi(&narrow);
        assert_eq!(super::visible_width(&narrow), 24);
        assert!(narrow_text.starts_with("Root"));
        assert!(narrow_text.contains('…'));
        assert!(narrow_text.contains("Very"));
        assert_eq!(narrow_hits.len(), 2);
        assert!(!narrow_text.contains('\n'));

        let origin = app.current_mark().unwrap();
        let (handled, redraw) = app.header_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hits[0].start as u16,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert!(handled && redraw);
        assert_eq!(app.heading_at_cursor().unwrap().title, "Root decision");
        assert_eq!(app.buffer.marks, vec![origin]);
    }

    const LINKED_TITLE: &str = "* Top card\n** Context [[id:org:abc][L:26]] and *bold*\n";

    fn linked_heading_app() -> App {
        let mut source = String::from(LINKED_TITLE);
        for index in 0..40 {
            source.push_str(&format!("Body line {index}\n"));
        }
        App::new(&source, Path::new("x.org"), 100, 12)
    }

    #[test]
    fn outline_titles_show_link_labels_and_not_link_syntax() {
        let app = linked_heading_app();
        assert_eq!(app.outline[1].segments[1].1, "Context L:26 and bold");
        assert_eq!(app.outline[1].path, "Top card / Context L:26 and bold");
    }

    #[test]
    fn header_breadcrumb_shows_link_labels() {
        for width in [100, 54] {
            let mut app = linked_heading_app();
            app.reflow(width, 12);
            app.move_point(30);
            assert!(app.show_breadcrumb());
            let text = strip_ansi(&app.breadcrumb(width).0);
            assert!(text.contains("Context"), "{text}");
            assert!(!text.contains("[["), "{text}");
            assert!(!text.contains("id:org"), "{text}");
        }
        let mut app = linked_heading_app();
        app.move_point(30);
        let text = strip_ansi(&app.breadcrumb(100).0);
        assert!(text.contains("Context L:26 and bold"), "{text}");
    }

    #[test]
    fn heading_search_and_jump_match_link_labels() {
        let mut app = linked_heading_app();
        assert_eq!(app.search_candidates(SearchMode::Headings, "L:26"), [1]);
        assert!(app
            .search_candidates(SearchMode::Headings, "id:org")
            .is_empty());
        let section = super::heading_source_section(LINKED_TITLE, "Context L:26").unwrap();
        assert!(section.starts_with("** Context"));
        assert!(super::heading_source_section(LINKED_TITLE, "id:org").is_err());
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap();
        let line = strip_ansi(&tree.lines[1]);
        assert!(line.contains("Context L:26"), "{line}");
        assert!(!line.contains("[["), "{line}");
    }

    #[test]
    fn mark_picker_context_shows_link_labels() {
        let source = "* Top [[id:org:abc][card]]\nFirst body line\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 24);
        app.set_point_row(
            app.view
                .source_lines
                .iter()
                .position(|line| *line == Some(2))
                .unwrap(),
        );
        let saved = super::FileMark {
            path: Path::new("x.org").to_owned(),
            revision: None,
            mark: app.current_mark().unwrap(),
        };
        let label = super::mark_picker::mark_label(
            &saved,
            source,
            &super::source_line_offsets(source),
            &crate::mode::ORG_MODE,
        );
        let (_, _, context) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 80, true, true, 1);
        assert_eq!(context, "Top card");
    }

    #[test]
    fn header_recalls_top_level_heading_after_it_scrolls_away() {
        for (path, heading) in [
            ("x.org", "* Root decision\n"),
            ("x.md", "# Root decision\n"),
        ] {
            let mut source = String::from(heading);
            for index in 0..40 {
                source.push_str(&format!(" Body line {index}\n"));
            }
            let mut app = App::new(&source, Path::new(path), 80, 12);
            assert!(!app.show_breadcrumb());
            app.move_point(30);
            assert!(app.show_breadcrumb());
            assert!(strip_ansi(&app.breadcrumb(80).0).contains("Root decision"));
            app.move_point(-30);
            assert!(!app.show_breadcrumb());
        }
    }

    #[test]
    fn contents_header_stays_anchored_to_contents_with_tree_focus() {
        let mut source = String::from("* Root decision\n");
        for index in 0..30 {
            source.push_str(&format!(" Body line {index}\n"));
        }
        source.push_str("* Other decision\n");
        let mut app = App::new(&source, Path::new("x.org"), 100, 12);
        app.move_point(20);
        assert!(app.show_breadcrumb());
        let before = strip_ansi(&app.breadcrumb(60).0);
        app.enter_tree();
        assert!(app.show_breadcrumb());
        assert_eq!(strip_ansi(&app.breadcrumb(60).0), before);
        // Tree scroll and selection do not determine the contents header.
        let tree = app.tree_cache.as_mut().unwrap();
        tree.cursor = 1;
        tree.top = 1;
        assert!(app.show_breadcrumb());
        assert_eq!(strip_ansi(&app.breadcrumb(60).0), before);
    }

    #[test]
    fn internal_links_find_ids_custom_ids_anchors_and_headings() {
        let source = "* Start\n[[id:org:next][next]]\n* Next\n:PROPERTIES:\n:ID: org:next\n:CUSTOM_ID: next-custom\n:END:\n<<target>>\n* Final\n";
        for (link, line) in [
            ("id:org:next", 3),
            ("#next-custom", 3),
            ("target", 9),
            ("*Final", 9),
            ("file:a.org::*Final", 9),
        ] {
            let target = match super::internal_link(source, Path::new("a.org"), link)
                .unwrap()
                .unwrap()
            {
                super::InternalLink::Here(InitialTarget::Jump(target)) => target,
                _ => panic!("expected local target for {link}"),
            };
            let mut app = App::new(source, Path::new("a.org"), 80, 24);
            app.apply_initial_target(&InitialTarget::Jump(target))
                .unwrap();
            assert_eq!(app.view.source_lines[app.cursor], Some(line), "{link}");
        }
        assert!(matches!(
            super::internal_link(source, Path::new("a.org"), "id:org:elsewhere").unwrap(),
            Some(super::InternalLink::IdElsewhere(_))
        ));
        assert!(super::internal_link(source, Path::new("a.org"), "#missing").is_err());
    }

    #[test]
    fn failed_document_links_report_distinct_reasons_for_enter_and_click() {
        use super::{
            activate_document_link, org_enter_link, run_org_enter, LinkActivation, MessageLog,
            Navigation, Overlay, ScreenSize,
        };
        let path = Path::new("links.org");
        let cases = [
            ("#missing-anchor", "custom ID or anchor"),
            ("file:", "file path is empty"),
            ("nosuchscheme:target", "unsupported link type"),
        ];
        for (target, reason) in cases {
            let source = format!("* Origin\n[[{target}][broken target]]\n");
            let document = crate::document::OutlineDocument::from_source(
                &crate::mode::ORG_MODE,
                &source,
                path,
            );
            for enter in [true, false] {
                let mut app = App::new(&source, path, 80, 24);
                let hit = app.link_hits().into_iter().next().unwrap();
                app.set_point_row(hit.row);
                let mut nav = Navigation::new(app, None, false, path.to_owned());
                let activation = if enter {
                    assert!(org_enter_link(&nav.app).is_some());
                    run_org_enter(
                        &mut nav,
                        &document,
                        &mut MessageLog::default(),
                        &mut Overlay::None,
                        ScreenSize {
                            width: 80,
                            height: 24,
                        },
                    );
                    None
                } else {
                    let layout = nav.app.frame_layout();
                    let body = layout.body_input(super::window::MouseTarget::Window(layout.window));
                    let mouse = MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: hit.start as u16,
                        row: (hit.row - nav.app.top + super::HEADER_ROWS) as u16,
                        modifiers: KeyModifiers::NONE,
                    };
                    let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
                    Some(LinkActivation {
                        link: selected.target,
                        prepared_offset: selected.prepared_offset,
                        external: false,
                        pointer: Some((mouse, body)),
                    })
                };
                if let Some(activation) = activation {
                    assert!(activate_document_link(
                        &mut nav,
                        &document,
                        activation,
                        &mut MessageLog::default(),
                        &mut Overlay::None,
                        ScreenSize {
                            width: 80,
                            height: 24,
                        },
                    )
                    .is_none());
                }
                let message = nav.app.echo_message.as_deref().unwrap();
                assert!(message.contains(reason), "{target}: {message}");
            }
        }
    }

    #[test]
    fn malformed_link_regex_is_an_error_not_a_literal_search() {
        let error = super::search_line_in_bytes(b"[unclosed\n", "/[unclosed/").unwrap_err();
        assert!(error
            .to_string()
            .contains("invalid link regular expression"));
        assert!(error.to_string().contains("unclosed character class"));
        assert!(!error.to_string().contains('\n'));
        assert!(super::search_line_in_bytes(b"source_marker\n", "/source_marker/").is_ok());
        let Err(error) = super::org_file_search_target("text\n", Path::new("x.org"), "/[unclosed/")
        else {
            panic!("malformed expression resolved as a target");
        };
        assert!(error
            .to_string()
            .contains("invalid link regular expression"));
    }

    #[test]
    fn malformed_source_link_regex_reaches_the_open_error_for_enter_and_click() {
        use super::{
            activate_document_link, run_org_enter, LinkActivation, MessageLog, Navigation, Overlay,
            ScreenSize,
        };
        let root = std::env::temp_dir().join(format!(
            "ov-invalid-link-regex-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("bad.rs"), "fn source_marker() {}\n").unwrap();
        let path = root.join("links.org");
        let source = "* Origin\n[[file:bad.rs::/[unclosed/][invalid regex]]\n";
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, &path);
        for enter in [true, false] {
            let mut app = App::new(source, &path, 80, 24);
            let hit = app.link_hits().into_iter().next().unwrap();
            app.set_point_row(hit.row);
            let mut nav = Navigation::new(app, None, false, path.clone());
            let mut messages = MessageLog::default();
            let mut overlay = Overlay::None;
            let job = if enter {
                run_org_enter(
                    &mut nav,
                    &document,
                    &mut messages,
                    &mut overlay,
                    ScreenSize {
                        width: 80,
                        height: 24,
                    },
                )
            } else {
                let layout = nav.app.frame_layout();
                let body = layout.body_input(super::window::MouseTarget::Window(layout.window));
                let mouse = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: hit.start as u16,
                    row: (hit.row - nav.app.top + super::HEADER_ROWS) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
                activate_document_link(
                    &mut nav,
                    &document,
                    LinkActivation {
                        link: selected.target,
                        prepared_offset: selected.prepared_offset,
                        external: false,
                        pointer: Some((mouse, body)),
                    },
                    &mut messages,
                    &mut overlay,
                    ScreenSize {
                        width: 80,
                        height: 24,
                    },
                )
            }
            .expect("following the file link starts an open job");
            let Err(error) = finish_classified_link_job(
                &mut nav,
                &mut messages,
                &mut overlay,
                job,
                ScreenSize {
                    width: 80,
                    height: 24,
                },
            ) else {
                panic!("invalid regex opened successfully");
            };
            assert!(error.contains("invalid link regular expression"), "{error}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markdown_link_to_a_repeated_heading_lands_on_that_copy() {
        let raw = "# Top\n## Dup\ntext\n## Dup\ntext\n[b](#dup-1)\n";
        let source = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(Path::new("x.md")),
            raw,
            Path::new("x.md"),
        );
        let source: &str = &source;
        assert!(source.contains("[[line:4][b]]"), "{source}");
        let Some(super::InternalLink::Here(target)) =
            super::internal_link(source, Path::new("x.md"), "line:4").unwrap()
        else {
            panic!("expected a local target");
        };
        let mut app = App::new(raw, Path::new("x.md"), 80, 24);
        app.apply_initial_target(&target).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(4));
        assert!(super::internal_link(source, Path::new("x.md"), "line:0").is_err());
    }

    #[test]
    fn pandoc_named_targets_resolve_above_links_with_colons() {
        let source = "<<prop:deep-holes-conic>>\n*Proposition 16\nText.\n\n*Corollary 17\nProof: [[#prop:deep-holes-conic][16]].\n";
        for link in [
            "#prop:deep-holes-conic",
            "prop:deep-holes-conic",
            "file:a.org::#prop:deep-holes-conic",
        ] {
            let Some(super::InternalLink::Here(target)) =
                super::internal_link(source, Path::new("a.org"), link).unwrap()
            else {
                panic!("named target did not resolve: {link}");
            };
            let mut app = App::new(source, Path::new("a.org"), 80, 24);
            app.apply_initial_target(&target).unwrap();
            assert!(
                app.plain_rows()[app.cursor].contains("Proposition 16"),
                "{link}: {:?}",
                app.plain_rows()[app.cursor]
            );
            app.pulse_link_target(link);
            assert_eq!(app.link_flash.as_ref().unwrap().needle, "", "{link}");
        }
    }

    #[test]
    fn org_code_reference_links_target_literal_block_lines() {
        let source = "* Walkthrough\n(ref:outside)\n#+BEGIN_SRC sh -n -r\nif today; then # (ref:is_on_sample_day)\n  echo yes\nfi\n#+END_SRC\nSee [[(is_on_sample_day)]].\n#+begin_example\nA second line (ref:example_line)\n#+end_example\n";
        let path = Path::new("example.org");
        assert_eq!(drawn_link_targets(source), vec!["(is_on_sample_day)"]);
        for (link, line) in [("(is_on_sample_day)", 4), ("(example_line)", 10)] {
            let target = super::org_file_search_target(source, path, link).unwrap();
            let mut app = App::new(source, path, 80, 24);
            app.reveal_link_target(&target);
            app.apply_initial_target(&target).unwrap();
            assert_eq!(app.view.source_lines[app.cursor], Some(line), "{link}");
        }
        assert!(super::internal_link(source, path, "(outside)").is_err());
        assert!(super::org_file_search_target(source, path, "(missing)").is_err());
    }

    #[test]
    fn file_links_resolve_relative_paths_and_revision_fallbacks() {
        let current = Path::new("/tmp/project/notes/card.org");
        let plain = super::file_link_target(current, "file:../src/main.rs::42").unwrap();
        assert_eq!(plain.path, Path::new("/tmp/project/src/main.rs"));
        assert_eq!(plain.line, Some(42));
        assert!(plain.revision.is_none());
        let revision = super::file_link_target(current, "file-rev:abc1234:../src/main.rs").unwrap();
        assert_eq!(revision.revision.as_deref(), Some("abc1234"));
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = Path::new(&home).join("src/example.rs");
            let tilde = super::file_link_target(current, "file:~/src/example.rs::line:7").unwrap();
            assert_eq!(tilde.path, home_path);
            assert_eq!(tilde.line, Some(7));
            let tilde_revision =
                super::file_link_target(current, "file-rev:abc1234:~/src/example.rs").unwrap();
            assert_eq!(tilde_revision.path, home_path);
        }
        assert!(super::file_link_target(current, "file-rev:--help:src/main.rs").is_none());
    }

    #[test]
    fn missing_org_relative_link_tries_project_root_before_revision() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ov-root-links-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join("target.rs"), "fn target() {}\n").unwrap();
        let current = root.join("notes/card.org");
        let link = super::file_link_target(&current, "file:target.rs::line:1").unwrap();
        assert_eq!(link.path, root.join("target.rs"));
        assert_eq!(link.line, Some(1));
        let revision = super::file_link_target(&current, "file-rev:abc1234:target.rs").unwrap();
        assert_eq!(revision.path, root.join("target.rs"));
        assert_eq!(revision.revision.as_deref(), Some("abc1234"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_rev_current_files_use_normal_paths_and_buffer_identity() {
        let root = std::env::temp_dir().join(format!(
            "ov-current-rev-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let target = root.join("current.org");
        std::fs::write(&target, "* Current\n<<anchor>>\n").unwrap();
        let current = root.join("notes/index.org");
        let mut filenames = vec!["../current.org".to_owned(), target.display().to_string()];
        if let Some(home) = std::env::var_os("HOME") {
            let depth = Path::new(&home)
                .components()
                .filter(|part| matches!(part, std::path::Component::Normal(_)))
                .count();
            filenames.push(format!(
                "~/{}{}",
                "../".repeat(depth),
                target.strip_prefix("/").unwrap().display()
            ));
        }
        for filename in filenames {
            let ordinary =
                super::file_link_target(&current, &format!("file:{filename}::anchor")).unwrap();
            let revision =
                super::file_link_target(&current, &format!("file-rev:deadbeef:{filename}::anchor"))
                    .unwrap();
            assert_eq!(revision.path, ordinary.path);
            assert_eq!(revision.revision.as_deref(), Some("deadbeef"));
            let classified = super::classify_file_link(
                &crate::worker::WorkerPermit::for_test(),
                revision,
                (current.clone(), None),
                super::window::WindowRef::PRIMARY,
            )
            .unwrap();
            let super::navigation::LinkDestination::File {
                link: current_file, ..
            } = classified
            else {
                panic!("the working-tree file remains a file destination");
            };
            assert!(current_file.revision.is_none());
            let (app, contents, identity) =
                super::open_org_file_link(&current_file, 80, 24).unwrap();
            assert!(contents.contains("Current"));
            assert!(identity.is_none());
            assert_eq!(app.view.source_lines[app.cursor], Some(2));
        }
        let missing = super::file_link_target(&current, "file-rev:deadbeef:missing.org").unwrap();
        assert!(super::open_org_file_link(&missing, 80, 24).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_local_search_keeps_the_historical_resource_when_a_current_file_exists() {
        use super::navigation::{Buffer, Leave};
        use super::{FileLink, MessageLog, Overlay, ScreenSize};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ov-historical-source-local-link-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("source.rs");
        std::fs::write(&path, "fn historical_marker() {}\n").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["add", "source.rs"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Ov Test",
            "-c",
            "user.email=ov@example.test",
            "commit",
            "-q",
            "-m",
            "historical source",
        ]);
        let revision = git(&["rev-parse", "--short", "HEAD"]);
        let revision = revision.trim().to_owned();
        std::fs::write(&path, "fn working_tree_only() {}\n").unwrap();

        let historical = super::SourceView::open(
            &FileLink {
                path: path.clone(),
                revision: Some(revision.clone()),
                line: None,
                search: None,
            },
            80,
            24,
        )
        .unwrap();
        let mut historical = historical;
        historical.wait_for_outline();
        assert!(historical
            .buffer
            .resource
            .text()
            .unwrap()
            .contains("historical_marker"));
        let app = App::new("", &path, 80, 24);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
        nav.switch_buffer(
            (path.clone(), Some(revision.clone())),
            Buffer::Source(Box::new(historical)),
            Leave::BACK,
        );
        let mut messages = MessageLog::default();
        let mut overlay = Overlay::None;
        let job = super::activate_source_link(
            &mut nav,
            &mut messages,
            &mut overlay,
            &path,
            "historical_marker",
            false,
            ScreenSize {
                width: 80,
                height: 24,
            },
        );
        assert!(
            job.is_none(),
            "the existing historical source view handles its link"
        );
        assert_eq!(nav.current_revision.as_deref(), Some(revision.as_str()));
        let source = nav
            .source_view
            .as_ref()
            .unwrap()
            .buffer
            .resource
            .text()
            .unwrap();
        assert!(source.contains("historical_marker"));
        assert!(!source.contains("working_tree_only"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_link_classifier_prefers_current_org_directories_even_when_pinned() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ov-current-directory-link-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("notes/catalog.org")).unwrap();
        std::fs::write(root.join("notes/catalog.org/child.org"), "* Child\n").unwrap();
        // Link-root discovery only needs the marker; this fixture is about
        // candidate order, not Git history.
        std::fs::create_dir(root.join(".git")).unwrap();
        let origin = root.join("notes/index.org");
        let link = super::file_link_target(&origin, "file-rev:deadbeef:catalog.org").unwrap();
        assert_eq!(link.path, root.join("notes/catalog.org"));
        assert_eq!(link.revision.as_deref(), Some("deadbeef"));
        let destination = super::classify_file_link(
            &crate::worker::WorkerPermit::for_test(),
            link,
            (origin.clone(), None),
            super::window::WindowRef::PRIMARY,
        )
        .unwrap();
        let super::navigation::LinkDestination::Directory { path, .. } = destination else {
            panic!("a current .org directory is a directory destination");
        };
        assert_eq!(path, root.join("notes/catalog.org"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_rev_missing_paths_classify_historical_trees_but_not_blobs() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ov-historical-destination-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("archive.org")).unwrap();
        std::fs::write(root.join("archive.org/index.org"), "* Archived\n").unwrap();
        std::fs::write(root.join("gone.org"), "* Historical blob\n").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["add", "archive.org", "gone.org"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Ov Test",
            "-c",
            "user.email=ov@example.test",
            "commit",
            "-q",
            "-m",
            "fixture",
        ]);
        let revision = git(&["rev-parse", "--short", "HEAD"]);
        let revision = revision.trim();
        std::fs::remove_dir_all(root.join("archive.org")).unwrap();
        std::fs::remove_file(root.join("gone.org")).unwrap();
        let origin = root.join("index.org");
        let permit = crate::worker::WorkerPermit::for_test();
        let tree = super::classify_file_link(
            &permit,
            super::file_link_target(&origin, &format!("file-rev:{revision}:archive.org")).unwrap(),
            (origin.clone(), None),
            super::window::WindowRef::PRIMARY,
        )
        .unwrap();
        assert!(matches!(
            tree,
            super::navigation::LinkDestination::HistoricalDirectory {
                ref path,
                revision: ref pinned,
                ..
            } if path == &root.join("archive.org") && pinned == revision
        ));
        let blob = super::classify_file_link(
            &permit,
            super::file_link_target(&origin, &format!("file-rev:{revision}:gone.org")).unwrap(),
            (origin.clone(), None),
            super::window::WindowRef::PRIMARY,
        )
        .unwrap();
        assert!(matches!(
            blob,
            super::navigation::LinkDestination::File { ref link, .. }
                if link.revision.as_deref() == Some(revision)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nested_link_finds_project_root_directory_before_historical_candidate() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ov-root-directory-link-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("notes/nested")).unwrap();
        std::fs::create_dir_all(root.join("catalog.org")).unwrap();
        std::fs::write(root.join("catalog.org/child.org"), "* Child\n").unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        let origin = root.join("notes/nested/index.org");
        let link = super::file_link_target(&origin, "file-rev:deadbeef:catalog.org").unwrap();
        assert_eq!(link.path, root.join("catalog.org"));
        let destination = super::classify_file_link(
            &crate::worker::WorkerPermit::for_test(),
            link,
            (origin.clone(), None),
            super::window::WindowRef::PRIMARY,
        )
        .unwrap();
        assert!(matches!(
            destination,
            super::navigation::LinkDestination::Directory { ref path, .. }
                if path == &root.join("catalog.org")
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_directory_results_leave_overlays_and_other_windows_alone() {
        use super::window::{FrameId, WindowId, WindowRef};
        use super::{FilePicker, MessageLog, Overlay, ScreenSize};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ov-stale-directory-link-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let app = App::new("* Origin\n", &origin, 80, 24);
        let mut nav = super::navigation::Navigation::new(app, None, false, origin.clone());
        let mut messages = MessageLog::default();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let mut newer_picker = FilePicker::from_directory(&root, nav.key());
        newer_picker.query = "newer query".to_owned();
        let mut overlay = Overlay::FilePicker(Box::new(newer_picker));
        let result = super::navigation::LinkDestination::Directory {
            path: root.clone(),
            origin: nav.key(),
            window: nav.selected_window_ref(),
        };
        super::finish_link_destination(&mut nav, &mut messages, &mut overlay, result, screen);
        let Overlay::FilePicker(picker) = &overlay else {
            panic!("a newer picker remains installed");
        };
        assert_eq!(picker.query, "newer query");

        overlay = Overlay::None;
        let result = super::navigation::LinkDestination::Directory {
            path: root.clone(),
            origin: nav.key(),
            window: WindowRef {
                frame: FrameId(0),
                window: WindowId::at(8),
            },
        };
        super::finish_link_destination(&mut nav, &mut messages, &mut overlay, result, screen);
        assert!(
            overlay.is_none(),
            "a result for another window is discarded"
        );
        let result = super::navigation::LinkDestination::Directory {
            path: root.clone(),
            origin: (root.join("another.org"), None),
            window: nav.selected_window_ref(),
        };
        super::finish_link_destination(&mut nav, &mut messages, &mut overlay, result, screen);
        assert!(
            overlay.is_none(),
            "a result for another buffer is discarded"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn org_file_search_options_reach_anchors_headings_and_text() {
        let source = "* First\n:PROPERTIES:\n:CUSTOM_ID: custom\n:END:\nBody.\n<<anchor>>\n* Second\nUnique phrase.\n";
        let path = Path::new("x.org");
        for (search, line) in [
            ("#custom", 1),
            ("anchor", 6),
            ("<<anchor>>", 6),
            ("*Second", 7),
            ("Unique phrase", 8),
            ("8", 8),
        ] {
            let target = super::org_file_search_target(source, path, search).unwrap();
            let mut app = App::new(source, path, 80, 24);
            app.reveal_link_target(&target);
            app.apply_initial_target(&target).unwrap();
            assert_eq!(app.view.source_lines[app.cursor], Some(line), "{search}");
            if matches!(search, "anchor" | "<<anchor>>") {
                assert_eq!(
                    app.source_point().unwrap().byte(),
                    source.find("<<anchor>>").unwrap()
                );
                assert_eq!(app.editor_origin().unwrap().line_column(), (6, 1));
            }
        }
        assert!(super::org_file_search_target(source, path, "missing anchor").is_err());
    }

    #[test]
    fn missing_file_rev_org_link_opens_historical_content() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("ov-file-rev-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&directory)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        let old = directory.join("old.org");
        std::fs::write(&old, "* Historical\n<<target>>\n").unwrap();
        git(&["add", "old.org"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Ov Test",
            "-c",
            "user.email=ov@example.test",
            "commit",
            "-q",
            "-m",
            "fixture",
        ]);
        let sha = git(&["rev-parse", "--short", "HEAD"]);
        std::fs::remove_file(&old).unwrap();
        let link = super::file_link_target(
            &directory.join("index.org"),
            &format!("file-rev:{}:old.org::target", sha.trim()),
        )
        .unwrap();
        let (app, source, revision) = super::open_org_file_link(&link, 80, 24).unwrap();
        assert_eq!(revision.as_deref(), Some(sha.trim()));
        assert!(source.contains("Historical"));
        assert_eq!(app.view.source_lines[app.cursor], Some(2));
        std::fs::create_dir(directory.join("notes")).unwrap();
        let root_relative = super::file_link_target(
            &directory.join("notes/index.org"),
            &format!("file-rev:{}:old.org::target", sha.trim()),
        )
        .unwrap();
        assert_eq!(root_relative.path, old);
        assert!(super::open_org_file_link(&root_relative, 80, 24).is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn file_rev_link_finds_enclosing_current_file_before_reading_the_revision() {
        let root = std::env::temp_dir().join(format!(
            "ov-nested-repos-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let git = |directory: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(directory)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&root, &["init", "-q"]);
        let target = root.join("src/target.org");
        std::fs::write(&target, "* Old revision\n").unwrap();
        git(&root, &["add", "src/target.org"]);
        git(
            &root,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=Ov Test",
                "-c",
                "user.email=ov@example.test",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let revision = git(&root, &["rev-parse", "--short", "HEAD"]);
        std::fs::write(&target, "* Current revision\n").unwrap();
        let notes = root.join(".claude/notes");
        std::fs::create_dir_all(notes.join("review")).unwrap();
        git(&notes, &["init", "-q"]);
        let link = super::file_link_target(
            &notes.join("review/index.org"),
            &format!("file-rev:{}:src/target.org", revision.trim()),
        )
        .unwrap();
        assert_eq!(link.path, target);
        let classified = super::classify_file_link(
            &crate::worker::WorkerPermit::for_test(),
            link,
            (notes.join("review/index.org"), None),
            super::window::WindowRef::PRIMARY,
        )
        .unwrap();
        let super::navigation::LinkDestination::File {
            link: current_file, ..
        } = classified
        else {
            panic!("the current file takes precedence over its revision pin");
        };
        assert_eq!(current_file.revision, None);
        assert_eq!(
            super::file_link_bytes(&current_file).unwrap(),
            b"* Current revision\n"
        );
        let (_, _, opened_revision) = super::open_org_file_link(&current_file, 80, 24).unwrap();
        assert!(opened_revision.is_none());
        let sibling = notes.join("review/src/target.org");
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(&sibling, "* Adjacent current file\n").unwrap();
        let adjacent = super::file_link_target(
            &notes.join("review/index.org"),
            &format!("file-rev:{}:src/target.org", revision.trim()),
        )
        .unwrap();
        assert_eq!(adjacent.path, sibling);
        assert_eq!(adjacent.revision.as_deref(), Some(revision.trim()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn related_map_near_current_file_resolves_repo_and_host_paths() {
        let root = std::env::temp_dir().join(format!(
            "ov-related-map-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let notes = root.join("notes");
        let other = root.join("other");
        std::fs::create_dir_all(notes.join("review")).unwrap();
        std::fs::create_dir_all(other.join("src")).unwrap();
        let git = |directory: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(directory)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&notes, &["init", "-q"]);
        git(&other, &["init", "-q"]);
        let target = other.join("src/target.org");
        std::fs::write(&target, "* Related revision\n").unwrap();
        git(&other, &["add", "src/target.org"]);
        git(
            &other,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=Ov Test",
                "-c",
                "user.email=ov@example.test",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let revision = git(&other, &["rev-parse", "--short", "HEAD"]);
        std::fs::write(
            notes.join("review/.ov-related-map"),
            "# One entry per line\nrepo ../../other\nmap /Users/tavis/other => ../../other\n",
        )
        .unwrap();
        let current = notes.join("review/index.org");
        for filename in ["src/target.org", "/Users/tavis/other/src/target.org"] {
            let link = super::file_link_target(
                &current,
                &format!("file-rev:{}:{filename}", revision.trim()),
            )
            .unwrap();
            assert_eq!(link.path, target, "{filename}");
            assert_eq!(
                super::file_link_bytes(&link).unwrap(),
                b"* Related revision\n"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mark_picker_promotes_selected_mark_without_reordering_others() {
        let source = "* First\nBody\n* Second\nBody\n* Third\nBody\n";
        let mut app = App::new(source, Path::new("a.org"), 80, 24);
        let first = app.current_mark().unwrap();
        app.next_heading();
        let second = app.current_mark().unwrap();
        app.next_heading();
        let third = app.current_mark().unwrap();
        app.buffer.marks = vec![first.clone(), second.clone(), third.clone()].into();
        let mut picker = super::mark_picker::MarkPicker::new(
            &test_nav(app, &super::GlobalMarkRing::default(), Path::new("a.org")),
            &crate::document::OutlineDocument::org(source),
            super::mark_picker::Ring::Global,
        );
        picker.wait_for_labels();
        assert_eq!(picker.matches, vec![2, 1, 0]);
        assert_eq!(picker.labels[1].line, "* Second");
        picker.query = "Second".to_owned();
        picker.refresh();
        assert_eq!(picker.matches, vec![1]);
        super::promote_mark(&mut picker.candidates, picker.matches[0]);
        assert_eq!(
            picker
                .candidates
                .iter()
                .map(|saved| saved.mark.clone())
                .collect::<Vec<_>>(),
            vec![first.clone(), third.clone(), second.clone()]
        );
        super::promote_mark(&mut picker.candidates, 2);
        assert_eq!(
            picker
                .candidates
                .iter()
                .map(|saved| saved.mark.clone())
                .collect::<Vec<_>>(),
            vec![first, third, second]
        );
    }

    #[test]
    fn global_marks_mouse_ignores_prompt_and_selects_visible_row() {
        use super::window::{FrameLayout, PanelRequest};
        use super::ScreenSize;
        let source = "* First\nBody\n* Second\nBody\n";
        let path = Path::new("marks.org");
        let mut origin = App::new(source, path, 80, 24);
        let first = origin.current_mark().unwrap();
        origin.next_heading();
        let second = origin.current_mark().unwrap();
        origin.marks = vec![first, second].into();
        let mut picker = super::mark_picker::MarkPicker::new(
            &test_nav(origin, &super::GlobalMarkRing::default(), path),
            &crate::document::OutlineDocument::org(source),
            super::mark_picker::Ring::Global,
        );
        picker.wait_for_labels();
        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = FrameLayout::single(
            size,
            PanelRequest {
                active: true,
                rows: picker.rows(size.height),
            },
            1,
        );
        let panel = layout.frame_panel();
        assert_eq!(panel.candidates.y, panel.prompt.y + 1);
        let rows = panel.candidates.height;
        assert!(!super::SearchSelection::mouse(
            &mut picker,
            MouseEventKind::Down(MouseButton::Left),
            panel.prompt.y,
            panel.candidates.y,
            rows,
        ));
        assert_eq!(picker.selected, 0);
        assert!(super::SearchSelection::mouse(
            &mut picker,
            MouseEventKind::Down(MouseButton::Left),
            panel.candidates.y + 1,
            panel.candidates.y,
            rows,
        ));
        assert_eq!(picker.selected, 1);
    }

    /// A window on `app` at `path`, with `ring` as its global mark ring.
    fn test_nav(
        app: App,
        ring: &super::GlobalMarkRing,
        path: &Path,
    ) -> super::navigation::Navigation {
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        nav.global_marks.earlier_files = ring.earlier_files.clone();
        nav
    }

    #[test]
    fn mark_picker_omits_shared_filename_and_shortens_mixed_filenames() {
        let source = "* Target\n";
        let app = App::new(source, Path::new("same.org"), 80, 24);
        let saved = super::FileMark {
            path: Path::new("/tmp/very/long/project/notes/2026-09-26-long-name.org").to_owned(),
            revision: None,
            mark: app.current_mark().unwrap(),
        };
        let label = super::mark_picker::mark_label(
            &saved,
            source,
            &super::source_line_offsets(source),
            &crate::mode::ORG_MODE,
        );
        let (location, line, context) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 28, true, true, 1);
        assert_eq!(location, "1");
        assert_eq!(line, "* Target");
        assert!(context.is_empty());
        let (location, line, _) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 28, false, false, 0);
        assert!(location.ends_with(":1"));
        assert!(!location.contains("/tmp/very/long/"));
        assert_eq!(line, "* Target");
    }

    #[test]
    fn mark_picker_shows_marked_body_line_and_searches_it() {
        let source = "* Parent\n** Child\nFirst body line\nSecond unique line\n";
        let path = std::env::temp_dir().join(format!("ov-mark-body-{}.org", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let app = App::new(source, &path, 80, 24);
        let mark = app.mark_for_line(4, 0, 2).unwrap();
        app.buffer.marks.push(mark);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(source),
            crate::tui::mark_picker::Ring::Global,
        );
        picker.wait_for_labels();
        assert_eq!(picker.labels[0].line, "Second unique line");
        assert_eq!(picker.labels[0].context, "Child");
        picker.query = "unique".to_owned();
        picker.refresh();
        assert_eq!(picker.matches, vec![0]);
        // The picker's own window was never shrunk for the panel, so its
        // result rows fall below a 24-row frame.
        let mut drawn = Canvas::new(80, 60);
        picker
            .draw(
                &mut drawn,
                super::ScreenSize {
                    width: 80,
                    height: 24,
                },
                super::window::FrameLayout::single(
                    super::ScreenSize {
                        width: 80,
                        height: 24,
                    },
                    super::window::PanelRequest {
                        active: true,
                        rows: picker.rows(24),
                    },
                    1,
                ),
            )
            .unwrap();
        let screen = super::strip_ansi(&drawn.ansi());
        assert!(screen.contains("Second unique line"));
        assert!(screen.contains("· Child"));
        // The preview of the mark lands on its line, which it highlights.
        picker.show_selection(&mut nav, 24);
        picker.preview.settle(&mut nav);
        assert_eq!(nav.app.current_mark().unwrap().source_line, 4);
        let mut drawn = Canvas::new(80, 24);
        nav.app.draw(&mut drawn).unwrap();
        assert!(drawn.ansi().contains(super::faces::SELECTED_LINE.ansi));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mark_picker_resize_keeps_the_selected_mark_landed() {
        let source = format!(
            "* Root\n{}",
            (2..=80)
                .map(|line| format!("Line {line}\n\n"))
                .collect::<String>()
        );
        let path = std::env::temp_dir().join(format!("ov-mark-resize-{}.org", std::process::id()));
        std::fs::write(&path, &source).unwrap();
        let app = App::new(&source, &path, 100, 30);
        let mark = app.mark_for_line(40, 0, 0).unwrap();
        app.buffer.marks.push(mark);
        let document = crate::document::OutlineDocument::org(&source);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &document,
            crate::tui::mark_picker::Ring::Global,
        );
        picker.wait_for_labels();
        picker.show_selection(&mut nav, 30);
        picker.preview.settle(&mut nav);
        assert_eq!(nav.app.current_mark().unwrap().source_line, 40);

        picker.preview.resize(&mut nav, 30, 10, picker.rows(10));
        picker.show_selection(&mut nav, 10);
        assert_eq!(nav.app.current_mark().unwrap().source_line, 40);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mark_picker_title_label_uses_org_metadata_and_keeps_its_source_line() {
        let source = "#+title: Project *overview*\n\nBody\n";
        let app = App::new(source, Path::new("title.org"), 80, 24);
        let saved = super::FileMark {
            path: Path::new("title.org").to_owned(),
            revision: None,
            mark: app.mark_for_line(1, 0, 0).unwrap(),
        };
        let label = super::mark_picker::mark_label(
            &saved,
            source,
            &super::source_line_offsets(source),
            &crate::mode::ORG_MODE,
        );
        assert_eq!(label.line, "Project overview");
        assert_eq!(saved.mark.source_line, 1);
    }

    #[test]
    fn mark_picker_uses_raw_markdown_line_instead_of_projected_heading() {
        let path = std::env::temp_dir().join(format!("ov-mark-{}.md", std::process::id()));
        let raw = "# Parent\n## Child\nBody under child\n";
        std::fs::write(&path, raw).unwrap();
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::MARKDOWN_MODE, raw, &path);
        let app = App::from_document(&document, &path, 80, 24);
        app.buffer.marks.push(app.mark_for_line(2, 0, 1).unwrap());
        let nav = super::navigation::Navigation::new(app, None, false, path.clone());
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &document,
            crate::tui::mark_picker::Ring::Global,
        );
        // The raw Markdown line is read off the UI thread.
        assert_eq!(picker.labels[0].line, "…");
        assert!(picker.label_job.is_some());
        picker.wait_for_labels();
        assert_eq!(picker.labels[0].line, "## Child");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shared_mark_ring_keeps_source_and_outline_marks() {
        let path = std::env::temp_dir().join(format!("ov-source-mark-{}.rs", std::process::id()));
        std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let link = super::FileLink {
            path: path.clone(),
            revision: None,
            line: Some(2),
            search: None,
        };
        let mut source = super::SourceView::open(&link, 80, 24).unwrap();
        let mut ring = super::GlobalMarkRing::default();
        let outline = App::new("* Origin\n", Path::new("origin.org"), 80, 24);
        ring.leave_file(
            Path::new("origin.org"),
            None,
            Vec::new(),
            outline.current_mark(),
        );
        ring.source_landing(&source);
        assert_eq!(ring.earlier_files.len(), 2);
        let mut nav = super::navigation::Navigation::new(
            outline,
            None,
            false,
            std::path::PathBuf::from("origin.org"),
        );
        nav.global_marks = ring;
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(""),
            crate::tui::mark_picker::Ring::Global,
        );
        picker.wait_for_labels();
        assert_eq!(picker.matches, vec![1, 0]);
        picker.show_selection(&mut nav, 24);
        assert!(nav.source_view.is_none(), "shown only once highlighted");
        picker.preview.settle(&mut nav);
        let view = nav.source_view.as_ref().unwrap();
        assert!(view.mark().line == 2 && view.first_viewport_ready());
        // A query with no match drops the preview of the last selection.
        picker.query = "no-such-mark".to_owned();
        picker.refresh();
        picker.show_selection(&mut nav, 24);
        assert!(nav.source_view.is_none(), "the window's own buffer");
        assert_eq!(nav.app.path, Path::new("origin.org"));
        picker.preview.restore(&mut nav);
        let mut ring = std::mem::take(&mut nav.global_marks);
        ring.leave_source(&mut source, false);
        ring.discard_current_at(&path, None, source.mark());
        assert_eq!(ring.take().unwrap().path, Path::new("origin.org"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn commit_target_renders_git_show_and_draws_current_line() {
        use crate::test_fixtures::FixtureDir;
        use std::process::Command;
        let fixture = FixtureDir::new(&[("global-git-config", b"")]);
        let root = fixture.path().join("repo");
        let template = fixture.path().join("empty-template");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir(&template).unwrap();
        let global_config = fixture.path().join("global-git-config");
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command
                .env("GIT_CONFIG_GLOBAL", &global_config)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .arg("-C")
                .arg(&root)
                .args(args);
            command
        };
        let mut init = git(&["init", "-q", "--initial-branch=main"]);
        init.arg(format!("--template={}", template.display()));
        assert!(init.status().unwrap().success());
        let large = (0..2_000)
            .map(|line| format!("record {line:04} {}\n", "x".repeat(64)))
            .collect::<String>();
        std::fs::write(root.join("example.txt"), large).unwrap();
        assert!(git(&["add", "example.txt"]).status().unwrap().success());
        assert!(git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "preview fixture"
        ])
        .status()
        .unwrap()
        .success());
        assert!(
            git(&["config", "--local", "core.attributesFile", "/dev/null"])
                .status()
                .unwrap()
                .success()
        );
        let output = git(&["rev-parse", "--short", "HEAD"]).output().unwrap();
        let sha = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let path = crate::mode::git_show_virtual_path(&root, &sha);
        let (plain, colored) = super::git_show_content(&path, 80).unwrap();
        assert!(String::from_utf8_lossy(&plain).contains("preview fixture"));
        assert!(String::from_utf8_lossy(&plain).contains("record 1999"));
        assert!(colored.iter().any(|line| line.contains("example.txt")));
        assert!(String::from_utf8_lossy(&plain).contains("1 file changed"));
        let delta_available = Command::new("delta")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success());
        if delta_available {
            // The input file is plain text and git_show_content requests
            // --color=never; these escape codes can only come from delta.
            assert!(colored.iter().any(|line| line.contains("\x1b[")));
        } else {
            assert!(colored.iter().all(|line| !line.contains("\x1b[")));
        }
        let outline = crate::source_outline::parse(&crate::mode::GIT_SHOW_MODE, &plain);
        let labels: Vec<&str> = outline.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(labels[0], "Summary: preview fixture");
        assert!(labels.contains(&"example.txt"), "{labels:?}");
        // The commit view draws point's row through the one current-line
        // highlight, over delta's colours.
        let link = super::FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
        };
        let mut view = super::source_view::SourceView::open(&link, 80, 24).unwrap();
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        view.go_to(3);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let line_rows: Vec<usize> = (1..23)
            .filter(|&y| {
                [0, 78].iter().all(|&x| {
                    super::current_line::cell_background(&frame, y, x)
                        == super::faces::SELECTED_LINE.bg
                })
            })
            .collect();
        assert_eq!(line_rows.len(), 1, "one current line: {line_rows:?}");
    }

    #[test]
    fn mark_rows_use_org_and_markdown_render_colors() {
        for (name, source, line) in [
            ("sample.org", "* TODO Review\nText with =code=\n", 1),
            ("sample.md", "# Parent\n## Child\n", 2),
        ] {
            let source = super::mark_picker::MarkSource::new(
                crate::mode::mode_for(Path::new(name)),
                source.to_owned(),
                None,
            );
            let colored = super::mark_picker::colored_mark_line(&source, line, 80).unwrap();
            assert!(colored.contains("\x1b["), "{name} mark should be colored");
            assert!(
                colored.contains(if name.ends_with(".md") {
                    "Child"
                } else {
                    "Review"
                }),
                "{name} mark should contain its heading"
            );
        }
        for (name, source) in [
            (
                "sample.org",
                "#+begin_src rust\nfn colored() {}\n#+end_src\n",
            ),
            ("sample.md", "```rust\nfn colored() {}\n```\n"),
        ] {
            let source = super::mark_picker::MarkSource::new(
                crate::mode::mode_for(Path::new(name)),
                source.to_owned(),
                None,
            );
            let colored = super::mark_picker::colored_mark_line(&source, 2, 80).unwrap();
            assert!(
                colored.contains("colored"),
                "{name} code mark should render"
            );
            assert!(
                colored.contains("\x1b["),
                "{name} code mark should be colored"
            );
        }
    }

    #[test]
    fn mark_picker_keys_match_modifiers_exactly() {
        use super::search_ui::selection_key_direction;
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        assert_eq!(
            selection_key_direction(key(KeyCode::Down, KeyModifiers::NONE)),
            Some(1)
        );
        assert_eq!(
            selection_key_direction(key(KeyCode::Up, KeyModifiers::ALT)),
            Some(-1)
        );
        assert_eq!(
            selection_key_direction(key(KeyCode::Down, KeyModifiers::SHIFT)),
            None
        );
        assert_eq!(
            selection_key_direction(key(KeyCode::Up, KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            selection_key_direction(key(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Some(1)
        );
        assert_eq!(
            selection_key_direction(key(
                KeyCode::Char('n'),
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            None
        );
        let app = App::new("* A\n", Path::new("a.org"), 80, 24);
        let picker = super::mark_picker::MarkPicker::new(
            &test_nav(app, &super::GlobalMarkRing::default(), Path::new("a.org")),
            &crate::document::OutlineDocument::org("* A\n"),
            super::mark_picker::Ring::Global,
        );
        let half = super::half_page(picker.rows(24)) as isize;
        let step = |code, modifiers| {
            super::mark_picker::mark_picker_page_step(key(code, modifiers), &picker, 24)
        };
        assert_eq!(step(KeyCode::PageDown, KeyModifiers::NONE), Some(half));
        assert_eq!(step(KeyCode::PageUp, KeyModifiers::NONE), Some(-half));
        assert_eq!(step(KeyCode::PageDown, KeyModifiers::SHIFT), None);
        assert_eq!(step(KeyCode::PageUp, KeyModifiers::CONTROL), None);
        assert_eq!(step(KeyCode::Tab, KeyModifiers::NONE), Some(1));
        assert_eq!(step(KeyCode::BackTab, KeyModifiers::SHIFT), Some(-1));
    }

    #[test]
    fn mark_labels_for_other_files_load_off_the_ui_thread() {
        let path = std::env::temp_dir().join(format!("ov-mark-label-{}.rs", std::process::id()));
        std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let mut ring = super::GlobalMarkRing::default();
        ring.push(super::FileMark::source(
            &path,
            None,
            super::SourceMark {
                exact: None,
                line: 2,
                column: 1,
                screen_offset: 0,
            },
        ));
        let app = App::new("* Here\n", Path::new("here.org"), 80, 24);
        let mut picker = super::mark_picker::MarkPicker::new(
            &test_nav(app, &ring, Path::new("here.org")),
            &crate::document::OutlineDocument::org("* Here\n"),
            super::mark_picker::Ring::Global,
        );
        assert_eq!(picker.labels[0].line, "…");
        picker.wait_for_labels();
        assert_eq!(picker.labels[0].line, "fn second() {}");
        let key = (path.clone(), None);
        let colored = super::mark_picker::colored_mark_line(&picker.sources[&key], 2, 80).unwrap();
        assert!(colored.contains("\x1b["));
        assert_eq!(strip_ansi(&colored), "fn second() {}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mark_rows_start_at_their_own_block_only() {
        // A closing fence is not an opener: the paragraph after it renders
        // as text, not as code.
        let markdown = "```\ncode\n```\nplain *emph* line\n";
        let source = super::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new("s.md")),
            markdown.to_owned(),
            None,
        );
        assert_eq!(source.blocks, vec![(1, 3)]);
        let row = strip_ansi(&super::mark_picker::colored_mark_line(&source, 4, 80).unwrap());
        assert!(row.contains("plain emph line"), "{row:?}");
        // A longer fence holds a shorter one.
        let nested = "````\n```\ninside\n````\n";
        let source = super::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new("s.md")),
            nested.to_owned(),
            None,
        );
        assert_eq!(source.blocks, vec![(1, 4)]);
        // Org block keywords match in any case.
        let org = "* H\n#+BEGIN_SRC rust\nfn colored() {}\n#+END_SRC\ntext after\n";
        let source = super::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new("s.org")),
            org.to_owned(),
            None,
        );
        assert_eq!(source.blocks, vec![(2, 4)]);
        let row = super::mark_picker::colored_mark_line(&source, 3, 80).unwrap();
        assert!(strip_ansi(&row).contains("fn colored()"));
        let text = strip_ansi(&super::mark_picker::colored_mark_line(&source, 5, 80).unwrap());
        assert!(text.contains("text after"));
    }

    #[test]
    fn tree_wheel_moves_selection_when_all_headings_fit() {
        let mut app = App::new(
            "* First\n* Second\n* Third\n",
            Path::new("sample.org"),
            80,
            24,
        );
        app.enter_tree();
        let before = app.tree_cache.as_ref().unwrap().cursor;
        assert!(app.tree_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.tree_cache.as_ref().unwrap().cursor > before);
    }

    #[test]
    fn link_fixture_exposes_tilde_project_relative_and_revision_links() {
        let source = include_str!("../examples/link-test/links.org");
        let links = drawn_link_targets(source);
        for target in [
            "id:ov-link-local",
            "file:examples/link-test/other.org::*Remote target",
            "file:~/src/org-view/examples/link-test/other.org::*Remote target",
            "file-rev:c18f6569:historical.org::archived-anchor",
            "file:source.rs::line:7",
            "file:source.rs::*source_marker",
            "file:source.rs::symbol:graph/algorithms/shortest_route",
            "file:source.rs::symbol:protocol/decode",
        ] {
            assert!(links.iter().any(|link| link == target), "missing {target}");
        }
    }

    mod meta_minus_quits {
        use super::super::{
            file_info::FileInfo, override_quits, typeahead_input, FileInfoAction, KeyMode, Keymap,
            TypeaheadInput,
        };
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        fn meta_minus(modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
            Event::Key(KeyEvent::new_with_kind(KeyCode::Char('-'), modifiers, kind))
        }

        /// `M--` quits with the keymap in the modes `run_core` sets for a
        /// state: legacy `ESC -` and kitty CSI-u presses and repeats, with
        /// Alt or Meta, also after a pending prefix; a release never quits.
        fn assert_quits(major: &'static crate::mode::MajorMode, minors: &[KeyMode]) {
            for modifiers in [KeyModifiers::ALT, KeyModifiers::META] {
                for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                    let mut keymap = Keymap::document_defaults();
                    keymap.set_modes(major, minors, &[]);
                    assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
                    // After a pending `x` prefix, too.
                    let mut keymap = Keymap::document_defaults();
                    keymap.set_modes(major, minors, &[]);
                    keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
                    assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
                    assert!(keymap.which_key(200).is_none(), "the prefix is dropped");
                }
            }
            let mut keymap = Keymap::document_defaults();
            keymap.set_modes(major, minors, &[]);
            assert!(!override_quits(
                &mut keymap,
                &meta_minus(KeyModifiers::ALT, KeyEventKind::Release)
            ));
            assert!(!override_quits(
                &mut keymap,
                &Event::Key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE))
            ));
        }

        #[test]
        fn in_the_document_view() {
            assert_quits(&crate::mode::ORG_MODE, &[]);
            assert_quits(&crate::mode::MARKDOWN_MODE, &[]);
            assert_quits(&crate::mode::RUST_MODE, &[]);
            assert_quits(&crate::mode::LOG_MODE, &[]);
        }

        #[test]
        fn in_the_command_palette() {
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::CommandPalette],
            );
        }

        #[test]
        fn in_the_file_picker() {
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::FindFile],
            );
            assert_quits(
                &crate::mode::RUST_MODE,
                &[KeyMode::Minibuffer, KeyMode::BufferSearch],
            );
        }

        #[test]
        fn in_the_mark_pickers() {
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::MarkSearch],
            );
        }

        #[test]
        fn in_isearch() {
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::Isearch],
            );
            assert_quits(
                &crate::mode::RUST_MODE,
                &[KeyMode::Minibuffer, KeyMode::Isearch],
            );
        }

        #[test]
        fn in_heading_and_tree_search() {
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::HeadingSearch],
            );
            assert_quits(
                &crate::mode::RUST_MODE,
                &[KeyMode::Minibuffer, KeyMode::HeadingSearch],
            );
            assert_quits(
                &crate::mode::ORG_MODE,
                &[KeyMode::Minibuffer, KeyMode::TreeSearch],
            );
            assert_quits(&crate::mode::ORG_MODE, &[KeyMode::Tree]);
        }

        #[test]
        fn in_xref() {
            assert_quits(
                &crate::mode::RUST_MODE,
                &[KeyMode::Minibuffer, KeyMode::Xref],
            );
        }

        #[test]
        fn in_the_file_info_panel() {
            // The panel keeps every key it gets, so the override must run first.
            let mut info = FileInfo::open(std::env::temp_dir(), None);
            let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
            assert_eq!(info.handle(&key), FileInfoAction::Keep);
            assert_quits(&crate::mode::ORG_MODE, &[]);
        }

        #[test]
        fn in_the_confirmation_window() {
            // The window keeps every key it does not bind, so the override
            // must run first.
            assert_quits(&crate::mode::ORG_MODE, &[KeyMode::Confirm]);
        }

        #[test]
        fn while_the_first_source_view_loads() {
            // Startup queues every other key for later.
            let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
            assert!(matches!(typeahead_input(&key), TypeaheadInput::Queue));
            assert_quits(&crate::mode::RUST_MODE, &[]);
        }
    }

    #[test]
    fn release_and_modifier_events_are_dropped_before_dispatch() {
        use super::{ignored_input, KeyEventKind, KeyResolution, Keymap, ViewCommand};
        use crossterm::event::{Event, ModifierKeyCode};
        let press = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let release = |code, modifiers| {
            Event::Key(KeyEvent::new_with_kind(
                code,
                modifiers,
                KeyEventKind::Release,
            ))
        };
        let ctrl = KeyModifiers::CONTROL;
        let bare_ctrl = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        assert!(ignored_input(&release(
            KeyCode::Char('q'),
            KeyModifiers::NONE
        )));
        assert!(ignored_input(&press(bare_ctrl, ctrl)));
        assert!(!ignored_input(&press(
            KeyCode::Char('q'),
            KeyModifiers::NONE
        )));
        assert!(!ignored_input(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ))));

        // C-x, release everything, press Ctrl again, then C-f: the keymap sees
        // only the two chords and resolves the command.
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        let mut last = None;
        for event in [
            press(bare_ctrl, ctrl),
            press(KeyCode::Char('x'), ctrl),
            release(KeyCode::Char('x'), ctrl),
            release(bare_ctrl, KeyModifiers::NONE),
            press(bare_ctrl, ctrl),
            press(KeyCode::Char('f'), ctrl),
            release(KeyCode::Char('f'), ctrl),
        ] {
            if ignored_input(&event) {
                continue;
            }
            let Event::Key(key) = event else {
                unreachable!()
            };
            last = Some(keymap.feed(key));
        }
        assert!(matches!(
            last,
            Some(KeyResolution::Command(ViewCommand::OpenProjectFile))
        ));
    }

    #[test]
    fn document_keys_match_modifiers_exactly() {
        let source = "* One\n:PROPERTIES:\n:ID: one\n:END:\nBody\n** Two\nMore\n";
        let mut app = App::new(source, Path::new("keys.org"), 80, 24);
        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        let alt = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
        assert!(!app.key(ctrl('q')));
        assert!(!app.key(alt('q')));
        assert!(!app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SHIFT)));
        app.key(ctrl('d'));
        app.key(alt('d'));
        assert!(!app.show_drawers);
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.show_drawers);

        let two = plain_rows(&app)
            .iter()
            .position(|row| row.contains("Two"))
            .unwrap();
        app.set_point_row(two);
        app.key(ctrl('u'));
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(app.cursor, two);
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(app.cursor < two);
        assert!(app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)));
    }

    #[test]
    fn control_l_repaints_only_outside_a_minibuffer() {
        let control_l =
            crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(super::refreshes_screen(&control_l, false));
        // In the file picker C-l is the parent directory.
        assert!(!super::refreshes_screen(&control_l, true));
        let plain_l =
            crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(!super::refreshes_screen(&plain_l, false));
    }

    #[test]
    fn zoom_widening_keys_leave_an_open_search_alone() {
        use super::{navigation::Navigation, widen_partial_zoom, zoom_source_section};
        let path = Path::new("t.org");
        let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
        let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
        let section = zoom_source_section(&document, &target).unwrap();
        let start = section.as_ptr() as usize - document.as_ptr() as usize;
        let mut app = App::from_document(
            &document.section(start..start + section.len()),
            path,
            80,
            24,
        );
        app.source_byte_base = start;
        let mut nav = Navigation::new(app, None, true, path.to_owned());
        let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);

        // `/t` searches the zoomed section; `t` is text, not the tree.
        nav.app.key(key('/'));
        assert!(!widen_partial_zoom(&mut nav, &document, Some(&target), key('t'), 80, 24).unwrap());
        nav.app.key(key('t'));
        assert_eq!(nav.app.search().unwrap().query, "t");
        assert!(nav.partial_zoom);

        nav.app.cancel_search();
        assert!(widen_partial_zoom(&mut nav, &document, Some(&target), key('t'), 80, 24).unwrap());
        assert!(!nav.partial_zoom);
        assert!(nav.app.tree_only());
        assert!(nav.app.tree_cache.as_ref().unwrap().state.shown);
        assert_eq!(nav.app.source.len(), raw.len());
    }

    /// A `--zoom` view counts as narrowed: the narrowing toggle and `w`
    /// widen it to the whole document.
    #[test]
    fn narrowing_toggle_widens_a_zoom_section() {
        use super::{navigation::Navigation, run_narrowing, zoom_source_section, ScreenSize};
        let path = Path::new("t.org");
        let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
        let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        for command in [ViewCommand::NarrowToSubtreeToggle, ViewCommand::Widen] {
            let section = zoom_source_section(&document, &target).unwrap();
            let start = section.as_ptr() as usize - document.as_ptr() as usize;
            let mut app = App::from_document(
                &document.section(start..start + section.len()),
                path,
                80,
                24,
            );
            app.source_byte_base = start;
            let mut nav = Navigation::new(app, None, true, path.to_owned());
            run_narrowing(&mut nav, &document, Some(&target), command, screen);
            assert!(!nav.partial_zoom, "{command:?}");
            assert_eq!(nav.app.source.len(), raw.len(), "{command:?}");
            assert_eq!(nav.app.narrowed_to, None, "{command:?}");
            assert!(nav.app.plain_rows().join("\n").contains("other text"));
        }
    }

    #[test]
    fn a_theme_swap_restyles_the_shown_and_hidden_documents_on_the_next_frame() {
        use super::faces::{self, FaceAttributes, Theme};
        use super::{fit_active_view, ScreenSize};
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let default_heading = faces::ORG_LEVEL_1.ansi;
        let mut shown = App::new("* One\nBody\n", Path::new("shown.org"), 80, 24);
        let mut hidden = App::new("* Two\n", Path::new("hidden.org"), 80, 24);
        let mut stage_rx = None;
        assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
        assert!(shown.rows()[0].contains(default_heading));
        let rows_before = shown.view.text.clone();

        let alternative = Theme {
            name: "alternative".to_owned(),
            faces: vec![(
                faces::ORG_LEVEL_1,
                FaceAttributes {
                    fg: Some(Some([1, 2, 3])),
                    ..FaceAttributes::default()
                },
            )],
            ..Theme::default()
        };
        let generation = faces::activate(&[&alternative]);
        assert_ne!(shown.theme_generation, generation);
        // The next frame renders the shown view again: the cached rows
        // were styled with the old generation.
        assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
        assert!(stage_rx.is_none(), "a same-size restyle renders in place");
        assert_eq!(shown.theme_generation, generation);
        assert_ne!(shown.view.text, rows_before);
        // The swapped face still colours the heading, in the new colour.
        let swapped = faces::ORG_LEVEL_1.ansi;
        assert_ne!(swapped, default_heading);
        assert!(swapped.contains("38;2;1;2;3"), "{swapped:?}");
        assert!(shown.rows()[0].contains(swapped), "{:?}", shown.rows()[0]);
        assert!(!shown.rows()[0].contains(default_heading));
        assert_eq!(
            strip_ansi(&shown.rows()[0]),
            crate::render::with_bullets("{1} One")
        );
        // An unchanged theme costs the frame nothing more.
        assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
        // A buried buffer restyles when it is fitted to a window again.
        super::buffer::Fit::fit(&mut hidden, 80, 24);
        assert!(hidden.rows()[0].contains(swapped));

        // Back to the default theme: its own generation, its own colours.
        assert_eq!(faces::activate(&[]), 0);
        assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
        assert_eq!(shown.view.text, rows_before);
    }

    #[test]
    fn companion_keyword_markers_follow_contents_and_uncached_search_labels() {
        use super::{
            fit_active_view, run_heading_display_command, Canvas, DocumentTreeLabels, ScreenSize,
            TreeEntries,
        };
        for width in [100, 54] {
            let source = (0..60)
                .map(|i| format!("* TODO Item {i}\nbody\n"))
                .collect::<String>();
            let app = App::new(&source, Path::new("markers.org"), width, 30);
            let mut nav = super::navigation::Navigation::new(
                app,
                None,
                false,
                Path::new("markers.org").to_owned(),
            );
            nav.app.enter_tree();
            let screen = ScreenSize { width, height: 30 };
            let mut stage = None;
            let mut frame = Canvas::new(width, 30);
            for prefix in ["☐ TODO", "☐", "TODO"] {
                run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
                fit_active_view(screen, &mut nav.app, None, &mut stage);
                nav.app.draw(&mut frame).unwrap();
                let tree = nav.app.tree_cache.as_ref().unwrap();
                let text = strip_ansi(&tree.lines[0]);
                assert!(text.contains(&format!("{prefix} Item 0")), "{text}");
                if prefix == "☐" {
                    assert!(!text.contains("TODO"));
                }
                let entries = DocumentTreeLabels {
                    tree,
                    source: &nav.app.source,
                    literals: nav.app.literals.view(0..nav.app.source.len()),
                    todo: nav.app.buffer.document.todo_keywords(),
                    outline: &nav.app.outline,
                    width: nav
                        .app
                        .frame_layout()
                        .companion
                        .map_or(width, |rect| rect.body.width),
                    show_ids: false,
                    keyword_markers: nav.app.paragraph_layout.headings().keyword_markers,
                };
                assert!(entries
                    .search_text(59)
                    .contains(&format!("{prefix} Item 59")));
                assert!(
                    tree.lines[59].is_empty(),
                    "search leaves offscreen rows uncached"
                );
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..10 {
                        nav.app.draw(&mut frame).unwrap();
                    }
                });
                assert_eq!(allocations, 0, "warm marker display allocated");
            }
        }
    }

    #[test]
    fn companion_markers_preserve_file_defined_keyword_states() {
        use super::{fit_active_view, run_heading_display_command, ScreenSize};
        let source = "#+TODO: NEXT(n) | FIXED(f)\n* NEXT Pending\n* FIXED Finished\n";
        let path = Path::new("custom.org");
        let app = App::new(source, path, 100, 30);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        nav.app.enter_tree();
        let mut stage = None;
        let mut frame = super::Canvas::new(100, 30);
        for (pending, finished) in [
            ("☐ NEXT Pending", "☑ FIXED Finished"),
            ("☐ Pending", "☑ Finished"),
            ("NEXT Pending", "FIXED Finished"),
        ] {
            run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
            fit_active_view(
                ScreenSize {
                    width: 100,
                    height: 30,
                },
                &mut nav.app,
                None,
                &mut stage,
            );
            nav.app.draw(&mut frame).unwrap();
            let tree = nav.app.tree_cache.as_ref().unwrap();
            assert!(strip_ansi(&tree.lines[1]).contains(pending));
            assert!(strip_ansi(&tree.lines[2]).contains(finished));
        }
    }

    #[test]
    fn heading_display_commands_restyle_the_shown_and_hidden_documents() {
        use super::{fit_active_view, run_heading_display_command, ScreenSize};
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let path = Path::new("shown.org");
        let shown = App::new("* TODO One\nBody\n", path, 80, 24);
        let mut hidden = App::new("** DONE Two\n", Path::new("hidden.org"), 80, 24);
        let mut nav = super::navigation::Navigation::new(shown, None, false, path.to_owned());
        let mut stage_rx = None;
        assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(
            strip_ansi(&nav.app.rows()[0]),
            crate::render::with_bullets("{1} TODO One")
        );

        run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
        assert_eq!(nav.app.echo_message.as_deref(), Some("Level numbers on"));
        // The next frame renders the shown view again, in place.
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert!(stage_rx.is_none(), "a same-size restyle renders in place");
        assert_eq!(
            strip_ansi(&nav.app.rows()[0]),
            crate::render::with_bullets("{1}₁ TODO One")
        );
        assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));

        for (shown, echo) in [
            ("{1}₁ ☐ TODO One", "Keyword markers: beside the keyword"),
            ("{1}₁ ☐ One", "Keyword markers: instead of the keyword"),
            ("{1}₁ TODO One", "Keyword markers: off"),
        ] {
            run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
            assert_eq!(nav.app.echo_message.as_deref(), Some(echo));
            assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
            assert_eq!(
                strip_ansi(&nav.app.rows()[0]),
                crate::render::with_bullets(shown)
            );
        }
        // A buried buffer restyles when it is fitted to a window again.
        assert_eq!(
            strip_ansi(&hidden.rows()[0]),
            crate::render::with_bullets("*{2} DONE Two")
        );
        super::buffer::Fit::fit(&mut hidden, 80, 24);
        assert_eq!(
            strip_ansi(&hidden.rows()[0]),
            crate::render::with_bullets("*{2}₂ DONE Two")
        );

        run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(
            strip_ansi(&nav.app.rows()[0]),
            crate::render::with_bullets("{1} TODO One")
        );
    }

    #[test]
    fn tree_ids_are_hidden_until_toggled_and_the_search_matches_shown_text() {
        use super::{fit_active_view, run_heading_display_command, ScreenSize, TreeSearch};
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\n";
        let path = Path::new("ids.org");
        let mut app = App::new(source, path, 80, 24);
        app.enter_tree();
        let shown = |app: &App| -> Vec<String> {
            app.tree_cache
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .map(|line| strip_ansi(line))
                .collect()
        };
        assert!(shown(&app)[0].ends_with("Root"), "{:?}", shown(&app));
        assert!(shown(&app)[1].ends_with("Child"));
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        let mut stage_rx = None;

        run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
        assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs on"));
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert!(nav.app.tree_only(), "the tree stays open");
        let rows = shown(&nav.app);
        assert!(rows[0].ends_with("Root  [org:root]"), "{rows:?}");
        assert!(rows[1].ends_with("Child  [org:child]"), "{rows:?}");
        assert!(
            nav.app.tree_cache.as_ref().unwrap().lines[0]
                .contains(crate::tui::faces::OUTLINE_ID.ansi),
            "IDs use the outline-id face"
        );

        run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
        assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs off"));
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert!(shown(&nav.app).iter().all(|row| !row.contains("org:")));

        // The tree search matches the rows as drawn: hidden IDs are not
        // searched, shown ones are.
        let matches = |app: &mut App| {
            app.set_tree_search(Some(TreeSearch {
                input_cursor: 0,
                query: "org:child".to_owned(),
                matches: Vec::new(),
                selected: 0,
                origin_cursor: 0,
                origin_top: 0,
                direction: 1,
            }));
            app.refresh_tree_search();
            app.tree_search().unwrap().matches.clone()
        };
        assert!(matches(&mut nav.app).is_empty());
        run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(matches(&mut nav.app), [1]);
    }

    #[test]
    fn hidden_views_fit_the_screen_when_they_return() {
        use super::{fit_active_view, FileLink, ScreenSize, SourceView};
        let screen = ScreenSize {
            width: 100,
            height: 40,
        };
        // An Org view that missed resizes while a source view was on top.
        let mut app = App::new("* One\nBody\n", Path::new("fit.org"), 100, 30);
        let mut stage_rx = None;
        assert!(fit_active_view(screen, &mut app, None, &mut stage_rx));
        assert_eq!((app.width, app.height), (100, 40));
        assert!(stage_rx.is_some());
        assert!(!fit_active_view(screen, &mut app, None, &mut stage_rx));

        // A source view laid out before the resize is refitted, and the Org
        // view behind it is left alone until it returns.
        let path = std::env::temp_dir()
            .join(format!("ov-fit-screen-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
        };
        let mut view = SourceView::open(&link, 100, 30).unwrap();
        let mut behind = App::new("* One\n", Path::new("behind.org"), 100, 30);
        let mut stage_rx = None;
        assert!(fit_active_view(
            screen,
            &mut behind,
            Some(&mut view),
            &mut stage_rx
        ));
        assert_eq!(view.panel_geometry().0, 100);
        assert_eq!(view.panel_geometry().1, 40);
        assert_eq!(behind.height, 30);
        assert!(stage_rx.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn every_confirmation_answer_has_its_log_event_and_echo() {
        use super::{confirmation_outcome, Answer, LinkEvent};
        let url = "https://example.com/x";
        assert_eq!(
            confirmation_outcome(url, Answer::Yes, Some(Ok(()))),
            (LinkEvent::Opened, format!("Opened {url}"))
        );
        let failed = std::io::Error::new(std::io::ErrorKind::NotFound, "no xdg-open");
        assert_eq!(
            confirmation_outcome(url, Answer::Yes, Some(Err(failed))),
            (
                LinkEvent::Failed("no xdg-open".to_owned()),
                "Browser open failed: no xdg-open".to_owned()
            )
        );
        assert_eq!(
            confirmation_outcome(url, Answer::No, None),
            (LinkEvent::Declined, "Browser link cancelled".to_owned())
        );
        assert_eq!(
            confirmation_outcome(url, Answer::TimedOut, None),
            (
                LinkEvent::TimedOut,
                "Browser link cancelled: no answer in 5 s".to_owned()
            )
        );
    }

    #[test]
    fn first_input_after_a_pause_skips_frame_pacing() {
        let now = Instant::now();
        let interval = frame_interval(100);
        let mut pace = super::InputPace::default();
        assert!(pace.input(now, interval));
        assert!(pace.input(now + interval, interval));
        assert!(!pace.input(now + interval * 2 - Duration::from_millis(1), interval));
    }

    #[test]
    fn folding_a_heading_far_above_the_viewport_waits_for_the_full_render() {
        let mut source = String::from("* Big\n");
        for line in 0..400 {
            source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
        }
        source.push_str("* After\nTail\n");
        assert!(source.len() > 64 * 1024);
        let path = Path::new("big.org");
        let mut app = App::new(&source, path, 80, 24);
        let row_of = |app: &App, line| {
            app.view
                .source_lines
                .iter()
                .position(|candidate| *candidate == Some(line))
                .unwrap()
        };
        // A heading inside the backward scan still gets the quick preview.
        app.set_point_row(row_of(&app, 100));
        app.top = app.cursor - 5;
        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        let preview = app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .unwrap();
        assert!(strip_ansi(&preview.lines[preview.cursor]).contains("Big"));

        // Past the scan, no preview is rendered on the UI thread; the
        // background render shows the fold with the heading selected.
        app.set_point_row(row_of(&app, 300));
        app.top = app.cursor - 5;
        let (show_drawers, folded, anchor) = app
            .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(anchor, Some(1));
        assert!(app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .is_none());
        app.select_line_for_stage(1);
        app.pending_view = Some((app.show_drawers, app.folded.clone()));
        app.show_drawers = show_drawers;
        app.folded = folded.clone();
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::mode::ORG_MODE,
            path,
            80,
            24,
            show_drawers,
            folded,
        ));
        let rows = plain_rows(&app);
        assert!(rows[app.cursor].contains("Big"), "{:?}", rows[app.cursor]);
        assert!(!rows.iter().any(|row| row.contains("Body line 300")));
        assert!(rows.iter().any(|row| row.contains("After")));
    }

    #[test]
    fn input_typed_while_the_first_file_opens_is_queued() {
        use super::{typeahead_input, TypeaheadInput};
        use crossterm::event::Event;
        let key = |ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        for ch in ['/', 'r', 'e', 'a', 'd', 'm'] {
            assert_eq!(typeahead_input(&key(ch)), TypeaheadInput::Queue);
        }
        assert_eq!(typeahead_input(&key('q')), TypeaheadInput::Quit);
        assert_eq!(
            typeahead_input(&Event::Resize(54, 30)),
            TypeaheadInput::Resize(54, 30)
        );
        let mouse = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(
            typeahead_input(&mouse(MouseEventKind::Down(MouseButton::Left))),
            TypeaheadInput::Queue
        );
        assert_eq!(
            typeahead_input(&mouse(MouseEventKind::Moved)),
            TypeaheadInput::Ignore
        );
        assert_eq!(typeahead_input(&Event::FocusGained), TypeaheadInput::Ignore);
    }

    #[test]
    fn a_start_up_duplicate_id_shows_in_the_echo_area_and_the_message_log() {
        let path = Path::new("/srv/notes/a.org");
        let app = App::from_document(
            &crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "* One\n", path),
            path,
            80,
            24,
        );
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        let mut messages = super::message_log::MessageLog::default();
        let duplicate = crate::paths::DuplicateId {
            summary: "Duplicate ID in 2 files; opened a.org".to_owned(),
            details: String::new(),
            id: "x".to_owned(),
            root: "/srv/notes".into(),
            chosen: path.to_owned(),
            others: vec!["/srv/notes/b.org".into()],
        };
        super::announce_duplicate_id(&mut nav, &mut messages, &duplicate);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("Duplicate ID in 2 files; opened a.org (M-x messages)")
        );
        assert!(messages
            .org_source()
            .contains("Duplicate Org ID \"x\" in 2 files"));
        // The event loop notes the echo text it shows; no INFO copy follows.
        messages.note_echo(
            nav.app.echo_message.as_deref().unwrap(),
            super::message_log::EchoKind::Logged,
        );
        assert_eq!(messages.entries().count(), 1);
    }

    /// `?`, `M-x describe-bindings` and `g l` switch the window to the
    /// generated buffer in the one step, through the buffer switch every
    /// open goes through: no picker or pending state stands between, and
    /// `q` returns to the buffer they were used from.
    #[test]
    fn generated_buffers_open_directly_and_q_returns() {
        let messages = super::message_log::MessageLog::default();
        let keymap = super::keymap::Keymap::document_defaults();
        for (path, source) in [
            ("/srv/notes/a.org", "* One\nBody.\n"),
            ("/srv/notes/a.md", "# One\n\nBody.\n"),
        ] {
            let path = Path::new(path);
            let app = App::new(source, path, 80, 24);
            let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
            for command in [
                super::keymap::Command::Help,
                super::keymap::Command::ShowLog,
            ] {
                let generated = Path::new(super::generated_path(command));
                let session = super::session_data(&messages, &keymap, nav.major_mode());
                nav.open_generated(generated, &session, 80, 24);
                assert_eq!(nav.current_path, generated, "{path:?}");
                assert!(nav.shows_generated());
                let Some(visit) = nav.bury_buffer(80, 24) else {
                    panic!("q has a buffer to return to");
                };
                assert!(matches!(visit, super::navigation::Visit::Shown));
                assert_eq!(nav.current_path, path);
            }
        }
    }

    /// Run this retained test executable in a private PTY, wait for the
    /// "Delivered while idle" heading, then quit with q. No keyboard input
    /// is needed for the scheduled provider deadline or shared publication.
    #[test]
    #[ignore = "interactive generic provider acceptance"]
    fn mode_provider_idle_harness() {
        use super::run;
        use crate::document::{Literals, OutlineDocument};
        use std::borrow::Cow;
        let path = Path::new("__c296_idle.org");
        let resource = crate::resource::ResourceData::new(b"* Waiting for update\n".to_vec(), None);
        let prepared = OutlineDocument::prepare_resource(
            &crate::mode::runtime::test_provider::MODE,
            resource.clone(),
            path,
            crate::document::Escapes::Dropped,
        )
        .unwrap();
        let text = "* Delivered while idle\nNo key was needed to publish this update.\n";
        let content = crate::mode::runtime::Content {
            resource,
            projection: crate::document::Projection {
                text: Cow::Owned(text.to_owned()),
                literals: Literals::default(),
                origins: Some(crate::document::origins::Origins::new(text, Vec::new()).unwrap()),
            },
            diagnostics: Default::default(),
        };
        crate::mode::runtime::test_provider::fixture(path)
            .schedule(Duration::from_millis(800), content);
        run(&prepared, path, None, false, None, &[]).unwrap();
    }

    #[test]
    fn explicit_origin_gaps_keep_buffer_history_but_reject_physical_resolution() {
        use super::file_location;
        use crate::document::{Literals, OutlineDocument};
        use crate::tui::buffer::LandOnMark;
        use std::{borrow::Cow, io};
        let path = Path::new("origin-gap.org");
        let resource = crate::resource::ResourceData::new(b"* Host\nraw host\n".to_vec(), None);
        let text = "* Generated\n[[file:relative.org][Relative]]\n";
        let content = crate::mode::runtime::Content {
            resource,
            projection: crate::document::Projection {
                text: Cow::Owned(text.to_owned()),
                literals: Literals::default(),
                origins: Some(crate::document::origins::Origins::new(text, Vec::new()).unwrap()),
            },
            diagnostics: Default::default(),
        };
        let document =
            OutlineDocument::from_content(&crate::mode::ORG_MODE, &content, path).unwrap();
        let mut app = App::from_document(&document, path, 100, 30);
        app.select_line_for_stage(2);
        let saved = file_location(&app, None, path, None);
        assert!(app.source_origin(app.cursor).is_none());
        assert_eq!(
            app.follow_link("file:relative.org").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!super::link_needs_source_base("file:~/absolute.org"));
        assert!(!super::link_needs_source_base(
            "file-rev:abc1234:/absolute.org"
        ));
        assert!(!super::link_needs_source_base("mailto:user@example.com"));
        assert!(super::link_needs_source_base("id:target"));
        app.set_point_row(0);
        app.restore_on_mark(&saved);
        assert_eq!(app.current_mark().unwrap(), saved.mark);
        assert!(app.source_origin(app.cursor).is_none());
    }

    #[test]
    fn copied_unicode_editor_position_accepts_the_unterminated_final_line_end() {
        let mut app = App::new("* Heading\nαβ", Path::new("unicode-end.org"), 100, 30);
        app.select_line_for_stage(2);
        app.point = Some(
            app.buffer
                .document
                .position(app.buffer.document.len(), crate::document::Affinity::After)
                .unwrap(),
        );
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 3));
        assert!(app
            .buffer
            .document
            .origins()
            .resolve(app.buffer.document.len())
            .is_none());
    }

    /// What typing an isearch query costs per key on a large document: each
    /// key's `edit_search` and the frame after it, and the pieces of a key.
    /// `OV_ISEARCH_FILE=FILE [OV_ISEARCH_QUERY=heading] [OV_ISEARCH_OVERVIEW=1] cargo test --release
    /// isearch_keystroke_harness -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual isearch benchmark"]
    fn isearch_keystroke_harness() {
        let path = std::env::var_os("OV_ISEARCH_FILE").expect("OV_ISEARCH_FILE names an Org file");
        let query = std::env::var("OV_ISEARCH_QUERY").unwrap_or_else(|_| "heading 2999".to_owned());
        let text = std::fs::read_to_string(&path).unwrap();
        let mut app = App::new(&text, Path::new(&path), 100, 30);
        let mut canvas = Canvas::new(100, 30);
        app.draw(&mut canvas).unwrap();
        if std::env::var_os("OV_ISEARCH_OVERVIEW").is_some() {
            // `S-TAB`: every heading folded, as `#+STARTUP: overview` opens.
            let (folded, _) = app.global_cycle_folds().unwrap();
            app.apply_folds(folded, FoldLanding::Heading);
            app.draw(&mut canvas).unwrap();
        }
        app.start_search(1);
        let typed = std::time::Instant::now();
        for (index, character) in query.chars().enumerate() {
            let typed_at = std::time::Instant::now();
            app.edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
            let edit = typed_at.elapsed();
            let drawn_at = std::time::Instant::now();
            canvas.begin_frame(100, 30);
            app.draw(&mut canvas).unwrap();
            let draw = drawn_at.elapsed();
            let text = &query[..index + 1];
            let (matches, scan) = {
                let started = std::time::Instant::now();
                let matches = app.matches(text);
                (matches.len(), started.elapsed())
            };
            let reveal = {
                let started = std::time::Instant::now();
                let folds = app.folded.clone();
                app.reveal_line_matches(text);
                app.folded = folds;
                started.elapsed()
            };
            eprintln!(
                "key {index} {character:?}: edit={edit:?} draw={draw:?} matches()={scan:?} ({matches} rows) reveal={reveal:?} staged={}",
                app.stage_start.is_some()
            );
        }
        eprintln!("bytes={} total={:?}", text.len(), typed.elapsed());
    }

    /// What a relayout costs (a fold, resize or theme change lays the
    /// window out again: the render, the rows search reads and the link
    /// hits): opens the document once, then lays it out `OV_RELAYOUT_REPS`
    /// times. Two runs at N and 2N repetitions difference out the open.
    /// `OV_RELAYOUT_FILE=FILE [OV_RELAYOUT_COLS=100] [OV_RELAYOUT_REPS=4]
    /// cargo test --release relayout_harness -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual relayout benchmark"]
    fn relayout_harness() {
        let path = std::env::var_os("OV_RELAYOUT_FILE").expect("OV_RELAYOUT_FILE names a file");
        let number = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        let width = number("OV_RELAYOUT_COLS", 100);
        let reps = number("OV_RELAYOUT_REPS", 4);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut app = App::new(&text, Path::new(&path), width, 30);
        let started = std::time::Instant::now();
        for _ in 0..reps {
            app.reflow(width, 30);
        }
        eprintln!(
            "file={} bytes={} cols={width} reps={reps} rows={} links={} total={:?}",
            path.to_string_lossy(),
            text.len(),
            app.view.source_lines.len(),
            app.link_hits().len(),
            started.elapsed()
        );
    }

    #[test]
    fn native_document_panel_uses_presented_rows_and_closed_state_guard() {
        use super::window::{FrameId, MouseTarget, WindowId};
        let source = (0..40)
            .map(|i| format!("* Heading {i}\nneedle body {i}\n"))
            .collect::<String>();
        let event = |kind, row| MouseEvent {
            kind,
            row: row as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        };
        for mode in [SearchMode::Headings, SearchMode::Lines] {
            for (old, current) in [(12, 30), (30, 12)] {
                let mut app = App::new(&source, Path::new("native-panel.org"), 100, old);
                if mode == SearchMode::Headings {
                    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
                } else {
                    app.start_search(1);
                    for ch in "needle".chars() {
                        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                    }
                }
                super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                assert!(app.frame_layout().frame_panel().candidates.height > 0);
                app.reflow(100, current);
                let layout = app.frame_layout();
                let candidates = layout.frame_panel().candidates;
                for offset in [0, candidates.height - 1] {
                    super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                    let first = first_visible_match(
                        super::SearchSelection::match_count(app.search().unwrap()),
                        super::SearchSelection::selected_index(app.search().unwrap()),
                        candidates.height,
                    );
                    app.mouse_in(
                        event(
                            MouseEventKind::Down(MouseButton::Left),
                            candidates.y + offset,
                        ),
                        layout,
                        MouseTarget::Frame(layout.frame),
                    );
                    assert_eq!(
                        super::SearchSelection::selected_index(app.search().unwrap()),
                        first + offset,
                        "{mode:?} {old}->{current}"
                    );
                }
                for row in [
                    layout.frame_panel().prompt.y,
                    candidates.y + candidates.height,
                    layout.echo.y,
                ] {
                    super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                    let before = (app.cursor, app.top);
                    app.mouse_in(
                        event(MouseEventKind::Down(MouseButton::Left), row),
                        layout,
                        MouseTarget::Frame(layout.frame),
                    );
                    assert_eq!(
                        super::SearchSelection::selected_index(app.search().unwrap()),
                        20
                    );
                    assert_eq!((app.cursor, app.top), before);
                }
                super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                app.mouse_in(
                    event(MouseEventKind::ScrollDown, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    super::SearchSelection::selected_index(app.search().unwrap()),
                    21
                );
                super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                app.mouse_in(
                    event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                    layout,
                    MouseTarget::Window(layout.window),
                );
                assert_eq!(
                    super::SearchSelection::selected_index(app.search().unwrap()),
                    20
                );
                let mut canvas = Canvas::new(100, 30);
                app.draw_in(&mut canvas, layout).unwrap();
                let search = app.search().unwrap();
                let first = first_visible_match(
                    super::SearchSelection::match_count(search),
                    super::SearchSelection::selected_index(search),
                    candidates.height,
                );
                let item = if mode == SearchMode::Lines {
                    search.occurrences.at(first).unwrap().row
                } else {
                    search.matches[first]
                };
                let expected = if mode == SearchMode::Headings {
                    app.outline[item].segments.last().unwrap().1.clone()
                } else {
                    app.view.plain_row(item).trim().to_owned()
                };
                assert!(canvas
                    .row_text(layout.panel.candidates.y)
                    .contains(&expected));
                app.echo_message = None;
                app.hovered_link = None;
                assert!(
                    !app.mouse_in(
                        event(MouseEventKind::Moved, candidates.y),
                        layout,
                        MouseTarget::Frame(layout.frame)
                    ),
                    "unchanged panel hover does not request a frame"
                );
                app.hovered_link = Some((0, 1, 3));
                app.echo_message = Some(super::Echo::transient("hover target".into()));
                assert!(app.mouse_in(
                    event(MouseEventKind::Moved, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame)
                ));
                assert!(app.hovered_link.is_none());
                assert!(app.echo_message.is_none());
                app.echo_message = Some("persistent notice".to_owned().into());
                assert!(!app.mouse_in(
                    event(MouseEventKind::Moved, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame)
                ));
                assert_eq!(app.echo_message.as_deref(), Some("persistent notice"));
                app.set_search(None);
                let before = (app.cursor, app.top, app.echo_message.clone());
                app.mouse_in(
                    event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!((app.cursor, app.top, app.echo_message.clone()), before);
                app.top = 0;
                app.mouse_in(
                    event(MouseEventKind::ScrollDown, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(app.top, 1, "closed native state retains ordinary wheel");
                // Identity mismatch never grants another frame's candidate allocation.
                assert!(!layout.panel_input(MouseTarget::Frame(FrameId(99))));
                assert!(!layout.panel_input(MouseTarget::Window(WindowId::FIRST)));
            }
        }
        let mut app = App::new(&source, Path::new("native-wheel.org"), 100, 12);
        let layout = app.frame_layout();
        app.mouse_in(
            event(MouseEventKind::ScrollDown, layout.echo.y),
            layout,
            MouseTarget::Frame(layout.frame),
        );
        assert_eq!(app.top, 1, "ordinary document wheel remains unbounded");
    }

    #[test]
    fn native_document_zero_panel_never_selects_or_body_clicks() {
        let source = (0..30)
            .map(|i| format!("* Heading {i}\nneedle {i}\n"))
            .collect::<String>();
        let mut app = App::new(&source, Path::new("zero-native.org"), 100, 30);
        app.start_search(1);
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let mut layout = app.frame_layout();
        layout.panel.candidates.height = 0;
        for empty in [false, true] {
            if empty {
                app.search_mut().unwrap().matches.clear();
            }
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::ScrollDown,
            ] {
                let before = (app.cursor, app.top, app.search().unwrap().selected);
                app.mouse_in(
                    MouseEvent {
                        kind,
                        row: layout.frame_panel().candidates.y as u16,
                        column: 3,
                        modifiers: KeyModifiers::NONE,
                    },
                    layout,
                    super::window::MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    (app.cursor, app.top, app.search().unwrap().selected),
                    before
                );
            }
        }
    }

    #[test]
    fn native_document_mark_fallback_keeps_native_selection_and_wheel_policy() {
        use super::{
            mark_picker::{Action, MarkPicker, Ring},
            navigation::Navigation,
            window::{BodyMinimum, LayoutRequest, MouseTarget, PanelSpace, ResponsivePolicy},
            ScreenSize,
        };
        let source = (0..40)
            .map(|i| format!("* Heading {i}\nneedle {i}\n"))
            .collect::<String>();
        let screen = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut app = App::new(&source, Path::new("native-marks.org"), 100, 30);
        app.start_search(1);
        for ch in "needle".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.search_mut().unwrap().selected = 20;
        let mut nav = Navigation::new(app, None, false, Path::new("native-marks.org").to_owned());
        let document = crate::document::OutlineDocument::org(&source);
        let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
        picker.matches.clear();
        let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
            screen,
            PanelSpace::exact(true, 12),
            BodyMinimum(1),
            false,
        ));
        for (row, target, scrolls) in [
            (
                layout.frame_panel().prompt.y,
                MouseTarget::Frame(layout.frame),
                false,
            ),
            (
                layout.frame_panel().candidates.y,
                MouseTarget::Frame(layout.frame),
                false,
            ),
            (
                layout
                    .mouse_body(MouseTarget::Window(layout.window))
                    .unwrap()
                    .y,
                MouseTarget::Window(layout.window),
                true,
            ),
        ] {
            nav.app.top = 0;
            let input = crossterm::event::Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: row as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            });
            picker = match picker.handle_in(input, &mut nav, screen, layout, Some(target)) {
                Action::Keep(picker) => picker,
                _ => panic!("wheel keeps picker"),
            };
            assert_eq!(nav.app.search().unwrap().selected, 20);
            assert_eq!(nav.app.top, usize::from(scrolls));
        }
        nav.app.set_search(None);
        nav.app.top = 0;
        picker.handle_in(
            crossterm::event::Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            &mut nav,
            screen,
            layout,
            Some(MouseTarget::Frame(layout.frame)),
        );
        assert_eq!(
            nav.app.top, 1,
            "ordinary Mark fallback wheel stays unbounded"
        );
        nav.app.enter_tree();
        let before = nav.app.tree_cache.as_ref().unwrap().top;
        nav.app.picker_wheel(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            },
            layout,
            MouseTarget::Frame(layout.frame),
        );
        assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, before + 1);
        nav.app
            .key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "Heading".chars() {
            nav.app
                .key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert!(nav.app.tree_search().is_some());
        nav.app.tree_cache.as_mut().unwrap().top = 0;
        let selected = nav.app.tree_search().unwrap().selected;
        nav.app.mouse_in(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            },
            layout,
            MouseTarget::Frame(layout.frame),
        );
        assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, 1);
        assert_eq!(
            nav.app.tree_search().unwrap().selected,
            selected,
            "document tree wheel retains its scroll policy"
        );
    }
}
