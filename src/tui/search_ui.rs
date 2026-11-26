//! Shared query editing, layout and painting rules for searches and pickers.

mod editing;
use crate::glyph_width::{glyph_len, visible_width};
use crate::position::Affinity;
use crate::provenance::Run;
pub(super) use editing::char_to_byte;
use editing::complete_search_word_at;
pub(super) use editing::{QueryEdit, edit_query, edit_query_command, insert_paste};

use super::{
    Orderless,
    canvas::{Patch, RowCanvas},
    window::{CandidateCapacity, QueryPromptRequest, ResponsivePolicy},
};

#[cfg(test)]
use super::{
    ScreenSize,
    window::{FrameLayout, PanelRequest},
};
use crate::faces;
use crate::position::SnapshotPosition;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;

pub(super) const PROMPT_STYLE: faces::FaceId = faces::SEARCH_PROMPT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SelectedBoundary {
    pub row: usize,
    pub byte: usize,
    pub affinity: Affinity,
}

pub(super) enum SearchFinish {
    Accepted(Option<SnapshotPosition>),
    Cancelled(Option<SnapshotPosition>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SearchKeyAction {
    Recenter,
    Cancel,
    Accept,
    Direction(i8),
    Endpoint(bool),
    Step { amount: isize, wrap: bool },
    Page(isize),
    Complete,
    Edit,
    EditCommand(crate::tui::keymap::Command),
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SearchTabAction {
    Complete,
    Step,
    Ignore,
}

/// Interpret a resolved command for an active search. Self-insertion takes
/// its character payload from the invoking key; other named input commands
/// never infer their meaning from that key.
pub(super) fn interpret_search_command(
    command: Option<crate::tui::keymap::Command>,
    key: Option<KeyEvent>,
    page_step: isize,
    tab_action: SearchTabAction,
) -> Option<SearchKeyAction> {
    use crate::tui::keymap::Command as C;
    let Some(command) = command else {
        return Some(if key.is_some_and(is_printable_search_key) {
            SearchKeyAction::Edit
        } else {
            SearchKeyAction::Ignore
        });
    };
    Some(match command {
        C::Recenter => SearchKeyAction::Recenter,
        C::MenuCancel | C::CancelTree => SearchKeyAction::Cancel,
        C::MenuAccept | C::AcceptTree => SearchKeyAction::Accept,
        C::IsearchForward => SearchKeyAction::Direction(1),
        C::IsearchReverse => SearchKeyAction::Direction(-1),
        C::MenuNext => SearchKeyAction::Step {
            amount: 1,
            wrap: false,
        },
        C::MenuPrevious => SearchKeyAction::Step {
            amount: -1,
            wrap: false,
        },
        C::MenuNextWrap => SearchKeyAction::Step {
            amount: 1,
            wrap: true,
        },
        C::MenuPreviousWrap => SearchKeyAction::Step {
            amount: -1,
            wrap: true,
        },
        C::SelectionStart => SearchKeyAction::Endpoint(false),
        C::SelectionEnd => SearchKeyAction::Endpoint(true),
        C::PageDown => SearchKeyAction::Page(page_step.saturating_mul(2)),
        C::HalfPageDown => SearchKeyAction::Page(page_step),
        C::HalfPageUp => SearchKeyAction::Page(page_step.saturating_neg()),
        C::IsearchCompleteWord if tab_action == SearchTabAction::Complete => {
            SearchKeyAction::Complete
        }
        C::InputSelfInsert
        | C::InputStart
        | C::InputEnd
        | C::InputBackwardChar
        | C::InputForwardChar
        | C::InputBackwardWord
        | C::InputForwardWord
        | C::InputDeleteWord
        | C::InputCapitalizeWord
        | C::InputLowercaseWord
        | C::InputUppercaseWord
        | C::InputKillLine
        | C::InputKillAll
        | C::InputKillBackwardWord
        | C::InputDeleteBackward
        | C::InputDeleteForward => SearchKeyAction::EditCommand(command),
        _ => return None,
    })
}

/// External menus use named commands exclusively; an absent command cannot
/// authorize either editing or a control operation from its physical key.
pub(super) fn interpret_menu_command(
    command: Option<crate::tui::keymap::Command>,
    rows: usize,
) -> SearchKeyAction {
    interpret_search_command(
        command,
        None,
        super::half_page(rows) as isize,
        SearchTabAction::Ignore,
    )
    .unwrap_or(SearchKeyAction::Ignore)
}

// Lend query fields to the shared applicator without per-menu adapter impls.
macro_rules! menu_action {
    ($menu:expr, $action:expr, $key:expr) => {
        $menu.apply_menu_action($action, |menu, command| {
            use $crate::tui::search_ui::{QueryEdit, edit_search_query};
            let changed = edit_search_query(
                &mut menu.query,
                &mut menu.input_cursor,
                Some(command),
                Some($key),
            ) == QueryEdit::Changed;
            if changed {
                menu.refresh();
            }
            changed
        })
    };
}
pub(super) use menu_action;

#[cfg(test)]
pub(super) use tests::menu_test_command;

fn is_printable_search_key(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(_))
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        && crate::tui::keymap::typed_char(key).is_some()
}

/// Actual insertion input; named invocation supplies no payload.
pub(super) enum QueryInsertion<'a> {
    Typed(KeyEvent),
    Paste(&'a str),
}

/// Shared insertion policy. Hosts own refresh and acceptance effects; paste
/// keeps the established control/newline sanitation of the query editor.
pub(super) fn insert_query(
    query: &mut String,
    cursor: &mut usize,
    payload: Option<QueryInsertion<'_>>,
) -> QueryEdit {
    SearchSession::insert_query(query, cursor, payload)
}

/// The single insertion implementation used by retained searches and other
/// query owners that share their editing policy.
impl SearchSession {
    pub(super) fn insert_query(
        query: &mut String,
        cursor: &mut usize,
        payload: Option<QueryInsertion<'_>>,
    ) -> QueryEdit {
        match payload {
            Some(QueryInsertion::Typed(key)) if is_printable_search_key(key) => {
                edit_query(query, cursor, key)
            }
            Some(QueryInsertion::Paste(text)) => insert_paste(query, cursor, text),
            _ => QueryEdit::Ignored,
        }
    }
}

/// Apply a named query edit or an unbound printable character through the
/// shared Unicode-aware editor. Unbound control and navigation keys are inert.
pub(super) fn edit_search_query(
    query: &mut String,
    cursor: &mut usize,
    command: Option<crate::tui::keymap::Command>,
    key: Option<KeyEvent>,
) -> QueryEdit {
    if let Some(command) =
        command.filter(|command| *command != crate::tui::keymap::Command::InputSelfInsert)
    {
        return edit_query_command(query, cursor, command);
    }
    insert_query(query, cursor, key.map(QueryInsertion::Typed))
}

/// One decoder for the active incremental-search key contract. Adapters
/// provide only their visible page size and the established Tab behavior.
pub(super) fn interpret_search_key(
    key: KeyEvent,
    page_step: isize,
    tab_action: SearchTabAction,
) -> SearchKeyAction {
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
        return SearchKeyAction::Recenter;
    }
    if (key.code == KeyCode::Esc && key.modifiers.is_empty())
        || (key.code == KeyCode::Char('g') && key.modifiers.contains(KeyModifiers::CONTROL))
    {
        return SearchKeyAction::Cancel;
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return SearchKeyAction::Accept;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('s') => return SearchKeyAction::Direction(1),
            KeyCode::Char('r') => return SearchKeyAction::Direction(-1),
            _ => {}
        }
    }
    if let Some(last) = selection_key_endpoint(key) {
        return SearchKeyAction::Endpoint(last);
    }
    if key.code == KeyCode::Tab && key.modifiers.is_empty() {
        return match tab_action {
            SearchTabAction::Complete => SearchKeyAction::Complete,
            SearchTabAction::Step => SearchKeyAction::Step {
                amount: 1,
                wrap: false,
            },
            SearchTabAction::Ignore => SearchKeyAction::Ignore,
        };
    }
    if let Some(direction) = page_key_direction(key) {
        return SearchKeyAction::Page(direction.saturating_mul(page_step));
    }
    if key.code == KeyCode::BackTab && key.modifiers.is_empty() {
        return SearchKeyAction::Step {
            amount: -1,
            wrap: false,
        };
    }
    if let Some(direction) = selection_key_direction(key) {
        return SearchKeyAction::Step {
            amount: direction,
            wrap: selection_key_wrap(key),
        };
    }
    SearchKeyAction::Edit
}

