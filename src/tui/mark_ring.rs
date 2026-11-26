//! Buffer-local current mark and older marks, plus session-wide global history.
//! Leaving a buffer does not export or drain its marks. A push publishes a global
//! entry only when its buffer differs from the newest entry; local pop rotates.
//! Lock order is local state, handle binding, global history, never reversed.
use super::{App, Mark, SourceView, buffer::CommandEffects};
use crate::position::{Affinity, LiteralPosition, Origin, SnapshotPosition};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU8, Ordering},
    },
};

const MARK_CAPACITY: usize = 16;

fn push_bounded<M>(marks: &mut Vec<M>, mark: M) {
    let excess = marks.len().saturating_add(1).saturating_sub(MARK_CAPACITY);
    marks.drain(..excess);
    marks.push(mark);
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct MarkSnapshot<M> {
    pub mark: Option<M>,
    pub older: Vec<M>,
}
impl<M> From<Vec<M>> for MarkSnapshot<M> {
    fn from(mut older: Vec<M>) -> Self {
        Self {
            mark: older.pop(),
            older,
        }
    }
}
impl<M: Clone> MarkSnapshot<M> {
    pub(super) fn iter(&self) -> impl Iterator<Item = &M> {
        self.older.iter().chain(&self.mark)
    }

    pub(super) fn try_map<E>(
        &self,
        mut map: impl FnMut(M) -> Result<Option<M>, E>,
    ) -> Result<Self, E> {
        let mark = self.mark.clone().map(&mut map).transpose()?.flatten();
        let mut older = Vec::with_capacity(self.older.len());
        for mark in &self.older {
            older.extend(map(mark.clone())?);
        }
        Ok(Self { mark, older })
    }
}

#[derive(Debug)]
struct RingInner<M> {
    state: Mutex<MarkSnapshot<M>>,
    /// 0 is inactive, 1 explicit, 2 temporary (shift selection).
    activation: AtomicU8,
}
/// Publication permission belongs to an installed handle, never its shared state.
#[derive(Debug)]
pub(super) struct MarkBinding {
    global: Weak<Mutex<Vec<FileMark>>>,
    target: ReturnTarget,
    path: PathBuf,
    revision: Option<String>,
}
#[derive(Debug)]
pub(super) struct MarkRing<M> {
    marks: Arc<RingInner<M>>,
    binding: Mutex<Option<MarkBinding>>,
}
impl<M> Default for MarkRing<M> {
    fn default() -> Self {
        Vec::new().into()
    }
}
impl<M> Clone for MarkRing<M> {
    fn clone(&self) -> Self {
        Self {
            marks: self.marks.clone(),
            binding: Mutex::new(None),
        }
    }
}
impl<M> From<Vec<M>> for MarkRing<M> {
    fn from(marks: Vec<M>) -> Self {
        MarkSnapshot::from(marks).into()
    }
}
impl<M> From<MarkSnapshot<M>> for MarkRing<M> {
    fn from(state: MarkSnapshot<M>) -> Self {
        Self {
            marks: Arc::new(RingInner {
                state: Mutex::new(state),
                activation: AtomicU8::new(0),
            }),
            binding: Mutex::new(None),
        }
    }
}
impl<M> MarkRing<M> {
    fn state(&self) -> MutexGuard<'_, MarkSnapshot<M>> {
        self.marks.state.lock().expect("mark ring is not poisoned")
    }
    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.marks, &other.marks)
    }
    pub(super) fn active(&self) -> bool {
        self.marks.activation.load(Ordering::Relaxed) != 0
    }
    pub(super) fn activate(&self, active: bool) {
        self.marks
            .activation
            .store(u8::from(active), Ordering::Relaxed);
    }
    #[inline]
    pub(super) fn temporary(&self) -> bool {
        self.marks.activation.load(Ordering::Relaxed) == 2
    }
    pub(super) fn activate_temporarily(&self) {
        self.marks.activation.store(2, Ordering::Relaxed);
    }
    pub(super) fn replace_mark(&self, mark: M) {
        self.state().mark = Some(mark);
    }
    #[cfg(test)]
    pub(super) fn publication_bound(&self) -> bool {
        self.binding
            .lock()
            .expect("mark binding is not poisoned")
            .as_ref()
            .is_some_and(|binding| binding.global.upgrade().is_some())
    }

    pub(super) fn suspend_publication(&self) -> Option<MarkBinding> {
        self.binding
            .lock()
            .expect("mark binding is not poisoned")
            .take()
    }
    pub(super) fn restore_publication(&self, binding: Option<MarkBinding>) {
        *self.binding.lock().expect("mark binding is not poisoned") = binding;
    }
    pub(super) fn bind(
        &self,
        global: &GlobalMarkRing,
        target: ReturnTarget,
        path: &Path,
        revision: Option<&str>,
    ) {
        self.restore_publication(Some(MarkBinding {
            global: Arc::downgrade(&global.entries),
            target,
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
        }));
    }
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        let state = self.state();
        state.older.len() + usize::from(state.mark.is_some())
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[cfg(test)]
    pub(super) fn clear(&self) {
        let mut state = self.state();
        state.older.clear();
        state.mark = None;
        self.activate(false);
    }
}
impl MarkRing<Mark> {
    /// The one origin writer. Explicit commands deactivate before replacing an anchor.
    pub(super) fn insert(&self, mark: Mark) {
        if self.active() {
            return;
        }
        let mut state = self.state();
        if let Some(old) = state.mark.replace(mark) {
            push_bounded(&mut state.older, old);
        }
        let binding = self.binding.lock().expect("mark binding is not poisoned");
        if let Some(binding) = &*binding
            && let Some(global) = binding.global.upgrade()
        {
            GlobalMarkRing { entries: global }.publish(
                binding.target,
                &binding.path,
                binding.revision.as_deref(),
                state.mark.as_ref().unwrap(),
            );
        }
    }
    #[cfg(test)]
    pub(super) fn push(&self, mark: Mark) {
        self.insert(mark);
    }
}
impl<M: Clone> MarkRing<M> {
    pub(super) fn rotate(&self) {
        let mut state = self.state();
        if let Some(next) = state.older.pop()
            && let Some(mark) = state.mark.replace(next)
        {
            state.older.insert(0, mark);
        }
        self.activate(false);
    }
    #[cfg(test)]
    pub(super) fn pop(&self) -> Option<M> {
        let mark = self.last()?;
        self.rotate();
        Some(mark)
    }
    pub(super) fn last(&self) -> Option<M> {
        self.state().mark.clone()
    }
    pub(super) fn snapshot(&self) -> Vec<M> {
        let state = self.state();
        state.older.iter().chain(&state.mark).cloned().collect()
    }
    pub(super) fn capture(&self) -> MarkSnapshot<M> {
        self.state().clone()
    }
    #[cfg(test)]
    pub(super) fn iter(&self) -> std::vec::IntoIter<M> {
        self.snapshot().into_iter()
    }
}
impl<M: PartialEq + Clone> MarkRing<M> {
    pub(super) fn matches(&self, expected: &MarkSnapshot<M>) -> bool {
        *self.state() == *expected
    }
}
#[cfg(test)]
impl<M: PartialEq + Clone> PartialEq<Vec<M>> for MarkRing<M> {
    fn eq(&self, other: &Vec<M>) -> bool {
        self.snapshot() == *other
    }
}
#[cfg(test)]
impl<M: PartialEq + Clone> PartialEq for MarkRing<M> {
    fn eq(&self, other: &Self) -> bool {
        self.shares_storage(other) || self.capture() == other.capture()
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
    pub(super) fn source(path: &Path, revision: Option<&str>, mark: Mark) -> Self {
        Self {
            target: ReturnTarget::Resource,
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
            mark,
        }
    }

    /// The mark as a literal source location, for a view of the file's raw
    /// text. A prepared position names a byte of generated text; it converts
    /// only through its origin: byte-aligned source correspondence gives an exact
    /// byte, an anchored or unmapped byte gives its physical line and column
    /// alone, and a position with no origin keeps its saved coordinates.
    pub(super) fn source_mark(&self) -> Mark {
        if let Some(position) = self
            .mark
            .exact
            .as_ref()
            .and_then(SnapshotPosition::prepared)
            && let Some(origin) = position.origin()
        {
            let (line, column) = origin.line_column();
            let exact = position.copied_origin().and_then(|copied| {
                LiteralPosition::new(&copied.source.resource, copied.offset, position.affinity())
            });
            return Mark::source(exact, line, column, self.mark.screen_offset);
        }
        Mark::source(
            self.mark
                .exact
                .as_ref()
                .and_then(SnapshotPosition::literal)
                .cloned(),
            self.mark.source_line,
            self.mark.source_column,
            self.mark.screen_offset,
        )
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
fn line_start(app: &App, line: usize) -> Option<SnapshotPosition> {
    let document = app.buffer.prepared_document();
    let start = *document
        .facts()
        .source_line_offsets
        .get(line.checked_sub(1)?)?;
    document
        .position(start, Affinity::Before)
        .map(SnapshotPosition::Prepared)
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
            .and_then(SnapshotPosition::prepared)
            .and_then(|position| {
                let copied = position.copied_origin()?;
                if !Arc::ptr_eq(&copied.source.resource, &origin.source.resource) {
                    return None;
                }
                LiteralPosition::new(&copied.source.resource, copied.offset, position.affinity())
                    .map(SnapshotPosition::Literal)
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

#[derive(Clone, Debug, Default)]
pub(super) struct GlobalMarkRing {
    entries: Arc<Mutex<Vec<FileMark>>>,
}
impl GlobalMarkRing {
    pub(super) fn bind_view(
        &self,
        view: &dyn CommandEffects,
        path: &Path,
        revision: Option<&str>,
        target: ReturnTarget,
    ) {
        if let Some(marks) = view.region_marks() {
            marks.bind(self, target, path, revision);
        }
    }

    pub(super) fn snapshot(&self) -> Vec<FileMark> {
        self.entries
            .lock()
            .expect("global mark ring is not poisoned")
            .clone()
    }
    pub(super) fn edit<R>(&self, edit: impl FnOnce(&mut Vec<FileMark>) -> R) -> R {
        edit(
            &mut self
                .entries
                .lock()
                .expect("global mark ring is not poisoned"),
        )
    }
    /// Visit newest first, retaining every entry as Emacs does.
    pub(super) fn rotate(&self) -> Option<FileMark> {
        self.edit(|entries| {
            let mark = entries.last()?.clone();
            entries.rotate_right(1);
            Some(mark)
        })
    }

    pub(super) fn undo_rotation(&self, mark: &FileMark) {
        self.edit(|entries| {
            if entries.first() == Some(mark) {
                entries.rotate_left(1);
            }
        });
    }
    fn publish(&self, target: ReturnTarget, path: &Path, revision: Option<&str>, mark: &Mark) {
        self.edit(|entries| {
            if entries.last().is_none_or(|last| {
                last.target != target || last.path != path || last.revision.as_deref() != revision
            }) {
                push_bounded(
                    entries,
                    FileMark {
                        target,
                        path: path.to_owned(),
                        revision: revision.map(str::to_owned),
                        mark: mark.clone(),
                    },
                );
            }
        });
    }
    #[cfg(test)]
    pub(super) fn push(&self, mark: FileMark) {
        self.publish(
            mark.target,
            &mark.path,
            mark.revision.as_deref(),
            &mark.mark,
        );
    }
    #[cfg(test)]
    pub(super) fn take(&self) -> Option<FileMark> {
        self.edit(Vec::pop)
    }
}

#[cfg(test)]
pub(super) mod test_support;

#[cfg(test)]
mod tests;
