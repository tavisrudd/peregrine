//! Existing document search, reveal and staged landing methods.
//! Fields, callers and control flow retain their existing owners.

use super::*;

impl App {
    /// Open the headings and elements that hide a line matching `query`;
    /// the matching source lines (local, one-based) in document order.
    pub(in crate::tui) fn reveal_line_matches(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() || self.folded.is_empty() {
            return Vec::new();
        }
        let before = self.folded.clone();
        if self.full_plain_lines.is_empty() {
            self.full_view = crate::render::render_view_with_source_highlighting(
                &self.source,
                crate::tui::window::render_width(self.rendered_width),
                false,
                &Folds::new(),
                self.show_drawers,
                true,
                self.paragraph_layout,
                self.literals.view(0..self.source.len()),
                Some(self.buffer.document.todo_keywords()),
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

    /// Put the cursor on `line` in the current view before a background render
    /// with no quick preview, so the render lands with that line selected
    /// rather than whatever follows a newly folded cursor line.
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

    /// [`App::matches`] for a search key: a query that only extends the last
    /// one scans the rows that matched it.
    pub(in crate::tui) fn line_matches(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        let range = self.content_range();
        let previous = self
            .layout_matches
            .take()
            .filter(|(scanned, _)| *scanned == range);
        let matcher = Orderless::new(query);
        fn collect<'a>(
            candidates: impl Iterator<Item = (usize, &'a str)>,
            matcher: &Orderless,
        ) -> (Vec<usize>, Vec<(usize, usize)>) {
            let mut rows = Vec::new();
            let mut positions = Vec::new();
            let mut scratch = Vec::new();
            for (row, text) in candidates {
                if matcher.matches(text) {
                    rows.push(row);
                    matcher.ranges_into(text, &mut scratch);
                    if let Some(character) = scratch.iter().map(|range| range.0).min() {
                        positions.push((row, char_to_byte(text, character)));
                    }
                }
            }
            (rows, positions)
        }
        let (rows, positions) = match previous
            .as_ref()
            .and_then(|(_, rows)| rows.candidates_for(query))
        {
            Some(candidates) => collect(
                candidates
                    .iter()
                    .map(|row| (*row, self.view.plain_row(*row))),
                &matcher,
            ),
            None => collect(
                (range.0..range.1).map(|row| (row, self.view.plain_row(row))),
                &matcher,
            ),
        };
        self.layout_matches = Some((
            range,
            MatchedRows::with_positions(query, rows.clone(), positions),
        ));
        rows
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
                    if self.outline_item_in_narrowing(index) && matcher.matches(item.path.as_str())
                    {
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
            query: String::new(),
            input_cursor: 0,
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: origin,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            fold_undo: Default::default(),
            direction,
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
            query: String::new(),
            input_cursor: 0,
            origin,
            origin_top: self.top,
            origin_mark,
            origin_candidate: outline_index,
            line_anchor: origin,
            origin_folded: Some(self.folded.clone()),
            fold_undo: Default::default(),
            direction: 1,
            matches,
            selected,
            wrap_start: 0,
        }));
        self.keep_point_visible();
    }

    pub(in crate::tui) fn edit_search(&mut self, key: KeyEvent) {
        if let Some(last) = search_ui::selection_key_endpoint(key) {
            self.move_search_endpoint(last);
            return;
        }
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
                KeyCode::Left => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor = search.input_cursor.saturating_sub(1);
                }
                KeyCode::Right => {
                    let search = self.search_mut().unwrap();
                    search.input_cursor =
                        (search.input_cursor + 1).min(search.query.chars().count());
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

    pub(in crate::tui) fn refresh_search(&mut self) {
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
            let matched_lines = self.reveal_line_matches(&query);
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
                self.set_point_row(candidate);
                if let Some(byte) = self
                    .layout_matches
                    .as_ref()
                    .and_then(|(_, matches)| matches.position(candidate))
                {
                    self.set_prepared_point_from_row_byte(candidate, byte);
                }
                self.center_search_match();
            }
            SearchMode::Headings => self.preview_outline_candidate(candidate),
        }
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
        if !search.step(amount, wrap) {
            return;
        }
        search.rebase_if_wrapped();
        let candidate = search.matches[search.selected];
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
        let current_endpoint = if last {
            search.matches.len().saturating_sub(1)
        } else {
            0
        };
        if search.matches.is_empty() || (!staged && search.selected == current_endpoint) {
            return;
        }
        let Some(search) = self.search_mut() else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let moved = search.select_endpoint(last);
        if !moved && !staged {
            return;
        }
        let Some(search) = self.search_mut() else {
            return;
        };
        search.rebase_if_wrapped();
        let candidate = search.matches[search.selected];
        let mode = search.mode;
        self.preview_search_candidate(mode, candidate);
    }

    pub(in crate::tui) fn complete_selected_search_word(&mut self) -> bool {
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

    pub(in crate::tui) fn search_direction(&mut self, direction: i8) {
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

    fn record_search_folds(&mut self, before: &Folds) {
        let origin = self.source_byte_base;
        let after = self.folded.clone();
        if let Some(search) = self.search_mut() {
            search.fold_undo.record(before, &after, origin);
        }
    }

    fn undo_search_folds(&mut self) {
        let mut undo = self.search_mut().map(|s| std::mem::take(&mut s.fold_undo));
        if let Some(undo) = &mut undo {
            undo.undo(&mut self.folded, self.source_byte_base);
        }
    }

    pub(in crate::tui) fn cancel_search(&mut self) {
        self.refresh_buffer_state();
        if let Some(mut search) = self.take_search() {
            // The layout shown: the one a stage in flight started from.
            if self.search_stage.take().is_some() {
                self.pending_view = None;
                self.stage_drop = true;
            }
            self.stage_start = None;
            let before = self.folded.clone();
            search
                .fold_undo
                .undo(&mut self.folded, self.source_byte_base);
            if self.folded != before {
                self.reflow(self.width, self.height);
            }
            self.set_point_row(search.origin);
            if let Some(mark) = &search.origin_mark {
                self.retain_exact_mark(mark);
            }
            self.top = search.origin_top;
        }
    }

    pub(in crate::tui) fn active_query(&self) -> &str {
        self.search()
            .filter(|search| search.mode == SearchMode::Lines)
            .map_or("", |search| search.query.as_str())
    }
}