/// Immutable displayed-text proof supplied by the mode's prepared producer.
pub(super) trait SearchTextProducer {
    fn displayed_text(&self) -> &str;
    /// Classified correspondence for consumers of the same displayed text.
    fn displayed_runs(&self, _runs: &mut Vec<Run>) {}
    fn proved_row_start(&self) -> Option<SnapshotPosition>;
    fn proved_boundary(&self, byte: usize, affinity: Affinity) -> Option<SnapshotPosition>;
}

/// A bounded corpus view. It lends producer facts only; window effects stay
/// with the common isearch session and window primitives.
pub(super) trait SearchRows {
    type Producer<'a>: SearchTextProducer
    where
        Self: 'a;

    fn row_range(&self) -> std::ops::Range<usize>;
    fn producer(&mut self, row: usize, prove_boundaries: bool) -> Option<Self::Producer<'_>>;
    fn check(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn anchors_for_occurrence(
        &mut self,
        occurrence: SearchOccurrence,
    ) -> Option<(SnapshotPosition, SnapshotPosition)>
    where
        Self: Sized,
    {
        prove_occurrence(self, occurrence)
    }
}

pub(super) fn prove_occurrence(
    rows: &mut impl SearchRows,
    occurrence: SearchOccurrence,
) -> Option<(SnapshotPosition, SnapshotPosition)> {
    let producer = rows.producer(occurrence.row, true)?;
    prove_text_occurrence(&producer, occurrence)
}

pub(super) fn prove_text_occurrence(
    producer: &impl SearchTextProducer,
    occurrence: SearchOccurrence,
) -> Option<(SnapshotPosition, SnapshotPosition)> {
    if occurrence.start == occurrence.end {
        return producer
            .proved_row_start()
            .map(|position| (position.clone(), position));
    }
    producer
        .proved_boundary(occurrence.start, Affinity::Before)
        .zip(producer.proved_boundary(occurrence.end, Affinity::After))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RebuildPurpose {
    QueryEdit,
    ProjectionReplacement,
}

/// Common incremental-search state, including its independent row eligibility
/// cache. Hosts retain only their layout and fold checkpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SearchSession {
    pub query: String,
    pub input_cursor: usize,
    pub direction: i8,
    pub origin: Option<SnapshotPosition>,
    pub selected_anchors: Option<(SnapshotPosition, SnapshotPosition)>,
    pub occurrences: OccurrenceResults,
    candidate_query: String,
    candidate_rows: Vec<usize>,
    candidate_work: Vec<usize>,
}

impl Default for SearchSession {
    fn default() -> Self {
        Self {
            query: String::new(),
            input_cursor: 0,
            direction: 1,
            origin: None,
            selected_anchors: None,
            occurrences: OccurrenceResults::default(),
            candidate_query: String::new(),
            candidate_rows: Vec::new(),
            candidate_work: Vec::new(),
        }
    }
}

impl SearchSession {
    /// Classify result lines against the captured search origin, independently
    /// of occurrence traversal and the selected match. The origin line itself
    /// keeps the ordinary face, including occurrences on either side of point.
    pub(super) fn line_on_wrapped_side(&self, line: usize, origin_line: Option<usize>) -> bool {
        origin_line.is_some_and(|origin| {
            if self.direction < 0 {
                line > origin
            } else {
                line < origin
            }
        })
    }

    pub(super) fn new(
        query: String,
        input_cursor: usize,
        direction: i8,
        origin: Option<SnapshotPosition>,
    ) -> Self {
        Self {
            query,
            input_cursor,
            direction,
            origin,
            ..Self::default()
        }
    }

    pub(super) fn step(&mut self, amount: isize, wrap: bool) -> bool {
        self.occurrences.step(amount, wrap)
    }

    pub(super) fn edit(&mut self, key: KeyEvent) -> QueryEdit {
        edit_query(&mut self.query, &mut self.input_cursor, key)
    }

    pub(super) fn edit_input(
        &mut self,
        command: Option<crate::tui::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) -> QueryEdit {
        if let Some(text) = paste {
            return if command == Some(crate::tui::keymap::Command::InputSelfInsert) {
                Self::insert_query(
                    &mut self.query,
                    &mut self.input_cursor,
                    Some(QueryInsertion::Paste(text)),
                )
            } else {
                QueryEdit::Ignored
            };
        }
        edit_search_query(&mut self.query, &mut self.input_cursor, command, key)
    }

    pub(super) fn complete_selected_word(&mut self, text: &str) -> bool {
        let Some(occurrence) = self.occurrences.selected() else {
            return false;
        };
        self.complete_word(text, Some(occurrence.start))
    }

    pub(super) fn complete_selected_word_from<R: SearchRows>(&mut self, rows: &mut R) -> bool {
        let Some(occurrence) = self.occurrences.selected() else {
            return false;
        };
        let Some(producer) = rows.producer(occurrence.row, false) else {
            return false;
        };
        self.complete_word(producer.displayed_text(), Some(occurrence.start))
    }

    pub(super) fn complete_word(&mut self, text: &str, selected_start: Option<usize>) -> bool {
        let cursor = self.query[..self.input_cursor].chars().count();
        let selected_start = match selected_start {
            Some(start) => {
                let Some(prefix) = text.get(..start) else {
                    return false;
                };
                Some(prefix.chars().count())
            }
            None => None,
        };
        let Some(cursor) = complete_search_word_at(&mut self.query, cursor, text, selected_start)
        else {
            return false;
        };
        self.input_cursor = char_to_byte(&self.query, cursor);
        true
    }

