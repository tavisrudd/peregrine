//! Native document search capture and worker-side state reconstruction.
use super::*;
use crate::tui::state_transfer::{Layout, Point, Viewport};
use crate::worker::WorkerPermit;

#[derive(Clone)]
enum Candidate {
    Line(Mark),
    Node(usize),
}
#[derive(Clone)]
pub(in crate::tui) struct Capture {
    pub native: Search,
    returning: Layout<Mark>,
    anchor: Option<Mark>,
    candidate: Option<Candidate>,
    selected: Option<Candidate>,
    selected_start: Option<Mark>,
    selected_end: Option<Mark>,
    occurrence_state: (usize, usize, usize),
    byte_base: usize,
    match_count: usize,
}
impl Capture {
    pub(in crate::tui) fn new(app: &App) -> Option<Self> {
        let search = app.search()?;
        let native = Search {
            mode: search.mode,
            session: crate::tui::search_ui::SearchSession::new(
                search.query.clone(),
                search.input_cursor,
                search.direction,
                search
                    .origin_mark
                    .as_ref()
                    .and_then(|mark| mark.exact.clone()),
            ),
            origin: search.origin,
            origin_top: search.origin_top,
            origin_mark: search.origin_mark.clone(),
            origin_candidate: search.origin_candidate,
            line_anchor: search.line_anchor,
            origin_folded: search.origin_folded.clone(),
            fold_undo: search.fold_undo.clone(),
            matches: Vec::new(),
            selected: search.selected,
            wrap_start: search.wrap_start,
        };
        let point = |row| app.mark_at(row, row);
        let candidate = |index| match native.mode {
            SearchMode::Lines => point(index).map(Candidate::Line),
            SearchMode::Headings => app
                .outline
                .get(index)
                .map(|node| Candidate::Node(node.offset + app.source_byte_base)),
        };
        let selected_occurrence = search.occurrences.selected();
        let endpoint = |position: &crate::position::SnapshotPosition| {
            let occurrence = selected_occurrence?;
            let mut mark = app.mark_at(occurrence.row, occurrence.row)?;
            mark.exact = Some(position.clone());
            Some(mark)
        };
        let selected_anchors = search.session.selected_anchors.as_ref();
        let mut returning = super::reload::capture_layout(app, app.narrowed_to);
        returning.point = if native.origin < leading_unmapped_rows(&app.view.source_lines) {
            Point::Leading(native.origin)
        } else {
            point(native.origin).map_or(Point::Leading(0), Point::Source)
        };
        let screen = native.origin.saturating_sub(native.origin_top);
        returning.viewport = if native.origin_top < leading_unmapped_rows(&app.view.source_lines) {
            Viewport::Leading(native.origin_top, screen)
        } else {
            point(native.origin_top).map_or(Viewport::PointOffset(screen), |mark| {
                Viewport::Source(mark, screen)
            })
        };
        Some(Self {
            anchor: point(native.line_anchor),
            candidate: candidate(native.origin_candidate),
            selected: if native.mode == SearchMode::Lines {
                selected_occurrence
                    .and_then(|occurrence| point(occurrence.row))
                    .map(Candidate::Line)
            } else {
                search
                    .matches
                    .get(search.selected)
                    .and_then(|index| candidate(*index))
            },
            selected_start: selected_anchors.and_then(|(start, _)| endpoint(start)),
            selected_end: selected_anchors.and_then(|(_, end)| endpoint(end)),
            occurrence_state: search.occurrences.state(),
            byte_base: app.source_byte_base,
            match_count: if native.mode == SearchMode::Lines {
                search.occurrences.occurrences.len()
            } else {
                search.matches.len()
            },
            native,
            returning,
        })
    }
    pub(super) fn selected_start(&self) -> Option<&Mark> {
        self.selected_start.as_ref()
    }
    pub(in crate::tui) fn still_current(&self, app: &App) -> bool {
        let Some(current) = app.search() else {
            return false;
        };
        let old = &self.native;
        old.mode == current.mode
            && old.query == current.query
            && old.input_cursor == current.input_cursor
            && old.origin == current.origin
            && old.origin_top == current.origin_top
            && old.origin_mark == current.origin_mark
            && old.origin_candidate == current.origin_candidate
            && old.line_anchor == current.line_anchor
            && match (&old.origin_folded, &current.origin_folded) {
                (None, None) => true,
                (Some(old), Some(current)) => old.same_snapshot(current),
                _ => false,
            }
            && old.fold_undo.same_snapshot(&current.fold_undo)
            && old.direction == current.direction
            && self.occurrence_state == current.occurrences.state()
            && if current.mode == SearchMode::Lines {
                self.match_count == current.occurrences.occurrences.len()
            } else {
                self.match_count == current.matches.len()
            }
            && match (
                self.selected.clone(),
                if current.mode == SearchMode::Lines {
                    current
                        .occurrences
                        .selected()
                        .map(|occurrence| occurrence.row)
                } else {
                    current.matches.get(current.selected).copied()
                },
            ) {
                (Some(Candidate::Line(mark)), Some(row)) => app.mark_at(row, row) == Some(mark),
                (Some(Candidate::Node(key)), Some(index)) => app
                    .outline
                    .get(index)
                    .is_some_and(|node| node.offset + app.source_byte_base == key),
                (None, None) => true,
                _ => false,
            }
            && match current.occurrences.selected() {
                Some(_) if current.mode == SearchMode::Lines => {
                    let anchors = current.session.selected_anchors.as_ref();
                    self.selected_start
                        .as_ref()
                        .and_then(|mark| mark.exact.as_ref())
                        == anchors.map(|(start, _)| start)
                        && self
                            .selected_end
                            .as_ref()
                            .and_then(|mark| mark.exact.as_ref())
                            == anchors.map(|(_, end)| end)
                }
                _ => self.selected_start.is_none() && self.selected_end.is_none(),
            }
    }
    pub(in crate::tui) fn positions(&self) -> impl Iterator<Item = Mark> {
        [
            match self.returning.point.clone() {
                Point::Source(mark) => Some(mark),
                _ => None,
            },
            match self.returning.viewport.clone() {
                Viewport::Source(mark, _) => Some(mark),
                _ => None,
            },
            self.native.origin_mark.clone(),
            self.anchor.clone(),
            match self.candidate.clone() {
                Some(Candidate::Line(mark)) => Some(mark),
                _ => None,
            },
            match self.selected.clone() {
                Some(Candidate::Line(mark)) => Some(mark),
                _ => None,
            },
            self.selected_start.clone(),
            self.selected_end.clone(),
        ]
        .into_iter()
        .flatten()
    }
    pub(in crate::tui) fn restore(
        &self,
        app: &mut App,
        mut position: impl FnMut(Mark) -> Result<Mark, String>,
        mut unique_position: impl FnMut(Mark) -> Result<Option<Mark>, String>,
        mut key: impl FnMut(usize) -> Result<Option<usize>, String>,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        permit.check()?;
        let mut native = self.native.clone();
        let returning = self.returning.mapped(&mut position, Some, Some)?;
        let (origin, top) = returning.rows(
            |mark| app.row_for_mark(&mark),
            leading_unmapped_rows(&app.view.source_lines),
            0,
        );
        native.origin = origin;
        native.origin_top = top;
        native.origin_mark = native.origin_mark.map(&mut position).transpose()?;
        native.session.origin = native
            .origin_mark
            .as_ref()
            .and_then(|mark| mark.exact.clone());
        native.line_anchor = self
            .anchor
            .clone()
            .map(&mut position)
            .transpose()?
            .and_then(|mark| app.row_for_mark(&mark))
            .unwrap_or(origin);
        let candidate = |candidate: Option<Candidate>,
                         position: &mut dyn FnMut(Mark) -> Result<Mark, String>,
                         key: &mut dyn FnMut(usize) -> Result<Option<usize>, String>|
         -> Result<Option<usize>, String> {
            Ok(match candidate {
                Some(Candidate::Line(mark)) => app.row_for_mark(&position(mark)?),
                Some(Candidate::Node(offset)) => key(offset)?
                    .and_then(|offset| offset.checked_sub(app.source_byte_base))
                    .and_then(|offset| app.outline.iter().position(|node| node.offset == offset)),
                None => None,
            })
        };
        native.origin_candidate =
            candidate(self.candidate.clone(), &mut position, &mut key)?.unwrap_or(0);
        let selected = match self.selected.clone() {
            Some(Candidate::Line(mark)) => {
                unique_position(mark)?.and_then(|mark| app.row_for_mark(&mark))
            }
            _ => candidate(self.selected.clone(), &mut position, &mut key)?,
        };
        native.fold_undo = native.fold_undo.mapped(&mut key, permit)?;
        if let Some(before) = &native.origin_folded {
            let mut folded = Folds::default();
            use crate::tui::fold_state::FoldSnapshot;
            before.try_visit(|offset, value| {
                permit.check()?;
                if let Some(local) = key(offset + self.byte_base)?
                    .and_then(|offset| offset.checked_sub(app.source_byte_base))
                {
                    folded.assign(local, Some(value));
                }
                Ok::<(), String>(())
            })?;
            native.origin_folded = Some(folded);
        }
        permit.check()?;
        if native.mode == SearchMode::Lines {
            let (row_start, row_end) = app.content_range();
            native.matches.clear();
            let origin = native
                .origin_mark
                .as_ref()
                .and_then(|mark| match mark {
                    Mark {
                        exact: Some(crate::position::SnapshotPosition::Prepared(position)),
                        ..
                    } => app.view.presented_boundary_for_position(
                        app.buffer.prepared_document(),
                        app.source_byte_base,
                        position,
                    ),
                    _ => None,
                })
                .unwrap_or((native.line_anchor, 0));
            let mut corpus = super::search::DocumentSearchRows {
                view: &app.view,
                document: app.buffer.prepared_document(),
                base: app.source_byte_base,
                row_range: row_start..row_end,
                permit: Some(permit),
            };
            native.session.rebuild_from(
                &mut corpus,
                origin,
                crate::tui::search_ui::RebuildPurpose::ProjectionReplacement,
                permit,
            )?;
            native.matches = native.session.candidate_rows().to_vec();
            native.session.capture_selected_anchors(&mut corpus);
            let mapped_start = self
                .selected_start
                .clone()
                .map(&mut unique_position)
                .transpose()?
                .flatten();
            let mapped_end = self
                .selected_end
                .clone()
                .map(&mut unique_position)
                .transpose()?
                .flatten();
            if let (Some(start), Some(end)) = (mapped_start, mapped_end) {
                if let (Some(start), Some(end)) = (start.exact, end.exact) {
                    native.session.restore_unique_occurrence(
                        &mut corpus,
                        &(start, end),
                        Some((self.occurrence_state, self.match_count)),
                        || permit.check(),
                    )?;
                }
            }
            native.selected = 0;
        } else {
            native.matches =
                app.checked_search_candidates(native.mode, &native.query, || permit.check())?;
            native.selected = selected
                .and_then(|candidate| native.matches.iter().position(|found| *found == candidate))
                .unwrap_or_else(|| {
                    initial_search_selection(
                        &native.matches,
                        native.origin_candidate,
                        native.direction < 0,
                    )
                });
        }
        let selected = if native.mode == SearchMode::Lines {
            native
                .occurrences
                .selected()
                .map(|occurrence| occurrence.row)
        } else {
            native.matches.get(native.selected).copied()
        };
        let mode = native.mode;
        app.set_search(Some(native));
        if let Some(candidate) = selected {
            let moved = match mode {
                SearchMode::Lines => app.cursor != candidate,
                SearchMode::Headings => {
                    app.heading_at_cursor().map(|heading| heading.offset)
                        != app.outline.get(candidate).map(|node| node.offset)
                }
            };
            if moved {
                app.preview_search_candidate(mode, candidate);
            }
        }
        permit.check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_search_capture_shares_history_and_skips_large_result_vectors() {
        let text = format!("* Heading\n- {}\n", "needle ".repeat(100_000));
        let mut app = App::new(&text, Path::new("capture.org"), 100, 30);
        app.select_line_for_stage(2);
        app.start_search(1);
        app.search_mut().unwrap().query = "needle".into();
        app.refresh_search();
        app.wait_for_search_work();
        assert_eq!(app.search().unwrap().occurrences.occurrences.len(), 100_000);
        assert!(!app.search().unwrap().session.candidate_rows().is_empty());
        assert_eq!(app.search().unwrap().occurrences.paint_spans.len(), 100_000);
        let small = crate::alloc_count::count_allocations(|| Capture::new(&app).unwrap()).1;
        let row = app.search().unwrap().matches[0];
        let search = app.search_mut().unwrap();
        search.matches = vec![row; 100_000];
        search.origin_folded = Some((0..100_000).collect());
        let (capture, large) =
            crate::alloc_count::count_allocations(|| Capture::new(&app).unwrap());
        assert_eq!(small, large);
        assert_eq!(large, 1); // The owned query; vector and fold history are shared or omitted.
        assert!(capture.native.matches.is_empty());
        assert_eq!(capture.native.matches.capacity(), 0);
        assert!(capture
            .native
            .origin_folded
            .as_ref()
            .unwrap()
            .same_snapshot(app.search().unwrap().origin_folded.as_ref().unwrap()));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(capture.still_current(&app));
            }
        });
        assert_eq!(allocations, 0);
        app.search_mut()
            .unwrap()
            .origin_folded
            .as_mut()
            .unwrap()
            .set(100_001, Some(crate::folds::Fold::Body));
        assert!(!capture.still_current(&app));
    }
}
