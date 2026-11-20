//! Buffer-local mark storage and session-wide file history.
//! Storage and navigation adapters retain their existing owners.
use super::{App, Mark, SourceMark, SourceView};
use crate::position::Affinity;
use crate::position::Origin;
use crate::position::literal_verdict;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MARK_CAPACITY: usize = 64;

pub(super) trait SameLocation {
    fn same_location(&self, other: &Self) -> bool;
}

impl SameLocation for Mark {
    fn same_location(&self, other: &Self) -> bool {
        Mark::same_location(self, other)
    }
}

impl SameLocation for SourceMark {
    fn same_location(&self, other: &Self) -> bool {
        literal_verdict(self.exact.as_ref(), other.exact.as_ref())
            .unwrap_or(self.line == other.line && self.column == other.column)
    }
}

fn insert_mark<M: SameLocation>(marks: &mut Vec<M>, mark: M) {
    if marks.last().is_some_and(|last| last.same_location(&mark)) {
        return;
    }
    let excess = marks.len().saturating_add(1).saturating_sub(MARK_CAPACITY);
    marks.drain(..excess);
    marks.push(mark);
}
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
impl<M: SameLocation> MarkRing<M> {
    pub(super) fn insert(&self, mark: M) {
        insert_mark(
            &mut self.marks.lock().expect("mark ring is not poisoned"),
            mark,
        );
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

impl SameLocation for FileMark {
    fn same_location(&self, other: &Self) -> bool {
        self.path == other.path
            && self.revision == other.revision
            && self.mark.same_location(&other.mark)
    }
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
    /// only through its origin: byte-aligned source correspondence gives an exact
    /// byte, an anchored or unmapped byte gives its physical line and column
    /// alone, and a position with no origin keeps its saved coordinates.
    pub(super) fn source_mark(&self) -> SourceMark {
        if let Some(position) = self
            .mark
            .exact
            .as_ref()
            .and_then(crate::position::SnapshotPosition::prepared)
            && let Some(origin) = position.origin()
        {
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
fn origin_path(origin: &Origin) -> &Path {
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

/// The start of buffer `line` as an exact prepared position.
fn line_start(app: &App, line: usize) -> Option<crate::position::SnapshotPosition> {
    let document = app.buffer.prepared_document();
    let start = *document
        .facts()
        .source_line_offsets
        .get(line.checked_sub(1)?)?;
    document
        .position(start, Affinity::Before)
        .map(crate::position::SnapshotPosition::Prepared)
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
    if mark.exact.is_none() {
        // A line mark keeps buffer coordinates; its line start as an exact
        // prepared position lets the file handoff convert through origins.
        mark.exact = line_start(app, mark.source_line);
    }
    if let Some(origin) = app.source_origin(app.cursor) {
        // The displayed file's own text keeps the spelling its window visits.
        let visited = origin
            .source
            .visited_elsewhere(app.buffer.prepared_document().resource(), path);
        let resource_path = if visited { path } else { origin_path(&origin) };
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
        insert_mark(&mut self.earlier_files, mark);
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
pub(super) mod test_support;

#[cfg(test)]
mod tests;
