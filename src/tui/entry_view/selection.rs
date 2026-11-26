//! Selection adapters over the same entry query, projection and preview controller.
use super::*;
use crate::faces;

use crate::selection::{CandidateId, Target as SelectionTarget};
use crate::source_outline::OutlineLevels;
use std::collections::HashMap;

/// The listing's modeline details while the session has selections; empty
/// without any, so the file metadata shows.
pub(super) fn collection_status(total: usize, listed: usize) -> String {
    if total == 0 {
        return String::new();
    }
    format!(
        "{total} selected · {} not listed",
        total.saturating_sub(listed)
    )
}

pub(super) struct ReviewOrigin {
    query: String,
    cursor: usize,
    focus: Option<EntryIdentity>,
}
/// The candidate selecting `row` takes: the provider's own, else one built
/// now from the row's target, as only a selected row needs one.
fn row_candidate(row: &EntryRow) -> Option<Arc<Candidate>> {
    if let Some(candidate) = &row.candidate {
        return Some(candidate.clone());
    }
    let (path, _) = row.target.as_ref()?;
    let label = crate::paths::display_path(path);
    Some(match row.selects {
        RowSelects::Nothing => return None,
        RowSelects::Directory => crate::directory::directory_candidate_for(path.clone(), label),
        RowSelects::File => crate::directory::candidate_for(path.clone(), None, label),
        RowSelects::Location => {
            let hint = row.location.clone()?;
            let label = match row.hit_line_column {
                Some((line, column)) => format!("{label}:{line}:{column}"),
                None => format!("{label} (byte {})", hint.byte),
            };
            crate::directory::candidate_for(path.clone(), Some(hint), label)
        }
    })
}

/// The listing's marks for the session's selections, keyed by the listing's
/// own entry indices and stamped with the collection revision and the facts
/// they were built from. They are rebuilt only when either changes, at
/// O(selections) path lookups; query projection never reads them, and
/// drawing looks up only the rows it paints ([`MarkedRows`]).
#[derive(Default)]
pub(super) struct SelectionMarks {
    /// (session id, collection revision, listing revision) the marks were
    /// built from.
    stamp: Option<(u64, u64, u64)>,
    /// Members in the collection the marks were built from: zero means no
    /// row can be marked, which drawing tests with one branch.
    members: usize,
    /// (entry, the byte of a selected position, member index), sorted.
    marks: Vec<(usize, Option<usize>, u32)>,
    /// Members by key, for rows that carry their own candidate (review).
    ids: HashMap<CandidateId, u32>,
    /// The (total, listed) counts `collection_status` was written for.
    status: Option<(usize, usize)>,
}

impl SelectionMarks {
    /// The gutter of `row`: the `picker-collected` background when it is
    /// selected, `!` when that selection awaits validation. No allocation.
    fn gutter(&self, row: &EntryRow, collection: Option<&SelectionSnapshot>) -> TreeGutter {
        if self.members == 0 {
            return TreeGutter::default();
        }
        let member = if let Some(candidate) = &row.candidate {
            self.ids.get(&candidate.id).copied()
        } else if let Some(entry) = row.entry
            && row.selects != RowSelects::Nothing
        {
            let byte = (row.selects == RowSelects::Location)
                .then(|| row.location.as_ref().map(|hint| hint.byte))
                .flatten();
            self.marks
                .binary_search_by(|(e, b, _)| (*e, *b).cmp(&(entry, byte)))
                .ok()
                .map(|found| self.marks[found].2)
        } else {
            None
        };
        let Some(member) = member.and_then(|index| {
            collection?
                .members
                .get(index as usize)
                .map(|m| (m, collection))
        }) else {
            return TreeGutter::default();
        };
        let (member, collection) = member;
        let changed = match (&member.target, &row.location) {
            (SelectionTarget::Location { hint, .. }, Some(shown)) => hint.stamp != shown.stamp,
            _ => false,
        };
        let unresolved =
            changed || collection.is_some_and(|shown| shown.unresolved.contains(&member.id));
        TreeGutter {
            background: faces::PICKER_COLLECTED.get().bg,
            marker: unresolved.then_some('!'),
        }
    }
}

