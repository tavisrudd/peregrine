//! Read-only outline browser over the same renderer used by fzf previews.

use crate::command_name::NameDisplay;
use crate::document::OutlineDocument;
use crate::file_link::normalize_path;
use crate::folds::{CycleEntry, Fold, Folds, GlobalCycle};
use crate::mode::{mode_for, Element, MajorMode};
use crate::navigation_target::{InitialTarget, JumpTarget, ResolvedSource};
use crate::org_scan::list_item_indent;
use crate::paths::display_home_path;
use crate::render::{
    document_title, heading_style, visible_source, visible_width, CodeHighlightCache, HeadingRow,
    RenderOutput,
};
#[cfg(test)]
use crate::target_selection::internal_link;
use crate::target_selection::{
    anchor_source_line, search_line_in_bytes, zoom_source_section, InternalLink,
};
use chrono::{DateTime, Datelike, Local};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use regex::Regex;
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
mod alloc_regression;
mod async_open;
mod bootstrap;
pub(crate) use bootstrap::capture_startup_environment;
mod startup_timing;
use bootstrap::Startup;
pub(crate) use bootstrap::{
    run, run_directory_launcher, run_frontend, run_pick, run_source, take_terminal_input,
    DocumentStartup,
};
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
#[cfg(test)]
pub(crate) use external::{
    detached_opener_fixture, opener_overlap_fixture, opener_reuse_fixture, opener_shutdown_fixture,
    opener_timeout_fixture,
};
mod fold_state;
mod interaction_context;
mod interaction_details;
mod interaction_event_context;
mod mark_ring;
mod pointer_context;
mod visit_ring;
#[cfg(test)]
use document_view::chrome::distinct_org_title;
#[cfg(test)]
use document_view::chrome::org_title_row;
use document_view::chrome::{org_card_link_rows, org_title_row_in, prepend_org_leading_rows};
use document_view::position::leading_unmapped_rows;
use document_view::viewport_preview::ViewportPreview;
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
mod frame_echo;
mod frame_present;
mod frame_rate;
mod hover_title;
pub(crate) use frame_rate::FpsPolicy;
mod frame_state;
mod line_layout;
mod line_wrap;
#[cfg(test)]
use frame_echo::{draw_echo_area, echo_with_right};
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
mod link_activation;
#[cfg(test)]
use link_activation::org_enter_link;
use link_activation::{
    activate_document_link, activate_document_link_other, activate_selected_link_other,
    activate_source_link, activate_source_link_other, run_org_enter, run_org_enter_other,
    LinkActivation,
};
mod interaction_chart_selection;
mod interaction_collector;
mod interaction_diagnostics;
mod interaction_dump;
mod interaction_input;
mod interaction_readiness;
pub(crate) mod interaction_statistics;
mod interaction_timing;
mod interaction_wait;
mod mark_picker;
pub(crate) mod message_log;
mod modeline;
mod motion;
mod narrowing;
mod navigation;
mod orderless;
mod outline_tree;
mod overlay;
mod prepared_action;
pub(crate) mod root_policy;
mod segment_targets;
use crate::panic_report;
mod pick_invocation;
mod pulse;
#[cfg(test)]
use pulse::draw_link_pulse;
use pulse::LinkPulse;
mod point_information;
mod position_notice;
mod preparation;
mod presenter;
pub(crate) mod terminal_region;
pub(crate) use presenter::base64 as encode_base64;
mod link_preview;
mod link_resolution;
mod link_transaction;
mod preview;
mod preview_point;
mod resize_events;
mod search_ui;
mod search_worker;
pub(crate) mod selection;
mod source_view;
pub(crate) use source_view::highlight_excerpt;
mod state_transfer;
mod store_link;
mod survey;
mod text_prompt;
use text_prompt::{Action as TextPromptAction, TextPrompt};
mod choice_list;
mod theme_picker;
mod visibility_dispatch;
use crate::wake;
mod which_key;
mod window;
#[cfg(test)]
mod window_model_spike;
mod xref;
mod zoxide;
#[cfg(test)]
use crate::target_selection::org_file_search_target;
use async_open::{spawn_named, OpenJob, WorkerJob, WorkerPermit};
use canvas::{Canvas, Patch};
use choice_list::Action as ChoiceAction;
use command_palette::{Action as PaletteAction, CommandPalette};
use confirm::{Answer, ConfirmAction, Confirmation, Response as ConfirmResponse, Tick};
use current_line::{CurrentLine, CurrentLineHighlight, CurrentLineOptions, LineContext};
use document_outline::{
    buffer_outline_items, colored_outline_path, prepared_outline_items,
    prepared_outline_items_checked, OutlineItem, TreeOutline,
};
#[cfg(test)]
use document_outline::{build_tree_outline, outline_items};
#[cfg(test)]
use document_outline::{clip_outline_path, DocumentTreeLabels};
use file_info::Action as FileInfoAction;
use file_picker::Action as FilePickerAction;
#[cfg(test)]
use file_picker::FilePicker;
pub(crate) use frame_timing::LAUNCHED;
use frame_timing::{FrameTimer, Trigger};
use header_line::{HeaderAnchor, HeaderLine, HeaderOutline, WithHeader};
#[cfg(test)]
use input_orchestration::MinorModes;
use input_orchestration::{
    active_minor_modes, cancels_pending_open, clears_buffer_echo, clears_echo,
    collect_scroll_burst, ignored_input, override_quits, poll_before_scroll_tail, refreshes_screen,
    select_input_window, typeahead_input, wheel_pane, window_minor_mode, window_motion,
    with_buffer_minor_modes, PageRamp, ScrollBurst, TypeaheadInput, WheelRamp, MAX_TYPEAHEAD,
};
use input_pace::{InputPace, Motion};
use interaction_input::InputEvent;
use interaction_statistics::Outcome as InteractionOutcome;
#[cfg(test)]
use keymap::typed_char;
use keymap::{Command as ViewCommand, Keymap, Mode as KeyMode, Resolution as KeyResolution};
#[cfg(test)]
use label::push_elided;
use label::{label_width, shorten_label};
use mark_picker::{open_mark_picker, Action as MarkPickerAction, Ring as MarkRing};
use message_log::{Echo, EchoKind, LinkEvent, MessageLog};
#[cfg(test)]
pub(super) use modeline::buffer_label;
#[cfg(test)]
use modeline::{compact_current_year_prefix, modeline};
use modeline::{modeline_file_label, modeline_filename_hit, ModelineCache, ModelineData};
#[cfg(test)]
use motion::scroll_key_move;
use motion::{
    entry_after, half_page, MotionOptions, Move, Moved, OutlineLevels, OutlineMotion, PointMotion,
    RecenterCycle, WindowRows,
};
use narrowing::Narrowing;
use navigation::{Finished, Follow, Navigation, Opened, PendingVisit, Return};
pub(crate) use orderless::Orderless;
#[cfg(test)]
use outline_tree::SearchAction;
use outline_tree::{
    Companion, OutlineTree, TreeEntries, TreeRows, TreeSearch, TreeViewport, TreeWindow,
};
use overlay::{command_overlay, Overlay};
use position_notice::{NoticeFade, PositionData, PositionNotice};
#[cfg(test)]
use preparation::spawn_view_update;
use preparation::{fit_active_view, fit_shown_document, run_search_stage, stage_view_change};
use presenter::{resume_screen, ScreenPresenter, UiOutput};
use resize_events::{coalesce_ready_resizes, resize_on_size_change};
#[cfg(test)]
use search_ui::line_result_rows as line_search_result_rows;
use search_ui::{
    draw_query_prompt, draw_result, first_visible_match, fixed_panel_rows,
    initial_selection as initial_search_selection, line_indicator, match_patch, selection_counter,
    wheel_direction, MatchedRows, SearchSelection, PROMPT_STYLE as SEARCH_PROMPT_STYLE,
};
use source_view::{SourceMark, SourceView};
#[cfg(test)]
use visibility_dispatch::run_org_cycle;
use visibility_dispatch::{
    run_visibility_command, run_waiting_command, settle_fold_return, FoldCommandState,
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
    anchor: bool,
    row: usize,
    start: usize,
    end: usize,
    target: String,
    prepared_offset: Option<usize>,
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

impl App {
    fn preview_link_fact(&self, hit: &crate::render::RowLink) -> Option<buffer::PreviewLink<'_>> {
        Some(buffer::PreviewLink {
            target: self.view.drawn_target_str(hit.drawn, &self.source)?,
            anchor: hit.drawn.anchor,
            owned: hit.drawn.owned.is_some(),
            minimum_columns: hit.end.saturating_add(1),
            prepared_offset: self.source_byte_base.checked_add(hit.drawn.target.0)?,
        })
    }
}

impl buffer::LineLinks for App {
    fn supports_link_preview(&self) -> bool {
        self.entries.is_none() && self.buffer.prepared_document().mode().document().is_some()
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
            anchor: hit.anchor,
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
                anchor: hit.anchor,
                target: hit.target,
                prepared_offset: hit.prepared_offset,
            }
        })
    }
}

