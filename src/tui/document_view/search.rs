//! Existing document search, reveal and staged landing methods.
//! Fields, callers and control flow retain their existing owners.

use crate::faces;
use crate::provenance::Run;
use crate::render::{RenderInput, Renderer};
use crate::tui::buffer::CommandEffects;
use crate::tui::motion::{OutlineMotion, PointMotion};
use crate::tui::window::render_width;
use crate::tui::{
    App, Folds, HeadingRow, MatchedRows, Orderless, Search, SearchMode, SearchSelection, ViewMode,
    initial_search_selection, search_ui,
};
use crate::tui::{STAGED_FOLD_BYTES, half_page};
use crate::{document::prepared_text::PreparedPosition, position::Affinity};
use crossterm::event::KeyEvent;

pub(in crate::tui) struct DocumentSearchRows<'a> {
    pub(super) view: &'a crate::render::RenderOutput,
    pub(super) document: &'a crate::document::OutlineDocument,
    pub(super) base: usize,
    pub(super) row_range: std::ops::Range<usize>,
    pub(super) permit: Option<&'a crate::worker::WorkerPermit>,
}

pub(in crate::tui) struct DocumentSearchProducer<'a> {
    view: &'a crate::render::RenderOutput,
    document: &'a crate::document::OutlineDocument,
    base: usize,
    row: usize,
}

impl crate::tui::search_ui::SearchTextProducer for DocumentSearchProducer<'_> {
    fn displayed_text(&self) -> &str {
        self.view.plain_row(self.row)
    }

    fn displayed_runs(&self, runs: &mut Vec<Run>) {
        self.view
            .row_position_runs::<true>(self.document, self.row, self.base, runs);
    }

    fn proved_row_start(&self) -> Option<crate::position::SnapshotPosition> {
        self.view
            .row_boundary_position(self.document, self.base, self.row, false)
            .map(crate::position::SnapshotPosition::Prepared)
    }

    fn proved_boundary(
        &self,
        byte: usize,
        affinity: Affinity,
    ) -> Option<crate::position::SnapshotPosition> {
        self.view
            .position_at_plain_byte_with_affinity(
                self.document,
                self.base,
                self.row,
                byte,
                affinity,
            )
            .map(crate::position::SnapshotPosition::Prepared)
    }
}

impl crate::tui::search_ui::SearchRows for DocumentSearchRows<'_> {
    type Producer<'a>
        = DocumentSearchProducer<'a>
    where
        Self: 'a;

    fn row_range(&self) -> std::ops::Range<usize> {
        self.row_range.clone()
    }

    fn check(&mut self) -> Result<(), String> {
        self.permit
            .map_or(Ok(()), crate::tui::async_open::WorkerPermit::check)
    }

    fn producer(&mut self, row: usize, _prove_boundaries: bool) -> Option<Self::Producer<'_>> {
        Some(DocumentSearchProducer {
            view: self.view,
            document: self.document,
            base: self.base,
            row,
        })
    }
}

impl App {
    /// Open the headings and elements that hide a line matching `query`;
    /// the matching source lines (local, one-based) in document order.
    pub(in crate::tui) fn reveal_line_matches(
        &mut self,
        query: &str,
        permit: &crate::worker::WorkerPermit,
    ) -> Vec<usize> {
        self.reveal_line_matches_in(query, permit, faces::current())
    }

