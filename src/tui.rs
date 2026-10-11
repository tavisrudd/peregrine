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

impl App {
    fn preview_link_fact(&self, hit: &crate::render::RowLink) -> Option<buffer::PreviewLink<'_>> {
        Some(buffer::PreviewLink {
            target: self.source.get(hit.drawn.target.0..hit.drawn.target.1)?,
            anchor: hit.drawn.anchor,
            minimum_columns: hit.end.saturating_add(1),
            prepared_offset: self.source_byte_base.checked_add(hit.drawn.target.0)?,
        })
    }
}

impl buffer::LineLinks for App {
    fn supports_link_preview(&self) -> bool {
        self.entries.is_none() && self.buffer.document.mode().document().is_some()
    }
    fn preview_link(&self, hover: bool) -> Option<buffer::PreviewLink<'_>> {
        if hover {
            if let Some(fact) = self.hovered_preview_link() {
                return Some(fact);
            }
        }
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        let hit = self
            .point_link_span()
            .or_else(|| self.view.links_on(self.cursor).first())?;
        self.preview_link_fact(hit)
    }
    fn hovered_preview_link(&self) -> Option<buffer::PreviewLink<'_>> {
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        let (row, start, end) = self.hovered_link?;
        let hit = self
            .view
            .links_on(row)
            .iter()
            .find(|hit| hit.start == start && hit.end == end)?;
        self.preview_link_fact(hit)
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
    fn point_motion_started(&mut self) {
        self.cursor_visibility.explicit_motion();
    }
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
    fn minibuffer_notice(&self) -> Option<window::MinibufferNotice<'_>> {
        self.entries
            .as_ref()
            .and_then(entry_view::EntryWindow::minibuffer_notice)
    }
    fn minibuffer_prompt(&self) -> Option<window::MinibufferPrompt<'_>> {
        self.entries
            .as_ref()
            .and_then(entry_view::EntryWindow::minibuffer_prompt)
    }
}

