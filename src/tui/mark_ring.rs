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

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileMark {
    pub(super) path: PathBuf,
    pub(super) revision: Option<String>,
    pub(super) mark: Mark,
}

impl FileMark {
    pub(super) fn source(path: &Path, revision: Option<&str>, mark: SourceMark) -> Self {
        Self {
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
            mark: mark.into(),
        }
    }

    pub(super) fn source_mark(&self) -> SourceMark {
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
        let resource_path = origin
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
            .unwrap_or(&origin.source.path);
        if Arc::ptr_eq(&origin.source.resource, app.buffer.document.resource())
            && (origin.source.resource.origin.is_some() || resource_path == path)
        {
            return FileMark {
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
        // A physical/member resource address cannot retain another prepared
        // document's occurrence identity.
        mark.exact = None;
        if origin.source.path != path {
            mark.heading_offset = None;
            mark.line_in_heading = 0;
            mark.visual_row = 0;
        }
        return FileMark {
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
                && last.mark.source_line == mark.mark.source_line
                && last.mark.visual_row == mark.mark.visual_row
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

    pub(super) fn discard_current_at(&mut self, path: &Path, revision: Option<&str>, line: usize) {
        if self.earlier_files.last().is_some_and(|last| {
            last.path == path
                && last.revision.as_deref() == revision
                && last.mark.source_line == line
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
mod tests {
    use super::*;

    #[test]
    fn global_mark_ring_retains_order_and_file_identity() {
        let mut first = App::new("* First\nbody\n", Path::new("a.org"), 80, 24);
        let first_point = first.current_mark();
        first.marks.push(first_point.clone().unwrap());
        let mut ring = GlobalMarkRing::default();
        ring.leave_file(
            Path::new("a.org"),
            None,
            first.marks.take(),
            first_point.clone(),
        );
        assert!(first.marks.is_empty());

        let second = App::new("* Second\nbody\n", Path::new("b.org"), 80, 24);
        let second_point = second.current_mark();
        ring.leave_file(Path::new("b.org"), None, second.marks.take(), second_point);
        assert_eq!(ring.take().unwrap().path, Path::new("b.org"));
        let return_to_first = ring.take().unwrap();
        assert_eq!(return_to_first.path, Path::new("a.org"));
        first.marks.push(return_to_first.mark);
        assert!(first.pop_mark());
        assert_eq!(first.current_mark(), first_point);
        assert!(ring.take().is_none());
    }
}
