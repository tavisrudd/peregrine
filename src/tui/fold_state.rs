//! Shared edit reconciliation for canonical buffer folds and window snapshots.
use crate::folds::{Fold, Folds};
use crate::worker::WorkerPermit;
use std::collections::HashSet;
use std::hash::Hash;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct SourceFoldKey {
    pub byte: usize,
    pub depth: usize,
}

pub(super) trait FoldCoordinate: Copy + Eq + Hash {
    fn checked_add(self, offset: usize) -> Option<Self>;
    fn checked_sub(self, offset: usize) -> Option<Self>;
}
impl FoldCoordinate for usize {
    fn checked_add(self, offset: usize) -> Option<Self> {
        self.checked_add(offset)
    }
    fn checked_sub(self, offset: usize) -> Option<Self> {
        self.checked_sub(offset)
    }
}
impl FoldCoordinate for SourceFoldKey {
    fn checked_add(self, offset: usize) -> Option<Self> {
        Some(Self {
            byte: self.byte.checked_add(offset)?,
            ..self
        })
    }
    fn checked_sub(self, offset: usize) -> Option<Self> {
        Some(Self {
            byte: self.byte.checked_sub(offset)?,
            ..self
        })
    }
}

/// Buffer fold authority shared by every projection of its text.
pub(in crate::tui) struct SharedFoldState<K: FoldCoordinate = usize> {
    generation: AtomicU64,
    state: Mutex<FoldState<K>>,
}
struct FoldState<K> {
    folded: Folds<K>,
    show_drawers: bool,
    fill_column: Option<usize>,
}
impl<K: FoldCoordinate> SharedFoldState<K> {
    pub(in crate::tui) fn new(folded: Folds<K>, show_drawers: bool) -> Arc<Self> {
        Self::with_fill_column(folded, show_drawers, None)
    }
    pub(in crate::tui) fn with_fill_column(
        folded: Folds<K>,
        show_drawers: bool,
        fill_column: Option<usize>,
    ) -> Arc<Self> {
        Arc::new(Self {
            generation: AtomicU64::new(0),
            state: Mutex::new(FoldState {
                folded,
                show_drawers,
                fill_column,
            }),
        })
    }
    pub(in crate::tui) fn search_snapshot(&self) -> (u64, Folds<K>, bool, Option<usize>) {
        let state = self.state.lock().expect("UI fold state is not poisoned");
        (
            self.layout_generation(),
            state.folded.clone(),
            state.show_drawers,
            state.fill_column,
        )
    }
    pub(in crate::tui) fn fold_snapshot(
        &self,
        permit: &WorkerPermit,
    ) -> Result<(u64, Folds<K>), String> {
        permit.check()?;
        let (generation, folded, _, _) = self.search_snapshot();
        permit.check()?;
        Ok((generation, folded))
    }
    pub(in crate::tui) fn layout_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub(in crate::tui) fn fill_column(&self) -> Option<usize> {
        self.state
            .lock()
            .expect("UI fold state is not poisoned")
            .fill_column
    }
    pub(in crate::tui) fn set_fill_column(&self, fill_column: Option<usize>) {
        let mut state = self.state.lock().expect("UI fold state is not poisoned");
        if state.fill_column != fill_column {
            state.fill_column = fill_column;
            self.generation.fetch_add(1, Ordering::Release);
        }
    }
    pub(in crate::tui) fn contains_fold(&self, key: K) -> bool {
        self.state
            .lock()
            .expect("UI fold state is not poisoned")
            .folded
            .contains(&key)
    }
    pub(in crate::tui) fn install(
        &self,
        expected: u64,
        proposed: &Folds<K>,
    ) -> Option<(u64, Folds<K>)> {
        let mut state = self.state.lock().expect("UI fold state is not poisoned");
        if self.layout_generation() != expected {
            return None;
        }
        let previous = std::mem::replace(&mut state.folded, proposed.clone());
        let generation = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        Some((generation, previous))
    }
    pub(in crate::tui) fn synchronize(
        &self,
        before: &Folds<K>,
        after: &Folds<K>,
        origin: usize,
        publish: bool,
        drawers: Option<bool>,
    ) -> (u64, Folds<K>, Folds<K>, bool, Option<usize>) {
        let mut state = self.state.lock().expect("UI fold state is not poisoned");
        let edited = before != after;
        let canonical = state.folded.clone();
        let mut prepared = canonical.clone();
        if edited {
            merge_edits(&mut prepared, before, after, origin);
        }
        if publish && (edited || drawers.is_some()) {
            if let Some(show) = drawers {
                prepared.open_drawers();
                state.show_drawers = show;
            }
            state.folded = prepared.clone();
            self.generation.fetch_add(1, Ordering::Release);
        }
        (
            self.layout_generation(),
            prepared,
            canonical,
            state.show_drawers,
            state.fill_column,
        )
    }
}