    pub(super) fn rebuild_from<R: SearchRows>(
        &mut self,
        rows: &mut R,
        anchor: (usize, usize),
        purpose: RebuildPurpose,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<(), String> {
        permit.check()?;
        let previous = (purpose == RebuildPurpose::QueryEdit)
            .then(|| {
                self.occurrences
                    .selected()
                    .map(|occurrence| (occurrence.row, occurrence.start))
            })
            .flatten();
        self.occurrences.clear();
        self.selected_anchors = None;
        if self.query.is_empty() {
            self.candidate_query.clear();
            self.candidate_rows.clear();
            self.candidate_work.clear();
            return Ok(());
        }
        let matcher = Orderless::new(&self.query);
        if !matcher.errors().is_empty() {
            self.candidate_query.clear();
            self.candidate_rows.clear();
            self.candidate_work.clear();
            return Err(matcher.errors().join("; "));
        }
        self.candidate_work.clear();
        let narrowed = purpose == RebuildPurpose::QueryEdit
            && narrows_query(&self.candidate_query, &self.query);
        let row_range = rows.row_range();
        let row_count = if narrowed {
            self.candidate_rows.len()
        } else {
            row_range.len()
        };
        for index in 0..row_count {
            permit.check()?;
            rows.check()?;
            let row = if narrowed {
                self.candidate_rows[index]
            } else {
                row_range.start + index
            };
            if let Some(producer) = rows.producer(row, false)
                && self
                    .occurrences
                    .append_row(row, producer.displayed_text(), &matcher)
            {
                self.candidate_work.push(row);
            }
        }
        rows.check()?;
        std::mem::swap(&mut self.candidate_rows, &mut self.candidate_work);
        self.candidate_work.clear();
        self.candidate_query.clone_from(&self.query);
        self.occurrences
            .select_from(anchor.0, anchor.1, self.direction < 0);
        if let Some((row, start)) = previous
            && let Some(index) = self
                .occurrences
                .occurrences
                .iter()
                .position(|occurrence| occurrence.row == row && occurrence.start == start)
        {
            self.occurrences.select_physical(index);
        }
        Ok(())
    }

    pub(super) fn capture_selected_anchors<R: SearchRows>(&mut self, rows: &mut R) -> bool {
        let Some(selected) = self.occurrences.selected() else {
            self.selected_anchors = None;
            return false;
        };
        let anchors = rows.anchors_for_occurrence(selected);
        self.selected_anchors = anchors;
        self.selected_anchors.is_some()
    }

    pub(super) fn restore_unique_occurrence(
        &mut self,
        rows: &mut impl SearchRows,
        expected: &(SnapshotPosition, SnapshotPosition),
        saved_order: Option<((usize, usize, usize), usize)>,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        let mut unique = None;
        for (index, occurrence) in self.occurrences.occurrences.iter().copied().enumerate() {
            check()?;
            if rows
                .anchors_for_occurrence(occurrence)
                .is_some_and(|anchors| &anchors == expected)
            {
                if unique.is_some() {
                    return Ok(false);
                }
                unique = Some(index);
            }
        }
        let Some(index) = unique else {
            return Ok(false);
        };
        if let Some(((selected, order_start, wrap_start), old_count)) = saved_order {
            if old_count == self.occurrences.occurrences.len() {
                let physical = (selected + order_start) % self.occurrences.occurrences.len();
                if physical == index {
                    self.occurrences
                        .set_order_state(selected, order_start, wrap_start);
                } else {
                    self.occurrences.select_physical(index);
                }
            } else {
                self.occurrences.select_physical(index);
            }
        } else {
            self.occurrences.select_physical(index);
        }
        self.selected_anchors = Some(expected.clone());
        Ok(true)
    }

    pub(super) fn set_direction(&mut self, direction: i8) -> bool {
        if direction == self.direction {
            return false;
        }
        self.occurrences.switch_direction(direction < 0);
        self.direction = direction;
        true
    }

    pub(super) fn search_direction(&mut self, direction: i8) -> bool {
        if direction == self.direction {
            self.step(direction as isize, true)
        } else {
            self.set_direction(direction)
        }
    }

    pub(super) fn rebase_if_wrapped(&mut self) {
        self.occurrences.rebase_if_wrapped(self.direction < 0);
    }

    pub(super) fn selected_endpoint(&self) -> Option<&SnapshotPosition> {
        let (start, end) = self.selected_anchors.as_ref()?;
        Some(if self.direction < 0 { start } else { end })
    }

    pub(super) fn candidate_rows(&self) -> &[usize] {
        &self.candidate_rows
    }

    pub(super) fn selected_boundary(&self) -> Option<SelectedBoundary> {
        let occurrence = self.occurrences.selected()?;
        Some(if occurrence.start == occurrence.end {
            SelectedBoundary {
                row: occurrence.row,
                byte: 0,
                affinity: Affinity::Before,
            }
        } else if self.direction < 0 {
            SelectedBoundary {
                row: occurrence.row,
                byte: occurrence.start,
                affinity: Affinity::Before,
            }
        } else {
            SelectedBoundary {
                row: occurrence.row,
                byte: occurrence.end,
                affinity: Affinity::After,
            }
        })
    }

    pub(super) fn finish(&mut self, accept: bool) -> SearchFinish {
        let disposition = if accept {
            SearchFinish::Accepted(self.selected_endpoint().cloned())
        } else {
            SearchFinish::Cancelled(self.origin.clone())
        };
        self.origin = None;
        self.selected_anchors = None;
        self.occurrences.clear();
        disposition
    }
}

impl std::ops::Deref for SearchSession {
    type Target = OccurrenceResults;
    fn deref(&self) -> &Self::Target {
        &self.occurrences
    }
}

impl std::ops::DerefMut for SearchSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.occurrences
    }
}

#[cfg(test)]
pub(super) fn line_result_rows(height: usize) -> usize {
    ResponsivePolicy::candidate_rows(height, CandidateCapacity::LineMatches)
}

pub(super) fn fixed_panel_rows(height: usize, maximum: usize) -> usize {
    ResponsivePolicy::candidate_rows(height, CandidateCapacity::Maximum(maximum))
}

pub(super) fn selection_counter(selected: usize, count: usize, capacity: usize) -> String {
    let mut out = String::new();
    selection_counter_into(&mut out, selected, count, capacity);
    out
}

/// [`selection_counter`] appended to caller-owned storage.
pub(super) fn selection_counter_into(
    out: &mut String,
    selected: usize,
    count: usize,
    capacity: usize,
) {
    let current = if count == 0 { 0 } else { selected + 1 };
    let start = out.len();
    let _ = write!(out, "{current}/{count}");
    let digits = capacity.checked_ilog10().map_or(1, |log| log as usize + 1);
    let width = 2 * digits + 1;
    while out.len() - start < width {
        out.push(' ');
    }
}

/// Compose a search prompt in retained caller storage.
pub(super) fn prompt_label_into(
    out: &mut String,
    selected: usize,
    count: usize,
    capacity: usize,
    label: &str,
    direction: Option<&str>,
) {
    out.clear();
    let _ = write!(out, "{PROMPT_STYLE}");
    selection_counter_into(out, selected, count, capacity);
    out.push_str("  ");
    out.push_str(label);
    if let Some(direction) = direction {
        out.push(' ');
        out.push_str(direction);
    }
    out.push_str(":\x1b[0m ");
}

#[cfg(test)]
mod occurrence_tests;

/// The rows of a list of lines that matched a query: typing on narrows
/// them, so a longer query scans only these rows ([`narrows_query`]).
#[derive(Default)]
pub(super) struct MatchedRows {
    query: String,
    rows: Vec<usize>,
}

/// One positive match in a displayed row, using byte offsets in that row.
/// Occurrences share one flat allocation and therefore carry no owned text.
/// Immutable raw-resource match spans for shared noninteractive search painting.
/// Compilation and occurrence discovery run only on a worker when requested.
pub(super) struct SourceHighlights {
    pub(super) resource: std::sync::Arc<crate::resource::ResourceData>,
    pub(super) spans: Vec<(usize, usize, bool)>,
}
impl SourceHighlights {
    pub(super) fn prepare(
        resource: std::sync::Arc<crate::resource::ResourceData>,
        query: &crate::search_pattern::syntax::Query,
        scope: crate::search_pattern::syntax::MatchScope,
        selected: Option<usize>,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        let matcher = Orderless::from_query(query, Default::default());
        let text = resource.text().map_err(|error| error.to_string())?;
        let mut results = OccurrenceResults::default();
        match scope {
            crate::search_pattern::syntax::MatchScope::File => {
                permit.check()?;
                results.append_row(0, text, &matcher);
            }
            crate::search_pattern::syntax::MatchScope::Line => {
                for (index, start) in resource.line_starts.iter().copied().enumerate() {
                    permit.check()?;
                    let end = resource
                        .line_starts
                        .get(index + 1)
                        .copied()
                        .unwrap_or(text.len());
                    results.append_row(
                        index,
                        text[start..end].trim_end_matches(['\r', '\n']),
                        &matcher,
                    );
                }
            }
        }
        let selected_range = selected.and_then(|byte| {
            let line = resource
                .line_starts
                .partition_point(|start| *start <= byte)
                .checked_sub(1)?;
            Some(
                resource.line_starts[line]
                    ..resource
                        .line_starts
                        .get(line + 1)
                        .copied()
                        .unwrap_or(text.len()),
            )
        });
        let mut spans = Vec::new();
        for occurrence in &results.occurrences {
            permit.check()?;
            let base = if scope == crate::search_pattern::syntax::MatchScope::Line {
                resource.line_starts[occurrence.row]
            } else {
                0
            };
            for &(start, end) in &results.paint_spans[occurrence.paint_start..occurrence.paint_end]
            {
                let (start, end) = (base + start, base + end);
                if start < end {
                    let current = selected_range
                        .as_ref()
                        .is_some_and(|range| start < range.end && end > range.start);
                    spans.push((start, end, current));
                }
            }
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize, bool)> = Vec::new();
        for span in spans {
            permit.check()?;
            if let Some(last) = merged
                .last_mut()
                .filter(|last| span.0 < last.1 || (span.0 == last.1 && span.2 == last.2))
            {
                last.1 = last.1.max(span.1);
                last.2 |= span.2;
            } else {
                merged.push(span);
            }
        }
        Ok(Self {
            resource,
            spans: merged,
        })
    }

