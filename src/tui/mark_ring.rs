//! Buffer-local mark storage and session-wide file history.
//! Storage and navigation adapters retain their existing owners.
use super::{App, Mark, SourceMark, SourceView};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
#[derive(Debug)]
pub(super) struct MarkRing<M> {
    marks: Arc<Mutex<Vec<M>>>,
}
impl<M> Default for MarkRing<M> {
    fn default() -> Self {
        Self {
            marks: Arc::new(Mutex::new(Vec::new())),
        }
    }
}
impl<M> Clone for MarkRing<M> {
    fn clone(&self) -> Self {
        Self {
            marks: self.marks.clone(),
        }
    }
}
impl<M> From<Vec<M>> for MarkRing<M> {
    fn from(marks: Vec<M>) -> Self {
        Self {
            marks: Arc::new(Mutex::new(marks)),
        }
    }
}
impl<M> MarkRing<M> {
    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.marks, &other.marks)
    }
    pub(super) fn push(&self, mark: M) {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .push(mark);
    }
    pub(super) fn pop(&self) -> Option<M> {
        self.marks.lock().expect("mark ring is not poisoned").pop()
    }
    pub(super) fn len(&self) -> usize {
        self.marks.lock().expect("mark ring is not poisoned").len()
    }
    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(super) fn remove(&self, at: usize) -> M {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .remove(at)
    }
    pub(super) fn clear(&self) {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .clear();
    }
    pub(super) fn take(&self) -> Vec<M> {
        std::mem::take(&mut *self.marks.lock().expect("mark ring is not poisoned"))
    }
    pub(super) fn any(&self, predicate: impl FnMut(&M) -> bool) -> bool {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .iter()
            .any(predicate)
    }
}
impl<M: PartialEq> MarkRing<M> {
    pub(super) fn matches(&self, expected: &[M]) -> bool {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .as_slice()
            == expected
    }
}
impl<M: Clone> MarkRing<M> {
    pub(super) fn last(&self) -> Option<M> {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .last()
            .cloned()
    }
    pub(super) fn snapshot(&self) -> Vec<M> {
        self.marks
            .lock()
            .expect("mark ring is not poisoned")
            .clone()
    }
    #[cfg(test)]
    pub(super) fn iter(&self) -> std::vec::IntoIter<M> {
        self.snapshot().into_iter()
    }
}
#[cfg(test)]
impl<M: PartialEq> PartialEq<Vec<M>> for MarkRing<M> {
    fn eq(&self, other: &Vec<M>) -> bool {
        &*self.marks.lock().expect("mark ring is not poisoned") == other
    }
}
#[cfg(test)]
impl<M: PartialEq + Clone> PartialEq for MarkRing<M> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.marks, &other.marks) || self.snapshot() == other.snapshot()
    }
}

/// A saved resource may be reopened; a session snapshot may only be reused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ReturnTarget {
    Resource,
    Retained(super::buffer_store::BufferId),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileMark {
    pub(super) target: ReturnTarget,
    pub(super) path: PathBuf,
    pub(super) revision: Option<String>,
    pub(super) mark: Mark,
}

impl FileMark {
    pub(super) fn source(path: &Path, revision: Option<&str>, mark: SourceMark) -> Self {
        Self {
            target: ReturnTarget::Resource,
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
            mark: mark.into(),
        }
    }

    /// The mark as a literal source location, for a view of the file's raw
    /// text. A prepared position names a byte of generated text; it converts
    /// only through its origin: unchanged copied bytes give an exact literal
    /// byte, an anchored or unmapped byte gives its physical line and column
    /// alone, and a position with no origin keeps its saved coordinates.
    pub(super) fn source_mark(&self) -> SourceMark {
        if let Some(position) = self
            .mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
        {
            if let Some(origin) = position.origin() {
                let (line, column) = origin.line_column();
                let exact = position.copied_origin().and_then(|copied| {
                    crate::position::LiteralPosition::new(
                        &copied.source.resource,
                        copied.offset,
                        position.affinity(),
                    )
                });
                return SourceMark {
                    exact,
                    line,
                    column,
                    screen_offset: self.mark.screen_offset,
                };
            }
        }
        SourceMark {
            exact: self
                .mark
                .exact
                .as_ref()
                .and_then(crate::position::SnapshotPosition::literal)
                .cloned(),
            line: self.mark.source_line,
            column: self.mark.source_column,
            screen_offset: self.mark.screen_offset,
        }
    }
}

