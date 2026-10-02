//! Read-only outline browser over the same renderer used by fzf previews.

use crate::document::OutlineDocument;
use crate::folds::{CycleEntry, Fold, Folds, GlobalCycle};
use crate::mode::{mode_for, Element, MajorMode};
use crate::org_scan::list_item_indent;
use crate::paths::{display_home_path, display_path};
use crate::render::{
    document_title, heading_style, plain_title_text, render_view_with_layout,
    render_view_with_source_highlighting, visible_source, visible_width, CodeHighlightCache,
    HeadingRow, RenderOutput,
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
mod canvas;
mod command_palette;
mod confirm;
mod current_line;
mod disk_log;
mod external;
pub(crate) mod faces;
mod fatal_signal;
mod file_info;
mod file_picker;
mod frame_timing;
mod header_line;
pub(crate) mod help;
mod input_pace;
mod key_input;
pub(crate) mod keymap;
mod mark_picker;
pub(crate) mod message_log;
mod motion;
mod narrowing;
mod navigation;
mod orderless;
mod outline_tree;
mod overlay;
mod panic_report;
mod presenter;
mod preview;
mod resize_events;
mod search_ui;
mod source_view;
mod theme_picker;
mod wake;
mod window;
#[cfg(test)]
mod window_model_spike;
mod xref;
pub(crate) use async_open::run_command;
use async_open::{
    prepare_existing_source, prepare_initial_source, prepare_resized_visit, spawn_named, Ended,
    OpenJob, WorkerJob,
};
use canvas::{Canvas, Patch};
use command_palette::{Action as PaletteAction, CommandPalette};
use confirm::{Answer, ConfirmAction, Confirmation, Response as ConfirmResponse, Tick};
use current_line::{CurrentLine, CurrentLineHighlight, CurrentLineOptions, LineContext};
use file_info::Action as FileInfoAction;
use file_picker::{Action as FilePickerAction, FilePicker};
pub(crate) use frame_timing::LAUNCHED;
use frame_timing::{FrameTimer, Trigger};
use header_line::{HeaderAnchor, HeaderLine, HeaderOutline, WithHeader};
use input_pace::{InputPace, Motion};
use keymap::{
    typed_char, Command as ViewCommand, Keymap, Mode as KeyMode, NameDisplay,
    Resolution as KeyResolution,
};
use mark_picker::{open_mark_picker, Action as MarkPickerAction, Ring as MarkRing};
use message_log::{Echo, EchoKind, LinkEvent, MessageLog};
use motion::{
    entry_after, half_page, scroll_key_move, MotionOptions, Move, Moved, OutlineLevels,
    OutlineMotion, PointMotion, RecenterCycle, WindowRows,
};
use narrowing::Narrowing;
use navigation::{Finished, Follow, Navigation, Opened, PendingVisit, Return};
use orderless::Orderless;
use outline_tree::{
    Companion, OutlineTree, SearchAction, TreeEntries, TreeRows, TreeSearch, TreeViewport,
    TreeWindow,
};
use overlay::{command_overlay, Overlay};
use presenter::{refresh_tmux_clients, resume_screen, ScreenPresenter, TerminalGuard};
use resize_events::{coalesce_ready_resizes, missed_resize, resize_on_size_change, WinchFlag};
use search_ui::{
    contains_rotated_match, draw_line_result, draw_prompt, draw_result, first_visible_match,
    fixed_panel_rows, initial_selection as initial_search_selection, line_indicator,
    line_result_rows as line_search_result_rows, match_patch, rebase_line_matches,
    rotate_line_matches, selection_counter, switch_line_match_direction, wheel_direction,
    MatchedRows, PanelRows, SearchSelection, PROMPT_STYLE as SEARCH_PROMPT_STYLE,
};
use source_view::{SourceMark, SourceView};
use theme_picker::Action as ThemeAction;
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

#[derive(Clone)]
struct Search {
    mode: SearchMode,
    query: String,
    input_cursor: usize,
    origin: usize,
    origin_top: usize,
    origin_mark: Option<Mark>,
    origin_candidate: usize,
    line_anchor: usize,
    origin_folded: Option<Folds>,
    direction: i8,
    matches: Vec<usize>,
    selected: usize,
    wrap_start: usize,
}

impl Search {
    fn rebase_if_wrapped(&mut self) {
        if self.mode != SearchMode::Lines
            || self.matches.is_empty()
            || self.selected < self.wrap_start
        {
            return;
        }
        self.line_anchor = self.matches[self.selected];
        (self.selected, self.wrap_start) = rebase_line_matches(
            &mut self.matches,
            self.selected,
            self.wrap_start,
            self.direction < 0,
        );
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    heading_offset: Option<usize>,
    line_in_heading: usize,
    source_line: usize,
    source_column: usize,
    visual_row: usize,
    screen_offset: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct FileMark {
    path: PathBuf,
    revision: Option<String>,
    mark: Mark,
}

impl From<SourceMark> for Mark {
    fn from(mark: SourceMark) -> Self {
        Self {
            heading_offset: None,
            line_in_heading: 0,
            source_line: mark.line,
            source_column: mark.column,
            visual_row: 0,
            screen_offset: mark.screen_offset,
        }
    }
}

impl FileMark {
    fn source(path: &Path, revision: Option<&str>, mark: SourceMark) -> Self {
        Self {
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
            mark: mark.into(),
        }
    }

    fn source_mark(&self) -> SourceMark {
        SourceMark {
            line: self.mark.source_line,
            column: self.mark.source_column,
            screen_offset: self.mark.screen_offset,
        }
    }
}

fn file_location(
    app: &App,
    source_view: Option<&SourceView>,
    path: &Path,
    revision: Option<&str>,
) -> FileMark {
    if let Some(view) = source_view {
        let (path, revision) = view.mark_key();
        return FileMark::source(&path, revision.as_deref(), view.mark());
    }
    FileMark {
        path: path.to_owned(),
        revision: revision.map(str::to_owned),
        mark: app.current_mark().unwrap_or(Mark {
            heading_offset: None,
            line_in_heading: 0,
            source_line: 1,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        }),
    }
}

#[derive(Default)]
struct GlobalMarkRing {
    earlier_files: Vec<FileMark>,
}

impl SearchSelection for Search {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

impl GlobalMarkRing {
    fn push(&mut self, mark: FileMark) {
        if self.earlier_files.last().is_some_and(|last| {
            last.path == mark.path
                && last.revision == mark.revision
                && last.mark.source_line == mark.mark.source_line
                && last.mark.visual_row == mark.mark.visual_row
        }) {
            return;
        }
        self.earlier_files.push(mark);
        let excess = self.earlier_files.len().saturating_sub(64);
        self.earlier_files.drain(..excess);
    }

    fn leave_source(&mut self, view: &mut SourceView, include_point: bool) {
        let (path, revision) = view.mark_key();
        for mark in view.take_marks() {
            self.push(FileMark::source(&path, revision.as_deref(), mark));
        }
        if include_point {
            self.push(FileMark::source(&path, revision.as_deref(), view.mark()));
        }
    }

    fn source_landing(&mut self, view: &SourceView) {
        let (path, revision) = view.mark_key();
        let mark = FileMark::source(&path, revision.as_deref(), view.mark());
        self.push(mark);
    }

    fn discard_current_at(&mut self, path: &Path, revision: Option<&str>, line: usize) {
        if self.earlier_files.last().is_some_and(|last| {
            last.path == path
                && last.revision.as_deref() == revision
                && last.mark.source_line == line
        }) {
            self.earlier_files.pop();
        }
    }

    fn leave_file(
        &mut self,
        path: &Path,
        revision: Option<&str>,
        marks: &mut Vec<Mark>,
        point: Option<Mark>,
    ) {
        for mark in marks.drain(..) {
            self.push(FileMark {
                path: path.to_owned(),
                revision: revision.map(str::to_owned),
                mark,
            });
        }
        if let Some(mark) = point {
            self.push(FileMark {
                path: path.to_owned(),
                revision: revision.map(str::to_owned),
                mark,
            });
        }
    }

    fn take(&mut self) -> Option<FileMark> {
        self.earlier_files.pop()
    }
}

fn promote_mark(candidates: &mut Vec<FileMark>, index: usize) {
    if index + 1 < candidates.len() {
        let selected = candidates.remove(index);
        candidates.push(selected);
    }
}

struct OutlineItem {
    preamble: bool,
    offset: usize,
    level: usize,
    parent: Option<usize>,
    path: String,
    segments: Vec<(usize, String)>,
    keyword: Option<String>,
    custom_keyword_done: Option<bool>,
    id: Option<String>,
}

#[derive(Clone)]
struct LinkHit {
    row: usize,
    start: usize,
    end: usize,
    target: String,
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

struct TreeOutline {
    projection: outline_tree::TreeProjection,
    lines: TreeRows,
    offsets: Vec<usize>,
    levels: Vec<usize>,
    state: Companion,
    generation: u64,
    folded: Folds,
}

impl std::ops::Deref for TreeOutline {
    type Target = OutlineTree;
    fn deref(&self) -> &OutlineTree {
        &self.state
    }
}
impl std::ops::DerefMut for TreeOutline {
    fn deref_mut(&mut self) -> &mut OutlineTree {
        &mut self.state
    }
}

impl OutlineLevels for Vec<OutlineItem> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].level
    }
}
impl OutlineLevels for TreeOutline {
    fn entry_count(&self) -> usize {
        self.levels.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.levels[entry]
    }
}
impl TreeEntries for TreeOutline {
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.offsets.get(entry).copied()
    }
    fn styled_row(&self, entry: usize) -> &str {
        &self.lines[entry]
    }
    fn search_text(&self, entry: usize) -> std::borrow::Cow<'_, str> {
        strip_ansi(&self.lines[entry]).into()
    }
}
struct DocumentTreeLabels<'a> {
    tree: &'a TreeOutline,
    source: &'a str,
    literals: crate::document::LiteralView<'a>,
    outline: &'a [OutlineItem],
    width: usize,
    show_ids: bool,
    keyword_markers: crate::render::KeywordMarkers,
}
impl OutlineLevels for DocumentTreeLabels<'_> {
    fn entry_count(&self) -> usize {
        self.tree.entry_count()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.tree.entry_level(entry)
    }
}
impl TreeEntries for DocumentTreeLabels<'_> {
    fn styled_row(&self, entry: usize) -> &str {
        self.tree.styled_row(entry)
    }
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.tree.source_anchor(entry)
    }
    fn search_text(&self, entry: usize) -> std::borrow::Cow<'_, str> {
        let node = self.tree.projection.node(entry).unwrap();
        if self.outline[node].preamble {
            return self.outline[node].path.as_str().into();
        }
        if let Some(text) = self.tree.lines.get(entry).filter(|text| !text.is_empty()) {
            return strip_ansi(text).into();
        }
        // Search needs the same display label even for an uncached heading.
        // Its temporary label does not populate the offscreen styled-row cache.
        let rendered = build_tree_outline(
            self.source,
            self.literals,
            &self.outline[node..node + 1],
            self.width,
            self.show_ids,
            crate::render::Decorations::Terminal,
            self.keyword_markers,
        );
        let mut text = strip_ansi(rendered.lines.first().map_or("", String::as_str));
        if let Some(fold) = self.tree.folded.get(self.outline[node].offset) {
            text.push_str(fold.mark());
        }
        text.into()
    }
}
impl TreeOutline {
    fn narrow(&mut self) {
        if self.cursor >= self.levels.len() {
            return;
        }
        self.range_start = self.cursor;
        self.range_end = self.subtree_end(self.cursor);
        self.top = self.cursor;
    }
}