    /// Spans for `name` at each of `at` (1-based line and character
    /// column), the one at `selected` current. An occurrence whose text is
    /// no longer `name` is left out.
    pub(super) fn locations(
        resource: std::sync::Arc<crate::resource::ResourceData>,
        name: &str,
        at: &[(usize, usize)],
        selected: Option<(usize, usize)>,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        let text = resource.text().map_err(|error| error.to_string())?;
        let mut spans = Vec::with_capacity(at.len());
        for &(line, column) in at {
            permit.check()?;
            let Some(&line_start) = line
                .checked_sub(1)
                .and_then(|index| resource.line_starts.get(index))
            else {
                continue;
            };
            let Some(offset) = text[line_start..]
                .char_indices()
                .nth(column.saturating_sub(1))
                .map(|(offset, _)| offset)
            else {
                continue;
            };
            let start = line_start + offset;
            if !name.is_empty() && text[start..].starts_with(name) {
                spans.push((start, start + name.len(), selected == Some((line, column))));
            }
        }
        spans.sort_unstable();
        spans.dedup_by(|later, kept| {
            let same = (later.0, later.1) == (kept.0, kept.1);
            kept.2 |= same && later.2;
            same
        });
        Ok(Self { resource, spans })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SearchOccurrence {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub paint_start: usize,
    pub paint_end: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct OccurrenceResults {
    pub occurrences: Vec<SearchOccurrence>,
    pub paint_spans: Vec<(usize, usize)>,
    pub scratch: super::orderless::OccurrenceScratch,
    pub selected: usize,
    pub wrap_start: usize,
    order_start: usize,
}

impl OccurrenceResults {
    pub(super) fn clear(&mut self) {
        self.occurrences.clear();
        self.paint_spans.clear();
        self.scratch.clear();
        self.selected = 0;
        self.wrap_start = 0;
        self.order_start = 0;
    }

    pub(super) fn append_row(&mut self, row: usize, text: &str, matcher: &Orderless) -> bool {
        if !matcher.occurrences_into(text, &mut self.scratch) {
            return false;
        }
        if self.scratch.occurrences.is_empty() {
            self.occurrences.push(SearchOccurrence {
                row,
                start: 0,
                end: 0,
                paint_start: self.paint_spans.len(),
                paint_end: self.paint_spans.len(),
            });
            return true;
        }
        for span in &self.scratch.occurrences {
            let paint_start = self.paint_spans.len();
            self.paint_spans
                .extend_from_slice(&self.scratch.paints[span.paint_start..span.paint_end]);
            self.occurrences.push(SearchOccurrence {
                row,
                start: span.start,
                end: span.end,
                paint_start,
                paint_end: self.paint_spans.len(),
            });
        }
        true
    }

    pub(super) fn occurrences_for_row(&self, row: usize) -> &[SearchOccurrence] {
        let first = self
            .occurrences
            .partition_point(|occurrence| occurrence.row < row);
        let last = self
            .occurrences
            .partition_point(|occurrence| occurrence.row <= row);
        &self.occurrences[first..last]
    }

    /// Select the first span at or after a displayed boundary, or the last
    /// span ending at or before it for reverse search.
    pub(super) fn select_from(&mut self, row: usize, byte: usize, reverse: bool) {
        if self.occurrences.is_empty() {
            self.selected = 0;
            self.wrap_start = 0;
            return;
        }
        let split = self
            .occurrences
            .partition_point(|occurrence| (occurrence.row, occurrence.start) < (row, byte));
        if reverse {
            self.selected = self
                .occurrences
                .iter()
                .rposition(|occurrence| {
                    (occurrence.row, occurrence.end) <= (row, byte)
                        || (occurrence.start == occurrence.end
                            && (occurrence.row, occurrence.start) == (row, byte))
                })
                .unwrap_or(self.occurrences.len() - 1);
            self.order_start = 0;
            self.wrap_start = split;
        } else {
            self.order_start = split % self.occurrences.len();
            self.selected = 0;
            self.wrap_start = self.occurrences.len() - split;
        }
    }

    pub(super) fn step(&mut self, amount: isize, wrap: bool) -> bool {
        let Some(selected) = stepped_index(self.selected, self.occurrences.len(), amount, wrap)
        else {
            return false;
        };
        let changed = selected != self.selected;
        self.selected = selected;
        changed
    }

    pub(super) fn selected(&self) -> Option<SearchOccurrence> {
        self.at(self.selected)
    }

    pub(super) fn state(&self) -> (usize, usize, usize) {
        (self.selected, self.order_start, self.wrap_start)
    }

    pub(super) fn set_order_state(
        &mut self,
        selected: usize,
        order_start: usize,
        wrap_start: usize,
    ) {
        let len = self.occurrences.len();
        self.order_start = if len == 0 { 0 } else { order_start % len };
        self.selected = selected.min(len.saturating_sub(1));
        self.wrap_start = wrap_start.min(len);
    }

    pub(super) fn at(&self, index: usize) -> Option<SearchOccurrence> {
        let len = self.occurrences.len();
        (index < len).then(|| self.occurrences[(self.order_start + index) % len])
    }

    pub(super) fn select_physical(&mut self, index: usize) {
        let len = self.occurrences.len();
        if len > 0 {
            self.selected = (index + len - self.order_start) % len;
        }
    }

    pub(super) fn switch_direction(&mut self, reverse: bool) {
        let len = self.occurrences.len();
        if len == 0 {
            self.order_start = 0;
            self.selected = 0;
            self.wrap_start = 0;
            return;
        }
        let physical = (self.order_start + self.selected) % len;
        if reverse {
            self.order_start = 0;
            self.selected = physical;
            let selected = self.occurrences[physical];
            self.wrap_start = self
                .occurrences
                .partition_point(|item| (item.row, item.start) < (selected.row, selected.start));
        } else {
            self.order_start = physical;
            self.selected = 0;
            self.wrap_start = len - physical;
        }
    }

    pub(super) fn rebase_if_wrapped(&mut self, reverse: bool) {
        if self.occurrences.is_empty() || self.selected < self.wrap_start {
            return;
        }
        let len = self.occurrences.len();
        let physical = (self.order_start + self.selected) % len;
        if !reverse {
            self.order_start = 0;
            self.selected = physical;
            self.wrap_start = 0;
        } else {
            self.wrap_start = physical + 1;
        }
    }
}

impl MatchedRows {
    pub(super) fn new(query: &str, rows: Vec<usize>) -> Self {
        Self {
            query: query.to_owned(),
            rows,
        }
    }
    /// The rows the matches of `query` are among, when this scan's query
    /// narrows to it.
    pub(super) fn candidates_for(&self, query: &str) -> Option<&[usize]> {
        narrows_query(&self.query, query).then_some(self.rows.as_slice())
    }
}

/// Limit line-search reuse to ordinary typing and ask the shared grammar to
/// prove that the new predicate implies the previous one.
pub(super) fn narrows_query(previous: &str, query: &str) -> bool {
    use crate::search_pattern::syntax::{Query, QueryOptions};

    !previous.is_empty()
        && query.starts_with(previous)
        && query.chars().all(|c| c.is_alphanumeric() || c == ' ')
        && Query::parse(query).refines(
            &Query::parse(previous),
            QueryOptions::default(),
            QueryOptions::default(),
        )
}

pub(super) fn initial_selection(matches: &[usize], origin: usize, reverse: bool) -> usize {
    if reverse {
        matches
            .iter()
            .rposition(|candidate| *candidate <= origin)
            .unwrap_or(matches.len().saturating_sub(1))
    } else {
        matches
            .iter()
            .position(|candidate| *candidate >= origin)
            .unwrap_or(0)
    }
}

#[cfg(test)]
pub(super) fn result_line_faces(
    canvas: &super::canvas::Canvas,
    rows: std::ops::Range<usize>,
) -> Vec<(usize, bool)> {
    let mut result = Vec::new();
    for row in rows {
        let text = canvas.row_text(row);
        let Some((column, _)) = text.char_indices().find(|(_, ch)| ch.is_ascii_digit()) else {
            continue;
        };
        let Some(line) = text[column..]
            .split_whitespace()
            .next()
            .and_then(|s| s.parse().ok())
        else {
            continue;
        };
        let screen_column = text[..column].chars().count();
        let color = canvas.palette.rgb_of(canvas.row(row)[screen_column].fg);
        assert!(
            color == faces::SEARCH_LINE.get().fg || color == faces::SEARCH_WRAPPED_LINE.get().fg
        );
        result.push((line, color == faces::SEARCH_WRAPPED_LINE.get().fg));
    }
    result.sort_unstable();
    result
}

pub(super) fn line_indicator(line: usize, total_lines: usize, wrapped: bool) -> String {
    let width = total_lines.max(1).ilog10() as usize + 1;
    if line == 0 {
        return format!("{} ", " ".repeat(width));
    }
    let color = if wrapped {
        faces::SEARCH_WRAPPED_LINE.ansi
    } else {
        faces::SEARCH_LINE.ansi
    };
    format!("{color}{line:>width$}\x1b[0m ")
}

pub(super) fn first_visible_match(count: usize, selected: usize, rows: usize) -> usize {
    selected
        .saturating_sub(rows / 2)
        .min(count.saturating_sub(rows))
}

pub(super) fn wheel_direction(kind: MouseEventKind) -> Option<isize> {
    match kind {
        MouseEventKind::ScrollUp => Some(-1),
        MouseEventKind::ScrollDown => Some(1),
        _ => None,
    }
}

/// Up and Down, plain or with Alt to wrap, and exactly `C-p` and `C-n`.
/// Shift or Ctrl with an arrow is another key, as in the document view.
pub(super) fn selection_key_direction(key: KeyEvent) -> Option<isize> {
    let arrow = key
        .modifiers
        .difference(KeyModifiers::ALT | KeyModifiers::META)
        .is_empty();
    match key.code {
        KeyCode::Up if arrow => Some(-1),
        KeyCode::Down if arrow => Some(1),
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => Some(-1),
        KeyCode::Char('n') if key.modifiers == KeyModifiers::CONTROL => Some(1),
        _ => None,
    }
}

pub(super) fn selection_key_wrap(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Up | KeyCode::Down)
        && key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::META)
}

pub(super) fn stepped_index(
    selected: usize,
    count: usize,
    amount: isize,
    wrap: bool,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(if wrap {
        (selected as isize + amount).rem_euclid(count as isize) as usize
    } else {
        selected.saturating_add_signed(amount).min(count - 1)
    })
}

pub(super) fn mouse_selection(
    kind: MouseEventKind,
    row: usize,
    results_row: usize,
    rows: usize,
    count: usize,
    selected: usize,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let results = results_row..results_row + rows;
    match kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if results.contains(&row) => Some(
            selected
                .saturating_add_signed(wheel_direction(kind)?)
                .min(count - 1),
        ),
        MouseEventKind::Down(MouseButton::Left) if results.contains(&row) => {
            let first = first_visible_match(count, selected, rows);
            (first + row - results_row < count).then_some(first + row - results_row)
        }
        _ => None,
    }
}