/// Merge actual local edits, preserving unrelated changes from another view.
/// The mode's snapshot supplies fold values; byte/symbol origin is explicit.
pub(super) fn merge_edits<K: FoldCoordinate>(
    canonical: &mut Folds<K>,
    before: &Folds<K>,
    after: &Folds<K>,
    origin: usize,
) {
    for (key, value) in before.iter() {
        let next = after.get(key);
        if next != Some(value)
            && let Some(key) = key.checked_add(origin)
        {
            canonical.set(key, next);
        }
    }
    for (key, value) in after.iter() {
        if before.get(key).is_none()
            && let Some(key) = key.checked_add(origin)
        {
            canonical.set(key, Some(value));
        }
    }
}

/// Reversible preview edits, expressed in canonical coordinates. Undo does not
/// overwrite unrelated edits or a newer conflicting value from another window.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct FoldUndo<K: FoldCoordinate = usize> {
    changes: Option<std::sync::Arc<UndoChanges<K>>>,
}
type UndoChanges<K> = std::collections::HashMap<K, (Option<Fold>, Option<Fold>)>;
impl<K: FoldCoordinate> Default for FoldUndo<K> {
    fn default() -> Self {
        Self { changes: None }
    }
}
impl<K: FoldCoordinate> FoldUndo<K> {
    pub(super) fn record(&mut self, before: &Folds<K>, after: &Folds<K>, origin: usize) {
        let mut record = |key: K, old, new| {
            if old == new {
                return;
            }
            let Some(key) = key.checked_add(origin) else {
                return;
            };
            let changes = self
                .changes
                .get_or_insert_with(|| std::sync::Arc::new(UndoChanges::new()));
            let change = std::sync::Arc::make_mut(changes)
                .entry(key)
                .or_insert((old, new));
            if change.1 != old {
                change.0 = old;
            }
            change.1 = new;
        };
        for (key, value) in before.iter() {
            record(key, Some(value), after.get(key));
        }
        for (key, value) in after.iter() {
            if before.get(key).is_none() {
                record(key, None, Some(value));
            }
        }
    }
    /// Remap attributable changes only through unique canonical keys. Before and
    /// produced values survive; undo still checks the current value on return.
    pub(super) fn same_snapshot(&self, other: &Self) -> bool {
        match (&self.changes, &other.changes) {
            (None, None) => true,
            (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
            _ => false,
        }
    }
    pub(super) fn mapped<I: IntoIterator<Item = K>>(
        &self,
        mut key: impl FnMut(K) -> Result<I, String>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let Some(changes) = &self.changes else {
            return Ok(Self::default());
        };
        let mut mapped = UndoChanges::new();
        let mut collisions = HashSet::new();
        for (&old, &values) in &**changes {
            permit.check()?;
            let mut targets = HashSet::new();
            for new in key(old)? {
                if !targets.insert(new) || collisions.contains(&new) {
                    continue;
                }
                if mapped.insert(new, values).is_some() {
                    mapped.remove(&new);
                    collisions.insert(new);
                }
            }
        }
        Ok(Self {
            changes: (!mapped.is_empty()).then(|| std::sync::Arc::new(mapped)),
        })
    }

    pub(super) fn apply(&self, current: &mut Folds<K>, origin: usize) {
        let Some(changes) = &self.changes else {
            return;
        };
        for (&key, &(before, produced)) in &**changes {
            if let Some(local) = key.checked_sub(origin)
                && current.get(local) == before
            {
                current.set(local, produced);
            }
        }
    }
    pub(super) fn undo(&mut self, current: &mut Folds<K>, origin: usize) {
        let Some(changes) = self.changes.take() else {
            return;
        };
        for (&key, &(before, produced)) in &*changes {
            if let Some(local) = key.checked_sub(origin)
                && current.get(local) == produced
            {
                current.set(local, before);
            }
        }
    }
}

#[cfg(test)]
mod tests;