    pub(super) fn reveal_line_matches_in(
        &mut self,
        query: &str,
        permit: &crate::worker::WorkerPermit,
        theme: &'static faces::ResolvedTheme,
    ) -> Vec<usize> {
        if query.is_empty() || self.folded.is_empty() {
            return Vec::new();
        }
        let before = self.folded.clone();
        if self.full_plain_lines.is_empty() {
            Renderer::default().render_document(
                self.buffer.prepared_document(),
                self.source_byte_base(),
                &RenderInput {
                    theme,
                    source: &self.source,
                    width: render_width(self.rendered_width),
                    color: false,
                    folded: &Folds::new(),
                    show_drawers: self.show_drawers,
                    highlight_source_blocks: true,
                    layout: self.paragraph_layout,
                    literals: self.literals.view(0..self.source.len()),
                    todo: None,
                    meta: None,
                },
                &mut self.full_view,
                None,
                false,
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
            if permit.check().is_err() {
                return Vec::new();
            }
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
        self.record_search_folds(&before);
        matched_lines
    }

    /// Open every folded list item, block or drawer that hides one of these
    /// source lines (local, one-based); whether any opened. Nested elements
    /// that hide the line all open; an element whose first line it is stays
    /// folded.
    pub(in crate::tui) fn reveal_folded_elements(&mut self, lines: &[usize]) -> bool {
        let items = crate::render::folded_elements(&self.source, &self.folded);
        let mut opened = false;
        for (item, hidden) in items {
            let hides = lines.iter().any(|line| {
                self.facts
                    .source_line_offsets
                    .get(line.wrapping_sub(1))
                    .is_some_and(|offset| hidden.contains(offset))
            });
            if hides {
                opened |= self.folded.remove(&item);
            }
        }
        opened
    }

    /// Carry a landing into worker geometry without selecting old rows.
    pub(in crate::tui) fn retain_stage_landing(&mut self, line: usize) {
        self.stage_landing = Some(line);
    }

    /// Position existing test fixtures on a source line. Production staged
    /// landings use `retain_stage_landing` without changing displayed rows.
    #[cfg(test)]
    pub(in crate::tui) fn select_line_for_stage(&mut self, line: usize) {
        if let Some(row) = self.view.row_for_line(line) {
            self.set_point_row(row);
            self.keep_point_visible();
        }
    }

    /// Rows matching `query`, within the narrowed subtree when narrowed.
    #[cfg(test)]
    pub(in crate::tui) fn matches(&self, query: &str) -> Vec<usize> {
        self.checked_search_candidates(SearchMode::Lines, query, || Ok(()))
            .expect("UI search cannot be cancelled")
    }

    /// Whether the outline item at `index` lies in the narrowed subtree, or
    /// the document is not narrowed.
    pub(in crate::tui) fn outline_item_in_narrowing(&self, index: usize) -> bool {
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

    pub(in crate::tui) fn checked_search_candidates(
        &self,
        mode: SearchMode,
        query: &str,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Vec<usize>, String> {
        let mut matches = Vec::new();
        if mode == SearchMode::Lines && query.is_empty() {
            return Ok(matches);
        }
        let matcher = Orderless::new(query);
        match mode {
            SearchMode::Lines => {
                let (start, end) = self.content_range();
                for (row, line) in self.view.plain_rows().enumerate().take(end).skip(start) {
                    check()?;
                    if matcher.matches(line) {
                        matches.push(row);
                    }
                }
            }
            SearchMode::Headings => {
                for (index, item) in self.outline.iter().enumerate() {
                    check()?;
                    if self.outline_item_in_narrowing(index) && matcher.matches(item.short_path()) {
                        matches.push(index);
                    }
                }
            }
        }
        Ok(matches)
    }

    pub(in crate::tui) fn search_candidates(&self, mode: SearchMode, query: &str) -> Vec<usize> {
        self.checked_search_candidates(mode, query, || Ok(()))
            .expect("UI search cannot be cancelled")
    }

    pub(in crate::tui) fn start_search(&mut self, direction: i8) {
        let origin = self.cursor;
        let origin_mark = self.current_mark();
        self.set_search(Some(Search {
            mode: SearchMode::Lines,
            session: search_ui::SearchSession::new(
                String::new(),
                0,
                direction,
                origin_mark.as_ref().and_then(|mark| mark.exact.clone()),
            ),
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: origin,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            fold_undo: Default::default(),
            matches: self.search_candidates(SearchMode::Lines, ""),
            selected: 0,
            wrap_start: 0,
        }));
        self.keep_point_visible();
    }

    pub(in crate::tui) fn start_outline_search(&mut self) {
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
            session: search_ui::SearchSession::new(
                String::new(),
                0,
                1,
                origin_mark.as_ref().and_then(|mark| mark.exact.clone()),
            ),
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: outline_index,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            fold_undo: Default::default(),
            matches,
            selected,
            wrap_start: 0,
        }));
        self.keep_point_visible();
    }

    #[cfg(test)]
    pub(in crate::tui) fn edit_search(&mut self, key: KeyEvent) {
        let tab_action = if self
            .search()
            .is_some_and(|search| search.mode == SearchMode::Lines)
        {
            search_ui::SearchTabAction::Complete
        } else {
            search_ui::SearchTabAction::Step
        };
        let action = search_ui::interpret_search_key(
            key,
            half_page(self.search_rows()) as isize,
            tab_action,
        );
        self.apply_search_input_action(action, None, Some(key), None);
    }

    /// Consume a resolved command for an active document search. Heading
    /// restart remains with the named window-command owner.
    pub(in crate::tui) fn search_input_command(
        &mut self,
        command: Option<crate::tui::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) -> bool {
        use crate::tui::keymap::Command as C;
        if self.search().is_none() && self.tree_search().is_none() {
            return false;
        }
        if !self
            .search()
            .is_some_and(|search| search.mode == SearchMode::Lines)
        {
            self.refresh_buffer_state();
        }
        if command == Some(C::SearchHeadings) {
            return false;
        }
        if self.tree_search().is_some() {
            return self.tree_search_input_command(command, key);
        }
        let Some(search) = self.search() else {
            return false;
        };
        let tab_action = if search.mode == SearchMode::Lines {
            search_ui::SearchTabAction::Complete
        } else {
            search_ui::SearchTabAction::Step
        };
        let owner = if search.mode == SearchMode::Lines {
            crate::tui::keymap::Mode::Isearch
        } else {
            crate::tui::keymap::Mode::HeadingSearch
        };
        let Some(action) = search_ui::interpret_search_command(
            command,
            key,
            half_page(self.search_rows()) as isize,
            tab_action,
        ) else {
            return false;
        };
        crate::tui::interaction_context::implementation(owner.name());
        self.apply_search_input_action(action, command, key, paste);
        true
    }

    fn apply_search_input_action(
        &mut self,
        action: search_ui::SearchKeyAction,
        command: Option<crate::tui::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) {
        match action {
            search_ui::SearchKeyAction::Recenter => self.recenter(),
            search_ui::SearchKeyAction::Cancel => self.cancel_search(),
            search_ui::SearchKeyAction::Accept => {
                self.land_search_stage();
                let displayed_folds = self.folded.clone();
                let peer_layout_changed = self.synchronize_buffer_state();
                if let Some(mut search) = self.take_search() {
                    let row = search
                        .session
                        .selected_boundary()
                        .map(|boundary| boundary.row);
                    let mut landing_line = None;
                    if let crate::tui::search_ui::SearchFinish::Accepted(Some(
                        crate::position::SnapshotPosition::Prepared(position),
                    )) = search.session.finish(true)
                        && let Some(row) = row
                    {
                        landing_line =
                            position
                                .byte()
                                .checked_sub(self.source_byte_base())
                                .map(|byte| {
                                    self.facts
                                        .source_line_offsets
                                        .partition_point(|start| *start <= byte)
                                });
                        self.install_search_point(row, position);
                    }
                    if search.mode == SearchMode::Lines {
                        let before = self.folded.clone();
                        let base = self.source_byte_base();
                        search.fold_undo.undo(&mut self.folded, base);
                        if let Some(line) = landing_line.filter(|line| *line > 0) {
                            self.reveal_line_ancestors(line, false);
                        }
                        if self.folded != before || peer_layout_changed {
                            // Point retains the selected source boundary across
                            // the layout that removes other matches' reveals.
                            self.prepare_search_fold_return(displayed_folds, landing_line);
                        }
                    }
                    self.push_mark_if_point_changed(search.origin_mark);
                    if search.mode == SearchMode::Headings {
                        self.place_jump();
                    } else {
                        self.keep_point_visible();
                    }
                }
            }
            search_ui::SearchKeyAction::Direction(direction) => self.search_direction(direction),
            search_ui::SearchKeyAction::Endpoint(last) => self.move_search_endpoint(last),
            search_ui::SearchKeyAction::Step { amount, wrap } => {
                self.move_search_match(amount, wrap)
            }
            search_ui::SearchKeyAction::Page(amount) => self.move_search_match(amount, false),
            search_ui::SearchKeyAction::Complete => {
                if self.complete_selected_search_word() {
                    self.refresh_search();
                }
            }
            search_ui::SearchKeyAction::Edit => {
                if self.search_mut().unwrap().session.edit(key.unwrap())
                    == search_ui::QueryEdit::Changed
                {
                    self.refresh_search();
                }
            }
            search_ui::SearchKeyAction::EditCommand(_) => {
                if self
                    .search_mut()
                    .unwrap()
                    .session
                    .edit_input(command, key, paste)
                    == search_ui::QueryEdit::Changed
                {
                    self.refresh_search();
                }
            }
            search_ui::SearchKeyAction::Ignore => {}
        }
    }

    pub(in crate::tui) fn refresh_search(&mut self) {
        if self
            .search()
            .is_some_and(|search| search.mode == SearchMode::Lines)
            && crate::worker::WorkerPermit::current().is_none()
        {
            self.request_search_work();
            return;
        }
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
        if mode == SearchMode::Lines && self.search().is_some_and(|s| s.origin_folded.is_some()) {
            // A newer key supersedes the stage in flight: the layout
            // shown is the one it started from.
            let superseded = self.search_stage.take().is_some();
            if superseded {
                // The pending stage is a projection, not fold authority.
                // Undo this search's edits below, retaining peer edits.
                self.pending_view = None;
                self.stage_drop = true;
            }
            self.stage_start = None;
            self.refresh_buffer_state();
            let mut displayed = self.folded.clone();
            self.undo_search_folds();
            if superseded {
                displayed = self.folded.clone();
            }
            let matched_lines = self.reveal_line_matches(
                &query,
                &crate::worker::WorkerPermit::current()
                    .expect("folded search preparation is worker-owned"),
            );
            if self.folded != displayed {
                if self.source.len() > STAGED_FOLD_BYTES {
                    // The new layout renders in the background; the
                    // one shown stays until it lands.
                    let revealed = std::mem::replace(&mut self.folded, displayed);
                    let landing = self.landing_match_line(&matched_lines, origin, direction);
                    self.stage_start =
                        Some(self.plan_stage((self.show_drawers, revealed, landing), true));
                    staged = true;
                } else {
                    self.reflow(self.width, self.height);
                }
            }
        }
        self.select_search_match(staged);
    }

    /// The source line of the match a search selects first from `origin`
    /// (a row) in `direction`, among the matching `lines` of the whole
    /// document: what the selection is once the layout shows them.
    pub(in crate::tui) fn landing_match_line(
        &self,
        lines: &[usize],
        origin: usize,
        direction: i8,
    ) -> Option<usize> {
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
    pub(in crate::tui) fn select_search_match(&mut self, staged: bool) {
        if self
            .search()
            .is_some_and(|search| search.mode == SearchMode::Lines)
            && crate::worker::WorkerPermit::current().is_none()
        {
            self.request_search_work();
            return;
        }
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
            let matches = &mut self.search_mut().unwrap().matches;
            std::mem::take(matches)
        } else {
            self.search_candidates(mode, &query)
        };
        let selected = self
            .search()
            .and_then(|search| search.occurrences.selected());
        let mut session = std::mem::take(&mut self.search_mut().unwrap().session);
        if mode == SearchMode::Lines {
            let point = selected
                .map(|match_| (match_.row, match_.start))
                .or_else(|| {
                    self.source_point().and_then(|point| {
                        self.view.presented_boundary_for_position(
                            self.buffer.prepared_document(),
                            self.source_byte_base(),
                            point,
                        )
                    })
                })
                .unwrap_or((origin, 0));
            let mut corpus = DocumentSearchRows {
                view: &self.view,
                document: self.buffer.prepared_document(),
                base: self.source_byte_base(),
                row_range: self.content_range().0..self.content_range().1,
                permit: None,
            };
            session
                .rebuild_from(
                    &mut corpus,
                    point,
                    crate::tui::search_ui::RebuildPurpose::QueryEdit,
                    &crate::worker::WorkerPermit::current()
                        .expect("document search preparation is worker-owned"),
                )
                .expect("UI search cannot be cancelled");
            matches.clear();
            matches.extend_from_slice(session.candidate_rows());
            session.capture_selected_anchors(&mut corpus);
        } else {
            session.occurrences.clear();
        }
        let selected = if mode == SearchMode::Lines {
            0
        } else {
            initial_search_selection(&matches, origin, direction < 0)
        };
        let search = self.search_mut().unwrap();
        search.session = session;
        search.matches = matches;
        if mode != SearchMode::Lines {
            search.selected = selected;
            search.wrap_start = 0;
        }
        search.rebase_if_wrapped();
        if staged {
            return;
        }
        let candidate = if mode == SearchMode::Lines {
            search
                .occurrences
                .selected()
                .map(|occurrence| occurrence.row)
        } else {
            search.matches.get(search.selected).copied()
        };
        if let Some(candidate) = candidate {
            self.preview_search_candidate(mode, candidate);
        } else if mode == SearchMode::Lines && query.is_empty() {
            self.set_point_row(self.search().unwrap().origin);
            if let Some(mark) = self.search().and_then(|search| search.origin_mark.clone()) {
                self.retain_exact_mark(&mark);
            }
            self.keep_point_visible();
        }
    }

    /// Show the layout a pending search stage renders now, on the UI
    /// thread, and drop the stage: the keys that step through matches and
    /// `RET` act on the match list and point of the layout that shows them.
    pub(in crate::tui) fn land_search_stage(&mut self) {
        self.land_search_stage_with_preview(true);
    }

    fn land_search_stage_with_preview(&mut self, preview: bool) {
        let started = self.search_stage.take().is_some();
        let queued = self.stage_start.take();
        if !started && queued.is_none() {
            return;
        }
        if let Some(plan) = queued {
            self.apply_stage_plan(&plan);
        }
        self.pending_view = None;
        self.stage_drop = started;
        self.reflow(self.width, self.height);
        self.select_search_match(!preview);
    }

    pub(in crate::tui) fn preview_search_candidate(&mut self, mode: SearchMode, candidate: usize) {
        match mode {
            SearchMode::Lines => {
                let Some(search) = self.search_mut() else {
                    return;
                };
                let mut session = std::mem::take(&mut search.session);
                let selected = session.occurrences.selected();
                if selected.is_some_and(|occurrence| occurrence.row == candidate) {
                    let mut corpus = DocumentSearchRows {
                        view: &self.view,
                        document: self.buffer.prepared_document(),
                        base: self.source_byte_base(),
                        row_range: self.content_range().0..self.content_range().1,
                        permit: None,
                    };
                    session.capture_selected_anchors(&mut corpus);
                    let anchor = session.selected_endpoint().cloned();
                    self.search_mut().unwrap().session = session;
                    if let Some(crate::position::SnapshotPosition::Prepared(position)) = anchor {
                        self.install_search_point(candidate, position);
                    }
                }
                self.center_search_match();
            }
            SearchMode::Headings => self.preview_outline_candidate(candidate),
        }
    }

    fn install_search_point(&mut self, row: usize, position: PreparedPosition) {
        self.cursor = row;
        self.point = Some(position);
        self.visual_point = None;
        self.cursor_visibility.explicit_motion();
    }

    pub(in crate::tui) fn preview_outline_candidate(&mut self, candidate: usize) {
        if self.outline[candidate].preamble {
            self.set_point_row(0);
            self.place_jump();
            return;
        }
        let before = self.folded.clone();
        let item_offset = self.outline[candidate].offset;
        let mut changed = false;
        let mut ancestor = self.outline[candidate].parent;
        while let Some(index) = ancestor {
            changed |= self.folded.reveal(self.outline[index].offset, false);
            ancestor = self.outline[index].parent;
        }
        self.record_search_folds(&before);
        if changed {
            self.reflow(self.width, self.height);
        }
        self.select_heading(item_offset);
        self.place_jump();
    }

    /// Center a search match, even near the end of the file, without
    /// scrolling out of the narrowed subtree.
    pub(in crate::tui) fn center_search_match(&mut self) {
        self.center_point(true);
    }

    pub(in crate::tui) fn move_search_match(&mut self, amount: isize, wrap: bool) {
        self.land_search_stage();
        let Some(search) = self.search_mut() else {
            return;
        };
        let moved = if search.mode == SearchMode::Lines {
            search.session.step(amount, wrap)
        } else {
            search_ui::SearchSelection::step(search, amount, wrap)
        };
        if !moved {
            return;
        }
        search.rebase_if_wrapped();
        let candidate = if search.mode == SearchMode::Lines {
            search.occurrences.selected().unwrap().row
        } else {
            search.matches[search.selected]
        };
        let mode = search.mode;
        self.preview_search_candidate(mode, candidate);
    }

    pub(in crate::tui) fn move_search_endpoint(&mut self, last: bool) {
        let staged = self.search_stage.is_some() || self.stage_start.is_some();
        if staged {
            self.land_search_stage_with_preview(false);
        }
        let Some(search) = self.search() else {
            return;
        };
        let count = if search.mode == SearchMode::Lines {
            search.occurrences.occurrences.len()
        } else {
            search.matches.len()
        };
        let selected = if search.mode == SearchMode::Lines {
            search.occurrences.selected
        } else {
            search.selected
        };
        let current_endpoint = if last { count.saturating_sub(1) } else { 0 };
        if count == 0 || (!staged && selected == current_endpoint) {
            return;
        }
        let Some(search) = self.search_mut() else {
            return;
        };
        if search.matches.is_empty() && search.mode == SearchMode::Headings {
            return;
        }
        let moved = if search.mode == SearchMode::Lines {
            search.occurrences.selected = current_endpoint;
            true
        } else {
            search.select_endpoint(last)
        };
        if !moved && !staged {
            return;
        }
        let Some(search) = self.search_mut() else {
            return;
        };
        search.rebase_if_wrapped();
        let candidate = if search.mode == SearchMode::Lines {
            search.occurrences.selected().unwrap().row
        } else {
            search.matches[search.selected]
        };
        let mode = search.mode;
        self.preview_search_candidate(mode, candidate);
    }

    pub(in crate::tui) fn complete_selected_search_word(&mut self) -> bool {
        let Some(search) = self.search() else {
            return false;
        };
        let Some(occurrence) = search.occurrences.selected() else {
            return false;
        };
        let content = self.view.plain_row(occurrence.row).to_owned();
        let search = self.search_mut().unwrap();
        search.complete_selected_word(&content)
    }

    pub(in crate::tui) fn search_direction(&mut self, direction: i8) {
        self.land_search_stage();
        let Some(search) = self.search_mut() else {
            return;
        };
        let is_line_search = search.mode == SearchMode::Lines;
        let moved = if is_line_search {
            search.search_direction(direction)
        } else {
            let changed = search.direction != direction;
            search.set_direction(direction);
            !changed
        };
        if let Some(selected) = search.occurrences.selected() {
            search.line_anchor = selected.row;
        }
        if is_line_search {
            if moved
                && let Some(candidate) = self
                    .search()
                    .and_then(|search| search.occurrences.selected().map(|selected| selected.row))
            {
                self.preview_search_candidate(SearchMode::Lines, candidate);
            }
        } else if moved {
            self.move_search_match(direction as isize, false);
        }
    }

    fn record_search_folds(&mut self, before: &Folds) {
        let origin = self.source_byte_base();
        let after = self.folded.clone();
        if let Some(search) = self.search_mut() {
            search.fold_undo.record(before, &after, origin);
        }
    }

    pub(super) fn undo_search_folds(&mut self) {
        let mut undo = self.search_mut().map(|s| std::mem::take(&mut s.fold_undo));
        if let Some(undo) = &mut undo {
            let base = self.source_byte_base();
            undo.undo(&mut self.folded, base);
        }
    }

    pub(in crate::tui) fn cancel_search(&mut self) {
        if let Some(work) = self.search_work.as_mut() {
            work.cancel();
        }
        let displayed_folds = self.folded.clone();
        let peer_layout_changed = self.synchronize_buffer_state();
        if let Some(mut search) = self.take_search() {
            let disposition = search.session.finish(false);
            // The layout shown: the one a stage in flight started from.
            if self.search_stage.take().is_some() {
                self.pending_view = None;
                self.stage_drop = true;
            }
            self.stage_start = None;
            let before = self.folded.clone();
            let base = self.source_byte_base();
            search.fold_undo.undo(&mut self.folded, base);
            if self.folded != before || peer_layout_changed {
                self.prepare_search_fold_return(displayed_folds, None);
            }
            self.set_point_row(search.origin);
            if let Some(mark) = &search.origin_mark {
                self.retain_exact_mark(mark);
            } else if let crate::tui::search_ui::SearchFinish::Cancelled(Some(
                crate::position::SnapshotPosition::Prepared(position),
            )) = disposition
            {
                self.point = Some(position);
            }
            self.top = search.origin_top;
        }
    }

    fn prepare_search_fold_return(&mut self, before: Folds, landing: Option<usize>) {
        if crate::worker::WorkerPermit::current().is_some() {
            self.reflow(self.width, self.height);
        } else {
            let proposed = std::mem::replace(&mut self.folded, before);
            self.stage_start = Some(self.plan_stage((self.show_drawers, proposed, landing), false));
        }
    }

    pub(in crate::tui) fn active_query(&self) -> &str {
        self.search()
            .filter(|search| search.mode == SearchMode::Lines)
            .map_or_default(|search| search.query.as_str())
    }
}

impl App {
    pub(in crate::tui) fn search(&self) -> Option<&Search> {
        match &self.mode {
            ViewMode::Search(search) => Some(search),
            _ => None,
        }
    }

    pub(in crate::tui) fn search_mut(&mut self) -> Option<&mut Search> {
        match &mut self.mode {
            ViewMode::Search(search) => Some(search),
            _ => None,
        }
    }

    /// Starts a search in the contents, or with `None` ends one.
    pub(in crate::tui) fn set_search(&mut self, search: Option<Search>) {
        self.search_work_generation = self.search_work_generation.wrapping_add(1);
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

    pub(in crate::tui) fn take_search(&mut self) -> Option<Search> {
        self.search_work_generation = self.search_work_generation.wrapping_add(1);
        match std::mem::replace(&mut self.mode, ViewMode::Contents) {
            ViewMode::Search(search) => Some(search),
            other => {
                self.mode = other;
                None
            }
        }
    }
}