/// `PageDown` and `PageUp`, unmodified, as in the document view.
pub(super) fn page_key_direction(key: KeyEvent) -> Option<isize> {
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::PageDown) => Some(1),
        (KeyModifiers::NONE, KeyCode::PageUp) => Some(-1),
        _ => None,
    }
}

/// Semantic selection input, independent of raw keys or a provider's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectionIntent {
    Match(bool),
    Endpoint(bool),
    Step { amount: isize, wrap: bool },
}

/// Picker selection: the movement primitive of every list of matches,
/// whose display keeps the selection centred (`first_visible_match`). A
/// picker answers its match count and selection; stepping, wrapping,
/// paging and the wheel and click are written here once.
pub(super) trait SearchSelection {
    /// Endpoint intent precedes selection, including when the endpoint is unchanged.
    fn endpoint_intent(&mut self) {}

    /// Hosts retain finish/preview effects. Step attempts notify even at a boundary.
    fn apply_menu_action(
        &mut self,
        action: SearchKeyAction,
        edit: impl FnOnce(&mut Self, super::ViewCommand) -> bool,
    ) -> bool {
        let (amount, wrap) = match action {
            SearchKeyAction::Endpoint(last) => {
                self.endpoint_intent();
                return self.select_endpoint(last);
            }
            SearchKeyAction::EditCommand(command) => return edit(self, command),
            SearchKeyAction::Step { amount, wrap } => (amount, wrap),
            SearchKeyAction::Page(amount) => (amount, false),
            _ => return false,
        };
        self.step(amount, wrap);
        true
    }

    fn match_count(&self) -> usize;
    fn selected_index(&self) -> usize;
    /// Providers may retain an intent until its candidate rows are current.
    fn defer_selection(&mut self, _intent: SelectionIntent) -> bool {
        false
    }
    /// A context prefix remains pointer-selectable but is skipped by keyboard movement.
    fn keyboard_selection_start(&self) -> usize {
        0
    }
    fn select_index(&mut self, index: usize);
    /// A key asks to move the selection, before it moves (or cannot).
    fn selection_key(&mut self) {}

    /// The next query match; generated trees can exclude connecting rows.
    fn next_matching_index(&self, forward: bool) -> Option<usize> {
        stepped_index(
            self.selected_index(),
            self.match_count(),
            if forward { 1 } else { -1 },
            false,
        )
        .filter(|index| *index != self.selected_index())
    }

    /// Move through query matches using the ordinary selection effects.
    fn step_match(&mut self, forward: bool) -> bool {
        if self.defer_selection(SelectionIntent::Match(forward)) {
            return true;
        }
        self.selection_key();
        let Some(next) = self.next_matching_index(forward) else {
            return false;
        };
        self.select_index(next);
        true
    }

    /// Select the first or last result. A no-op leaves picker state alone;
    /// in particular, it does not call `selection_key` and restart preview work.
    fn select_endpoint(&mut self, last: bool) -> bool {
        if self.defer_selection(SelectionIntent::Endpoint(last)) {
            return true;
        }
        let count = self.match_count();
        let start = self.keyboard_selection_start();
        if count <= start {
            return false;
        }
        let index = if last { count - 1 } else { start };
        if self.selected_index() == index {
            return false;
        }
        self.selection_key();
        self.select_index(index);
        true
    }

    /// Moves the selection `amount` matches, wrapping at the ends when
    /// `wrap`; returns whether it moved.
    fn step(&mut self, amount: isize, wrap: bool) -> bool {
        if self.defer_selection(SelectionIntent::Step { amount, wrap }) {
            return true;
        }
        self.selection_key();
        let start = self.keyboard_selection_start();
        let count = self.match_count();
        if count <= start {
            return false;
        }
        let selected = self.selected_index();
        let next = if selected < start {
            start
        } else {
            let Some(index) = stepped_index(selected - start, count - start, amount, wrap) else {
                return false;
            };
            index + start
        };
        if next == self.selected_index() {
            return false;
        }
        self.select_index(next);
        true
    }

    /// The page keys: `direction` half pages of a list showing `rows`,
    /// clamped at its ends; the step of every picker, as in a window.
    fn page(&mut self, direction: isize, rows: usize) -> bool {
        self.step(direction * super::half_page(rows) as isize, false)
    }

    fn mouse(&mut self, kind: MouseEventKind, row: usize, results_row: usize, rows: usize) -> bool {
        let Some(index) = mouse_selection(
            kind,
            row,
            results_row,
            rows,
            self.match_count(),
            self.selected_index(),
        ) else {
            return false;
        };
        self.select_index(index);
        true
    }
}

pub(super) fn selection_key_endpoint(key: KeyEvent) -> Option<bool> {
    if !key.modifiers.is_empty() {
        return None;
    }
    match key.code {
        KeyCode::Home => Some(false),
        KeyCode::End => Some(true),
        _ => None,
    }
}

