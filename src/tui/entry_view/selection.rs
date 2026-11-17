//! Selection adapters over the same entry query, projection and preview controller.
use super::*;
use crate::faces;

use crate::selection::{CandidateId, Target as SelectionTarget};
use std::collections::{HashMap, HashSet};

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
impl Prepared {
    pub(super) fn decorate_selection(&mut self, snapshot: &SelectionSnapshot) {
        let selected: HashMap<_, _> = snapshot
            .members
            .iter()
            .map(|value| (&value.id, value))
            .collect();
        let targets: HashMap<_, _> = snapshot
            .members
            .iter()
            .map(|value| (&value.target, value))
            .collect();
        let mut listed = HashSet::<&CandidateId>::new();
        for row in &mut self.projection.rows {
            let retained = row.candidate.as_ref().and_then(|value| {
                selected
                    .get(&value.id)
                    .or_else(|| targets.get(&value.target))
                    .copied()
            });
            let member = retained.is_some();
            let unresolved = retained.is_some_and(|retained| {
                listed.insert(&retained.id);
                snapshot.unresolved.contains(&retained.id)
                    || row
                        .candidate
                        .as_ref()
                        .is_some_and(|value| value.target != retained.target)
            });
            let face = faces::PICKER_COLLECTED.get();
            row.gutter = TreeGutter {
                background: if member { face.bg } else { None },
                marker: unresolved.then_some('!'),
            };
        }
        let hidden = snapshot
            .members
            .iter()
            .filter(|value| !listed.contains(&value.id))
            .count();
        self.collection_status =
            collection_status(snapshot.members.len(), snapshot.members.len() - hidden);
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
}
impl EntryWindow {
    /// What the focused row selects, with the facts kept with it.
    fn focused_selection(
        &self,
    ) -> Result<(Arc<Candidate>, crate::tui::selection::Captured), &'static str> {
        let candidate = self
            .focused_candidate()
            .ok_or("This entry cannot be selected")?;
        let captured = self.captured(&candidate, None);
        Ok((candidate, captured))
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
        self.set_pick_options(options.types, query);
        self.query_key = None;
        self.schedule();
    }
    pub(super) fn configure_pick_startup(&mut self, startup: &super::PickStartup) {
        self.set_pick_options(startup.types, Some(startup.query.clone()));
    }
    fn set_pick_options(&mut self, types: crate::pick::Types, query: Option<String>) {
        self.dirty |= ENTRY_COLLECTION;
        self.pick_types = Some(types);
        self.search_options.collect = true;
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
            .and_then(|row| row.candidate.clone())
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
            self.collection_status.clear();
            self.search_options.collect = false;
            self.leave_review();
            self.query_key = None;
            self.schedule();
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
            changed |= session.invalidate_validation();
        }
        let current = self.collection.as_ref().is_some_and(|value| {
            value.session_id == session.id() && value.revision == session.revision()
        });
        if !current {
            self.collection = Some(session.snapshot());
            self.search_options.collect = true;
            if self.review_origin.is_some() {
                self.query_key = None;
            }
            self.cancel_accept();
            self.schedule();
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
                    if self
                        .pick_types
                        .is_some_and(|types| !types.contains(crate::pick::Types::FILE))
                    {
                        self.collection_error =
                            Some("File results are excluded by --types".to_owned());
                        return true;
                    }
                    if let Some(file) = self
                        .query_facts
                        .as_ref()
                        .and_then(|facts| facts.containing_file(&candidate))
                    {
                        let captured = self.captured(&file, None);
                        session.collect(file, captured)
                    } else {
                        self.collection_error =
                            Some("This candidate has no collectible file".to_owned());
                        return true;
                    }
                } else {
                    if self
                        .pick_types
                        .is_some_and(|types| !types.permits(&candidate.target))
                    {
                        self.collection_error =
                            Some("This result type is excluded by --types".to_owned());
                        return true;
                    }
                    session.toggle(candidate, captured)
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
        snapshot: SelectionSnapshot,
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
                gutter: TreeGutter::default(),
            });
        }
        Ok(EntryProjection {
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