impl buffer::PresentedLinks for App {
    fn presented_link(
        &self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
    ) -> Option<buffer::SelectedLink> {
        if self.tree_only() || self.viewport_preview.is_some() || layout.panel_input(target) {
            return None;
        }
        self.header_link_hit_at_in(mouse, layout.header_input(target))
            .or_else(|| self.link_hit_at_in(mouse, layout.body_input(target)))
            .map(|hit| buffer::SelectedLink {
                anchor: hit.anchor,
                target: hit.target,
                prepared_offset: hit.prepared_offset,
            })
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
    fn has_auxiliary_paint(&self) -> bool {
        self.link_preview.is_some()
    }
    fn stage_auxiliary_paint(
        &mut self,
        owner: buffer_store::BufferId,
        layout: window::FrameLayout,
    ) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.stage_paint(owner, layout);
        }
    }
    fn commit_auxiliary_paint(&mut self, serial: Option<u64>, at: Option<Instant>) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.commit_paint_at(serial, at);
        }
    }
    fn auxiliary_hover(&mut self, mouse: MouseEvent, serial: Option<u64>) -> bool {
        self.link_preview
            .as_mut()
            .is_some_and(|companion| companion.hover(mouse, serial))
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
        let row = self.view.row_for_position(
            self.buffer.prepared_document(),
            self.source_byte_base,
            position,
        )?;
        let relative = row.checked_sub(layout.content_top(self.top))?;
        if relative >= layout.rects.body.height {
            return None;
        }
        let boundary = self
            .view
            .presented_boundary_for_position(
                self.buffer.prepared_document(),
                self.source_byte_base,
                position,
            )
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
    fn tree_paint_state(
        &self,
        layout: &window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
    ) -> Option<(cell_map::PaintWitness, [u64; 6])> {
        if self.tree_search().is_some() || self.pending_view.is_some() {
            return None;
        }
        let tree = self.tree_cache.as_ref()?;
        let mut witness = self.paint_witness(buffer, *layout);
        witness.top = tree.top;
        Some((
            witness,
            [
                tree.generation,
                self.outline_generation,
                tree.cursor as u64,
                tree.range_start as u64,
                tree.range_end as u64,
                u64::from(self.tree_visible),
            ],
        ))
    }
    fn header_paint(&mut self, now: Instant) -> Option<(cell_map::PaintOwner, u64)> {
        self.with_header(|header, view| header.paint_identity(view, now))
    }
    fn modeline_paint(
        &mut self,
        layout: &window::FrameLayout,
    ) -> Option<(cell_map::PaintOwner, u64)> {
        self.modeline_text(layout.rects.modeline.width);
        Some(self.modeline.paint_identity())
    }
    fn body_paint(
        &mut self,
        layout: &window::FrameLayout,
        buffer: Option<buffer_store::BufferId>,
        now: Instant,
    ) -> Option<(cell_map::BodyPaint, Option<usize>)> {
        // Rows that a pulse, search, picker, viewport preview or
        // pending highlighting may change are painted every frame.
        if self.entries.is_some()
            || self.viewport_preview.is_some()
            || self.pending_view.is_some()
            || self.search().is_some()
            || self.tree_search().is_some()
            || self
                .link_flash
                .as_ref()
                .is_some_and(|pulse| !pulse.finished(now))
            || self.waiting_for_code_highlighting()
        {
            return None;
        }
        let point_row = self
            .cursor
            .checked_sub(layout.content_top(self.top))
            .filter(|row| *row < layout.rects.body.height);
        let decoration = Some(self.current_line_frame_in(layout.active));
        let paint = cell_map::BodyPaint {
            witness: self.paint_witness(buffer, *layout),
            decoration,
            search: None,
            hover: self.hovered_link,
            revisions: [
                self.paint_revision,
                self.theme_generation,
                self.outline_generation,
                u64::from(self.show_drawers),
                0,
                0,
            ],
        };
        Some((paint, point_row))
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
    fn frame_layout(&self) -> window::FrameLayout {
        App::frame_layout(self)
    }

    fn fitted(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn fit(&mut self, width: usize, height: usize) {
        if (self.width, self.height) != (width, height) || !self.styled_as_session() {
            self.reflow(width, height);
        }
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
                if let Some(link) = self
                    .header
                    .hovered_link(&self.buffer.prepared_document().revision())
                {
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
                if let Some(row) = self.view.row_for_line(*line) {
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
                self.point = self.buffer.prepared_document().position(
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
                let selector =
                    crate::target_selection::HeadingQuery::new(query).map_err(invalid)?;
                let offset = self
                    .outline
                    .iter()
                    .find(|item| {
                        selector.matches(
                            item.level,
                            item.segments.last().map_or("", |(_, title)| title.as_str()),
                            item.keyword.as_deref(),
                            &item.path,
                        )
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
            InitialTarget::Source { .. } => {
                return Err(invalid(
                    "source position needs its loaded resource".to_owned(),
                ));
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
        self.outline = Arc::new(prepared_outline_items(
            self.buffer.prepared_document(),
            self.source_byte_base..self.source_byte_base + self.source.len(),
            show,
            self.source_line_base == 0,
        ));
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
        let document = self.buffer.prepared_document();
        let (selection, heading) =
            crate::target_selection::select_prepared_id(document, wanted, scope)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("Org ID {wanted:?} not found"),
                    )
                })?;
        let section = selection.local_range(document).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "target belongs to another preparation",
            )
        })?;
        Ok(heading
            .then_some(document.canonical_range().start + section.start - self.source_byte_base))
    }

    fn push_mark(&mut self, mark: Mark) {
        if self
            .buffer
            .marks()
            .last()
            .is_some_and(|last| last.same_location(&mark))
        {
            return;
        }
        if self.buffer.marks().len() == 64 {
            self.buffer.marks().remove(0);
        }
        self.buffer.marks().push(mark);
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
        if self.buffer.marks().last().is_some_and(|mark| {
            self.link_landing
                .as_ref()
                .is_some_and(|landing| landing.same_location(&mark))
                && self.mark_is_current(&mark)
        }) {
            self.buffer.marks().pop();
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
        pulse::tick(&mut self.link_flash, now)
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

    /// Run the window-owned part of a named command without inventing a key
    /// event. Commands that need frame, navigation, or overlay state remain
    /// with their shared owner.
    pub(super) fn named_input_command(&mut self, command: keymap::Command) -> bool {
        use keymap::Command as C;
        if self.tree_only() {
            if matches!(command, C::IsearchForward | C::IsearchReverse) {
                if let Some(tree) = self.tree_cache.as_mut() {
                    tree.recenter.reset();
                }
                let direction = if command == C::IsearchReverse { -1 } else { 1 };
                if self.tree_search().is_some() {
                    if let Some(search) = self.tree_search_mut() {
                        search.direction = direction;
                    }
                    self.tree_search_step(direction, false);
                } else {
                    self.start_tree_search(direction < 0);
                }
                window::synchronize_companion(self);
                return true;
            }
            if self.tree_search().is_some()
                && matches!(command, C::PageDown | C::HalfPageDown | C::HalfPageUp)
            {
                if let Some(tree) = self.tree_cache.as_mut() {
                    tree.recenter.reset();
                }
                let direction = if command == C::HalfPageUp { -1 } else { 1 };
                self.page_tree_search(direction);
                window::synchronize_companion(self);
                return true;
            }
            let handled = self
                .tree_window()
                .is_some_and(|mut tree| outline_tree::named_tree_motion(&mut tree, command));
            if handled {
                window::synchronize_companion(self);
                return true;
            }
        }
        match command {
            C::SearchHeadings => {
                if self
                    .search()
                    .is_some_and(|search| search.mode == SearchMode::Headings)
                {
                    let origin_top = self.search().unwrap().origin_top;
                    self.cancel_search();
                    self.start_outline_search();
                    self.top = origin_top;
                } else {
                    self.start_outline_search();
                }
            }
            C::IsearchForward => self.start_search(1),
            C::IsearchReverse => self.start_search(-1),
            C::Recenter => self.recenter(),
            C::PopMark => {
                if !self.pop_mark() {
                    self.recenter.reset();
                    return false;
                }
                self.pulse_current_line();
            }
            C::NextSibling => self.jump_with_mark(|app| app.sibling_entry(true)),
            C::PreviousSibling => self.jump_with_mark(|app| app.sibling_entry(false)),
            C::UpHeading => self.jump_with_mark(Self::up_entry),
            C::Start => self.edge_with_mark(Move::Start),
            C::End => self.edge_with_mark(Move::End),
            C::NextItem => self.jump_with_mark(|app| {
                if !app.list_item(true) {
                    app.next_heading();
                }
            }),
            C::PreviousItem => self.jump_with_mark(|app| {
                if !app.list_item(false) {
                    app.previous_heading();
                }
            }),
            C::ToggleFold => self.set_fold(None),
            C::FoldEntry => self.set_fold(Some(true)),
            C::UnfoldEntry => self.set_fold(Some(false)),
            C::FoldChildren => self.set_child_folds(true),
            C::UnfoldChildren => self.set_child_folds(false),
            C::LineDown => self.apply_move(Move::Lines(1)),
            C::LineUp => self.apply_move(Move::Lines(-1)),
            C::PageDown => self.apply_move(Move::Page),
            C::HalfPageDown => self.apply_move(Move::HalfPages(1)),
            C::HalfPageUp => self.apply_move(Move::HalfPages(-1)),
            C::ToggleDrawers => self.toggle_drawers(),
            _ => return false,
        }
        if command != C::Recenter {
            if self.tree_only() {
                if let Some(tree) = self.tree_cache.as_mut() {
                    tree.recenter.reset();
                }
            } else {
                self.recenter.reset();
            }
        }
        true
    }

    fn start_tree_search(&mut self, reverse: bool) {
        let Some(tree) = self.tree_cache.as_ref() else {
            return;
        };
        self.set_tree_search(Some(TreeSearch {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin_cursor: tree.state.cursor,
            origin_top: tree.state.top,
            direction: if reverse { -1 } else { 1 },
        }));
    }

    fn page_tree_search(&mut self, direction: isize) {
        if self
            .tree_cache
            .as_ref()
            .is_some_and(|tree| !tree.search_ready())
        {
            return;
        }
        let Some(rows) = self.tree_window().map(|tree| tree.height) else {
            return;
        };
        let row = {
            let Some(search) = self.tree_search_mut() else {
                return;
            };
            if !search.page(direction, rows) {
                return;
            }
            search.matches.get(search.selected).copied()
        };
        if let Some(row) = row {
            self.select_tree_match(row);
        }
    }

    fn toggle_drawers(&mut self) {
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
        self.pop_mark_with_intent(buffer::MarkLanding::Jump)
    }

    fn pop_mark_with_intent(&mut self, intent: buffer::MarkLanding) -> bool {
        let Some(mark) = self.buffer.marks().pop() else {
            return false;
        };
        let Some(local_line) = self.local_line_for_mark(&mark) else {
            self.buffer.marks().push(mark);
            return false;
        };
        self.cursor_visibility.explicit_motion();
        self.set_tree_only(false);
        self.set_tree_search(None);
        self.set_search(None);
        self.viewport_preview = None;
        if intent == buffer::MarkLanding::Jump || self.row_for_mark(&mark).is_none() {
            self.reveal_mark_ancestors(local_line);
        }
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
        self.buffer.marks().push(mark);
        false
    }

    fn select_heading(&mut self, offset: usize) {
        if let Some(heading) = self.shown_heading(offset) {
            self.set_point_row(heading.row);
            self.keep_point_visible();
        }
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
        let applicable = outline_tree::fold_children(
            self.outline.as_ref(),
            index,
            fold,
            |index| self.outline_item_in_narrowing(index),
            |offset, fold| {
                if fold {
                    folded.insert(offset);
                } else {
                    folded.remove(&offset);
                }
            },
        );
        if !applicable {
            return None;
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
            .map(|(_, item)| {
                #[cfg(test)]
                tests::element_cycle::record_work(0, 1);
                (item.offset, item.level)
            })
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
        #[cfg(test)]
        tests::element_cycle::record_work(2, self.folded.iter().count());
        let Some(elements) = self.buffer.major_mode().elements() else {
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
        let document = self.buffer.prepared_document();
        let element = line.map_or(Element::Text, |line| {
            elements.element_at(document, self.source_byte_base + line)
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
                let items = elements.list_items(document, self.source_byte_base + line);
                let depth = items.first().map_or(1, |item| item.depth);
                let entries: Vec<CycleEntry> = items
                    .iter()
                    .take_while(|item| item.offset < self.source_byte_base + self.source.len())
                    .map(|item| {
                        #[cfg(test)]
                        tests::element_cycle::record_work(1, 1);
                        CycleEntry {
                            offset: item.offset - self.source_byte_base,
                            level: item.depth - depth + 1,
                            body: item.body,
                        }
                    })
                    .collect();
                let item_end = items.first().map_or(line, |item| {
                    item.end.min(self.source_byte_base + self.source.len()) - self.source_byte_base
                });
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
        let elements = self
            .buffer
            .major_mode()
            .elements()
            .expect("cycle requires Elements");
        let document = self.buffer.prepared_document();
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
                #[cfg(test)]
                tests::element_cycle::record_work(0, 1);
                CycleEntry {
                    offset: item.offset,
                    level: item.level,
                    body: elements.entry_shows_text(
                        document,
                        self.source_byte_base + item.offset,
                        self.show_drawers,
                    ),
                }
            })
            .collect();
        (entries, subtree_end)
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

    #[cfg(test)]
    fn key(&mut self, key: KeyEvent) -> bool {
        // This convenience adapter represents a settled test interaction.
        // Pending-state tests call the production command/poll APIs directly.
        tests::support::settle_document_search(self);
        let closed = self.key_settled_search(key);
        tests::support::settle_document_search(self);
        closed
    }

    #[cfg(test)]
    fn key_settled_search(&mut self, key: KeyEvent) -> bool {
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
            self.named_input_command(keymap::Command::Recenter);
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
                self.named_input_command(keymap::Command::SearchHeadings);
                return false;
            }
            self.edit_search(key);
            return false;
        }
        // Modifiers match exactly: C-d is not d, and C-q does not quit.
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, KeyCode::Char('t')) => {
                self.named_input_command(keymap::Command::SearchHeadings);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('s')) => {
                self.named_input_command(keymap::Command::IsearchForward);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('r')) => {
                self.named_input_command(keymap::Command::IsearchReverse);
            }
            (KeyModifiers::ALT, KeyCode::Right) => {
                self.named_input_command(keymap::Command::FoldChildren);
                return false;
            }
            (KeyModifiers::ALT, KeyCode::Left) => {
                self.named_input_command(keymap::Command::UnfoldChildren);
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
                self.named_input_command(keymap::Command::ToggleDrawers);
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
                self.named_input_command(keymap::Command::PopMark);
            }
            KeyCode::Char('k') => {
                self.named_input_command(keymap::Command::NextItem);
            }
            KeyCode::Char('j') => {
                self.named_input_command(keymap::Command::PreviousItem);
            }
            KeyCode::Char('l') | KeyCode::Char('n') => {
                self.named_input_command(keymap::Command::NextSibling);
            }
            KeyCode::Char('h') | KeyCode::Char('p') => {
                self.named_input_command(keymap::Command::PreviousSibling);
            }
            KeyCode::Char('u') => {
                self.named_input_command(keymap::Command::UpHeading);
            }
            KeyCode::Enter => {
                self.named_input_command(keymap::Command::ToggleFold);
            }
            KeyCode::Left => {
                self.named_input_command(keymap::Command::FoldEntry);
            }
            KeyCode::Right => {
                self.named_input_command(keymap::Command::UnfoldEntry);
            }
            KeyCode::Char('/') => {
                self.named_input_command(keymap::Command::IsearchForward);
            }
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
                                    self.buffer
                                        .prepared_document()
                                        .position(hit.byte, hit.affinity)
                                })
                                .filter(|position| {
                                    self.view.contains_position(
                                        self.buffer.prepared_document(),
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
            self.buffer.prepared_document(),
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

    /// Anchor commands prefer the anchor at point, then an anchor on its row.
    fn anchor_link_span(&self) -> Option<&crate::render::RowLink> {
        self.point_link_span()
            .filter(|link| link.drawn.anchor)
            .or_else(|| {
                self.view
                    .links_on(self.cursor)
                    .iter()
                    .find(|link| link.drawn.anchor)
            })
    }

    /// The one hover update: the link under the pointer (or none) is
    /// highlighted and its target echoed. Motion and clicks both call it.
    /// Returns true when the highlight or the echo changed.
    fn update_hover_in(&mut self, mouse: MouseEvent, body: Option<window::InputRegion>) -> bool {
        self.hover_pointer = Some(mouse);
        let previous_hover = self.hovered_link;
        let fact = self
            .link_span_at_in(mouse, body)
            .map(|hit| buffer::HoverFact {
                span: (hit.row, hit.start, hit.end),
                target: self
                    .view
                    .drawn_target_str(hit.drawn, &self.source)
                    .unwrap_or(""),
                anchor: hit.drawn.anchor,
            })
            .or_else(|| {
                self.buffer.prepared_document().mode().actions()?;
                let (column, offset) =
                    body?.content_offset(mouse.column as usize, mouse.row as usize)?;
                let row = self.top.checked_add(offset)?;
                let (start, end) = self.view.action_hover_at(row, column)?;
                Some(buffer::HoverFact {
                    span: (row, start, end),
                    target: "Inspect details",
                    anchor: false,
                })
            });
        let changed = buffer::HoverState {
            link: &mut self.hovered_link,
            header: &mut self.header,
            echo: &mut self.echo_message,
        }
        .update(fact, buffer::HoverMiss::ReplaceEcho);
        if self.hovered_link != previous_hover {
            if let Some(companion) = self.link_preview.as_mut() {
                companion.record_hover(
                    self.hovered_link,
                    self.buffer.prepared_document().revision(),
                );
            }
        }
        changed
    }

    #[cfg(test)]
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
            .link_hit(column, &self.buffer.prepared_document().revision())?;
        Some(LinkHit {
            anchor: false,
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
        let body = body?;
        let (col, offset) = body.content_offset(mouse.column as usize, mouse.row as usize)?;
        let left = body.visible.x.checked_sub(body.origin.0)?;
        self.view.link_in_columns(
            self.top + offset,
            col,
            left..left.saturating_add(body.visible.width),
        )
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
            anchor: hit.drawn.anchor,
            row: hit.row,
            start: hit.start,
            end: hit.end,
            target: self.view.drawn_target(hit.drawn, &self.source),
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

    #[cfg(test)]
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
                .map_or(self.buffer.path(), |origin| origin.source.path.as_path()),
            target,
        )
    }
}

#[cfg(test)]
fn link_directory(path: &Path) -> io::Result<PathBuf> {
    external::link_directory(&WorkerPermit::for_test(), path)
}

#[cfg(test)]
fn follow_link_from_path(path: &Path, target: &str) -> io::Result<()> {
    external::follow_link(&WorkerPermit::for_test(), path, target)
}

#[cfg(test)]
fn elisp_string(text: &str) -> String {
    external::elisp_string(text)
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

fn initial_source_mark(path: &Path, source: ResolvedSource) -> FileMark {
    let mut mark = FileMark::source(
        path,
        None,
        SourceMark {
            exact: Some(source.exact),
            line: source.line,
            column: source.column,
            screen_offset: 0,
        },
    );
    if let Some(prepared) = source.prepared {
        mark.mark.exact = Some(crate::position::SnapshotPosition::Prepared(prepared));
    }
    mark
}

fn link_needs_source_base(target: &str) -> bool {
    if target.starts_with("file:") || target.starts_with("file-rev:") {
        return !crate::file_link::is_absolute_file_link(target);
    }
    link_scheme(target).is_none_or(|scheme| matches!(scheme, "id" | "coderef" | "fuzzy" | "radio"))
}

/// A file-link spelling resolved by the worker-owned link resolver.
#[cfg(test)]
fn file_link_target(current: &Path, target: &str) -> Option<FileLink> {
    link_resolution::resolve_file(
        &WorkerPermit::for_test(),
        current,
        &crate::file_link::LinkTarget::new(target, None),
        None,
    )
    .ok()
    .flatten()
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

#[cfg(test)]
fn resolve_link_path(current: &Path, filename: &str, revision: Option<&str>) -> Option<PathBuf> {
    link_resolution::resolve_path(&WorkerPermit::for_test(), current, filename, revision, None)
        .ok()
        .flatten()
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
    app.buffer.shared_state().contains_fold(offset)
}

/// The mark command's window and cross-buffer policy after fold-return
/// admission. Local marks belong to the view; the session ring owns visits.
fn run_pop_mark(
    nav: &mut Navigation,
    pending_visit: &mut Option<PendingVisit>,
    screen: ScreenSize,
) {
    if let Some(view) = nav.source_view.as_ref() {
        if !view.accepts_global_mark_keys() {
            return;
        }
        let preserve = nav.has_attached_current();
        let view = nav.source_view.as_mut().unwrap();
        let (path, revision) = view.mark_key();
        nav.global_marks.leave_source_with(view, false, preserve);
        nav.global_marks
            .discard_current_at(&path, revision.as_deref(), view.mark());
        if let Some(saved) = nav.global_marks.take() {
            let visit = nav.visit(saved, Return::MarkRing, screen.width, screen.height);
            nav.pending_source_open = None;
            nav.settle(visit, Return::MarkRing, pending_visit);
        }
        return;
    }

    if nav.app.search().is_none() && nav.app.tree_search().is_none() {
        nav.app.discard_current_mark();
        if nav.app.buffer.marks().is_empty() && !nav.global_marks.earlier_files.is_empty() {
            let saved = nav.global_marks.take().unwrap();
            let visit = nav.visit(saved, Return::MarkRing, screen.width, screen.height);
            nav.pending_source_open = None;
            nav.settle(visit, Return::MarkRing, pending_visit);
            return;
        }
    }
    if nav.app.pop_mark() {
        nav.app.pulse_current_line();
    }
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
            if position.revision() == &app.buffer.prepared_document().revision() {
                app.point = Some(position.clone());
                if let Some(row) = app.view.row_for_position(
                    app.buffer.prepared_document(),
                    app.source_byte_base,
                    position,
                ) {
                    app.cursor = row;
                }
            }
        }
        app.top = app.clamp_top(app.cursor.saturating_sub(screen_offset));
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
    openers: &mut external::OpenerRequests,
    confirmation: Confirmation,
    answer: Answer,
) {
    let target = confirmation.shown_target().to_owned();
    let queued = match (confirmation.into_action(), answer) {
        (ConfirmAction::OpenUrl(url), Answer::Yes) => Some(openers.open_url(url)),
        (ConfirmAction::OpenUrl(_), Answer::No | Answer::TimedOut) => None,
    };
    let status = confirmation_outcome(&target, answer, queued);
    match answer {
        Answer::Yes => messages.push(status.clone()),
        Answer::No => messages.push_link(&target, LinkEvent::Declined),
        Answer::TimedOut => messages.push_link(&target, LinkEvent::TimedOut),
    }
    messages.mark_echo_logged(&status);
    set_echo(&mut nav.app, nav.source_view.as_mut(), Some(status));
}

/// Admission is pending until the owned launcher result arrives.
fn confirmation_outcome(target: &str, answer: Answer, queued: Option<u64>) -> String {
    match answer {
        Answer::Yes => format!(
            "Browser pending #{}: {target}",
            queued.expect("accepted request")
        ),
        Answer::No => "Browser link cancelled".to_owned(),
        Answer::TimedOut => format!(
            "Browser link cancelled: no answer in {} s",
            confirm::TIMEOUT.as_secs()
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
    original_key: Option<KeyEvent>,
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
        nav.wait_for_stage(command, original_key);
        return Ok(true);
    }
    if command == ViewCommand::ToggleTree
        && widen_partial_zoom_command(nav, startup, target, command, screen.width, screen.height)?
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
    screen: ScreenSize,
    written: presenter::Written,
    wait: Option<crate::event_trace::InputWait>,
) -> frame_timing::FrameReport {
    let location = nav.location();
    frame_timing::FrameReport {
        trigger,
        budget,
        total,
        phases,
        wait,
        work: wait.and_then(|wait| {
            crate::event_trace::work_bits(crate::event_trace::EventId(wait.event))
        }),
        context: frame_timing::FrameContext {
            view: nav.major_mode().name.render(NameDisplay::Qualified),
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
    interaction_statistics: Option<&'a interaction_statistics::Snapshot>,
) -> crate::mode::SessionData<'a> {
    crate::mode::SessionData {
        navigation: Some(navigation),
        interaction_statistics: interaction_statistics
            .map(|snapshot| (snapshot.version, &snapshot.projection)),
        log: messages,
        keymap,
        mode,
    }
}

/// The generated buffer a command shows: `*help*` for help, else `*log*`.
fn generated_path(command: ViewCommand) -> &'static str {
    match command {
        ViewCommand::Help => crate::mode::HELP_PATH,
        ViewCommand::InteractionStats => crate::mode::INTERACTION_STATS_PATH,
        _ => message_log::LOG_PATH,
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
    let origin = origin.to_owned();
    let wanted = id.to_owned();
    OpenJob::spawn(format!("id:{id}"), "Org ID lookup", move |permit| {
        let root =
            link_resolution::search_root(permit, &origin).map_err(|error| error.to_string())?;
        navigation::lookup_id(permit, &root, &wanted)
    })
}

#[inline(always)]
fn take_navigation_work(nav: &mut Navigation, dirty: &mut u32) {
    if nav.optional_dirty != 0 {
        if nav.optional_dirty & frame_state::FILE_SUBSCRIPTION_DIRTY != 0 {
            if let Some(entries) = nav.app.entries.as_mut() {
                entries.dirty |= entry_view::ENTRY_GEOMETRY | entry_view::ENTRY_DELIVERY;
                *dirty |= frame_state::PREVIEW_READY_DIRTY;
            }
        }
        *dirty |= nav.optional_dirty;
        nav.optional_dirty = 0;
    }
}

fn poll_loop_file_monitor(runtime: &mut frame_state::SessionRuntime) -> file_monitor::Update {
    take_navigation_work(&mut runtime.navigation, &mut runtime.frame.optional_dirty);
    if let Some(opening) = runtime.navigation.opening_witness.take() {
        runtime.file_monitor.check_opening(opening);
    }
    if runtime.frame.optional_dirty & frame_state::FILE_SUBSCRIPTION_DIRTY != 0 {
        runtime.frame.optional_dirty &= !frame_state::FILE_SUBSCRIPTION_DIRTY;
        let navigation = &runtime.navigation;
        let parked_resources = runtime.frame.display.others.iter().filter_map(|layout| {
            navigation.visible_parked_file_resource(window::WindowRef {
                frame: layout.frame,
                window: layout.window,
            })
        });
        runtime.file_monitor.reconcile(
            navigation
                .visible_file_resource()
                .into_iter()
                .chain(parked_resources),
        );
    }
    if runtime.frame.optional_dirty & frame_state::FILE_RESULTS_DIRTY == 0 {
        return file_monitor::Update::default();
    }
    runtime.frame.optional_dirty &= !frame_state::FILE_RESULTS_DIRTY;
    runtime.file_monitor.poll()
}

fn poll_loop_opening_reload(
    runtime: &mut frame_state::SessionRuntime,
    pending: &mut Option<PendingVisit>,
) {
    if pending.is_none() {
        if let Some(opening) = runtime.file_monitor.take_reload() {
            let size = runtime.frame.display.requested;
            if let Some(visit) = runtime
                .navigation
                .reload_opening(opening, size.width, size.height)
            {
                runtime.navigation.settle(visit, Return::Reload, pending);
            }
        }
    }
}

fn poll_loop_log_and_notices(runtime: &mut frame_state::SessionRuntime) {
    take_navigation_work(&mut runtime.navigation, &mut runtime.frame.optional_dirty);
    let dirty = runtime.frame.optional_dirty
        & (frame_state::BACKGROUND_NOTICES_DIRTY
            | frame_state::DISK_CONTEXT_DIRTY
            | frame_state::DISK_FAILURE_DIRTY);
    if dirty == 0 {
        return;
    }
    runtime.frame.optional_dirty &= !dirty;
    if dirty & frame_state::DISK_CONTEXT_DIRTY != 0 && runtime.messages.disk.is_some() {
        runtime.messages.set_disk_context(
            &runtime.navigation.current_path,
            runtime.navigation.major_mode(),
            (
                runtime.frame.display.surface.width,
                runtime.frame.display.surface.height,
            ),
        );
    }
    if dirty & frame_state::BACKGROUND_NOTICES_DIRTY != 0 {
        #[cfg(test)]
        {
            runtime.messages.background_notice_collections += 1;
        }
        for completion in runtime.openers.collect() {
            let _context = completion.context.map(crate::event_trace::context_guard);
            let event = match completion.result {
                Ok(()) => LinkEvent::Opened,
                Err(error) => LinkEvent::Failed(error),
            };
            let status = match &event {
                LinkEvent::Failed(error) => {
                    format!("Failed #{}: {error}; {}", completion.id, completion.target)
                }
                _ => format!("{} #{}", event.summary(&completion.target), completion.id),
            };
            if matches!(event, LinkEvent::Failed(_)) {
                runtime.messages.push_error(status.clone());
            } else {
                runtime.messages.push(status.clone());
            }
            runtime.messages.mark_echo_logged(&status);
            set_echo(
                &mut runtime.navigation.app,
                runtime.navigation.source_view.as_mut(),
                Some(status),
            );
            runtime.frame.display.redraw = true;
        }
        for notice in panic_report::take_background_notices()
            .into_iter()
            .chain(external::take_notices())
        {
            runtime.messages.push_error(notice.clone());
            runtime.frame.echo.notice =
                Some((notice, Some(Instant::now() + Duration::from_secs(5))));
            runtime.frame.display.redraw = true;
        }
    }
    if dirty & frame_state::DISK_FAILURE_DIRTY != 0 {
        runtime.messages.poll_disk_log();
    }
}

// These calls may adopt whole window owners. Their large construction and
// channel-receive temporaries belong in a transient frame, not in every pass
// of the resident loop, including passes with no result to collect.
#[inline(never)]
fn poll_loop_mode_update(
    nav: &mut Navigation,
    dirty: &mut u32,
    screen: ScreenSize,
) -> Option<navigation::Visit> {
    take_navigation_work(nav, dirty);
    if nav.mode_poll_due.is_some_and(|due| Instant::now() >= due) {
        *dirty |= frame_state::MODE_UPDATE_DIRTY;
    }
    if *dirty & frame_state::MODE_UPDATE_DIRTY == 0 {
        return None;
    }
    *dirty &= !frame_state::MODE_UPDATE_DIRTY;
    let visit = nav.poll_mode_update(screen.width, screen.height);
    nav.mode_poll_due = nav.mode_update_due();
    if visit.is_some() {
        // Projection cancellation must leave the retained effect deliverable.
        // Eligibility keeps this bit parked until the pending visit settles.
        *dirty |= frame_state::MODE_UPDATE_DIRTY;
    }
    visit
}

#[inline(never)]
fn poll_loop_initial_source(nav: &mut Navigation, screen: ScreenSize) -> io::Result<bool> {
    nav.poll_initial_source(screen)
}

#[inline(never)]
fn poll_loop_visit(
    nav: &mut Navigation,
    pending: &mut Option<PendingVisit>,
    screen: ScreenSize,
) -> Option<navigation::VisitUpdate> {
    nav.poll_visit(pending, screen)
}

#[inline(never)]
fn refresh_loop_generated(data: &crate::mode::SessionData<'_>, nav: &mut Navigation) -> bool {
    nav.refresh_generated(data)
}

/// Show what an open job prepared. A failed link is reported in the echo
/// area; the next stage of an open, such as the file an `id:` link found,
/// comes back as a job to keep pending.
// Whole-window adoption must also stay outside the resident loop frame.
#[inline(never)]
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

/// Show a failed link in the echo area. When git failed in a way the echo
/// shortens, git's full text goes to `*log*`; only failures the user sees
/// are logged, never those of background previews.
fn report_link_failure(nav: &mut Navigation, messages: &mut MessageLog, error: &io::Error) {
    if let Some(failure) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<crate::git_resource::GitFailure>())
    {
        messages.push_error(failure.full.clone());
    }
    nav.echo(format!("Link failed: {error}"));
}

fn historical_file_bytes(
    permit: &WorkerPermit,
    path: &Path,
    revision: &str,
) -> io::Result<Vec<u8>> {
    let root = link_resolution::search_root(permit, path)?;
    let relative = path.strip_prefix(&root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file-rev path is outside its repository",
        )
    })?;
    crate::git_resource::file_bytes(permit, &root, relative, revision)
}

/// The error for a link whose target is a directory. The reason comes first,
/// since the echo area cuts long paths at the edge.
pub(super) fn directory_link_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("target is a directory: {}", display_home_path(path)),
    )
}

/// Raw resource bytes for link-resolution contract tests.
#[cfg(test)]
fn file_link_bytes(link: &FileLink) -> io::Result<Vec<u8>> {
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
        let permit = WorkerPermit::current()
            .ok_or_else(|| io::Error::other("Historical loading requires a worker permit"))?;
        let bytes = historical_file_bytes(&permit, &link.path, revision)?;
        if pere_text::looks_binary(&bytes) {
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

/// Named partial-zoom admission shared by keys and the command palette.
fn widen_partial_zoom_command(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    target: Option<&InitialTarget>,
    command: ViewCommand,
    width: usize,
    height: usize,
) -> io::Result<bool> {
    let app = &nav.app;
    if !nav.partial_zoom
        || app.search().is_some()
        || app.tree_search().is_some()
        || app.tree_only()
        || command == ViewCommand::ToggleTree
            && app.tree_cache.as_ref().is_some_and(|tree| tree.state.shown)
    {
        return Ok(false);
    }
    let up = command == ViewCommand::UpHeading
        && app
            .view
            .headings
            .first()
            .is_some_and(|root| root.row == app.cursor && root.level > 1);
    let after = if up {
        AfterPartialZoom::Up
    } else if command == ViewCommand::ToggleTree {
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
        nav.app.buffer.runtime().clone(),
    );
    full.buffer.share_marks_from(&nav.app.buffer);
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
    messages: &mut MessageLog,
    file: FileLink,
    screen: ScreenSize,
) -> Option<OpenJob> {
    open_file_link_placed(nav, messages, file, screen, false)
}

fn open_file_link_placed(
    nav: &mut Navigation,
    _messages: &mut MessageLog,
    file: FileLink,
    _screen: ScreenSize,
    other: bool,
) -> Option<OpenJob> {
    let origin = nav.key();
    let window = nav.selected_window_ref();
    let path = file.path.clone();
    Some(OpenJob::spawn(
        display_home_path(&path),
        "Link destination",
        move |permit| {
            classify_file_link(permit, file, origin, window, other)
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
    other: bool,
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
            other,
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
        other,
    })
}

fn historical_object_is_tree(
    permit: &WorkerPermit,
    path: &Path,
    revision: &str,
) -> Result<bool, String> {
    permit.check()?;
    let root = link_resolution::search_root(permit, path).map_err(|error| error.to_string())?;
    let relative = path.strip_prefix(&root).map_err(|_| {
        format!(
            "file-rev path is outside its repository: {}",
            display_home_path(path)
        )
    })?;
    crate::git_resource::object_is_tree(permit, &root, relative, revision)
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
    pending_entries: &mut Option<entry_view::Opening>,
    destination: navigation::LinkDestination,
    screen: ScreenSize,
    note: Option<String>,
) -> Option<OpenJob> {
    let (origin, window) = match &destination {
        navigation::LinkDestination::PreparedHere { origin, window, .. }
        | navigation::LinkDestination::File { origin, window, .. }
        | navigation::LinkDestination::Directory { origin, window, .. }
        | navigation::LinkDestination::HistoricalDirectory { origin, window, .. } => {
            (origin, window)
        }
    };
    // A completed classification may arrive after the user changed buffers,
    // focused another window, opened an overlay or started a newer directory
    // opening. Keep that newer owner even while its origin is still displayed.
    if origin != &nav.key()
        || *window != nav.selected_window_ref()
        || !overlay.is_none()
        || pending_entries.is_some()
    {
        return None;
    }
    match destination {
        navigation::LinkDestination::PreparedHere {
            prepared, other, ..
        } => link_activation::finish_prepared(nav, *prepared, other, screen),
        navigation::LinkDestination::File { link, .. } => {
            open_classified_file_link(nav, messages, link, screen, note)
        }
        navigation::LinkDestination::Directory { path, .. } => {
            *pending_entries =
                entry_view::Opening::reroot(nav, crate::mode::launcher_mode(), path, None, screen);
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

/// Classification is worker-owned. Only a confirmed file chooses the other
/// window; directory and historical-directory outcomes stay at the origin.
fn place_classified_link(
    runtime: &mut frame_state::SessionRuntime,
    destination: navigation::LinkDestination,
) -> Option<navigation::LinkDestination> {
    match destination {
        navigation::LinkDestination::PreparedHere {
            prepared,
            origin,
            window,
            other: true,
        } => {
            if origin != runtime.navigation.key()
                || window != runtime.navigation.selected_window_ref()
                || !runtime.frame.input.overlay.is_none()
                || !runtime.select_other_for_link()
            {
                return None;
            }
            Some(navigation::LinkDestination::PreparedHere {
                prepared,
                origin: runtime.navigation.key(),
                window: runtime.navigation.selected_window_ref(),
                other: true,
            })
        }
        navigation::LinkDestination::File {
            link,
            origin,
            window,
            other: true,
        } => {
            if origin != runtime.navigation.key()
                || window != runtime.navigation.selected_window_ref()
                || !runtime.frame.input.overlay.is_none()
                || !runtime.select_other_for_link()
            {
                return None;
            }
            Some(navigation::LinkDestination::File {
                link,
                origin: runtime.navigation.key(),
                window: runtime.navigation.selected_window_ref(),
                other: false,
            })
        }
        destination => Some(destination),
    }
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

/// Apply either a resource location or a same-document prepared choice.
fn open_location_choice(
    runtime: &mut frame_state::SessionRuntime,
    choice: &xref::Choice,
    origin_key: &navigation::BufferKey,
    name: &str,
    note: Option<String>,
) -> Option<OpenJob> {
    if let Some(position) = &choice.position {
        if runtime.navigation.key() != *origin_key || runtime.navigation.source_view.is_some() {
            runtime
                .navigation
                .echo("Backlink origin is no longer displayed".to_owned());
        } else if let Err(error) = link_activation::activate_prepared_position(
            &mut runtime.navigation,
            position,
            runtime.frame.display.requested,
        ) {
            runtime.navigation.echo(error);
        }
        None
    } else {
        open_xref_result(runtime, &choice.location, name, note)
    }
}

// Cold picker construction must not reserve its window-sized locals in the loop.
#[inline(never)]
fn start_anchor_backlinks(runtime: &mut frame_state::SessionRuntime, link: buffer::SelectedLink) {
    let Some(start) = link.prepared_offset.filter(|_| link.anchor) else {
        return;
    };
    let Some(name) = link.target.strip_prefix('#') else {
        return;
    };
    let document = runtime.navigation.app.buffer.prepared_document().whole();
    let Some(end) = start.checked_add(name.len()) else {
        return;
    };
    if document.get(start..end) != Some(name) {
        return;
    }
    let Some(position) = document.position(start, crate::document::Affinity::Before) else {
        return;
    };
    if let Err(error) = link_activation::activate_prepared_position(
        &mut runtime.navigation,
        &position,
        runtime.frame.display.requested,
    ) {
        runtime.navigation.echo(error);
        return;
    }
    let picker = XrefPicker::for_backlinks(
        document,
        start..end,
        runtime.navigation.key(),
        runtime.navigation.current_path.clone(),
    );
    if picker.waiting() {
        runtime.frame.input.xref_pending = Some(picker);
    } else {
        settle_xref_search(runtime, picker);
    }
}

/// Keep window-sized construction results in the cold call's frame. The
/// overlay already owns a box, so this adds no picker allocation.
#[inline(never)]
fn show_mark_picker(
    runtime: &mut frame_state::SessionRuntime,
    source: &OutlineDocument,
    ring: MarkRing,
) {
    match open_mark_picker(
        &mut runtime.navigation,
        source,
        runtime.frame.display.requested.height,
        ring,
    ) {
        Ok(picker) => runtime.frame.input.overlay = Overlay::MarkPicker(Box::new(picker)),
        Err(message) => runtime.navigation.echo(message),
    }
}

#[inline(never)]
fn start_xref_search(runtime: &mut frame_state::SessionRuntime, command: ViewCommand) {
    if let Some(view) = &runtime.navigation.source_view {
        let search = if command == ViewCommand::FindReferences {
            crate::xref::Search::References
        } else {
            crate::xref::Search::Definitions
        };
        let picker = XrefPicker::new(view, runtime.navigation.key(), search);
        // Nothing shows until the search ends; only a choice opens the picker.
        if picker.waiting() {
            runtime.frame.input.xref_pending = Some(picker);
        } else {
            settle_xref_search(runtime, picker);
        }
    } else {
        runtime.navigation.app.echo_message =
            Some("Definition search needs a source buffer".to_owned().into());
    }
}

#[inline(never)]
fn settle_pending_xref(runtime: &mut frame_state::SessionRuntime) {
    let picker = runtime
        .frame
        .input
        .xref_pending
        .take()
        .expect("pending search was just polled");
    settle_xref_search(runtime, picker);
}

fn start_entry_directory(
    runtime: &mut frame_state::SessionRuntime,
    root: std::path::PathBuf,
    enter: bool,
) -> Option<entry_view::Opening> {
    runtime.cancel_entry_acceptance();
    let root_policy = runtime
        .navigation
        .app
        .entries
        .as_ref()
        .and_then(|entries| entries.root_policy().cloned());
    let mode = runtime.navigation.major_mode();
    let open = if enter {
        entry_view::Opening::enter_directory
    } else {
        entry_view::Opening::reroot
    };
    open(
        &mut runtime.navigation,
        mode,
        root,
        root_policy,
        runtime.frame.display.requested,
    )
}

/// Keep the entry owner's existing take/restore operation out of the loop's
/// persistent frame. True consumes the mouse command, including a pending pick.
#[inline(never)]
fn entry_preview_pointer(
    runtime: &mut frame_state::SessionRuntime,
    command: ViewCommand,
    mouse: MouseEvent,
    serial: Option<u64>,
) -> io::Result<bool> {
    let Some(mut entries) = runtime.navigation.app.entries.take() else {
        return Ok(false);
    };
    if !entries.preview_contains(
        runtime.frame.display.presented,
        mouse.row as usize,
        mouse.column as usize,
    ) {
        runtime.navigation.app.entries = Some(entries);
        return Ok(false);
    }
    entries.dirty |= entry_view::ENTRY_PREVIEW;
    runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
    runtime.frame.input.admit_command(command);
    interaction_context::command(command, entries.root());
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
        return Ok(true);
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
    Ok(true)
}

/// Acts on a finished `M-.` search that has not shown anything: follows a
/// single result, opens the picker for several, and only echoes otherwise.
fn settle_xref_search(runtime: &mut frame_state::SessionRuntime, picker: XrefPicker) {
    match picker.settled() {
        xref::Settled::Jump(result) => {
            if let Some(job) = open_location_choice(
                runtime,
                &result,
                picker.origin_key(),
                picker.query(),
                picker.jump_note(),
            ) {
                runtime.navigation.pending_source_open = Some(job);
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
    context.zoxide_active = matches!(runtime.frame.input.overlay, Overlay::Zoxide(_));
    context.window_input = runtime.frame.input.overlay.is_none()
        && nav
            .input_mode()
            .is_none_or(|mode| matches!(mode, KeyMode::Tree | KeyMode::EntrySearch));
    context.native_search = window_minor_mode(nav).filter(|mode| {
        matches!(
            mode,
            KeyMode::Isearch | KeyMode::HeadingSearch | KeyMode::TreeSearch
        )
    });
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
        .map_or(nav.app.buffer.resource(), |view| &view.buffer.resource);
    let point: &dyn buffer::StorePoint = nav
        .source_view
        .as_ref()
        .map_or(&nav.app as &dyn buffer::StorePoint, |view| view);
    context.reload_supported = resource.can_reload();
    context.link_supported = point.link_supported();
    context.anchor_supported = nav.source_view.is_none() && nav.app.anchor_link_span().is_some();
    context.explicit_preview = nav.source_view.is_none() && nav.app.explicit_preview();
    context.link_preview_supported =
        nav.source_view.is_none() && buffer::LineLinks::supports_link_preview(&nav.app);
    context.editor_supported = point.editor_supported();
    context.info_supported = file_info::FileInfo::supported(resource);
    context.update_supported = nav
        .source_view
        .as_ref()
        .map_or(nav.app.buffer.runtime(), |view| &view.buffer.runtime)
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

fn open_zoxide_menu(runtime: &mut frame_state::SessionRuntime, query: String, cancel_pick: bool) {
    runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
    if !matches!(
        &runtime.frame.input.overlay,
        Overlay::None | Overlay::Zoxide(_)
    ) && !matches!(&runtime.frame.input.overlay, Overlay::FilePicker(picker) if picker.is_project_files())
    {
        runtime
            .navigation
            .echo("Close the current menu before jumping to a directory".to_owned());
        runtime.frame.display.redraw = true;
        return;
    }
    runtime.cancel_entry_acceptance();
    let (previous, cancel_pick) = if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide()
    {
        (menu.previous.take(), cancel_pick || menu.cancel_pick)
    } else {
        (runtime.frame.input.overlay.take_file_picker(), cancel_pick)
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
    let mut menu = zoxide::Menu::new(
        cwd,
        runtime.navigation.key(),
        runtime.navigation.selected_window_ref(),
        previous,
        runtime.frame.display.surface,
        query,
    );
    menu.capture_origin(&runtime.navigation);
    menu.cancel_pick = cancel_pick;
    runtime.frame.input.overlay = Overlay::Zoxide(Box::new(menu));
    runtime.frame.display.redraw = true;
}

/// Overlay consumers keep the original event and editing payload. Admit the
/// shared insertion command before they mutate their query or preview owner.
fn admit_overlay_insertion(
    runtime: &mut frame_state::SessionRuntime,
    resolution: KeyResolution,
    owner: Option<KeyMode>,
) -> bool {
    if owner.is_none() || resolution != KeyResolution::Command(ViewCommand::InputSelfInsert) {
        return false;
    }
    runtime.admit_owned_command(ViewCommand::InputSelfInsert);
    true
}

/// A palette consumes only its resolved menu operations. Prefixes, unbound
/// controls and commands owned elsewhere continue through ordinary dispatch.
fn early_overlay_consumes(resolution: Option<KeyResolution>, input: Option<&Event>) -> bool {
    match input {
        Some(Event::Key(_) | Event::Paste(_)) => matches!(resolution,
            Some(KeyResolution::Command(command)) if search_ui::interpret_search_command(
                Some(command), None, 1, search_ui::SearchTabAction::Ignore,
            ).is_some()),
        Some(_) => true,
        None => false,
    }
}

/// Apply menu effects; return true when dismissing the initial menu cancels picking.
fn finish_zoxide_menu(
    mut menu: Box<zoxide::Menu>,
    action: zoxide::Action,
    runtime: &mut frame_state::SessionRuntime,
    pending_entries: &mut Option<entry_view::Opening>,
) -> bool {
    if !matches!(&action, zoxide::Action::Keep) || menu.pending_work() {
        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
    }
    let cancel_pick = menu.cancel_pick && matches!(&action, zoxide::Action::Cancel);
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
                    runtime.frame.input.interaction_timing.snapshot.as_ref(),
                );
                picker.show_selection(
                    &mut runtime.navigation,
                    &session,
                    runtime.frame.display.requested.height,
                );
                runtime.frame.input.overlay = Overlay::FilePicker(picker);
            } else {
                *pending_entries = entry_view::Opening::jump(
                    &mut runtime.navigation,
                    root,
                    policy,
                    runtime.frame.display.requested,
                );
                runtime.frame.input.overlay = Overlay::None;
            }
        }
    }
    cancel_pick
}

fn run_core(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    startup: Startup<'_>,
    output: &mut UiOutput,
    final_quit: bool,
) -> (io::Result<crate::pick::Outcome>, disk_log::ShutdownReport) {
    let mut initialized =
        match bootstrap::initialize(source, path, target.as_ref(), zoom, startup, output) {
            Ok(initialized) => initialized,
            Err(error) => return (Err(error), disk_log::ShutdownReport::default()),
        };
    run_initialized_core(source, target, output, &mut initialized, final_quit)
}

#[cfg(test)]
fn run_core_with_setup<T>(
    source: &OutlineDocument,
    path: &Path,
    output: &mut UiOutput,
    startup: Startup<'_>,
    final_quit: bool,
    setup: impl FnOnce(&mut frame_state::SessionRuntime) -> T,
) -> (io::Result<crate::pick::Outcome>, disk_log::ShutdownReport) {
    let mut initialized = match bootstrap::initialize(source, path, None, false, startup, output) {
        Ok(initialized) => initialized,
        Err(error) => return (Err(error), disk_log::ShutdownReport::default()),
    };
    let _setup = setup(&mut initialized.runtime);
    run_initialized_core(source, None, output, &mut initialized, final_quit)
}

fn run_initialized_core(
    source: &OutlineDocument,
    target: Option<InitialTarget>,
    output: &mut UiOutput,
    initialized: &mut bootstrap::Initialized<'_>,
    final_quit: bool,
) -> (io::Result<crate::pick::Outcome>, disk_log::ShutdownReport) {
    let result = run_core_loop(source, target, output, initialized);
    let outcome = if result.is_err() {
        InteractionOutcome::Failed
    } else {
        InteractionOutcome::Cancelled
    };
    initialized
        .runtime
        .frame
        .input
        .interaction_timing
        .finish(outcome, Instant::now());
    let report = if final_quit {
        initialized
            .runtime
            .messages
            .shutdown_disk_log(std::time::Duration::from_millis(250))
    } else {
        disk_log::ShutdownReport::default()
    };
    (result, report)
}

fn pending_search_command_state(
    runtime: &frame_state::SessionRuntime,
) -> Option<(frame_state::SearchCommandOwner, bool)> {
    if !runtime.frame.input.overlay.is_none() {
        return None;
    }
    let navigation = &runtime.navigation;
    let (generation, pending) = if let Some(view) = navigation.source_view.as_ref() {
        if view.input_mode() != Some(KeyMode::Isearch) {
            return None;
        }
        (view.search_work_generation(), view.search_work_pending())
    } else {
        if !navigation
            .app
            .search()
            .is_some_and(|search| search.mode == SearchMode::Lines)
        {
            return None;
        }
        (
            navigation.app.search_work_generation(),
            navigation.app.search_work_pending(),
        )
    };
    Some((
        frame_state::SearchCommandOwner {
            runtime: navigation.displayed_identity.as_ref()?.runtime()?,
            window: navigation.selected_window_ref(),
            generation,
        },
        pending,
    ))
}

fn search_command_needs_results(command: Option<ViewCommand>, key: Option<KeyEvent>) -> bool {
    use search_ui::{SearchKeyAction as Action, SearchTabAction};
    matches!(
        search_ui::interpret_search_command(command, key, 1, SearchTabAction::Complete),
        Some(
            Action::Recenter
                | Action::Accept
                | Action::Direction(_)
                | Action::Endpoint(_)
                | Action::Step { .. }
                | Action::Page(_)
                | Action::Complete
        )
    )
}

/// Handle the same bounded controller transaction after publication, or while
/// an external process owns the terminal and no publication is permitted.
fn poll_frontend_requests(
    runtime: &mut frame_state::SessionRuntime,
    pending_visit: &mut Option<PendingVisit>,
    frontend_uri: &mut Option<String>,
) -> bool {
    if let Some(service) = &mut runtime.frontend {
        if service.shutdown_ready() {
            return true;
        }
        if !service.client.connected() && service.pending.is_some() {
            runtime.navigation.pending_source_open = None;
            *pending_visit = None;
            runtime.frame.input.deferred_command = None;
            runtime.frame.input.deferred_event = None;
            service.cancel();
        }
        if service.pending.is_some()
            && runtime.navigation.pending_source_open.is_none()
            && pending_visit.is_none()
            && !runtime.frame.input.has_deferred_input()
            && runtime.frame.input.deferred_command.is_none()
        {
            service.finish(&runtime.navigation, &runtime.frame.selection);
        }
        if let Some(queued) = service.client.take() {
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                crate::wake::CONTROLLER_RESULTS,
            );
            runtime.frame.input.admit_controller();
            if let Some(context) = queued.context {
                runtime
                    .frame
                    .input
                    .interaction_timing
                    .external_command(context.event_id, queued.started);
            }
            let _controller_context = queued.context.map(crate::event_trace::context_guard);
            let request = queued.request;
            let mut completed = Some(InteractionOutcome::NoChange);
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
                            completed = None;
                            service.initialized = true;
                            runtime.frame.display.initial_resource.initialized();
                        }
                        Err(error) => {
                            completed = Some(InteractionOutcome::Failed);
                            service.reply(&request.id, Err(error));
                        }
                    }
                }
                Control::Snapshot => {
                    let mut snapshot =
                        service.snapshot(&runtime.navigation, &runtime.frame.selection);
                    snapshot["busy"] = serde_json::json!(
                        runtime.frame.display.initial_resource.pending()
                            || runtime.navigation.pending_source_open.is_some()
                            || pending_visit.is_some()
                    );
                    service.reply(&request.id, Ok(snapshot));
                }
                Control::Shutdown => {
                    service.reply(&request.id, Ok(serde_json::json!({"status":"shutdown"})));
                    service.shutdown_deadline = Some(Instant::now() + Duration::from_secs(2));
                    if runtime.frame.display.initial_resource.pending() {
                        runtime.navigation.pending_source_open = None;
                        *frontend_uri = None;
                        runtime.frame.display.initial_resource.initialized();
                    }
                }
                Control::Subscribe(names) => {
                    completed = Some(InteractionOutcome::Failed);
                    service.reply(
                        &request.id,
                        Err(format!(
                            "subscriptions are not available: {}",
                            names.join(", ")
                        )),
                    );
                }
                Control::Cancel(id) => {
                    if service
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.id == id)
                    {
                        completed = None;
                        runtime.navigation.pending_source_open = None;
                        *pending_visit = None;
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
                        && service.valid(&target, &runtime.navigation, &runtime.frame.selection);
                    if !available {
                        completed = Some(InteractionOutcome::Failed);
                        service.reply(&request.id, Err("stale target".into()));
                    } else if runtime.frame.display.initial_resource.pending()
                        || runtime.navigation.pending_source_open.is_some()
                        || pending_visit.is_some()
                        || service.pending.is_some()
                        || runtime.frame.input.overlay.is_menu()
                        || runtime.navigation.input_mode().is_some()
                    {
                        completed = Some(InteractionOutcome::Failed);
                        service.reply(&request.id, Err("viewer is busy".into()));
                    } else {
                        completed = None;
                        let uri = if uri.is_empty() {
                            crate::frontend::label(&runtime.navigation.current_path)
                                .unwrap_or_default()
                        } else {
                            uri
                        };
                        runtime.navigation.pending_source_open =
                            Some(runtime.navigation.resolve_resource(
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
                        || !service.valid(&target, &runtime.navigation, &runtime.frame.selection)
                    {
                        completed = Some(InteractionOutcome::Failed);
                        service.reply(&request.id, Err("stale target".into()));
                    } else if runtime.frame.display.initial_resource.pending()
                        || runtime.navigation.pending_source_open.is_some()
                        || pending_visit.is_some()
                        || runtime.navigation.input_mode().is_some()
                        || runtime.frame.input.overlay.is_menu()
                        || runtime.frame.input.has_deferred_input()
                    {
                        completed = Some(InteractionOutcome::Failed);
                        service.reply(&request.id, Err("viewer is busy".into()));
                    } else if let Some(command) = keymap::Command::named()
                        .chain(crate::mode::commands().map(keymap::Command::SetMajorMode))
                        .find(|candidate| {
                            candidate.identity().render(NameDisplay::Qualified) == command
                        })
                    {
                        completed = None;
                        if let Some(context) = queued.context {
                            runtime
                                .frame
                                .input
                                .interaction_timing
                                .continue_event(context.event_id);
                        }
                        runtime.frame.input.deferred_command = Some(command);
                        runtime.frame.input.deferred_event = Some(InputEvent::synthetic(
                            Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
                        ));
                        service.begin(request.id, false);
                    } else {
                        completed = Some(InteractionOutcome::Failed);
                        service.reply(&request.id, Err("unknown command".into()));
                    }
                }
            }
            if let (Some(context), Some(outcome)) = (queued.context, completed) {
                runtime.frame.input.interaction_timing.complete_event(
                    context.event_id,
                    outcome,
                    Instant::now(),
                );
            }
        }
        if service.initialized
            && runtime.navigation.pending_source_open.is_none()
            && service.pending.is_none()
        {
            if let Some(uri) = frontend_uri.take() {
                runtime.navigation.pending_source_open = Some(runtime.navigation.resolve_resource(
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
    false
}

fn retain_frame_preview_work(runtime: &mut frame_state::SessionRuntime) {
    let entry_pending = runtime
        .navigation
        .app
        .entries
        .as_ref()
        .is_some_and(entry_view::EntryWindow::pending);
    let menu_pending = matches!(&runtime.frame.input.overlay,
        Overlay::Zoxide(menu) if menu.pending_work());
    if entry_pending || menu_pending || preview::frame_boundary_waiting(runtime) {
        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
    }
}

fn poll_parked_entry_work(runtime: &mut frame_state::SessionRuntime) -> bool {
    let mut changed = false;
    // This is triggered collection, never an unrelated-turn owner scan.
    // Other parked providers keep their existing background work unchanged.
    let selected = runtime.navigation.selected_window_ref();
    let interval = runtime.frame.display.frame_rate.interval();
    for index in 0..runtime.frame.display.leaves.len() {
        let (window, _) = runtime.frame.display.leaves[index];
        if window == selected.window {
            continue;
        }
        let owner = window::WindowRef {
            frame: selected.frame,
            window,
        };
        if let Ok(peer) = runtime.navigation.attached_window_mut(owner) {
            let has_entries = if let Some(entries) = peer.view.entry_window() {
                entries.dirty |= entry_view::ENTRY_DELIVERY;
                true
            } else {
                false
            };
            if has_entries {
                let layout = peer.view.frame_layout();
                let entries = peer.view.entry_window().expect("entry owner");
                changed |= entries.poll_fitted(layout, interval);
                changed |= entries.poll_selection(peer.state.selection_session.as_mut());
                runtime.frame.optional_dirty |= entries.frame_work();
            }
        }
    }
    changed
}

enum EntryPoll {
    Keep,
    Turn(frame_state::Turn),
}

fn reconcile_entry_hosts(
    runtime: &mut frame_state::SessionRuntime,
) -> Option<entry_view::speculative::Key> {
    let nav_entry = runtime.navigation.app.entries.is_some();
    let overlay_entry = matches!(runtime.frame.input.overlay, Overlay::Zoxide(_));
    if !nav_entry && !overlay_entry {
        return None;
    }
    let visible = runtime.frame.input.overlay.is_none();
    let origin = if overlay_entry || (visible && nav_entry) {
        runtime.navigation.entry_origin_key(
            runtime.frame.display.surface,
            runtime.navigation.major_mode(),
        )
    } else {
        None
    };
    if !visible || origin.is_none() {
        if let Some(entries) = &mut runtime.navigation.app.entries {
            entries.cancel_preview_prefetch();
        }
    }
    if let Overlay::Zoxide(menu) = &mut runtime.frame.input.overlay {
        if origin.is_none() || !menu.admission_applicable(&runtime.navigation) {
            menu.entries_mut().cancel_preview_prefetch();
            return None;
        }
    }
    origin
}

fn after_entry_present(runtime: &mut frame_state::SessionRuntime) {
    let origin = reconcile_entry_hosts(runtime);
    let size = runtime.frame.display.surface;
    let visible = runtime.frame.input.overlay.is_none()
        && (runtime.navigation.app.entries.is_none() || origin.is_some());
    let entries = match &mut runtime.frame.input.overlay {
        Overlay::Zoxide(menu) if origin.is_some() => Some(menu.entries_mut()),
        _ => None,
    };
    runtime
        .navigation
        .after_entry_present_host(size, entries, visible, origin);
}

// Keep the frame-word return before layout and owner extraction.
#[inline(always)]
fn poll_entry_early(
    runtime: &mut frame_state::SessionRuntime,
    pending_entries: &mut Option<entry_view::Opening>,
) -> EntryPoll {
    if runtime.frame.optional_dirty & frame_state::PREVIEW_READY_DIRTY == 0 {
        return EntryPoll::Keep;
    }
    reconcile_entry_hosts(runtime);
    runtime.frame.optional_dirty &= !frame_state::PREVIEW_READY_DIRTY;
    let entry_layout = (runtime.navigation.app.entries.is_some()
        || matches!(runtime.frame.input.overlay, Overlay::Zoxide(_)))
    .then(|| runtime.navigation.app.frame_layout());
    let entry_frame_interval = runtime.frame.display.frame_rate.interval();
    if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
        menu.entries_mut().dirty |= entry_view::ENTRY_DELIVERY;
        if menu.applicable(&runtime.navigation) {
            menu.entries_mut()
                .set_preview_frame_interval(entry_frame_interval);
            menu.fit(menu.layout(runtime.frame.display.surface));
            let changed = menu.poll();
            let action = menu.take_action();
            let completed = !matches!(action, zoxide::Action::Keep);
            if finish_zoxide_menu(menu, action, runtime, pending_entries) {
                return EntryPoll::Turn(
                    runtime
                        .request_quit(Instant::now(), frame_state::QuitOrigin::User)
                        .user_turn(),
                );
            }
            runtime.frame.display.redraw |= changed || completed;
        } else {
            runtime.frame.display.redraw = true;
        }
    }
    if let Some(entries) = &mut runtime.navigation.app.entries {
        entries.dirty |= entry_view::ENTRY_DELIVERY;
        entries.set_preview_frame_interval(entry_frame_interval);
        entries.fit(entry_layout.expect("entry owner or zoxide admission scheduled layout"));
        runtime.frame.display.redraw |= entries.poll();
        runtime.frame.display.redraw |=
            entries.poll_selection(runtime.navigation.primary.selection_session.as_mut());
        if runtime.frame.input.overlay.is_none()
            && !runtime.frame.input.has_deferred_input()
            && entries.take_pending_accept()
        {
            runtime.frame.input.deferred_command =
                Some(runtime.navigation.primary.pick_invocation.as_mut().map_or(
                    ViewCommand::MenuAccept,
                    pick_invocation::Invocation::pending_command,
                ));
            runtime.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
                KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
            )));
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
    runtime.frame.display.redraw |= poll_parked_entry_work(runtime);
    retain_frame_preview_work(runtime);
    EntryPoll::Keep
}

#[inline(always)]
fn poll_entry_after_pacing(runtime: &mut frame_state::SessionRuntime) -> bool {
    update_optional_work(runtime, frame_state::PREVIEW_READY_DIRTY)
}

/// Optional work has one frame-owned word and one straight-line adoption
/// function. Admission masks retain preview, source demand/results and code
/// collection at their existing points, including preview admission after pacing.
// Keep the zero-word return in the caller: an out-of-line call saved/restored
// three registers even when no optional owner had work (C903 quick gate).
#[inline(always)]
fn update_optional_work(runtime: &mut frame_state::SessionRuntime, admitted: u32) -> bool {
    if runtime.frame.optional_dirty == 0 {
        return false;
    }
    // Each existing admission point lends only its bits. Other owners keep
    // their work until their original position in the pass; re-armed work is
    // collected at most once at that boundary.
    let dirty = runtime.frame.optional_dirty
        & admitted
        & (frame_state::PREVIEW_READY_DIRTY
            | frame_state::SOURCE_DEMAND_DIRTY
            | frame_state::SOURCE_RESULTS_DIRTY
            | frame_state::CODE_HIGHLIGHT_DIRTY);
    if dirty == 0 {
        return false;
    }
    runtime.frame.optional_dirty &= !dirty;
    let mut changed = false;
    if dirty & frame_state::PREVIEW_READY_DIRTY != 0 {
        changed |= preview::poll_frame_boundary(runtime);
        changed |= poll_parked_entry_work(runtime);
        retain_frame_preview_work(runtime);
    }
    if admitted & (frame_state::SOURCE_DEMAND_DIRTY | frame_state::SOURCE_RESULTS_DIRTY) != 0 {
        if let Some(view) = runtime.navigation.source_view.as_mut() {
            if dirty & frame_state::SOURCE_DEMAND_DIRTY != 0 {
                view.submit_visible_demand();
            }
            if dirty & frame_state::SOURCE_RESULTS_DIRTY != 0 {
                changed |= view.poll();
            }
            runtime.frame.optional_dirty |= view.optional_work();
            runtime.frame.optional_deadline = view
                .waiting()
                .then(|| Instant::now() + Duration::from_millis(16));
        } else {
            runtime.frame.optional_deadline = None;
        }
    }
    if dirty & frame_state::CODE_HIGHLIGHT_DIRTY != 0 && runtime.navigation.source_view.is_none() {
        changed |= runtime.navigation.app.poll_code_highlighting();
        if runtime.navigation.app.waiting_for_code_highlighting()
            || runtime.navigation.app.search_work_pending()
        {
            runtime.frame.optional_dirty |= frame_state::CODE_HIGHLIGHT_DIRTY;
        }
    }
    changed
}

fn dispatch_shared_paste(runtime: &mut frame_state::SessionRuntime, text: &str) {
    match runtime.frame.input.keymap.feed_paste() {
        keymap::Resolution::Command(command) => {
            runtime.frame.input.admit_command(command);
            interaction_context::command(command, runtime.navigation.telemetry_path());
            let action = runtime
                .navigation
                .app
                .entries
                .as_mut()
                .map_or(entry_view::Action::Pass, |entries| {
                    entries.command_text(command, text)
                });
            if let Some(entries) = runtime.navigation.app.entries.as_ref() {
                runtime.frame.optional_dirty |= entries.frame_work();
            }
            if matches!(action, entry_view::Action::Pass) {
                let paste = (command == ViewCommand::InputSelfInsert).then_some(text);
                let handled = if let Some(view) = runtime.navigation.source_view.as_mut() {
                    view.search_input_command(Some(command), None, paste)
                } else {
                    runtime
                        .navigation
                        .app
                        .search_input_command(Some(command), None, paste)
                };
                if handled {
                    let state = pending_search_command_state(runtime);
                    runtime
                        .frame
                        .input
                        .finish_search_command(state.map(|(owner, _)| owner));
                    runtime
                        .frame
                        .input
                        .release_search_command(state.map(|(owner, _)| owner), false);
                } else {
                    runtime.frame.input.deferred_command = Some(command);
                    runtime.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
                        KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                    )));
                }
            }
        }
        keymap::Resolution::Prefix
        | keymap::Resolution::Unbound
        | keymap::Resolution::Undefined => {}
    }
    runtime.frame.display.redraw = true;
}

fn dispatch_paste_if_unowned(
    input: &Event,
    overlay_is_none: bool,
    dispatch: impl FnOnce(&str),
) -> bool {
    let Event::Paste(text) = input else {
        return false;
    };
    if !overlay_is_none {
        return false;
    }
    dispatch(text);
    true
}

macro_rules! try_io {
    ($label:lifetime, $result:expr) => {
        match $result {
            Ok(value) => value,
            Err(error) => break $label Err(error.into()),
        }
    };
}

fn run_core_loop(
    source: &OutlineDocument,
    target: Option<InitialTarget>,
    mut output: &mut UiOutput,
    initialized: &mut bootstrap::Initialized<'_>,
) -> io::Result<crate::pick::Outcome> {
    use frame_state::Turn::{Continue, Exit, Redraw};
    use frame_state::{QuitDecision, QuitOrigin::*, Turn};
    let runtime = &mut initialized.runtime;
    let winch = &initialized.winch;
    let start_path = &initialized.start_path;
    let mut root_path = std::mem::take(&mut initialized.root_path);
    let mut recent_files = std::mem::take(&mut initialized.recent_files);
    let mut pending_entries = initialized.pending_entries.take();
    let mut frontend_uri = initialized.frontend_uri.take();
    let mut extras = std::mem::take(&mut initialized.extras);
    runtime.navigation.pending_initial_source = initialized.pending_initial_source.take();
    // A return by `q` or `b` to a source file that is being read again.
    let mut pending_visit: Option<PendingVisit> = None;
    let frame_scratch = &mut initialized.frame_scratch;
    #[derive(Clone, Copy)]
    enum CommandOrigin {
        Key(KeyEvent),
        Palette,
        Internal,
    }
    loop {
        let turn: io::Result<Turn> = 'turn: {
            let work_pass = crate::event_trace::WorkPass::begin();
            let worker_bits = key_input::begin_collection();
            if runtime.navigation.window().tree_label_result_ready() {
                runtime.frame.display.redraw |= runtime.navigation.window_mut().poll_tree_labels();
            }
            runtime.navigation.tmux_refresh.poll();
            let collection_pending = key_input::collection_pending();
            runtime.frame.optional_dirty |=
                input_orchestration::source_results_dirty(worker_bits, collection_pending);
            runtime.frame.optional_dirty |=
                frame_state::publication_work(worker_bits, collection_pending);
            if worker_bits != 0 || collection_pending {
                if runtime.navigation.source_view.is_none() {
                    runtime.frame.optional_dirty |= frame_state::CODE_HIGHLIGHT_DIRTY;
                }
                if runtime.navigation.app.entries.is_some()
                    || !runtime.frame.input.overlay.is_none()
                    || runtime.frame.display.leaves.len() > 1
                {
                    runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
                }
            }
            if runtime.frame.optional_dirty & frame_state::CODE_HIGHLIGHT_DIRTY != 0
                && runtime.navigation.source_view.is_some()
            {
                runtime.frame.optional_dirty &= !frame_state::CODE_HIGHLIGHT_DIRTY;
            }
            if runtime.frame.optional_dirty & frame_state::PREVIEW_READY_DIRTY != 0
                && runtime.navigation.app.entries.is_none()
                && runtime.frame.input.overlay.is_none()
                && runtime.frame.display.leaves.len() <= 1
            {
                runtime.frame.optional_dirty &= !frame_state::PREVIEW_READY_DIRTY;
            }
            if runtime
                .frame
                .optional_deadline
                .is_some_and(|due| Instant::now() >= due)
            {
                runtime.frame.optional_deadline = None;
                runtime.frame.optional_dirty |= frame_state::SOURCE_RESULTS_DIRTY;
            }
            runtime
                .frame
                .input
                .interaction_timing
                .settle(Instant::now());
            crate::event_trace::flush_deferred();
            for (id, origin) in wake::take_origin_events() {
                runtime.frame.input.interaction_timing.external(
                    id,
                    interaction_timing::kind(origin),
                    Instant::now(),
                    true,
                );
            }
            let collector_reply = if runtime.frame.input.interaction_timing.collector.waiting() {
                runtime.frame.input.interaction_timing.collector.poll()
            } else {
                None
            };
            if let Some(reply) = collector_reply {
                match reply {
                    interaction_collector::Reply::Snapshot(snapshot) => {
                        if !runtime.frame.input.has_deferred_input()
                            && runtime
                                .frame
                                .input
                                .interaction_timing
                                .accept_snapshot(snapshot)
                        {
                            runtime.frame.input.deferred_command =
                                Some(ViewCommand::InteractionStats);
                        } else {
                            runtime.frame.input.snapshot_refresh_pending = false;
                            runtime.frame.input.interaction_timing.cancel_snapshot();
                        }
                    }
                    interaction_collector::Reply::Error(error) => {
                        runtime.frame.input.snapshot_refresh_pending = false;
                        runtime.navigation.echo(error);
                    }
                }
                runtime.frame.display.redraw = true;
            }
            if let Some(result) = runtime.frame.interaction_dump.poll() {
                crate::event_trace::record_work(
                    crate::event_trace::WorkKind::Collected,
                    crate::wake::WORKER_RESULTS,
                );
                match result {
                    Ok(path) => runtime.navigation.echo(format!(
                        "Saved interaction statistics to {}",
                        path.display()
                    )),
                    Err(error) => runtime.navigation.echo(error),
                }
                runtime.frame.display.redraw = true;
            }
            let exiting = fatal_signal::received().is_some()
                || runtime
                    .frontend
                    .as_ref()
                    .is_some_and(frontend::Service::shutdown_ready);
            if exiting {
                runtime.editor.cancel();
            }
            let editor_update = if runtime.editor.pending() {
                try_io!('turn, runtime.editor.poll(output))
            } else {
                None
            };
            if let Some(update) = editor_update {
                crate::event_trace::record_work(
                    crate::event_trace::WorkKind::Collected,
                    crate::wake::WORKER_RESULTS,
                );
                if update.resumed {
                    resume_screen(
                        &mut runtime.frame.display.presenter,
                        runtime.frame.display.surface,
                        &mut runtime.frame.input.deferred_event,
                        output,
                    );
                }
                let status = match update.result {
                    Ok(()) => "Editor handoff completed".to_owned(),
                    Err(error) => format!("Editor open failed: {error}"),
                };
                set_echo(
                    &mut runtime.navigation.app,
                    runtime.navigation.source_view.as_mut(),
                    Some(status),
                );
                runtime.frame.display.redraw = true;
            }
            if runtime.editor.terminal_owned() {
                if poll_frontend_requests(runtime, &mut pending_visit, &mut frontend_uri) {
                    runtime.editor.cancel();
                }
                // Idle without touching the terminal: its input belongs to the
                // child. Internal/controller requests are checked on every turn.
                std::thread::park_timeout(Duration::from_millis(2));
                break 'turn Ok(Continue);
            }
            // Forced signals retain their existing termination behavior. A normal
            // controller shutdown shares the survey owner's bounded quit wait.
            if exiting {
                if fatal_signal::received().is_some() {
                    break 'turn Ok(Exit(crate::pick::Outcome::Cancelled));
                }
                match runtime.request_quit(Instant::now(), External) {
                    QuitDecision::Turn(Exit(outcome)) => break 'turn Ok(Exit(outcome)),
                    QuitDecision::Turn(Redraw) => runtime.frame.display.redraw = true,
                    _ => {}
                }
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
                    break 'turn Err(io::Error::other("controller disconnected during startup"));
                }
                if runtime
                    .frame
                    .display
                    .initial_resource
                    .deadline()
                    .is_some_and(|due| Instant::now() >= due)
                {
                    break 'turn Err(io::Error::other("provider initialization timed out"));
                }
            }
            // Collect early owner readiness before fitting and frame admission.
            let freshness = poll_loop_file_monitor(runtime);
            poll_loop_opening_reload(runtime, &mut pending_visit);
            runtime.frame.display.redraw |= freshness.redraw;
            if freshness.stopped {
                let notice = "File monitoring stopped; C-l can still reload the file.".to_owned();
                runtime.messages.push_error(notice.clone());
                runtime.frame.echo.notice =
                    Some((notice, Some(Instant::now() + Duration::from_secs(5))));
                runtime.frame.display.redraw = true;
            }
            // A survey answer's own write is not news: its reload follows.
            if freshness.notify
                && !survey::landing_pending(&runtime.navigation)
                && !survey::has_retained_notice(&runtime.navigation)
            {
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
            let (survey_redraw, survey_quit) = if survey::pending(&runtime.navigation) {
                if let Some(detail) = survey::take_diagnostic(&mut runtime.navigation) {
                    runtime.messages.push_error(detail);
                }
                let result = survey::poll(
                    &mut runtime.navigation,
                    &mut runtime.frame.input.overlay,
                    runtime.frame.display.requested,
                    &mut pending_visit,
                    Instant::now(),
                );
                if let Some(detail) = survey::take_diagnostic(&mut runtime.navigation) {
                    runtime.messages.push_error(detail);
                }
                result
            } else {
                (false, false)
            };
            if survey_redraw {
                runtime.frame.display.redraw = true;
                runtime.frame.echo.notice = None;
            }
            if survey_quit {
                break 'turn Ok(Exit(crate::pick::Outcome::Cancelled));
            }
            if pending_visit.is_none() && survey::reload_again(&mut runtime.navigation) {
                survey::reload(
                    &mut runtime.navigation,
                    runtime.frame.display.requested,
                    &mut pending_visit,
                );
            }
            survey::refresh_lighter(&mut runtime.navigation);
            if entry_view::Opening::poll_or_cancel(
                &mut pending_entries,
                &mut runtime.navigation,
                !runtime.frame.input.overlay.is_none(),
            ) {
                runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
                runtime.frame.display.redraw = true;
            }
            if runtime.navigation.primary.pick_invocation.is_some() {
                pick_invocation::configure(&mut runtime.navigation);
                let Some(entries) = runtime.navigation.app.entries.as_ref() else {
                    break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
                };
                if let Some(error) = entries.pick_initial_error() {
                    break 'turn Err(io::Error::other(error));
                }
            }
            if runtime.navigation.source_view.is_none()
                && runtime.navigation.app.link_preview.is_some()
            {
                runtime.frame.display.redraw |= runtime.navigation.app.poll_link_preview(
                    !runtime.frame.input.overlay.is_none(),
                    runtime.frame.display.frame_rate.interval(),
                );
            }
            if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                preview.set_frame_interval(runtime.frame.display.frame_rate.interval());
            }
            match poll_entry_early(runtime, &mut pending_entries) {
                EntryPoll::Keep => {}
                EntryPoll::Turn(turn) => break 'turn Ok(turn),
            }
            if runtime
                .navigation
                .primary
                .pick_invocation
                .as_ref()
                .is_some_and(pick_invocation::Invocation::pending)
            {
                let may_finish = runtime.frame.input.overlay.is_none()
                    && !runtime.frame.input.has_deferred_input()
                    && runtime.frame.input.typeahead.is_empty()
                    && !try_io!('turn, key_input::poll(Duration::ZERO));
                if let Some(outcome) = pick_invocation::poll(&mut runtime.navigation, may_finish) {
                    break 'turn Ok(Exit(outcome));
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
            if runtime.frame.input.pending_search_command.is_some() {
                let state = pending_search_command_state(runtime);
                let ready = state.is_some_and(|(_, pending)| !pending)
                    && !runtime.frame.input.has_deferred_input()
                    && runtime.frame.input.typeahead.is_empty()
                    && !try_io!('turn, key_input::poll(Duration::ZERO));
                runtime
                    .frame
                    .input
                    .release_search_command(state.map(|(owner, _)| owner), ready);
            }
            if runtime.navigation.stage_wait.is_some() {
                cursor_dispatch::replay_stage_command(runtime);
            }
            if runtime.navigation.stage_wait.is_some() && !runtime.frame.input.has_deferred_input()
            {
                let (ran, waiting) = run_waiting_command(
                    &mut runtime.navigation,
                    source,
                    target.as_ref(),
                    runtime.frame.display.requested,
                );
                if let Some((command, key)) = waiting {
                    if command == ViewCommand::PopMark {
                        // The wait already resolved this as a mark action. Run it
                        // once against the adopted view; a later fold cannot
                        // reclassify it as a fold-return command.
                        run_pop_mark(
                            &mut runtime.navigation,
                            &mut pending_visit,
                            runtime.frame.display.requested,
                        );
                    } else {
                        runtime.frame.input.deferred_command = Some(command);
                        runtime.frame.input.deferred_event =
                            key.map(|key| InputEvent::synthetic(Event::Key(key)));
                    }
                }
                runtime.frame.display.redraw |= ran;
            }
            if runtime.frame.input.window_wait.is_some()
                && runtime.navigation.pending_source_open.is_none()
                && pending_visit.is_none()
                && !runtime.navigation.staging()
                && !runtime.frame.input.has_deferred_input()
            {
                runtime.release_window_wait();
            }
            let launcher_opening = runtime.frame.input.overlay.is_none()
                && runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .is_some_and(|entries| {
                        entries.launcher_invocation() && entries.opening_pending()
                    });
            let selection_pending = runtime.frame.input.overlay.is_none()
                && runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .is_some_and(entry_view::EntryWindow::selection_pending);
            let held_input_ready = !runtime.frame.input.snapshot_refresh_pending
                && !launcher_opening
                && !selection_pending
                && !runtime.frame.display.initial_resource.pending()
                && runtime.navigation.pending_initial_source.is_none()
                && runtime.navigation.stage_wait.is_none()
                && runtime.frame.input.window_wait.is_none()
                && runtime.frame.input.pending_cursor.is_none()
                && !companion_view(&mut runtime.navigation)
                    .companion()
                    .is_some_and(|tree| tree.accepting);
            runtime.frame.input.release_typeahead_if(held_input_ready);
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
            let damage_pass = try_io!('turn, runtime.frame.display.presenter.damage_pass(
                output,
                now,
                runtime.frame.display.surface,
            ));
            runtime.reconcile_window_panels();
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
            if runtime.navigation.source_view.is_none()
                && runtime.navigation.app.stage_start.is_some()
            {
                runtime.frame.display.redraw |= run_search_stage(
                    &mut runtime.navigation,
                    try_io!('turn, key_input::poll(Duration::ZERO)),
                );
            }
            // Input takes priority over a completed background render.
            let input_ready = runtime.navigation.stage_rx.is_some()
                && try_io!('turn, key_input::poll(Duration::ZERO));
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
                        break 'turn Ok(Redraw);
                    }
                    preparation::StageStep::Superseded => break 'turn Ok(Continue),
                    preparation::StageStep::Failed => {
                        preparation::failed_view_stage(&mut runtime.navigation);
                        break 'turn Ok(Redraw);
                    }
                    preparation::StageStep::Pending => {}
                }
            } else if input_ready {
                runtime.frame.input.burst += 1;
            }
            // The other windows' reflows land here too, so a frame held for
            // their geometry is released without waiting for input.
            if runtime
                .frame
                .display
                .leaves
                .iter()
                .any(|(id, _)| *id != runtime.frame.selection.selected())
                && runtime.poll_other_window_geometry()
            {
                runtime.frame.display.redraw = true;
            }
            if runtime.poll_hover_title() {
                runtime.frame.display.redraw = true;
            }
            let point_target = point_information::target(&runtime.navigation);
            if runtime
                .frame
                .point_information
                .poll(point_target, Instant::now())
            {
                runtime.frame.display.redraw = true;
            }
            let diagnostics = runtime.navigation.source_view.as_ref().map_or_else(
                || {
                    runtime
                        .navigation
                        .app
                        .buffer
                        .prepared_document()
                        .claim_diagnostics()
                },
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
                break 'turn Ok(Continue);
            }
            if let Some(update) = runtime
                .navigation
                .poll_startup_buffers(runtime.frame.display.requested)
            {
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
                    }
                }
                if list_changed && matches!(runtime.frame.input.overlay, Overlay::FilePicker(_)) {
                    let buffers = runtime
                        .navigation
                        .buffer_list(runtime.frame.window_order())
                        .paths();
                    if let Overlay::FilePicker(picker) = &mut runtime.frame.input.overlay {
                        if picker.refresh_buffers(&buffers) {
                            let session = session_data(
                                &runtime.messages,
                                &runtime.frame.input.keymap,
                                runtime.navigation.major_mode(),
                                &runtime.navigation_defaults,
                                runtime.frame.input.interaction_timing.snapshot.as_ref(),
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
            if runtime
                .frame
                .input
                .which_key_due
                .is_some_and(|due| now >= due)
            {
                runtime.frame.input.timer(
                    runtime.frame.input.which_key_due.unwrap_or(now),
                    "which-key",
                );
                runtime.frame.input.which_key_due = None;
                runtime.frame.input.which_key_visible = true;
                runtime.frame.display.redraw = true;
            }
            if runtime.navigation.source_view.as_mut().map_or_else(
                || runtime.navigation.app.expire_link_flash(now),
                |view| view.expire_link_flash(now),
            ) {
                runtime.frame.input.animation(now, "link-pulse-expired");
                runtime.frame.display.redraw = true;
            }
            // These independent deadline events do not become additional user input.
            // Their observation begins when the UI notices the due transition.
            // A held header ends at its hold or with the fast scrolling.
            if runtime.navigation.header_mut().expire(now) {
                runtime.frame.input.animation(now, "header-hold-expired");
                runtime.frame.display.redraw = true;
            }
            if runtime.frame.echo.expire_pulse(now) {
                runtime.frame.input.animation(now, "echo-pulse-expired");
                runtime.frame.display.redraw = true;
            }
            if let Some(amount) = runtime
                .frame
                .input
                .wheel_ramp
                .take_due(&mut runtime.navigation.pace, Instant::now())
            {
                runtime.frame.input.timer(now, "wheel-ramp");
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
                    break 'turn Ok(Continue);
                }
                wheel_pane(companion_view(&mut runtime.navigation), tree, amount);
                runtime.frame.display.redraw = true;
            }
            if let Overlay::Confirm(confirmation) = &mut runtime.frame.input.overlay {
                match confirmation.tick(now) {
                    Tick::Unchanged => {}
                    Tick::Changed => {
                        runtime.frame.input.animation(now, "confirmation-tick");
                        runtime.frame.display.redraw = true;
                    }
                    Tick::Expired => {
                        runtime.frame.input.timer(now, "confirmation-expired");
                        if let Some(confirmation) = runtime.frame.input.overlay.take_confirmation()
                        {
                            settle_confirmation(
                                &mut runtime.navigation,
                                &mut runtime.messages,
                                &mut runtime.openers,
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
                    runtime.frame.input.animation(now, "mtime-notice-fade");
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
                    runtime.frame.input.animation(now, "position-notice-fade");
                    runtime.frame.echo.last_position_phase = phase;
                    if notice.expired(Instant::now()) {
                        runtime.frame.echo.clear_position_notice();
                    }
                    runtime.frame.display.redraw = true;
                }
            }
            poll_loop_log_and_notices(runtime);
            // A document the fused render refused is noted in `*log*`, once
            // per file and construct, when its whole text has rendered (not
            // for an earlier stage of a large file, cut mid-element).
            if runtime.navigation.source_view.is_none() && !runtime.navigation.staging() {
                if let Some((what, line)) = runtime.navigation.app.take_render_fallback() {
                    runtime.messages.push_render_fallback(
                        runtime.navigation.app.buffer.path(),
                        runtime.navigation.app.buffer.major_mode(),
                        line,
                        what,
                    );
                }
            }
            if runtime.frame.echo.expire_notice(Instant::now()) {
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
                    runtime.navigation.pending_source_open.is_some(),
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
                    Overlay::FilePicker(picker) => {
                        picker.echo().map(|text| (text, EchoKind::Logged))
                    }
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
            if runtime.navigation.major_mode().generator().is_some()
                && refresh_loop_generated(
                    &session_data(
                        &runtime.messages,
                        &runtime.frame.input.keymap,
                        runtime.navigation.major_mode(),
                        &runtime.navigation_defaults,
                        runtime.frame.input.interaction_timing.snapshot.as_ref(),
                    ),
                    &mut runtime.navigation,
                )
            {
                runtime.frame.display.timer.log_refreshed();
                runtime.frame.display.redraw = true;
            }
            if !matches!(
                runtime.frame.input.overlay,
                Overlay::FilePicker(_)
                    | Overlay::Zoxide(_)
                    | Overlay::MarkPicker(_)
                    | Overlay::CommandPalette(_)
                    | Overlay::Choice(_)
            ) {
                mark_ring::remember_file(
                    &mut recent_files,
                    &runtime.navigation.app,
                    runtime.navigation.source_view.as_ref(),
                    &runtime.navigation.current_path,
                );
            }
            key_input::collection_complete();
            let collected_this_pass = work_pass.finish();
            // Pacing may admit input; successful presentation alone commits replay.
            let mut early_event = None;
            // Diagnostic producers hold only their own event, never directory or input results.
            let diagnostic_pending = runtime.frame.interaction_dump.pending()
                || runtime.frame.input.interaction_timing.collector.waiting();
            // A source startup draws nothing until its view is ready: the empty
            // stand-in buffer has no rows and the wrong mode, and the alternate
            // screen is already blank.
            if runtime.frame.display.redraw
                && !runtime.frame.display.initial_resource.pending()
                && runtime.navigation.pending_initial_source.is_none()
            {
                let menu_active = runtime.frame.input.overlay.is_menu();
                let task_ready = pending_visit.is_none()
                    && pending_entries.is_none()
                    && !interaction_readiness::task_pending(runtime);
                let render_ready = task_ready
                    && !interaction_readiness::pending(runtime)
                    && !runtime.other_window_geometry_pending();
                runtime.frame.input.interaction_timing.ready(
                    Instant::now(),
                    task_ready,
                    render_ready,
                    diagnostic_pending,
                );
                let frame_deadline = runtime
                    .frame
                    .display
                    .last_frame
                    .map(|drawn| drawn + runtime.frame.display.frame_rate.interval());
                let remaining = frame_wait(frame_deadline, Instant::now());
                if !remaining.is_zero() {
                    let pacing = Instant::now();
                    runtime
                        .frame
                        .input
                        .interaction_timing
                        .phase(crate::event_trace::Phase::FpsWait, pacing);
                    early_event = try_io!('turn, runtime.frame.input.poll_input(
                        remaining,
                        key_input::poll,
                        key_input::read_observed,
                    ));
                    runtime.frame.display.timer.add_paced(pacing.elapsed());
                }
                // FPS waiting ends before geometry and styling admission, which
                // can still hold this frame independently of its rate slot.
                runtime
                    .frame
                    .input
                    .interaction_timing
                    .phase(crate::event_trace::Phase::Task, Instant::now());
                // A divider drag moves the windows once per frame, to the
                // pointer's latest column; the loop then fits both windows'
                // views to their new columns before this frame is drawn.
                if early_event.is_none() && runtime.apply_divider_drag() {
                    break 'turn Ok(Continue);
                }
                if early_event.is_none() {
                    let preview_changed = poll_entry_after_pacing(runtime);
                    runtime.frame.display.redraw |= preview_changed;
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
                                    || runtime.hold_visible_window_frame(Instant::now()))
                        }
                    };
                if window_held {
                    runtime.frame.display.timer.hold(Instant::now());
                    early_event = try_io!('turn, runtime.frame.input.poll_input(
                        CODE_HOLD_POLL,
                        key_input::poll,
                        key_input::read_observed,
                    ));
                    if early_event.is_none() && !runtime.frame.input.has_deferred_input() {
                        break 'turn Ok(Continue);
                    }
                }
                if early_event.is_none() {
                    let task_ready = pending_visit.is_none()
                        && pending_entries.is_none()
                        && !interaction_readiness::task_pending(runtime);
                    let render_ready = task_ready
                        && !interaction_readiness::pending(runtime)
                        && !runtime.other_window_geometry_pending();
                    runtime.frame.input.interaction_timing.ready(
                        Instant::now(),
                        task_ready,
                        render_ready,
                        diagnostic_pending,
                    );
                    runtime.frame.display.timer.drawing(now);
                    runtime.frame.display.timer.canvas(Instant::now());
                    let ready_draft = try_io!('turn, frame_present::prepare(
                        runtime,
                        ghosting,
                        menu_active,
                        &mut *frame_scratch,
                    ));
                    if let Some(draft) = ready_draft {
                        // Private cursor composition may have settled the last
                        // readiness barrier after the pre-frame observation.
                        let task_ready = pending_visit.is_none()
                            && pending_entries.is_none()
                            && !interaction_readiness::task_pending(runtime);
                        let render_ready = task_ready
                            && !interaction_readiness::pending(runtime)
                            && !runtime.other_window_geometry_pending();
                        runtime.frame.input.interaction_timing.ready(
                            Instant::now(),
                            task_ready,
                            render_ready,
                            diagnostic_pending,
                        );
                        let presented = try_io!('turn, frame_present::publish(
                            frame_present::PresentFacets {
                                navigation: &mut runtime.navigation,
                                frame: &mut runtime.frame,
                                messages: &mut runtime.messages,
                            },
                            output,
                            draft,
                            Some(frame_present::StartupAdmission {
                                extras: &mut extras,
                                path: start_path,
                            }),
                        ));
                        if let Some(loading) = presented.startup_buffers {
                            runtime.navigation.startup_buffers = Some(loading);
                        }
                        after_entry_present(runtime);
                        if let Some(link) = presented.link {
                            let activation = LinkActivation {
                                link: link.target,
                                prepared_offset: link.prepared_offset,
                                external: false,
                                pointer: None,
                            };
                            if let Some(job) =
                                activate_selected_link_other(runtime, source, activation)
                            {
                                runtime.frame.echo.notice = None;
                                runtime.navigation.pending_source_open = Some(job);
                            }
                            runtime.frame.display.redraw = true;
                        }
                        let written = runtime.frame.display.presenter.last_written();
                        if !ghosting
                            && pending_visit.is_none()
                            && pending_entries.is_none()
                            && !interaction_readiness::pending(runtime)
                            && !runtime.other_window_geometry_pending()
                        {
                            startup_timing::destination(
                                &runtime.navigation,
                                &runtime.frame.input.interaction_timing,
                            );
                            runtime
                                .frame
                                .input
                                .interaction_timing
                                .complete_startup(presented.flushed_at);
                            runtime.frame.input.interaction_timing.complete(
                                presented.flushed_at,
                                written.bytes > 0,
                                diagnostic_pending,
                            );
                        }
                    } else {
                        // A bounded turn never publishes preparation. Wait briefly
                        // for work/input while preserving the last accepted image.
                        // Deferred intent cannot suppress a physical input probe.
                        // In particular, cancellation must reach an unresolved
                        // cursor continuation instead of replaying it forever.
                        if try_io!('turn, key_input::poll(CODE_HOLD_POLL)) {
                            let event = try_io!('turn, key_input::read_observed());
                            runtime.frame.input.interaction_timing.observe(&event);
                            early_event = Some((event, false));
                        }
                        if early_event.is_none() {
                            break 'turn Ok(Continue);
                        }
                    }
                }
            } else if !runtime.frame.display.redraw {
                // Nothing to draw: an input that changed nothing ends here.
                runtime.frame.display.timer = FrameTimer::default();
                if pending_visit.is_none()
                    && pending_entries.is_none()
                    && !interaction_readiness::pending(runtime)
                    && !runtime.other_window_geometry_pending()
                {
                    runtime.frame.input.interaction_timing.complete(
                        Instant::now(),
                        false,
                        diagnostic_pending,
                    );
                }
            }
            crate::event_trace::flush_after_frame();
            runtime.navigation.poll_source_returns();
            if poll_frontend_requests(runtime, &mut pending_visit, &mut frontend_uri) {
                if let QuitDecision::Turn(turn) = runtime.request_quit(Instant::now(), External) {
                    break 'turn Ok(turn);
                }
            }
            let mut mode_updates_allowed = pending_visit.is_none()
                && runtime.frame.input.overlay.is_none()
                && runtime.navigation.pending_source_open.is_none();
            if mode_updates_allowed {
                if let Some(visit) = poll_loop_mode_update(
                    &mut runtime.navigation,
                    &mut runtime.frame.optional_dirty,
                    runtime.frame.display.requested,
                ) {
                    runtime
                        .navigation
                        .settle(visit, Return::Reload, &mut pending_visit);
                    mode_updates_allowed = false;
                }
            }
            // Late publication keeps its original input and deadline eligibility.
            let controller_backlog = runtime
                .frontend
                .as_ref()
                .is_some_and(|service| service.needs_poll());
            let mut deadline_frame = false;
            if early_event.is_none()
                && !runtime.frame.input.has_deferred_input()
                && !controller_backlog
            {
                // Composition can change visible file membership after its early
                // collector. Revisit that boundary before sleeping; no input or
                // deferred command has been taken at this point.
                if runtime.frame.early_work_pending() {
                    break 'turn Ok(Continue);
                }
                let frontend = runtime.frontend.as_ref().filter(|service| {
                    !(service.shutdown_ready()
                        && survey::exit_waiting_or_failed(&runtime.navigation))
                });
                let mut pulse_due = runtime.frame.readiness_deadline(
                    &mut runtime.navigation,
                    frontend,
                    mode_updates_allowed,
                );
                if let Some(due) = survey::quit_deadline(&runtime.navigation) {
                    if pulse_due.is_none_or(|(current, _, _)| due < current) {
                        pulse_due = Some((
                            due,
                            "survey-save-quit",
                            crate::event_trace::EventClass::Interaction,
                        ));
                    }
                }
                damage_pass.merge_pulse(&runtime.frame.display.presenter, &mut pulse_due);
                // A visible preview still loading must reach result collection
                // before a header hold or pulse deadline can put the loop to sleep.
                let companion_waiting = runtime.navigation.source_view.is_none()
                    && runtime.navigation.app.link_preview_waiting();
                if let Some((due, reason, class)) = pulse_due.filter(|_| !companion_waiting) {
                    if !try_io!('turn, key_input::poll(due.saturating_duration_since(Instant::now())))
                    {
                        if reason == "damage-overlay" {
                            try_io!('turn, runtime.frame.display.presenter.tick_damage_on_screen(
                                output,
                                Instant::now(),
                                runtime.frame.display.surface,
                            ));
                            break 'turn Ok(Continue);
                        }
                        // Run the ordinary result collection on each animation
                        // deadline. Its waits are disabled for this already-paced
                        // frame, so one pending job cannot delay the others.
                        match class {
                            crate::event_trace::EventClass::Interaction => {
                                runtime.frame.input.timer(due, reason)
                            }
                            crate::event_trace::EventClass::Animation => {
                                runtime.frame.input.animation(due, reason)
                            }
                            crate::event_trace::EventClass::Diagnostic => {
                                unreachable!("readiness deadlines are not diagnostic commands")
                            }
                        }
                        deadline_frame = true;
                    }
                }
                if runtime.navigation.pending_initial_source.is_some() {
                    if try_io!('turn, poll_loop_initial_source(
                        &mut runtime.navigation,
                        runtime.frame.display.requested,
                    )) {
                        if runtime.navigation.pending_initial_source.is_none() {
                            runtime
                                .messages
                                .push_opened(&runtime.navigation.current_path);
                        }
                        break 'turn Ok(Redraw);
                    }
                    if !deadline_frame
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if let Some(async_open::OpenReady {
                    result: opened,
                    note,
                }) = runtime.navigation.poll_open_job()
                {
                    let opened = match opened {
                        Ok(Opened::LinkResolved(completion)) => {
                            let destination = matches!(runtime.frame.input.overlay, Overlay::None)
                                .then(|| {
                                    link_transaction::admit(
                                        &mut runtime.navigation,
                                        &mut runtime.messages,
                                        *completion,
                                    )
                                })
                                .flatten();
                            let Some(destination) = destination else {
                                break 'turn Ok(Redraw);
                            };
                            Ok(Opened::LinkDestination(Box::new(destination)))
                        }
                        other => other,
                    };
                    match opened {
                        Ok(Opened::LinkDestination(destination)) => {
                            // A prepared jump can restore mouse hover after its
                            // original click's idle turn has already completed.
                            if matches!(
                                &*destination,
                                navigation::LinkDestination::PreparedHere { .. }
                            ) {
                                runtime.frame.hover_title.request_reconcile();
                            }
                            runtime.navigation.app.echo_message = None;
                            runtime.navigation.pending_source_open =
                                place_classified_link(runtime, *destination).and_then(
                                    |destination| {
                                        finish_link_destination(
                                            &mut runtime.navigation,
                                            &mut runtime.messages,
                                            &mut runtime.frame.input.overlay,
                                            &mut pending_entries,
                                            destination,
                                            runtime.frame.display.requested,
                                            note,
                                        )
                                    },
                                );
                            if let Some(job) = &runtime.navigation.pending_source_open {
                                runtime.messages.push(job.opening_status());
                            }
                            runtime.frame.echo.notice = None;
                            break 'turn Ok(Redraw);
                        }
                        Ok(opened) => {
                            runtime.navigation.app.echo_message = None;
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
                            runtime.navigation.pending_source_open = match finish_open(
                                &mut runtime.navigation,
                                &mut runtime.messages,
                                opened,
                                runtime.frame.display.requested,
                            ) {
                                Ok(next) => next,
                                Err(error) if runtime.frame.display.initial_resource.pending() => {
                                    break 'turn Err(error);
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
                            if let Some(job) = &runtime.navigation.pending_source_open {
                                runtime.messages.push(job.opening_status());
                            }
                            runtime.frame.echo.notice = None;
                            // The note waits for a chained open to land and
                            // is dropped with a failure.
                            match (note, runtime.navigation.pending_source_open.take()) {
                                (note, Some(job)) => {
                                    runtime.navigation.pending_source_open =
                                        Some(job.with_note(note))
                                }
                                (Some(note), None) if !failed => {
                                    show_xref_jump_note(runtime, note);
                                }
                                _ => {}
                            }
                        }
                        Err(error) => {
                            if runtime.frame.display.initial_resource.pending() {
                                break 'turn Err(io::Error::other(error));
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
                    break 'turn Ok(Redraw);
                }
                if let Some(update) = poll_loop_visit(
                    &mut runtime.navigation,
                    &mut pending_visit,
                    runtime.frame.display.requested,
                ) {
                    use navigation::VisitUpdate;
                    match update {
                        VisitUpdate::Killed { empty, notices } => {
                            for notice in &notices {
                                runtime.messages.push_error(notice.clone());
                            }
                            if let Some(notice) = notices.first() {
                                runtime.navigation.echo(notice.clone());
                                runtime.frame.echo.notice = None;
                            }
                            if empty {
                                if runtime.frame.selection.windows().len() > 1 {
                                    if runtime.quit_window() == frame_state::WindowChange::Refit {
                                        runtime.frame.input.deferred_event =
                                            Some(InputEvent::synthetic(
                                                runtime.frame.display.refit_event(),
                                            ));
                                    }
                                } else if let Exit(outcome) =
                                    runtime.request_quit(Instant::now(), User).user_turn()
                                {
                                    break 'turn Ok(Exit(outcome));
                                }
                            } else if runtime.navigation.source_view.is_none() {
                                fit_shown_document(
                                    &mut runtime.navigation,
                                    runtime.frame.display.requested,
                                );
                            }
                        }
                        VisitUpdate::Retrying { redraw } => {
                            runtime.frame.display.redraw |= redraw;
                            break 'turn Ok(Continue);
                        }
                        VisitUpdate::Reloaded { installed } => {
                            if installed {
                                fit_shown_document(
                                    &mut runtime.navigation,
                                    runtime.frame.display.requested,
                                );
                                survey::after_reload(&mut runtime.navigation);
                                runtime.frame.echo.notice = None;
                            } else {
                                survey::reload_failed(
                                    &mut runtime.navigation,
                                    "prepared resource was superseded before installation",
                                );
                                if let Some(service) = &mut runtime.frontend {
                                    service.visit_failed(
                                        "prepared resource was superseded before installation"
                                            .into(),
                                    );
                                }
                            }
                        }
                        VisitUpdate::ReloadFailed { guard, message } => {
                            if let Some(service) = &mut runtime.frontend {
                                service.visit_failed(message.clone());
                            }
                            runtime.navigation.fail_reload(*guard, message.clone());
                            survey::reload_failed(&mut runtime.navigation, &message);
                            runtime.frame.echo.notice = None;
                        }
                        VisitUpdate::Returned { document } => {
                            if document {
                                fit_shown_document(
                                    &mut runtime.navigation,
                                    runtime.frame.display.requested,
                                );
                            }
                        }
                        VisitUpdate::ReturnFailed(message) => {
                            if let Some(service) = &mut runtime.frontend {
                                service.visit_failed(message.clone());
                            }
                            runtime.frame.echo.notice =
                                Some((message, Some(Instant::now() + Duration::from_secs(5))));
                        }
                    }
                    break 'turn Ok(Redraw);
                }
                if pending_visit.is_some()
                    && !deadline_frame
                    && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                {
                    break 'turn Ok(Continue);
                }
                if let Overlay::Zoxide(menu) = &runtime.frame.input.overlay {
                    if menu.waiting()
                        && !deadline_frame
                        && !try_io!('turn, key_input::poll(menu.poll_interval()))
                    {
                        break 'turn Ok(Continue);
                    }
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
                            runtime.frame.input.interaction_timing.snapshot.as_ref(),
                        );
                        picker.show_selection(
                            &mut runtime.navigation,
                            &session,
                            runtime.frame.display.requested.height,
                        );
                        break 'turn Ok(Redraw);
                    }
                }
                if let Overlay::MarkPicker(picker) = &mut runtime.frame.input.overlay {
                    if picker.poll_labels() {
                        picker.show_selection(
                            &mut runtime.navigation,
                            runtime.frame.display.requested.height,
                        );
                        break 'turn Ok(Redraw);
                    }
                }
                // The one preview pipeline of every picker: take a loaded
                // preview, and publish it once its rows are styled.
                if let Some(preview) = runtime.frame.input.overlay.preview_mut() {
                    if let Some(accept) = preview.poll(&mut runtime.navigation) {
                        if accept {
                            // Enter came while this preview was readied.
                            runtime.frame.input.deferred_event = Some(InputEvent::synthetic(
                                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                            ));
                        }
                        break 'turn Ok(Redraw);
                    }
                    let interval = preview.poll_interval();
                    if preview.waiting()
                        && !deadline_frame
                        && !try_io!('turn, key_input::poll(interval))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if let Overlay::MarkPicker(picker) = &mut runtime.frame.input.overlay {
                    if picker.label_job.is_some()
                        && !deadline_frame
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if runtime.navigation.pending_source_open.is_some()
                    && !deadline_frame
                    && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                {
                    break 'turn Ok(Continue);
                }
                if let Some(picker) = &mut runtime.frame.input.xref_pending {
                    // A pending search changes nothing on screen until it ends:
                    // one result is followed, several open the picker, none or
                    // an error leave only a message.
                    if picker.poll() {
                        settle_pending_xref(runtime);
                        break 'turn Ok(Redraw);
                    }
                    if !deadline_frame
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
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
                            let origin_key = picker.origin_key().clone();
                            runtime.frame.input.overlay = Overlay::None;
                            if let Some(job) =
                                open_location_choice(runtime, &candidate, &origin_key, &name, note)
                            {
                                runtime.navigation.pending_source_open = Some(job);
                            }
                        }
                        break 'turn Ok(Redraw);
                    }
                    if picker.waiting()
                        && !deadline_frame
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if let Some(view) = runtime.navigation.source_view.as_ref() {
                    runtime.frame.optional_dirty |= view.optional_work();
                }
                if update_optional_work(
                    runtime,
                    frame_state::SOURCE_DEMAND_DIRTY | frame_state::SOURCE_RESULTS_DIRTY,
                ) {
                    break 'turn Ok(Redraw);
                }
                if let Some(view) = &runtime.navigation.source_view {
                    if view.waiting()
                        && !deadline_frame
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if runtime.navigation.source_view.is_none()
                    && (runtime.navigation.app.stage_drop
                        || runtime.navigation.app.stage_start.is_some())
                    && run_search_stage(
                        &mut runtime.navigation,
                        try_io!('turn, key_input::poll(Duration::ZERO)),
                    )
                {
                    break 'turn Ok(Redraw);
                }
                if !deadline_frame
                    && runtime.navigation.stage_rx.is_some()
                    && !try_io!('turn, poll_before_scroll_tail(
                        Duration::from_millis(40),
                        &runtime.frame.input.wheel_ramp,
                        &runtime.navigation.pace,
                    ))
                {
                    runtime.frame.display.redraw = false;
                    break 'turn Ok(Continue);
                }
                if runtime.navigation.source_view.is_none()
                    && !try_io!('turn, key_input::poll(Duration::ZERO))
                {
                    if runtime.navigation.app.waiting_for_code_highlighting()
                        || runtime.navigation.app.search_work_pending()
                    {
                        runtime.frame.optional_dirty |= frame_state::CODE_HIGHLIGHT_DIRTY;
                    }
                    if update_optional_work(runtime, frame_state::CODE_HIGHLIGHT_DIRTY) {
                        break 'turn Ok(Redraw);
                    }
                    if !deadline_frame
                        && runtime.navigation.app.waiting_for_code_highlighting()
                        && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                    {
                        break 'turn Ok(Continue);
                    }
                }
                if runtime.navigation.source_view.is_none()
                    && runtime.navigation.stage_rx.is_none()
                    && !try_io!('turn, key_input::poll(Duration::ZERO))
                    && runtime.navigation.app.prefetch_code_row()
                {
                    break 'turn Ok(Continue);
                }
                // The other window's styling comes after every poll of the
                // selected window, so waiting for it never delays the selected
                // window's own results.
                if runtime
                    .frame
                    .display
                    .leaves
                    .iter()
                    .any(|(id, _)| *id != runtime.frame.selection.selected())
                    && runtime.poll_other_windows()
                {
                    break 'turn Ok(Redraw);
                }
                if !deadline_frame
                    && (runtime.other_windows_waiting() || runtime.other_window_geometry_pending())
                    && !try_io!('turn, key_input::poll(Duration::from_millis(16)))
                {
                    break 'turn Ok(Continue);
                }
                if !deadline_frame
                    && matches!(&runtime.frame.input.overlay, Overlay::FilePicker(picker) if picker.waiting())
                    && !try_io!('turn, key_input::poll(Duration::from_millis(30)))
                {
                    break 'turn Ok(Continue);
                }
            }
            // All ready owners have had their ordinary guarded poll. If no input
            // arrived during that work, return to the next deadline instead of
            // entering the notice waits below and stretching the animation frame.
            if deadline_frame && !try_io!('turn, key_input::poll(Duration::ZERO)) {
                break 'turn Ok(Continue);
            }
            // Result collection precedes notice waits and controller backlog retries.
            if early_event.is_none() && !runtime.frame.input.has_deferred_input() {
                let owners = input_orchestration::OwnerWaits {
                    link_preview: runtime.navigation.source_view.is_none()
                        && runtime.navigation.app.link_preview_waiting(),
                    startup_buffers: runtime.navigation.startup_buffers.is_some(),
                };
                if !try_io!('turn, input_orchestration::wait_for_input(
                    &runtime.frame.input,
                    &runtime.frame.echo,
                    &runtime.navigation.pace,
                    owners,
                    key_input::poll,
                    || {
                        let entries = runtime.navigation.app.entries.as_ref();
                        (pending_entries.is_some()
                            || entries.is_some_and(entry_view::EntryWindow::waiting))
                        .then(|| {
                            entries.map_or(
                                Duration::from_millis(16),
                                entry_view::EntryWindow::poll_interval,
                            )
                        })
                    },
                    || {
                        runtime
                            .frontend
                            .as_ref()
                            .is_some_and(frontend::Service::needs_poll)
                    },
                )) {
                    break 'turn Ok(Continue);
                }
            }
            let named_resize = if early_event.is_none()
                && runtime.frame.input.deferred_command.is_some()
                && runtime.frame.input.deferred_event.is_none()
            {
                try_io!('turn, input_orchestration::resize_before_named(
                    winch,
                    runtime.frame.display.surface,
                    output,
                ))
            } else {
                None
            };
            let (mut event_input, from_deferred, mut deferred_named) =
                match runtime.frame.input.take_input(early_event, named_resize) {
                    input_orchestration::InputChoice::Event {
                        event,
                        from_deferred,
                    } => {
                        if !output.inline()
                            && key_input::is_wake(
                                &event.event,
                                runtime.frame.display.surface.width,
                                runtime.frame.display.surface.height,
                            )
                        {
                            runtime.frame.optional_dirty |= frame_state::FALLBACK_RESULTS_DIRTY;
                            runtime.frame.input.interaction_timing.forget_input(&event);
                            runtime
                                .frame
                                .display
                                .timer
                                .input(Instant::now(), Trigger::Wake);
                            break 'turn Ok(Continue);
                        }
                        if !from_deferred && matches!(event.event, Event::Key(_) | Event::Mouse(_))
                        {
                            survey::input_started(&mut runtime.navigation);
                        }
                        let Some(event) = runtime.frame.input.input_after_snapshot(event) else {
                            break 'turn Ok(Continue);
                        };
                        if event.stamp.as_ref().is_some_and(|stamp| {
                            matches!(
                                stamp.kind,
                                interaction_statistics::Kind::Key
                                    | interaction_statistics::Kind::Mouse
                                    | interaction_statistics::Kind::Wheel
                                    | interaction_statistics::Kind::Paste
                            )
                        }) && runtime.frame.input.interaction_timing.snapshot_ready
                        {
                            runtime.frame.input.interaction_timing.cancel_snapshot();
                            if runtime.frame.input.deferred_command
                                == Some(ViewCommand::InteractionStats)
                            {
                                runtime.frame.input.deferred_command = None;
                            }
                        }
                        let mut event = event;
                        runtime.frame.input.admit_input(&mut event);
                        let event = runtime
                            .frame
                            .input
                            .interaction_timing
                            .enter(event, Instant::now());
                        (Some(event), from_deferred, None)
                    }
                    input_orchestration::InputChoice::Named(command) => (None, true, Some(command)),
                    input_orchestration::InputChoice::ReadTerminal => {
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
                            survey::quit_deadline(&runtime.navigation),
                        ]
                        .into_iter()
                        .flatten()
                        .min();
                        let mut flash_due = flash_due;
                        damage_pass.merge_input(&runtime.frame.display.presenter, &mut flash_due);
                        let wheel_due = runtime
                            .frame
                            .input
                            .wheel_ramp
                            .tail_due(&runtime.navigation.pace);
                        let Some(event) = try_io!('turn, input_orchestration::read_terminal(
                            winch,
                            runtime.frame.display.surface,
                            output,
                            flash_due,
                            wheel_due,
                        )) else {
                            break 'turn Ok(Continue);
                        };
                        if !output.inline()
                            && key_input::is_wake(
                                &event.event,
                                runtime.frame.display.surface.width,
                                runtime.frame.display.surface.height,
                            )
                        {
                            runtime.frame.optional_dirty |= frame_state::FALLBACK_RESULTS_DIRTY;
                            runtime.frame.input.interaction_timing.forget_input(&event);
                            runtime
                                .frame
                                .display
                                .timer
                                .input(Instant::now(), Trigger::Wake);
                            break 'turn Ok(Continue);
                        }
                        let Some(event) = runtime.frame.input.input_after_snapshot(event) else {
                            break 'turn Ok(Continue);
                        };
                        if event.stamp.as_ref().is_some_and(|stamp| {
                            matches!(
                                stamp.kind,
                                interaction_statistics::Kind::Key
                                    | interaction_statistics::Kind::Mouse
                                    | interaction_statistics::Kind::Wheel
                                    | interaction_statistics::Kind::Paste
                            )
                        }) && runtime.frame.input.interaction_timing.snapshot_ready
                        {
                            runtime.frame.input.interaction_timing.cancel_snapshot();
                            if runtime.frame.input.deferred_command
                                == Some(ViewCommand::InteractionStats)
                            {
                                runtime.frame.input.deferred_command = None;
                            }
                        }
                        let mut event = event;
                        runtime.frame.input.admit_input(&mut event);
                        let event = runtime
                            .frame
                            .input
                            .interaction_timing
                            .enter(event, Instant::now());
                        (Some(event), false, None)
                    }
                };
            let _interaction_context = runtime
                .frame
                .input
                .interaction_timing
                .current_context()
                .map(crate::event_trace::context_guard);
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                collected_this_pass,
            );
            if matches!(event_input.as_ref(), Some(Event::Key(_))) {
                if let Some(context) = crate::event_trace::current() {
                    crate::event_trace::emit(crate::event_trace::Record::OwnerMode {
                        id: context.event_id,
                        mode: runtime.navigation.major_mode().name,
                    });
                }
            }
            let (mouse_target, cancelled_step, cancelled_mode_toggle, pending_redraw) =
                if let Some(mut input) = event_input.take() {
                    let terminal_changed = if matches!(input, Event::Resize(..)) && output.inline()
                    {
                        let (width, height) = try_io!('turn, output.size());
                        input = Event::Resize(width, height);
                        output.region_changed()
                    } else {
                        false
                    };
                    if key_input::is_wake(
                        &input,
                        runtime.frame.display.surface.width,
                        runtime.frame.display.surface.height,
                    ) && !terminal_changed
                    {
                        runtime.frame.optional_dirty |= frame_state::FALLBACK_RESULTS_DIRTY;
                        runtime.frame.input.interaction_timing.forget_current();
                        // The loop top already drained what the wake was for.
                        runtime
                            .frame
                            .display
                            .timer
                            .input(Instant::now(), Trigger::Wake);
                        break 'turn Ok(Continue);
                    }
                    runtime.frame.display.timer.input_with_wait(
                        Instant::now(),
                        Trigger::of(&input),
                        runtime.frame.input.interaction_timing.current_wait(),
                    );
                    if runtime.frame.input.xref_pending.is_some() && cancels_pending_search(&input)
                    {
                        // The user moved on: drop the search (cancelling its jobs) and
                        // handle the input as usual.
                        runtime.frame.input.xref_pending = None;
                    }
                    if ignored_input(&input) {
                        interaction_context::disposition(
                            crate::event_trace::InputDispositionKind::Ignored,
                            None,
                        );
                        runtime
                            .frame
                            .input
                            .interaction_timing
                            .cancel_current(InteractionOutcome::NoChange, Instant::now());
                        break 'turn Ok(Continue);
                    }
                    let changes_pick_request = match &input {
                        Event::Key(key) => {
                            key.kind != KeyEventKind::Release && key.code != KeyCode::Null
                        }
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
                        if let Some(invocation) =
                            runtime.navigation.primary.pick_invocation.as_mut()
                        {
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
                            if service.pending.is_some()
                                && runtime.navigation.pending_source_open.is_some()
                            {
                                runtime.navigation.pending_source_open = None;
                                service.fail("superseded by terminal input".into());
                            }
                        }
                    }
                    if override_quits(&mut runtime.frame.input.keymap, &input) {
                        interaction_context::resolved_keymap(&runtime.frame.input.keymap);
                        runtime.frame.input.admit_command(ViewCommand::Quit);
                        interaction_context::command(
                            ViewCommand::Quit,
                            runtime.navigation.telemetry_path(),
                        );
                        break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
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
                    let refreshes = matches!(input, Event::FocusGained)
                        || refreshes_screen(&input, minibuffer_open);
                    // A size that no longer matches the terminal becomes a resize event
                    // here, before anything reads `runtime.frame.display.requested`; the input is replayed next
                    // (the read above always leaves `runtime.frame.input.deferred_event` empty), and a
                    // replayed C-l refreshes the tmux clients then.
                    let checks_size = winch.take() || refreshes;
                    let (resized, replay) = resize_on_size_change(
                        input,
                        checks_size,
                        runtime.frame.display.surface,
                        || output.size(),
                    );
                    input = resized;
                    let replay = if output.region_changed() && !matches!(input, Event::Resize(..)) {
                        let (width, height) = try_io!('turn, output.size());
                        let prior = std::mem::replace(&mut input, Event::Resize(width, height));
                        Some(prior)
                    } else {
                        replay
                    };
                    if replay.is_some() {
                        runtime.frame.input.deferred_event = replay.map(InputEvent::synthetic);
                    } else if refreshes {
                        runtime
                            .navigation
                            .tmux_refresh
                            .request(runtime.navigation.tmux_pane.as_deref());
                    }
                    let focus_gained = matches!(input, Event::FocusGained);
                    let manual_refresh = refreshes_screen(&input, minibuffer_open);
                    if matches!(input, Event::Key(_) | Event::Mouse(_) | Event::Resize(..)) {
                        let now = Instant::now();
                        if runtime
                            .navigation
                            .pace
                            .input(now, runtime.frame.display.frame_rate.interval())
                        {
                            // The first input after a pause draws at once, even right
                            // after a background frame; only later inputs are paced.
                            runtime.frame.display.last_frame = None;
                        }
                    }
                    // The frame takes the terminal's size; the selected window's view
                    // takes its own allocation, so every resize path below fits it.
                    let surface = runtime.frame.display.surface;
                    let terminal_resized = match input {
                        Event::Resize(w, h) => {
                            (w as usize, h as usize) != (surface.width, surface.height)
                        }
                        _ => false,
                    };
                    if let Event::Resize(width, height) = input {
                        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
                        if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                            entries.dirty |=
                                entry_view::ENTRY_GEOMETRY | entry_view::ENTRY_DELIVERY;
                        }
                        let size = runtime.lay_out_windows(ScreenSize {
                            width: width as usize,
                            height: height as usize,
                        });
                        input = Event::Resize(size.width as u16, size.height as u16);
                    }
                    if matches!(input, Event::Resize(..)) || focus_gained || manual_refresh {
                        // Worker wakes can leave an unchanged-size resize queued.
                        // Keep the accepted terminal image for that layout-only
                        // event; clearing it would flash every unrelated pane.
                        if terminal_resized || manual_refresh {
                            runtime.frame.display.presenter.invalidate();
                        } else if focus_gained {
                            runtime
                                .frame
                                .display
                                .presenter
                                .focus_gained(&runtime.frame.display.canvas);
                        }
                        runtime.frame.display.canvas.positions.failed();
                        runtime.frame.display.redraw = true;
                    }
                    let paste_owner = if matches!(input, Event::Paste(_)) {
                        runtime.activate_key_modes();
                        runtime.frame.input.overlay.key_mode()
                    } else {
                        None
                    };
                    if !matches!(input, Event::Key(_)) {
                        if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
                            let action = match &input {
                                Event::Paste(text) => {
                                    // This early consumer supports insertion only;
                                    // reject other bindings with explicit evidence.
                                    let resolution = match runtime.frame.input.keymap.feed_paste() {
                                        resolution @ KeyResolution::Command(
                                            ViewCommand::InputSelfInsert,
                                        ) => resolution,
                                        _ => KeyResolution::Unbound,
                                    };
                                    interaction_context::resolved_keymap(
                                        &runtime.frame.input.keymap,
                                    );
                                    interaction_context::key_resolution(resolution);
                                    if admit_overlay_insertion(runtime, resolution, paste_owner) {
                                        menu.command_text(ViewCommand::InputSelfInsert, text)
                                    } else {
                                        zoxide::Action::Keep
                                    }
                                }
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
                            if finish_zoxide_menu(menu, action, runtime, &mut pending_entries) {
                                break 'turn Ok(runtime
                                    .request_quit(Instant::now(), User)
                                    .user_turn());
                            }
                            break 'turn Ok(Redraw);
                        }
                    }
                    let launcher_opening = runtime.frame.input.overlay.is_none()
                        && runtime
                            .navigation
                            .app
                            .entries
                            .as_ref()
                            .is_some_and(|entries| {
                                entries.launcher_invocation() && entries.opening_pending()
                            });
                    if launcher_opening {
                        let bury = match &input {
                            Event::Key(key) if key.kind != KeyEventKind::Release => runtime
                                .frame
                                .input
                                .keymap
                                .command_in(keymap::Scope::Minor(keymap::Mode::EntrySearch), *key)
                                .filter(|command| {
                                    matches!(
                                        command,
                                        ViewCommand::BuryBuffer | ViewCommand::KillBuffer
                                    )
                                }),
                            _ => None,
                        };
                        if let Some(command) = bury {
                            runtime.frame.input.admit_command(command);
                            interaction_context::command(
                                command,
                                runtime.navigation.telemetry_path(),
                            );
                            break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
                        }
                        match typeahead_input(&input) {
                            TypeaheadInput::Quit | TypeaheadInput::Queue => {
                                if runtime.frame.input.typeahead.len() < MAX_TYPEAHEAD {
                                    let held = runtime.frame.input.retain_input(input);
                                    runtime.frame.input.typeahead.push_back(held);
                                } else {
                                    runtime.frame.input.interaction_timing.cancel_current(
                                        InteractionOutcome::InputDropped,
                                        Instant::now(),
                                    );
                                }
                            }
                            TypeaheadInput::Resize(width, height) => {
                                runtime
                                    .navigation
                                    .app
                                    .record_resize(width as usize, height as usize);
                                runtime.frame.display.redraw = true;
                            }
                            TypeaheadInput::Ignore => runtime
                                .frame
                                .input
                                .interaction_timing
                                .cancel_current(InteractionOutcome::NoChange, Instant::now()),
                        }
                        break 'turn Ok(Continue);
                    }
                    if runtime.frame.input.pending_cursor.is_some()
                        && cancels_pending_open(&input)
                        && matches!(&input, Event::Key(key) if key.kind != KeyEventKind::Release)
                    {
                        interaction_context::legacy_handler(
                            "cancel-pending-cursor",
                            runtime.navigation.telemetry_path(),
                        );
                        cursor_dispatch::cancel_pending(runtime);
                        break 'turn Ok(Continue);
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
                        runtime
                            .frame
                            .input
                            .cancel_typeahead(InteractionOutcome::Cancelled);
                    }
                    if selection_pending && !cancel_selection
                        || runtime.frame.input.behind_typeahead(from_deferred)
                        || runtime.frame.display.initial_resource.pending()
                        || runtime.navigation.pending_initial_source.is_some()
                        || runtime.navigation.stage_wait.is_some()
                        || runtime.frame.input.window_wait.is_some()
                        || runtime.frame.input.pending_cursor.is_some()
                        || companion_view(&mut runtime.navigation)
                            .companion()
                            .is_some_and(|tree| tree.accepting)
                    {
                        match typeahead_input(&input) {
                            TypeaheadInput::Quit
                                if runtime.navigation.pending_initial_source.is_some()
                                    || runtime.frame.display.initial_resource.pending() =>
                            {
                                interaction_context::legacy_handler(
                                    "cancel-initial-load",
                                    runtime.navigation.telemetry_path(),
                                );
                                break 'turn Ok(runtime
                                    .request_quit(Instant::now(), User)
                                    .user_turn());
                            }
                            TypeaheadInput::Quit | TypeaheadInput::Queue => {
                                if runtime.frame.input.typeahead.len() < MAX_TYPEAHEAD {
                                    let held = runtime.frame.input.retain_input(input);
                                    runtime.frame.input.typeahead.push_back(held);
                                } else {
                                    runtime.frame.input.interaction_timing.cancel_current(
                                        InteractionOutcome::InputDropped,
                                        Instant::now(),
                                    );
                                }
                            }
                            TypeaheadInput::Resize(width, height) => {
                                runtime
                                    .navigation
                                    .app
                                    .record_resize(width as usize, height as usize);
                                runtime.frame.display.redraw = true;
                            }
                            TypeaheadInput::Ignore => runtime
                                .frame
                                .input
                                .interaction_timing
                                .cancel_current(InteractionOutcome::NoChange, Instant::now()),
                        }
                        break 'turn Ok(Continue);
                    }
                    // Queued terminal input is routed once, after startup waits, through
                    // the geometry of the completed frame. All handlers below read local
                    // coordinates; the frame's menus retain their own target and origin.
                    let mouse_target = if let Event::Mouse(mouse) = input {
                        if runtime.frame.display.presented.prefix_menu_contains(mouse) {
                            break 'turn Ok(Continue);
                        }
                        runtime.pointer_at(mouse);
                        if mouse.kind == MouseEventKind::Moved
                            && entry_pointer::clear_root_hover_outside(
                                &mut runtime.navigation,
                                runtime.frame.display.presented,
                                mouse,
                                runtime.frame.display.presenter.presented_serial(),
                            )
                        {
                            runtime.frame.display.redraw = true;
                        }
                        if runtime.divider_input(mouse) {
                            break 'turn Ok(Continue);
                        }
                        // A press in another window selects it, then lands there once
                        // the frame showing it selected is presented.
                        if (runtime.navigation.pending_source_open.is_some()
                            || pending_visit.is_some())
                            && !runtime.frame.input.overlay.is_menu()
                            && runtime.presses_other_window(mouse)
                        {
                            if runtime.other_link_command(mouse)
                                == Some(ViewCommand::OpenLinkOtherWindow)
                            {
                                runtime.frame.input.window_wait = runtime
                                    .accepted_other_link(mouse)
                                    .map(frame_state::WindowWait::Link);
                            } else {
                                runtime.frame.input.window_wait =
                                    Some(frame_state::WindowWait::Press(input));
                            }
                            break 'turn Ok(Continue);
                        }
                        if try_io!('turn, runtime.auxiliary_input(mouse)) {
                            break 'turn Ok(Continue);
                        }
                        match runtime.other_window_input(mouse) {
                            frame_state::OtherWindowInput::Consumed => break 'turn Ok(Continue),
                            frame_state::OtherWindowInput::Selected => {
                                break 'turn Ok(Redraw);
                            }
                            frame_state::OtherWindowInput::NotOther => {}
                        }
                        let Some(routed) = runtime.frame.display.presented.route_mouse(mouse)
                        else {
                            if mouse.kind == MouseEventKind::Moved {
                                runtime.pointer_left();
                            }
                            break 'turn Ok(Continue);
                        };
                        pointer_context::route(
                            runtime.frame.display.presented,
                            runtime.frame.display.presenter.presented_serial(),
                            routed.target,
                            mouse,
                        );
                        debug_assert!(runtime
                            .frame
                            .selection
                            .owns(runtime.frame.display.presented));
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && matches!(routed.target, window::MouseTarget::Window(_))
                            && runtime
                                .frame
                                .input
                                .keymap
                                .mouse_command(keymap::PointerArea::DocumentLink, mouse)
                                == Some(ViewCommand::OpenLinkOtherWindow)
                            && !runtime.link_witness_current(runtime.frame.display.presented)
                        {
                            break 'turn Ok(Continue);
                        }
                        let early_entry = if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && mouse.modifiers.is_empty()
                            && runtime.frame.input.overlay.is_none()
                            && runtime.navigation.source_view.is_none()
                            && runtime.navigation.app.entries.is_some()
                        {
                            runtime.activate_key_modes();
                            entry_pointer::dispatch_double(
                                &mut runtime.navigation,
                                &mut runtime.frame.input.keymap,
                                runtime.frame.display.presented,
                                runtime.frame.display.presenter.presented_serial(),
                                mouse,
                            )
                        } else {
                            None
                        };
                        let directory_preview_pointer = runtime.frame.input.overlay.is_none()
                            && matches!(
                                mouse.kind,
                                MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
                            )
                            && runtime
                                .navigation
                                .app
                                .entries
                                .as_ref()
                                .is_some_and(|entries| {
                                    entries
                                        .selected_target()
                                        .is_some_and(|(_, directory)| *directory)
                                        && entries.preview_contains(
                                            runtime.frame.display.presented,
                                            mouse.row as usize,
                                            mouse.column as usize,
                                        )
                                });
                        let has_preview = runtime.frame.input.overlay.preview_mut().is_some()
                            || (runtime.frame.input.overlay.is_none()
                                && runtime.navigation.app.entries.is_some());
                        let preview_command =
                            (has_preview && !directory_preview_pointer && early_entry.is_none())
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
                                    && (mouse.column as usize)
                                        < in_body.x.saturating_add(in_body.width)
                                    && mouse.row as usize >= in_body.y
                                    && (mouse.row as usize)
                                        < in_body.y.saturating_add(in_body.height)
                                {
                                    frame_state::FrameInput::admit_command_to(
                                        &mut runtime.frame.input.last_admitted_command,
                                        &mut runtime.frame.input.interaction_timing,
                                        command,
                                    );
                                    interaction_context::command(
                                        command,
                                        runtime.navigation.telemetry_path(),
                                    );
                                    if let Some(mark) = try_io!('turn, preview.pointer(
                                        &mut runtime.navigation,
                                        command,
                                        mouse.row as usize,
                                        mouse.column as usize,
                                        serial,
                                    )) {
                                        preview.accept_point(&mut runtime.navigation, &mark);
                                        runtime.frame.input.overlay = Overlay::None;
                                    }
                                    break 'turn Ok(Redraw);
                                }
                            } else if runtime.frame.input.overlay.is_none()
                                && try_io!('turn, entry_preview_pointer(runtime, command, mouse, serial))
                            {
                                break 'turn Ok(Continue);
                            }
                        }
                        if runtime.frame.input.overlay.is_none()
                            && runtime.navigation.source_view.is_none()
                            && runtime.navigation.app.entries.is_some()
                            && mouse.row as usize
                                != runtime.frame.display.presented.rects.modeline.y
                        {
                            runtime.activate_key_modes();
                            let (changed, root) = early_entry.unwrap_or_else(|| {
                                entry_pointer::dispatch_with_root(
                                    &mut runtime.navigation,
                                    &mut runtime.frame.input.keymap,
                                    runtime.frame.display.presented,
                                    runtime.frame.display.presenter.presented_serial(),
                                    mouse,
                                )
                            });
                            runtime.frame.display.redraw |= changed;
                            if changed {
                                runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
                            }
                            if let Some((root, enter_directory)) = root {
                                pending_entries =
                                    start_entry_directory(runtime, root, enter_directory);
                                runtime.frame.display.redraw = true;
                            }
                            break 'turn Ok(Continue);
                        }
                        if matches!(routed.target, window::MouseTarget::Companion(_))
                            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && mouse.modifiers.contains(KeyModifiers::CONTROL)
                            && !runtime.frame.input.overlay.is_menu()
                        {
                            // A pending redraw means this event's screen coordinates no
                            // longer identify the tree rows the user saw. Consume the
                            // gesture before focus or selection changes, then present the
                            // current tree before accepting another click.
                            if runtime.frame.display.redraw {
                                break 'turn Ok(Continue);
                            }
                            let command = runtime.frame.input.keymap.mouse_command_for(
                                runtime.navigation.major_mode(),
                                &[KeyMode::Tree],
                                keymap::PointerArea::OutlineTree,
                                routed.event,
                            );
                            let binding = if command == Some(ViewCommand::SelectAndHideTree) {
                                window::companion_node_click(
                                    companion_view(&mut runtime.navigation),
                                    routed.event,
                                    runtime.frame.display.presented.body_input(routed.target),
                                )
                            } else {
                                None
                            };
                            if let Some(binding) = binding {
                                runtime.admit_owned_command(ViewCommand::SelectAndHideTree);
                                select_input_window(
                                    &mut runtime.frame.selection,
                                    window::MouseTarget::Window(
                                        runtime.frame.display.presented.window,
                                    ),
                                    &mut runtime.frame.input.keymap,
                                    &mut runtime.frame.input.which_key_due,
                                    &mut runtime.frame.input.which_key_visible,
                                );
                                window::run_companion_mouse(
                                    companion_view(&mut runtime.navigation),
                                    binding,
                                );
                                runtime.frame.display.redraw = true;
                            }
                            // An empty or stale Ctrl-click must not become an ordinary
                            // companion click that focuses or toggles the tree.
                            break 'turn Ok(Continue);
                        }
                        runtime.overlay_motion(routed);
                        if matches!(routed.target, window::MouseTarget::Window(_))
                            && runtime
                                .frame
                                .display
                                .presented
                                .body_input(routed.target)
                                .is_some_and(|body| {
                                    body.contains(mouse.column as usize, mouse.row as usize)
                                })
                            && runtime.navigation.app.viewport_preview.is_none()
                            && !runtime.frame.display.presented.tree
                            && !runtime.frame.input.overlay.is_menu()
                        {
                            if let Some(witness) = runtime
                                .navigation
                                .position_witness(runtime.frame.display.presented)
                            {
                                if !runtime.frame.display.canvas.positions.current(&witness) {
                                    break 'turn Ok(Redraw);
                                }
                            }
                        }
                        if matches!(routed.target, window::MouseTarget::Companion(_))
                            && !runtime.frame.input.overlay.is_menu()
                        {
                            if matches!(mouse.kind, MouseEventKind::Down(_))
                                && companion_view(&mut runtime.navigation).tree_focused()
                            {
                                pointer_context::owner(
                                    runtime.navigation.major_mode(),
                                    runtime.navigation.telemetry_path(),
                                );
                                interaction_context::disposition(
                                crate::event_trace::InputDispositionKind::HandledByLegacyHandler,
                                Some("focused-outline-pointer"),
                            );
                                interaction_context::implementation(keymap::Mode::Tree.name());
                            }
                            if let Some(binding) = window::inactive_companion_mouse_in(
                                companion_view(&mut runtime.navigation),
                                routed.event,
                                runtime.frame.display.presented.body_input(routed.target),
                            ) {
                                runtime.admit_owned_command(binding.command);
                                interaction_context::implementation(keymap::Mode::Tree.name());
                                let target = if binding.command == ViewCommand::ToggleTree {
                                    routed.target
                                } else {
                                    window::MouseTarget::Window(
                                        runtime.frame.display.presented.window,
                                    )
                                };
                                select_input_window(
                                    &mut runtime.frame.selection,
                                    target,
                                    &mut runtime.frame.input.keymap,
                                    &mut runtime.frame.input.which_key_due,
                                    &mut runtime.frame.input.which_key_visible,
                                );
                                window::run_companion_mouse(
                                    companion_view(&mut runtime.navigation),
                                    binding,
                                );
                                break 'turn Ok(Redraw);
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
                            runtime
                                .frame
                                .input
                                .wheel_target(target, &mut runtime.navigation.pace);
                        }
                        if !runtime.frame.input.overlay.is_menu() && routed.target.focus().is_some()
                        {
                            let tree = matches!(routed.target, window::MouseTarget::Companion(_));
                            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                                window::focus_companion(
                                    companion_view(&mut runtime.navigation),
                                    tree,
                                    false,
                                );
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
                    if runtime.navigation.pending_source_open.is_some()
                        && cancels_pending_open(&input)
                    {
                        let cancelled = runtime
                            .navigation
                            .pending_source_open
                            .take()
                            .unwrap()
                            .cancelled_status();
                        runtime.frame.echo.notice =
                            Some((cancelled, Some(Instant::now() + Duration::from_secs(2))));
                        break 'turn Ok(Redraw);
                    }
                    // A step still being prepared when `[` or `]` arrives: the next step
                    // continues from it, so held or repeated keys walk on.
                    let mut cancelled_step = None;
                    let mut cancelled_mode_toggle = false;
                    if pending_visit.is_some() && input_orchestration::cancels_pending_visit(&input)
                    {
                        let PendingVisit { saved, route, .. } = pending_visit.take().unwrap();
                        if route == Return::Step {
                            cancelled_step = Some((saved.path.clone(), saved.revision.clone()));
                        }
                        cancelled_mode_toggle = route == Return::ModeToggle;
                        runtime.navigation.restore_return(saved, route);
                    }
                    if let Overlay::FileInfo(info) = &mut runtime.frame.input.overlay {
                        if matches!(input, Event::Mouse(_)) {
                            pointer_context::capture_frame(
                                runtime.frame.display.presented,
                                runtime.frame.display.presenter.presented_serial(),
                                crate::event_trace::PointerRegion::Popup,
                            );
                        }
                        interaction_context::legacy_handler(
                            "file-info",
                            runtime.navigation.telemetry_path(),
                        );
                        let action = info.handle(&input);
                        match action {
                            FileInfoAction::Keep => {}
                            FileInfoAction::Skin(skin) => {
                                runtime.frame.echo.notice = Some((
                                    format!("File info skin: {skin}"),
                                    Some(Instant::now() + Duration::from_secs(2)),
                                ));
                            }
                            FileInfoAction::Close => runtime.frame.input.overlay = Overlay::None,
                        }
                        break 'turn Ok(Redraw);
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
                                    runtime.navigation.source_view.is_none()
                                        && runtime.navigation.app.explicit_preview(),
                                ),
                                &[],
                            );
                            let resolved = runtime.frame.input.keymap.feed(key);
                            interaction_context::resolved_keymap(&runtime.frame.input.keymap);
                            interaction_context::key_resolution(resolved);
                            match resolved {
                                KeyResolution::Command(command) => {
                                    frame_state::FrameInput::admit_command_to(
                                        &mut runtime.frame.input.last_admitted_command,
                                        &mut runtime.frame.input.interaction_timing,
                                        command,
                                    );
                                    interaction_context::command(
                                        command,
                                        runtime.navigation.telemetry_path(),
                                    );
                                    Some(command)
                                }
                                _ => None,
                            }
                        });
                        match response {
                            ConfirmResponse::Answer(answer) => {
                                if let Some(confirmation) =
                                    runtime.frame.input.overlay.take_confirmation()
                                {
                                    settle_confirmation(
                                        &mut runtime.navigation,
                                        &mut runtime.messages,
                                        &mut runtime.openers,
                                        confirmation,
                                        answer,
                                    );
                                }
                                break 'turn Ok(Redraw);
                            }
                            ConfirmResponse::Keep => break 'turn Ok(Continue),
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
                        if mouse.kind == MouseEventKind::Moved {
                            let rect = runtime.frame.display.presented.rects.modeline;
                            let local_row = rect
                                .y
                                .saturating_sub(runtime.frame.display.presented.rects.total.y);
                            let command = runtime.frame.input.keymap.mouse_command_for(
                                runtime.navigation.major_mode(),
                                &[],
                                keymap::PointerArea::ModelineFilename,
                                mouse,
                            );
                            let column = (mouse.row as usize == local_row
                                && command == Some(ViewCommand::ModelineHoverPath))
                            .then_some(mouse.column as usize);
                            if let Some(cache) = runtime.navigation.window_mut().modeline_cache() {
                                runtime.frame.display.redraw |= cache.hover_at(column);
                            }
                        }
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && mouse_target == Some(runtime.frame.display.presented.leaf_target())
                            && !runtime.frame.input.overlay.is_menu()
                        {
                            let modeline_row = runtime.frame.display.presented.rects.modeline.y
                                - runtime.frame.display.presented.rects.total.y;
                            let targeted = runtime
                                .navigation
                                .window_mut()
                                .modeline_cache()
                                .and_then(|cache| cache.target(mouse.column as usize))
                                .is_some();
                            let hit = targeted
                                || (runtime
                                    .navigation
                                    .window()
                                    .modeline_resource_path()
                                    .is_none()
                                    && modeline_filename_hit(
                                        runtime.navigation.window(),
                                        runtime.frame.display.presented.rects.modeline.width,
                                        mouse.row as usize,
                                        mouse.column as usize,
                                        modeline_row,
                                    ));
                            if hit && mouse.row as usize == modeline_row {
                                // Chrome belongs to the clicked window, outside its
                                // query's minibuffer map. Use ordinary named dispatch.
                                runtime.frame.input.keymap.cancel();
                                deferred_named = runtime.frame.input.keymap.mouse_command_for(
                                    runtime.navigation.major_mode(),
                                    &[],
                                    keymap::PointerArea::ModelineFilename,
                                    mouse,
                                );
                            }
                        }
                    }
                    event_input = Some(input);
                    (
                        mouse_target,
                        cancelled_step,
                        cancelled_mode_toggle,
                        pending_redraw,
                    )
                } else {
                    (None, None, false, runtime.frame.display.redraw)
                };
            // Some overlays consume the event before ordinary command execution.
            // Resolve once while their maps and pre-mutation owner are still active;
            // later dispatch reuses this result rather than feeding the key again.
            let (overlay_resolution, overlay_insertion_admitted) =
                if runtime.frame.input.overlay.is_menu() && deferred_named.is_none() {
                    runtime.activate_key_modes();
                    let resolution = event_input.as_ref().and_then(|event| match event {
                        Event::Key(key) if key.kind != KeyEventKind::Release => {
                            Some(runtime.frame.input.resolve_key(*key, from_deferred))
                        }
                        Event::Paste(_) => Some(runtime.frame.input.keymap.feed_paste()),
                        _ => None,
                    });
                    let insertion_owner = runtime.frame.input.overlay.key_mode();
                    let admitted = resolution.is_some_and(|resolution| {
                        admit_overlay_insertion(runtime, resolution, insertion_owner)
                    });
                    (resolution, admitted)
                } else {
                    (None, false)
                };
            let overlay_command = match overlay_resolution {
                Some(KeyResolution::Command(command)) => Some(command),
                _ => None,
            };
            let palette_command =
                if early_overlay_consumes(overlay_resolution, event_input.as_ref()) {
                    if let Some(mut palette) = runtime.frame.input.overlay.take_command_palette() {
                        if let Some(command) = overlay_command {
                            if !overlay_insertion_admitted {
                                runtime.admit_owned_command(command);
                            }
                            interaction_context::implementation(KeyMode::CommandPalette.name());
                        } else {
                            interaction_context::legacy_handler(
                                "command-palette",
                                runtime.navigation.telemetry_path(),
                            );
                        }
                        let action = palette.handle_command(
                            event_input.as_ref().expect("palette input is an event"),
                            overlay_command,
                            &mut runtime.navigation.app,
                            &mut runtime.navigation.source_view,
                            runtime.frame.display.requested.height,
                            runtime.frame.display.presented,
                        );
                        match action {
                            PaletteAction::Keep => {
                                runtime.frame.input.overlay = Overlay::CommandPalette(palette);
                                break 'turn Ok(Redraw);
                            }
                            PaletteAction::Cancel => {
                                break 'turn Ok(Redraw);
                            }
                            PaletteAction::Run(command) => {
                                if !palette.accepts(command, &command_context(runtime)) {
                                    runtime
                                        .navigation
                                        .echo("Command is no longer available here".to_owned());
                                    break 'turn Ok(Redraw);
                                }
                                interaction_context::trigger(ViewCommand::MenuAccept);
                                Some(command)
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
            runtime.activate_key_modes();
            let mut picker_command = None;
            let mut admitted_scroll = false;
            let keyed_origin = if palette_command.is_none() && deferred_named.is_none() {
                event_input.as_ref().and_then(|event| match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => Some(*key),
                    _ => None,
                })
            } else {
                None
            };
            let command_origin = if palette_command.is_some() {
                Some(CommandOrigin::Palette)
            } else if deferred_named.is_some() {
                Some(CommandOrigin::Internal)
            } else {
                keyed_origin.map(CommandOrigin::Key)
            };
            match command_origin {
                None => {}
                Some(command_origin) => {
                    let original_key = match command_origin {
                        CommandOrigin::Key(key) => Some(key),
                        CommandOrigin::Palette | CommandOrigin::Internal => None,
                    };
                    let physical_page_command = original_key.and_then(|key| {
                        if !key.modifiers.is_empty() {
                            return None;
                        }
                        match key.code {
                            KeyCode::PageDown => Some(ViewCommand::HalfPageDown),
                            KeyCode::PageUp => Some(ViewCommand::HalfPageUp),
                            _ => None,
                        }
                    });
                    if !from_deferred
                        && runtime.frame.input.which_key_visible
                        && runtime.frame.input.overlay.is_none()
                        && runtime.navigation.window().minibuffer_prompt().is_none()
                    {
                        if let Some(key) = original_key {
                            if let Some((command, evidence)) =
                                runtime.frame.input.keymap.which_key_resolution(key)
                            {
                                if runtime.frame.display.prefix_menu.command(command) {
                                    interaction_context::resolution(Some(evidence));
                                    runtime.frame.input.admit_command(command);
                                    interaction_context::command(
                                        command,
                                        runtime.navigation.telemetry_path(),
                                    );
                                    break 'turn Ok(Redraw);
                                }
                            }
                        }
                    }
                    if from_deferred
                        && (deferred_named.is_some()
                            || runtime.frame.input.deferred_command.is_some())
                    {
                        if let Some(service) = &mut runtime.frontend {
                            service.dispatched();
                        }
                    }
                    let mut resolution = if let Some(command) = deferred_named.or(palette_command) {
                        KeyResolution::Command(command)
                    } else if let Some(resolution) = overlay_resolution {
                        resolution
                    } else {
                        runtime
                            .frame
                            .input
                            .resolve_key(original_key.expect("key command"), from_deferred)
                    };
                    if runtime.navigation.primary.pick_invocation.is_some() {
                        if let KeyResolution::Command(command) = resolution {
                            if !command.standalone_pick_allowed() {
                                runtime
                                    .navigation
                                    .echo("This command is unavailable during picking".to_owned());
                                break 'turn Ok(Redraw);
                            }
                            resolution = match command {
                                ViewCommand::PickerCancel => {
                                    KeyResolution::Command(ViewCommand::BuryBuffer)
                                }
                                _ => resolution,
                            };
                        }
                    }
                    if let KeyResolution::Command(command) = resolution {
                        // The asynchronous snapshot reply continues the original
                        // command; it is not a new admitted interaction.
                        let snapshot_reply = command == ViewCommand::InteractionStats
                            && runtime.frame.input.interaction_timing.snapshot_ready;
                        let already_admitted =
                            overlay_insertion_admitted && command == ViewCommand::InputSelfInsert;
                        let repeated = !snapshot_reply
                            && !already_admitted
                            && runtime.frame.input.admit_command(command);
                        if !snapshot_reply && !already_admitted {
                            interaction_context::command(
                                command,
                                runtime.navigation.telemetry_path(),
                            );
                        }
                        if command == ViewCommand::RefreshInteractionStats {
                            if repeated {
                                runtime.navigation.recenter_current();
                                break 'turn Ok(Redraw);
                            }
                            runtime.navigation.app.recenter.reset();
                            if let Some(tree) = runtime.navigation.app.tree_cache.as_mut() {
                                tree.recenter.reset();
                            }
                            runtime.frame.input.snapshot_refresh_pending = true;
                            resolution = KeyResolution::Command(ViewCommand::InteractionStats);
                        }
                    }
                    runtime.frame.input.which_key_visible = false;
                    runtime.frame.input.which_key_due = matches!(resolution, KeyResolution::Prefix)
                        .then(|| Instant::now() + WHICH_KEY_DELAY);
                    if resolution == KeyResolution::Command(ViewCommand::ZoxideJump) {
                        open_zoxide_menu(runtime, String::new(), false);
                        break 'turn Ok(Continue);
                    }
                    if let Some(mut menu) = runtime.frame.input.overlay.take_zoxide() {
                        let action = match resolution {
                            KeyResolution::Command(command) => {
                                menu.command(command, original_key.expect("zoxide key"))
                            }
                            _ => zoxide::Action::Keep,
                        };
                        if finish_zoxide_menu(menu, action, runtime, &mut pending_entries) {
                            break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
                        }
                        break 'turn Ok(Redraw);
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
                                break 'turn Ok(runtime
                                    .request_quit(Instant::now(), User)
                                    .user_turn());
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
                                && matches!(
                                    command,
                                    ViewCommand::BuryBuffer | ViewCommand::KillBuffer
                                )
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
                                    break 'turn Ok(Exit(outcome));
                                }
                                break 'turn Ok(Redraw);
                            }
                            if command == ViewCommand::PickerMode
                                && runtime.navigation.primary.pick_invocation.is_some()
                            {
                                runtime.navigation.echo(
                                    "Collection policy belongs to this picker invocation"
                                        .to_owned(),
                                );
                                break 'turn Ok(Continue);
                            }
                            if command == ViewCommand::PickerMode {
                                if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                                    entries.dirty |= entry_view::ENTRY_COLLECTION;
                                    runtime.frame.optional_dirty |=
                                        frame_state::PREVIEW_READY_DIRTY;
                                }
                                runtime.navigation.toggle_selection();
                                break 'turn Ok(Redraw);
                            }
                            if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                                if entries.selection_command(
                                    command,
                                    runtime.navigation.primary.selection_session.as_mut(),
                                ) {
                                    runtime.frame.optional_dirty |= entries.frame_work();
                                    break 'turn Ok(Redraw);
                                }
                            }
                            let action = runtime
                                .navigation
                                .app
                                .entries
                                .as_mut()
                                .map(|entries| {
                                    if let Some(Event::Mouse(mouse)) = event_input {
                                        if let Some(action) = entries
                                            .modeline_pointer_action(command, mouse.column as usize)
                                        {
                                            return action;
                                        }
                                    }
                                    match original_key {
                                        Some(key) => entries.command(command, key),
                                        None => entries.named_command(command),
                                    }
                                })
                                .unwrap_or(entry_view::Action::Pass);
                            if let Some(entries) = runtime.navigation.app.entries.as_ref() {
                                runtime.frame.optional_dirty |= entries.frame_work();
                            }
                            let enter_directory =
                                matches!(action, entry_view::Action::EnterDirectory(_));
                            match action {
                                entry_view::Action::Pass => {}
                                entry_view::Action::Handled => {
                                    break 'turn Ok(Redraw);
                                }
                                entry_view::Action::NoMatch => {
                                    search_ui::report_no_match(&mut runtime.navigation);
                                    break 'turn Ok(Redraw);
                                }
                                entry_view::Action::Root(root)
                                | entry_view::Action::EnterDirectory(root) => {
                                    pending_entries =
                                        start_entry_directory(runtime, root, enter_directory);
                                    break 'turn Ok(Redraw);
                                }
                                entry_view::Action::RetryLauncher(launch, policy) => {
                                    runtime.cancel_entry_acceptance();
                                    pending_entries = launch.retry(
                                        &mut runtime.navigation,
                                        policy,
                                        runtime.frame.display.requested,
                                    );
                                    break 'turn Ok(Redraw);
                                }
                                entry_view::Action::ToggleRoot => {
                                    runtime.cancel_entry_acceptance();
                                    match entry_view::Opening::toggle_root(
                                        &mut runtime.navigation,
                                        pending_entries.as_ref(),
                                        runtime.frame.display.requested,
                                    ) {
                                        Ok(Some(opening)) => pending_entries = Some(opening),
                                        Ok(None) => {}
                                        Err(message) => runtime.navigation.echo(message.to_owned()),
                                    }
                                    break 'turn Ok(Redraw);
                                }
                            }
                        }
                    }
                    if runtime.frame.input.overlay.is_none()
                        && matches!(
                            resolution,
                            KeyResolution::Command(_) | KeyResolution::Unbound
                        )
                    {
                        let command = match resolution {
                            KeyResolution::Command(command) => Some(command),
                            _ => None,
                        };
                        if let Some((owner, pending)) = pending_search_command_state(runtime) {
                            if (pending || runtime.frame.input.pending_search_command.is_some())
                                && runtime.frame.input.executing_search_command.is_none()
                                && search_command_needs_results(command, original_key)
                            {
                                runtime.frame.input.hold_search_command(
                                    owner,
                                    command.expect("only named search actions depend on results"),
                                    event_input.clone().unwrap_or_else(|| {
                                        Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))
                                    }),
                                    original_key.is_none(),
                                );
                                break 'turn Ok(Continue);
                            }
                        }
                        let handled = if let Some(view) = runtime.navigation.source_view.as_mut() {
                            view.search_input_command(command, original_key, None)
                        } else {
                            runtime
                                .navigation
                                .app
                                .search_input_command(command, original_key, None)
                        };
                        if handled {
                            if command.is_none() {
                                interaction_context::legacy_handler(
                                    "text-search",
                                    runtime.navigation.telemetry_path(),
                                );
                            }
                            let state = pending_search_command_state(runtime);
                            runtime
                                .frame
                                .input
                                .finish_search_command(state.map(|(owner, _)| owner));
                            runtime
                                .frame
                                .input
                                .release_search_command(state.map(|(owner, _)| owner), false);
                            break 'turn Ok(Redraw);
                        }
                    }
                    if runtime.frame.input.overlay.is_none()
                        && runtime.navigation.source_view.is_none()
                        && runtime.navigation.app.viewport_preview.is_some()
                    {
                        if let KeyResolution::Command(command) = resolution {
                            if command == ViewCommand::MenuCancel {
                                runtime.navigation.app.viewport_preview = None;
                                break 'turn Ok(Redraw);
                            }
                            if runtime.navigation.app.preview_command(command) {
                                break 'turn Ok(Redraw);
                            }
                            if matches!(command, ViewCommand::NextItem | ViewCommand::PreviousItem)
                            {
                                runtime.navigation.wait_for_stage(command, original_key);
                                break 'turn Ok(Continue);
                            }
                        }
                    }
                    match resolution {
                        KeyResolution::Prefix | KeyResolution::Undefined => {
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::Quit) => {
                            break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
                        }
                        KeyResolution::Command(command) if command.is_window_command() => {
                            if runtime.navigation.pending_source_open.is_some()
                                || pending_visit.is_some()
                            {
                                // The open lands in the window that asked for it.
                                runtime.frame.input.window_wait =
                                    Some(frame_state::WindowWait::Command(command, original_key));
                            } else if runtime.navigation.staging() {
                                // The window's stage lands first; later input waits.
                                runtime.navigation.wait_for_stage(command, original_key);
                            } else if runtime.run_window_command(command)
                                == frame_state::WindowChange::Refit
                            {
                                runtime.frame.input.deferred_event = Some(InputEvent::synthetic(
                                    runtime.frame.display.refit_event(),
                                ));
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::OpenProjectFile
                            | ViewCommand::OpenMarkedBuffer
                            | ViewCommand::FileInfo
                            | ViewCommand::LoadTheme
                            | ViewCommand::EnableTheme
                            | ViewCommand::DisableTheme
                            | ViewCommand::SetFrameRate),
                        ) => {
                            let window_order: Vec<_> = runtime.frame.window_order().collect();
                            if let Some(opened) = command_overlay(
                                command,
                                &mut runtime.navigation,
                                &root_path,
                                &recent_files,
                                &window_order,
                                runtime.frame.display.requested.height,
                                runtime.frame.display.frame_rate,
                            ) {
                                runtime.frame.input.overlay = opened;
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ModelineOpenPath) => {
                            if let Some(Event::Mouse(mouse)) = event_input {
                                let root = runtime
                                    .navigation
                                    .window_mut()
                                    .modeline_cache()
                                    .and_then(|cache| cache.target(mouse.column as usize))
                                    .map(|target| target.directory.clone());
                                if let Some(root) = root {
                                    runtime.cancel_entry_acceptance();
                                    pending_entries = segment_targets::open(
                                        &mut runtime.navigation,
                                        root,
                                        runtime.frame.display.requested,
                                    );
                                } else {
                                    run_major_mode_command(
                                        &mut runtime.navigation,
                                        crate::mode::launcher_mode(),
                                        runtime.frame.display.requested,
                                        &mut pending_entries,
                                        &mut pending_visit,
                                    );
                                }
                                runtime.frame.display.redraw = true;
                            }
                            break 'turn Ok(Continue);
                        }
                        KeyResolution::Command(ViewCommand::ModelineHoverPath) => {
                            break 'turn Ok(Continue)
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
                            break 'turn Ok(Redraw);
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
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::Execute) => {
                            if !runtime.frame.input.overlay.is_none() {
                                runtime
                                    .navigation
                                    .echo("Close the current prompt before M-x".to_owned());
                                break 'turn Ok(Redraw);
                            }
                            let palette = CommandPalette::for_context(
                                &runtime.frame.input.keymap,
                                &command_context(runtime),
                            );
                            palette.adjust_viewport(
                                &mut runtime.navigation.app,
                                &mut runtime.navigation.source_view,
                                runtime.frame.display.requested.height,
                            );
                            runtime.frame.input.overlay = Overlay::CommandPalette(palette);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) if command.is_survey() => {
                            survey::dispatch(
                                &mut runtime.navigation,
                                &mut runtime.frame.input.overlay,
                                command,
                                runtime.frame.display.requested,
                                &mut pending_visit,
                            );
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ClosePreview) => {
                            runtime.frame.display.redraw |=
                                runtime.navigation.app.close_explicit_preview();
                            break 'turn Ok(Continue);
                        }
                        KeyResolution::Command(ViewCommand::InspectAction) => {
                            if let Some(command) = runtime.navigation.app.prepared_button_at_point()
                            {
                                runtime.frame.input.deferred_command = Some(command);
                                runtime.frame.input.deferred_event = Some(InputEvent::synthetic(
                                    Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
                                ));
                                break 'turn Ok(Continue);
                            }
                            runtime.frame.display.redraw |=
                                runtime.navigation.app.inspect_action_at_point();
                            break 'turn Ok(Continue);
                        }
                        KeyResolution::Command(ViewCommand::OrgLinkPreviewMode) => {
                            runtime.navigation.app.toggle_link_preview();
                            break 'turn Ok(Redraw);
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
                                runtime.navigation.pending_source_open = Some(job);
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::OpenLinkOtherWindow) => {
                            if let Some(job) = run_org_enter_other(runtime, source) {
                                runtime.frame.echo.notice = None;
                                runtime.navigation.pending_source_open = Some(job);
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) if command.companion_action() => {
                            if !try_io!('turn, run_companion_command(
                                &mut runtime.navigation,
                                source,
                                target.as_ref(),
                                command,
                                runtime.frame.display.requested,
                                original_key,
                            )) && original_key.is_none()
                            {
                                runtime
                                    .navigation
                                    .echo("This command works only in core/tree-mode".to_owned());
                            }
                            break 'turn Ok(Redraw);
                        }
                        // Cursor admission retains the original key for held input.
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
                            cursor_dispatch::run(runtime, command, original_key);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command)
                            if command.changes_visibility()
                                && (command != ViewCommand::PopMark
                                    || !matches!(
                                        runtime.frame.input.overlay,
                                        Overlay::MarkPicker(_)
                                    ))
                                && runtime.frame.input.overlay.is_none()
                                && runtime
                                    .navigation
                                    .input_mode()
                                    .is_none_or(|mode| mode == KeyMode::Tree) =>
                        {
                            let remainder = run_visibility_command(
                                &mut runtime.navigation,
                                source,
                                target.as_ref(),
                                command,
                                runtime.frame.display.requested,
                                original_key,
                            );
                            if remainder == Some(ViewCommand::PopMark) {
                                run_pop_mark(
                                    &mut runtime.navigation,
                                    &mut pending_visit,
                                    runtime.frame.display.requested,
                                );
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) if command.changes_heading_display() => {
                            run_heading_display_command(&mut runtime.navigation, command);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) if command.changes_line_wrap() => {
                            line_wrap::dispatch(&mut runtime.navigation, command);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) if command.changes_fill_column() => {
                            fill_column::dispatch(
                                &mut runtime.navigation,
                                &mut runtime.frame.input.overlay,
                                command,
                            );
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ShowFileMarks) => {
                            show_mark_picker(runtime, source, MarkRing::Buffer);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ShowMarks) => {
                            show_mark_picker(runtime, source, MarkRing::Global);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::OrgAnchorBacklinks) => {
                            let link = runtime.navigation.app.anchor_link_span().map(|span| {
                                let hit = runtime.navigation.app.link_hit(span);
                                buffer::SelectedLink {
                                    anchor: hit.anchor,
                                    target: hit.target,
                                    prepared_offset: hit.prepared_offset,
                                }
                            });
                            if let Some(link) = link {
                                start_anchor_backlinks(runtime, link);
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::FindDefinition | ViewCommand::FindReferences),
                        ) => {
                            start_xref_search(runtime, command);
                            break 'turn Ok(Redraw);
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
                            let (line, column) =
                                runtime.navigation.source_view.as_ref().map_or_else(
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
                            let request = if (runtime.navigation.source_view.is_none()
                                && editor_origin.is_none())
                                || source_resource
                                    .as_ref()
                                    .is_some_and(|resource| !resource.has_physical_origin())
                            {
                                Err("This row has no source file position".to_owned())
                            } else if crate::paths::is_stdin_buffer(&location.path) {
                                Err("standard input has no file to edit".to_owned())
                            } else {
                                runtime.editor.start(external::editor::Request {
                                    path: location.path,
                                    line,
                                    column,
                                })
                            };
                            let status = match request {
                                Ok(()) => "Opening editor…".to_owned(),
                                Err(error) => format!("Editor open failed: {error}"),
                            };
                            set_echo(
                                &mut runtime.navigation.app,
                                runtime.navigation.source_view.as_mut(),
                                Some(status),
                            );
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::Suspend) => {
                            let stopped =
                                external::with_terminal_released(output, external::stop_self)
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
                            break 'turn Ok(Redraw);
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
                                Err(reason) => interaction_diagnostics::reject(
                                    runtime,
                                    ViewCommand::StoreLink,
                                    interaction_diagnostics::Reason::StoreLink(reason),
                                    reason,
                                    None,
                                ),
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::UpdateModeContent) => {
                            let result = runtime.navigation.request_mode_update();
                            set_echo(
                                &mut runtime.navigation.app,
                                runtime.navigation.source_view.as_mut(),
                                Some(result.message().to_owned()),
                            );
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::RecenterOrReload) => {
                            if let Some(visit) = runtime.navigation.recenter_or_reload(
                                runtime.frame.display.requested.width,
                                runtime.frame.display.requested.height,
                            ) {
                                runtime.navigation.settle(
                                    visit,
                                    Return::Reload,
                                    &mut pending_visit,
                                );
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ReloadBuffer) => {
                            if let Some(visit) = runtime.navigation.reload(
                                runtime.frame.display.requested.width,
                                runtime.frame.display.requested.height,
                            ) {
                                runtime.navigation.settle(
                                    visit,
                                    Return::Reload,
                                    &mut pending_visit,
                                );
                            } else {
                                runtime.navigation.recenter_current();
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::ToggleDamageOverlay) => {
                            let message = runtime.frame.display.presenter.cycle_damage();
                            runtime.navigation.echo(message.to_owned());
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::StartMemorySampling
                            | ViewCommand::StopMemorySampling),
                        ) => {
                            let on = command == ViewCommand::StartMemorySampling;
                            let message = match runtime
                                .frame
                                .input
                                .interaction_timing
                                .collector
                                .set_memory_sampling(on)
                            {
                                None => "Interaction statistics are not collected",
                                Some(true) if on => "Memory sampling is already on",
                                Some(false) if !on => "Memory sampling is already off",
                                Some(_) if on => {
                                    "Memory sampling started: about every 500 ms while idle"
                                }
                                Some(_) => "Memory sampling stopped",
                            };
                            runtime.navigation.echo(message.to_owned());
                            // Refresh a selected statistics window so its button follows.
                            if runtime.navigation.window_showing_resource(
                                Path::new(crate::mode::INTERACTION_STATS_PATH),
                                None,
                            ) == Some(runtime.navigation.selected_window_ref())
                            {
                                runtime.frame.input.deferred_command =
                                    Some(ViewCommand::InteractionStats);
                                runtime.frame.input.deferred_event = Some(InputEvent::synthetic(
                                    Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
                                ));
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(ViewCommand::DumpInteractionStats) => {
                            crate::event_trace::flush();
                            if let Some(sender) = runtime
                                .frame
                                .input
                                .interaction_timing
                                .collector
                                .dump_sender()
                            {
                                if let Err(error) = runtime.frame.interaction_dump.request(sender) {
                                    runtime.navigation.echo(error);
                                }
                            } else {
                                runtime.navigation.echo(
                                    "Interaction statistics request is already pending".to_owned(),
                                );
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::ShowLog
                            | ViewCommand::Help
                            | ViewCommand::InteractionStats),
                        ) => {
                            if command == ViewCommand::InteractionStats
                                && !std::mem::take(
                                    &mut runtime.frame.input.interaction_timing.snapshot_ready,
                                )
                            {
                                if let Some(target) = runtime.navigation.window_showing_resource(
                                    Path::new(crate::mode::INTERACTION_STATS_PATH),
                                    None,
                                ) {
                                    if target != runtime.navigation.selected_window_ref() {
                                        if runtime.navigation.staging() {
                                            runtime
                                                .navigation
                                                .wait_for_stage(command, original_key);
                                            break 'turn Ok(Continue);
                                        }
                                        if !runtime.select_window(target.window) {
                                            break 'turn Ok(Continue);
                                        }
                                    }
                                    // Reuse the same refresh barrier as C-l so input
                                    // queued after focus sees the requested snapshot.
                                    runtime.frame.input.snapshot_refresh_pending = true;
                                }
                                let accepted = runtime
                                    .frame
                                    .input
                                    .interaction_timing
                                    .capture(runtime.frame.display.requested.width);
                                runtime.frame.input.snapshot_refresh_pending &= accepted;
                                break 'turn Ok(Continue);
                            }
                            runtime.frame.input.snapshot_refresh_pending = false;
                            let session = session_data(
                                &runtime.messages,
                                &runtime.frame.input.keymap,
                                runtime.navigation.major_mode(),
                                &runtime.navigation_defaults,
                                runtime.frame.input.interaction_timing.snapshot.as_ref(),
                            );
                            runtime.navigation.open_generated(
                                Path::new(generated_path(command)),
                                &session,
                                runtime.frame.display.requested.width,
                                runtime.frame.display.requested.height,
                            );
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::KillBuffer | ViewCommand::BuryBuffer),
                        ) => {
                            if pending_visit.is_some() {
                                break 'turn Ok(Continue);
                            }
                            // In a split, `q` on a window's last buffer deletes
                            // the window, as `quit-window` does.
                            if command == ViewCommand::KillBuffer
                                && runtime.frame.selection.windows().len() > 1
                                && !runtime.navigation.has_kill_replacement()
                            {
                                if runtime.quit_window() == frame_state::WindowChange::Refit {
                                    runtime.frame.input.deferred_event = Some(
                                        InputEvent::synthetic(runtime.frame.display.refit_event()),
                                    );
                                }
                                break 'turn Ok(Continue);
                            }
                            let session = session_data(
                                &runtime.messages,
                                &runtime.frame.input.keymap,
                                runtime.navigation.major_mode(),
                                &runtime.navigation_defaults,
                                runtime.frame.input.interaction_timing.snapshot.as_ref(),
                            );
                            let visit = if command == ViewCommand::KillBuffer {
                                runtime
                                    .navigation
                                    .kill_buffer(
                                        &session,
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
                                            runtime
                                                .frame
                                                .input
                                                .interaction_timing
                                                .snapshot
                                                .as_ref(),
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
                                    break 'turn Ok(runtime
                                        .request_quit(Instant::now(), User)
                                        .user_turn());
                                }
                                break 'turn Ok(Redraw);
                            };
                            runtime.navigation.pending_source_open = None;
                            runtime.navigation.settle(visit, route, &mut pending_visit);
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::PreviousBuffer | ViewCommand::NextBuffer),
                        ) => {
                            let session = session_data(
                                &runtime.messages,
                                &runtime.frame.input.keymap,
                                runtime.navigation.major_mode(),
                                &runtime.navigation_defaults,
                                runtime.frame.input.interaction_timing.snapshot.as_ref(),
                            );
                            if let Some(visit) = runtime.navigation.step_buffer(
                                command == ViewCommand::PreviousBuffer,
                                cancelled_step.as_ref(),
                                &session,
                                runtime.frame.display.requested.width,
                                runtime.frame.display.requested.height,
                            ) {
                                // A return supersedes a link still opening.
                                runtime.navigation.pending_source_open = None;
                                runtime
                                    .navigation
                                    .settle(visit, Return::Step, &mut pending_visit);
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(
                            command @ (ViewCommand::Start | ViewCommand::End),
                        ) => {
                            if let Some(view) = runtime.navigation.source_view.as_mut() {
                                view.named_input_command(command);
                            } else {
                                runtime.navigation.app.named_input_command(command);
                            }
                            break 'turn Ok(Redraw);
                        }
                        KeyResolution::Command(command) => {
                            let owner_input = runtime.frame.input.overlay.is_none()
                                && runtime
                                    .navigation
                                    .input_mode()
                                    .is_none_or(|mode| mode == KeyMode::Tree)
                                || runtime.frame.input.overlay.is_none()
                                    && command == ViewCommand::SearchHeadings;
                            if owner_input
                                && command == ViewCommand::UpHeading
                                && try_io!('turn, widen_partial_zoom_command(
                                    &mut runtime.navigation,
                                    source,
                                    target.as_ref(),
                                    command,
                                    runtime.frame.display.requested.width,
                                    runtime.frame.display.requested.height,
                                ))
                            {
                                break 'turn Ok(Redraw);
                            }
                            let physical_page = physical_page_command == Some(command)
                                && runtime.navigation.input_mode().is_none();
                            if physical_page {
                                admitted_scroll = true;
                            }
                            if owner_input && !physical_page {
                                let handled =
                                    if let Some(view) = runtime.navigation.source_view.as_mut() {
                                        view.named_input_command(command)
                                    } else {
                                        runtime.navigation.app.named_input_command(command)
                                    };
                                if handled {
                                    break 'turn Ok(Redraw);
                                }
                            }
                            if original_key.is_none() {
                                if command.identity().mode.is_some() {
                                    let name = command.identity().render(NameDisplay::Qualified);
                                    let mode = command.identity().mode.map_or_else(
                                        || "its mode".to_owned(),
                                        |mode| mode.name().render(NameDisplay::Qualified),
                                    );
                                    runtime
                                        .navigation
                                        .echo(format!("{name} works only in {mode}"));
                                }
                                break 'turn Ok(Redraw);
                            }
                        }
                        KeyResolution::Unbound if runtime.frame.input.overlay.is_none() => {
                            break 'turn Ok(Continue)
                        }
                        KeyResolution::Unbound => {}
                    }
                }
            }
            let input = match event_input {
                Some(input) => input,
                None => break 'turn Ok(Continue),
            };
            if !runtime.frame.input.overlay.is_menu() && !runtime.frame.input.has_deferred_input() {
                if let Some(burst) = ScrollBurst::from_event(&input)
                    .filter(|burst| admitted_scroll || burst.wheel_direction().is_some())
                {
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
                        let count = try_io!('turn, collect_scroll_burst(
                            burst,
                            &mut runtime.frame.input,
                            runtime.frame.display.presented,
                            mouse_target,
                        ));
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
                                    // The burst holds only ticks over this target.
                                    let target = mouse_target.filter(|target| {
                                        !matches!(target, window::MouseTarget::Frame(_))
                                    });
                                    runtime.frame.input.wheel_amount(
                                        target,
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
                            window_motion(&mut runtime.navigation)
                                .apply_scroll_burst(burst, amount);
                            window::synchronize_companion(companion_view(&mut runtime.navigation));
                            break 'turn Ok(Redraw);
                        }
                    }
                }
            }
            if let Some(mut picker) = runtime.frame.input.overlay.take_xref() {
                if overlay_command.is_some() {
                    interaction_context::implementation(KeyMode::Xref.name());
                } else {
                    interaction_context::legacy_handler(
                        "xref-picker",
                        runtime.navigation.telemetry_path(),
                    );
                }
                if let Event::Resize(..) = &input {
                    picker.resize(
                        &mut runtime.navigation,
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    );
                }
                match picker.handle_command(input, overlay_command, runtime.frame.display.presented)
                {
                    XrefAction::Keep => {
                        picker.show_selection(
                            &mut runtime.navigation,
                            runtime.frame.display.requested.height,
                        );
                        runtime.frame.input.overlay = Overlay::Xref(picker);
                        break 'turn Ok(Redraw);
                    }
                    XrefAction::Cancel => {
                        picker.close(&mut runtime.navigation);
                        break 'turn Ok(Redraw);
                    }
                    XrefAction::Open(candidate) => {
                        runtime.navigation.clear_echo();
                        picker.close(&mut runtime.navigation);
                        if let Some(job) = open_location_choice(
                            runtime,
                            &candidate,
                            picker.origin_key(),
                            picker.query(),
                            None,
                        ) {
                            runtime.navigation.pending_source_open = Some(job);
                        }
                        break 'turn Ok(Redraw);
                    }
                }
            }
            if dispatch_paste_if_unowned(&input, runtime.frame.input.overlay.is_none(), |text| {
                dispatch_shared_paste(runtime, text)
            }) {
                break 'turn Ok(Continue);
            }
            if runtime.navigation.source_view.is_some()
                && !matches!(input, Event::Key(_))
                && !matches!(
                    runtime.frame.input.overlay,
                    Overlay::MarkPicker(_)
                        | Overlay::Zoxide(_)
                        | Overlay::FilePicker(_)
                        | Overlay::CommandPalette(_)
                        | Overlay::Choice(_)
                )
            {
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
                            break 'turn Ok(Redraw);
                        }
                    }
                }
                let pointer_point = match &input {
                    Event::Mouse(mouse)
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
                    {
                        cursor_dispatch::pointer_point(
                            runtime,
                            mouse.row as usize,
                            mouse.column as usize,
                        )
                    }
                    _ => None,
                };
                if let Some(point) = pointer_point.as_ref() {
                    pointer_context::capture(
                        runtime.frame.display.presented,
                        runtime.frame.display.presenter.presented_serial(),
                        crate::event_trace::PointerRegion::Contents,
                        Some(point.target.hit.byte),
                        None,
                    );
                    pointer_context::owner(
                        runtime.navigation.major_mode(),
                        runtime.navigation.telemetry_path(),
                    );
                }
                let pointer_moved = pointer_point.as_ref().is_some_and(|point| {
                    cursor_dispatch::point_changes_cell(
                        runtime.navigation.source_view.as_ref().unwrap(),
                        &runtime.frame.display.canvas.positions,
                        point,
                    )
                });
                if let Event::Mouse(mouse) = input {
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && runtime
                            .frame
                            .input
                            .keymap
                            .mouse_command(keymap::PointerArea::DocumentLink, mouse)
                            == Some(ViewCommand::OpenLinkOtherWindow)
                    {
                        let hit = mouse_target.and_then(|target| {
                            buffer::PresentedLinks::presented_link(
                                runtime.navigation.source_view.as_ref().unwrap(),
                                mouse,
                                runtime.frame.display.presented,
                                target,
                            )
                        });
                        if let Some(link) = hit {
                            pointer_context::capture(
                                runtime.frame.display.presented,
                                runtime.frame.display.presenter.presented_serial(),
                                crate::event_trace::PointerRegion::Link,
                                link.prepared_offset,
                                None,
                            );
                            pointer_context::owner(
                                runtime.navigation.major_mode(),
                                runtime.navigation.telemetry_path(),
                            );
                            pointer_context::target(Path::new(&link.target));
                            runtime
                                .frame
                                .input
                                .admit_command(ViewCommand::OpenLinkOtherWindow);
                            interaction_context::command(
                                ViewCommand::OpenLinkOtherWindow,
                                runtime.navigation.telemetry_path(),
                            );
                            let origin = runtime
                                .navigation
                                .source_view
                                .as_ref()
                                .unwrap()
                                .link_path()
                                .to_owned();
                            if let Some(job) =
                                activate_source_link_other(runtime, &origin, &link.target)
                            {
                                runtime.frame.echo.notice = None;
                                runtime.navigation.pending_source_open = Some(job);
                            }
                            runtime.frame.display.redraw = true;
                        }
                        break 'turn Ok(Continue);
                    }
                }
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
                    pointer_context::capture(
                        runtime.frame.display.presented,
                        runtime.frame.display.presenter.presented_serial(),
                        crate::event_trace::PointerRegion::Link,
                        None,
                        None,
                    );
                    pointer_context::owner(
                        runtime.navigation.major_mode(),
                        runtime.navigation.telemetry_path(),
                    );
                    pointer_context::target(Path::new(&link));
                    runtime
                        .frame
                        .input
                        .admit_command(ViewCommand::MouseFollowLink);
                    interaction_context::command(
                        ViewCommand::MouseFollowLink,
                        runtime.navigation.telemetry_path(),
                    );
                    if let Some(job) = activate_source_link(
                        &mut runtime.navigation,
                        &mut runtime.messages,
                        &mut runtime.frame.input.overlay,
                        &origin,
                        &link,
                        external,
                        runtime.frame.display.requested,
                    ) {
                        runtime.frame.echo.notice = None;
                        runtime.navigation.pending_source_open = Some(job);
                        break 'turn Ok(Redraw);
                    }
                    break 'turn Ok(Redraw);
                } else if close && pending_visit.is_none() {
                    // The view's close key invokes the same kill operation as `q`.
                    let session = session_data(
                        &runtime.messages,
                        &runtime.frame.input.keymap,
                        runtime.navigation.major_mode(),
                        &runtime.navigation_defaults,
                        runtime.frame.input.interaction_timing.snapshot.as_ref(),
                    );
                    let Some(visit) = runtime.navigation.kill_buffer(
                        &session,
                        runtime.frame.display.requested.width,
                        runtime.frame.display.requested.height,
                    ) else {
                        break 'turn Ok(runtime.request_quit(Instant::now(), User).user_turn());
                    };
                    // A return supersedes a link still opening.
                    runtime.navigation.pending_source_open = None;
                    runtime
                        .navigation
                        .settle(visit, Return::Kill, &mut pending_visit);
                }
                break 'turn Ok(Redraw);
            }
            if let Some(mut prompt) = runtime.frame.input.overlay.take_text_prompt() {
                if !matches!(input, Event::Key(_) | Event::Mouse(_)) {
                    runtime.frame.input.overlay = Overlay::TextPrompt(prompt);
                } else {
                    interaction_context::legacy_handler(
                        "text-prompt",
                        runtime.navigation.telemetry_path(),
                    );
                    match prompt.handle(&input) {
                        TextPromptAction::Keep => {
                            runtime.frame.input.overlay = Overlay::TextPrompt(prompt);
                        }
                        TextPromptAction::Cancel => {
                            survey::prompt_cancelled(&mut runtime.navigation, prompt.purpose);
                            TextPrompt::close(
                                &mut runtime.navigation.app,
                                &mut runtime.navigation.source_view,
                            );
                        }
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
                    break 'turn Ok(Redraw);
                }
            }
            if let Some(mut list) = runtime.frame.input.overlay.take_choice_list() {
                if overlay_command.is_some() {
                    interaction_context::implementation(KeyMode::ChoiceList.name());
                } else {
                    interaction_context::legacy_handler(
                        "choice-list",
                        runtime.navigation.telemetry_path(),
                    );
                }
                runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
                if let Some(entries) = runtime.navigation.app.entries.as_mut() {
                    entries.dirty |= entry_view::ENTRY_DELIVERY;
                }
                let action = list.handle_command(
                    input,
                    overlay_command,
                    &mut runtime.navigation.app,
                    &mut runtime.navigation.source_view,
                    runtime.frame.display.requested.height,
                    runtime.frame.display.presented,
                );
                match action {
                    ChoiceAction::Keep => runtime.frame.input.overlay = Overlay::Choice(list),
                    ChoiceAction::Cancel => {}
                    ChoiceAction::Accept(entry) => {
                        let display = &mut runtime.frame.display;
                        let rate = display.frame_rate;
                        list.accept(
                            entry,
                            &mut choice_list::ChoiceEffects {
                                navigation: &mut runtime.navigation,
                                messages: &mut runtime.messages,
                                frame_rate: &mut display.frame_rate,
                                columns: display.surface.width,
                            },
                        );
                        // A new rate starts its cadence from this frame.
                        if display.frame_rate != rate {
                            display.last_frame = None;
                        }
                    }
                }
                break 'turn Ok(Redraw);
            }
            let picker_mode = runtime.frame.input.overlay.key_mode();
            if let Some(mut picker) = runtime.frame.input.overlay.take_file_picker() {
                if picker_command.is_none() && overlay_command.is_none() {
                    interaction_context::legacy_handler(
                        "file-picker",
                        runtime.navigation.telemetry_path(),
                    );
                } else if let Some(mode) = picker_mode {
                    interaction_context::implementation(mode.name());
                }
                let session = session_data(
                    &runtime.messages,
                    &runtime.frame.input.keymap,
                    runtime.navigation.major_mode(),
                    &runtime.navigation_defaults,
                    runtime.frame.input.interaction_timing.snapshot.as_ref(),
                );
                let picker_command = picker_command.or_else(|| {
                    (matches!(input, Event::Paste(_)) && overlay_insertion_admitted)
                        .then_some(ViewCommand::InputSelfInsert)
                });
                match picker.handle_command(
                    input,
                    picker_command.or(overlay_command),
                    &mut runtime.navigation,
                    &session,
                    runtime.frame.display.requested,
                    runtime.frame.display.presented,
                ) {
                    FilePickerAction::Keep => {
                        runtime.frame.input.overlay = Overlay::FilePicker(picker)
                    }
                    FilePickerAction::Closed => {}
                    FilePickerAction::Quit => {
                        if let Exit(outcome) =
                            runtime.request_quit(Instant::now(), User).user_turn()
                        {
                            break 'turn Ok(Exit(outcome));
                        }
                    }
                    FilePickerAction::Accepted { new_root } => {
                        if let Some(new_root) = new_root {
                            root_path = new_root;
                        }
                    }
                }
                break 'turn Ok(Redraw);
            }
            if let Some(picker) = runtime.frame.input.overlay.take_mark_picker() {
                if overlay_command.is_some() {
                    interaction_context::implementation(KeyMode::MarkSearch.name());
                } else {
                    interaction_context::legacy_handler(
                        "mark-picker",
                        runtime.navigation.telemetry_path(),
                    );
                }
                match picker.handle_command_in(
                    input,
                    overlay_command,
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
                        runtime.navigation.pending_source_open = None;
                        runtime
                            .navigation
                            .settle(visit, Return::MarkRing, &mut pending_visit);
                    }
                }
                break 'turn Ok(Redraw);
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
                    break 'turn Ok(Redraw);
                }
            }
            match input {
                Event::Key(_) => {}
                Event::Mouse(mouse) => {
                    let target =
                        mouse_target.expect("mouse input was routed against the presented frame");
                    let pointer_point = cursor_dispatch::pointer_point(
                        runtime,
                        mouse.row as usize,
                        mouse.column as usize,
                    );
                    if let Some(point) = pointer_point.as_ref() {
                        pointer_context::capture(
                            runtime.frame.display.presented,
                            runtime.frame.display.presenter.presented_serial(),
                            crate::event_trace::PointerRegion::Contents,
                            Some(point.target.hit.byte),
                            None,
                        );
                        pointer_context::owner(
                            runtime.navigation.major_mode(),
                            runtime.navigation.telemetry_path(),
                        );
                    }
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
                        if let Some(byte) = pointer_point
                            .as_ref()
                            .map(|point| point.target.hit.byte)
                            .filter(|byte| runtime.navigation.app.prepared_action(*byte).is_some())
                        {
                            if let Some(ViewCommand::InspectAction) = runtime
                                .frame
                                .input
                                .keymap
                                .mouse_command(keymap::PointerArea::PreparedAction, mouse)
                            {
                                // A button runs its named command as a key bound
                                // to that command would.
                                if let Some(command) = runtime.navigation.app.prepared_button(byte)
                                {
                                    runtime.frame.input.deferred_command = Some(command);
                                    runtime.frame.input.deferred_event =
                                        Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
                                            KeyCode::Null,
                                            KeyModifiers::NONE,
                                        ))));
                                    break 'turn Ok(Continue);
                                }
                                pointer_context::capture(
                                    runtime.frame.display.presented,
                                    runtime.frame.display.presenter.presented_serial(),
                                    crate::event_trace::PointerRegion::PreparedAction,
                                    Some(byte),
                                    runtime
                                        .navigation
                                        .app
                                        .prepared_action(byte)
                                        .map(|action| action.id.0),
                                );
                                pointer_context::owner(
                                    runtime.navigation.major_mode(),
                                    runtime.navigation.telemetry_path(),
                                );
                                runtime
                                    .frame
                                    .input
                                    .admit_command(ViewCommand::InspectAction);
                                interaction_context::command(
                                    ViewCommand::InspectAction,
                                    runtime.navigation.telemetry_path(),
                                );
                                if let Some(point) = pointer_point.clone() {
                                    cursor_dispatch::install_stop(
                                        &mut runtime.navigation.app,
                                        point,
                                        pointer_moved,
                                    );
                                }
                                runtime.frame.display.redraw |=
                                    runtime.navigation.app.inspect_action_at(byte);
                                break 'turn Ok(Continue);
                            }
                        }
                        if runtime.navigation.app.explicit_preview()
                            && pointer_point.as_ref().is_none_or(|point| {
                                runtime
                                    .navigation
                                    .app
                                    .prepared_action(point.target.hit.byte)
                                    .is_none()
                            })
                            && runtime
                                .frame
                                .display
                                .presented
                                .body_input(target)
                                .is_some_and(|body| {
                                    body.contains(mouse.column as usize, mouse.row as usize)
                                })
                            && runtime
                                .frame
                                .input
                                .keymap
                                .mouse_command(keymap::PointerArea::PreviewHost, mouse)
                                == Some(ViewCommand::ClosePreview)
                        {
                            runtime.frame.input.admit_command(ViewCommand::ClosePreview);
                            interaction_context::command(
                                ViewCommand::ClosePreview,
                                runtime.navigation.telemetry_path(),
                            );
                            runtime.frame.display.redraw |=
                                runtime.navigation.app.close_explicit_preview();
                        }
                        // A click is a position too: the hover follows it.
                        runtime.navigation.app.update_hover_in(
                            mouse,
                            runtime.frame.display.presented.body_input(target),
                        );
                        if let Some(link) = buffer::PresentedLinks::presented_link(
                            &runtime.navigation.app,
                            mouse,
                            runtime.frame.display.presented,
                            target,
                        ) {
                            let area = if link.anchor {
                                keymap::PointerArea::DocumentAnchor
                            } else {
                                keymap::PointerArea::DocumentLink
                            };
                            let command = runtime.frame.input.keymap.mouse_command(area, mouse);
                            pointer_context::capture(
                                runtime.frame.display.presented,
                                runtime.frame.display.presenter.presented_serial(),
                                if link.anchor {
                                    crate::event_trace::PointerRegion::Anchor
                                } else {
                                    crate::event_trace::PointerRegion::Link
                                },
                                link.prepared_offset,
                                None,
                            );
                            pointer_context::owner(
                                runtime.navigation.major_mode(),
                                runtime.navigation.telemetry_path(),
                            );
                            pointer_context::target(Path::new(&link.target));
                            if command == Some(ViewCommand::OrgAnchorBacklinks) {
                                runtime
                                    .frame
                                    .input
                                    .admit_command(ViewCommand::OrgAnchorBacklinks);
                                interaction_context::command(
                                    ViewCommand::OrgAnchorBacklinks,
                                    runtime.navigation.telemetry_path(),
                                );
                                start_anchor_backlinks(runtime, link);
                                break 'turn Ok(Redraw);
                            }
                            if !matches!(
                                command,
                                Some(
                                    ViewCommand::MouseFollowLink | ViewCommand::OpenLinkOtherWindow
                                )
                            ) {
                                break 'turn Ok(Continue);
                            }
                            runtime
                                .frame
                                .input
                                .admit_command(command.expect("admitted link command"));
                            interaction_context::command(
                                command.expect("admitted link command"),
                                runtime.navigation.telemetry_path(),
                            );
                            let activation = LinkActivation {
                                link: link.target,
                                prepared_offset: link.prepared_offset,
                                external: command == Some(ViewCommand::MouseFollowLink)
                                    && mouse.modifiers.contains(KeyModifiers::ALT),
                                pointer: Some((
                                    mouse,
                                    runtime.frame.display.presented.body_input(target),
                                )),
                            };
                            let job = if command == Some(ViewCommand::OpenLinkOtherWindow) {
                                activate_document_link_other(runtime, source, activation)
                            } else {
                                activate_document_link(
                                    &mut runtime.navigation,
                                    source,
                                    activation,
                                    &mut runtime.messages,
                                    &mut runtime.frame.input.overlay,
                                    runtime.frame.display.requested,
                                )
                            };
                            if let Some(job) = job {
                                runtime.frame.echo.notice = None;
                                runtime.navigation.pending_source_open = Some(job);
                            }
                            break 'turn Ok(Redraw);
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
                        let changed = runtime.navigation.app.tree_mouse_in(
                            mouse,
                            runtime.frame.display.presented.body_input(target),
                        );
                        window::synchronize_companion(&mut runtime.navigation.app);
                        changed || header_redraw
                    } else if !panel_input && runtime.navigation.app.viewport_preview.is_some() {
                        runtime.navigation.app.preview_mouse_in(
                            mouse,
                            runtime.frame.display.presented.body_input(target),
                        ) || header_redraw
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
                        // Input already carries the selected leaf's fit. Later
                        // queued resizes carry terminal sizes, so seed the batch
                        // with the frame surface rather than the leaf allocation.
                        let batch = try_io!('turn, coalesce_ready_resizes(
                            runtime.frame.display.surface.width as u16,
                            runtime.frame.display.surface.height as u16,
                            &mut runtime.frame.input.deferred_event,
                            &mut runtime.frame.input.interaction_timing,
                        ));
                        // The burst may have absorbed a wake's resize.
                        runtime.frame.optional_dirty |= frame_state::FALLBACK_RESULTS_DIRTY;
                        key_input::finish_resize_burst();
                        if output.inline() {
                            let (width, height) = try_io!('turn, output.size());
                            runtime.lay_out_windows(ScreenSize {
                                width: width as usize,
                                height: height as usize,
                            })
                        } else {
                            runtime.lay_out_windows(ScreenSize {
                                width: batch.width as usize,
                                height: batch.height as usize,
                            })
                        }
                    } else {
                        ScreenSize {
                            width: width as usize,
                            height: height as usize,
                        }
                    };
                    runtime.frame.display.requested = size;
                    let can_prepare = runtime.navigation.app.loading.is_none()
                        && runtime.navigation.stage_rx.is_none();
                    if preparation::fit_document(
                        &mut runtime.navigation.app,
                        &mut runtime.navigation.stage_rx,
                        size,
                    ) && can_prepare
                    {
                        runtime.frame.input.burst = 0;
                    }
                    runtime.frame.display.redraw = true;
                }
                _ => runtime.frame.display.redraw = false,
            }
            if let Some(previous_fold) = previous_fold {
                previous_fold.finish(&mut runtime.navigation);
            } else if !resizing
                && interaction_position(&runtime.navigation.app) != previous_position
            {
                runtime.navigation.fold_return = None;
            }
            runtime.frame.display.redraw |= pending_redraw;
            Ok(Continue)
        };
        if let Some(outcome) = turn?.apply(&mut runtime.frame.display.redraw) {
            return Ok(outcome);
        }
    }
}

#[cfg(test)]
mod tests;