/// Draw a minibuffer or echo row: `text` on the terminal's default
/// background. The row is the frame's: it is cleared first, so nothing a
/// window drew there shows through.
pub(super) fn draw_prompt(canvas: &mut impl RowCanvas, row: usize, text: &str, width: usize) {
    canvas.clear_row(row);
    // Mapped for the echo area's landing pulse. No fill: the echo area and
    // minibuffer sit on the terminal's default background.
    canvas.text_mapped(row, 0, text, width);
}

/// Paint a one-row query prompt with a horizontal query viewport that
/// follows the cursor; the cursor stays inside the query allocation even
/// when the label or query exceeds the row. Returns the occupied columns,
/// including the cursor, for a shared echo tail.
fn draw_query_viewport(
    canvas: &mut impl RowCanvas,
    row: usize,
    label: &str,
    query: &str,
    cursor_byte: usize,
    width: usize,
) -> usize {
    canvas.clear_row(row);
    let allocation = ResponsivePolicy::query_prompt(QueryPromptRequest {
        allocated_columns: width,
        label_columns: visible_width(label),
    });
    canvas.text_mapped(row, 0, label, allocation.label_columns);
    let query_x = allocation.label_columns;
    let query_width = allocation.query_columns;
    if query_width == 0 {
        return allocation.label_columns;
    }

    let cursor = floor_char_boundary(query, cursor_byte.min(query.len()));
    let cursor_char = query[cursor..].chars().next();
    let cursor_at_end = cursor_char.is_none();
    let cursor_cells = if cursor_at_end {
        1
    } else {
        cursor_char
            .map(|ch| UnicodeWidthChar::width(ch).unwrap_or(0).max(1))
            .unwrap_or(1)
    };
    let probe_width = query_width.saturating_sub(usize::from(cursor_at_end));
    let mut rendered_end = canvas.text_mapped(row, query_x, query, probe_width);
    let last_char_start = query.char_indices().next_back().map(|(byte, _)| byte);
    let query_fits =
        last_char_start.is_none_or(|start| canvas.byte_columns(start, query.len()).is_some());
    let (start, end) = if query_fits {
        (0, query.len())
    } else {
        canvas.clear_row(row);
        canvas.text_mapped(row, 0, label, allocation.label_columns);
        let (start, end) = query_viewport(query, cursor, query_width, cursor_cells, cursor_at_end);
        rendered_end = canvas.text_mapped(row, query_x, &query[start..end], query_width);
        (start, end)
    };

    if cursor_at_end {
        if rendered_end < query_x + query_width {
            canvas.text_face(row, rendered_end, " ", 1, &faces::MINIBUFFER_CURSOR);
        } else {
            canvas.patch(
                row,
                rendered_end.saturating_sub(1),
                rendered_end,
                Patch::face(&faces::MINIBUFFER_CURSOR),
            );
        }
    } else {
        let cursor_end = cursor + cursor_char.map_or_default(char::len_utf8);
        let cursor_columns = (cursor >= start && cursor_end <= end)
            .then(|| {
                query_cursor_columns(
                    canvas,
                    &query[start..end],
                    cursor - start,
                    cursor_end - start,
                )
            })
            .flatten();
        if let Some((from, to)) = cursor_columns {
            canvas.patch(row, from, to, Patch::face(&faces::MINIBUFFER_CURSOR));
        } else {
            canvas.text_face(row, query_x, " ", 1, &faces::MINIBUFFER_CURSOR);
        }
    }
    rendered_end
        .saturating_add(usize::from(cursor_at_end))
        .max(query_x + 1)
        .min(width)
}

/// Where the drawn minibuffer input ends: the occupied columns, cursor
/// included, on its last drawn row, and the first wrapped row shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PromptEnd {
    pub row: usize,
    pub occupied: usize,
    pub first: usize,
}

/// Rows the minibuffer needs to show `label` and `query` whole in `width`
/// columns, as [`wrap_query_rows`] wraps them. Notices share the last row.
pub(super) fn query_prompt_rows(label: &str, query: &str, width: usize) -> usize {
    let label_columns = ResponsivePolicy::query_prompt(QueryPromptRequest {
        allocated_columns: width,
        label_columns: visible_width(label),
    })
    .label_columns;
    wrap_query_rows(label_columns, query, width, |_, _, _| {})
}

/// The minibuffer's row breaks, as Emacs wraps a long minibuffer line: the
/// label and then the query continue onto further rows, broken between
/// whole glyphs at `width` cells, and the cell after the text holds the
/// cursor at its end. Glyphs are stepped and measured as the canvas draws
/// them (`glyph_len` and `visible_width`), so a joined emoji, a variation
/// selector or a skin-tone modifier never splits from its base or changes
/// width. Calls `row(index, start, end)` with each row's query bytes, in
/// order, and returns the row count. Allocates nothing.
pub(super) fn wrap_query_rows(
    label_columns: usize,
    query: &str,
    width: usize,
    row: impl FnMut(usize, usize, usize),
) -> usize {
    wrap_query(label_columns, query, width, row).0
}

/// [`wrap_query_rows`], also returning the cells the text takes on its last
/// row, without the cursor cell.
fn wrap_query(
    label_columns: usize,
    query: &str,
    width: usize,
    mut row: impl FnMut(usize, usize, usize),
) -> (usize, usize) {
    let mut index = 0;
    let mut start = 0;
    let mut column = label_columns.min(width);
    if width > 0 {
        let mut byte = 0;
        while byte < query.len() {
            let len = glyph_len(&query[byte..]).max(1);
            let cells = visible_width(&query[byte..byte + len]);
            if cells > 0 && column > 0 && column + cells > width {
                row(index, start, byte);
                index += 1;
                start = byte;
                column = 0;
            }
            column += cells;
            byte += len;
        }
        if column > 0 && column + 1 > width {
            row(index, start, query.len());
            index += 1;
            start = query.len();
            column = 0;
        }
    }
    row(index, start, query.len());
    (index + 1, column)
}

/// Paint the minibuffer input in `rect`, the one implementation every
/// prompt shares (C1149). Input that fits one row, or a one-row `rect`,
/// keeps the horizontal query viewport of [`draw_query_viewport`].
/// Longer input wraps through [`wrap_query_rows`] over the rows of `rect`;
/// when it needs more rows than `rect` has, the rows scroll to keep the
/// cursor's row in view. Records the rows the input wraps to on the canvas,
/// so the frame can grow or shrink the minibuffer to fit them.
pub(super) fn draw_minibuffer_query(
    canvas: &mut super::canvas::Canvas,
    rect: super::canvas::Rect,
    label: &str,
    query: &str,
    cursor_byte: usize,
) -> PromptEnd {
    let label_columns = ResponsivePolicy::query_prompt(QueryPromptRequest {
        allocated_columns: rect.width,
        label_columns: visible_width(label),
    })
    .label_columns;
    let wanted = wrap_query_rows(label_columns, query, rect.width, |_, _, _| {});
    canvas.want_minibuffer_rows(wanted);
    let mut region = canvas.region(rect);
    if rect.height <= 1 || wanted <= 1 {
        let occupied = draw_query_viewport(&mut region, 0, label, query, cursor_byte, rect.width);
        for y in 1..rect.height {
            region.clear_row(y);
        }
        return PromptEnd {
            row: 0,
            occupied,
            first: 0,
        };
    }
    let cursor = floor_char_boundary(query, cursor_byte.min(query.len()));
    // The cursor's row is the last whose text starts at or before it.
    let mut cursor_row = 0;
    wrap_query_rows(label_columns, query, rect.width, |index, start, _| {
        if start <= cursor {
            cursor_row = index;
        }
    });
    let first = cursor_row.saturating_sub(rect.height - 1);
    let last = (first + rect.height).min(wanted);
    let mut end = PromptEnd {
        row: 0,
        occupied: 0,
        first,
    };
    for y in 0..rect.height {
        region.clear_row(y);
    }
    wrap_query_rows(label_columns, query, rect.width, |index, start, stop| {
        if index < first || index >= last {
            return;
        }
        let y = index - first;
        let x = if index == 0 {
            region.text_mapped(y, 0, label, label_columns);
            label_columns
        } else {
            0
        };
        let text = &query[start..stop];
        let drawn = region.text_mapped(y, x, text, rect.width.saturating_sub(x));
        let mut occupied = drawn.max(x);
        if index == cursor_row {
            let cursor_char = query[cursor..].chars().next().filter(|_| cursor < stop);
            match cursor_char {
                Some(ch) => {
                    let columns = query_cursor_columns(
                        &region,
                        text,
                        cursor - start,
                        cursor - start + ch.len_utf8(),
                    );
                    match columns {
                        Some((from, to)) => {
                            region.patch(y, from, to, Patch::face(&faces::MINIBUFFER_CURSOR))
                        }
                        None => {
                            region.text_face(y, x, " ", 1, &faces::MINIBUFFER_CURSOR);
                        }
                    }
                }
                None if occupied < rect.width => {
                    region.text_face(y, occupied, " ", 1, &faces::MINIBUFFER_CURSOR);
                    occupied += 1;
                }
                None => region.patch(
                    y,
                    occupied.saturating_sub(1),
                    occupied,
                    Patch::face(&faces::MINIBUFFER_CURSOR),
                ),
            }
        }
        end = PromptEnd {
            row: y,
            occupied: occupied.min(rect.width),
            first,
        };
    });
    end
}