impl window::WindowPaint for App {
    fn stage_auxiliary_paint(
        &mut self,
        owner: buffer_store::BufferId,
        layout: window::FrameLayout,
    ) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.stage_paint(owner, layout);
        }
    }
    fn commit_auxiliary_paint(&mut self, serial: Option<u64>) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.commit_paint(serial);
        }
    }
    fn auxiliary_scroll(
        &mut self,
        owner: buffer_store::BufferId,
        command: keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<()> {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.scroll(owner, command, row, column, serial)?;
        }
        Ok(())
    }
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
        let column = region
            .and_then(|region| region.content_offset(mouse.column as usize, mouse.row as usize))
            .map(|(column, _)| column);
        let hit = if let Some(column) = column {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && self.header.embedded_at(column)
            {
                return (false, false);
            }
            self.header.hit(column)
        } else {
            None
        };
        match mouse.kind {
            MouseEventKind::Moved => {
                let had_hover = self.header.has_hover();
                let changed = self.header.set_pointer_hover(column);
                let left = had_hover && !self.header.has_hover();
                if left {
                    // The breadcrumb path shown on hover leaves with the pointer.
                    self.echo_message = None;
                }
                if let Some(link) = self.header.hovered_link(&self.buffer.document.revision()) {
                    if changed {
                        self.echo_message = Some(Echo::transient(link.target.clone()));
                    }
                    (true, changed)
                } else if let Some(offset) = hit {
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
        self.heading_at_row(self.cursor)
    }

    fn heading_at_row(&self, row: usize) -> Option<&HeadingRow> {
        self.view.headings.get(
            self.view
                .headings
                .partition_point(|heading| heading.row <= row)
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
        // Reflow may leave the cached row at the narrowing's exclusive
        // end. Resolve the landing from its last included row instead.
        let (start, end) = self.content_range();
        if start >= end {
            return None;
        }
        let row = self.cursor.clamp(start, end - 1);
        let offset = self.heading_at_row(row)?.offset;
        let heading = self
            .outline
            .binary_search_by_key(&offset, |item| item.offset)
            .ok()?;
        let range = self.narrowed_source_range();
        let mut landing = heading;
        let mut next = self.outline[heading].parent;
        while let Some(index) = next {
            if !range.contains(&self.outline[index].offset) {
                break;
            }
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
        self.hover_pointer = Some(mouse);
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
        self.hovered_link.is_some() || self.header.has_hover()
    }

    fn header_link_hit_at_in(
        &self,
        mouse: MouseEvent,
        header: Option<window::InputRegion>,
    ) -> Option<LinkHit> {
        let (column, row) = header?.content_offset(mouse.column as usize, mouse.row as usize)?;
        if row != 0 {
            return None;
        }
        let hit = self
            .header
            .link_hit(column, &self.buffer.document.revision())?;
        Some(LinkHit {
            row: 0,
            start: column,
            end: column + 1,
            target: hit.target.clone(),
            prepared_offset: Some(hit.offset),
        })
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

    fn entry_links(&self, entry: usize) -> Option<header_line::HeaderLinks> {
        self.outline[entry].header_links.clone()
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
    let state = app.document.card_metadata().and_then(|card| card.state);
    let available = max_width.saturating_sub(label_width(LABEL));
    let prefix_width = state.map_or(0, |state| label_width(state).saturating_add(1));
    let title = shorten_label(&title, available.saturating_sub(prefix_width));
    let label_face = faces::ORG_DOCUMENT_INFO_KEYWORD;
    let title_face = faces::ORG_DOCUMENT_TITLE;
    if let Some(state) = state.filter(|_| available > 0) {
        let face = crate::render::ParagraphLayout::for_mode(app.major_mode).keyword_face(state);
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
    /// The character offset in the line where the needle to pulse starts,
    /// when known; otherwise its first occurrence.
    at: Option<usize>,
    started: Instant,
    frame: u8,
}

impl LinkPulse {
    fn new(line: usize, needle: String) -> Self {
        Self {
            line,
            needle,
            max_columns: None,
            at: None,
            started: Instant::now(),
            frame: 0,
        }
    }

    /// The pulse with its needle at character offset `at` of the line.
    fn at(mut self, at: Option<usize>) -> Self {
        self.at = at;
        self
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
    /// The 1-based character column on `line` to land on, such as a
    /// definition's name; `search` then names the text there to pulse.
    column: Option<usize>,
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
        column: None,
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
    navigation: &'a std::sync::Arc<crate::resource::NavigationContext>,
) -> crate::mode::SessionData<'a> {
    crate::mode::SessionData {
        navigation: Some(navigation),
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
                    column: None,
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
/// Opens a classified file link. `note` is said in the echo area once
/// point has landed: at once when the link moves point in the window's own
/// view, or when its open job does; a failure drops it.
fn open_classified_file_link(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    file: FileLink,
    screen: ScreenSize,
    note: Option<String>,
) -> Option<OpenJob> {
    let followed = if mode_for(&file.path).document().is_some() {
        Ok(nav.follow_document_link(&file, screen.width, screen.height))
    } else {
        nav.follow_source_link(file, screen.width, screen.height)
    };
    match followed {
        Ok(Follow::Shown) => {
            if let Some(note) = note {
                nav.echo(note);
            }
            None
        }
        Ok(Follow::Open(job)) => {
            if let Some(view) = &mut nav.source_view {
                view.clear_echo_message();
            }
            nav.app.echo_message = None;
            Some(job.with_note(note))
        }
        Err(error) => {
            report_link_failure(nav, messages, &error);
            None
        }
    }
}

/// Acts on a classified link destination; a file link says `note` once
/// point has landed, as [`open_classified_file_link`].
fn finish_link_destination(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    destination: navigation::LinkDestination,
    screen: ScreenSize,
    note: Option<String>,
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
            open_classified_file_link(nav, messages, link, screen, note)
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
                column: None,
            },
            screen,
            None,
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
        let client = crate::frontend::active();
        if let Some(uri) = crate::frontend::link_resolution_uri(
            client.as_deref(),
            &link,
            origin
                .as_ref()
                .map(|origin| origin.source.resource.as_ref()),
            &nav.current_path,
        ) {
            messages.push_link(&link, LinkEvent::Follow);
            return Some(nav.resolve_resource(uri, Some(link), None, None, None, screen.width));
        }
    }
    let origin_path = origin.as_ref().map_or_else(
        || nav.current_path.clone(),
        |origin| origin.source.path.clone(),
    );
    let full_source = nav.document(startup);
    let member_source = origin
        .as_ref()
        .filter(|origin| origin.source.path != nav.current_path)
        .and_then(|origin| origin.source.resource.text().ok());
    // Originless nonempty file paths cannot prove same-file identity. Avoid
    // probing a synthetic path while resolving genuinely local selectors.
    let local = if external
        || origin.is_none()
            && (link.starts_with("file:") || link.starts_with("file-rev:"))
            && !empty_file_link_path(&link)
    {
        Ok(None)
    } else {
        internal_link(member_source.unwrap_or(full_source), &origin_path, &link)
    };
    // A successful same-snapshot target needs no physical source position.
    // Unresolved and relative external targets retain their source-base gate.
    if origin.is_none()
        && link_needs_source_base(&link)
        && !matches!(&local, Ok(Some(InternalLink::Here(_))))
    {
        nav.app.echo_message = Some("This link has no source file position".to_owned().into());
        return None;
    }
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
    let job = match local {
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

/// Follow an `M-.` result for `name`: open its file at its line, with point
/// on the name's column when the backend knows it, which the landing pulse
/// then covers.
fn follow_xref(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    result: &crate::xref::Location,
    name: &str,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let file = FileLink {
        path: result.path.clone(),
        revision: None,
        line: Some(result.line),
        search: Some(name.to_owned()),
        column: result.column,
    };
    open_file_link(nav, messages, file, screen)
}

/// Follows an `M-.` result for `name` and records the open's status,
/// returning the open job to wait on. `note` shows in the echo area once
/// point has landed.
fn open_xref_result(
    runtime: &mut frame_state::SessionRuntime,
    result: &crate::xref::Location,
    name: &str,
    note: Option<String>,
) -> Option<OpenJob> {
    let job = follow_xref(
        &mut runtime.navigation,
        &mut runtime.messages,
        result,
        name,
        runtime.frame.display.requested,
    )?;
    runtime.messages.push(job.opening_status());
    runtime.frame.echo.notice = None;
    Some(job.with_note(note))
}

/// Acts on a finished `M-.` search that has not shown anything: follows a
/// single result, opens the picker for several, and only echoes otherwise.
fn settle_xref_search(
    runtime: &mut frame_state::SessionRuntime,
    pending_open: &mut Option<OpenJob>,
    picker: XrefPicker,
) {
    match picker.settled() {
        xref::Settled::Jump(result) => {
            if let Some(job) =
                open_xref_result(runtime, &result, picker.query(), picker.jump_note())
            {
                *pending_open = Some(job);
            }
        }
        xref::Settled::Choose => show_xref_picker(runtime, picker),
        xref::Settled::Message(message) => {
            if let Some(message) = message {
                runtime.navigation.echo(message);
            }
        }
    }
}

/// Says why an `M-.` jump landed where it did, such as on the only mention
/// of a name with no definition. The opened file replaces the window's view,
/// so the note goes to the frame's echo area for a few seconds.
fn show_xref_jump_note(runtime: &mut frame_state::SessionRuntime, note: String) {
    runtime.frame.echo.notice = Some((note, Some(Instant::now() + Duration::from_secs(5))));
}

/// Whether `input` means the user moved on from a pending `M-.` search: a
/// key press, a click or the wheel, not pointer motion.
fn cancels_pending_search(input: &Event) -> bool {
    match input {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(mouse) => !matches!(
            mouse.kind,
            MouseEventKind::Moved | MouseEventKind::Up(_) | MouseEventKind::Drag(_)
        ),
        _ => false,
    }
}

/// Installs the `M-.` picker below the window, previewing its selection.
fn show_xref_picker(runtime: &mut frame_state::SessionRuntime, mut picker: XrefPicker) {
    picker.show_selection(
        &mut runtime.navigation,
        runtime.frame.display.requested.height,
    );
    runtime.frame.input.overlay = Overlay::Xref(Box::new(picker));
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
    let launch = launch.with_pick_options(&options);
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
                    &runtime.navigation_defaults,
                );
                picker.show_selection(
                    &mut runtime.navigation,
                    &session,
                    runtime.frame.display.requested.height,
                );
                runtime.frame.input.overlay = Overlay::FilePicker(picker);
            } else {
                pick_invocation::clear_descent(&mut runtime.navigation);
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
    let navigation_defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: entry_launch
            .as_ref()
            .map_or_else(std::env::current_dir, |launch| {
                Ok(launch.invocation_directory.clone())
            })?,
        project_root: None,
    });
    let mut runtime = frame_state::SessionRuntime {
        navigation_defaults,
        navigation: nav,
        frontend: crate::frontend::active().map(frontend::Service::new),
        messages,
        file_monitor,
        frame: frame_state::FrameRuntime {
            selection: input_frame,
            input: frame_state::FrameInput {
                overlay,
                xref_pending: None,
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
                runtime.frame.input.deferred_command =
                    Some(runtime.navigation.primary.pick_invocation.as_mut().map_or(
                        ViewCommand::MenuAccept,
                        pick_invocation::Invocation::pending_command,
                    ));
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
            && runtime.navigation.stage_wait.is_some_and(|command| {
                command.is_window_command() || cursor_dispatch::is_cursor_command(command)
            })
        {
            // A window or cursor command waited for the stage; run it by name
            // through the keys.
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
                                &runtime.navigation_defaults,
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
            &runtime.navigation_defaults,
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
                    // A picker's preview highlights its search in the window.
                    runtime.frame.display.canvas.source_search = runtime
                        .frame
                        .input
                        .overlay
                        .preview_mut()
                        .and_then(|preview| preview.window_highlights());
                    let drawn = if let Some(view) = runtime.navigation.source_view.as_mut() {
                        view.draw_in(&mut runtime.frame.display.canvas, layout, Instant::now())
                    } else {
                        runtime
                            .navigation
                            .app
                            .draw_in(&mut runtime.frame.display.canvas, layout)
                    };
                    runtime.frame.display.canvas.source_search = None;
                    drawn?;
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
                    Overlay::Xref(picker) => picker.echo().or(picker.preview.error.as_deref()),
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
                let prompt_echo = which_key
                    .as_deref()
                    .or(echo_visible.then_some(runtime.frame.echo.line.as_str()));
                let prompt_notice = prompt_echo.map_or_else(
                    || runtime.navigation.window().minibuffer_notice(),
                    |echo| Some(window::MinibufferNotice::echo(echo)),
                );
                if let Some(prompt) = prompt {
                    frame_state::draw_minibuffer_prompt(
                        &mut runtime.frame.display.canvas,
                        layout.echo,
                        prompt,
                        prompt_notice,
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
                    if let Some(owner) = runtime
                        .navigation
                        .displayed_identity
                        .as_ref()
                        .and_then(|identity| identity.runtime())
                        .map(|runtime| runtime.buffer)
                    {
                        runtime
                            .navigation
                            .window_mut()
                            .stage_auxiliary_paint(owner, layout);
                    }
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
                runtime
                    .navigation
                    .window_mut()
                    .commit_auxiliary_paint(serial);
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
            // A visible preview still loading must reach result collection
            // before a header hold or pulse deadline can put the loop to sleep.
            let companion_waiting = runtime.navigation.source_view.is_none()
                && runtime.navigation.app.link_preview_waiting();
            if let Some(due) = pulse_due.filter(|_| !companion_waiting) {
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
                    let note = job.note().map(str::to_owned);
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
                                note,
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
                            let mut failed = false;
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
                                    failed = true;
                                    None
                                }
                            };
                            if let Some(job) = &pending_source_open {
                                runtime.messages.push(job.opening_status());
                            }
                            runtime.frame.echo.notice = None;
                            // The note waits for a chained open to land and
                            // is dropped with a failure.
                            match (note, pending_source_open.take()) {
                                (note, Some(job)) => {
                                    pending_source_open = Some(job.with_note(note))
                                }
                                (Some(note), None) if !failed => {
                                    show_xref_jump_note(&mut runtime, note);
                                }
                                _ => {}
                            }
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
                        &runtime.navigation_defaults,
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
            if let Some(picker) = &mut runtime.frame.input.xref_pending {
                // A pending search changes nothing on screen until it ends:
                // one result is followed, several open the picker, none or
                // an error leave only a message.
                if picker.poll() {
                    let picker = runtime
                        .frame
                        .input
                        .xref_pending
                        .take()
                        .expect("pending search was just polled");
                    settle_xref_search(&mut runtime, &mut pending_source_open, picker);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                if !deadline_frame && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if let Overlay::Xref(picker) = &mut runtime.frame.input.overlay {
                if picker.poll() {
                    let unique = picker.unique_result();
                    if unique.is_some() {
                        picker.close(&mut runtime.navigation);
                    } else {
                        picker.show_selection(
                            &mut runtime.navigation,
                            runtime.frame.display.requested.height,
                        );
                    }
                    if let Some(candidate) = unique {
                        // A unique result is followed at once, like a link.
                        let name = picker.query().to_owned();
                        let note = picker.jump_note();
                        runtime.frame.input.overlay = Overlay::None;
                        if let Some(job) = open_xref_result(&mut runtime, &candidate, &name, note) {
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
        // Preview workers publish through their channel without a terminal wake.
        // Poll ready content before notice fade timers can hold up publication.
        if runtime.navigation.source_view.is_none()
            && runtime.navigation.app.link_preview_waiting()
            && early_event.is_none()
            && runtime.frame.input.deferred_event.is_none()
            && !key_input::poll(Duration::from_millis(1))?
        {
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
        if runtime.frame.input.xref_pending.is_some() && cancels_pending_search(&input) {
            // The user moved on: drop the search (cancelling its jobs) and
            // handle the input as usual.
            runtime.frame.input.xref_pending = None;
        }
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
            if runtime.auxiliary_input(mouse)? {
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
                if mouse.kind == MouseEventKind::Moved {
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
                        runtime.navigation.card_metadata().is_some(),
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
                        if command == ViewCommand::PickerAccept
                            || command == ViewCommand::MenuAccept
                                && runtime
                                    .navigation
                                    .primary
                                    .pick_invocation
                                    .as_ref()
                                    .is_some_and(|invocation| {
                                        runtime.navigation.app.entries.as_ref().is_some_and(
                                            |entries| invocation.handles_enter(entries),
                                        )
                                    })
                        {
                            if let Some(outcome) = pick_invocation::request(
                                &mut runtime.navigation,
                                command == ViewCommand::PickerAccept,
                            ) {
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
                                if enter_directory {
                                    pick_invocation::note_directory_enter(
                                        &mut runtime.navigation,
                                        &root,
                                    );
                                } else {
                                    pick_invocation::clear_descent(&mut runtime.navigation);
                                }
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
                                pick_invocation::clear_descent(&mut runtime.navigation);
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
                    KeyResolution::Command(
                        command @ (ViewCommand::FindDefinition | ViewCommand::FindReferences),
                    ) => {
                        if let Some(view) = &runtime.navigation.source_view {
                            let search = if command == ViewCommand::FindReferences {
                                crate::xref::Search::References
                            } else {
                                crate::xref::Search::Definitions
                            };
                            let picker = XrefPicker::new(view, runtime.navigation.key(), search);
                            // Nothing shows until the search ends; the picker
                            // only when there is a choice to make.
                            if picker.waiting() {
                                runtime.frame.input.xref_pending = Some(picker);
                            } else {
                                settle_xref_search(&mut runtime, &mut pending_source_open, picker);
                            }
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
                            &runtime.navigation_defaults,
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
                                        &runtime.navigation_defaults,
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
                            &runtime.navigation_defaults,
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
                picker.resize(
                    &mut runtime.navigation,
                    runtime.frame.display.requested.width,
                    runtime.frame.display.requested.height,
                );
            }
            match picker.handle(input, runtime.frame.display.presented) {
                XrefAction::Keep => {
                    picker.show_selection(
                        &mut runtime.navigation,
                        runtime.frame.display.requested.height,
                    );
                    runtime.frame.input.overlay = Overlay::Xref(picker);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                XrefAction::Cancel => {
                    picker.close(&mut runtime.navigation);
                    runtime.frame.display.redraw = true;
                    continue;
                }
                XrefAction::Open(candidate) => {
                    runtime.navigation.clear_echo();
                    picker.close(&mut runtime.navigation);
                    if let Some(job) =
                        open_xref_result(&mut runtime, &candidate, picker.query(), None)
                    {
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
            let pointer_moved = pointer_point.as_ref().is_some_and(|point| {
                cursor_dispatch::point_changes_cell(
                    runtime.navigation.source_view.as_ref().unwrap(),
                    &runtime.frame.display.canvas.positions,
                    point,
                )
            });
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
                        cursor_dispatch::install_stop(view, point, pointer_moved);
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
                        &runtime.navigation_defaults,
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
                &runtime.navigation_defaults,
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
                let pointer_moved = mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && pointer_point.as_ref().is_some_and(|point| {
                        cursor_dispatch::point_changes_cell(
                            &runtime.navigation.app,
                            &runtime.frame.display.canvas.positions,
                            point,
                        )
                    });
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
                        .header_link_hit_at_in(
                            mouse,
                            runtime.frame.display.presented.header_input(target),
                        )
                        .or_else(|| {
                            runtime.navigation.app.link_hit_at_in(
                                mouse,
                                runtime.frame.display.presented.body_input(target),
                            )
                        })
                    {
                        if runtime
                            .frame
                            .input
                            .keymap
                            .mouse_command(keymap::PointerArea::DocumentLink, mouse)
                            != Some(ViewCommand::MouseFollowLink)
                        {
                            continue;
                        }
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
                        cursor_dispatch::install_stop(
                            &mut runtime.navigation.app,
                            point,
                            pointer_moved,
                        );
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
        column: None,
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
mod tests;