/// The installed rows with the selection marks read as they are drawn.
pub(super) struct MarkedRows<'a> {
    pub(super) rows: &'a EntryProjection,
    pub(super) marks: &'a SelectionMarks,
    pub(super) collection: Option<&'a SelectionSnapshot>,
}
impl OutlineLevels for MarkedRows<'_> {
    fn entry_count(&self) -> usize {
        self.rows.entry_count()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.rows.entry_level(entry)
    }
}
impl TreeEntries for MarkedRows<'_> {
    fn styled_row(&self, entry: usize) -> &str {
        self.rows.styled_row(entry)
    }
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.rows.source_anchor(entry)
    }
    fn prepared_matches(&self, entry: usize) -> Option<&[(usize, usize)]> {
        self.rows.prepared_matches(entry)
    }
    fn match_face(&self) -> crate::faces::FaceId {
        self.rows.match_face()
    }
    fn gutter(&self, entry: usize) -> TreeGutter {
        self.marks.gutter(&self.rows.rows[entry], self.collection)
    }
}

impl EntryWindow {
    /// Rebuild the marks when the shown collection or the listing's facts
    /// changed since they were built.
    fn refresh_marks(&mut self) {
        let Some(collection) = &self.collection else {
            self.marks.stamp = None;
            self.marks.members = 0;
            self.marks.marks.clear();
            self.marks.ids.clear();
            return;
        };
        // The listing's revision changes whenever it adopts new facts.
        let stamp = (collection.session_id, collection.revision, self.revision);
        if self.marks.stamp == Some(stamp) {
            return;
        }
        self.marks.stamp = Some(stamp);
        self.marks.members = collection.members.len();
        self.marks.marks.clear();
        self.marks.ids.clear();
        for (index, member) in collection.members.iter().enumerate() {
            let index = index as u32;
            self.marks.ids.insert(member.id.clone(), index);
            if let Some(entry) = self.snapshot.entry_at(member.target.path()) {
                self.marks.marks.push((entry, member.target.byte(), index));
            }
        }
        self.marks.marks.sort_unstable();
    }

    /// The gutter row `row` draws with.
    #[cfg(test)]
    pub(super) fn row_gutter(&self, row: usize) -> TreeGutter {
        self.marks
            .gutter(&self.projection.rows[row], self.collection.as_deref())
    }