fn query_cursor_columns(
    canvas: &impl RowCanvas,
    visible: &str,
    cursor_start: usize,
    cursor_end: usize,
) -> Option<(usize, usize)> {
    let (from, to) = canvas.byte_columns(cursor_start, cursor_end)?;
    if from < to {
        return Some((from, to));
    }
    for (byte, ch) in visible[..cursor_start].char_indices().rev() {
        if let Some((from, to)) = canvas.byte_columns(byte, byte + ch.len_utf8())
            && from < to
        {
            return Some((from, to));
        }
    }
    None
}

fn floor_char_boundary(text: &str, byte: usize) -> usize {
    (0..=byte)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0)
}

fn query_viewport(
    query: &str,
    cursor: usize,
    width: usize,
    cursor_cells: usize,
    cursor_at_end: bool,
) -> (usize, usize) {
    let available = width.saturating_sub(cursor_cells.min(width));
    let before_budget = if cursor_at_end {
        available
    } else {
        available.div_ceil(2)
    };
    let after_budget = available.saturating_sub(before_budget);
    let mut start = cursor;
    let mut used_before = 0;
    for (byte, ch) in query[..cursor].char_indices().rev() {
        if used_before >= before_budget {
            break;
        }
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cells == 0 {
            continue;
        }
        if used_before + cells > before_budget {
            break;
        }
        used_before += cells;
        start = byte;
    }
    let mut end = cursor
        + query[cursor..]
            .chars()
            .next()
            .map_or_default(char::len_utf8);
    let mut used_after = cursor_cells.min(width);
    let after_start = end;
    for (offset, ch) in query[after_start..].char_indices() {
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cells > 0 && used_after + cells > cursor_cells.min(width) + after_budget {
            break;
        }
        end = after_start + offset + ch.len_utf8();
        used_after += cells;
    }
    (start, end)
}

/// The search match face, for the selected result or line or another.
pub(super) fn match_patch(selected: bool) -> Patch {
    match_patch_with(selected, &faces::SEARCH_MATCH)
}

/// [`match_patch`] with `other` for matches off the selected result. A
/// channel the face leaves unset keeps the matched text's own.
pub(super) fn match_patch_with(selected: bool, other: &faces::FaceSpec) -> Patch {
    Patch::face(if selected {
        &faces::SEARCH_CURRENT_MATCH
    } else {
        other
    })
}

pub(super) fn patch_byte_span(
    canvas: &mut impl RowCanvas,
    row: usize,
    start: usize,
    end: usize,
    patch: Patch,
) {
    if let Some((from, to)) = canvas.byte_columns(start, end)
        && from < to
    {
        canvas.patch(row, from, to, patch);
    }
}

pub(super) fn patch_byte_spans(
    canvas: &mut impl RowCanvas,
    row: usize,
    spans: &[(usize, usize)],
    offset: usize,
    clip: Option<(usize, usize)>,
    selected: bool,
) {
    for &(start, end) in spans.iter().filter(|(start, end)| start < end) {
        let (from, to) = clip.map_or((start, end), |(clip_start, clip_end)| {
            (
                start.max(clip_start).saturating_sub(clip_start),
                end.min(clip_end).saturating_sub(clip_start),
            )
        });
        if from < to {
            patch_byte_span(
                canvas,
                row,
                from + offset,
                to + offset,
                match_patch(selected),
            );
        }
    }
}

pub(super) fn patch_byte_span_iter(
    canvas: &mut impl RowCanvas,
    row: usize,
    spans: impl Iterator<Item = (usize, usize)>,
    offset: usize,
    selected: bool,
) {
    for (start, end) in spans.filter(|(start, end)| start < end) {
        patch_byte_span(
            canvas,
            row,
            start.saturating_add(offset),
            end.saturating_add(offset),
            match_patch(selected),
        );
    }
}

pub(super) struct ByteSpanPatchOptions {
    pub offset: usize,
    pub selected: bool,
}

pub(super) fn patch_byte_spans_mapped(
    canvas: &mut impl RowCanvas,
    row: usize,
    spans: &[(usize, usize)],
    mut map: impl FnMut(usize, usize) -> Option<(usize, usize)>,
    options: ByteSpanPatchOptions,
) {
    patch_byte_span_iter(
        canvas,
        row,
        spans.iter().filter_map(|&(start, end)| map(start, end)),
        options.offset,
        options.selected,
    );
}

pub(super) struct MatchOccurrences<'a> {
    pub occurrences: &'a [SearchOccurrence],
    pub paint_spans: &'a [(usize, usize)],
}

pub(super) type SearchSpanMapper<'a> = dyn Fn(usize, usize) -> Option<(usize, usize)> + 'a;

pub(super) struct LineResultOptions<'a> {
    pub selected: bool,
    pub match_occurrences: Option<MatchOccurrences<'a>>,
    pub selected_spans: Option<&'a [(usize, usize)]>,
    pub map_span: Option<&'a SearchSpanMapper<'a>>,
}

/// The columns a picker result row keeps for its selection marker; its
/// content starts after them.
pub(super) const RESULT_INDENT: usize = 2;

/// Start a picker result row with its selection marker; returns the column
/// its content starts at. The row is the frame's panel row: it is cleared
/// first (text, colours and attributes), so nothing a window drew there
/// shows through, whether or not the result face has a background.
pub(super) fn begin_result(canvas: &mut impl RowCanvas, row: usize, selected: bool) -> usize {
    canvas.clear_row(row);
    if selected {
        canvas.text_face(row, 0, "»", 1, &faces::SEARCH_MARKER);
    }
    RESULT_INDENT
}

/// Finish a picker result row `width` columns wide: its background, or
/// the terminal's own when the face sets none.
pub(super) fn end_result(canvas: &mut impl RowCanvas, row: usize, width: usize, selected: bool) {
    let face = if selected {
        &faces::SEARCH_SELECTED_RESULT
    } else {
        &faces::SEARCH_RESULT
    };
    if let Some(bg) = face.bg {
        canvas.fill_background(row, 0, width, bg);
    }
}

/// A picker result row `width` columns wide showing styled `text`, with
/// the character ranges `matches` of its plain text highlighted.
pub(super) fn draw_result(
    canvas: &mut impl RowCanvas,
    row: usize,
    text: &str,
    width: usize,
    selected: bool,
    matches: &[(usize, usize)],
) {
    let column = begin_result(canvas, row, selected);
    canvas.text_mapped_elided(row, column, text, width.saturating_sub(column));
    canvas.patch_chars(row, matches, match_patch(selected));
    end_result(canvas, row, width, selected);
}

/// What a picker says when its query matches nothing.
pub(super) const NO_MATCH: &str = "No match";