/// Resolve a mark's physical/member path without constructing its coordinates.
fn origin_path(origin: &crate::document::origins::Origin) -> &Path {
    origin
        .source
        .resource
        .authority
        .as_ref()
        .map(|authority| authority.path())
        .or_else(|| {
            origin
                .source
                .resource
                .origin
                .as_ref()
                .and(origin.source.resource.backing_path.as_deref())
        })
        .unwrap_or(&origin.source.path)
}

/// Recent files need only the borrowed location path, not an allocated mark.
pub(super) fn remember_file(
    recent: &mut Vec<PathBuf>,
    app: &App,
    source_view: Option<&SourceView>,
    path: &Path,
) {
    use super::PositionData;
    let origin = source_view
        .is_none()
        .then(|| app.source_origin(app.cursor))
        .flatten();
    let active = source_view.map_or_else(
        || origin.as_ref().map_or(path, origin_path),
        PositionData::position_path,
    );
    if recent.last().is_some_and(|last| last == active) {
        return;
    }
    recent.retain(|path| path != active);
    recent.push(active.to_owned());
}

pub(super) fn file_location(
    app: &App,
    source_view: Option<&SourceView>,
    path: &Path,
    revision: Option<&str>,
) -> FileMark {
    if let Some(view) = source_view {
        let (path, revision) = view.mark_key();
        return FileMark::source(&path, revision.as_deref(), view.mark());
    }
    let mut mark = app.current_mark().unwrap_or(Mark {
        exact: None,
        heading_offset: None,
        line_in_heading: 0,
        source_line: 1,
        source_column: 1,
        visual_row: 0,
        screen_offset: 0,
    });
    if let Some(origin) = app.source_origin(app.cursor) {
        let resource_path = origin_path(&origin);
        if Arc::ptr_eq(
            &origin.source.resource,
            app.buffer.prepared_document().resource(),
        ) && (origin.source.resource.origin.is_some() || resource_path == path)
        {
            return FileMark {
                target: crate::tui::mark_ring::ReturnTarget::Resource,
                path: resource_path.to_owned(),
                revision: origin
                    .source
                    .resource
                    .revision
                    .clone()
                    .or_else(|| revision.map(str::to_owned)),
                mark,
            };
        }
        let (line, column) = origin.line_column();
        mark.source_line = line;
        mark.source_column = if mark.exact.is_some() {
            column
        } else {
            mark.source_column.saturating_add(column.saturating_sub(1))
        };
        // A physical/member resource cannot retain another prepared document's
        // occurrence identity. Copied bytes can instead carry a literal proof
        // against that physical source; generated anchors stay coordinate-only.
        mark.exact = mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
            .and_then(|position| {
                let copied = position.copied_origin()?;
                if !Arc::ptr_eq(&copied.source.resource, &origin.source.resource) {
                    return None;
                }
                crate::position::LiteralPosition::new(
                    &copied.source.resource,
                    copied.offset,
                    position.affinity(),
                )
                .map(crate::position::SnapshotPosition::Literal)
            });
        if origin.source.path != path {
            mark.heading_offset = None;
            mark.line_in_heading = 0;
            mark.visual_row = 0;
        }
        return FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: resource_path.to_owned(),
            revision: origin.source.resource.revision.clone().or_else(|| {
                (origin.source.path == path)
                    .then(|| revision.map(str::to_owned))
                    .flatten()
            }),
            mark,
        };
    }
    FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: path.to_owned(),
        revision: revision.map(str::to_owned),
        mark: app.current_mark().unwrap_or(Mark {
            exact: None,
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
pub(super) struct GlobalMarkRing {
    pub(super) earlier_files: Vec<FileMark>,
}

impl GlobalMarkRing {
    pub(super) fn push(&mut self, mark: FileMark) {
        if self.earlier_files.last().is_some_and(|last| {
            last.path == mark.path
                && last.revision == mark.revision
                && last.mark.same_location(&mark.mark)
        }) {
            return;
        }
        self.earlier_files.push(mark);
        let excess = self.earlier_files.len().saturating_sub(64);
        self.earlier_files.drain(..excess);
    }

    #[cfg(test)]
    pub(super) fn leave_source(&mut self, view: &mut SourceView, include_point: bool) {
        self.leave_source_with(view, include_point, false);
    }

    pub(super) fn leave_source_with(
        &mut self,
        view: &mut SourceView,
        include_point: bool,
        preserve: bool,
    ) {
        let (path, revision) = view.mark_key();
        let marks = if preserve {
            view.mark_snapshot()
        } else {
            view.take_marks()
        };
        for mark in marks {
            self.push(FileMark::source(&path, revision.as_deref(), mark));
        }
        if include_point {
            self.push(FileMark::source(&path, revision.as_deref(), view.mark()));
        }
    }

    pub(super) fn source_landing(&mut self, view: &SourceView) {
        let (path, revision) = view.mark_key();
        let mark = FileMark::source(&path, revision.as_deref(), view.mark());
        self.push(mark);
    }

    pub(super) fn discard_current_at(
        &mut self,
        path: &Path,
        revision: Option<&str>,
        current: SourceMark,
    ) {
        let current = Mark::from(current);
        if self.earlier_files.last().is_some_and(|last| {
            last.path == path
                && last.revision.as_deref() == revision
                && last.mark.same_location(&current)
        }) {
            self.earlier_files.pop();
        }
    }

    pub(super) fn leave_file(
        &mut self,
        path: &Path,
        revision: Option<&str>,
        marks: impl IntoIterator<Item = Mark>,
        point: Option<Mark>,
    ) {
        for mark in marks {
            self.push(FileMark {
                target: crate::tui::mark_ring::ReturnTarget::Resource,
                path: path.to_owned(),
                revision: revision.map(str::to_owned),
                mark,
            });
        }
        if let Some(mark) = point {
            self.push(FileMark {
                target: crate::tui::mark_ring::ReturnTarget::Resource,
                path: path.to_owned(),
                revision: revision.map(str::to_owned),
                mark,
            });
        }
    }

    pub(super) fn take(&mut self) -> Option<FileMark> {
        self.earlier_files.pop()
    }
}

pub(super) fn promote_mark(candidates: &mut Vec<FileMark>, index: usize) {
    if index + 1 < candidates.len() {
        let selected = candidates.remove(index);
        candidates.push(selected);
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;

    /// A document whose second line wraps, with the marks of two distinct
    /// bytes on its first displayed row.
    pub(in crate::tui) fn same_row_marks(path: &str) -> (App, Mark, Mark) {
        let text = "* H\nalpha beta gamma delta epsilon zeta eta theta\n";
        let mut app = App::new(text, Path::new(path), 20, 12);
        let row = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap();
        app.set_point_row(row);
        let start = text.find("alpha").unwrap();
        let mut at = |offset: usize| {
            app.point = app
                .buffer
                .prepared_document()
                .position(start + offset, crate::document::Affinity::Before);
            app.current_mark().unwrap()
        };
        let (first, second) = (at(0), at(6));
        assert_eq!(first.source_line, second.source_line);
        assert_eq!(first.visual_row, second.visual_row);
        assert_ne!(first.source_column, second.source_column);
        (app, first, second)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_files_allocate_only_when_the_borrowed_location_path_changes() {
        for width in [100, 54] {
            let first = App::new(
                "* First
body
",
                Path::new("first.org"),
                width,
                30,
            );
            let second = App::new(
                "* Second
body
",
                Path::new("second.org"),
                width,
                30,
            );
            let mut recent = Vec::with_capacity(2);
            for app in [&first, &second, &first] {
                let path = app.buffer.path();
                let expected = file_location(app, None, path, None).path;
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    remember_file(&mut recent, app, None, path);
                });
                assert_eq!(allocations, 1, "only the newly active path is cloned");
                assert_eq!(recent.last(), Some(&expected));
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        remember_file(&mut recent, app, None, path);
                    }
                });
                assert_eq!(allocations, 0, "unchanged recent file at {width} columns");
            }
            assert_eq!(
                recent,
                [PathBuf::from("second.org"), PathBuf::from("first.org")]
            );
        }
    }

    #[test]
    fn recent_files_use_the_source_view_path_instead_of_the_standin() {
        let link = crate::tui::FileLink {
            path: PathBuf::from("source.txt"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let source = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            100,
            30,
            None,
            crate::resource::ResourceData::new(b"source text\n".to_vec(), None),
        )
        .unwrap();
        let app = App::new("standin\n", Path::new("standin.org"), 100, 30);
        let mut recent = Vec::with_capacity(1);
        remember_file(&mut recent, &app, Some(&source), Path::new("standin.org"));
        assert_eq!(recent.last().unwrap(), &link.path);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            remember_file(&mut recent, &app, Some(&source), Path::new("standin.org"));
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            recent.last().unwrap(),
            &file_location(&app, Some(&source), Path::new("standin.org"), None).path
        );
    }

    #[test]
    fn recent_files_follow_the_member_origin_without_allocating_a_mark() {
        use crate::document::{
            origins::{Mapping, Origins, Run, Snapshot},
            Literals, Projection,
        };
        let text = "* Host
member body
";
        let member = Arc::new(Snapshot {
            path: PathBuf::from("member.org"),
            resource: crate::resource::ResourceData::new(
                b"member body
"
                .to_vec(),
                None,
            ),
        });
        let start = text.find("member").unwrap();
        let document = crate::document::OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(text),
                literals: Literals::default(),
                origins: Some(
                    Origins::new(
                        text,
                        vec![Run {
                            prepared: start..text.len(),
                            source: member,
                            mapping: Mapping::Copied { start: 0 },
                        }],
                    )
                    .unwrap(),
                ),
            },
        )
        .unwrap();
        let mut app = App::from_document(&document, Path::new("host.org"), 100, 30);
        app.select_line_for_stage(2);
        let mut recent = Vec::with_capacity(2);
        remember_file(&mut recent, &app, None, Path::new("host.org"));
        assert_eq!(recent.last().unwrap(), Path::new("member.org"));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            remember_file(&mut recent, &app, None, Path::new("host.org"));
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            recent.last().unwrap(),
            &file_location(&app, None, Path::new("host.org"), None).path
        );
        app.set_point_row(0);
        remember_file(&mut recent, &app, None, Path::new("host.org"));
        assert_eq!(recent.last().unwrap(), Path::new("host.org"));
    }

    #[test]
    fn distinct_marks_on_one_displayed_row_survive_the_global_ring() {
        let (_, first, second) = test_support::same_row_marks("row.org");
        let mut ring = GlobalMarkRing::default();
        ring.leave_file(
            Path::new("row.org"),
            None,
            vec![first.clone()],
            Some(second.clone()),
        );
        assert_eq!(ring.earlier_files.len(), 2);
        // A repeat of the latest exact location is still skipped.
        ring.leave_file(Path::new("row.org"), None, Vec::new(), Some(second.clone()));
        assert_eq!(ring.earlier_files.len(), 2);
        assert_eq!(ring.take().unwrap().mark, second);
        assert_eq!(ring.take().unwrap().mark, first);
    }

    #[test]
    fn saved_locations_compare_exactly_within_a_snapshot_and_by_line_across() {
        let (_, first, second) = test_support::same_row_marks("compare.org");
        assert!(first.same_location(&first.clone()));
        assert!(!first.same_location(&second));
        // Another snapshot of the same text proves nothing: line and column decide.
        let (_, other_first, other_second) = test_support::same_row_marks("compare.org");
        assert!(first.same_location(&other_first));
        assert!(!first.same_location(&other_second));
        // Without any position the displayed row is the only wrapped-row hint.
        let bare = |row: usize, column: usize| Mark {
            exact: None,
            heading_offset: None,
            line_in_heading: 0,
            source_line: 2,
            source_column: column,
            visual_row: row,
            screen_offset: 0,
        };
        assert!(bare(0, 1).same_location(&bare(0, 1)));
        assert!(!bare(0, 1).same_location(&bare(1, 1)));
        assert!(!bare(0, 1).same_location(&bare(0, 4)));
        // Without proof a positioned mark compares by line and column alone.
        assert!(first.same_location(&bare(5, 1)));
        assert!(!second.same_location(&bare(0, 1)));
    }

    #[test]
    fn global_mark_ring_retains_order_and_file_identity() {
        let mut first = App::new("* First\nbody\n", Path::new("a.org"), 80, 24);
        let first_point = first.current_mark();
        first.buffer.marks().push(first_point.clone().unwrap());
        let mut ring = GlobalMarkRing::default();
        ring.leave_file(
            Path::new("a.org"),
            None,
            first.buffer.marks().take(),
            first_point.clone(),
        );
        assert!(first.buffer.marks().is_empty());

        let second = App::new("* Second\nbody\n", Path::new("b.org"), 80, 24);
        let second_point = second.current_mark();
        ring.leave_file(
            Path::new("b.org"),
            None,
            second.buffer.marks().take(),
            second_point,
        );
        assert_eq!(ring.take().unwrap().path, Path::new("b.org"));
        let return_to_first = ring.take().unwrap();
        assert_eq!(return_to_first.path, Path::new("a.org"));
        first.buffer.marks().push(return_to_first.mark);
        assert!(first.pop_mark());
        assert_eq!(first.current_mark(), first_point);
        assert!(ring.take().is_none());
    }
}