    /// Bring the marks up to date and write the modeline's counts: the
    /// selections, and how many of them the current query does not list.
    /// O(selections) for a listing with entry indices, with no per-row pass;
    /// it allocates only when the counts change.
    pub(super) fn refresh_selection_status(&mut self) {
        self.refresh_marks();
        let Some(collection) = &self.collection else {
            self.marks.status = None;
            self.collection_status.clear();
            return;
        };
        let query = self.query_facts.as_ref().map(|facts| facts.query());
        let listed = if self.review_origin.is_some() {
            // The review lists the collection itself.
            self.projection.rows.len()
        } else if !self.snapshot.indexes_entries() {
            // A provider without entry indices (test providers): its rows
            // carry their own candidates.
            self.projection
                .rows
                .iter()
                .filter(|row| {
                    row.candidate
                        .as_ref()
                        .is_some_and(|candidate| self.marks.ids.contains_key(&candidate.id))
                })
                .count()
        } else {
            // A position shows as its own row only under a content query.
            let contents = query.is_some_and(|query| query.reads_file_contents());
            self.marks
                .marks
                .iter()
                .filter(|(entry, byte, _)| {
                    (byte.is_none() || contents)
                        && query
                            .and_then(|query| query.lists_entry(*entry))
                            .unwrap_or(true)
                })
                .count()
        };
        let counts = (
            collection.members.len(),
            listed.min(collection.members.len()),
        );
        if self.marks.status != Some(counts) {
            self.marks.status = Some(counts);
            self.collection_status = collection_status(counts.0, counts.1);
        }
    }
}
impl crate::tui::selectable::Selectable for EntryWindow {
    /// The focused row's own target: a file row its file, a directory row
    /// its directory, a content-search hit its position.
    fn selectable(
        &self,
        _path: &Path,
        _revision: Option<&str>,
    ) -> Result<crate::tui::selectable::AtPoint, &'static str> {
        let (candidate, captured) = self.focused_selection()?;
        Ok(crate::tui::selectable::AtPoint::Row(candidate, captured))
    }
    /// The focused row, the target `Tab` would select.
    fn implicit_exit_target(&self) -> Option<crate::tui::selectable::ExitTarget<'_>> {
        let (candidate, captured) = self.focused_selection().ok()?;
        Some(crate::tui::selectable::ExitTarget::Row(candidate, captured))
    }
}
impl EntryWindow {
    /// What the focused row selects, with the facts kept with it.
    pub(super) fn focused_selection(
        &self,
    ) -> Result<(Arc<Candidate>, crate::tui::selection::Captured), &'static str> {
        let candidate = self
            .focused_candidate()
            .ok_or("This entry cannot be selected")?;
        let mut captured = self.captured(&candidate, self.focused_line_column());
        if let Some(excerpt) = self.focused_hit_excerpt() {
            captured.context = pere_text::sanitize_label_owned(excerpt.trim().to_owned());
        }
        Ok((candidate, captured))
    }
    /// The excerpt of the focused row's content-search hit.
    fn focused_hit_excerpt(&self) -> Option<&str> {
        let row = self
            .selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows.get(*row))
            .filter(|row| row.selects == RowSelects::Location)?;
        self.query_facts
            .as_ref()?
            .hit_excerpt(row.entry?, row.location.as_ref()?.byte)
    }
    /// The line and column of the position the focused row selects: the
    /// startup location's, else its content-search hit's.
    fn focused_line_column(&self) -> Option<(usize, usize)> {
        if let Some(location) = self.active_startup_location() {
            return Some(location.line_column);
        }
        self.selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows.get(*row))
            .filter(|row| row.selects == RowSelects::Location)
            .and_then(|row| row.hit_line_column)
    }
    /// The facts a selection from this listing keeps: the listing's
    /// modeline name and mode, and the row's label.
    fn captured(
        &self,
        candidate: &Candidate,
        line_column: Option<(usize, usize)>,
    ) -> crate::tui::selection::Captured {
        let buffer = crate::tui::modeline::buffer_label(self.buffer.mode, self.root(), None);
        crate::tui::selection::Captured {
            line_column,
            ..crate::tui::selection::Captured::row(candidate, buffer, self.buffer.mode)
        }
    }
    /// The form of `candidate` the pick's `--types` policy returns (its
    /// directory when only directories are allowed); a plain listing admits
    /// everything.
    pub(super) fn admit_pick(&self, candidate: &Arc<Candidate>) -> Option<Arc<Candidate>> {
        match self.pick_types {
            Some(types) => types.admit(candidate),
            None => Some(candidate.clone()),
        }
    }
    pub(super) fn collect_preview_candidate(
        &mut self,
        candidate: Arc<Candidate>,
        line_column: Option<(usize, usize)>,
        session: &mut SelectionSession,
    ) {
        self.cancel_accept();
        let captured = self.captured(&candidate, line_column);
        self.record_collection_result(session.collect(candidate, captured));
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
    }

    fn record_collection_result(
        &mut self,
        result: Result<bool, crate::tui::selection::SelectionError>,
    ) -> bool {
        match result {
            Ok(_) => {
                self.collection_error = None;
                true
            }
            Err(error) => {
                self.collection_error = Some(error.to_string());
                false
            }
        }
    }
    pub(in crate::tui) fn pick_configured(&self) -> bool {
        self.pick_types.is_some()
    }
    pub(in crate::tui) fn pick_initial_error(&self) -> Option<&str> {
        (self.unprepared && !self.opening_pending && !self.notice.is_empty())
            .then_some(self.notice.as_str())
    }
    pub(in crate::tui) fn configure_pick(
        &mut self,
        options: &crate::pick::Options,
        query: Option<String>,
    ) {
        self.set_pick_options(options.types, options.lighter(), query);
        self.query_key = None;
        self.schedule();
    }
    /// The pick that configured this listing ended (`M-p`): it lists,
    /// selects and accepts as an ordinary listing again, showing `hint`
    /// while its query is empty.
    pub(in crate::tui) fn end_pick(&mut self, hint: &'static str) {
        self.dirty |= ENTRY_COLLECTION;
        self.pick_types = None;
        self.pick_lighter.clear();
        self.hint = Some(hint);
        self.cancel_accept();
    }
    pub(super) fn configure_pick_startup(&mut self, startup: &super::PickStartup) {
        self.set_pick_options(
            startup.types,
            startup.lighter.clone(),
            Some(startup.query.clone()),
        );
    }
    fn set_pick_options(
        &mut self,
        types: crate::pick::Types,
        lighter: String,
        query: Option<String>,
    ) {
        self.dirty |= ENTRY_COLLECTION;
        self.pick_types = Some(types);
        self.pick_lighter = lighter;
        self.hint = None;
        self.search_options.kinds = types.entry_kinds();
        if let Some(query) = query {
            // File-only queries ignore the occurrence option; content queries
            // start with individual physical-line candidates.
            self.search_options.occurrences = true;
            self.query = query;
            self.input_cursor = self.query.len();
        }
    }
    pub(in crate::tui) fn pick_ready(&self) -> bool {
        self.selection_ready()
            && !self.opening_pending()
            && !self.startup_location_pending()
            && !(self.selected_target().is_none() && self.discovery_pending())
    }
    pub(in crate::tui) fn defer_pick_accept(&mut self) {
        self.pending_accept = true;
        self.dirty |= ENTRY_PREVIEW;
    }
    pub(in crate::tui) fn pick_authority(&self) -> PickAuthority {
        PickAuthority {
            revision: self.revision,
            query: self.query_generation,
            refresh: self.refresh_generation,
            focus: self.selected,
        }
    }
    #[cfg(test)]
    pub(in crate::tui) fn pick_query_focus(&self) -> (u64, usize) {
        (self.query_generation, self.selected)
    }
    pub(in crate::tui) fn focused_candidate(&self) -> Option<Arc<Candidate>> {
        if let Some(location) = self.active_startup_location() {
            return Some(location.candidate.clone());
        }
        if self.startup_location.is_some() {
            return None;
        }
        self.selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows.get(*row))
            .and_then(row_candidate)
    }
    pub(in crate::tui) fn focused_directory(&self) -> bool {
        self.selected_target()
            .is_some_and(|(_, directory)| *directory)
    }
    pub(in crate::tui) fn pick_notice(&mut self, notice: String) {
        self.collection_error = Some(notice);
    }
    pub(in crate::tui) fn cancel_pick_notice(&mut self) {
        if self.collection_error.as_deref() == Some("Validating selection…") {
            self.collection_error = None;
        }
    }
    /// Synchronize only when window authority changes. Warm polling borrows scalars.
    pub(in crate::tui) fn poll_selection(
        &mut self,
        session: Option<&mut SelectionSession>,
    ) -> bool {
        // Without a dirty bit, a listing syncs only when the session's
        // selections changed since its snapshot (another window selected,
        // or it has none yet): two scalar comparisons on a warm poll.
        let shown = match (&self.collection, session.as_deref()) {
            (Some(shown), Some(session)) => {
                shown.session_id == session.id() && shown.revision == session.revision()
            }
            (None, None) => true,
            _ => false,
        };
        if self.dirty & ENTRY_COLLECTION == 0 && shown {
            return false;
        }
        self.dirty &= !ENTRY_COLLECTION;
        if self.dirty == 0 {
            self.retry_interval = ENTRY_WORK_POLL;
        }
        #[cfg(test)]
        {
            self.collection_entries += 1;
        }
        let Some(session) = session else {
            if self.collection.is_none() {
                return false;
            }
            self.collection = None;
            self.pending_selection = None;
            self.collection_error = None;
            if self.review_origin.is_some() {
                self.leave_review();
                self.query_key = None;
                self.schedule();
            }
            self.refresh_selection_status();
            return true;
        };
        let mut changed = false;
        let refresh = self
            .buffer
            .current
            .try_lock()
            .ok()
            .map(|value| value.refresh_generation);
        if refresh.is_none() {
            self.dirty |= ENTRY_COLLECTION;
        }
        if let Some(refresh) = refresh
            && refresh != self.validation_revision
        {
            self.validation_revision = refresh;
            // A window that has not shown the selections yet (a menu just
            // opened over them, such as the zoxide menu, which refreshes
            // as it opens) adopts its facts: nothing it showed has changed.
            if self.collection.is_some() {
                changed |= session.invalidate_validation();
            }
        }
        let current = self.collection.as_ref().is_some_and(|value| {
            value.session_id == session.id() && value.revision == session.revision()
        });
        if !current {
            self.collection = Some(session.snapshot());
            // Only the review lists the collection itself; other listings
            // repaint their marks without a new query.
            if self.review_origin.is_some() {
                self.query_key = None;
                self.schedule();
            }
            self.cancel_accept();
            self.refresh_selection_status();
            changed = true;
        }
        if self.pending_selection.is_some() && self.selection_ready() {
            let command = self.pending_selection.take().expect("pending command");
            self.selection_command(command, Some(session));
            changed = true;
        }
        if self.pending_selection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        changed
    }
    fn selection_ready(&self) -> bool {
        self.query_job.is_none() && self.job.is_none() && self.refresh.is_none()
    }
    pub(in crate::tui) fn selection_pending(&self) -> bool {
        self.pending_selection.is_some()
    }
    pub(in crate::tui) fn cancel_selection_input(&mut self) {
        self.pending_selection = None;
    }
    pub(in crate::tui) fn selection_command(
        &mut self,
        command: Command,
        session: Option<&mut SelectionSession>,
    ) -> bool {
        if !matches!(
            command,
            Command::SelectionDwim
                | Command::PickerCollectFile
                | Command::PickerClearSelection
                | Command::PickerReviewSelection
        ) {
            return false;
        }
        let Some(session) = session else {
            return false;
        };
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
        self.cancel_accept();
        self.collection_error = None;
        match command {
            Command::PickerClearSelection => {
                session.clear();
            }
            Command::PickerReviewSelection => {
                if self.review_origin.is_some() {
                    self.leave_review();
                } else {
                    self.review_origin = Some(ReviewOrigin {
                        query: std::mem::take(&mut self.query),
                        cursor: self.input_cursor,
                        focus: self.selected_identity(),
                    });
                    self.input_cursor = 0;
                    self.preferred_target = None;
                }
                self.query_key = None;
                self.schedule();
            }
            Command::SelectionDwim | Command::PickerCollectFile => {
                if !self.selection_ready() {
                    self.pending_selection = Some(command);
                    return true;
                }
                let (candidate, captured) = match self.focused_selection() {
                    Ok(selection) => selection,
                    Err(error) => {
                        self.collection_error = Some(error.to_owned());
                        return true;
                    }
                };
                let result = if command == Command::PickerCollectFile {
                    let Some(file) = self
                        .query_facts
                        .as_ref()
                        .and_then(|facts| facts.containing_file(&candidate))
                    else {
                        self.collection_error =
                            Some("This candidate has no collectible file".to_owned());
                        return true;
                    };
                    let Some(file) = self.admit_pick(&file) else {
                        self.collection_error =
                            Some("File results are excluded by --types".to_owned());
                        return true;
                    };
                    let captured = self.captured(&file, None);
                    session.collect(file, captured)
                } else {
                    let Some(admitted) = self.admit_pick(&candidate) else {
                        self.collection_error =
                            Some("This result type is excluded by --types".to_owned());
                        return true;
                    };
                    let captured = if Arc::ptr_eq(&admitted, &candidate) {
                        captured
                    } else {
                        self.captured(&admitted, None)
                    };
                    session.toggle(admitted, captured)
                };
                if self.record_collection_result(result) && command == Command::SelectionDwim {
                    self.step_match(true);
                }
            }
            _ => unreachable!(),
        }
        self.dirty |= ENTRY_COLLECTION;
        self.poll_selection(Some(session));
        true
    }
    fn leave_review(&mut self) {
        if let Some(origin) = self.review_origin.take() {
            self.query = origin.query;
            self.input_cursor = origin.cursor;
            self.preferred_target = origin.focus;
        }
    }
}