/// Publish the common picker no-match message through the active buffer echo.
pub(super) fn report_no_match(navigation: &mut super::navigation::Navigation) {
    navigation.echo(NO_MATCH.to_owned());
}

/// Blank result rows `from..rows` of a picker whose results start at row
/// `start`; the first says "No match" when `none_matched`.
pub(super) fn draw_blank_results(
    canvas: &mut impl RowCanvas,
    start: usize,
    from: usize,
    rows: usize,
    width: usize,
    none_matched: bool,
) {
    for row in from..rows {
        let text = if none_matched && row == 0 {
            NO_MATCH
        } else {
            ""
        };
        draw_result(canvas, start + row, text, width, false, &[]);
    }
}

/// A line search result row: the line indicator, then styled `text` with
/// the matches of `matcher` highlighted. The indicator and text are separate
/// mapped writes so long source lines are borrowed and clipped by the canvas.
#[cfg(test)]
pub(super) fn draw_line_result(
    canvas: &mut impl RowCanvas,
    row: usize,
    indicator: &str,
    text: &str,
    matcher: &Orderless,
    width: usize,
    selected: bool,
) {
    draw_line_result_occurrence(
        canvas,
        row,
        indicator,
        text,
        matcher,
        width,
        LineResultOptions {
            selected,
            match_occurrences: None,
            selected_spans: None,
            map_span: None,
        },
    );
}

pub(super) fn draw_line_result_occurrence(
    canvas: &mut impl RowCanvas,
    row: usize,
    indicator: &str,
    text: &str,
    matcher: &Orderless,
    width: usize,
    options: LineResultOptions<'_>,
) {
    let offset_chars = 0;
    let offset_bytes = 0;
    let column = begin_result(canvas, row, options.selected);
    let indicator_end =
        canvas.text_mapped_elided(row, column, indicator, width.saturating_sub(column));
    let separator_end =
        canvas.text_mapped_elided(row, indicator_end, " ", width.saturating_sub(indicator_end));
    canvas.text_mapped_elided(
        row,
        separator_end,
        text,
        width.saturating_sub(separator_end),
    );
    if let Some(MatchOccurrences {
        occurrences,
        paint_spans: paints,
    }) = options.match_occurrences
    {
        let visible_bytes = canvas.mapped_plain_len();
        let visible_occurrences = occurrences.partition_point(|occurrence| {
            let start = options
                .map_span
                .and_then(|map_span| map_span(occurrence.start, occurrence.end))
                .map_or(occurrence.start, |(start, _)| start);
            start < visible_bytes
        });
        let spans = occurrences
            .first()
            .zip(occurrences.get(visible_occurrences.saturating_sub(1)))
            .filter(|_| visible_occurrences > 0)
            .map(|(first, last)| &paints[first.paint_start..last.paint_end]);
        if let Some(spans) = spans {
            if let Some(map_span) = options.map_span {
                patch_byte_spans_mapped(
                    canvas,
                    row,
                    spans,
                    map_span,
                    ByteSpanPatchOptions {
                        offset: offset_bytes,
                        selected: false,
                    },
                );
            } else {
                patch_byte_spans(canvas, row, spans, offset_bytes, None, false);
            }
        }
    } else {
        let ranges = matcher.ranges_from(&pere_text::strip_ansi(text), offset_chars);
        canvas.patch_chars(row, &ranges, match_patch(false));
    }
    if let Some(spans) = options.selected_spans {
        if let Some(map_span) = options.map_span {
            patch_byte_spans_mapped(
                canvas,
                row,
                spans,
                map_span,
                ByteSpanPatchOptions {
                    offset: offset_bytes,
                    selected: true,
                },
            );
        } else {
            patch_byte_spans(canvas, row, spans, offset_bytes, None, true);
        }
    }
    end_result(canvas, row, width, options.selected);
}

/// Exercise the real menu handler against a previously presented allocation.
#[cfg(test)]
pub(super) fn check_presented_panel_mouse(
    purpose: CandidateCapacity,
    mut handle: impl FnMut(crossterm::event::Event, ScreenSize, FrameLayout, bool) -> usize,
) {
    use super::canvas::Rect;
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    for (old_height, new_height) in [(12, 30), (30, 12), (4, 30)] {
        let old_rows = ResponsivePolicy::candidate_rows(old_height, purpose);
        let layout = FrameLayout::in_rect(
            super::window::FrameId(7),
            super::window::WindowId::FIRST,
            Rect {
                x: 5,
                y: 7,
                width: 54,
                height: old_height,
            },
            PanelRequest {
                active: true,
                rows: old_rows,
            },
            0,
        );
        let panel = layout.frame_panel();
        let screen = ScreenSize {
            width: 54,
            height: new_height,
        };
        for row in 0..old_height {
            let inside = (panel.candidates.y..panel.candidates.y + old_rows).contains(&row);
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::ScrollDown,
            ] {
                let raw = MouseEvent {
                    kind,
                    column: 6,
                    row: (row + 7) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                let routed = layout.route_mouse(raw).expect("inside frame");
                // The callback resets selection to zero before each real event.
                for empty in [false, true] {
                    let expected = if inside && !empty {
                        if kind == MouseEventKind::ScrollDown {
                            1
                        } else {
                            row - panel.candidates.y
                        }
                    } else {
                        0
                    };
                    assert_eq!(
                        handle(Event::Mouse(routed.event), screen, layout, empty),
                        expected,
                        "old {old_height}, new {new_height}, row {row}, kind {kind:?}"
                    );
                }
            }
        }
    }
}

/// Assert all menu painting stays inside the resolved allocations, including
/// an empty candidate region and composition with the authoritative echo row.
#[cfg(test)]
pub(super) fn check_resolved_panel_draw(
    purpose: CandidateCapacity,
    mut draw: impl FnMut(&mut super::canvas::Canvas, ScreenSize, FrameLayout, bool),
) {
    use super::canvas::{Canvas, Rect};
    for minimum in [0, 1] {
        for height in (0..=6).chain([12, 30]) {
            for shifted in [false, true] {
                let (x, y) = if shifted { (5, 7) } else { (0, 0) };
                let layout = FrameLayout::in_rect(
                    super::window::FrameId(7),
                    super::window::WindowId::FIRST,
                    Rect {
                        x,
                        y,
                        width: 54,
                        height,
                    },
                    PanelRequest {
                        active: true,
                        rows: ResponsivePolicy::candidate_rows(height, purpose),
                    },
                    minimum,
                );
                for empty in [false, true] {
                    let mut canvas = Canvas::new(x + 60, y + height);
                    for row in 0..canvas.height() {
                        canvas.text(row, 0, &"~".repeat(canvas.width()), canvas.width());
                    }
                    let before: Vec<_> = (0..canvas.height()).map(|r| canvas.row_text(r)).collect();
                    draw(
                        &mut canvas,
                        ScreenSize {
                            width: 54,
                            height: 30,
                        },
                        layout,
                        empty,
                    );
                    let contains = |rect: Rect, row: usize, col: usize| {
                        row >= rect.y
                            && row - rect.y < rect.height
                            && col >= rect.x
                            && col - rect.x < rect.width
                    };
                    for (row, old) in before.iter().enumerate() {
                        let now = canvas.row_text(row);
                        for (col, (a, b)) in old.chars().zip(now.chars()).enumerate() {
                            if !contains(layout.panel.prompt, row, col)
                                && !contains(layout.panel.candidates, row, col)
                            {
                                assert_eq!(
                                    a, b,
                                    "outside allocated panel: h{height}, min{minimum}, ({col},{row})"
                                );
                            }
                        }
                    }
                    if height == 4 && minimum == 0 {
                        assert_eq!(layout.panel.prompt.y, y + 2);
                        assert!(canvas.row_text(y + 2).contains(':'));
                    }
                    if height > 0 {
                        draw_prompt(
                            &mut canvas.region(layout.echo),
                            0,
                            "ECHO",
                            layout.echo.width,
                        );
                        assert!(canvas.row_text(y + height - 1).contains("ECHO"));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