impl ViewportPreview {
    fn poll_code_highlighting(&mut self) -> bool {
        self.highlighted_code
            .iter_mut()
            .filter_map(Option::as_mut)
            .fold(false, |changed, cache| cache.poll() || changed)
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
enum ViewMode {
    Contents,
    /// Incremental text or heading search in the contents.
    Search(Search),
}

struct App {
    source: Arc<str>,
    /// The spans of `source` its projection marked literal.
    literals: crate::document::Literals,
    source_byte_base: usize,
    source_line_offsets: Vec<usize>,
    source_blocks: Vec<(usize, usize)>,
    /// The buffer's major mode, which prepared `source`.
    major_mode: &'static MajorMode,
    path: PathBuf,
    path_label: String,
    modified_label: Option<String>,
    /// The file's modification time when this buffer read it.
    modified: Option<std::time::SystemTime>,
    title: Option<String>,
    folded: Folds,
    outline: Vec<OutlineItem>,
    /// The window's renderer, whose arenas every relayout reuses.
    renderer: crate::render::Renderer,
    view: RenderOutput,
    /// Whether the last relayout fell back at a construct and `*log*` has
    /// not been told (see `take_render_fallback`).
    fallback_unreported: bool,
    /// The theme generation `view` and everything drawn from it were
    /// styled with; a theme swap renders them again (see `restyle`).
    theme_generation: u64,
    highlighted_code: Vec<Option<CodeHighlightCache>>,
    full_view: RenderOutput,
    full_plain_lines: Vec<String>,
    /// The rows of `full_plain_lines` the last reveal's query matched.
    full_matches: Option<MatchedRows>,
    /// The rows of `plain_lines` the last search scan's query matched, and
    /// the content range it scanned.
    layout_matches: Option<((usize, usize), MatchedRows)>,
    hovered_link: Option<(usize, usize, usize)>,
    echo_message: Option<Echo>,
    /// The window's header line over this buffer's outline.
    header: HeaderLine,
    /// The window's modeline, kept between frames.
    modeline: ModelineCache,
    cursor: usize,
    current_line_highlight: CurrentLineHighlight,
    /// A clicked position for the editor: the point's mark line, then the
    /// source line and column under the click, which differ from the mark
    /// line on a row that joins several source lines.
    point_column: Option<(usize, usize, usize)>,
    top: usize,
    marks: Vec<Mark>,
    link_landing: Option<Mark>,
    link_flash: Option<LinkPulse>,
    source_line_base: usize,
    total_source_lines: usize,
    /// Contents interaction state; tree visibility is a layout fact.
    mode: ViewMode,
    tree_visible: bool,
    pointer_tree: Option<bool>,
    companion_preview: bool,
    rendered_width: usize,
    rendered_height: usize,
    show_drawers: bool,
    paragraph_layout: crate::render::ParagraphLayout,
    width: usize,
    height: usize,
    recenter: RecenterCycle,
    loading: Option<(usize, usize)>,
    viewport_preview: Option<ViewportPreview>,
    pending_view: Option<(bool, Folds)>,
    /// Set while the stage in flight (`pending_view`) carries the fold state
    /// of a line search; see [`App::refresh_search`].
    search_stage: Option<SearchStage>,
    /// A search key's fold change for the loop to stage in the background
    /// once no input waits ([`run_search_stage`]).
    stage_start: Option<(bool, Folds, Option<usize>)>,
    /// A search key superseded or ended the stage in flight: the loop drops it.
    stage_drop: bool,
    /// Whole-document layouts made on this thread, for tests.
    #[cfg(test)]
    reflows: usize,
    tree_cache: Option<TreeOutline>,
    outline_generation: u64,
    picker_rows: Option<usize>,
    picker_contents_only: bool,
    narrowed_to: Option<usize>,
    narrow_range: Option<(usize, usize)>,
    prefetch_top: usize,
    prefetch_direction: isize,
    prefetch_cursor: usize,
    /// When the frame being held for code highlighting was first held;
    /// see `hold_for_code_highlighting`.
    code_hold_since: Option<Instant>,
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
    if matches!(overlay, Overlay::FileInfo(_)) {
        // The file info page covers the window.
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
            self.source_line_offsets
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

    fn tree_only(&self) -> bool {
        !(self.picker_rows.is_some() && self.picker_contents_only)
            && self.pointer_tree.unwrap_or(self.tree_visible)
    }

    fn set_tree_only(&mut self, tree: bool) {
        self.tree_visible = tree;
        if tree {
            if let Some(companion) = &mut self.tree_cache {
                companion.state.shown = true;
            }
        }
        if !tree {
            self.set_tree_search(None);
        }
    }
    fn tree_search(&self) -> Option<&TreeSearch> {
        self.tree_cache.as_ref()?.state.search.as_ref()
    }
    fn tree_search_mut(&mut self) -> Option<&mut TreeSearch> {
        self.tree_cache.as_mut()?.state.search.as_mut()
    }
    fn set_tree_search(&mut self, search: Option<TreeSearch>) {
        if let Some(tree) = &mut self.tree_cache {
            tree.state.search = search;
        } else {
            debug_assert!(search.is_none());
        }
    }
    fn take_tree_search(&mut self) -> Option<TreeSearch> {
        self.tree_cache.as_mut()?.state.search.take()
    }
}

impl buffer::LineLinks for App {
    fn first_link_on_line(&self) -> Option<String> {
        if self.tree_only() || self.viewport_preview.is_some() {
            return None;
        }
        self.view
            .links_on(self.cursor)
            .first()
            .map(|hit| self.link_hit(hit).target)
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
        self.cursor = rows.point;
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

impl window::WindowPaint for App {
    fn selected_window(&self) -> window::WindowId {
        window::WindowId(usize::from(self.tree_visible))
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

impl window::CompanionView for App {
    fn companion(&self) -> Option<&Companion> {
        self.tree_cache.as_ref().map(|tree| &tree.state)
    }
    fn companion_mut(&mut self) -> Option<&mut Companion> {
        self.tree_cache.as_mut().map(|tree| &mut tree.state)
    }
    fn tree_focused(&self) -> bool {
        self.tree_only()
    }
    fn set_tree_focus(&mut self, tree: bool) {
        self.set_tree_only(tree);
    }
    fn companion_suspended(&self) -> bool {
        self.picker_rows.is_some()
    }
    fn pointer_window(&mut self, tree: Option<bool>) -> bool {
        self.pointer_tree = tree;
        let changed = tree == Some(true) && self.hovering_link();
        if changed {
            self.hovered_link = None;
            self.header.set_hover(None);
            if self
                .echo_message
                .as_ref()
                .is_some_and(|echo| echo.kind() == message_log::EchoKind::Transient)
            {
                self.echo_message = None;
            }
        }
        changed
    }
    fn can_summon(&mut self) -> bool {
        if self.outline.is_empty() {
            self.echo_message = Some("No outline for this file".to_owned().into());
            false
        } else {
            true
        }
    }
    fn ensure_companion(&mut self) {
        if self.tree_cache.is_none() {
            self.tree_cache = Some(self.build_tree());
        }
    }
    fn companion_height(&self) -> usize {
        let layout = self.frame_layout();
        layout
            .companion
            .map_or(layout.rects.body.height, |tree| tree.body.height)
    }
    fn companion_label_end(&self, entry: usize) -> Option<usize> {
        let tree = self.tree_cache.as_ref()?;
        (entry < tree.lines.len()).then(|| tree.label_end(entry))
    }
    fn contents_entry(&self) -> Option<usize> {
        let projection = &self.tree_cache.as_ref()?.projection;
        self.contents_outline_index()
            .map(|node| projection.entry(node))
            .or_else(|| self.outline.first().filter(|item| item.preamble).map(|_| 0))
    }
    fn selected_row(&mut self, entry: usize) -> Option<usize> {
        let projection = &self.tree_cache.as_ref()?.projection;
        let entry = projection.node(entry)?;
        if self.outline.get(entry)?.preamble {
            self.widen_content();
            return (self.view.row_count() > 0).then_some(0);
        }
        let offset = self.outline.get(entry)?.offset;
        let row = self
            .view
            .headings
            .binary_search_by_key(&offset, |heading| heading.offset)
            .ok()
            .map(|index| self.view.headings[index].row);
        if self.narrowed_to.is_some()
            && !row.is_some_and(|row| {
                self.narrow_range
                    .as_ref()
                    .is_some_and(|range| (range.0..range.1).contains(&row))
            })
        {
            self.widen_content();
        }
        if row.is_some() {
            return row;
        }
        let mut parent = self.outline[entry].parent;
        let mut hidden = false;
        while let Some(index) = parent {
            hidden |= self.folded.contains(&self.outline[index].offset);
            parent = self.outline[index].parent;
        }
        if !hidden
            || self.stage_start.as_ref().is_some_and(|(_, _, line)| {
                *line == Some(heading_source_line(self, offset) - self.source_line_base)
            })
        {
            return None;
        }
        let mut folded = self.folded.clone();
        let mut parent = self.outline[entry].parent;
        let mut changed = false;
        while let Some(index) = parent {
            changed |= folded.reveal(self.outline[index].offset, false);
            parent = self.outline[index].parent;
        }
        if changed {
            self.stage_start = Some((
                self.show_drawers,
                folded,
                Some(heading_source_line(self, offset) - self.source_line_base),
            ));
            return None;
        }
        self.view
            .headings
            .binary_search_by_key(&offset, |heading| heading.offset)
            .ok()
            .map(|index| self.view.headings[index].row)
    }
    fn cancel_companion_preview(&mut self) {
        self.viewport_preview = None;
        if let Some((_, _, landing)) = &mut self.stage_start {
            *landing = None;
        }
        if let Some(stage) = &mut self.search_stage {
            stage.landing = None;
        }
    }
    fn contents_mark(&self) -> Option<Mark> {
        self.current_mark()
    }
    fn origin_row(&mut self, origin: Mark) -> Option<usize> {
        self.row_for_mark(origin)
    }
    fn push_origin(&mut self, origin: Mark) {
        self.push_mark(origin);
    }
}

impl buffer::StyledRows for App {
    fn visible_rows_styled(&mut self) -> bool {
        !self.visible_code_waiting()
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
        self.marks.push(mark.mark);
        let restored = self.pop_mark();
        self.tree_visible = focused;
        if !restored {
            // `pop_mark` keeps a mark it could not reach.
            self.marks.pop();
        }
        restored
    }
}

impl buffer::BufferMarks for App {
    fn own_marks(&self) -> Vec<Mark> {
        self.marks.clone()
    }

    fn clear_marks(&mut self) {
        self.marks.clear();
    }
}

impl buffer::Highlighting for App {
    fn pause_highlighting(&mut self) {
        self.release_code_highlighting();
    }
}

fn source_line_offsets(source: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' && index + 1 < source.len() {
            offsets.push(index + 1);
        }
    }
    offsets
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

fn outline_items(source: &str, show_drawers: bool) -> Vec<OutlineItem> {
    let crate::render::OrgStructure {
        excluded,
        headings,
        hidden_headings,
        drawers,
        ..
    } = visible_source(source, &Folds::new(), show_drawers);
    let mut ids = HashMap::new();
    for drawer in drawers.into_iter().filter(|drawer| drawer.properties) {
        for line in source[drawer.start..drawer.end].lines() {
            let trimmed = line.trim_start();
            if trimmed
                .get(..4)
                .is_some_and(|key| key.eq_ignore_ascii_case(":ID:"))
            {
                let id = trimmed[4..].trim();
                if !id.is_empty() {
                    // The drawer belongs to the last heading before it, kept or
                    // hidden; a hidden owner leaves the ID unused.
                    let before = drawer.start.saturating_sub(1);
                    let hidden = hidden_headings
                        .partition_point(|offset| *offset <= before)
                        .checked_sub(1)
                        .map(|index| hidden_headings[index]);
                    if let Some(heading) = headings.before(before) {
                        if hidden.is_none_or(|offset| offset < heading.offset) {
                            ids.insert(heading.offset, id.to_owned());
                        }
                    }
                }
            }
        }
    }
    let mut result = Vec::new();
    let mut parents: Vec<(usize, String)> = Vec::new();
    let mut parent_indices: Vec<(usize, usize)> = Vec::new();
    let mut excluded_cursor = 0;
    for heading in &headings.items {
        let offset = heading.offset;
        let level = heading.level;
        let title = plain_title_text(headings.title(heading)).into_owned();
        let keyword = headings.keyword(heading, source).map(str::to_owned);
        if crate::render::excluded_overlaps(&excluded, &mut excluded_cursor, offset, offset + 1) {
            continue;
        }
        while parents
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parents.pop();
        }
        while parent_indices
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parent_indices.pop();
        }
        let segments: Vec<(usize, String)> = parents
            .iter()
            .cloned()
            .chain(std::iter::once((level, title.clone())))
            .collect();
        let path = segments
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(" / ");
        let path = keyword
            .as_ref()
            .map_or(path.clone(), |word| format!("{path} {word}"));
        result.push(OutlineItem {
            preamble: false,
            offset,
            level,
            parent: parent_indices.last().map(|(_, index)| *index),
            path,
            segments,
            keyword,
            custom_keyword_done: heading.custom_keyword_done(),
            id: ids.remove(&offset),
        });
        parents.push((level, title));
        parent_indices.push((level, result.len() - 1));
    }
    result
}

impl outline_tree::PreambleEntry for OutlineItem {
    fn start(&self) -> usize {
        self.offset
    }
    fn level(&self) -> usize {
        self.level
    }
    fn preamble(label: &'static str, start: usize, _end: usize, level: usize) -> Self {
        Self {
            preamble: true,
            offset: start,
            level,
            parent: None,
            path: label.to_owned(),
            segments: vec![(level, label.to_owned())],
            keyword: None,
            custom_keyword_done: None,
            id: None,
        }
    }
    fn shift_parent(&mut self) {
        if let Some(parent) = &mut self.parent {
            *parent += 1;
        }
    }
}

/// Buffer outline data includes its preamble alongside ordinary headings.
fn buffer_outline_items(
    source: &str,
    show_drawers: bool,
    mode: &'static crate::mode::MajorMode,
    include_preamble: bool,
) -> Vec<OutlineItem> {
    let mut items = outline_items(source, show_drawers);
    if include_preamble {
        outline_tree::include_preamble(&mut items, mode, 0);
    }
    items
}

pub(super) fn org_id_in_file(source: &str, wanted: &str) -> io::Result<bool> {
    Ok(id_source_section(source, wanted)?.is_some())
}

/// The tree of `source`'s `outline`. Each heading line renders with its
/// literal spans from `literals`, so a title shows as it does in the view.
fn build_tree_outline(
    source: &str,
    literals: crate::document::LiteralView<'_>,
    outline: &[OutlineItem],
    width: usize,
    show_ids: bool,
    decorations: crate::render::Decorations,
    keyword_markers: crate::render::KeywordMarkers,
) -> TreeOutline {
    let mut headings_only = String::new();
    let mut heading_literals = Vec::new();
    for item in outline {
        // Preserve the parsed classification without scanning the whole document
        // when formatting a visible row or an uncached search label.
        if let (Some(word), Some(done)) = (&item.keyword, item.custom_keyword_done) {
            if done {
                headings_only.push_str("#+TODO: TODO | ");
                headings_only.push_str(word);
            } else {
                headings_only.push_str("#+TODO: ");
                headings_only.push_str(word);
                headings_only.push_str(" | DONE");
            }
            headings_only.push('\n');
        }
        let end = source[item.offset..]
            .find('\n')
            .map_or(source.len(), |length| item.offset + length);
        let shift = headings_only.len();
        heading_literals.extend(literals.within(item.offset..end).map(|span| {
            crate::document::LiteralSpan {
                start: span.start - item.offset + shift,
                end: span.end - item.offset + shift,
                kind: span.kind,
            }
        }));
        headings_only.push_str(&source[item.offset..end]);
        headings_only.push('\n');
    }
    let heading_literals = crate::document::Literals::new(heading_literals);
    let layout =
        crate::render::ParagraphLayout::for_tree(decorations).with_keyword_markers(keyword_markers);
    let rendered = render_view_with_layout(
        &headings_only,
        width.saturating_sub(1).max(20),
        true,
        &Folds::new(),
        true,
        layout,
        heading_literals.view(0..headings_only.len()),
    );
    let rendered_lines: Vec<_> = rendered.text.lines().collect();
    let mut lines = Vec::with_capacity(outline.len());
    let mut offsets = Vec::with_capacity(outline.len());
    let mut levels = Vec::with_capacity(outline.len());
    for (item, heading) in outline.iter().zip(rendered.headings.iter()) {
        if let Some(line) = rendered_lines.get(heading.row) {
            let mut line = (*line).to_owned();
            if let Some(id) = item.id.as_ref().filter(|_| show_ids) {
                line.push_str("  ");
                line.push_str(faces::OUTLINE_ID.ansi);
                line.push('[');
                line.push_str(id);
                line.push_str("]\x1b[0m");
            }
            lines.push(line);
            offsets.push(item.offset);
            levels.push(item.level);
        }
    }
    let range_end = lines.len();
    TreeOutline {
        projection: outline_tree::TreeProjection::default(),
        lines: TreeRows::from_lines(lines),
        offsets,
        levels,
        state: Companion::new(range_end),
        generation: 0,
        folded: Folds::new(),
    }
}

impl App {
    fn from_document(
        source: &OutlineDocument<'_>,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        let startup = source.mode().startup_visibility(source);
        Self::with_literals(
            source,
            source.literals().clone(),
            source.mode(),
            path,
            width,
            height,
            startup.show_drawers,
            startup.folds,
        )
    }

    fn new(source: &str, path: &Path, width: usize, height: usize) -> Self {
        let document = OutlineDocument::from_source(mode_for(path), source, path);
        Self::from_document(&document, path, width, height)
    }

    /// Label the buffer as `revision` of its file, as the source view does.
    fn set_revision(&mut self, revision: Option<&str>) {
        if revision.is_some() {
            self.path_label = buffer_label(self.major_mode, &self.path, revision);
        }
    }

    /// A view of `source`, text `major_mode` has already prepared with no
    /// literal spans, such as Org text or a generated buffer.
    #[cfg(test)]
    fn new_with_view(
        source: &str,
        major_mode: &'static MajorMode,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        Self::with_literals(
            source,
            crate::document::Literals::default(),
            major_mode,
            path,
            width,
            height,
            show_drawers,
            folded,
        )
    }

    /// A view of `source`, text `major_mode` has already prepared, and the
    /// spans of it the projection marked literal.
    #[allow(clippy::too_many_arguments)] // The view's text and its initial state.
    fn with_literals(
        source: &str,
        literals: crate::document::Literals,
        major_mode: &'static MajorMode,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        let outline = buffer_outline_items(source, show_drawers, major_mode, true);
        let line_offsets = source_line_offsets(source);
        let source_blocks = crate::org_scan::block_ranges(source);
        let modified = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok();
        let mut app = Self {
            source: Arc::from(source),
            literals,
            source_byte_base: 0,
            source_line_offsets: line_offsets,
            source_blocks,
            major_mode,
            path: path.to_owned(),
            path_label: buffer_label(major_mode, path, None),
            modified_label: modified.map(|modified| {
                let local: DateTime<Local> = modified.into();
                format_modified_label(local, Local::now())
            }),
            modified,
            title: document_title(source),
            folded,
            outline,
            renderer: crate::render::Renderer::default(),
            view: RenderOutput::default(),
            fallback_unreported: false,
            theme_generation: faces::generation(),
            highlighted_code: Vec::new(),
            full_view: RenderOutput::default(),
            full_plain_lines: Vec::new(),
            full_matches: None,
            layout_matches: None,
            hovered_link: None,
            echo_message: None,
            header: HeaderLine::default(),
            modeline: ModelineCache::default(),
            cursor: 0,
            current_line_highlight: CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT),
            point_column: None,
            top: 0,
            marks: Vec::new(),
            link_landing: None,
            link_flash: None,
            source_line_base: 0,
            total_source_lines: source.lines().count(),
            mode: ViewMode::Contents,
            tree_visible: false,
            pointer_tree: None,
            companion_preview: false,
            rendered_width: 0,
            rendered_height: 0,
            show_drawers,
            paragraph_layout: crate::render::ParagraphLayout::for_mode(major_mode),
            width,
            height,
            recenter: RecenterCycle::default(),
            loading: None,
            viewport_preview: None,
            pending_view: None,
            search_stage: None,
            stage_start: None,
            stage_drop: false,
            #[cfg(test)]
            reflows: 0,
            tree_cache: None,
            outline_generation: 0,
            picker_rows: None,
            picker_contents_only: true,
            narrowed_to: None,
            narrow_range: None,
            prefetch_top: usize::MAX,
            prefetch_direction: 1,
            prefetch_cursor: 0,
            code_hold_since: None,
        };
        app.reflow(width, height);
        app
    }

    fn visible_heading(&self, offset: usize) -> bool {
        let source_line = self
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

    fn contents_outline_index(&self) -> Option<usize> {
        let selected_offset = if let Some(preview) = &self.viewport_preview {
            preview
                .source_line()
                .and_then(|line| self.source_line_offsets.get(line - 1))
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
        let offset = selected_offset?;
        self.outline
            .partition_point(|item| item.offset <= offset)
            .checked_sub(1)
            .filter(|index| self.outline[*index].offset == offset)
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
    fn header_mouse(&mut self, mouse: MouseEvent) -> (bool, bool) {
        if self.tree_only() {
            return (false, false);
        }
        let hit = if mouse.row == 0 {
            self.header.hit(mouse.column as usize)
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

    /// The tree in this window, for movement, while the tree is shown.
    fn tree_window(&mut self) -> Option<TreeWindow<'_>> {
        let layout = self.frame_layout();
        let height = layout
            .companion
            .map_or(layout.rects.body.height, |tree| tree.body.height);
        let tree = self.tree_cache.as_mut()?;
        Some(TreeWindow {
            tree: &mut tree.state,
            entries: &tree.levels,
            height,
        })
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

    fn build_tree(&self) -> TreeOutline {
        let mut projection = outline_tree::TreeProjection::default();
        projection.rebuild(&self.outline, |node| {
            matches!(
                self.folded.get(self.outline[node].offset),
                Some(crate::folds::Fold::Subtree | crate::folds::Fold::Children)
            )
        });
        let count = projection.count(self.outline.len());
        let mut offsets = Vec::with_capacity(count);
        let mut levels = Vec::with_capacity(count);
        for entry in 0..count {
            let node = projection.node(entry).unwrap();
            offsets.push(self.outline[node].offset);
            levels.push(self.outline[node].level);
        }
        TreeOutline {
            projection,
            lines: TreeRows::default(),
            offsets,
            levels,
            state: Companion::new(count),
            generation: self.outline_generation,
            folded: self.folded.clone(),
        }
    }

    fn prepare_tree_rows(&mut self) {
        let layout = self.frame_layout();
        let rect = layout.companion.map_or(layout.rects.body, |tree| tree.body);
        let height = rect.height;
        let width = rect.width;
        let Some(tree) = &mut self.tree_cache else {
            return;
        };
        tree.lines.configure(
            tree.projection.count(self.outline.len()),
            self.outline_generation,
            width,
            faces::generation(),
            Some(self.paragraph_layout.headings()),
        );
        let range = tree.top..(tree.top + height).min(tree.range_end);
        let projection = &tree.projection;
        tree.lines.prepare(range, |row, text| {
            let node = projection.node(row).unwrap();
            if self.outline[node].preamble {
                outline_tree::write_preamble(&self.outline[node].path, text);
                return;
            }
            let rendered = build_tree_outline(
                &self.source,
                self.literals.view(0..self.source.len()),
                &self.outline[node..node + 1],
                width,
                self.paragraph_layout.headings().tree_ids,
                crate::render::Decorations::Terminal,
                self.paragraph_layout.headings().keyword_markers,
            );
            if let Some(line) = rendered.lines.first() {
                text.push_str(line);
                if let Some(fold) = tree.folded.get(self.outline[node].offset) {
                    text.push_str(faces::FOLD_MARKER.ansi);
                    text.push_str(fold.mark());
                    text.push_str("\x1b[0m");
                }
            }
        });
    }

    fn enter_tree(&mut self) {
        self.set_tree_search(None);
        self.header.set_hover(None);
        window::focus_companion(self, true, false);
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.last_click = None;
        }
        self.prepare_tree_rows();
    }

    fn cancel_tree(&mut self) {
        window::focus_companion(self, false, true);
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

    fn refresh_tree_cache(&mut self) {
        if self.picker_rows.is_some() && self.picker_contents_only {
            return;
        }
        // Rebuild the projection only for changed outline data or contents folds.
        if let Some(tree) = &mut self.tree_cache {
            if tree.generation == self.outline_generation && tree.folded == self.folded {
                return;
            }
        } else {
            return;
        }
        let previous = self.tree_cache.take().unwrap();
        let selected = previous.source_anchor(previous.cursor);
        let mut tree = self.build_tree();
        tree.state.shown = previous.state.shown;
        tree.state.origin = previous.state.origin;
        tree.state.accepting = previous.state.accepting;
        tree.state.hide_after_accept = previous.state.hide_after_accept;
        let previewed = previous
            .state
            .previewed
            .and_then(|entry| previous.source_anchor(entry));
        tree.state.previewed = previewed.map(|offset| {
            tree.offsets
                .partition_point(|candidate| *candidate <= offset)
                .saturating_sub(1)
        });
        tree.cursor = selected
            .and_then(|offset| {
                tree.offsets
                    .partition_point(|candidate| *candidate <= offset)
                    .checked_sub(1)
            })
            .unwrap_or(0);
        tree.top = tree
            .cursor
            .saturating_sub(previous.cursor.saturating_sub(previous.top));
        self.tree_cache = Some(tree);
    }

    fn exit_tree(&mut self) {
        self.exit_tree_with_selection(false);
    }

    fn exit_tree_with_selection(&mut self, open_heading: bool) {
        if open_heading {
            if let Some(offset) = self
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.source_anchor(tree.cursor))
            {
                if self.folded.contains(&offset) {
                    let mut folded = self.folded.clone();
                    folded.reveal(offset, false);
                    self.stage_start = Some((
                        self.show_drawers,
                        folded,
                        Some(heading_source_line(self, offset) - self.source_line_base),
                    ));
                }
            }
        }
        window::synchronize_companion(self);
        window::focus_companion(self, false, false);
    }

    fn refresh_tree_search(&mut self) {
        let layout = self.frame_layout();
        let width = layout
            .companion
            .map_or(layout.rects.body, |tree| tree.body)
            .width;
        // Take the search while the companion supplies its entry labels.
        let Some(search) = self
            .tree_cache
            .as_mut()
            .and_then(|tree| tree.state.search.take())
        else {
            return;
        };
        let Some(tree) = self.tree_cache.as_mut() else {
            return;
        };
        let mut search = search;
        let entries = DocumentTreeLabels {
            tree,
            source: &self.source,
            literals: self.literals.view(0..self.source.len()),
            width,
            outline: &self.outline,
            show_ids: self.paragraph_layout.headings().tree_ids,
            keyword_markers: self.paragraph_layout.headings().keyword_markers,
        };
        search.refresh(
            &entries,
            tree.range_start..tree.range_end,
            tree.cursor,
            false,
        );
        let row = search.matches.get(search.selected).copied();
        tree.state.search = Some(search);
        if let Some(row) = row {
            self.select_tree_match(row);
        }
    }

    fn tree_search_step(&mut self, amount: isize, wrap: bool) {
        let Some(search) = self.tree_search_mut() else {
            return;
        };
        search.step(amount, wrap);
        if let Some(row) = search.matches.get(search.selected).copied() {
            self.select_tree_match(row);
        }
    }

    /// A tree search's match: selected, and placed as a jump places it.
    fn select_tree_match(&mut self, row: usize) {
        if let Some(mut window) = self.tree_window() {
            window.tree.cursor = row;
            window.place_jump();
        }
        self.prepare_tree_rows();
    }

    fn tree_search_key(&mut self, key: KeyEvent) -> bool {
        match self.tree_search_mut().unwrap().key(key, false) {
            SearchAction::Cancel => {
                if let Some(search) = self.take_tree_search() {
                    let tree = self.tree_cache.as_mut().unwrap();
                    tree.cursor = search.origin_cursor;
                    tree.top = search.origin_top;
                }
            }
            SearchAction::Accept => self.set_tree_search(None),
            SearchAction::Step(amount, wrap) => self.tree_search_step(amount, wrap),
            SearchAction::Changed => self.refresh_tree_search(),
            SearchAction::Recenter | SearchAction::None => {}
        }
        false
    }

    fn tree_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.last_click = None;
        }
        if self.tree_search().is_some() {
            return self.tree_search_key(key);
        }
        if key.modifiers.is_empty() && key.code == KeyCode::Char('b') {
            if self.pop_mark() {
                self.pulse_current_line();
            }
            return false;
        }
        if matches!(
            key.code,
            KeyCode::Char('/') | KeyCode::Char('s') | KeyCode::Char('r')
        ) && (key.modifiers.is_empty() && key.code == KeyCode::Char('/')
            || key.modifiers == KeyModifiers::CONTROL)
        {
            let tree = self.tree_cache.as_ref().unwrap();
            self.set_tree_search(Some(TreeSearch {
                input_cursor: 0,
                query: String::new(),
                matches: Vec::new(),
                selected: 0,
                origin_cursor: tree.cursor,
                origin_top: tree.top,
                direction: if key.code == KeyCode::Char('r') {
                    -1
                } else {
                    1
                },
            }));
            return false;
        }
        if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('/') {
            return true;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            self.cancel_tree();
            return false;
        }
        if key.code == KeyCode::Esc {
            self.cancel_tree();
            return false;
        }
        if key.modifiers.is_empty() && matches!(key.code, KeyCode::Char('t') | KeyCode::Enter) {
            self.exit_tree();
            return false;
        }
        let Some(mut tree) = self.tree_window() else {
            return false;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
            tree.recenter();
            return false;
        }
        if !(key.modifiers.is_empty()
            || key.code == KeyCode::Char('G') && key.modifiers == KeyModifiers::SHIFT)
        {
            return false;
        }
        tree.tree.recenter.reset();
        let motion = match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('k') => Move::Lines(1),
            KeyCode::Char('j') => Move::Lines(-1),
            KeyCode::Char('l') | KeyCode::Char('n') => {
                tree.sibling_entry(true);
                return false;
            }
            KeyCode::Char('h') | KeyCode::Char('p') => {
                tree.sibling_entry(false);
                return false;
            }
            KeyCode::Char('u') => {
                tree.up_entry();
                return false;
            }
            KeyCode::Home => Move::Start,
            KeyCode::Char('G') | KeyCode::End => Move::End,
            code => match scroll_key_move(code) {
                Some(motion) => motion,
                None => return false,
            },
        };
        tree.apply_move(motion);
        false
    }

    fn tree_mouse(&mut self, mouse: MouseEvent) -> bool {
        let height = window::CompanionView::companion_height(self);
        let body_start = HEADER_ROWS;
        if let Some(direction) = wheel_direction(mouse.kind) {
            if let Some(tree) = self.tree_cache.as_mut() {
                tree.last_click = None;
            }
            return match self.tree_window() {
                Some(mut tree) => {
                    tree.scroll(direction);
                    true
                }
                None => false,
            };
        }
        let Some(tree) = self.tree_cache.as_mut() else {
            return false;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
                if (body_start..body_start + height).contains(&(mouse.row as usize)) =>
            {
                let end = tree.range_end;
                if tree.state.click(
                    mouse.row as usize,
                    TreeViewport {
                        body_start,
                        height,
                        width: self.width,
                    },
                    end,
                    Instant::now(),
                    true,
                ) {
                    self.exit_tree_with_selection(true);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(tree) = self.tree_cache.as_mut() {
                    tree.last_click = None;
                }
                return false;
            }
            _ => return false,
        }
        true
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
                    self.cursor = if anchor_only && marker_only {
                        (row + 1..self.view.row_count())
                            .find(|next| !self.view.plain_row(*next).trim().is_empty())
                            .unwrap_or(row)
                    } else {
                        row
                    };
                } else {
                    let headings = visible_source(&self.source, &Folds::new(), true).headings;
                    if let Some(heading) = headings.before(offset) {
                        self.jump_to_heading(heading.offset)?;
                    } else {
                        self.cursor = self.view.first_row_at_or_after(*line).unwrap_or(0);
                    }
                }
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
                        self.cursor = 0;
                        self.top = 0;
                    }
                }
            }
            InitialTarget::Jump(JumpTarget::Heading(query)) => {
                let (depth, text) = heading_target(query).map_err(&invalid)?;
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
        self.cursor = self.content_range().1.saturating_sub(1);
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
        let local_line = self
            .source_line_offsets
            .partition_point(|start| *start <= offset);
        if local_line > 0 && local_line <= self.source_line_offsets.len() {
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
        self.cursor = row;
        Ok(())
    }

    fn reveal_link_target(&mut self, target: &InitialTarget) {
        let InitialTarget::Jump(JumpTarget::Line(line)) = target else {
            return;
        };
        if *line == 0 || *line > self.source_line_offsets.len() {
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
        self.outline = buffer_outline_items(
            &self.source,
            show,
            self.major_mode,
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
        let section = id_source_section(&self.source, wanted)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Org ID {wanted:?} not found"),
            )
        })?;
        let offset = section.as_ptr() as usize - self.source.as_ptr() as usize;
        let starts_heading = section
            .lines()
            .next()
            .and_then(crate::org_scan::heading_level)
            .is_some();
        Ok(starts_heading.then_some(offset))
    }

    /// Render a bounded window around the viewport with the new fold and
    /// drawer state, so the change shows before the background render of the
    /// whole file lands. Returns `None` when the anchor lies above the window,
    /// such as a folded heading beyond the bounded backward heading scan:
    /// rendering from there could cover most of a huge section on the UI
    /// thread, so the caller waits for the background render instead.
    fn prepare_viewport_preview(
        &self,
        show_drawers: bool,
        folded: &Folds,
        anchor_source_line: Option<usize>,
    ) -> Option<ViewportPreview> {
        let offsets = &self.source_line_offsets;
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
            .source_blocks
            .partition_point(|(start, _)| *start <= top_byte)
            .checked_sub(1)
            .and_then(|index| self.source_blocks.get(index))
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
            .unwrap_or(top_line.saturating_sub(40).max(1))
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
        let local_folds = folded.window(first_byte..last_byte);
        let mut rendered = render_view_with_source_highlighting(
            &self.source[first_byte..last_byte],
            self.rendered_width.saturating_sub(1).max(20),
            true,
            &local_folds,
            show_drawers,
            false,
            self.paragraph_layout,
            self.literals.view(first_byte..last_byte),
        );
        if let Some(row) = org_title_row(
            self,
            self.source_byte_base == 0 && first_byte == 0,
            self.rendered_width.saturating_sub(1).max(20),
        ) {
            prepend_org_title_row(&mut rendered, &row);
        }
        let local_line = anchor_line - first_line + 1;
        let selected = cursor_leading_row
            .filter(|row| first_byte == 0 && *row < leading_unmapped_rows(&rendered.source_lines))
            .or_else(|| rendered.first_row_at_or_after(local_line))
            .unwrap_or(rendered.source_lines.len().saturating_sub(1));
        let screen_offset = self.viewport_preview.as_ref().map_or_else(
            || self.cursor.saturating_sub(self.top),
            ViewportPreview::screen_offset,
        );
        let mut top = selected as isize - screen_offset as isize;
        if self.narrowed_to.is_some() && first_byte == narrowing.start {
            // The rows above the narrowing's first are outside it; the full
            // view keeps its top there too.
            top = top.max(0);
        }
        Some(ViewportPreview {
            lines: rendered.text.lines().map(str::to_owned).collect(),
            source_lines: rendered
                .source_lines
                .into_iter()
                .map(|line| line.map(|line| line + first_line - 1))
                .collect(),
            highlighted_code: std::iter::repeat_with(|| None)
                .take(rendered.code_blocks.len())
                .collect(),
            code_blocks: rendered.code_blocks,
            source_start: first_byte,
            source_end: last_byte,
            render_width: self.rendered_width.saturating_sub(1).max(20),
            cursor: selected,
            top,
            wheel_scrolled: false,
        })
    }

    /// A fold command's `folded` as the change a large buffer stages in the
    /// background, anchored where point lands under them (`landing`), as
    /// when they apply at once; `None` when it changes no fold, or the
    /// buffer is small enough to fold at once.
    fn staged_fold_change(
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

    fn viewport_change(&self, key: KeyEvent) -> Option<(bool, Folds, Option<usize>)> {
        if self.source.len() <= STAGED_FOLD_BYTES
            || self.search().is_some()
            || key.kind == KeyEventKind::Release
        {
            return None;
        }
        if key.modifiers == KeyModifiers::ALT
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
            && !self.tree_only()
        {
            // A nested heading without children falls through to `key`,
            // which says so.
            let folded =
                self.child_folds(self.outline_index_at_cursor(), key.code == KeyCode::Right)?;
            return self.staged_fold_change(folded, FoldLanding::Heading);
        }
        if !key.modifiers.is_empty() {
            return None;
        }
        let mut folded = self.folded.clone();
        match key.code {
            KeyCode::Char('d') => {
                let (show, folded) = self.toggled_drawers();
                Some((show, folded, None))
            }
            KeyCode::Enter | KeyCode::Left | KeyCode::Right => {
                let heading = self.heading_at_cursor()?;
                let offset = heading.offset;
                let source_line = self.view.source_lines.get(heading.row).copied().flatten();
                folded.toggle(offset, fold_key(key.code)).then_some((
                    self.show_drawers,
                    folded,
                    source_line,
                ))
            }
            _ => None,
        }
    }

    fn preview_key(&mut self, key: KeyEvent) -> bool {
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

    fn preview_mouse(&mut self, mouse: MouseEvent) -> bool {
        let click_mark = (mouse.kind == MouseEventKind::Down(MouseButton::Left))
            .then(|| self.current_mark())
            .flatten();
        let height = self.viewport_height();
        let body_start = HEADER_ROWS;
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
            MouseEventKind::Down(MouseButton::Left)
                if (body_start..body_start + height).contains(&(mouse.row as usize)) =>
            {
                let index = preview.top + mouse.row as isize - body_start as isize;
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

    /// Every path that replaces this view with a fresh render of its buffer
    /// (a background render, a `*log*` refresh) calls this once `next.cursor`
    /// is placed: the current line is window state and survives the render.
    fn carry_current_line(&self, next: &mut App) {
        next.current_line_highlight = self.current_line_highlight.carried_to(next.cursor);
    }

    fn adopt_stage(&mut self, mut next: App) {
        // A stage renders the text this buffer read; it keeps its load time.
        next.modified = self.modified;
        next.marks = self.marks.clone();
        next.link_landing = self.link_landing;
        next.link_flash = self.link_flash.clone();
        // A picker opened while the buffer was still loading keeps its
        // panel: the window stays above it.
        next.picker_rows = self.picker_rows;
        next.picker_contents_only = self.picker_contents_only;
        let companion_preview = self.companion_preview;
        next.companion_preview = companion_preview
            || self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.shown);
        let cursor_mark = self.current_mark();
        let source_line = |row: usize| {
            self.view
                .source_lines
                .get(row)
                .copied()
                .flatten()
                .map(|line| line + self.source_line_base)
        };
        // A search stage puts point on the match it was started for.
        let search_landing = self
            .search_stage
            .and_then(|stage| stage.landing)
            .map(|line| line + self.source_line_base);
        let cursor_line = search_landing.or_else(|| {
            self.viewport_preview
                .as_ref()
                .and_then(ViewportPreview::source_line)
                .map(|line| line + self.source_line_base)
                .or_else(|| source_line(self.cursor))
        });
        let origin_line = self.search().and_then(|search| source_line(search.origin));
        let anchor_line = self
            .search()
            .and_then(|search| source_line(search.line_anchor));
        let origin_top_line = self
            .search()
            .and_then(|search| source_line(search.origin_top));
        // The candidate a search started from: a row for text search, an
        // outline item for heading search.
        let origin_candidate_line = self
            .search()
            .filter(|search| search.mode == SearchMode::Lines)
            .and_then(|search| source_line(search.origin_candidate));
        let origin_candidate_heading = self
            .search()
            .filter(|search| search.mode == SearchMode::Headings)
            .and_then(|search| self.outline.get(search.origin_candidate))
            .map(|item| item.offset + self.source_byte_base);
        let selected_heading = self.search().and_then(|search| {
            (search.mode == SearchMode::Headings)
                .then(|| search.matches.get(search.selected))
                .flatten()
                .and_then(|index| self.outline.get(*index))
                .map(|item| item.offset + self.source_byte_base)
        });
        let screen_offset = self.viewport_preview.as_ref().map_or_else(
            || self.cursor.saturating_sub(self.top),
            ViewportPreview::screen_offset,
        );
        let (cursor_leading_row, top_leading_row) = match &self.viewport_preview {
            Some(preview) => (
                preview.leading_cursor_row(),
                (preview.wheel_scrolled && (preview.top.max(0) as usize) < preview.leading_rows())
                    .then_some(preview.top.max(0) as usize),
            ),
            None => (
                (self.cursor < leading_unmapped_rows(&self.view.source_lines))
                    .then_some(self.cursor),
                None,
            ),
        };
        let wheel_top_line = self
            .viewport_preview
            .as_ref()
            .filter(|preview| preview.wheel_scrolled)
            .and_then(ViewportPreview::top_source_line)
            .map(|line| line + self.source_line_base);
        let old_byte_base = self.source_byte_base;
        let new_byte_base = next.source_byte_base;
        let new_source_len = next.source.len();
        let rebase_offset = |offset: usize| {
            offset
                .checked_add(old_byte_base)?
                .checked_sub(new_byte_base)
                .filter(|offset| *offset < new_source_len)
        };
        // The stage's own startup folds (see `App::from_document`) apply to
        // the headings it adds beyond what this buffer showed; the folds
        // this buffer has, the user's included, stay as they are.
        let old_end = old_byte_base + self.source.len();
        let mut folded = self.folded.rebased(rebase_offset);
        folded.merge(&next.folded, |offset| new_byte_base + offset >= old_end);
        let needs_reflow = next.folded != folded
            || next.show_drawers != self.show_drawers
            || next.width != self.width
            || next.height != self.height
            || next.rendered_width != self.frame_layout().rects.body.width;
        next.folded = folded;
        next.narrowed_to = self.narrowed_to.and_then(rebase_offset);
        next.show_drawers = self.show_drawers;
        next.paragraph_layout = self.paragraph_layout;
        next.echo_message = self.echo_message.clone();
        next.header.set_hover(self.header.hover());
        next.recenter = self.recenter;
        if needs_reflow {
            next.outline = buffer_outline_items(
                &next.source,
                next.show_drawers,
                next.major_mode,
                next.source_line_base == 0,
            );
            next.full_plain_lines.clear();
            next.reflow(self.width, self.height);
        }
        let new_line_base = next.source_line_base;
        let row_for_line = |line: Option<usize>, fallback: usize| {
            line.and_then(|line| line.checked_sub(new_line_base))
                .and_then(|line| next.view.first_row_at_or_after(line))
                .unwrap_or(fallback.min(next.view.row_count().saturating_sub(1)))
        };
        next.cursor = cursor_mark
            .filter(|_| search_landing.is_none())
            .and_then(|mark| next.row_for_mark(mark))
            .unwrap_or_else(|| row_for_line(cursor_line, self.cursor));
        next.top = wheel_top_line
            .and_then(|line| line.checked_sub(new_line_base))
            .and_then(|line| next.view.first_row_at_or_after(line))
            .unwrap_or_else(|| {
                next.cursor
                    .saturating_sub(cursor_mark.map_or(screen_offset, |mark| mark.screen_offset))
            });
        let next_leading = if new_byte_base == old_byte_base {
            leading_unmapped_rows(&next.view.source_lines)
        } else {
            0
        };
        if let Some(row) = cursor_leading_row.filter(|row| *row < next_leading) {
            next.cursor = row;
            next.top = row.saturating_sub(screen_offset);
        }
        if let Some(row) = top_leading_row.filter(|row| *row < next_leading) {
            next.top = row;
        }
        if let Some(mut search) = self.search().cloned() {
            search.origin = row_for_line(origin_line, search.origin);
            if let Some(mark) = search.origin_mark {
                search.origin = next.row_for_mark(mark).unwrap_or(search.origin);
            }
            search.origin_top = row_for_line(origin_top_line, search.origin_top);
            search.line_anchor = row_for_line(anchor_line, search.line_anchor);
            search.origin_folded = search
                .origin_folded
                .map(|folded| folded.rebased(rebase_offset));
            search.origin_candidate = if search.mode == SearchMode::Lines {
                row_for_line(origin_candidate_line, search.origin_candidate)
            } else {
                origin_candidate_heading
                    .and_then(|offset| offset.checked_sub(new_byte_base))
                    .and_then(|offset| next.outline.iter().position(|item| item.offset == offset))
                    .unwrap_or(search.origin_candidate)
            };
            search.matches = next.search_candidates(search.mode, &search.query);
            search.selected = if search.mode == SearchMode::Headings {
                selected_heading
                    .and_then(|offset| offset.checked_sub(new_byte_base))
                    .and_then(|offset| {
                        search
                            .matches
                            .iter()
                            .position(|index| next.outline[*index].offset == offset)
                    })
                    .unwrap_or(search.selected.min(search.matches.len().saturating_sub(1)))
            } else {
                search
                    .matches
                    .iter()
                    .position(|row| *row >= next.cursor)
                    .unwrap_or(0)
            };
            if search.mode == SearchMode::Lines {
                (search.selected, search.wrap_start) = rotate_line_matches(
                    &mut search.matches,
                    search.line_anchor,
                    search.selected,
                    search.direction < 0,
                );
            }
            next.set_search(Some(search));
            if search_landing.is_some() {
                let shown = next.search().and_then(|search| {
                    search
                        .matches
                        .get(search.selected)
                        .copied()
                        .map(|row| (search.mode, row))
                });
                if let Some((mode, row)) = shown {
                    next.preview_search_candidate(mode, row);
                }
            }
        }
        next.update_narrow_range();
        if wheel_top_line.is_some() {
            next.top = next
                .top
                .min(next.view.row_count().saturating_sub(next.viewport_height()));
        } else {
            next.keep_point_visible();
        }
        let same_outline = self.source_byte_base == next.source_byte_base
            && self.source.len() == next.source.len()
            && self.show_drawers == next.show_drawers
            && self.outline.len() == next.outline.len()
            && self
                .outline
                .iter()
                .zip(&next.outline)
                .all(|(old, new)| old.offset == new.offset);
        if same_outline {
            next.outline_generation = self.outline_generation;
            next.tree_cache = self.tree_cache.take();
            next.tree_visible = self.tree_visible;
            next.refresh_tree_cache();
        } else if self.tree_cache.is_some() && !self.tree_only() {
            // A partial buffer became complete while its tree was hidden.
            let previous = self.tree_cache.as_ref().unwrap();
            let selected = previous
                .source_anchor(previous.cursor)
                .and_then(rebase_offset);
            let mut tree = next.build_tree();
            tree.state.shown = previous.state.shown;
            tree.state.origin = previous.state.origin;
            tree.state.accepting = previous.state.accepting;
            tree.state.hide_after_accept = previous.state.hide_after_accept;
            tree.cursor = selected
                .and_then(|offset| {
                    tree.offsets
                        .iter()
                        .position(|candidate| *candidate == offset)
                })
                .unwrap_or(0);
            tree.top = tree
                .cursor
                .saturating_sub(previous.cursor.saturating_sub(previous.top));
            next.tree_cache = Some(tree);
        } else if self.tree_only() {
            let selected = self
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.offsets.get(tree.cursor).copied())
                .and_then(rebase_offset);
            let screen_offset = self
                .tree_cache
                .as_ref()
                .map_or(0, |tree| tree.cursor.saturating_sub(tree.top));
            let origin = self.tree_cache.as_ref().and_then(|tree| tree.state.origin);
            let accepting = self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.accepting);
            let hide_after_accept = self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.hide_after_accept);
            next.enter_tree();
            if let Some(search) = self.tree_search() {
                next.set_tree_search(Some(TreeSearch {
                    input_cursor: 0,
                    query: search.query.clone(),
                    matches: Vec::new(),
                    selected: 0,
                    origin_cursor: search.origin_cursor,
                    origin_top: search.origin_top,
                    direction: search.direction,
                }));
                next.refresh_tree_search();
            }
            let tree = next.tree_cache.as_mut().unwrap();
            tree.state.origin = origin;
            tree.state.accepting = accepting;
            tree.state.hide_after_accept = hide_after_accept;
            if let Some(index) = selected.and_then(|offset| {
                tree.offsets
                    .iter()
                    .position(|candidate| *candidate == offset)
            }) {
                tree.cursor = index.clamp(tree.range_start, tree.range_end.saturating_sub(1));
            }
            tree.top = tree
                .cursor
                .saturating_sub(screen_offset)
                .max(tree.range_start);
        }
        next.companion_preview = companion_preview;
        self.carry_current_line(&mut next);
        *self = next;
    }

    fn frame_layout(&self) -> window::FrameLayout {
        self.layout_for_size(ScreenSize {
            width: self.width,
            height: self.height,
        })
    }

    fn layout_for_size(&self, size: ScreenSize) -> window::FrameLayout {
        let external_menu = self.picker_rows.is_some();
        window::FrameLayout::with_tree(
            size,
            window::PanelRequest {
                active: self.search().is_some() || self.tree_search().is_some() || external_menu,
                rows: self
                    .picker_rows
                    .unwrap_or_else(|| self.search_rows_for_height(size.height)),
            },
            1,
            !(external_menu && self.picker_contents_only)
                && (self.companion_preview
                    || self
                        .tree_cache
                        .as_ref()
                        .is_some_and(|tree| tree.state.shown)),
        )
        .focused(self.tree_only())
    }

    fn viewport_height(&self) -> usize {
        self.frame_layout().rects.body.height
    }

    fn search_rows(&self) -> usize {
        self.search_rows_for_height(self.height)
    }

    fn search_rows_for_height(&self, height: usize) -> usize {
        match self.search() {
            Some(search) if search.mode == SearchMode::Headings => {
                fixed_panel_rows(height, height / 2)
            }
            Some(_) => line_search_result_rows(height),
            None => 0,
        }
    }

    /// Whether the view was styled with the active theme and the session's
    /// heading display.
    fn styled_as_session(&self) -> bool {
        self.theme_generation == faces::generation()
            && self.paragraph_layout.headings() == crate::render::heading_display()
    }

    /// Renders the view again at its size if it was styled with another
    /// theme or heading display than the session's. A swap is a user
    /// action: the one synchronous render is its cost; frames without one
    /// compare two numbers.
    fn restyle(&mut self) -> bool {
        if self.styled_as_session() {
            return false;
        }
        self.viewport_preview = None;
        self.reflow(self.width, self.height);
        true
    }

    fn reflow(&mut self, width: usize, height: usize) {
        let body_width = self
            .layout_for_size(ScreenSize { width, height })
            .rects
            .body
            .width;
        let render_width = body_width.saturating_sub(1).max(20);
        self.rendered_width = body_width;
        self.rendered_height = height;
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
            },
            &mut self.view,
        );
        self.fallback_unreported = self
            .view
            .fallback
            .is_some_and(|refused| refused.offset.is_some());
        if let Some(row) = org_title_row(self, self.source_byte_base == 0, render_width) {
            prepend_org_title_row(&mut self.view, &row);
        }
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
        self.prefetch_top = usize::MAX;
        self.prefetch_cursor = 0;
        self.view.index_rows();
        self.layout_matches = None;
        self.hovered_link = None;
        self.cursor = self.cursor.min(self.view.row_count().saturating_sub(1));
        if let Some((mode, query)) = self.search().map(|s| (s.mode, s.query.clone())) {
            if mode == SearchMode::Lines {
                let mut matches = self.search_candidates(mode, &query);
                let selected = matches
                    .iter()
                    .position(|row| *row >= self.cursor)
                    .unwrap_or(0);
                if let Some(row) = matches.get(selected) {
                    self.cursor = *row;
                }
                let origin = anchor_line
                    .and_then(|line| self.view.first_row_at_or_after(line))
                    .unwrap_or(self.search().unwrap().line_anchor);
                let reverse = self.search().unwrap().direction < 0;
                let (selected, wrap_start) =
                    rotate_line_matches(&mut matches, origin, selected, reverse);
                let search = self.search_mut().unwrap();
                search.matches = matches;
                search.selected = selected;
                search.wrap_start = wrap_start;
                search.line_anchor = origin;
            } else if let Some(item) = self.search().and_then(|s| s.matches.get(s.selected)) {
                let offset = self.outline[*item].offset;
                if let Some(heading) = self.view.headings.iter().find(|h| h.offset == offset) {
                    self.cursor = heading.row;
                }
            }
        }
        self.update_narrow_range();
        self.keep_point_visible();
        self.refresh_tree_cache();
        if self.tree_only() {
            self.prepare_tree_rows();
        }
    }

    fn record_resize(&mut self, width: usize, height: usize) {
        // Keep the last complete view until the background stage for this
        // geometry arrives. The old rows are clipped during presentation.
        self.width = width;
        self.height = height;
        self.prefetch_top = usize::MAX;
        self.prefetch_cursor = 0;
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
                self.rendered_width.saturating_sub(1).max(20),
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
            .fold(false, |changed, cache| cache.poll() || changed);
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

    /// Open the headings and elements that hide a line matching `query`;
    /// the matching source lines (local, one-based) in document order.
    fn reveal_line_matches(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() || self.folded.is_empty() {
            return Vec::new();
        }
        if self.full_plain_lines.is_empty() {
            self.full_view = render_view_with_layout(
                &self.source,
                self.rendered_width.saturating_sub(1).max(20),
                false,
                &Folds::new(),
                self.show_drawers,
                self.paragraph_layout,
                self.literals.view(0..self.source.len()),
            );
            self.full_plain_lines = self.full_view.text.lines().map(str::to_owned).collect();
            self.full_matches = None;
        }
        let matcher = Orderless::new(query);
        let mut matched_lines = Vec::new();
        let mut matched_rows = Vec::new();
        let mut headings = self.full_view.headings.iter().peekable();
        let mut ancestors: Vec<&HeadingRow> = Vec::new();
        // A longer query scans only the rows the last one matched.
        let previous = self.full_matches.take();
        let all: Vec<usize>;
        let candidates = match previous
            .as_ref()
            .and_then(|rows| rows.candidates_for(query))
        {
            Some(rows) => rows,
            None => {
                all = (0..self.full_plain_lines.len()).collect();
                &all
            }
        };
        for &row in candidates {
            let line = &self.full_plain_lines[row];
            while headings.peek().is_some_and(|heading| heading.row <= row) {
                let heading = headings.next().unwrap();
                while ancestors
                    .last()
                    .is_some_and(|parent| parent.level >= heading.level)
                {
                    ancestors.pop();
                }
                ancestors.push(heading);
            }
            if matcher.matches(line.as_str()) {
                matched_rows.push(row);
                // The match is in the innermost heading's body.
                let innermost = ancestors.len().saturating_sub(1);
                for (depth, heading) in ancestors.iter().enumerate() {
                    if heading.row < row {
                        self.folded.reveal(heading.offset, depth == innermost);
                    }
                }
                if let Some(line) = self.full_view.source_lines.get(row).copied().flatten() {
                    matched_lines.push(line);
                }
            }
        }
        self.full_matches = Some(MatchedRows::new(query, matched_rows));
        self.reveal_folded_elements(&matched_lines);
        matched_lines
    }

    /// Open every folded list item, block or drawer that hides one of these
    /// source lines (local, one-based); whether any opened. Nested elements
    /// that hide the line all open; an element whose first line it is stays
    /// folded.
    fn reveal_folded_elements(&mut self, lines: &[usize]) -> bool {
        let items = crate::render::folded_elements(&self.source, &self.folded);
        let mut opened = false;
        for (item, hidden) in items {
            let hides = lines.iter().any(|line| {
                self.source_line_offsets
                    .get(line.wrapping_sub(1))
                    .is_some_and(|offset| hidden.contains(offset))
            });
            if hides {
                opened |= self.folded.remove(&item);
            }
        }
        opened
    }

    /// Put the cursor on `line` in the current view before a background render
    /// with no quick preview, so the render lands with that line selected
    /// rather than whatever follows a newly folded cursor line.
    fn select_line_for_stage(&mut self, line: usize) {
        if let Some(row) = self.view.row_for_line(line) {
            self.cursor = row;
            self.keep_point_visible();
        }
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
        let source_offset = *self.source_line_offsets.get(local_line.checked_sub(1)?)?;
        let heading = self
            .outline
            .partition_point(|item| item.offset <= source_offset)
            .checked_sub(1)
            .and_then(|index| self.outline.get(index));
        let (heading_offset, line_in_heading) = if let Some(heading) = heading {
            let heading_line = self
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
        self.mark_at(self.cursor, self.top)
    }

    /// The source line and column `M-RET` opens: the clicked character when
    /// point is still on the clicked row, else `line` at column 1.
    fn editor_position(&self, line: usize) -> (usize, usize) {
        let mark_line = self.current_mark().map(|mark| mark.source_line);
        self.point_column
            .filter(|(clicked_mark_line, _, _)| Some(*clicked_mark_line) == mark_line)
            .map_or((line, 1), |(_, line, column)| (line, column))
    }

    fn set_editor_column_from_click(&mut self, row: usize, screen_column: usize) {
        self.point_column = None;
        let Some(mark) = self.mark_at(row, self.top) else {
            return;
        };
        if row >= self.view.row_count() {
            return;
        }
        let display = self.view.plain_row(row);
        let fragment = display.trim();
        if fragment.is_empty() {
            return;
        }
        // The clicked character of the displayed row.
        let leading_bytes = display.len() - display.trim_start().len();
        let display_start = visible_width(&display[..leading_bytes]);
        let clicked = screen_column.saturating_sub(display_start);
        let mut width = 0;
        let mut clicked_byte = fragment.len();
        for (index, ch) in fragment.char_indices() {
            if width >= clicked {
                clicked_byte = index;
                break;
            }
            width += ch.width().unwrap_or(0);
        }
        // A reflowed row joins the lines from its first source line to the
        // mark's line. Walk its words through those lines in order, so the
        // clicked word names its own source line.
        let last = mark.source_line.saturating_sub(self.source_line_base);
        let first = self
            .view
            .source_first_lines
            .get(row)
            .copied()
            .flatten()
            .filter(|first| *first <= last)
            .unwrap_or(last);
        let raw_line = |local: usize| -> Option<&str> {
            let start = *self.source_line_offsets.get(local.checked_sub(1)?)?;
            let end = self
                .source_line_offsets
                .get(local)
                .copied()
                .unwrap_or(self.source.len());
            Some(self.source.get(start..end)?.trim_end_matches(['\r', '\n']))
        };
        let mut line = first;
        let mut searched_from = 0;
        let mut found = None;
        for (word_start, word) in fragment
            .split_whitespace()
            .map(|word| (word.as_ptr() as usize - fragment.as_ptr() as usize, word))
        {
            let position = loop {
                let Some(raw) = raw_line(line) else {
                    break None;
                };
                if let Some(offset) = raw.get(searched_from..).and_then(|rest| rest.find(word)) {
                    break Some(searched_from + offset);
                }
                if line >= last {
                    break None;
                }
                line += 1;
                searched_from = 0;
            };
            let Some(position) = position else {
                return;
            };
            searched_from = position + word.len();
            if clicked_byte < word_start + word.len() {
                found = Some((line, position + clicked_byte.saturating_sub(word_start)));
                break;
            }
            found = Some((line, position + word.len()));
        }
        let Some((line, byte)) = found else {
            return;
        };
        let Some(raw) = raw_line(line) else {
            return;
        };
        let column = raw.get(..byte).map_or(1, |text| text.chars().count() + 1);
        self.point_column = Some((mark.source_line, line + self.source_line_base, column));
    }

    fn local_line_for_mark(&self, mark: Mark) -> Option<usize> {
        if let Some(offset) = mark
            .heading_offset
            .and_then(|offset| offset.checked_sub(self.source_byte_base))
        {
            if let Ok(index) = self
                .outline
                .binary_search_by_key(&offset, |item| item.offset)
            {
                let heading_line = self
                    .source_line_offsets
                    .partition_point(|start| *start <= offset);
                if let Some(line) = heading_line.checked_add(mark.line_in_heading) {
                    if let Some(&line_offset) = self.source_line_offsets.get(line.saturating_sub(1))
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
            .filter(|line| *line > 0 && *line <= self.source_line_offsets.len())
    }

    fn row_for_mark(&self, mark: Mark) -> Option<usize> {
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
        let target_offset = self.source_line_offsets[local_line - 1];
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
        if self.marks.last() == Some(&mark) {
            return;
        }
        if self.marks.len() == 64 {
            self.marks.remove(0);
        }
        self.marks.push(mark);
    }

    fn push_mark_if_point_changed(&mut self, before: Option<Mark>) {
        if let Some(before) = before {
            if self.current_mark().is_some_and(|after| {
                after.source_line != before.source_line || after.visual_row != before.visual_row
            }) {
                self.push_mark(before);
            }
        }
    }

    fn mark_is_current(&self, mark: Mark) -> bool {
        self.current_mark().is_some_and(|current| {
            current.source_line == mark.source_line && current.visual_row == mark.visual_row
        })
    }

    fn discard_current_mark(&mut self) {
        if self.marks.last().copied().is_some_and(|mark| {
            self.link_landing.is_some_and(|landing| {
                landing.source_line == mark.source_line && landing.visual_row == mark.visual_row
            }) && self.mark_is_current(mark)
        }) {
            self.marks.pop();
            self.link_landing = None;
        }
    }

    fn record_link_landing(&mut self) {
        if let Some(mark) = self.current_mark() {
            self.push_mark(mark);
            self.link_landing = Some(mark);
        }
    }

    fn pulse_link_target(&mut self, target: &str) {
        self.link_flash = self.current_mark().and_then(|mark| {
            let local_line = self.local_line_for_mark(mark)?;
            let search = target.rsplit_once("::").map_or(target, |(_, part)| part);
            let heading_title = (search.starts_with("id:") || search.starts_with('#'))
                .then(|| {
                    let offset = self.source_line_offsets[local_line - 1];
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
            .current_mark()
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
        let changed = before.is_some_and(|mark| !self.mark_is_current(mark));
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
        let before = self.current_mark();
        navigate(self);
        self.push_mark_if_point_changed(before);
    }

    fn reveal_mark_ancestors(&mut self, local_line: usize) {
        let target_offset = self.source_line_offsets[local_line - 1];
        let mut unfold = false;
        let outline_end = self
            .outline
            .partition_point(|heading| heading.offset <= target_offset);
        let mut next = outline_end.checked_sub(1);
        // The innermost heading holds the target in its body, unless the
        // target is the heading line itself.
        let mut own_body = next.is_some_and(|index| self.outline[index].offset < target_offset);
        while let Some(index) = next {
            unfold |= self.folded.reveal(self.outline[index].offset, own_body);
            own_body = false;
            next = self.outline[index].parent;
        }
        unfold |= self.reveal_folded_elements(&[local_line]);
        if unfold {
            self.reflow(self.width, self.height);
        }
    }

    fn pop_mark(&mut self) -> bool {
        let Some(mark) = self.marks.pop() else {
            return false;
        };
        let Some(local_line) = self.local_line_for_mark(mark) else {
            self.marks.push(mark);
            return false;
        };
        self.set_tree_only(false);
        self.set_tree_search(None);
        self.set_search(None);
        self.viewport_preview = None;
        self.reveal_mark_ancestors(local_line);
        if self.row_for_mark(mark).is_none() && !self.show_drawers {
            self.set_show_drawers(true);
            self.reveal_mark_ancestors(local_line);
        }
        if let Some(row) = self.row_for_mark(mark) {
            if self.link_landing.is_some_and(|landing| {
                landing.source_line == mark.source_line && landing.visual_row == mark.visual_row
            }) {
                self.link_landing = None;
            }
            let (start, end) = self.content_range();
            if row < start || row >= end {
                self.widen_content();
            }
            self.cursor = row;
            self.top = self.clamp_top(
                row.saturating_sub(
                    mark.screen_offset
                        .min(self.viewport_height().saturating_sub(1)),
                ),
            );
            return true;
        }
        self.marks.push(mark);
        false
    }

    fn select_heading(&mut self, offset: usize) {
        if let Some(heading) = self.shown_heading(offset) {
            self.cursor = heading.row;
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
        let source_offset = self.source_line_offsets[source_line - 1];
        if self
            .source_blocks
            .partition_point(|(start, _)| *start <= source_offset)
            .checked_sub(1)
            .and_then(|index| self.source_blocks.get(index))
            .is_some_and(|(_, end)| source_offset < *end)
        {
            return false;
        }
        let raw_line = |index: usize| {
            let start = self.source_line_offsets[index];
            let end = self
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
                    .filter(|next| *next < self.source_line_offsets.len())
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
                    self.cursor = row;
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
        let Some(offset) = self.heading_at_cursor().map(|heading| heading.offset) else {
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
        let Some(elements) = self.major_mode.elements() else {
            return CycleAt::Message("No outline for this buffer");
        };
        let line = self
            .view
            .source_first_lines
            .get(self.cursor)
            .copied()
            .flatten()
            .and_then(|line| self.source_line_offsets.get(line.checked_sub(1)?).copied());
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
                    self.cursor = row;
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

    /// Rows matching `query`, within the narrowed subtree when narrowed.
    fn matches(&self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        let (start, end) = self.content_range();
        let matcher = Orderless::new(query);
        self.view
            .plain_rows()
            .enumerate()
            .take(end)
            .skip(start)
            .filter(|(_, line)| matcher.matches(*line))
            .map(|(row, _)| row)
            .collect()
    }

    /// [`App::matches`] for a search key: a query that only extends the last
    /// one scans the rows that matched it.
    fn line_matches(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        let range = self.content_range();
        let previous = self
            .layout_matches
            .take()
            .filter(|(scanned, _)| *scanned == range);
        let rows = match previous
            .as_ref()
            .and_then(|(_, rows)| rows.candidates_for(query))
        {
            Some(candidates) => {
                let matcher = Orderless::new(query);
                candidates
                    .iter()
                    .copied()
                    .filter(|row| matcher.matches(self.view.plain_row(*row)))
                    .collect()
            }
            None => self.matches(query),
        };
        self.layout_matches = Some((range, MatchedRows::new(query, rows.clone())));
        rows
    }

    /// Whether the outline item at `index` lies in the narrowed subtree, or
    /// the document is not narrowed.
    fn outline_item_in_narrowing(&self, index: usize) -> bool {
        let Some(root) = self.narrowed_to else {
            return true;
        };
        let mut next = Some(index);
        while let Some(index) = next {
            if self.outline[index].offset == root {
                return true;
            }
            next = self.outline[index].parent;
        }
        false
    }

    fn search_candidates(&self, mode: SearchMode, query: &str) -> Vec<usize> {
        match mode {
            SearchMode::Lines if query.is_empty() => Vec::new(),
            SearchMode::Lines => self.matches(query),
            SearchMode::Headings => {
                let matcher = Orderless::new(query);
                self.outline
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| self.outline_item_in_narrowing(*index))
                    .filter(|(_, item)| matcher.matches(item.path.as_str()))
                    .map(|(index, _)| index)
                    .collect()
            }
        }
    }

    fn start_search(&mut self, direction: i8) {
        let origin = self.cursor;
        let origin_mark = self.current_mark();
        self.set_search(Some(Search {
            mode: SearchMode::Lines,
            query: String::new(),
            input_cursor: 0,
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: origin,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            direction,
            matches: self.search_candidates(SearchMode::Lines, ""),
            selected: 0,
            wrap_start: 0,
        }));
        self.keep_point_visible();
    }

    fn start_outline_search(&mut self) {
        let origin = self.cursor;
        let origin_mark = self.current_mark();
        let current = self.heading_at_cursor().map(|heading| heading.offset);
        let outline_index = current
            .and_then(|offset| self.outline.iter().position(|item| item.offset == offset))
            .unwrap_or(0);
        let matches = self.search_candidates(SearchMode::Headings, "");
        // `matches` holds outline indices, filtered to a narrowed subtree;
        // the selection is a position in it.
        let selected = matches
            .iter()
            .position(|&index| index == outline_index)
            .unwrap_or(0);
        self.set_search(Some(Search {
            mode: SearchMode::Headings,
            query: String::new(),
            input_cursor: 0,
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: outline_index,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            direction: 1,
            matches,
            selected,
            wrap_start: 0,
        }));
        self.keep_point_visible();
    }

    fn edit_search(&mut self, key: KeyEvent) {
        let mut changed = false;
        if key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::META)
        {
            if search_ui::selection_key_wrap(key) {
                self.move_search_match(search_ui::selection_key_direction(key).unwrap(), true);
                return;
            }
            let search = self.search_mut().unwrap();
            match key.code {
                KeyCode::Char('b') => {
                    search.input_cursor = previous_word_start(&search.query, search.input_cursor);
                }
                KeyCode::Char('f') => {
                    search.input_cursor = next_word_end(&search.query, search.input_cursor);
                }
                KeyCode::Char('d') => {
                    let end = next_word_end(&search.query, search.input_cursor);
                    if end > search.input_cursor {
                        let from = char_to_byte(&search.query, search.input_cursor);
                        let to = char_to_byte(&search.query, end);
                        search.query.replace_range(from..to, "");
                        changed = true;
                    }
                }
                KeyCode::Char('c' | 'l' | 'u') => {
                    let case = match key.code {
                        KeyCode::Char('c') => WordCase::Capitalize,
                        KeyCode::Char('l') => WordCase::Lower,
                        _ => WordCase::Upper,
                    };
                    if let Some(cursor) =
                        change_next_word_case(&mut search.query, search.input_cursor, case)
                    {
                        search.input_cursor = cursor;
                        changed = true;
                    }
                }
                _ => {}
            }
        } else if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('s') => {
                    self.search_direction(1);
                }
                KeyCode::Char('r') => {
                    self.search_direction(-1);
                }
                KeyCode::Char('n') => self.move_search_match(1, false),
                KeyCode::Char('p') => self.move_search_match(-1, false),
                KeyCode::Char('a') => self.search_mut().unwrap().input_cursor = 0,
                KeyCode::Char('e') => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor = search.query.chars().count();
                }
                KeyCode::Char('b') => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor = search.input_cursor.saturating_sub(1);
                }
                KeyCode::Char('f') => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor =
                        (search.input_cursor + 1).min(search.query.chars().count());
                }
                KeyCode::Char('k') => {
                    let search = self.search_mut().unwrap();
                    search
                        .query
                        .truncate(char_to_byte(&search.query, search.input_cursor));
                    changed = true;
                }
                KeyCode::Char('u') => {
                    let search = self.search_mut().unwrap();
                    search.query.clear();
                    search.input_cursor = 0;
                    changed = true;
                }
                KeyCode::Char('w') => {
                    let search = self.search_mut().unwrap();
                    let prefix: Vec<char> =
                        search.query.chars().take(search.input_cursor).collect();
                    let mut start = prefix.len();
                    while start > 0 && prefix[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    while start > 0 && !prefix[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    let from = char_to_byte(&search.query, start);
                    let to = char_to_byte(&search.query, search.input_cursor);
                    search.query.replace_range(from..to, "");
                    search.input_cursor = start;
                    changed = true;
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc => {
                    self.cancel_search();
                }
                KeyCode::Enter => {
                    self.land_search_stage();
                    if let Some(search) = self.take_search() {
                        self.push_mark_if_point_changed(search.origin_mark);
                        // The window has its full height again: a heading
                        // is placed for it as any jump is.
                        if search.mode == SearchMode::Headings {
                            self.place_jump();
                        } else {
                            self.keep_point_visible();
                        }
                    }
                }
                KeyCode::Down => self.move_search_match(1, false),
                KeyCode::Tab if self.search().unwrap().mode == SearchMode::Lines => {
                    changed = self.complete_selected_search_word();
                }
                KeyCode::Tab => self.move_search_match(1, false),
                KeyCode::Up | KeyCode::BackTab => self.move_search_match(-1, false),
                KeyCode::PageDown => {
                    self.move_search_match(half_page(self.search_rows()) as isize, false)
                }
                KeyCode::PageUp => {
                    self.move_search_match(-(half_page(self.search_rows()) as isize), false)
                }
                KeyCode::Left | KeyCode::Home => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor = if key.code == KeyCode::Home {
                        0
                    } else {
                        search.input_cursor.saturating_sub(1)
                    };
                }
                KeyCode::Right | KeyCode::End => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor = if key.code == KeyCode::End {
                        search.query.chars().count()
                    } else {
                        (search.input_cursor + 1).min(search.query.chars().count())
                    };
                }
                KeyCode::Backspace | KeyCode::Delete => {
                    let search = self.search_mut().unwrap();
                    let start = if key.code == KeyCode::Backspace {
                        search.input_cursor.saturating_sub(1)
                    } else {
                        search.input_cursor
                    };
                    let end = if key.code == KeyCode::Backspace {
                        search.input_cursor
                    } else {
                        (search.input_cursor + 1).min(search.query.chars().count())
                    };
                    if start < end {
                        let from = char_to_byte(&search.query, start);
                        let to = char_to_byte(&search.query, end);
                        search.query.replace_range(from..to, "");
                        search.input_cursor = start;
                        changed = true;
                    }
                }
                KeyCode::Char(_) if typed_char(key).is_some() => {
                    let search = self.search_mut().unwrap();
                    let at = char_to_byte(&search.query, search.input_cursor);
                    search.query.insert(at, typed_char(key).unwrap());
                    search.input_cursor += 1;
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.refresh_search();
        }
    }

    fn refresh_search(&mut self) {
        let Some(search) = self.search() else { return };
        let (mode, query, origin, direction) = (
            search.mode,
            search.query.clone(),
            if search.mode == SearchMode::Lines {
                search.line_anchor
            } else {
                search.origin_candidate
            },
            search.direction,
        );
        let mut staged = false;
        if mode == SearchMode::Lines {
            if let Some(original_folds) = self.search().and_then(|s| s.origin_folded.clone()) {
                // A newer key supersedes the stage in flight: the layout
                // shown is the one it started from.
                if self.search_stage.take().is_some() {
                    if let Some((show_drawers, displayed)) = self.pending_view.take() {
                        self.stage_show_drawers(show_drawers);
                        self.folded = displayed;
                    }
                    self.stage_drop = true;
                }
                self.stage_start = None;
                let displayed = std::mem::replace(&mut self.folded, original_folds);
                let matched_lines = self.reveal_line_matches(&query);
                if self.folded != displayed {
                    if self.source.len() > STAGED_FOLD_BYTES {
                        // The new layout renders in the background; the
                        // one shown stays until it lands.
                        let revealed = std::mem::replace(&mut self.folded, displayed);
                        let landing = self.landing_match_line(&matched_lines, origin, direction);
                        self.stage_start = Some((self.show_drawers, revealed, landing));
                        staged = true;
                    } else {
                        self.reflow(self.width, self.height);
                    }
                }
            }
        }
        self.select_search_match(staged);
    }

    /// The source line of the match a search selects first from `origin`
    /// (a row) in `direction`, among the matching `lines` of the whole
    /// document: what the selection is once the layout shows them.
    fn landing_match_line(&self, lines: &[usize], origin: usize, direction: i8) -> Option<usize> {
        let origin_line = self.view.source_lines.get(origin).copied().flatten();
        let (Some(first), Some(last)) = (lines.first().copied(), lines.last().copied()) else {
            return origin_line;
        };
        Some(match origin_line {
            None => first,
            Some(origin_line) if direction < 0 => lines
                .iter()
                .rev()
                .copied()
                .find(|line| *line <= origin_line)
                .unwrap_or(last),
            Some(origin_line) => lines
                .iter()
                .copied()
                .find(|line| *line >= origin_line)
                .unwrap_or(first),
        })
    }

    /// List the matches of the search's query in the layout shown and select
    /// one from the search's anchor; unless `staged` (the layout that shows
    /// the match is still rendering), put point on it.
    fn select_search_match(&mut self, staged: bool) {
        let Some(search) = self.search() else { return };
        let (mode, query, origin, direction) = (
            search.mode,
            search.query.clone(),
            if search.mode == SearchMode::Lines {
                search.line_anchor
            } else {
                search.origin_candidate
            },
            search.direction,
        );
        let mut matches = if mode == SearchMode::Lines {
            self.line_matches(&query)
        } else {
            self.search_candidates(mode, &query)
        };
        let selected = initial_search_selection(&matches, origin, direction < 0);
        let (selected, wrap_start) = if mode == SearchMode::Lines {
            rotate_line_matches(&mut matches, origin, selected, direction < 0)
        } else {
            (selected, 0)
        };
        let search = self.search_mut().unwrap();
        search.matches = matches;
        search.selected = selected;
        search.wrap_start = wrap_start;
        search.rebase_if_wrapped();
        if staged {
            return;
        }
        if let Some(candidate) = search.matches.get(search.selected).copied() {
            self.preview_search_candidate(mode, candidate);
        } else if mode == SearchMode::Lines && query.is_empty() {
            self.cursor = self.search().unwrap().origin;
            self.keep_point_visible();
        }
    }

    /// Show the layout a pending search stage renders now, on the UI
    /// thread, and drop the stage: the keys that step through matches and
    /// `RET` act on the match list and point of the layout that shows them.
    fn land_search_stage(&mut self) {
        let started = self.search_stage.take().is_some();
        let queued = self.stage_start.take();
        if !started && queued.is_none() {
            return;
        }
        if let Some((_, revealed, _)) = queued {
            self.folded = revealed;
        }
        self.pending_view = None;
        self.stage_drop = started;
        self.reflow(self.width, self.height);
        self.select_search_match(false);
    }

    fn preview_search_candidate(&mut self, mode: SearchMode, candidate: usize) {
        match mode {
            SearchMode::Lines => {
                self.cursor = candidate;
                self.center_search_match();
            }
            SearchMode::Headings => self.preview_outline_candidate(candidate),
        }
    }

    fn preview_outline_candidate(&mut self, candidate: usize) {
        if self.outline[candidate].preamble {
            self.cursor = 0;
            self.place_jump();
            return;
        }
        let item_offset = self.outline[candidate].offset;
        let mut changed = false;
        let mut ancestor = self.outline[candidate].parent;
        while let Some(index) = ancestor {
            changed |= self.folded.reveal(self.outline[index].offset, false);
            ancestor = self.outline[index].parent;
        }
        if changed {
            self.reflow(self.width, self.height);
        }
        self.select_heading(item_offset);
        self.place_jump();
    }

    /// Center a search match, even near the end of the file, without
    /// scrolling out of the narrowed subtree.
    fn center_search_match(&mut self) {
        self.center_point(true);
    }

    fn move_search_match(&mut self, amount: isize, wrap: bool) {
        self.land_search_stage();
        let Some(search) = self.search_mut() else {
            return;
        };
        if !search.step(amount, wrap) {
            return;
        }
        search.rebase_if_wrapped();
        let candidate = search.matches[search.selected];
        let mode = search.mode;
        self.preview_search_candidate(mode, candidate);
    }

    fn complete_selected_search_word(&mut self) -> bool {
        let Some(search) = self.search() else {
            return false;
        };
        let Some(&candidate) = search.matches.get(search.selected) else {
            return false;
        };
        let content = self.view.plain_row(candidate).to_owned();
        let search = self.search_mut().unwrap();
        let Some(cursor) = complete_search_word(&mut search.query, search.input_cursor, &content)
        else {
            return false;
        };
        search.input_cursor = cursor;
        true
    }

    fn search_direction(&mut self, direction: i8) {
        self.land_search_stage();
        let Some(search) = self.search_mut() else {
            return;
        };
        let changed = search.direction != direction;
        if changed && search.mode == SearchMode::Lines {
            search.line_anchor = search
                .matches
                .get(search.selected)
                .copied()
                .unwrap_or(search.line_anchor);
            (search.selected, search.wrap_start) = switch_line_match_direction(
                &mut search.matches,
                search.line_anchor,
                search.selected,
                search.wrap_start,
                search.direction < 0,
            );
            search.direction = direction;
            if let Some(candidate) = search.matches.get(search.selected).copied() {
                self.preview_search_candidate(SearchMode::Lines, candidate);
            }
        } else {
            search.direction = direction;
            self.move_search_match(direction as isize, false);
        }
    }

    fn cancel_search(&mut self) {
        if let Some(search) = self.take_search() {
            // The layout shown: the one a stage in flight started from.
            if self.search_stage.take().is_some() {
                if let Some((show_drawers, displayed)) = self.pending_view.take() {
                    self.stage_show_drawers(show_drawers);
                    self.folded = displayed;
                }
                self.stage_drop = true;
            }
            self.stage_start = None;
            if let Some(folded) = search.origin_folded {
                if self.folded != folded {
                    self.folded = folded;
                    self.reflow(self.width, self.height);
                }
            }
            self.cursor = search.origin;
            self.top = search.origin_top;
        }
    }

    fn active_query(&self) -> &str {
        self.search()
            .filter(|search| search.mode == SearchMode::Lines)
            .map_or("", |search| search.query.as_str())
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
                        self.cursor = row;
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

    fn mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.tree_only() {
            return self.tree_mouse(mouse);
        }
        if mouse.kind != MouseEventKind::Moved {
            self.recenter.reset();
        }
        let body_start = HEADER_ROWS;
        let viewport = self.viewport_height();
        let body_end = body_start + viewport;
        // Search results start where `draw` paints them, below the prompt.
        let results_row = PanelRows::after_viewport(body_start, viewport, self.height).results;
        let y = mouse.row as usize;
        let link = self.link_at(mouse);
        match mouse.kind {
            MouseEventKind::Moved => return self.update_hover(mouse),
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                self.echo_message = None;
                self.hovered_link = None;
                let amount = wheel_direction(mouse.kind).unwrap();
                if y >= body_end && self.search().is_some() {
                    let rows = self.search_rows();
                    if self
                        .search_mut()
                        .unwrap()
                        .mouse(mouse.kind, y, results_row, rows)
                    {
                        self.search_mut().unwrap().rebase_if_wrapped();
                        let search = self.search().unwrap();
                        let candidate = search.matches[search.selected];
                        let mode = search.mode;
                        self.preview_search_candidate(mode, candidate);
                    }
                } else {
                    self.scroll(amount);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A click is a position too: the hover follows it.
                self.update_hover(mouse);
                if let Some(target) = link {
                    self.echo_message = Some(Echo::from(match self.follow_link(&target) {
                        Ok(()) => format!("Opened {target}"),
                        Err(error) => format!("Link failed: {error}"),
                    }));
                    return true;
                }
                self.echo_message = None;
                if (body_start..body_end).contains(&y) {
                    let row = self.top + y - body_start;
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
                                self.cursor = row;
                                self.keep_point_visible();
                            }
                        } else {
                            let before = self.current_mark();
                            self.cursor = row;
                            self.keep_point_visible();
                            self.set_editor_column_from_click(row, mouse.column as usize);
                            self.push_mark_if_point_changed(before);
                        }
                    }
                } else if self.search().is_some()
                    && y >= results_row
                    && y < self.height.saturating_sub(1)
                {
                    let rows = self.search_rows();
                    if self
                        .search_mut()
                        .unwrap()
                        .mouse(mouse.kind, y, results_row, rows)
                    {
                        self.search_mut().unwrap().rebase_if_wrapped();
                        let search = self.search().unwrap();
                        let candidate = search.matches[search.selected];
                        let mode = search.mode;
                        self.preview_search_candidate(mode, candidate);
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// The one hover update: the link under the pointer (or none) is
    /// highlighted and its target echoed. Motion and clicks both call it.
    /// Returns true when the highlight or the echo changed.
    fn update_hover(&mut self, mouse: MouseEvent) -> bool {
        let hit = self.link_hit_at(mouse);
        let hovered = hit.as_ref().map(|hit| (hit.row, hit.start, hit.end));
        let next = hit.as_ref().map(|hit| Echo::transient(hit.target.clone()));
        let changed = self.echo_message != next || self.hovered_link != hovered;
        self.echo_message = next;
        self.hovered_link = hovered;
        changed
    }

    fn link_at(&self, mouse: MouseEvent) -> Option<String> {
        self.link_hit_at(mouse).map(|hit| hit.target)
    }

    fn hovering_link(&self) -> bool {
        self.hovered_link.is_some() || self.header.hover().is_some()
    }

    fn link_hit_at(&self, mouse: MouseEvent) -> Option<LinkHit> {
        let y = mouse.row as usize;
        let body_start = HEADER_ROWS;
        if !(body_start..body_start + self.viewport_height()).contains(&y) {
            return None;
        }
        let row = self.top + y - body_start;
        let col = mouse.column as usize;
        self.view
            .links_on(row)
            .iter()
            .find(|hit| col >= hit.start && col < hit.end)
            .map(|hit| self.link_hit(hit))
    }

    /// A drawn link as the pointer and link following read it.
    fn link_hit(&self, hit: &crate::render::RowLink) -> LinkHit {
        LinkHit {
            row: hit.row,
            start: hit.start,
            end: hit.end,
            target: hit.drawn.target_text(&self.source),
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

    fn follow_link(&self, target: &str) -> io::Result<()> {
        follow_link_from_path(&self.path, target)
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
    fn header_entry(&self, _anchor: HeaderAnchor) -> Option<usize> {
        self.contents_outline_index()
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

impl App {
    #[cfg(test)]
    fn draw(&mut self, canvas: &mut Canvas) -> io::Result<()> {
        self.draw_in(canvas, self.frame_layout())
    }

    fn draw_in(&mut self, canvas: &mut Canvas, layout: window::FrameLayout) -> io::Result<()> {
        window::draw_windows(self, canvas, layout, Instant::now())
    }

    fn draw_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        // Resize events own geometry changes. Painting must not parse and
        // reflow a document as a side effect of querying terminal size.
        let cols = layout.rects.body.width.min(u16::MAX as usize);
        let rows = self.height.min(u16::MAX as usize);
        if rows < 5 || cols < 12 {
            canvas
                .region(layout.rects.total)
                .text(0, 0, "Terminal too small", cols);
            return Ok(());
        }
        if !layout.tree {
            self.with_header(|header, app| header.draw(app, canvas, layout.rects.header, now));
        }
        let content_width = cols.saturating_sub(1);
        let body_start = 0;
        let viewport = layout.rects.body.height;
        let now = Instant::now();
        let pulse = self
            .link_flash
            .as_ref()
            .filter(|pulse| pulse.active(now))
            .cloned();
        let external_menu = self.picker_rows.is_some();
        let current_line = self.current_line_frame();
        let searching = self.contents_searching();
        // One matcher per frame, not one per row. It owns its terms, so the
        // query is not copied.
        let query_matcher = Orderless::new(if external_menu {
            ""
        } else {
            self.active_query()
        });
        {
            let mut body = canvas.region(layout.rects.body);
            let canvas = &mut body;
            if layout.tree {
                self.prepare_tree_rows();
                if let Some(tree) = self.tree_cache.as_ref() {
                    let tree_search = self.tree_search().filter(|_| !external_menu);
                    tree.draw(
                        tree,
                        canvas,
                        TreeViewport {
                            body_start,
                            height: viewport,
                            width: content_width,
                        },
                        tree_search,
                        self.tree_visible,
                    );
                }
            } else {
                let hovered = self
                    .hovered_link
                    .filter(|_| self.viewport_preview.is_none());
                for screen_row in 0..viewport {
                    let row = self.top + screen_row;
                    if self.viewport_preview.is_none() && row >= self.content_range().1 {
                        break;
                    }
                    let y = screen_row + body_start;
                    // The source line of this screen row, from the preview while
                    // one is shown: the main view's rows are stale then.
                    let row_source_line = match &self.viewport_preview {
                        Some(preview) => usize::try_from(preview.top + screen_row as isize)
                            .ok()
                            .and_then(|index| preview.source_lines.get(index).copied().flatten()),
                        None => self.view.source_lines.get(row).copied().flatten(),
                    };
                    let selected = self
                        .viewport_preview
                        .as_ref()
                        .map_or(row == self.cursor, |preview| {
                            preview.top + screen_row as isize == preview.cursor as isize
                        });
                    let pulse = pulse.as_ref().filter(|pulse| {
                        row_source_line.map(|line| line + self.source_line_base) == Some(pulse.line)
                    });
                    let matches = if let Some(preview) = self.viewport_preview.as_mut() {
                        let index = preview.top + screen_row as isize;
                        if let Ok(index) = usize::try_from(index) {
                            let text =
                                if preview.highlighted_code_line(&self.source, index).is_some() {
                                    preview.highlighted_code_line(&self.source, index)
                                } else {
                                    preview.lines.get(index).map(String::as_str)
                                };
                            let write = if pulse.is_some() {
                                canvas::CanvasRegion::text_mapped
                            } else {
                                canvas::CanvasRegion::text
                            };
                            write(canvas, y, 0, text.unwrap_or(""), content_width);
                        }
                        Vec::new()
                    } else {
                        let line_search = self.search().is_some_and(|search| {
                            search.mode == SearchMode::Lines
                                && contains_rotated_match(&search.matches, search.wrap_start, row)
                        });
                        let text = if self.highlighted_code_line(row).is_some() {
                            self.highlighted_code_line(row).unwrap_or("")
                        } else {
                            self.view.row(row)
                        };
                        let matches = if line_search {
                            query_matcher.ranges(&strip_ansi(text))
                        } else {
                            Vec::new()
                        };
                        if line_search || pulse.is_some() {
                            canvas.text_mapped(y, 0, text, content_width);
                        } else {
                            canvas.text(y, 0, text, content_width);
                        }
                        matches
                    };
                    canvas.patch_chars(y, &matches, match_patch(searching && row == self.cursor));
                    let pulse_columns = pulse.and_then(|pulse| canvas.pulse_columns(&pulse.needle));
                    let under = if selected {
                        current_line.draw(canvas, y, content_width);
                        current_line.background()
                    } else {
                        None
                    };
                    if let (Some(pulse), Some((from, to))) = (pulse, pulse_columns) {
                        canvas.pulse(
                            y,
                            from,
                            to,
                            pulse.background_rgb(now, under),
                            pulse.strength(now),
                        );
                    }
                    if let Some((_, start, end)) =
                        hovered.filter(|(hover_row, _, _)| *hover_row == row)
                    {
                        canvas.patch(y, start, end, Patch::face(&faces::LINK_HOVER));
                    }
                }
            }
        }
        let search_panel = layout.panel.rows();
        debug_assert_eq!(search_panel.modeline, layout.rects.modeline.y);
        if let Some(search) = self.tree_search().filter(|_| !external_menu) {
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}Tree search {}:\x1b[0m {}",
                if search.direction >= 0 { "→" } else { "←" },
                search_prompt(&search.query, search.query.chars().count())
            );
            draw_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                layout.panel.prompt.width,
            );
        }
        if let Some(search) = self.search().filter(|_| !external_menu) {
            let name = if search.mode == SearchMode::Headings {
                format!(
                    "{}  Go to heading",
                    selection_counter(search.selected, search.matches.len(), self.outline.len())
                )
            } else {
                format!(
                    "{}  Isearch {}",
                    selection_counter(search.selected, search.matches.len(), self.view.row_count()),
                    if search.direction >= 0 { "→" } else { "←" }
                )
            };
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{name}:\x1b[0m {}",
                search_prompt(&search.query, search.input_cursor)
            );
            draw_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                layout.panel.prompt.width,
            );
            let content_width = layout.panel.candidates.width.saturating_sub(1);
            let mut candidates = canvas.region(layout.panel.candidates);
            let canvas = &mut candidates;
            let rows = self.search_rows();
            let first = first_visible_match(search.matches.len(), search.selected, rows);
            let result_matcher = Orderless::new(&search.query);
            for (screen_row, index) in (first..search.matches.len()).take(rows).enumerate() {
                let y = screen_row;
                let candidate = search.matches[index];
                let current = index == search.selected;
                if search.mode == SearchMode::Headings {
                    let item = &self.outline[candidate];
                    let badge = item.keyword.as_deref().unwrap_or("");
                    let available = content_width.saturating_sub(search_ui::RESULT_INDENT);
                    let path_width = available.saturating_sub(badge.len() + 2);
                    let path = colored_outline_path(item, path_width);
                    let padding = available.saturating_sub(visible_width(&path) + badge.len());
                    let badge = if badge.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "{}{}\x1b[0m",
                            self.paragraph_layout.keyword_face(badge),
                            badge
                        )
                    };
                    let content = format!("{path}{}{badge}", " ".repeat(padding));
                    let ranges = result_matcher.ranges(&strip_ansi(&content));
                    draw_result(canvas, y, &content, content_width, current, &ranges);
                    continue;
                }
                let line = self
                    .view
                    .source_lines
                    .get(candidate)
                    .copied()
                    .flatten()
                    .map_or(0, |line| line + self.source_line_base);
                let indicator = line_indicator(
                    line,
                    self.total_source_lines,
                    if search.direction < 0 {
                        candidate > search.line_anchor
                    } else {
                        candidate < search.line_anchor
                    },
                );
                draw_line_result(
                    canvas,
                    y,
                    &indicator,
                    self.view.row(candidate),
                    &result_matcher,
                    content_width,
                    current,
                );
            }
            for row in search.matches.len().saturating_sub(first).min(rows)..rows {
                draw_result(canvas, row, "", content_width, false, &[]);
            }
        }
        let rect = layout.rects.modeline;
        let status = self
            .modeline
            .text(&self.path_label, self.major_mode, rect.width);
        canvas.region(rect).text(0, 0, status, rect.width);
        Ok(())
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

fn label_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

fn shorten_label(text: &str, max_width: usize) -> String {
    let mut out = String::new();
    LabelFit::of(text, max_width).push(&mut out, text);
    out
}

/// How a label fits in a number of columns: whole, or cut to its first
/// bytes followed by `…`. The one shortening rule of `shorten_label`; a
/// caller that lays out several labels measures fits without building the
/// shortened strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LabelFit {
    Whole {
        width: usize,
    },
    /// The first `end` bytes, then `…` unless the fit is zero columns wide.
    Cut {
        end: usize,
        width: usize,
    },
}

impl LabelFit {
    /// How `text` fits in `max_width` columns.
    fn of(text: &str, max_width: usize) -> Self {
        let whole = label_width(text);
        if whole <= max_width {
            return Self::Whole { width: whole };
        }
        if max_width <= 1 {
            return Self::Cut {
                end: 0,
                width: max_width,
            };
        }
        let mut used = 0;
        let mut end = 0;
        for (index, ch) in text.char_indices() {
            let width = ch.width().unwrap_or(0);
            if used + width + 1 > max_width {
                break;
            }
            used += width;
            end = index + ch.len_utf8();
        }
        Self::Cut {
            end,
            width: used + 1,
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Whole { width } | Self::Cut { width, .. } => width,
        }
    }

    /// Appends `text` shortened to this fit.
    fn push(self, out: &mut String, text: &str) {
        match self {
            Self::Whole { .. } => out.push_str(text),
            Self::Cut { width: 0, .. } => {}
            Self::Cut { end, .. } => {
                out.push_str(&text[..end]);
                out.push('…');
            }
        }
    }
}

/// The narrowest a path-like word is elided to; a shorter result would hide
/// more than it shows.
const MIN_ELIDED_WORD: usize = 8;

/// Append `text` to `output`, fitted to `max_width` columns: the one
/// shortening of every echo message. The middle of the longest path-like
/// word (one containing `/`) becomes `…`, so the reason and the end of the
/// path stay visible. When that word cannot give up enough, the middle of
/// the whole message goes instead, keeping its start and its end; a
/// message with no path-like word ends with `…`. Allocates only when
/// `output` must grow.
fn push_elided(output: &mut String, text: &str, max_width: usize) {
    let total = visible_width(text);
    if total <= max_width {
        output.push_str(text);
        return;
    }
    let mut longest: Option<(usize, usize, usize)> = None;
    let mut start = 0;
    for (index, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        if !ch.is_whitespace() {
            continue;
        }
        let word = &text[start..index];
        let width = label_width(word);
        if word.contains('/') && longest.is_none_or(|(_, _, best)| width > best) {
            longest = Some((start, index, width));
        }
        start = index + ch.len_utf8();
    }
    let excess = total - max_width;
    match longest {
        Some((from, to, width)) if width >= excess + MIN_ELIDED_WORD => {
            output.push_str(&text[..from]);
            push_middle_elided(output, &text[from..to], width - excess, 4);
            output.push_str(&text[to..]);
        }
        Some(_) => push_middle_elided(output, text, max_width, 3),
        None => {
            // Cut the end, leaving a column for the ellipsis.
            let mut kept = 0;
            let mut end = 0;
            for (index, ch) in text.char_indices() {
                let step = ch.width().unwrap_or(0);
                if kept + step + 1 > max_width {
                    break;
                }
                kept += step;
                end = index + ch.len_utf8();
            }
            output.push_str(&text[..end]);
            if max_width > 0 {
                output.push('…');
            }
        }
    }
}

/// Append `text` fitted to `width` columns with its middle replaced by `…`:
/// the first `1/head_share` of the columns from the start and the rest
/// from the end.
fn push_middle_elided(output: &mut String, text: &str, width: usize, head_share: usize) {
    if width == 0 {
        return;
    }
    let kept = width - 1;
    let head_width = kept / head_share;
    let tail_width = kept - head_width;
    let mut used = 0;
    for ch in text.chars() {
        let step = ch.width().unwrap_or(0);
        if used + step > head_width {
            break;
        }
        output.push(ch);
        used += step;
    }
    output.push('…');
    let mut tail_start = text.len();
    used = 0;
    for (index, ch) in text.char_indices().rev() {
        let step = ch.width().unwrap_or(0);
        if used + step > tail_width {
            break;
        }
        tail_start = index;
        used += step;
    }
    output.push_str(&text[tail_start..]);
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

/// The modeline name of a buffer, from its identity: the major mode's
/// buffer name, else the display path with `@revision` for an old revision.
/// Document and source views share it.
pub(super) fn buffer_label(
    major_mode: &'static MajorMode,
    path: &Path,
    revision: Option<&str>,
) -> String {
    let label = if let Some(name) = major_mode.buffer_name(path) {
        name
    } else if let Some(revision) = revision {
        format!("{}@{revision}", display_path(path))
    } else {
        display_path(path)
    };
    crate::input_safety::sanitize_label_owned(label)
}

/// The modeline's path label, compacted to `max_width`. A document mode's
/// file (`drop_extension`) may lose its extension first, since the icon and
/// the mode name already say what it is.
fn modeline_file_label(path: &str, max_width: usize, drop_extension: bool) -> String {
    if label_width(path) <= max_width {
        return path.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    let id_parent = if card_id_token(basename).is_some() {
        None
    } else {
        path.rsplit_once('/')
            .and_then(|(directory, _)| directory.rsplit('/').find_map(card_id_token))
    };
    let prefix = id_parent.map_or(String::new(), |id| format!("{id}/"));
    let compact = format!("{prefix}{basename}");
    if label_width(&compact) <= max_width {
        return compact;
    }
    let dated = compact_current_year_prefix(basename);
    if let Some(dated) = &dated {
        let compact = format!("{prefix}{dated}");
        if label_width(&compact) <= max_width {
            return compact;
        }
    }
    let basename = dated.as_deref().unwrap_or(basename);
    let basename = basename
        .rsplit_once('.')
        .filter(|(stem, _)| drop_extension && !stem.is_empty())
        .map_or(basename, |(stem, _)| stem);
    let compact = format!("{prefix}{basename}");
    if label_width(&compact) <= max_width {
        return compact;
    }
    if !prefix.is_empty() && label_width(&prefix) < max_width {
        return format!(
            "{prefix}{}",
            shorten_label(basename, max_width.saturating_sub(label_width(&prefix)))
        );
    }
    shorten_label(basename, max_width)
}

fn card_id_token(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    for (start, byte) in bytes.iter().enumerate() {
        if !matches!(byte, b'C' | b'c') || start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let mut end = start + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end - start >= 4 && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric()) {
            return Some(&text[start..end]);
        }
    }
    None
}

fn compact_current_year_prefix(basename: &str) -> Option<String> {
    let prefix = basename.as_bytes().get(..11)?;
    if prefix[4] != b'-'
        || prefix[7] != b'-'
        || prefix[10] != b'-'
        || !prefix[..4].iter().all(u8::is_ascii_digit)
        || !prefix[5..7].iter().all(u8::is_ascii_digit)
        || !prefix[8..10].iter().all(u8::is_ascii_digit)
        || basename[..4].parse::<i32>().ok()? != Local::now().year()
    {
        return None;
    }
    Some(format!("..{}", &basename[5..]))
}

trait ModelineData {
    fn modeline_path(&self) -> &str;
    /// The buffer's major mode, whose icon the modeline shows.
    fn modeline_mode(&self) -> &'static MajorMode;
}

impl ModelineData for App {
    fn modeline_path(&self) -> &str {
        &self.path_label
    }

    fn modeline_mode(&self) -> &'static MajorMode {
        self.major_mode
    }
}

trait PositionData {
    fn position_path(&self) -> &Path;
    fn position_key(&self) -> (bool, usize);
    fn position_label(&self) -> String;
    fn modified_label(&self) -> Option<&str>;
    fn link_pulse_line(&self) -> Option<usize>;
}

fn should_show_position_notice(
    previous_path: Option<&Path>,
    position: &dyn PositionData,
    line: usize,
    panel_active: bool,
) -> bool {
    !panel_active
        && previous_path == Some(position.position_path())
        && position.link_pulse_line() != Some(line)
}

struct PositionNotice {
    label: String,
    since: Instant,
    fade: NoticeFade,
}

/// How a transient notice at the right of the echo row fades.
///
/// Layout rule: the echo row shows the message at the left and a notice at
/// the right only while the notice is visible and both fit
/// (`echo_with_right_into`). The file time (`Mtime`) is a notice of its own
/// clock, not of the message: it starts when the file is shown, and fades
/// over about 1.8 s. A message that outlives that, such as a 2 s
/// "No outline for this file", then shows alone. That is intended, so the
/// file time never stays beside a message.
#[derive(Clone, Copy)]
enum NoticeFade {
    Position,
    Mtime,
}

impl PositionNotice {
    fn render_into(&self, now: Instant, output: &mut String) -> bool {
        output.clear();
        let phase = self.phase(now);
        let shade = match self.fade {
            NoticeFade::Position if phase < 13 => 128 - 8 * phase,
            NoticeFade::Mtime => match phase {
                0 => 125,
                1 => 94,
                2 => 65,
                _ => return false,
            },
            NoticeFade::Position => return false,
        };
        // The notice's face at `shade` of 128, its full strength.
        let [r, g, b] = faces::POSITION_NOTICE
            .fg
            .unwrap_or([128; 3])
            .map(|channel| (u32::from(channel) * shade as u32 / 128).min(255) as u8);
        let _ = std::fmt::Write::write_fmt(
            output,
            format_args!("\x1b[38;2;{r};{g};{b}m{}\x1b[0m", self.label),
        );
        true
    }

    fn phase(&self, now: Instant) -> usize {
        let elapsed = now.saturating_duration_since(self.since).as_millis();
        match self.fade {
            NoticeFade::Position if elapsed < 1000 => 0,
            NoticeFade::Position => (1 + (elapsed - 1000) / 40).min(13) as usize,
            NoticeFade::Mtime => (elapsed / 600).min(3) as usize,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        self.phase(now)
            == match self.fade {
                NoticeFade::Position => 13,
                NoticeFade::Mtime => 3,
            }
    }

    fn until_next_phase(&self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.since).as_millis();
        let remaining = match self.fade {
            NoticeFade::Position if elapsed < 1000 => 1000 - elapsed,
            NoticeFade::Position => 40 - (elapsed - 1000) % 40,
            NoticeFade::Mtime => 600 - elapsed % 600,
        };
        Duration::from_millis(remaining as u64)
    }
}

impl PositionData for App {
    fn position_path(&self) -> &Path {
        &self.path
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
        self.modified_label.as_deref()
    }

    fn link_pulse_line(&self) -> Option<usize> {
        self.link_flash.as_ref().map(|pulse| pulse.line)
    }
}

fn modeline_parts(path: &str, mode: &'static MajorMode, columns: usize) -> (String, usize) {
    let width = columns.saturating_sub(1);
    let crate::mode::Icon {
        glyph,
        face: icon_face,
    } = mode.icon();
    let glyph_width = visible_width(glyph) + 1;
    let show_glyph = width >= glyph_width + 4;
    let label = modeline_file_label(
        path,
        width.saturating_sub(if show_glyph { glyph_width } else { 0 }),
        mode.document().is_some(),
    );
    let styled_label = if let Some((directory, basename)) = label.rsplit_once('/') {
        format!(
            "{}{directory}/{}{basename}",
            faces::MODELINE_DIRECTORY.ansi,
            faces::MODELINE_FILENAME.ansi
        )
    } else {
        format!("{}{label}", faces::MODELINE_FILENAME.ansi)
    };
    let label = if show_glyph {
        format!("{}{glyph} {styled_label}", icon_face.ansi)
    } else {
        styled_label
    };
    let padding = width.saturating_sub(visible_width(&label));
    (label, padding)
}

/// The modeline: the buffer's icon and path on the left and, when it fits
/// with a space on either side, its major mode's name on the right, as
/// Emacs writes it: `(Org)`.
#[cfg(test)]
fn modeline(buffer: &impl ModelineData, columns: usize) -> String {
    let mut output = String::new();
    write_modeline(
        &mut output,
        buffer.modeline_path(),
        buffer.modeline_mode(),
        columns,
    );
    output
}

/// Writes the modeline of the buffer at `path` in `mode` to `output`.
fn write_modeline(output: &mut String, path: &str, mode: &'static MajorMode, columns: usize) {
    let (path, padding) = modeline_parts(path, mode, columns);
    let label = mode.label;
    let name_width = visible_width(label) + 2;
    let (fill, open, label, close) = if padding >= name_width + 2 {
        (padding - name_width - 1, "(", label, ") ")
    } else {
        (padding, "", "", "")
    };
    let _ = std::fmt::Write::write_fmt(
        output,
        format_args!(
            "{}{path}\x1b[0m{}{}{:fill$}{open}{label}{close}\x1b[0m",
            faces::MODELINE_BAR.ansi,
            faces::MODELINE_BAR.ansi,
            faces::MODELINE_DIRECTORY.ansi,
            ""
        ),
    );
}

/// A window's modeline, kept between frames: written again only when the
/// buffer's path label or major mode, the width or the theme changes, so a
/// warm redraw allocates nothing for it. A compacted label's current-year
/// prefix is not a key: at the turn of a year it stays until one of those
/// changes.
#[derive(Default)]
struct ModelineCache {
    /// The path label, major mode, width and theme generation `text` was
    /// written for.
    path: String,
    key: Option<(&'static MajorMode, usize, u64)>,
    text: String,
}

impl ModelineCache {
    /// The modeline of the buffer at `path` in `mode`, `columns` wide.
    fn text(&mut self, path: &str, mode: &'static MajorMode, columns: usize) -> &str {
        let generation = faces::generation();
        let current = self.key.is_some_and(|(shown, width, theme)| {
            std::ptr::eq(shown, mode) && width == columns && theme == generation
        }) && self.path == path;
        if !current {
            self.text.clear();
            write_modeline(&mut self.text, path, mode, columns);
            self.path.clear();
            self.path.push_str(path);
            self.key = Some((mode, columns, generation));
        }
        &self.text
    }
}

fn modeline_filename_hit(
    buffer: &impl ModelineData,
    columns: usize,
    row: usize,
    column: usize,
    modeline_row: usize,
) -> bool {
    row == modeline_row
        && column
            < visible_width(
                &modeline_parts(buffer.modeline_path(), buffer.modeline_mode(), columns).0,
            )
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
    // One column short of the screen, like the modeline above the row.
    let width = columns.saturating_sub(1);
    if right.is_empty() {
        push_elided(output, left, width);
        return !left.is_empty();
    }
    let gap = width.saturating_sub(visible_width(left) + visible_width(right));
    if gap == 0 {
        push_elided(output, left, width);
        return !left.is_empty();
    }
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

fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

fn previous_char_boundary(text: &str, cursor: usize) -> usize {
    text[..cursor]
        .char_indices()
        .last()
        .map_or(0, |(index, _)| index)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn previous_word_start(text: &str, cursor: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut at = cursor.min(chars.len());
    while at > 0 && !is_word_char(chars[at - 1]) {
        at -= 1;
    }
    while at > 0 && is_word_char(chars[at - 1]) {
        at -= 1;
    }
    at
}

fn next_word_end(text: &str, cursor: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut at = cursor.min(chars.len());
    while at < chars.len() && !is_word_char(chars[at]) {
        at += 1;
    }
    while at < chars.len() && is_word_char(chars[at]) {
        at += 1;
    }
    at
}

#[derive(Clone, Copy)]
pub(super) enum WordCase {
    Capitalize,
    Lower,
    Upper,
}

pub(super) fn change_next_word_case(
    query: &mut String,
    cursor: usize,
    case: WordCase,
) -> Option<usize> {
    let chars: Vec<char> = query.chars().collect();
    let mut start = cursor.min(chars.len());
    while start < chars.len() && !is_word_char(chars[start]) {
        start += 1;
    }
    if start == chars.len() {
        return None;
    }
    let mut end = start;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    let mut replacement = String::new();
    for (index, ch) in chars[start..end].iter().enumerate() {
        match case {
            WordCase::Capitalize if index == 0 => replacement.extend(ch.to_uppercase()),
            WordCase::Capitalize | WordCase::Lower => replacement.extend(ch.to_lowercase()),
            WordCase::Upper => replacement.extend(ch.to_uppercase()),
        }
    }
    let from = char_to_byte(query, start);
    let to = char_to_byte(query, end);
    query.replace_range(from..to, &replacement);
    Some(start + replacement.chars().count())
}

pub(super) fn complete_search_word(
    query: &mut String,
    cursor: usize,
    content: &str,
) -> Option<usize> {
    let chars: Vec<char> = query.chars().collect();
    let mut start = cursor.min(chars.len());
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = cursor.min(chars.len());
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    if start == end {
        return None;
    }
    let token: String = chars[start..end].iter().collect();
    let (found, after) = *Orderless::new(&token).ranges(content).first()?;
    let content_chars: Vec<char> = content.chars().collect();
    let mut word_start = found;
    while word_start > 0 && is_word_char(content_chars[word_start - 1]) {
        word_start -= 1;
    }
    let mut word_end = after;
    while word_end < content_chars.len() && is_word_char(content_chars[word_end]) {
        word_end += 1;
    }
    let replacement: String = content_chars[word_start..word_end].iter().collect();
    let from = char_to_byte(query, start);
    let to = char_to_byte(query, end);
    query.replace_range(from..to, &replacement);
    Some(start + replacement.chars().count())
}

fn search_prompt(query: &str, cursor: usize) -> String {
    let start = char_to_byte(query, cursor);
    let end = char_to_byte(query, cursor + 1);
    let current = if start == end {
        " "
    } else {
        &query[start..end]
    };
    format!(
        "{}{}{}\x1b[0m{}",
        &query[..start],
        faces::MINIBUFFER_CURSOR,
        current,
        &query[end..]
    )
}

fn clip_outline_path(path: &str, max_width: usize) -> String {
    let width: usize = path.chars().map(|ch| ch.width().unwrap_or(0)).sum();
    if width <= max_width {
        return path.to_owned();
    }
    if max_width <= 2 {
        return "…".to_owned();
    }
    let mut suffix = Vec::new();
    let mut used = 0;
    for ch in path.chars().rev() {
        let char_width = ch.width().unwrap_or(0);
        if used + char_width > max_width - 2 {
            break;
        }
        suffix.push(ch);
        used += char_width;
    }
    format!("… {}", suffix.into_iter().rev().collect::<String>())
}

fn colored_outline_path(item: &OutlineItem, max_width: usize) -> String {
    if item.preamble {
        let label = clip_outline_path(&item.path, max_width);
        let mut out =
            String::with_capacity(faces::OUTLINE_FRONT_MATTER.ansi.len() + label.len() + 4);
        outline_tree::write_preamble(&label, &mut out);
        return out;
    }
    let path = item
        .segments
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let clipped = clip_outline_path(&path, max_width);
    let suffix = clipped.strip_prefix("… ").unwrap_or(&clipped);
    if !path.ends_with(suffix) {
        return format!("{}{clipped}\x1b[0m", faces::OUTLINE_PATH);
    }
    let start = path.len().saturating_sub(suffix.len());
    let mut out = String::new();
    if start > 0 {
        out.push_str(faces::OUTLINE_PATH.ansi);
        out.push_str("… \x1b[0m");
    }
    let mut offset = 0;
    for (index, (level, text)) in item.segments.iter().enumerate() {
        if index > 0 {
            let separator = " / ";
            if offset + separator.len() > start {
                let from = start.saturating_sub(offset);
                out.push_str(faces::OUTLINE_PATH.ansi);
                out.push_str(&separator[from..]);
                out.push_str("\x1b[0m");
            }
            offset += separator.len();
        }
        if offset + text.len() > start {
            let from = start.saturating_sub(offset);
            out.push_str(heading_style(*level, false));
            out.push_str(&text[from..]);
            out.push_str("\x1b[0m");
        }
        offset += text.len();
    }
    out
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
    source: &OutlineDocument<'_>,
    width: usize,
    target: Option<JumpTarget>,
    zoom: bool,
    color: bool,
    decorations: crate::render::Decorations,
) -> io::Result<String> {
    let target_offset = match target {
        Some(jump) => {
            // A line inside the file that no heading covers prints the whole
            // tree; any other target that cannot be found is an error.
            let lenient = matches!(jump, JumpTarget::Line(line)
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
    let mut outline = outline_items(source, false);
    if target_offset.is_some_and(|offset| !outline.iter().any(|item| item.offset == offset)) {
        outline = outline_items(source, true);
    }
    let mut tree = build_tree_outline(
        source,
        source.literals().view(0..source.len()),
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
    source: &OutlineDocument<'_>,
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
    let render = |show_drawers| {
        render_view_with_layout(
            section,
            render_width,
            color,
            &Folds::new(),
            show_drawers,
            layout,
            literals,
        )
        .text
    };
    let mut output = render(false);
    if output.trim().is_empty() {
        output = render(true);
    }
    Ok(output)
}

struct RawHeading {
    offset: usize,
    line: usize,
    level: usize,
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

fn file_link_target(current: &Path, target: &str) -> Option<FileLink> {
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
    let path = resolve_link_path(current, filename, revision.as_deref())?;
    let line = search
        .strip_prefix("line:")
        .unwrap_or(search)
        .parse::<usize>()
        .ok()
        .filter(|line| *line > 0);
    // A revision is a fallback, not the identity of an available file.
    let revision = revision.filter(|_| !path.is_file());
    Some(FileLink {
        path: normalize_path(&path),
        revision,
        line,
        search: (!search.is_empty()).then(|| search.to_owned()),
    })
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

fn resolve_link_path(current: &Path, filename: &str, revision: Option<&str>) -> Option<PathBuf> {
    let roots = link_repo_roots(current);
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
        .find(|path| path.is_file())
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
        let heading = outline_items(source, true)
            .into_iter()
            .find(|item| item.segments.last().is_some_and(|(_, own)| own == title));
        let item = heading.ok_or_else(|| {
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
    let heading = outline_items(source, true)
        .into_iter()
        .find(|item| item.segments.last().is_some_and(|(_, own)| own == target));
    Ok(heading.map(|item| {
        let line = source[..item.offset]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        InternalLink::Here(InitialTarget::Jump(JumpTarget::Line(line)))
    }))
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
        .and_then(|pattern| Regex::new(pattern).ok());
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
    let (depth, text) = heading_target(query).map_err(&invalid)?;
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
            headings.iter().rposition(|heading| heading.line <= line)
        }
        InitialTarget::Jump(JumpTarget::Line(line)) => {
            if *line == 0 || *line > source.lines().count() {
                return Err(invalid(format!("raw line {line} is outside the file")));
            }
            headings.iter().rposition(|heading| heading.line <= *line)
        }
        InitialTarget::Jump(JumpTarget::Id(_) | JumpTarget::Heading(_)) => unreachable!(),
        InitialTarget::Search(_) => None,
    }
    .ok_or_else(|| invalid("jump target is outside every heading or was not found".to_owned()))?;
    let root = &headings[selected];
    let end = headings[selected + 1..]
        .iter()
        .find(|heading| heading.level <= root.level)
        .map_or(source.len(), |heading| heading.offset);
    Ok(&source[root.offset..end])
}

fn spawn_view_update(app: &App) -> mpsc::Receiver<App> {
    let source = app.source.clone();
    let literals = app.literals.clone();
    let major_mode = app.major_mode;
    let path = app.path.clone();
    let width = app.width;
    let height = app.height;
    let render_width = app.frame_layout().rects.body.width;
    let show_drawers = app.show_drawers;
    let tree_shown = app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown);
    let companion_preview = app.companion_preview;
    let folded = app.folded.clone();
    let source_byte_base = app.source_byte_base;
    let source_line_base = app.source_line_base;
    let total_source_lines = app.total_source_lines;
    let title = app.title.clone();
    let path_label = app.path_label.clone();
    let (tx, rx) = mpsc::channel();
    spawn_named("ov-view-update", move || {
        let mut prepared = App::with_literals(
            &source,
            literals,
            major_mode,
            &path,
            render_width,
            height,
            show_drawers,
            folded,
        );
        prepared.width = width;
        prepared.companion_preview = companion_preview || tree_shown;
        prepared.source_byte_base = source_byte_base;
        prepared.source_line_base = source_line_base;
        prepared.total_source_lines = total_source_lines;
        prepared.title = title;
        prepared.path_label = path_label;
        let _ = tx.send(prepared);
    });
    rx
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

#[derive(Clone, Copy)]
struct FoldReturn {
    heading_line: usize,
    point_line: usize,
    visual_row: usize,
    screen_offset: usize,
}

fn unfold_on_mark_key(app: &App, saved: Option<FoldReturn>, key: KeyEvent) -> bool {
    if key.kind == KeyEventKind::Release
        || !key.modifiers.is_empty()
        || key.code != KeyCode::Char('b')
        || app.tree_only()
        || app.search().is_some()
    {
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
    app.source_line_offsets
        .get(local_line.saturating_sub(1))
        .is_some_and(|offset| app.folded.contains(offset))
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
    app.source_line_offsets
        .partition_point(|start| *start <= offset)
        + app.source_line_base
}

fn restore_fold_point(app: &mut App, saved: FoldReturn) {
    let Some(local_line) = saved.point_line.checked_sub(app.source_line_base) else {
        return;
    };
    if local_line == 0 || local_line > app.source_line_offsets.len() {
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
        app.cursor = row;
        app.top = app.clamp_top(row.saturating_sub(screen_offset));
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScrollBurst {
    Line(isize),
    Page(isize),
    Wheel(isize, u16),
}

impl ScrollBurst {
    fn from_event(event: &Event) -> Option<Self> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                match key.code {
                    KeyCode::Up => Some(Self::Line(-1)),
                    KeyCode::Down => Some(Self::Line(1)),
                    KeyCode::PageUp => Some(Self::Page(-1)),
                    KeyCode::PageDown => Some(Self::Page(1)),
                    _ => None,
                }
            }
            Event::Mouse(mouse) if mouse.modifiers.is_empty() => {
                wheel_direction(mouse.kind).map(|direction| Self::Wheel(direction, mouse.row))
            }
            _ => None,
        }
    }

    fn amount(self, count: usize, page: usize) -> isize {
        let (direction, step) = match self {
            Self::Line(direction) => (direction, 1),
            Self::Page(direction) => (direction, half_page(page)),
            Self::Wheel(direction, _) => (direction, 1),
        };
        direction * step as isize * count as isize
    }

    fn wheel_direction(self) -> Option<isize> {
        match self {
            Self::Wheel(direction, _) => Some(direction),
            _ => None,
        }
    }

    /// The motion this burst's input is, for the window's input pace.
    fn motion(self) -> Motion {
        match self {
            Self::Line(direction) => Motion::Line(direction),
            Self::Page(direction) => Motion::Page(direction),
            Self::Wheel(direction, _) => Motion::Wheel(direction),
        }
    }
}

const WHEEL_TAIL_IDLE: Duration = Duration::from_millis(75);
/// Page presses at most this far apart (per press) ramp the page step.
const PAGE_RAMP_GAP: Duration = Duration::from_millis(80);
/// Resizes closer together than this are coalesced with those queued.
const RESIZE_BURST_GAP: Duration = Duration::from_millis(60);

/// The page step: half a page, growing to a whole page while page presses
/// in one direction repeat fast (the window's input pace says how fast).
#[derive(Default)]
struct PageRamp {
    streak: usize,
}

impl PageRamp {
    fn push(
        &mut self,
        pace: &mut InputPace,
        direction: isize,
        count: usize,
        viewport: usize,
        now: Instant,
    ) -> isize {
        let gap = pace.step(Motion::Page(direction), count, now);
        if gap.is_none_or(|gap| gap > PAGE_RAMP_GAP) {
            self.streak = 0;
        }
        let mut amount = 0;
        for _ in 0..count {
            self.streak = self.streak.saturating_add(1);
            let step = match self.streak {
                1..=3 => half_page(viewport),
                4 => (viewport * 3).div_ceil(4).max(1),
                _ => viewport.max(1),
            };
            amount += direction * step as isize;
        }
        amount
    }
}

/// The wheel step: one row, up to four while wheel ticks in one direction
/// come fast (the window's input pace says how fast), then a tail that
/// slows down once the ticks stop. Any other input ends the tail.
#[derive(Default)]
struct WheelRamp {
    direction: isize,
    speed: usize,
    tail_speed: usize,
    tail_at: Option<Instant>,
}

impl WheelRamp {
    fn push(
        &mut self,
        pace: &mut InputPace,
        direction: isize,
        count: usize,
        now: Instant,
    ) -> isize {
        let gap = pace.step(Motion::Wheel(direction), count, now);
        let target = match gap {
            Some(gap) if gap <= Duration::from_millis(15) => 4,
            Some(gap) if gap <= Duration::from_millis(30) => 3,
            Some(gap) if gap <= Duration::from_millis(55) => 2,
            _ if count > 1 => 2,
            _ => 1,
        };
        if gap.is_none_or(|gap| gap > WHEEL_TAIL_IDLE) {
            self.speed = 1;
        }
        let mut amount = 0;
        for tick in 0..count {
            if tick > 0 || gap.is_some() {
                self.speed = if self.speed < target {
                    self.speed + 1
                } else {
                    target
                };
            }
            amount += direction * self.speed as isize;
        }
        self.direction = direction;
        self.tail_speed = self.speed.saturating_sub(1);
        self.tail_at = (self.tail_speed > 0).then_some(now + WHEEL_TAIL_IDLE);
        amount
    }

    /// When the tail's next step is due, while the wheel run lasts.
    fn tail_due(&self, pace: &InputPace) -> Option<Instant> {
        self.tail_at.filter(|_| pace.in_run(Motion::Wheel(0)))
    }

    fn take_due(&mut self, pace: &mut InputPace, now: Instant) -> Option<isize> {
        self.tail_due(pace).filter(|&due| now >= due)?;
        let amount = self.direction * self.tail_speed as isize;
        self.tail_speed -= 1;
        self.tail_at = (self.tail_speed > 0).then_some(now + Duration::from_millis(25));
        pace.scrolled(now);
        Some(amount)
    }
}

/// Movement in the window: its buffer's view.
fn window_motion(nav: &mut Navigation) -> &mut dyn PointMotion {
    match &mut nav.source_view {
        Some(view) => view,
        None => &mut nav.app,
    }
}

fn apply_wheel_delta(nav: &mut Navigation, amount: isize) {
    if amount != 0 {
        window_motion(nav).apply_scroll_burst(ScrollBurst::Wheel(amount.signum(), 0), amount);
    }
}

fn poll_before_scroll_tail(wait: Duration, ramp: &WheelRamp, pace: &InputPace) -> io::Result<bool> {
    let wait = ramp.tail_due(pace).map_or(wait, |due| {
        wait.min(due.saturating_duration_since(Instant::now()))
    });
    key_input::poll(wait)
}

fn collect_scroll_burst(
    first: ScrollBurst,
    deferred: &mut Option<Event>,
    layout: window::FrameLayout,
    target: Option<window::MouseTarget>,
) -> io::Result<usize> {
    let mut count = 1;
    while count < 256 && deferred.is_none() && key_input::poll(Duration::ZERO)? {
        let next = key_input::read()?;
        if ignored_input(&next) {
            continue;
        }
        let routed = match next {
            Event::Mouse(mouse) => layout
                .route_mouse(mouse)
                .filter(|routed| Some(routed.target) == target)
                .map(|routed| Event::Mouse(routed.event)),
            _ => Some(next.clone()),
        };
        if routed.as_ref().and_then(ScrollBurst::from_event) == Some(first) {
            count += 1;
        } else {
            *deferred = Some(next);
        }
    }
    Ok(count)
}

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

fn run_companion_command(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
) -> io::Result<bool> {
    if matches!(command, ViewCommand::AcceptTree | ViewCommand::HideTree)
        && companion_view(nav).tree_focused()
        && nav.staging()
    {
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

/// The live contents window's interaction mode, supplied to frame dispatch.
fn window_minor_mode(nav: &Navigation) -> Option<KeyMode> {
    if let Some(view) = &nav.source_view {
        view.input_mode()
    } else if nav.app.tree_search().is_some() {
        Some(KeyMode::TreeSearch)
    } else if let Some(search) = nav.app.search() {
        Some(if search.mode == SearchMode::Lines {
            KeyMode::Isearch
        } else {
            KeyMode::HeadingSearch
        })
    } else {
        nav.app.tree_only().then_some(KeyMode::Tree)
    }
}

/// The focused window's maps, innermost last, with frame overlays taking
/// precedence and minibuffer editing available to every search and picker.
fn active_minor_modes(
    frame: &window::Frame,
    overlay: &Overlay,
    window_modes: impl FnOnce(window::WindowId) -> Option<KeyMode>,
) -> Vec<KeyMode> {
    let minor = overlay.key_mode().or_else(|| frame.focused(window_modes));
    minor.map_or_else(Vec::new, |mode| {
        if matches!(
            mode,
            KeyMode::Isearch
                | KeyMode::HeadingSearch
                | KeyMode::TreeSearch
                | KeyMode::MarkSearch
                | KeyMode::FindFile
                | KeyMode::BufferSearch
                | KeyMode::CommandPalette
                | KeyMode::Xref
                | KeyMode::ThemePicker
        ) {
            vec![KeyMode::Minibuffer, mode]
        } else {
            vec![mode]
        }
    })
}

/// A focus transition cancels the old window's prefix even when both
/// windows use identical maps. Selecting it again leaves the prefix intact.
fn select_input_window(
    frame: &mut window::Frame,
    target: window::MouseTarget,
    keymap: &mut Keymap,
    which_key_due: &mut Option<Instant>,
    which_key_visible: &mut bool,
) -> bool {
    let window::MouseTarget::Window(window) = target else {
        return false;
    };
    if !frame.select_window(window) {
        return false;
    }
    keymap.cancel();
    *which_key_due = None;
    *which_key_visible = false;
    true
}

fn set_echo(app: &mut App, source_view: Option<&mut SourceView>, message: Option<String>) {
    match (source_view, message) {
        (Some(view), Some(message)) => view.set_echo_message(message),
        (Some(view), None) => view.clear_echo_message(),
        (None, message) => app.echo_message = message.map(Echo::from),
    }
}

/// Most input held while the first source file opens or a command waits
/// for a stage ([`Navigation::stage_wait`]); mouse motion is dropped.
const MAX_TYPEAHEAD: usize = 256;

/// What becomes of input given while the window waits: for the first
/// source file to open, or for a stage a command waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypeaheadInput {
    /// `q`: while the first file opens, it quits at once rather than after
    /// the file has opened; behind a waiting command it waits like any key.
    Quit,
    /// Keys, clicks and wheel events wait, then run in order.
    Queue,
    Resize(u16, u16),
    /// Pointer motion and focus changes carry nothing to replay.
    Ignore,
}

fn typeahead_input(input: &Event) -> TypeaheadInput {
    match input {
        Event::Key(key) if key.modifiers.is_empty() && key.code == KeyCode::Char('q') => {
            TypeaheadInput::Quit
        }
        Event::Key(_) | Event::Paste(_) => TypeaheadInput::Queue,
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => TypeaheadInput::Ignore,
            _ => TypeaheadInput::Queue,
        },
        Event::Resize(width, height) => TypeaheadInput::Resize(*width, *height),
        _ => TypeaheadInput::Ignore,
    }
}

/// Key releases and bare modifier presses carry no command. Terminals that
/// speak the kitty keyboard protocol (kitty, foot, WezTerm, Ghostty) send them
/// around every key press, so the event loop drops them before any handler.
fn ignored_input(input: &Event) -> bool {
    matches!(input, Event::Key(key)
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)))
}

/// Whether `input` is a key press or repeat (never a release) that the
/// keymap's override scope binds to quit, such as `M--` in its legacy Alt
/// and kitty-protocol forms.
fn override_quits(keymap: &mut Keymap, input: &Event) -> bool {
    matches!(input, Event::Key(key)
        if key.kind != KeyEventKind::Release
            && keymap.override_command(*key) == Some(ViewCommand::Quit))
}

fn cancels_pending_open(input: &Event) -> bool {
    matches!(input, Event::Key(key) if key.code == KeyCode::Esc
        || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g'))
}

fn clears_echo(input: &Event) -> bool {
    match input {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::Moved
                | MouseEventKind::Down(_)
                | MouseEventKind::Drag(_)
        ),
        _ => false,
    }
}

/// Whether `input` runs a command, so the message the previous command left
/// in the shown buffer's echo area goes: key presses (movement, `b`, `q` and
/// the rest) other than `C-l`, which only recenters, plus wheel scrolls and
/// clicks. Pointer motion and button releases keep it, so a message a click
/// leaves outlives its own release.
fn clears_buffer_echo(input: &Event) -> bool {
    match input {
        Event::Key(key) => {
            key.kind != KeyEventKind::Release
                && !(key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l'))
        }
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown | MouseEventKind::Down(_)
        ),
        _ => false,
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
) -> Option<OpenJob> {
    match nav.finish_open(opened, screen.width, screen.height) {
        Ok(Finished::Done(duplicate)) => {
            fit_shown_document(nav, screen);
            if let Some(duplicate) = duplicate {
                announce_duplicate_id(nav, messages, &duplicate);
            }
            None
        }
        Ok(Finished::Next(job)) => Some(job),
        Err(error) => {
            report_link_failure(nav, messages, &error);
            None
        }
    }
}

/// Render the document on screen again when it was prepared at another
/// terminal size, as a resize does.
fn fit_shown_document(nav: &mut Navigation, screen: ScreenSize) {
    if nav.source_view.is_some()
        || ((nav.app.width, nav.app.height) == (screen.width, screen.height)
            && nav.app.rendered_width == nav.app.layout_for_size(screen).rects.body.width)
    {
        return;
    }
    nav.app.record_resize(screen.width, screen.height);
    if nav.app.loading.is_none() && nav.stage_rx.is_none() {
        nav.stage_rx = Some(spawn_view_update(&nav.app));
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
    load_buffer_text(link, mode_for(&link.path), 120).map(|text| text.plain)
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
) -> io::Result<(App, OutlineDocument<'static>, Option<String>)> {
    let (source, target) = navigation::load_document_goal(link, None)?;
    let mut app = App::from_document(&source, &link.path, width, height);
    if let Some(target) = &target {
        app.reveal_link_target(target);
        app.apply_initial_target(target)?;
    }
    app.pulse_link_target(link.search.as_deref().unwrap_or(""));
    Ok((app, source, link.revision.clone()))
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
    startup: &OutlineDocument<'_>,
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
    startup: &OutlineDocument<'_>,
    target: Option<&InitialTarget>,
    after: AfterPartialZoom,
    width: usize,
    height: usize,
) -> io::Result<()> {
    // `--zoom` opens only the startup document, so its target applies.
    let mut full = App::from_document(nav.document(startup), &nav.current_path, width, height);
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
struct DocumentNarrowing<'a, 'd> {
    nav: &'a mut Navigation,
    startup: &'a OutlineDocument<'d>,
    target: Option<&'a InitialTarget>,
    screen: ScreenSize,
}

impl Narrowing for DocumentNarrowing<'_, '_> {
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
    startup: &OutlineDocument<'_>,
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

/// Whether `input` asks for a full repaint: `C-l` outside a minibuffer or
/// picker.
fn refreshes_screen(input: &Event, minibuffer_open: bool) -> bool {
    !minibuffer_open
        && matches!(input, Event::Key(key) if key.code == KeyCode::Char('l')
            && key.modifiers == KeyModifiers::CONTROL
            && key.kind != KeyEventKind::Release)
}

/// Follow a link into a file. Returns the job when the file opens off the
/// UI thread; a failure is reported in the echo area.
fn open_file_link(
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

/// One link activation, whether selected by point or by the pointer.
struct LinkActivation {
    link: String,
    external: bool,
    pointer: Option<MouseEvent>,
}

/// The first context-sensitive action of `core/org-enter`.
fn org_enter_link(view: &dyn buffer::LineLinks) -> Option<LinkActivation> {
    view.first_link_on_line().map(|link| LinkActivation {
        link,
        external: false,
        pointer: None,
    })
}

fn run_org_enter(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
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
    activate_document_link(nav, startup, activation, messages, overlay, screen)
}

/// The document link command shared by clicking and `core/org-enter`.
/// Selection only supplies the target; history, landing and opening live here.
fn activate_document_link(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
    activation: LinkActivation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let LinkActivation {
        link,
        external,
        pointer,
    } = activation;
    if external {
        messages.push_link(&link, LinkEvent::Editor);
        nav.app.echo_message = Some(Echo::from(match nav.app.follow_link(&link) {
            Ok(()) => format!("Opened {link}"),
            Err(error) => format!("Link failed: {error}"),
        }));
        return None;
    }
    let full_source = nav.document(startup);
    let job = match internal_link(full_source, &nav.current_path, &link) {
        Ok(Some(InternalLink::Here(target))) => {
            messages.push_link(&link, LinkEvent::Follow);
            let before = nav.app.current_mark();
            if nav.app.source_byte_base != 0 || nav.app.source.len() != full_source.len() {
                let mut full =
                    App::from_document(full_source, &nav.current_path, screen.width, screen.height);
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
                    if let Some(mouse) = pointer {
                        nav.app.update_hover(mouse);
                    }
                }
                Err(error) => nav.app.echo_message = Some(format!("Link failed: {error}").into()),
            }
            None
        }
        Ok(Some(InternalLink::IdElsewhere(id))) => {
            messages.push_link(&link, LinkEvent::Follow);
            Some(follow_id_elsewhere(&nav.current_path, &id))
        }
        Err(error) => {
            nav.app.echo_message = Some(format!("Link failed: {error}").into());
            None
        }
        Ok(None) => {
            if let Some(file) = file_link_target(&nav.current_path, &link) {
                messages.push_link(&link, LinkEvent::Follow);
                open_file_link(nav, messages, file, screen)
            } else {
                if is_web_link(&link) {
                    ask_to_open_url(nav, overlay, messages, link);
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

/// Start the background update that shows a large buffer's staged fold
/// (or drawer) change.
fn stage_view_change(nav: &mut Navigation, change: (bool, Folds, Option<usize>)) {
    let (show_drawers, folded, anchor) = change;
    // A search keeps its own keys: no quick preview takes them over.
    let searching = nav.app.search().is_some();
    let preview = if searching {
        None
    } else {
        nav.app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
    };
    if preview.is_none() {
        if let Some(line) = anchor {
            nav.app.select_line_for_stage(line);
        }
    }
    nav.app.pending_view = Some((nav.app.show_drawers, nav.app.folded.clone()));
    nav.app.viewport_preview = preview;
    nav.app.stage_show_drawers(show_drawers);
    nav.app.folded = folded;
    nav.app.search_stage = searching.then_some(SearchStage { landing: anchor });
    nav.stage_rx = Some(spawn_view_update(&nav.app));
}

/// Start the stage a search key asked for, or drop the one it superseded
/// ([`App::refresh_search`]). A key still waiting for input is handled
/// first: a burst of keys starts one stage, for the last.
fn run_search_stage(nav: &mut Navigation, input_waiting: bool) -> bool {
    if std::mem::take(&mut nav.app.stage_drop) {
        nav.stage_rx = None;
    }
    if input_waiting {
        return false;
    }
    match nav.app.stage_start.take() {
        Some(change) => {
            stage_view_change(nav, change);
            true
        }
        None => false,
    }
}

/// `f <digit>` and `f <arrow>`, and their `M-x` names: set the shown
/// buffer's fold depth (see [`App::depth_folds`]). A large buffer stages
/// the change like the other fold commands. Source symbol nesting supplies
/// levels to the shared plan; boundary symbols fold their whole contents.
fn run_fold_depth(nav: &mut Navigation, command: ViewCommand) {
    if let Some(view) = nav.source_view.as_mut() {
        view.fold_depth(command);
    } else {
        match nav.app.depth_folds(command) {
            Ok(folded) => match nav
                .app
                .staged_fold_change(folded.clone(), FoldLanding::Heading)
            {
                Some(change) => stage_view_change(nav, change),
                None => nav.app.apply_folds(folded, FoldLanding::Heading),
            },
            Err(message) => nav.echo(message.to_owned()),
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

/// `TAB` (`org-cycle`) and `S-TAB` (`org-shifttab`), and their `M-x`
/// names: cycle the element at point ([`App::cycle_at_point`]) or the
/// whole buffer ([`App::global_cycle_folds`]). A large buffer stages the
/// fold change like the other fold commands, and the echo area names the
/// state reached, as Org's does.
fn run_org_cycle(nav: &mut Navigation, command: ViewCommand) {
    if nav.source_view.is_some() {
        nav.echo("Cycling needs an Org or Markdown outline".to_owned());
        return;
    }
    let at = if command == ViewCommand::OrgShifttab {
        match nav.app.global_cycle_folds() {
            Ok((folded, view)) => CycleAt::Folds(folded, FoldLanding::Heading, view.message()),
            Err(message) => CycleAt::Message(message),
        }
    } else {
        nav.app.cycle_at_point()
    };
    match at {
        CycleAt::Folds(folded, landing, state) => {
            match nav.app.staged_fold_change(folded.clone(), landing) {
                Some(change) => stage_view_change(nav, change),
                None => nav.app.apply_folds(folded, landing),
            }
            nav.echo(state.to_owned());
        }
        CycleAt::Heading(offset) => nav.app.select_heading(offset),
        CycleAt::Message(message) => nav.echo(message.to_owned()),
    }
}

/// Run a command that changes what the window shows of its buffer, its
/// folds, drawers or narrowing ([`ViewCommand::changes_visibility`]), from
/// a key, `M-x` or the wait below. While the document is still staging
/// ([`Navigation::staging`]: its first load, a resize, another fold
/// change) the command waits in [`Navigation::stage_wait`] instead of
/// acting on the view the stage replaces; the event loop runs it here once
/// the stage lands, and holds the input given after it until then, so
/// every command runs, in the order given, on the whole buffer. Returns the
/// key to handle for a command the window's key handler carries out
/// ([`palette_event`]: `RET`, `d`, `M-<right>` and the like).
fn run_visibility_command(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    screen: ScreenSize,
) -> Option<Event> {
    if nav.staging() {
        // Input is held while a command waits, so none waits already.
        debug_assert!(nav.stage_wait.is_none());
        nav.stage_wait = Some(command);
        return None;
    }
    let companion = command.folds_contents() && companion_view(nav).tree_focused();
    if companion {
        companion_view(nav).set_tree_focus(false);
    }
    match command {
        ViewCommand::FoldLevel(_) | ViewCommand::FoldMoreLevels | ViewCommand::FoldFewerLevels => {
            run_fold_depth(nav, command);
        }
        ViewCommand::OrgCycle | ViewCommand::OrgShifttab => run_org_cycle(nav, command),
        ViewCommand::ToggleFold => {
            // Execute the named action directly: RET now names org-enter.
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            if let Some(view) = nav.source_view.as_mut() {
                view.handle(Event::Key(key));
            } else if let Some(change) = nav.app.viewport_change(key) {
                stage_view_change(nav, change);
            } else {
                nav.app.key(key);
            }
        }
        ViewCommand::NarrowToSubtreeToggle | ViewCommand::NarrowToSubtree | ViewCommand::Widen => {
            run_narrowing(nav, startup, target, command, screen);
        }
        _ => {
            let event = palette_event(command);
            if !companion {
                return event;
            }
            if let Some(event) = event {
                if let Some(view) = nav.source_view.as_mut() {
                    view.handle(event);
                } else if let Event::Key(key) = event {
                    if let Some(change) = nav.app.viewport_change(key) {
                        stage_view_change(nav, change);
                    } else {
                        nav.app.key(key);
                    }
                }
            }
        }
    }
    if companion {
        let view = companion_view(nav);
        window::reflect_contents_point(view);
        view.set_tree_focus(true);
    }
    None
}

/// The command waiting for the stage ([`run_visibility_command`]), run
/// once the stage has landed. Returns whether one ran, and the key to
/// handle for it, if any.
fn run_waiting_command(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
    target: Option<&InitialTarget>,
    screen: ScreenSize,
) -> (bool, Option<Event>) {
    if nav.staging() {
        return (false, None);
    }
    match nav.stage_wait.take() {
        Some(command) if command.companion_action() => {
            window::companion_command(companion_view(nav), command);
            (true, None)
        }
        Some(command) => (
            true,
            run_visibility_command(nav, startup, target, command, screen),
        ),
        None => (false, None),
    }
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

fn palette_event(command: ViewCommand) -> Option<Event> {
    let (code, modifiers) = match command {
        ViewCommand::SearchHeadings => (KeyCode::Char('t'), KeyModifiers::ALT),
        ViewCommand::IsearchForward => (KeyCode::Char('s'), KeyModifiers::CONTROL),
        ViewCommand::IsearchReverse => (KeyCode::Char('r'), KeyModifiers::CONTROL),
        ViewCommand::ToggleTree => (KeyCode::Char('t'), KeyModifiers::NONE),
        ViewCommand::AcceptTree => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::CancelTree => (KeyCode::Esc, KeyModifiers::NONE),
        ViewCommand::ShowMarks => (KeyCode::Char('r'), KeyModifiers::NONE),
        ViewCommand::ToggleDrawers => (KeyCode::Char('d'), KeyModifiers::NONE),
        ViewCommand::FoldChildren => (KeyCode::Right, KeyModifiers::ALT),
        ViewCommand::UnfoldChildren => (KeyCode::Left, KeyModifiers::ALT),
        ViewCommand::ToggleFold => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::FoldEntry => (KeyCode::Left, KeyModifiers::NONE),
        ViewCommand::UnfoldEntry => (KeyCode::Right, KeyModifiers::NONE),
        ViewCommand::Recenter => (KeyCode::Char('l'), KeyModifiers::CONTROL),
        ViewCommand::PreviousBuffer => (KeyCode::Char('['), KeyModifiers::NONE),
        ViewCommand::NextBuffer => (KeyCode::Char(']'), KeyModifiers::NONE),
        ViewCommand::FindDefinition => (KeyCode::Char('.'), KeyModifiers::ALT),
        ViewCommand::Suspend => (KeyCode::Char('z'), KeyModifiers::CONTROL),
        ViewCommand::MenuNext => (KeyCode::Down, KeyModifiers::NONE),
        ViewCommand::MenuPrevious => (KeyCode::Up, KeyModifiers::NONE),
        ViewCommand::MenuNextWrap => (KeyCode::Down, KeyModifiers::ALT),
        ViewCommand::MenuPreviousWrap => (KeyCode::Up, KeyModifiers::ALT),
        ViewCommand::MenuAccept => (KeyCode::Enter, KeyModifiers::NONE),
        ViewCommand::MenuCancel => (KeyCode::Esc, KeyModifiers::NONE),
        ViewCommand::InputStart => (KeyCode::Char('a'), KeyModifiers::CONTROL),
        ViewCommand::InputEnd => (KeyCode::Char('e'), KeyModifiers::CONTROL),
        ViewCommand::InputBackwardChar => (KeyCode::Char('b'), KeyModifiers::CONTROL),
        ViewCommand::InputForwardChar => (KeyCode::Char('f'), KeyModifiers::CONTROL),
        ViewCommand::InputBackwardWord => (KeyCode::Char('b'), KeyModifiers::ALT),
        ViewCommand::InputForwardWord => (KeyCode::Char('f'), KeyModifiers::ALT),
        ViewCommand::InputDeleteWord => (KeyCode::Char('d'), KeyModifiers::ALT),
        ViewCommand::InputCapitalizeWord => (KeyCode::Char('c'), KeyModifiers::ALT),
        ViewCommand::InputLowercaseWord => (KeyCode::Char('l'), KeyModifiers::ALT),
        ViewCommand::InputUppercaseWord => (KeyCode::Char('u'), KeyModifiers::ALT),
        ViewCommand::InputKillLine => (KeyCode::Char('k'), KeyModifiers::CONTROL),
        ViewCommand::InputKillAll => (KeyCode::Char('u'), KeyModifiers::CONTROL),
        ViewCommand::InputKillBackwardWord => (KeyCode::Char('w'), KeyModifiers::CONTROL),
        ViewCommand::InputDeleteBackward => (KeyCode::Backspace, KeyModifiers::NONE),
        ViewCommand::InputDeleteForward => (KeyCode::Delete, KeyModifiers::NONE),
        // The window's own keys, the same in every major mode.
        ViewCommand::LineDown => (KeyCode::Down, KeyModifiers::NONE),
        ViewCommand::LineUp => (KeyCode::Up, KeyModifiers::NONE),
        ViewCommand::PageDown => (KeyCode::Char(' '), KeyModifiers::NONE),
        ViewCommand::HalfPageDown => (KeyCode::PageDown, KeyModifiers::NONE),
        ViewCommand::HalfPageUp => (KeyCode::PageUp, KeyModifiers::NONE),
        ViewCommand::NextSibling => (KeyCode::Char('n'), KeyModifiers::NONE),
        ViewCommand::PreviousSibling => (KeyCode::Char('p'), KeyModifiers::NONE),
        ViewCommand::UpHeading => (KeyCode::Char('u'), KeyModifiers::NONE),
        ViewCommand::PopMark => (KeyCode::Char('b'), KeyModifiers::NONE),
        _ => return None,
    };
    Some(Event::Key(KeyEvent::new(code, modifiers)))
}

pub(super) fn run(
    source: &OutlineDocument<'_>,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    duplicate: Option<&crate::paths::DuplicateId>,
) -> io::Result<()> {
    run_interactive(source, path, target, zoom, None, false, duplicate)
}

/// Make the controlling terminal the viewer's standard input, after
/// standard input was read as the document: keys, the terminal checks and
/// the hangup watcher all use descriptor 0.
pub(super) fn take_terminal_input() -> io::Result<()> {
    key_input::use_controlling_terminal()
}

pub(super) fn run_file_picker(directory: &Path) -> io::Result<()> {
    let launcher = directory.join(crate::mode::LAUNCHER_NAME);
    let empty = OutlineDocument::from_source(mode_for(&launcher), "", &launcher);
    run_interactive(&empty, &launcher, None, false, None, true, None)
}

fn run_interactive(
    source: &OutlineDocument<'_>,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    initial_source_job: Option<WorkerJob<SourceView>>,
    launch_from_directory: bool,
    duplicate: Option<&crate::paths::DuplicateId>,
) -> io::Result<()> {
    let _fatal = fatal_signal::FatalSignals::register();
    key_input::watch_for_hangup();
    let result = panic_report::run_capturing(|| {
        run_core(
            source,
            path,
            target,
            zoom,
            initial_source_job,
            launch_from_directory,
            duplicate,
        )
    });
    // Workers may still wait on children (a project scan, git, delta);
    // they must not outlive the viewer, whether it quit or panicked.
    async_open::kill_child_groups();
    // Input ending (the terminal closed, or a fatal signal noticed while the
    // loop waited) is a quit, not a failure to report to a dead terminal.
    let result = match result {
        Err(error) if key_input::is_input_ended(&error) => Ok(()),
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

/// Resize whichever view is on screen to `screen` if it was laid out for
/// another size: a view kept in the history, on a stack, or behind a source
/// view misses the resize events that arrive while it is hidden. Returns
/// whether anything changed.
fn fit_active_view(
    screen: ScreenSize,
    app: &mut App,
    source_view: Option<&mut SourceView>,
    stage_rx: &mut Option<mpsc::Receiver<App>>,
) -> bool {
    if let Some(view) = source_view {
        // After a change of syntax theme the rows are highlighted again.
        window::CompanionView::pointer_window(view, None);
        window::synchronize_companion(view);
        let restyled = view.restyle();
        let (width, height, _, _) = view.panel_geometry();
        if (width, height) == (screen.width, screen.height) {
            return restyled;
        }
        view.resize(screen.width, screen.height);
        return true;
    }
    // After a theme swap the shown document renders again in the new
    // theme; other buffers do when they are fitted to a window.
    window::CompanionView::pointer_window(app, None);
    window::synchronize_companion(app);
    let restyled = app.restyle();
    let requested = app.layout_for_size(screen).rects.body.width;
    if (app.width, app.height) == (screen.width, screen.height) && app.rendered_width == requested {
        return restyled;
    }
    app.record_resize(screen.width, screen.height);
    if app.loading.is_none() && stage_rx.is_none() {
        *stage_rx = Some(spawn_view_update(app));
    }
    true
}

fn run_core(
    source: &OutlineDocument<'_>,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    initial_source_job: Option<WorkerJob<SourceView>>,
    launch_from_directory: bool,
    duplicate: Option<&crate::paths::DuplicateId>,
) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "interactive Org explorer needs a terminal",
        ));
    }
    // Before the first size query, so a resize from here on is never lost.
    let winch = WinchFlag::register();
    let (width, height) = terminal::size()?;
    // The one terminal size for this session. Every resize event updates it
    // before dispatch; views, pickers, jobs and the presenter all read it.
    let mut screen = ScreenSize {
        width: width as usize,
        height: height as usize,
    };
    let fast_section = if !zoom && source.len() > 64 * 1024 {
        match target.as_ref() {
            Some(target @ InitialTarget::Jump(JumpTarget::Id(_) | JumpTarget::Heading(_))) => {
                Some(zoom_source_section(source, target)?)
            }
            Some(target @ InitialTarget::Jump(_)) => zoom_source_section(source, target).ok(),
            _ => None,
        }
    } else {
        None
    };
    let stages = if target.is_some() {
        vec![source.len()]
    } else {
        stage_ends(source)
    };
    let first = stages[0];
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
        let mut app = App::from_document(
            &source.section(start..start + section.len()),
            path,
            width as usize,
            height as usize,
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
        let mut app = App::from_document(
            &source.section(0..first),
            path,
            width as usize,
            height as usize,
        );
        if stages.len() > 1 {
            app.total_source_lines = 0;
        }
        if let Some(target) = &target {
            app.apply_initial_target(target)?;
        }
        app
    };
    let _guard = TerminalGuard;
    let mut output = io::stdout();
    external::enter_terminal(&mut output)?;
    let background_ends: Vec<_> = if fast_section.is_some() {
        vec![source.len()]
    } else {
        stages.into_iter().skip(1).collect()
    };
    let stage_rx = if !background_ends.is_empty() {
        app.loading = Some((if fast_section.is_some() { 0 } else { first }, source.len()));
        let (tx, rx) = mpsc::channel();
        let owned_source = source.clone().into_owned();
        let owned_path = path.to_owned();
        spawn_named("ov-stage-render", move || {
            for end in background_ends {
                let mut prepared = App::from_document(
                    &owned_source.section(0..end),
                    &owned_path,
                    width as usize,
                    height as usize,
                );
                prepared.loading = (end < owned_source.len()).then_some((end, owned_source.len()));
                if tx.send(prepared).is_err() {
                    break;
                }
            }
        });
        Some(rx)
    } else {
        None
    };
    let mut redraw = true;
    let mut input_burst = 0;
    let mut frame = Canvas::default();
    let mut presenter = ScreenPresenter::default();
    // When the latest frame was drawn; the next waits a paced interval.
    let mut last_frame: Option<Instant> = None;
    let mut wheel_ramp = WheelRamp::default();
    let mut wheel_window = None;
    let mut page_ramp = PageRamp::default();
    let mut deferred_event: Option<Event> = None;
    let mut deferred_command: Option<ViewCommand> = None;
    let start_path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let mut root_path = start_path.clone();
    // What the window shows, its history and mark ring, and the buffers it
    // has left. Every file switch goes through `Navigation::switch_buffer`.
    let mut nav = Navigation::new(app, stage_rx, zoom, start_path.clone());
    let mut mouse_layout = nav.app.frame_layout();
    let mut input_frame = window::Frame::new(mouse_layout.frame, mouse_layout.window);
    let mut pending_initial_source = initial_source_job;
    // Input given while the first source file opens, or while a command
    // waits for a stage (`Navigation::stage_wait`), replayed in order once
    // the file is shown or the command has run.
    let mut typeahead: VecDeque<Event> = VecDeque::new();
    // The one minibuffer menu or panel over the window, if any.
    let mut overlay = if launch_from_directory {
        let mut picker =
            FilePicker::from_directory(path.parent().unwrap_or(Path::new(".")), nav.key());
        picker.adjust_viewport(&mut nav, screen.height);
        Overlay::FilePicker(Box::new(picker))
    } else {
        Overlay::None
    };
    let mut pending_source_open: Option<OpenJob> = None;
    // A return by `q` or `b` to a source file that is being read again.
    let mut pending_visit: Option<PendingVisit> = None;
    // When the frame of the source view on screen was first held for its
    // rows' colour (see `buffer::hold_for_styling`).
    let mut source_hold_since: Option<Instant> = None;
    let mut recent_files = if launch_from_directory {
        Vec::new()
    } else {
        vec![root_path.clone()]
    };
    let mut keymap = Keymap::document_defaults();
    let mut messages = MessageLog::default();
    let disk_setting = disk_log::load_setting();
    if let Some(dir) = disk_setting.dir {
        messages.enable_disk_log(disk_log::DiskLog::start(dir));
    }
    for problem in disk_setting.problems {
        messages.push_warning(format!("Config: {problem}"));
    }
    if launch_from_directory {
        messages.push(format!(
            "Choose a file in {}",
            display_home_path(path.parent().unwrap_or(Path::new(".")))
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
    let mut last_echo_path: Option<PathBuf> = None;
    let mut echo_notice: Option<(String, Option<Instant>)> = None;
    let mut echo_pulse: Option<LinkPulse> = None;
    let mut last_position_key: Option<(PathBuf, bool, usize)> = None;
    let mut position_notice: Option<PositionNotice> = None;
    let mut last_position_phase = 13;
    let mut mtime_notice: Option<PositionNotice> = None;
    let mut last_mtime_phase = 3;
    let mut position_echo = String::with_capacity(96);
    let mut mtime_echo = String::with_capacity(96);
    let mut echo_line = String::with_capacity(256);
    let mut which_key_due: Option<Instant> = None;
    let mut which_key_visible = false;
    // The frame in progress, from its input to its present; the first is
    // measured from launch.
    let mut frame_timer = FrameTimer::at_launch(Instant::now());
    loop {
        // SIGHUP or SIGTERM: return like a quit, which drops every job and
        // restores the terminal; `run_interactive` then kills the children.
        if fatal_signal::received().is_some() {
            return Ok(());
        }
        if deferred_event.is_none() {
            let (ran, key) = run_waiting_command(&mut nav, source, target.as_ref(), screen);
            deferred_event = key;
            redraw |= ran;
        }
        if pending_initial_source.is_none()
            && nav.stage_wait.is_none()
            && deferred_event.is_none()
            && !companion_view(&mut nav)
                .companion()
                .is_some_and(|tree| tree.accepting)
        {
            deferred_event = typeahead.pop_front();
        }
        companion_view(&mut nav).pointer_window(None);
        let focused = window::WindowId(usize::from(companion_view(&mut nav).tree_focused()));
        select_input_window(
            &mut input_frame,
            window::MouseTarget::Window(focused),
            &mut keymap,
            &mut which_key_due,
            &mut which_key_visible,
        );
        let now = Instant::now();
        frame_timer.pass(now);
        if fit_active_view(
            screen,
            &mut nav.app,
            nav.source_view.as_mut(),
            &mut nav.stage_rx,
        ) {
            input_burst = 0;
            redraw = true;
        }
        if nav.source_view.is_none() && nav.app.stage_start.is_some() {
            redraw |= run_search_stage(&mut nav, key_input::poll(Duration::ZERO)?);
        }
        // Input takes priority over a completed background render.
        let input_ready = nav.stage_rx.is_some() && key_input::poll(Duration::ZERO)?;
        // A command waiting for the stage holds input back anyway.
        if nav.stage_rx.is_some() && (!input_ready || input_burst >= 32 || nav.stage_wait.is_some())
        {
            input_burst = 0;
            let rx = nav.stage_rx.as_ref().unwrap();
            match rx.try_recv() {
                Ok(mut next) => {
                    let done = next.loading.is_none();
                    let geometry_changed = (next.width, next.height)
                        != (nav.app.width, nav.app.height)
                        || next.rendered_width != nav.app.frame_layout().rects.body.width;
                    if done && nav.app.loading.is_none() && geometry_changed {
                        // Keep the current complete image while one new
                        // stage catches up to the latest resize.
                        nav.stage_rx = Some(spawn_view_update(&nav.app));
                        continue;
                    }
                    if geometry_changed {
                        // Loading stages still advance source progress.
                        // Display their styled rows clipped to current
                        // geometry, then restage after loading finishes.
                        next.width = nav.app.width;
                        next.height = nav.app.height;
                    }
                    nav.app.adopt_stage(next);
                    if done {
                        nav.stage_rx = geometry_changed.then(|| spawn_view_update(&nav.app));
                    }
                    redraw = true;
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    nav.stage_rx = None;
                    if let Some((show_drawers, folded)) = nav.app.pending_view.take() {
                        nav.app.stage_show_drawers(show_drawers);
                        nav.app.folded = folded;
                        nav.app.viewport_preview = None;
                    }
                    nav.app.loading = None;
                    nav.app.echo_message =
                        Some("Could not finish loading this file".to_owned().into());
                    redraw = true;
                    continue;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        } else if input_ready {
            input_burst += 1;
        }
        if which_key_due.is_some_and(|due| now >= due) {
            which_key_due = None;
            which_key_visible = true;
            redraw = true;
        }
        if nav.source_view.as_mut().map_or_else(
            || nav.app.expire_link_flash(now),
            |view| view.expire_link_flash(now),
        ) {
            redraw = true;
        }
        // A held header ends at its hold or with the fast scrolling.
        if nav.header_mut().expire(now) {
            redraw = true;
        }
        if let Some(pulse) = &mut echo_pulse {
            if pulse.finished(now) {
                echo_pulse = None;
                redraw = true;
            } else if pulse.advance(now) {
                redraw = true;
            }
        }
        if let Some(amount) = wheel_ramp.take_due(&mut nav.pace, Instant::now()) {
            companion_view(&mut nav)
                .pointer_window(wheel_window.map(|window| window == window::WindowId(1)));
            apply_wheel_delta(&mut nav, amount);
            window::synchronize_companion(companion_view(&mut nav));
            companion_view(&mut nav).pointer_window(None);
            redraw = true;
        }
        if let Overlay::Confirm(confirmation) = &mut overlay {
            match confirmation.tick(now) {
                Tick::Unchanged => {}
                Tick::Changed => redraw = true,
                Tick::Expired => {
                    if let Some(confirmation) = overlay.take_confirmation() {
                        settle_confirmation(
                            &mut nav,
                            &mut messages,
                            confirmation,
                            Answer::TimedOut,
                        );
                    }
                    redraw = true;
                }
            }
        }
        if let Overlay::FileInfo(info) = &mut overlay {
            if info.poll() {
                if let Some(error) = info.error() {
                    echo_notice = Some((
                        format!("File info: {error}"),
                        Some(Instant::now() + Duration::from_secs(5)),
                    ));
                }
                redraw = true;
            }
        }
        if let Some(notice) = &mtime_notice {
            let phase = notice.phase(Instant::now());
            if phase != last_mtime_phase {
                last_mtime_phase = phase;
                if notice.expired(Instant::now()) {
                    mtime_notice = None;
                }
                redraw = true;
            }
        }
        if let Some(notice) = &position_notice {
            let phase = notice.phase(Instant::now());
            if phase != last_position_phase {
                last_position_phase = phase;
                if notice.expired(Instant::now()) {
                    position_notice = None;
                }
                redraw = true;
            }
        }
        // Background panics and failed detached programs are drained once
        // per loop pass. Both wake a loop that is waiting for input (see
        // `wake`), so a notice shows at once without idle polling.
        for notice in panic_report::take_background_notices()
            .into_iter()
            .chain(external::take_notices())
        {
            messages.push_error(notice.clone());
            echo_notice = Some((notice, Some(Instant::now() + Duration::from_secs(5))));
            redraw = true;
        }
        if messages.disk.is_some() {
            // The disk log's records say where the viewer was.
            messages.set_disk_context(
                &nav.current_path,
                nav.major_mode(),
                (screen.width, screen.height),
            );
            messages.poll_disk_log();
        }
        // A document the fused render refused is noted in `*log*`, once
        // per file and construct, when its whole text has rendered (not
        // for an earlier stage of a large file, cut mid-element).
        if nav.source_view.is_none() && !nav.staging() {
            if let Some((what, line)) = nav.app.take_render_fallback() {
                messages.push_render_fallback(&nav.app.path, nav.app.major_mode, line, what);
            }
        }
        if echo_notice
            .as_ref()
            .and_then(|(_, until)| *until)
            .is_some_and(|until| Instant::now() >= until)
        {
            echo_notice = None;
            redraw = true;
        }
        if last_echo_path.as_ref() != Some(&nav.current_path) {
            let current: &dyn PositionData = nav
                .source_view
                .as_ref()
                .map_or(&nav.app as &dyn PositionData, |view| {
                    view as &dyn PositionData
                });
            mtime_notice = current.modified_label().map(|label| PositionNotice {
                label: label.to_owned(),
                since: Instant::now(),
                fade: NoticeFade::Mtime,
            });
            last_mtime_phase = 0;
            if logs_open(
                last_echo_path.is_none(),
                nav.is_virtual(),
                pending_source_open.is_some(),
                &recent_files,
                &nav.current_path,
            ) {
                messages.push_opened(&nav.current_path);
            }
            last_echo_path = Some(nav.current_path.clone());
        }
        if let Some((status, kind)) = echo_notice
            .as_ref()
            .map(|(message, _)| (message.as_str(), EchoKind::Logged))
            .or_else(|| match &overlay {
                Overlay::FilePicker(picker) => picker.echo().map(|text| (text, EchoKind::Logged)),
                _ => None,
            })
            .or_else(|| nav.source_view.as_ref().and_then(SourceView::echo))
            .or(nav
                .app
                .echo_message
                .as_ref()
                .map(|echo| (&**echo, echo.kind())))
        {
            messages.note_echo(status, kind);
        }
        if nav.refresh_generated(&session_data(&messages, &keymap, nav.major_mode())) {
            frame_timer.log_refreshed();
            redraw = true;
        }
        if !matches!(
            overlay,
            Overlay::FilePicker(_)
                | Overlay::MarkPicker(_)
                | Overlay::CommandPalette(_)
                | Overlay::ThemePicker(_)
        ) {
            let active = file_location(
                &nav.app,
                nav.source_view.as_ref(),
                &nav.current_path,
                nav.current_revision.as_deref(),
            )
            .path;
            if recent_files.last() != Some(&active) {
                recent_files.retain(|path| *path != active);
                recent_files.push(active);
            }
        }
        let mut early_event = None;
        if redraw {
            let menu_active = overlay.is_menu();
            let panel_active = menu_active
                || nav.source_view.as_ref().map_or(
                    nav.app.search().is_some() || nav.app.tree_search().is_some(),
                    |view| !view.position_notice_allowed(),
                );
            if panel_active {
                position_notice = None;
            }
            if menu_active {
                mtime_notice = None;
            }
            let position: &dyn PositionData = nav
                .source_view
                .as_ref()
                .map_or(&nav.app as &dyn PositionData, |view| {
                    view as &dyn PositionData
                });
            let (tree, line) = position.position_key();
            if position.link_pulse_line() == Some(line) {
                position_notice = None;
            }
            let position_changed =
                last_position_key
                    .as_ref()
                    .is_none_or(|(path, old_tree, old_line)| {
                        path != position.position_path() || *old_tree != tree || *old_line != line
                    });
            if position_changed {
                let show_notice = should_show_position_notice(
                    last_position_key
                        .as_ref()
                        .map(|(path, _, _)| path.as_path()),
                    position,
                    line,
                    panel_active,
                );
                last_position_key = Some((position.position_path().to_owned(), tree, line));
                if show_notice {
                    position_notice = Some(PositionNotice {
                        label: position.position_label(),
                        since: Instant::now(),
                        fade: NoticeFade::Position,
                    });
                    last_position_phase = 0;
                } else {
                    position_notice = None;
                }
            }
            let previewing = overlay.preview_mut().is_some()
                || (companion_view(&mut nav).tree_focused()
                    && nav.source_view.as_ref().map_or_else(
                        || nav.app.frame_layout().companion.is_some(),
                        |view| view.frame_layout().companion.is_some(),
                    ));
            let frame_deadline = last_frame.map(|drawn| {
                drawn + paced_frame_interval(screen.width, &nav.pace, previewing, Instant::now())
            });
            let remaining = frame_wait(frame_deadline, Instant::now());
            if !remaining.is_zero() {
                let pacing = Instant::now();
                if let Some(input) = deferred_event.take() {
                    early_event = Some(input);
                } else if key_input::poll(remaining)? {
                    early_event = Some(key_input::read()?);
                }
                frame_timer.add_paced(pacing.elapsed());
            }
            let companion_pending = companion_view(&mut nav).tree_focused()
                && companion_view(&mut nav)
                    .companion()
                    .is_some_and(|tree| tree.shown && tree.previewed != Some(tree.cursor))
                && nav.source_view.as_ref().map_or_else(
                    || nav.app.frame_layout().companion.is_some(),
                    |view| view.frame_layout().companion.is_some(),
                );
            let geometry_pending = nav.source_view.is_none()
                && (nav.app.rendered_width != nav.app.frame_layout().rects.body.width
                    || nav.app.rendered_height != nav.app.height);
            let window_held = early_event.is_none()
                && (geometry_pending
                    || companion_pending
                    || hold_window_frame(
                        &mut nav,
                        &overlay,
                        &mut source_hold_since,
                        Instant::now(),
                    ));
            if window_held {
                frame_timer.hold(Instant::now());
                if let Some(input) = deferred_event.take() {
                    early_event = Some(input);
                } else if key_input::poll(CODE_HOLD_POLL)? {
                    early_event = Some(key_input::read()?);
                } else {
                    continue;
                }
            }
            if early_event.is_none() {
                frame_timer.drawing(now);
                frame_timer.canvas(Instant::now());
                // Build a complete frame before touching the terminal, then
                // paint only changed body rows. Fixed rows remain intact.
                let ScreenSize {
                    width: screen_width,
                    height: screen_height,
                } = screen;
                let which_key = (!menu_active && which_key_visible)
                    .then(|| keymap.which_key(screen_width))
                    .flatten();
                let layout = nav
                    .source_view
                    .as_ref()
                    .map_or_else(|| nav.app.frame_layout(), SourceView::frame_layout);
                frame.begin_frame(screen_width, screen_height);
                if let Overlay::FileInfo(info) = &mut overlay {
                    frame.copy_from(info.cached_canvas(screen_width, screen_height)?);
                } else {
                    let fast_until = nav.pace.fast_until(header_line::FAST_SCROLL_GAP);
                    nav.header_mut().note_pace(fast_until);
                    if let Some(view) = nav.source_view.as_mut() {
                        view.draw_in(&mut frame, layout, Instant::now())?;
                    } else {
                        nav.app.draw_in(&mut frame, layout)?;
                    }
                    overlay.draw(&mut frame, screen)?;
                }
                let position_visible = position_notice
                    .as_ref()
                    .is_some_and(|notice| notice.render_into(Instant::now(), &mut position_echo));
                let mtime_visible = mtime_notice.as_ref().is_some_and(|notice| {
                    !menu_active && notice.render_into(Instant::now(), &mut mtime_echo)
                });
                let left_echo = match &overlay {
                    Overlay::FilePicker(picker) => picker.echo(),
                    Overlay::Xref(picker) => picker.error_message(),
                    Overlay::MarkPicker(picker) => picker.preview.error.as_deref(),
                    Overlay::CommandPalette(_) | Overlay::ThemePicker(_) | Overlay::Confirm(_) => {
                        None
                    }
                    Overlay::None | Overlay::FileInfo(_) => echo_notice
                        .as_ref()
                        .map(|(message, _)| message.as_str())
                        .or_else(|| nav.source_view.as_ref().and_then(SourceView::echo_message))
                        .or(nav.app.echo_message.as_deref())
                        .or(position_visible.then_some(position_echo.as_str())),
                };
                let echo_visible = echo_with_right_into(
                    &mut echo_line,
                    left_echo,
                    mtime_visible.then_some(mtime_echo.as_str()),
                    screen_width,
                );
                let shown_echo_pulse = echo_pulse.as_ref().filter(|pulse| {
                    echo_notice
                        .as_ref()
                        .is_some_and(|(message, _)| left_echo == Some(message.as_str()))
                        && pulse.active(Instant::now())
                });
                draw_echo_area_in(
                    &mut frame,
                    layout.echo,
                    which_key.as_deref(),
                    echo_visible.then_some(echo_line.as_str()),
                    shown_echo_pulse,
                );
                let writing = Instant::now();
                presenter.present(&mut output, &mut frame)?;
                mouse_layout = layout;
                if let Some(outlier) = frame_timer.presented(writing, Instant::now()) {
                    // Over budget: to `*log*` only, never the echo area.
                    messages.push_frame(frame_report(
                        outlier,
                        &nav,
                        &keymap,
                        screen,
                        presenter.last_written(),
                    ));
                }
                let hand_pointer = overlay.is_none()
                    && nav
                        .source_view
                        .as_ref()
                        .map_or_else(|| nav.app.hovering_link(), SourceView::hovering_link);
                presenter.set_pointer_shape(&mut output, hand_pointer)?;
                last_frame = Some(Instant::now());
                redraw = false;
            }
        } else {
            // Nothing to draw: an input that changed nothing ends here.
            frame_timer = FrameTimer::default();
        }
        if early_event.is_none() && deferred_event.is_none() {
            let pulse_due = nav.source_view.as_ref().map_or_else(
                || nav.app.link_flash_deadline(),
                SourceView::link_flash_deadline,
            );
            let pulse_due = [
                pulse_due,
                echo_pulse.as_ref().map(LinkPulse::next_deadline),
                nav.header().due(),
                overlay.due(),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(due) = pulse_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    // Each pulse frame loops back before the source view's
                    // own poll below, so take the highlight worker's rows
                    // here too; otherwise rows reached during a pulse stay
                    // plain until it ends.
                    if let Some(view) = &mut nav.source_view {
                        if view.poll() {
                            redraw = true;
                        }
                    }
                    continue;
                }
            }
            if let Some(job) = &pending_initial_source {
                if let Some(result) = job.poll() {
                    pending_initial_source = None;
                    match result {
                        Ok(view) => {
                            let (width, height, _, _) = view.panel_geometry();
                            if (width, height) != (screen.width, screen.height) {
                                let mark = view.mark();
                                pending_initial_source = Some(prepare_existing_source(
                                    view,
                                    mark,
                                    screen.width,
                                    screen.height,
                                    None,
                                ));
                            } else {
                                nav.source_view = Some(view);
                                messages.push_opened(&nav.current_path);
                            }
                            redraw = true;
                            continue;
                        }
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                if !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if let Some(job) = &pending_source_open {
                if let Some(opened) = job.poll() {
                    pending_source_open = None;
                    nav.app.echo_message = None;
                    match opened {
                        Ok(opened) => {
                            // The switch to it is logged like any other open.
                            pending_source_open =
                                finish_open(&mut nav, &mut messages, opened, screen);
                            if let Some(job) = &pending_source_open {
                                messages.push(job.opening_status());
                            }
                            echo_notice = None;
                        }
                        Err(error) => {
                            echo_notice =
                                Some((error, Some(Instant::now() + Duration::from_secs(5))));
                        }
                    }
                    redraw = true;
                    continue;
                }
            }
            if let Some(pending) = &pending_visit {
                if let Some(result) = pending.job.poll() {
                    let failure = result
                        .as_ref()
                        .err()
                        .map(|error| pending.failure_message(error));
                    let PendingVisit { saved, route, .. } = pending_visit.take().unwrap();
                    match result {
                        Ok(Opened::Source(view)) => {
                            let (width, height, _, _) = view.panel_geometry();
                            if (width, height) != (screen.width, screen.height) {
                                let mark = saved.source_mark();
                                pending_visit = Some(PendingVisit {
                                    saved,
                                    route,
                                    job: prepare_resized_visit(
                                        *view,
                                        mark,
                                        screen.width,
                                        screen.height,
                                    ),
                                });
                            } else {
                                nav.finish_visit(route, *view);
                            }
                        }
                        Ok(Opened::Document(opened)) => {
                            nav.finish_visit_document(route, *opened);
                            fit_shown_document(&mut nav, screen);
                        }
                        Ok(_) => {
                            nav.return_failed(saved, route);
                            echo_notice = Some((
                                "Could not reopen file".to_owned(),
                                Some(Instant::now() + Duration::from_secs(5)),
                            ));
                        }
                        Err(_) => {
                            nav.return_failed(saved, route);
                            echo_notice = Some((
                                failure.unwrap_or_default(),
                                Some(Instant::now() + Duration::from_secs(5)),
                            ));
                        }
                    }
                    redraw = true;
                    continue;
                }
                if !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if let Overlay::FilePicker(picker) = &mut overlay {
                if picker.poll_scan() {
                    if let Some(notice) = picker.scan_notice() {
                        messages.push_warning(notice.to_owned());
                    }
                    // The scan may have changed the selection (in launcher
                    // mode it makes the first one); preview it.
                    let session = session_data(&messages, &keymap, nav.major_mode());
                    picker.show_selection(&mut nav, &session, screen.height);
                    redraw = true;
                    continue;
                }
            }
            if let Overlay::MarkPicker(picker) = &mut overlay {
                if picker.poll_labels() {
                    redraw = true;
                    continue;
                }
            }
            // The one preview pipeline of every picker: take a loaded
            // preview, and publish it once its rows are styled.
            if let Some(preview) = overlay.preview_mut() {
                if let Some(accept) = preview.poll(&mut nav) {
                    if accept {
                        // Enter came while this preview was readied.
                        deferred_event = Some(Event::Key(KeyEvent::new(
                            KeyCode::Enter,
                            KeyModifiers::NONE,
                        )));
                    }
                    redraw = true;
                    continue;
                }
                let interval = preview.poll_interval();
                if preview.waiting() && !key_input::poll(interval)? {
                    continue;
                }
            }
            if let Overlay::MarkPicker(picker) = &mut overlay {
                if picker.label_job.is_some() && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if pending_source_open.is_some() && !key_input::poll(Duration::from_millis(16))? {
                continue;
            }
            if let Overlay::Xref(picker) = &mut overlay {
                if picker.poll() {
                    let unique = picker.unique_result();
                    if let Some(view) = &mut nav.source_view {
                        view.set_external_picker_rows(
                            unique.is_none().then(|| picker.rows(screen.height)),
                        );
                    }
                    if let Some(candidate) = unique {
                        // A unique result is followed at once, like a link.
                        overlay = Overlay::None;
                        if let Some(job) =
                            follow_xref(&mut nav, &mut messages, &candidate.link(), screen)
                        {
                            messages.push(job.opening_status());
                            echo_notice = None;
                            pending_source_open = Some(job);
                        }
                    }
                    redraw = true;
                    continue;
                }
                if picker.waiting() && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if let Some(view) = &mut nav.source_view {
                if view.poll() {
                    redraw = true;
                    continue;
                }
                if view.waiting() && !key_input::poll(Duration::from_millis(16))? {
                    continue;
                }
            }
            if nav.source_view.is_none()
                && (nav.app.stage_drop || nav.app.stage_start.is_some())
                && run_search_stage(&mut nav, key_input::poll(Duration::ZERO)?)
            {
                redraw = true;
                continue;
            }
            if nav.stage_rx.is_some()
                && !poll_before_scroll_tail(Duration::from_millis(40), &wheel_ramp, &nav.pace)?
            {
                redraw = false;
                continue;
            }
            if nav.source_view.is_none() && !key_input::poll(Duration::ZERO)? {
                if nav.app.poll_code_highlighting() {
                    redraw = true;
                    continue;
                }
                if nav.app.waiting_for_code_highlighting()
                    && !key_input::poll(Duration::from_millis(16))?
                {
                    continue;
                }
            }
            if nav.source_view.is_none()
                && nav.stage_rx.is_none()
                && !key_input::poll(Duration::ZERO)?
                && nav.app.prefetch_code_row()
            {
                continue;
            }
            if matches!(&overlay, Overlay::FilePicker(picker) if picker.waiting())
                && !key_input::poll(Duration::from_millis(30))?
            {
                continue;
            }
        }
        if early_event.is_none() && deferred_event.is_none() {
            if let Some(due) = which_key_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            if let Some((_, Some(until))) = &echo_notice {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero()
                    || !poll_before_scroll_tail(
                        remaining.min(Duration::from_millis(100)),
                        &wheel_ramp,
                        &nav.pace,
                    )?
                {
                    continue;
                }
            }
            if let Some(notice) = &position_notice {
                if !poll_before_scroll_tail(
                    notice.until_next_phase(Instant::now()),
                    &wheel_ramp,
                    &nav.pace,
                )? {
                    continue;
                }
            }
            if mtime_notice.is_some()
                && !poll_before_scroll_tail(Duration::from_millis(100), &wheel_ramp, &nav.pace)?
            {
                continue;
            }
            if matches!(&overlay, Overlay::FileInfo(info) if info.waiting())
                && !key_input::poll(Duration::from_millis(30))?
            {
                continue;
            }
        }
        let mut input = if let Some(input) = early_event.or_else(|| deferred_event.take()) {
            input
        } else {
            let flash_due = nav.source_view.as_ref().map_or_else(
                || nav.app.link_flash_deadline(),
                SourceView::link_flash_deadline,
            );
            let flash_due = [
                flash_due,
                echo_pulse.as_ref().map(LinkPulse::next_deadline),
                nav.header().due(),
                overlay.due(),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(due) = flash_due {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            if let Some(due) = wheel_ramp.tail_due(&nav.pace) {
                if !key_input::poll(due.saturating_duration_since(Instant::now()))? {
                    continue;
                }
            }
            match missed_resize(
                &winch,
                screen,
                || key_input::poll(Duration::ZERO),
                terminal::size,
            )? {
                Some(resize) => resize,
                None => key_input::read()?,
            }
        };
        if wake::is_wake(&input, screen.width, screen.height) {
            // The loop top already drained what the wake was for.
            frame_timer.input(Instant::now(), Trigger::Wake);
            continue;
        }
        frame_timer.input(Instant::now(), Trigger::of(&input));
        if ignored_input(&input) {
            continue;
        }
        // Override keys (`M--` quits) run before startup, overlays, pickers,
        // prompts and searches see the key. Returning drops every job and
        // overlay and restores the terminal, exactly like `x q`.
        if override_quits(&mut keymap, &input) {
            return Ok(());
        }
        // C-l repaints the whole screen only in a document or source view;
        // in a minibuffer or picker it keeps its own meaning (the file
        // picker's parent directory, recentering a search).
        let minibuffer_open = !overlay.is_none()
            || nav.source_view.as_ref().map_or(
                nav.app.search().is_some() || nav.app.tree_search().is_some(),
                |view| view.input_mode().is_some_and(|mode| mode != KeyMode::Tree),
            );
        let refreshes =
            matches!(input, Event::FocusGained) || refreshes_screen(&input, minibuffer_open);
        // A size that no longer matches the terminal becomes a resize event
        // here, before anything reads `screen`; the input is replayed next
        // (the read above always leaves `deferred_event` empty), and a
        // replayed C-l refreshes the tmux clients then.
        let checks_size = winch.take() || refreshes;
        let (resized, replay) = resize_on_size_change(input, checks_size, screen, terminal::size);
        input = resized;
        if replay.is_some() {
            deferred_event = replay;
        } else if refreshes {
            refresh_tmux_clients();
        }
        let focus_gained = matches!(input, Event::FocusGained);
        let manual_refresh = refreshes_screen(&input, minibuffer_open);
        if matches!(input, Event::Key(_) | Event::Mouse(_) | Event::Resize(..)) {
            let now = Instant::now();
            if nav.pace.input(now, frame_interval(screen.width)) {
                // The first input after a pause draws at once, even right
                // after a background frame; only later inputs are paced.
                last_frame = None;
            }
        }
        if let Event::Resize(width, height) = input {
            screen = ScreenSize {
                width: width as usize,
                height: height as usize,
            };
        }
        if matches!(input, Event::Resize(..)) || focus_gained || manual_refresh {
            presenter.invalidate();
            redraw = true;
        }
        if pending_initial_source.is_some()
            || nav.stage_wait.is_some()
            || companion_view(&mut nav)
                .companion()
                .is_some_and(|tree| tree.accepting)
        {
            match typeahead_input(&input) {
                TypeaheadInput::Quit if pending_initial_source.is_some() => return Ok(()),
                TypeaheadInput::Quit | TypeaheadInput::Queue => {
                    if typeahead.len() < MAX_TYPEAHEAD {
                        typeahead.push_back(input);
                    }
                }
                TypeaheadInput::Resize(width, height) => {
                    nav.app.record_resize(width as usize, height as usize);
                    redraw = true;
                }
                TypeaheadInput::Ignore => {}
            }
            continue;
        }
        // Queued terminal input is routed once, after startup waits, through
        // the geometry of the completed frame. All handlers below read local
        // coordinates; the frame's menus retain their own target and origin.
        let mouse_target = if let Event::Mouse(mouse) = input {
            let Some(routed) = mouse_layout.route_mouse(mouse) else {
                if mouse.kind == MouseEventKind::Moved && !overlay.is_menu() {
                    redraw |= companion_view(&mut nav).pointer_window(Some(true));
                    companion_view(&mut nav).pointer_window(None);
                }
                continue;
            };
            debug_assert!(input_frame.owns(mouse_layout));
            if routed.target == window::MouseTarget::Window(window::WindowId(1))
                && !overlay.is_menu()
            {
                if let Some(binding) =
                    window::inactive_companion_mouse(companion_view(&mut nav), routed.event)
                {
                    let target = if binding.command == ViewCommand::ToggleTree {
                        routed.target
                    } else {
                        window::MouseTarget::Window(window::WindowId(0))
                    };
                    select_input_window(
                        &mut input_frame,
                        target,
                        &mut keymap,
                        &mut which_key_due,
                        &mut which_key_visible,
                    );
                    window::run_companion_mouse(companion_view(&mut nav), binding);
                    redraw = true;
                    continue;
                }
            }
            if matches!(mouse.kind, MouseEventKind::Down(_)) && !overlay.is_menu() {
                redraw |= select_input_window(
                    &mut input_frame,
                    routed.target,
                    &mut keymap,
                    &mut which_key_due,
                    &mut which_key_visible,
                );
            }
            let local = routed.event;
            if matches!(routed.target, window::MouseTarget::Frame(_))
                && mouse.kind == MouseEventKind::Moved
                && !overlay.is_menu()
            {
                redraw |= companion_view(&mut nav).pointer_window(Some(true));
                companion_view(&mut nav).pointer_window(None);
            }
            if wheel_direction(mouse.kind).is_some() {
                let target = match routed.target {
                    window::MouseTarget::Window(window) => Some(window),
                    _ => None,
                };
                if wheel_window != target {
                    wheel_ramp = WheelRamp::default();
                    wheel_window = target;
                }
            }
            if !overlay.is_menu() {
                if let window::MouseTarget::Window(target) = routed.target {
                    let tree = target == window::WindowId(1);
                    if matches!(mouse.kind, MouseEventKind::Down(_)) {
                        window::focus_companion(companion_view(&mut nav), tree, false);
                    }
                    redraw |= companion_view(&mut nav).pointer_window(Some(tree));
                }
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
        nav.pace.motion(motion, Instant::now());
        let pending_redraw = redraw;
        if echo_notice
            .as_ref()
            .is_some_and(|(_, until)| until.is_some())
            && clears_echo(&input)
        {
            echo_notice = None;
        }
        if pending_source_open.is_some() && cancels_pending_open(&input) {
            let cancelled = pending_source_open.take().unwrap().cancelled_status();
            echo_notice = Some((cancelled, Some(Instant::now() + Duration::from_secs(2))));
            redraw = true;
            continue;
        }
        // A step still being prepared when `[` or `]` arrives: the next step
        // continues from it, so held or repeated keys walk on.
        let mut cancelled_step = None;
        if pending_visit.is_some() && matches!(input, Event::Key(_) | Event::Mouse(_)) {
            let PendingVisit { saved, route, .. } = pending_visit.take().unwrap();
            if route == Return::Step {
                cancelled_step = Some((saved.path.clone(), saved.revision.clone()));
            }
            nav.restore_return(saved, route);
        }
        if let Overlay::FileInfo(info) = &mut overlay {
            match info.handle(&input) {
                FileInfoAction::Keep => {}
                FileInfoAction::Skin(skin) => {
                    echo_notice = Some((
                        format!("File info skin: {skin}"),
                        Some(Instant::now() + Duration::from_secs(2)),
                    ));
                }
                FileInfoAction::Close => overlay = Overlay::None,
            }
            redraw = true;
            continue;
        }
        if let Overlay::Confirm(confirmation) = &overlay {
            // The confirmation window takes every input before any other
            // handler, keys through its mode's map; only a resize or a
            // focus change goes on as usual.
            let response = confirmation.respond(&input, |key| {
                keymap.set_modes(
                    nav.major_mode(),
                    &active_minor_modes(&input_frame, &overlay, |window| {
                        (window == input_frame.selected())
                            .then(|| window_minor_mode(&nav))
                            .flatten()
                    }),
                    &[],
                );
                match keymap.feed(key) {
                    KeyResolution::Command(command) => Some(command),
                    _ => None,
                }
            });
            match response {
                ConfirmResponse::Answer(answer) => {
                    if let Some(confirmation) = overlay.take_confirmation() {
                        settle_confirmation(&mut nav, &mut messages, confirmation, answer);
                    }
                    redraw = true;
                    continue;
                }
                ConfirmResponse::Keep => continue,
                ConfirmResponse::PassThrough => {}
            }
        }
        if clears_buffer_echo(&input) {
            // The message reported the previous command; the log keeps it.
            set_echo(&mut nav.app, nav.source_view.as_mut(), None);
        }
        if let Event::Mouse(mouse) = input {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && mouse_target == Some(window::MouseTarget::Window(mouse_layout.window))
                && !overlay.is_menu()
            {
                let modeline_row = mouse_layout.rects.modeline.y - mouse_layout.rects.total.y;
                let hit = nav.source_view.as_ref().map_or_else(
                    || {
                        modeline_filename_hit(
                            &nav.app,
                            mouse_layout.rects.total.width,
                            mouse.row as usize,
                            mouse.column as usize,
                            modeline_row,
                        )
                    },
                    |view| {
                        modeline_filename_hit(
                            view,
                            mouse_layout.rects.total.width,
                            mouse.row as usize,
                            mouse.column as usize,
                            modeline_row,
                        )
                    },
                );
                if hit {
                    if let Some(opened) = command_overlay(
                        ViewCommand::OpenProjectFile,
                        &mut nav,
                        &root_path,
                        &recent_files,
                        screen.height,
                    ) {
                        overlay = opened;
                    }
                    redraw = true;
                    continue;
                }
            }
        }
        keymap.set_modes(
            nav.major_mode(),
            &active_minor_modes(&input_frame, &overlay, |window| {
                (window == input_frame.selected())
                    .then(|| window_minor_mode(&nav))
                    .flatten()
            }),
            &[],
        );
        let mut picker_command = None;
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release {
                let resolution = deferred_command
                    .take()
                    .map_or_else(|| keymap.feed(key), KeyResolution::Command);
                which_key_visible = false;
                which_key_due = matches!(resolution, KeyResolution::Prefix)
                    .then(|| Instant::now() + WHICH_KEY_DELAY);
                match resolution {
                    KeyResolution::Prefix | KeyResolution::Undefined => {
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Quit) => return Ok(()),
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
                            &mut nav,
                            &root_path,
                            &recent_files,
                            screen.height,
                        ) {
                            overlay = opened;
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Execute) => {
                        let palette = CommandPalette::new(&keymap, nav.major_mode());
                        palette.adjust_viewport(&mut nav.app, &mut nav.source_view, screen.height);
                        overlay = Overlay::CommandPalette(palette);
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::OrgEnter) => {
                        if let Some(job) =
                            run_org_enter(&mut nav, source, &mut messages, &mut overlay, screen)
                        {
                            echo_notice = None;
                            pending_source_open = Some(job);
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.companion_action() => {
                        run_companion_command(&mut nav, source, target.as_ref(), command, screen)?;
                        redraw = true;
                        continue;
                    }
                    // A fold, drawer or narrowing command, which waits while
                    // the document stages; one the window's key handler
                    // carries out (`RET`, `d`) goes on as its key otherwise.
                    KeyResolution::Command(command)
                        if command.changes_visibility()
                            && (nav.staging()
                                || !command.passes_key_through()
                                || command.folds_contents()
                                    && companion_view(&mut nav).tree_focused()) =>
                    {
                        if let Some(key) = run_visibility_command(
                            &mut nav,
                            source,
                            target.as_ref(),
                            command,
                            screen,
                        ) {
                            deferred_event = Some(key);
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command) if command.changes_heading_display() => {
                        run_heading_display_command(&mut nav, command);
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::ShowFileMarks) => {
                        // `g m`: the mark picker over this buffer's marks;
                        // `r` opens it over the global ring.
                        match open_mark_picker(&mut nav, source, screen.height, MarkRing::Buffer) {
                            Ok(picker) => overlay = Overlay::MarkPicker(Box::new(picker)),
                            Err(message) => nav.echo(message),
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::FindDefinition) => {
                        if let Some(view) = &mut nav.source_view {
                            let picker = XrefPicker::new(view);
                            view.set_external_picker_rows(Some(picker.rows(screen.height)));
                            overlay = Overlay::Xref(picker);
                        } else {
                            nav.app.echo_message =
                                Some("Definition search needs a source buffer".to_owned().into());
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::FindFileParentDirectory
                        | ViewCommand::FindFileChildDirectory
                        | ViewCommand::FindFileAnchorDirectory
                        | ViewCommand::FindFileToggleRoot),
                    ) => picker_command = Some(command),
                    KeyResolution::Command(ViewCommand::EditInEditor) => {
                        let location = file_location(
                            &nav.app,
                            nav.source_view.as_ref(),
                            &nav.current_path,
                            nav.current_revision.as_deref(),
                        );
                        let (line, column) = nav.source_view.as_ref().map_or_else(
                            || nav.app.editor_position(location.mark.source_line),
                            |view| (location.mark.source_line, view.editor_column()),
                        );
                        let launch = if crate::paths::is_stdin_buffer(&location.path) {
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
                            let result = external::run_editor(launch, &mut output);
                            if terminal {
                                resume_screen(&mut presenter, screen, &mut deferred_event);
                            }
                            result
                        }) {
                            Ok(()) => "Opened in editor".to_owned(),
                            Err(error) => format!("Editor open failed: {error}"),
                        };
                        set_echo(&mut nav.app, nav.source_view.as_mut(), Some(status));
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(ViewCommand::Suspend) => {
                        let stopped =
                            external::with_terminal_released(&mut output, external::stop_self)
                                .and_then(|stopped| stopped);
                        resume_screen(&mut presenter, screen, &mut deferred_event);
                        if let Err(error) = stopped {
                            set_echo(
                                &mut nav.app,
                                nav.source_view.as_mut(),
                                Some(format!("Suspend failed: {error}")),
                            );
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::ShowLog | ViewCommand::Help),
                    ) => {
                        let session = session_data(&messages, &keymap, nav.major_mode());
                        nav.open_generated(
                            Path::new(generated_path(command)),
                            &session,
                            screen.width,
                            screen.height,
                        );
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::KillBuffer | ViewCommand::BuryBuffer),
                    ) => {
                        if pending_visit.is_some() {
                            continue;
                        }
                        let visit = if command == ViewCommand::KillBuffer {
                            nav.kill_buffer(screen.width, screen.height)
                                .map(|visit| (visit, Return::Kill))
                        } else {
                            nav.bury_buffer(screen.width, screen.height)
                                .map(|visit| (visit, Return::History))
                                .or_else(|| {
                                    let session =
                                        session_data(&messages, &keymap, nav.major_mode());
                                    nav.step_buffer(
                                        true,
                                        None,
                                        &session,
                                        screen.width,
                                        screen.height,
                                    )
                                    .map(|visit| (visit, Return::Step))
                                })
                        };
                        let Some((visit, route)) = visit else {
                            if command == ViewCommand::KillBuffer {
                                return Ok(());
                            }
                            redraw = true;
                            continue;
                        };
                        pending_source_open = None;
                        nav.settle(visit, route, &mut pending_visit);
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(
                        command @ (ViewCommand::PreviousBuffer | ViewCommand::NextBuffer),
                    ) => {
                        let session = session_data(&messages, &keymap, nav.major_mode());
                        if let Some(visit) = nav.step_buffer(
                            command == ViewCommand::PreviousBuffer,
                            cancelled_step.as_ref(),
                            &session,
                            screen.width,
                            screen.height,
                        ) {
                            // A return supersedes a link still opening.
                            pending_source_open = None;
                            nav.settle(visit, Return::Step, &mut pending_visit);
                        }
                        redraw = true;
                        continue;
                    }
                    KeyResolution::Command(command @ (ViewCommand::Start | ViewCommand::End)) => {
                        let start = command == ViewCommand::Start;
                        if nav.source_view.is_none() {
                            nav.app.viewport_preview = None;
                            nav.app.pending_view = None;
                        }
                        input = Event::Key(KeyEvent::new(
                            if nav.source_view.is_some() {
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
        if !overlay.is_menu() && deferred_event.is_none() {
            if let Some(burst) = ScrollBurst::from_event(&input) {
                let body = nav.source_view.as_ref().map_or_else(
                    || {
                        !nav.app.tree_only()
                            && nav.app.search().is_none()
                            && nav.app.tree_search().is_none()
                            && nav.app.viewport_preview.is_none()
                            && (HEADER_ROWS..HEADER_ROWS + nav.app.viewport_height()).contains(
                                &match burst {
                                    ScrollBurst::Wheel(_, row) => row as usize,
                                    _ => HEADER_ROWS,
                                },
                            )
                    },
                    |view| {
                        let (_, _, body_start, viewport) = view.panel_geometry();
                        view.input_mode().is_none()
                            && (body_start..body_start + viewport).contains(&match burst {
                                ScrollBurst::Wheel(_, row) => row as usize,
                                _ => body_start,
                            })
                    },
                );
                if body {
                    let count = collect_scroll_burst(
                        burst,
                        &mut deferred_event,
                        mouse_layout,
                        mouse_target,
                    )?;
                    if count > 1 {
                        // The inputs coalesced into this burst came fast.
                        nav.pace.scrolled(Instant::now());
                    }
                    if count > 1
                        || burst.wheel_direction().is_some()
                        || matches!(burst, ScrollBurst::Page(_))
                    {
                        let page = window_motion(&mut nav).window_rows().height;
                        let amount = match burst {
                            ScrollBurst::Wheel(direction, _) => {
                                wheel_ramp.push(&mut nav.pace, direction, count, Instant::now())
                            }
                            ScrollBurst::Page(direction) => page_ramp.push(
                                &mut nav.pace,
                                direction,
                                count,
                                page,
                                Instant::now(),
                            ),
                            _ => burst.amount(count, page),
                        };
                        window_motion(&mut nav).apply_scroll_burst(burst, amount);
                        window::synchronize_companion(companion_view(&mut nav));
                        redraw = true;
                        continue;
                    }
                }
            }
        }
        if let Some(mut picker) = overlay.take_xref() {
            if let Event::Resize(..) = &input {
                if let Some(view) = &mut nav.source_view {
                    view.resize(screen.width, screen.height);
                    view.set_external_picker_rows(Some(picker.rows(screen.height)));
                }
            }
            match picker.handle(input, screen.height) {
                XrefAction::Keep => {
                    overlay = Overlay::Xref(picker);
                    redraw = true;
                    continue;
                }
                XrefAction::Cancel => {
                    if let Some(view) = &mut nav.source_view {
                        view.set_external_picker_rows(None);
                    }
                    redraw = true;
                    continue;
                }
                XrefAction::Open(candidate) => {
                    nav.clear_echo();
                    if let Some(view) = &mut nav.source_view {
                        view.set_external_picker_rows(None);
                    }
                    if let Some(job) =
                        follow_xref(&mut nav, &mut messages, &candidate.link(), screen)
                    {
                        messages.push(job.opening_status());
                        echo_notice = None;
                        pending_source_open = Some(job);
                    }
                    redraw = true;
                    continue;
                }
            }
        }
        if nav.source_view.is_some()
            && !matches!(
                overlay,
                Overlay::MarkPicker(_)
                    | Overlay::FilePicker(_)
                    | Overlay::CommandPalette(_)
                    | Overlay::ThemePicker(_)
            )
        {
            if let Event::Key(key) = input {
                if nav.source_view.as_ref().unwrap().accepts_global_mark_keys()
                    && key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('r')
                {
                    match open_mark_picker(&mut nav, source, screen.height, MarkRing::Global) {
                        Ok(picker) => overlay = Overlay::MarkPicker(Box::new(picker)),
                        Err(message) => nav.echo(message),
                    }
                    redraw = true;
                    continue;
                }
                if nav.source_view.as_ref().unwrap().accepts_global_mark_keys()
                    && key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                {
                    let view = nav.source_view.as_mut().unwrap();
                    let (path, revision) = view.mark_key();
                    nav.global_marks.leave_source(view, false);
                    nav.global_marks.discard_current_at(
                        &path,
                        revision.as_deref(),
                        view.mark().line,
                    );
                    if let Some(saved) = nav.global_marks.take() {
                        let visit = nav.visit(saved, Return::MarkRing, screen.width, screen.height);
                        // A return supersedes a link still opening.
                        pending_source_open = None;
                        nav.settle(visit, Return::MarkRing, &mut pending_visit);
                    }
                    redraw = true;
                    continue;
                }
            }
            if let Event::Key(key) = input {
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('t')
                    && nav
                        .source_view
                        .as_ref()
                        .is_some_and(|view| view.input_mode().is_none())
                {
                    if let Some(message) = nav
                        .source_view
                        .as_ref()
                        .and_then(SourceView::tree_unavailable_message)
                    {
                        echo_pulse = Some(LinkPulse::echo(message));
                        echo_notice = Some((
                            message.to_owned(),
                            Some(Instant::now() + Duration::from_secs(2)),
                        ));
                        redraw = true;
                        continue;
                    }
                }
            }
            let (close, clicked) = {
                let view = nav.source_view.as_mut().unwrap();
                let close = view.handle(input);
                let clicked = view
                    .take_pending_link()
                    .map(|(link, external)| (view.link_path().to_owned(), link, external));
                (close, clicked)
            };
            if let Some((origin, link, external)) = clicked {
                if external {
                    messages.push_link(&link, LinkEvent::Editor);
                    let status = match follow_link_from_path(&origin, &link) {
                        Ok(()) => format!("Opened {link}"),
                        Err(error) => format!("Link failed: {error}"),
                    };
                    nav.source_view.as_mut().unwrap().set_echo_message(status);
                    redraw = true;
                    continue;
                }
                if is_web_link(&link) {
                    ask_to_open_url(&mut nav, &mut overlay, &mut messages, link);
                    redraw = true;
                    continue;
                }
                messages.push_link(&link, LinkEvent::Follow);
                if let Some(id) = link.strip_prefix("id:") {
                    let job = follow_id_elsewhere(&origin, id);
                    messages.push(job.opening_status());
                    echo_notice = None;
                    pending_source_open = Some(job);
                    redraw = true;
                    continue;
                }
                let destination = if link.starts_with("file:") || link.starts_with("file-rev:") {
                    file_link_target(&origin, &link)
                } else {
                    Some(FileLink {
                        path: origin.clone(),
                        revision: nav.current_revision.clone(),
                        line: None,
                        search: Some(link.clone()),
                    })
                };
                if let Some(file) = destination {
                    if let Some(job) = open_file_link(&mut nav, &mut messages, file, screen) {
                        messages.push(job.opening_status());
                        echo_notice = None;
                        pending_source_open = Some(job);
                    }
                } else {
                    nav.echo(format!("Cannot follow {link}"));
                }
            } else if close && pending_visit.is_none() {
                // The view's close key invokes the same kill operation as `q`.
                let Some(visit) = nav.kill_buffer(screen.width, screen.height) else {
                    return Ok(());
                };
                // A return supersedes a link still opening.
                pending_source_open = None;
                nav.settle(visit, Return::Kill, &mut pending_visit);
            }
            redraw = true;
            continue;
        }
        if !matches!(overlay, Overlay::MarkPicker(_)) {
            if let Event::Key(key) = input {
                if unfold_on_mark_key(&nav.app, nav.fold_return, key) {
                    input = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
        }
        if let Some(mut palette) = overlay.take_command_palette() {
            match palette.handle(input, &mut nav.app, &mut nav.source_view, screen.height) {
                PaletteAction::Keep => overlay = Overlay::CommandPalette(palette),
                PaletteAction::Cancel => {}
                PaletteAction::Run(command @ (ViewCommand::ShowLog | ViewCommand::Help)) => {
                    let session = session_data(&messages, &keymap, nav.major_mode());
                    nav.open_generated(
                        Path::new(generated_path(command)),
                        &session,
                        screen.width,
                        screen.height,
                    );
                }
                PaletteAction::Run(ViewCommand::OrgEnter) => {
                    if let Some(job) =
                        run_org_enter(&mut nav, source, &mut messages, &mut overlay, screen)
                    {
                        echo_notice = None;
                        pending_source_open = Some(job);
                    }
                }
                PaletteAction::Run(
                    command @ (ViewCommand::KillBuffer | ViewCommand::BuryBuffer),
                ) => {
                    deferred_command = Some(command);
                    deferred_event =
                        Some(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)));
                }
                PaletteAction::Run(command) if command.companion_action() => {
                    if !run_companion_command(&mut nav, source, target.as_ref(), command, screen)? {
                        nav.echo("This command works only in core/tree-mode".to_owned());
                    }
                }
                PaletteAction::Run(command) if command.changes_visibility() => {
                    if let Some(key) =
                        run_visibility_command(&mut nav, source, target.as_ref(), command, screen)
                    {
                        deferred_event = Some(key);
                    }
                }
                PaletteAction::Run(command) if command.changes_heading_display() => {
                    run_heading_display_command(&mut nav, command);
                }
                PaletteAction::Run(ViewCommand::SetMajorMode(mode)) => {
                    let visit = nav.set_major_mode(mode, screen.width, screen.height);
                    nav.settle(visit, Return::ModeSwitch, &mut pending_visit);
                }
                PaletteAction::Run(command) if command.identity().mode.is_some() => {
                    // A mode's own command, run from M-x outside the mode.
                    let name = command.identity().render(NameDisplay::Qualified);
                    let mode = command.identity().mode.map_or_else(
                        || "its mode".to_owned(),
                        |mode| mode.name().render(NameDisplay::Qualified),
                    );
                    nav.echo(format!("{name} works only in {mode}"));
                }
                PaletteAction::Run(command) => {
                    if let Some(opened) =
                        command_overlay(command, &mut nav, &root_path, &recent_files, screen.height)
                    {
                        overlay = opened;
                    } else {
                        deferred_event = palette_event(command);
                    }
                }
            }
            redraw = true;
            continue;
        }
        if let Some(mut picker) = overlay.take_theme_picker() {
            match picker.handle(input, &mut nav.app, &mut nav.source_view, screen.height) {
                ThemeAction::Keep => overlay = Overlay::ThemePicker(picker),
                ThemeAction::Cancel => {}
                ThemeAction::Accept(stack) => match faces::save_stack(&stack) {
                    Ok(_) => nav.echo(format!("Theme: {}", theme_picker::stack_label(&stack))),
                    Err(problem) => {
                        let warning = format!(
                            "Theme {} not kept for the next start: {problem}",
                            theme_picker::stack_label(&stack)
                        );
                        messages.push_warning(warning.clone());
                        nav.echo(warning);
                    }
                },
            }
            redraw = true;
            continue;
        }
        if let Some(mut picker) = overlay.take_file_picker() {
            let session = session_data(&messages, &keymap, nav.major_mode());
            match picker.handle(input, picker_command, &mut nav, &session, screen) {
                FilePickerAction::Keep => overlay = Overlay::FilePicker(picker),
                FilePickerAction::Closed => {}
                FilePickerAction::Quit => return Ok(()),
                FilePickerAction::Accepted { new_root } => {
                    if let Some(new_root) = new_root {
                        root_path = new_root;
                    }
                }
            }
            redraw = true;
            continue;
        }
        if let Some(picker) = overlay.take_mark_picker() {
            match picker.handle(input, &mut nav, screen) {
                MarkPickerAction::Keep(picker) => overlay = Overlay::MarkPicker(picker),
                MarkPickerAction::Closed => {}
                MarkPickerAction::Accepted(visit) => {
                    nav.clear_echo();
                    // A return supersedes a link still opening.
                    pending_source_open = None;
                    nav.settle(visit, Return::MarkRing, &mut pending_visit);
                }
            }
            redraw = true;
            continue;
        }
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('r')
                && nav.app.search().is_none()
                && nav.app.tree_search().is_none()
            {
                match open_mark_picker(&mut nav, source, screen.height, MarkRing::Global) {
                    Ok(picker) => overlay = Overlay::MarkPicker(Box::new(picker)),
                    Err(message) => nav.app.echo_message = Some(message.into()),
                }
                redraw = true;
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
        let previous_folds = folding.then(|| nav.app.folded.clone());
        let previous_mark = folding.then(|| nav.app.current_mark()).flatten();
        let previous_position = interaction_position(&nav.app);
        let previous_screen_offset = nav.app.viewport_preview.as_ref().map_or_else(
            || nav.app.cursor.saturating_sub(nav.app.top),
            ViewportPreview::screen_offset,
        );
        if let Event::Key(key) = input {
            if key.kind != KeyEventKind::Release
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('t')
                && !nav.app.tree_only()
                && nav.app.search().is_none()
                && nav.app.outline.is_empty()
            {
                let message = "No outline for this file";
                echo_pulse = Some(LinkPulse::echo(message));
                echo_notice = Some((
                    message.to_owned(),
                    Some(Instant::now() + Duration::from_secs(2)),
                ));
                redraw = true;
                continue;
            }
        }
        match input {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                    && nav.app.search().is_none()
                    && nav.app.tree_search().is_none()
                {
                    nav.app.discard_current_mark();
                }
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('b')
                    && nav.app.marks.is_empty()
                    && nav.app.search().is_none()
                    && nav.app.tree_search().is_none()
                    && !nav.global_marks.earlier_files.is_empty()
                {
                    let saved = nav.global_marks.take().unwrap();
                    let visit = nav.visit(saved, Return::MarkRing, screen.width, screen.height);
                    // A return supersedes a link still opening.
                    pending_source_open = None;
                    nav.settle(visit, Return::MarkRing, &mut pending_visit);
                    redraw = true;
                    continue;
                }
                if widen_partial_zoom(
                    &mut nav,
                    source,
                    target.as_ref(),
                    key,
                    screen.width,
                    screen.height,
                )? {
                    redraw = true;
                    continue;
                }
                if nav.app.tree_only() {
                    if nav.app.key(key) {
                        return Ok(());
                    }
                    redraw = true;
                } else if nav.app.viewport_preview.is_some() {
                    if key.modifiers.is_empty() && key.code == KeyCode::Char('q')
                        || (key.modifiers.contains(KeyModifiers::ALT)
                            && key.code == KeyCode::Char('/'))
                    {
                        return Ok(());
                    }
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('g')
                    {
                        nav.app.viewport_preview = None;
                        redraw = true;
                        continue;
                    }
                    if key.code == KeyCode::Char('b') && key.modifiers.is_empty() {
                        redraw = nav.app.pop_mark();
                        if redraw {
                            nav.app.pulse_current_line();
                        }
                    } else if key.code == KeyCode::Char('t') && key.modifiers.is_empty() {
                        nav.app.key(key);
                        redraw = true;
                    } else {
                        // Fold keys wait for the stage behind the preview
                        // (`run_visibility_command`); the rest move in it.
                        redraw = nav.app.preview_key(key);
                    }
                } else if nav.stage_rx.is_none() {
                    if let Some(change) = nav.app.viewport_change(key) {
                        stage_view_change(&mut nav, change);
                        input_burst = 0;
                        redraw = true;
                    } else if nav.app.key(key) {
                        return Ok(());
                    } else {
                        redraw = true;
                    }
                } else if nav.app.key(key) {
                    return Ok(());
                } else {
                    redraw = true;
                }
            }
            Event::Mouse(mouse) => {
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && !nav.app.tree_only()
                    && nav.app.viewport_preview.is_none()
                {
                    // A click is a position too: the hover follows it.
                    nav.app.update_hover(mouse);
                    if let Some(link) = nav.app.link_at(mouse) {
                        let activation = LinkActivation {
                            link,
                            external: mouse.modifiers.contains(KeyModifiers::ALT),
                            pointer: Some(mouse),
                        };
                        if let Some(job) = activate_document_link(
                            &mut nav,
                            source,
                            activation,
                            &mut messages,
                            &mut overlay,
                            screen,
                        ) {
                            echo_notice = None;
                            pending_source_open = Some(job);
                        }
                        redraw = true;
                        continue;
                    }
                }
                let (handled, header_redraw) = nav.app.header_mouse(mouse);
                redraw = if handled {
                    header_redraw
                } else if nav.app.tree_only() {
                    let changed = nav.app.tree_mouse(mouse);
                    window::synchronize_companion(&mut nav.app);
                    changed || header_redraw
                } else if nav.app.viewport_preview.is_some() {
                    nav.app.preview_mouse(mouse) || header_redraw
                } else {
                    nav.app.mouse(mouse) || header_redraw
                };
            }
            Event::Resize(width, height) => {
                let fast = nav.pace.resize(Instant::now(), RESIZE_BURST_GAP);
                let (width, height) = if fast {
                    let batch = coalesce_ready_resizes(width, height)?;
                    // The burst may have absorbed a wake's resize.
                    wake::clear();
                    deferred_event = batch.deferred;
                    (batch.width, batch.height)
                } else {
                    (width, height)
                };
                screen = ScreenSize {
                    width: width as usize,
                    height: height as usize,
                };
                nav.app.record_resize(screen.width, screen.height);
                if nav.app.loading.is_none() && nav.stage_rx.is_none() {
                    nav.stage_rx = Some(spawn_view_update(&nav.app));
                    input_burst = 0;
                }
                redraw = true;
            }
            _ => redraw = false,
        }
        if let Some(previous_folds) = previous_folds {
            if let Some(offset) = nav.app.folded.newly_folded(&previous_folds) {
                let heading_line = heading_source_line(&nav.app, offset);
                nav.fold_return = Some(FoldReturn {
                    heading_line,
                    point_line: previous_position.0.unwrap_or(heading_line),
                    visual_row: previous_mark.map_or(0, |mark| mark.visual_row),
                    screen_offset: previous_screen_offset,
                });
            } else if let Some(offset) = nav.app.folded.newly_opened(&previous_folds) {
                let heading_line = heading_source_line(&nav.app, offset);
                if let Some(saved) = nav
                    .fold_return
                    .take()
                    .filter(|saved| saved.heading_line == heading_line)
                {
                    restore_fold_point(&mut nav.app, saved);
                }
            } else if interaction_position(&nav.app) != previous_position {
                nav.fold_return = None;
            }
        } else if !resizing && interaction_position(&nav.app) != previous_position {
            nav.fold_return = None;
        }
        redraw |= pending_redraw;
    }
}

pub(super) fn run_source(path: &Path, target: Option<InitialTarget>) -> io::Result<()> {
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
    match target {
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
    let job = prepare_initial_source(link, width as usize, height as usize);
    let empty = OutlineDocument::from_source(mode_for(path), "", path);
    run_interactive(&empty, path, None, false, Some(job), false, None)
}

#[cfg(test)]
mod tests {
    mod frame_focus {
        use super::super::*;
        use window::{Frame, FrameId, MouseTarget, WindowId};

        #[test]
        fn focus_change_cancels_prefix_and_both_which_key_states() {
            let mut frame = Frame::new(FrameId(3), WindowId(7));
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
                let next = WindowId(frame.selected().0 + 1);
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
            let mut frame = Frame::new(FrameId(0), WindowId(0));
            let modes = |id: WindowId| [Some(KeyMode::Tree), Some(KeyMode::Isearch)][id.0];
            assert_eq!(
                active_minor_modes(&frame, &Overlay::None, modes),
                vec![KeyMode::Tree]
            );
            assert!(frame.select_window(WindowId(1)));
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
            assert!(frame.select_window(WindowId(0)));
            assert_eq!(
                active_minor_modes(&frame, &Overlay::None, modes),
                vec![KeyMode::Tree]
            );
        }
    }

    use super::eof_max_top;
    use super::{
        canvas, change_next_word_case, clip_outline_path, colored_outline_path, elisp_string,
        first_visible_match, frame_interval, frame_wait, half_page, initial_search_selection,
        input_pace, line_search_result_rows, link_target_needle, paced_frame_interval, parse_jump,
        print_tree, print_zoomed_contents, run_org_cycle, stage_ends, strip_ansi, App, Canvas,
        CycleAt, FoldLanding, InitialTarget, JumpTarget, LinkPulse, Orderless, PageRamp,
        ScrollBurst, SearchMode, ViewportPreview, WheelRamp, WordCase, HEADER_ROWS,
    };
    use crate::folds::{Fold, Folds, GlobalCycle};
    use crate::tui::buffer::STYLE_HOLD_LIMIT as CODE_HOLD_LIMIT;
    use crate::tui::keymap::Command as ViewCommand;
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
                WindowId(3),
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
        crate::paths::install_stdin_buffer(crate::paths::StdinBuffer::new(
            path.clone(),
            b"# Start\n".to_vec(),
        ));
        assert!(crate::paths::is_stdin_buffer(&path));
        assert_eq!(crate::paths::display_path(&path), "*stdin*");
        assert_eq!(
            crate::input_safety::read_text_bytes(&path).unwrap(),
            b"# Start\n"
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

    #[test]
    fn line_search_layout_and_initial_match_are_shared() {
        assert_eq!(line_search_result_rows(24), 8);
        assert_eq!(line_search_result_rows(12), 4);
        assert_eq!(initial_search_selection(&[3, 9, 15], 10, false), 2);
        assert_eq!(initial_search_selection(&[3, 9, 15], 2, true), 2);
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
            super::stage_view_change(&mut nav, change);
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
            app.cursor = heading_row(&app, title);
            // Saved with the heading on the window's top row.
            app.top = app.cursor;
            let mark = super::FileMark {
                path: Path::new("x.org").to_owned(),
                revision: None,
                mark: app.current_mark().unwrap(),
            };
            app.cursor = 0;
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
        view.cursor = row;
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
        view.cursor = row;
        let mark_line = view.current_mark().unwrap().source_line;
        assert_eq!(mark_line, 4);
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
        let panel =
            super::PanelRows::after_viewport(HEADER_ROWS, app.viewport_height(), app.height);
        assert!(panel.results + app.search_rows() <= app.height - 1);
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
    fn open_notice_is_in_echo_row_and_navigation_clears_it() {
        let mut app = App::new("* Heading\n", Path::new("note.org"), 40, 3);
        app.echo_message = Some("Could not open file".to_owned().into());
        assert!(!strip_ansi(&app.modeline(40)).contains("Could not open"));
        let mut frame = frame_of(&["header", "modeline"], 40, 3);
        super::draw_echo_area(&mut frame, None, Some("Opened notes/example.org"), None);
        assert!(!frame.row_text(1).contains("Opened"));
        assert!(frame.row_text(2).contains("Opened notes/example.org"));
        assert!(super::clears_echo(&crossterm::event::Event::Key(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE,)
        )));
        assert!(super::clears_echo(&crossterm::event::Event::Mouse(
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }
        )));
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
        app.cursor = intro;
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
        app.cursor = beta_body;
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(plain_rows(&app)[app.cursor].contains("Beta body"));
    }

    #[test]
    fn title_row_shifts_headings_code_links_and_folds_together() {
        let mut app = App::new(LATE_TITLE_SOURCE, Path::new("x.org"), 80, 24);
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
        let block = &app.view.code_blocks[0];
        assert!(block.start_row > 0);
        assert!(rows[block.start_row..=block.end_row]
            .iter()
            .any(|row| row.contains("echo hi")));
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
            assert!(super::label_width(&row) <= width.saturating_sub(1).max(20));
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
    fn title_row_preview_from_the_top_keeps_title_and_cursor() {
        let body = "Body text that fills the preview window.\n".repeat(2000);
        let source = format!("#+TITLE: Top title\n#+date: 2026-09-28\n\n* About\n{body}");
        assert!(source.len() > 64 * 1024);
        let path = Path::new("x.org");
        let mut app = App::new(&source, path, 80, 22);
        assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), None)
            .unwrap();
        assert_eq!(preview.source_start, 0);
        assert_eq!(preview.cursor, 0);
        assert!(super::strip_ansi(&preview.lines[0]).starts_with("Title: Top title"));
        assert_eq!(preview.top_source_line(), Some(1));

        app.cursor = 1;
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), None)
            .unwrap();
        assert_eq!(preview.cursor, 1);
        assert!(super::strip_ansi(&preview.lines[1]).contains("About"));

        app.cursor = 0;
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
        app.cursor = 0;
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
            assert_eq!(late.row_for_mark(mark), Some(row), "row {row}");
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
        assert!(!highlighted(&mut app));
        // Not shown yet: a new render keeps it off until point moves.
        app.adopt_stage(App::new_with_view(
            source,
            &crate::mode::ORG_MODE,
            path,
            80,
            18,
            true,
            Default::default(),
        ));
        assert!(!highlighted(&mut app));

        app.cursor += 1;
        assert!(highlighted(&mut app));
        let line = app.view.source_lines[app.cursor];
        app.show_drawers = false;
        app.adopt_stage(App::new_with_view(
            source,
            &crate::mode::ORG_MODE,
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
        app.adopt_stage(App::new_with_view(
            source,
            &crate::mode::ORG_MODE,
            path,
            80,
            18,
            true,
            Default::default(),
        ));
        assert!(highlighted(&mut app), "shown drawers");
        let folded = Folds::from([0]);
        app.folded = folded.clone();
        app.adopt_stage(App::new_with_view(
            source,
            &crate::mode::ORG_MODE,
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

        app.cursor = 1;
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
            app.cursor += 1;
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
    fn render_system_adr_draws_at_phone_width() {
        let source = include_str!("../docs/adr-0001-render-system.org");
        let mut app = App::new(source, Path::new("docs/adr-0001-render-system.org"), 54, 18);
        app.draw(&mut Canvas::new(200, 60)).unwrap();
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
        nav.source_view = Some(super::SourceView::open(&link, 80, 24).unwrap());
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
        app.cursor = deep_row;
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
        assert!(!full.contains(['●', '○']), "{full}");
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
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
            .source_line_offsets
            .partition_point(|start| *start <= second);
        app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(line));
        assert!(app.viewport_preview.is_some());
        // The main cursor still sits on the first heading.
        app.cursor = 0;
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
        app.cursor = 0;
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
        assert_eq!(app.position_indicator(), "1/3");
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
        app.key(press(KeyCode::Char('t')));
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
        let panel = super::search_ui::PanelRows::for_frame(24, 8);
        for row in panel.prompt..24 {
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

    #[test]
    fn a_file_level_id_opens_the_file_at_its_start() {
        let roam = ":PROPERTIES:\n:ID: file-node\n:END:\n#+title: Node\nBody\n* H\ntext\n";
        let mut app = App::new(roam, Path::new("roam.org"), 80, 24);
        app.cursor = 3;
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id("file-node".into())))
            .unwrap();
        assert_eq!((app.cursor, app.top), (0, 0));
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
        let mut first = App::new(section, Path::new("x.org"), 80, 24);
        first.source_byte_base = target_offset;
        first.source_line_base = source[..target_offset]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        first.folded.insert(0);
        first.reflow(80, 24);
        let full = App::new(&source, Path::new("x.org"), 80, 24);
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
        assert!(plain.contains("● B") && plain.contains("● C"), "{plain}");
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
        app.cursor = original;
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
        app.cursor = row_of("Child B");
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2202))
            .unwrap();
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(target_line))
            .unwrap();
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

        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(target_line + 4))
            .unwrap();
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
        assert!(Orderless::new("fo-ba").matches("foo-bar"));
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
        assert_eq!(app.marks.len(), 1, "End leaves a mark");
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
        assert!(app.marks.is_empty());
        let first = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_eq!(app.marks, vec![first]);
        let second = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.marks, vec![first, second]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark().unwrap().source_line, second.source_line);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(first));
        assert!(app.marks.is_empty());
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
            assert_eq!(app.marks.len(), expected, "key {key}");
        }
        press(&mut app, 'u');
        assert_eq!(app.marks.len(), 6);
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
        assert_eq!(app.marks, vec![origin]);
        assert!(app.mouse(click));
        assert_eq!(app.marks, vec![origin]);
        assert!(app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..click
        }));
        assert_eq!(app.marks, vec![origin]);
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
        assert_eq!(app.marks, vec![origin]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin));

        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.marks.is_empty());

        app.enter_tree();
        app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.marks, vec![origin]);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin));

        app.start_outline_search();
        for ch in "Second".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.marks, vec![origin]);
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
        app.cursor = wrapped[2];
        app.top = app.cursor.saturating_sub(2);
        let mark = app.current_mark().unwrap();
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        app.folded.insert(app.outline[0].offset);
        app.reflow(app.width, app.height);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(mark));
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
        let mut app = App::new(&prefix, Path::new("x.org"), 35, 12);
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
            .collect();
        assert!(wrapped.len() > 2);
        app.cursor = wrapped[2];
        app.top = app.cursor.saturating_sub(1);
        let mark = app.current_mark().unwrap();
        app.push_mark(mark);
        app.adopt_stage(App::new(&source, Path::new("x.org"), 35, 12));
        assert_eq!(app.current_mark(), Some(mark));
        app.move_point(1);
        assert!(app.pop_mark());
        assert_eq!(app.current_mark(), Some(mark));
    }

    #[test]
    fn section_update_keeps_absolute_structural_mark() {
        let earlier = "* Earlier\nEarlier body.\n".repeat(50);
        let section = format!("* Target\n{}\n* After\nBody.\n", "word ".repeat(40));
        let source = format!("{earlier}{section}");
        let mut app = App::new(&section, Path::new("x.org"), 35, 12);
        app.source_byte_base = earlier.len();
        app.source_line_base = earlier.lines().count();
        app.total_source_lines = source.lines().count();
        let wrapped: Vec<_> = app
            .view
            .source_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
            .collect();
        app.cursor = wrapped[2];
        let mark = app.current_mark().unwrap();
        assert_eq!(mark.heading_offset, Some(earlier.len()));
        assert_eq!(mark.line_in_heading, 1);
        app.push_mark(mark);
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap();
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
            heading_line: 2,
            point_line: before.source_line,
            visual_row: before.visual_row,
            screen_offset: before.screen_offset,
        };
        app.set_fold(Some(true));
        let b = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
        assert!(super::unfold_on_mark_key(&app, Some(saved), b));
        app.set_fold(Some(false));
        super::restore_fold_point(&mut app, saved);
        assert_eq!(app.current_mark(), Some(before));
        assert!(app.marks.is_empty());
        assert!(!super::unfold_on_mark_key(&app, Some(saved), b));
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
        app.cursor = wrapped[2];
        app.top = app.cursor.saturating_sub(1);
        let before = app.current_mark().unwrap();
        let saved = super::FoldReturn {
            heading_line: 2,
            point_line: before.source_line,
            visual_row: before.visual_row,
            screen_offset: before.screen_offset,
        };
        app.set_fold(Some(true));
        app.set_fold(Some(false));
        super::restore_fold_point(&mut app, saved);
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
        app.adopt_stage(App::new(source, Path::new("x.org"), 80, 24));
        assert_eq!(app.marks, vec![origin]);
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(17))
            .unwrap();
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
            let Buffer::Document(buffer) = buffers.take(&key).unwrap() else {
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
            let mut next = App::new(source, Path::new("stage.org"), 100, 30);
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
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            assert!(app.tree_only());
            assert_eq!(app.frame_layout().companion.is_some(), width == 100);
            app.tree_cache.as_mut().unwrap().cursor = 60;
            window::synchronize_companion(&mut app);
            assert_eq!(
                app.heading_at_cursor().unwrap().offset,
                app.outline[60].offset
            );
            assert!(app.top > 0);
            assert!(app.marks.is_empty(), "preview movement does not push marks");
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert_eq!(app.current_mark(), Some(origin));
            assert!(!app.tree_only());
            assert!(app.companion().unwrap().shown);
            window::focus_companion(&mut app, true, false);
            app.tree_cache.as_mut().unwrap().cursor = 50;
            window::synchronize_companion(&mut app);
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.marks, vec![origin]);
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
        for width in [100, 54] {
            for (path, text) in [
                ("toggle.org", "* First\nbody\n* Second\nbody\n"),
                ("toggle.md", "# First\nbody\n# Second\nbody\n"),
            ] {
                let mut app = App::new(text, Path::new(path), width, 30);
                let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
                let before = app.current_mark();
                app.key(key(KeyCode::Char('t')));
                assert!(!app.tree_only());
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
                        assert!(!app.tree_only());
                    }
                    app.key(key(KeyCode::Char('t')));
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
                app.key(key(KeyCode::Char('t')));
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
        super::stage_view_change(&mut nav, change);
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
        window::synchronize_companion(&mut nav.app);
        assert!(!nav.app.tree_only());
        assert!(!nav.app.tree_cache.as_ref().unwrap().state.accepting);
        assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Child");
        assert_eq!(nav.app.marks, vec![origin]);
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
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
            super::stage_view_change(&mut nav, change);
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
                assert!(nav.app.marks.is_empty());
            } else {
                assert_eq!(
                    nav.app.heading_at_cursor().unwrap().offset,
                    nav.app.outline[1].offset
                );
                assert_eq!(nav.app.marks, vec![origin]);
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
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            app.reflow(width, 30);
                        }
                        app.cursor = 12;
                        app.top = 7;
                        let origin = app.current_mark();
                        let point = app.cursor;
                        let top = app.top;
                        let header = strip_ansi(&app.breadcrumb(40).0);
                        assert!(!header.is_empty());
                        if !app.companion().is_some_and(|tree| tree.shown) {
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                            assert!(!app.tree_focused());
                        }
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        window::synchronize_companion(&mut app);
                        assert_eq!((app.cursor, app.top), (point, top));
                        assert_eq!(strip_ansi(&app.breadcrumb(40).0), header);
                        app.reflow(width, 30);
                        app.key(KeyEvent::new(exit, KeyModifiers::NONE));
                        app.reflow(width, 30);
                        assert_eq!(app.current_mark(), origin, "{width}, {shown}, {exit:?}");
                        assert_eq!(
                            (app.cursor, app.top),
                            (point, top),
                            "{width}, {shown}, {exit:?}"
                        );
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        assert!(app.tree_focused());
                        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                        window::synchronize_companion(&mut app);
                        assert_ne!(
                            app.current_mark().map(|mark| mark.source_line),
                            origin.map(|mark| mark.source_line)
                        );
                        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        app.reflow(width, 30);
                        assert_eq!(app.current_mark(), origin);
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
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
                assert_eq!(
                    super::window::WindowPaint::selected_window(&app),
                    window::WindowId(1)
                );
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
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
        app.cursor = 0;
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
        app.cursor = plain_rows(app)
            .iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{text} not shown:\n{}", plain_rows(app).join("\n")));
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
        let (_, revealed, landing) = nav.app.stage_start.clone().unwrap();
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
                let mut app = App::new(source, path, width, 30);
                app.cursor = app.view.links()[0].row;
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
                let job = if enter {
                    run_org_enter(&mut nav, &document, &mut messages, &mut overlay, screen)
                } else {
                    activate_document_link(
                        &mut nav,
                        &document,
                        LinkActivation {
                            link,
                            external: false,
                            pointer: Some(mouse),
                        },
                        &mut messages,
                        &mut overlay,
                        screen,
                    )
                };
                assert!(job.is_none());
                assert_eq!(nav.app.current_mark().unwrap().source_line, 3);
                assert_eq!(nav.app.link_flash.as_ref().unwrap().line, 3);
                outcomes.push((nav.app.current_mark(), nav.app.marks.clone()));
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
                nav.app.cursor = row;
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
                assert!(nav.app.marks.is_empty());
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
        app.cursor = hits[0].row;
        assert_eq!(app.first_link_on_line().as_deref(), Some("* First"));
        app.cursor = hits[1].row;
        assert_eq!(app.first_link_on_line().as_deref(), Some("* Second"));
    }

    #[test]
    fn link_marks_keep_both_ends_and_skip_current_landing() {
        let source = "* Origin\n[[* Target][go]]\n* Target\nbody\n";
        let mut app = App::new(source, Path::new("x.org"), 80, 16);
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap();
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
        assert_eq!(app.marks.len(), 2);
        assert_eq!(app.marks[0].source_line, 2);
        assert_eq!(app.marks[1].source_line, 3);
        app.discard_current_mark();
        assert!(app.pop_mark());
        assert_eq!(app.current_mark().unwrap().source_line, 2);

        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Target".into())))
            .unwrap();
        let origin = app.mark_for_line(2, 0, 0);
        app.record_link_jump(origin);
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap();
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
        app.marks.push(mark);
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
    fn heading_search_shows_the_whole_keyword_at_any_width() {
        let source = "* TODO A rather long heading title that fills the whole picker row width\n\
                      * DONE Another long heading title that fills the whole picker row width\n";
        for width in [100, 54, 30] {
            let mut app = App::new(source, Path::new("x.org"), width, 20);
            app.start_outline_search();
            for ch in "heading".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            let mut canvas = Canvas::new(width, 20);
            app.draw(&mut canvas).unwrap();
            let rows = canvas.text_rows();
            for keyword in ["TODO", "DONE"] {
                assert!(
                    rows.iter().any(|row| row.trim_end().ends_with(keyword)),
                    "{keyword} at {width}: {rows:#?}"
                );
            }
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
            let count = app.search().unwrap().matches.len();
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
        app.cursor = 20;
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(3))
            .unwrap();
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
        assert_eq!(lines(&app), [3, 4, 5, 2]);
        for _ in 0..3 {
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(app.view.source_lines[app.cursor], Some(2));
        assert_eq!(lines(&app), [2, 3, 4, 5]);
        assert_eq!(app.search().unwrap().wrap_start, 4);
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
    fn word_case_commands_change_the_word_after_point() {
        let mut query = "one tWo ÉTÉ".to_owned();
        let cursor = change_next_word_case(&mut query, 4, WordCase::Capitalize).unwrap();
        assert_eq!((query.as_str(), cursor), ("one Two ÉTÉ", 7));
        let cursor = change_next_word_case(&mut query, cursor, WordCase::Lower).unwrap();
        assert_eq!((query.as_str(), cursor), ("one Two été", 11));
        let cursor = change_next_word_case(&mut query, 4, WordCase::Upper).unwrap();
        assert_eq!((query.as_str(), cursor), ("one TWO été", 7));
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
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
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
        assert_eq!(app.matches("i"), vec![0, 2]);
        assert_eq!(app.matches("!ban i"), vec![2]);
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
        assert!(path.contains("\x1b[1;38;2;81;175;239mParent"));
        assert!(path.contains("\x1b[38;2;197;123;219mChild"));
        assert_eq!(strip_ansi(&path), "Parent / Child");
        assert_eq!(app.outline[1].keyword.as_deref(), Some("DONE"));
        let mut line = Canvas::new(14, 1);
        line.text(0, 0, "\x1b[1;38;2;81;175;239mTitle\x1b[0m", 12);
        line.fill_background(0, 0, 12, super::faces::SELECTED_LINE.bg.unwrap());
        let row = line.row(0);
        assert_eq!(rgb(&line, row[0].bg), Some([38, 38, 38]));
        assert_eq!(rgb(&line, row[0].fg), Some([81, 175, 239]));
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
            WindowId(3),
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
        assert_eq!(app.current_mark().unwrap().source_line, 4);
        assert_eq!(app.link_flash.as_ref().unwrap().line, 4);
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "");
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
        let panel =
            super::PanelRows::after_viewport(HEADER_ROWS, app.viewport_height(), app.height);
        let search = app.search().unwrap();
        let first = first_visible_match(search.matches.len(), search.selected, app.search_rows());
        let click = |row: usize| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        };
        // The prompt row is not a result.
        let before = app.search().unwrap().selected;
        app.mouse(click(panel.prompt));
        assert_eq!(app.search().unwrap().selected, before);
        // The first painted result row selects the first visible match.
        app.mouse(click(panel.results));
        assert_eq!(app.search().unwrap().selected, first);
        app.mouse(click(panel.results + 1));
        assert_eq!(app.search().unwrap().selected, first + 1);
        // The drawn result rows match these rows.
        let mut frame = Canvas::new(app.width, app.height);
        app.draw(&mut frame).unwrap();
        let painted = frame.row_text(panel.results + 1);
        let selected = app.search().unwrap().matches[first + 1];
        assert!(
            painted.contains(app.plain_rows()[selected].trim()),
            "{painted:?} vs {:?}",
            app.plain_rows()[selected]
        );
        app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: panel.results as u16,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.search().unwrap().selected, first + 2);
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
        app.cursor = 30;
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
                kept.text(path, mode, columns),
                test_modeline(path, columns),
                "{path} at {columns}"
            );
            // Unchanged, the next frame reuses the text.
            let (text, count) = count_allocations(|| kept.text(path, mode, columns).len());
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
        assert!(!header.contains("Title:"));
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
        assert_eq!(app.marks, vec![origin]);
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
        app.cursor = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap();
        let saved = super::FileMark {
            path: Path::new("x.org").to_owned(),
            revision: None,
            mark: app.current_mark().unwrap(),
        };
        let label =
            super::mark_picker::mark_label(&saved, source, &super::source_line_offsets(source));
        let (_, _, context) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 80, true, true);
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
        let mut app = App::new(source, Path::new("x.md"), 80, 24);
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
        assert!(revision.revision.is_none());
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
            assert!(revision.revision.is_none());
            let (app, contents, identity) = super::open_org_file_link(&revision, 80, 24).unwrap();
            assert!(contents.contains("Current"));
            assert!(identity.is_none());
            assert_eq!(app.view.source_lines[app.cursor], Some(2));
        }
        let missing = super::file_link_target(&current, "file-rev:deadbeef:missing.org").unwrap();
        assert!(super::open_org_file_link(&missing, 80, 24).is_err());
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
        assert_eq!(
            super::file_link_bytes(&link).unwrap(),
            b"* Current revision\n"
        );
        let (_, _, opened_revision) = super::open_org_file_link(&link, 80, 24).unwrap();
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
        assert!(adjacent.revision.is_none());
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
    fn global_mark_ring_retains_order_and_file_identity() {
        let mut first = App::new("* First\nbody\n", Path::new("a.org"), 80, 24);
        let first_point = first.current_mark();
        first.marks.push(first_point.unwrap());
        let mut ring = super::GlobalMarkRing::default();
        ring.leave_file(Path::new("a.org"), None, &mut first.marks, first_point);
        assert!(first.marks.is_empty());

        let mut second = App::new("* Second\nbody\n", Path::new("b.org"), 80, 24);
        let second_point = second.current_mark();
        ring.leave_file(Path::new("b.org"), None, &mut second.marks, second_point);
        assert_eq!(ring.take().unwrap().path, Path::new("b.org"));
        let return_to_first = ring.take().unwrap();
        assert_eq!(return_to_first.path, Path::new("a.org"));
        first.marks.push(return_to_first.mark);
        assert!(first.pop_mark());
        assert_eq!(first.current_mark(), first_point);
        assert!(ring.take().is_none());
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
        app.marks = vec![first, second, third];
        let mut picker = super::mark_picker::MarkPicker::new(
            &test_nav(app, &super::GlobalMarkRing::default(), Path::new("a.org")),
            &crate::document::OutlineDocument::org(source),
            super::mark_picker::Ring::Global,
        );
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
                .map(|saved| saved.mark)
                .collect::<Vec<_>>(),
            vec![first, third, second]
        );
        super::promote_mark(&mut picker.candidates, 2);
        assert_eq!(
            picker
                .candidates
                .iter()
                .map(|saved| saved.mark)
                .collect::<Vec<_>>(),
            vec![first, third, second]
        );
    }

    #[test]
    fn global_marks_mouse_ignores_prompt_and_selects_visible_row() {
        let source = "* First\nBody\n* Second\nBody\n";
        let path = Path::new("marks.org");
        let mut origin = App::new(source, path, 80, 24);
        let first = origin.current_mark().unwrap();
        origin.next_heading();
        let second = origin.current_mark().unwrap();
        origin.marks = vec![first, second];
        let mut picker = super::mark_picker::MarkPicker::new(
            &test_nav(origin, &super::GlobalMarkRing::default(), path),
            &crate::document::OutlineDocument::org(source),
            super::mark_picker::Ring::Global,
        );
        let rows = picker.rows(24);
        let panel = picker.panel_rows(24);
        assert_eq!(panel.results, panel.prompt + 1);
        assert!(!super::SearchSelection::mouse(
            &mut picker,
            MouseEventKind::Down(MouseButton::Left),
            panel.prompt,
            panel.results,
            rows,
        ));
        assert_eq!(picker.selected, 0);
        assert!(super::SearchSelection::mouse(
            &mut picker,
            MouseEventKind::Down(MouseButton::Left),
            panel.results + 1,
            panel.results,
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
        let label =
            super::mark_picker::mark_label(&saved, source, &super::source_line_offsets(source));
        let (location, line, context) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 28, true, true);
        assert_eq!(location, "1");
        assert_eq!(line, "* Target");
        assert!(context.is_empty());
        let (location, line, _) =
            super::mark_picker::mark_picker_row_label(&saved, &label, 28, false, false);
        assert!(location.ends_with(":1"));
        assert!(!location.contains("/tmp/very/long/"));
        assert_eq!(line, "* Target");
    }

    #[test]
    fn mark_picker_shows_marked_body_line_and_searches_it() {
        let source = "* Parent\n** Child\nFirst body line\nSecond unique line\n";
        let path = std::env::temp_dir().join(format!("ov-mark-body-{}.org", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let mut app = App::new(source, &path, 80, 24);
        let mark = app.mark_for_line(4, 0, 2).unwrap();
        app.marks.push(mark);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(source),
            crate::tui::mark_picker::Ring::Global,
        );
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
    fn mark_picker_uses_raw_markdown_line_instead_of_projected_heading() {
        let path = std::env::temp_dir().join(format!("ov-mark-{}.md", std::process::id()));
        let raw = "# Parent\n## Child\nBody under child\n";
        std::fs::write(&path, raw).unwrap();
        let source = crate::mode::MARKDOWN_MODE
            .prepare(raw, None)
            .text
            .into_owned();
        let mut app = App::new(&source, &path, 80, 24);
        app.marks.push(app.mark_for_line(2, 0, 1).unwrap());
        let nav = super::navigation::Navigation::new(app, None, false, path.clone());
        let mut picker = super::mark_picker::MarkPicker::new(
            &nav,
            &crate::document::OutlineDocument::org(&source),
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
            &mut Vec::new(),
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
        ring.discard_current_at(&path, None, 2);
        assert_eq!(ring.take().unwrap().path, Path::new("origin.org"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn commit_target_renders_git_show_through_delta() {
        use std::process::Command;
        let root = std::env::temp_dir().join(format!("ov-git-show-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let large = (0..2_000)
            .map(|line| format!("record {line:04} {}\n", "x".repeat(64)))
            .collect::<String>();
        std::fs::write(root.join("example.txt"), large).unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "example.txt"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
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
        let output = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .unwrap();
        let sha = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let path = crate::mode::git_show_virtual_path(&root, &sha);
        let (plain, colored) = super::git_show_content(&path, 80).unwrap();
        assert!(String::from_utf8_lossy(&plain).contains("preview fixture"));
        assert!(String::from_utf8_lossy(&plain).contains("record 1999"));
        assert!(colored.iter().any(|line| line.contains("example.txt")));
        assert!(String::from_utf8_lossy(&plain).contains("1 file changed"));
        let outline = crate::source_outline::parse(&crate::mode::GIT_SHOW_MODE, &plain);
        let labels: Vec<&str> = outline.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(labels[0], "Summary: preview fixture");
        assert!(labels.contains(&"example.txt"), "{labels:?}");
        assert!(colored.iter().any(|line| line.contains("\x1b[")));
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
        std::fs::remove_dir_all(root).unwrap();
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
            "file-rev:c18f65698:historical.org::archived-anchor",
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
        app.cursor = two;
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
        assert!(!nav.app.tree_only());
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
        assert!(
            shown.rows()[0].contains("\x1b[1;38;2;1;2;3m"),
            "{:?}",
            shown.rows()[0]
        );
        assert!(!shown.rows()[0].contains(default_heading));
        assert_eq!(strip_ansi(&shown.rows()[0]), "● One");
        // An unchanged theme costs the frame nothing more.
        assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
        // A buried buffer restyles when it is fitted to a window again.
        super::buffer::Fit::fit(&mut hidden, 80, 24);
        assert!(hidden.rows()[0].contains("\x1b[1;38;2;1;2;3m"));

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
        assert_eq!(strip_ansi(&nav.app.rows()[0]), "● TODO One");

        run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
        assert_eq!(nav.app.echo_message.as_deref(), Some("Level numbers on"));
        // The next frame renders the shown view again, in place.
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert!(stage_rx.is_none(), "a same-size restyle renders in place");
        assert_eq!(strip_ansi(&nav.app.rows()[0]), "●₁ TODO One");
        assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));

        for (shown, echo) in [
            ("●₁ ☐ TODO One", "Keyword markers: beside the keyword"),
            ("●₁ ☐ One", "Keyword markers: instead of the keyword"),
            ("●₁ TODO One", "Keyword markers: off"),
        ] {
            run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
            assert_eq!(nav.app.echo_message.as_deref(), Some(echo));
            assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
            assert_eq!(strip_ansi(&nav.app.rows()[0]), shown);
        }
        // A buried buffer restyles when it is fitted to a window again.
        assert_eq!(strip_ansi(&hidden.rows()[0]), "*● DONE Two");
        super::buffer::Fit::fit(&mut hidden, 80, 24);
        assert_eq!(strip_ansi(&hidden.rows()[0]), "*●₂ DONE Two");

        run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(strip_ansi(&nav.app.rows()[0]), "● TODO One");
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
        app.cursor = row_of(&app, 100);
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
        app.cursor = row_of(&app, 300);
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
}