pub(super) struct ReviewQuery {
    candidates: Vec<Arc<Candidate>>,
    indices: Vec<u32>,
    #[cfg(test)]
    visits: usize,
}
impl ReviewQuery {
    pub(super) fn prepare_from(
        snapshot: Arc<SelectionSnapshot>,
        query: &str,
        bases: &[Option<(&str, &dyn EntryQuery)>],
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        use crate::search_pattern::QueryOptions;
        let matcher = crate::search_pattern::Orderless::new(query);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let base = refining_candidates(query, QueryOptions::default(), bases);
        let all = 0..if base.is_some() {
            0
        } else {
            snapshot.members.len() as u32
        };
        let mut candidates = Vec::new();
        let mut indices = Vec::new();
        #[cfg(test)]
        let mut visits = 0;
        for index in all.chain(base.into_iter().flatten().copied()) {
            permit.check()?;
            #[cfg(test)]
            {
                visits += 1;
            }
            let member = &snapshot.members[index as usize];
            if matcher.matches(&member.label) {
                candidates.push(member.clone());
                indices.push(index);
            }
        }
        Ok(Self {
            candidates,
            indices,
            #[cfg(test)]
            visits,
        })
    }
}
impl EntryQuery for ReviewQuery {
    fn cache_retained_bytes(&self) -> Option<usize> {
        Some(
            std::mem::size_of::<Self>()
                .saturating_add(self.candidates.capacity() * std::mem::size_of::<Arc<Candidate>>())
                .saturating_add(self.indices.capacity() * std::mem::size_of::<u32>())
                .saturating_add(
                    self.candidates
                        .iter()
                        .map(|candidate| candidate.retained_bytes())
                        .sum::<usize>(),
                ),
        )
    }
    fn candidate_indices(&self) -> Option<&[u32]> {
        Some(&self.indices)
    }
    #[cfg(test)]
    fn candidate_visits(&self) -> Option<usize> {
        Some(self.visits)
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        (!matches!(candidate.target, SelectionTarget::Directory(_)))
            .then(|| candidate.containing_file())
    }
    fn project(
        &self,
        budget: usize,
        _columns: usize,
        selected: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let mut rows = Vec::new();
        for candidate in &self.candidates {
            permit.check()?;
            rows.push(EntryRow {
                candidate: Some(candidate.clone()),
                entry: None,
                selects: RowSelects::Nothing,
                link: None,
                hit_line_column: None,
                text: candidate.label.clone(),
                highlights: Vec::new(),
                level: 0,
                matched: true,
                target: Some((
                    candidate.target.path().to_owned(),
                    matches!(candidate.target, SelectionTarget::Directory(_)),
                )),
                location: match &candidate.target {
                    SelectionTarget::File(_) | SelectionTarget::Directory(_) => None,
                    SelectionTarget::Location { hint, .. } => Some(hint.clone()),
                },
            });
        }
        Ok(EntryProjection {
            segments: Vec::new(),
            keyboard_start_row: 0,
            match_face: crate::faces::SEARCH_MATCH,
            matched: rows.len(),
            overflow: rows.len() > budget,
            partial: false,
            selected: selected.map(Path::to_owned).or_else(|| {
                rows.first()
                    .and_then(|row| row.target.as_ref().map(|value| value.0.clone()))
            }),
            rows,
        })
    }
}

#[cfg(test)]
mod tests;
