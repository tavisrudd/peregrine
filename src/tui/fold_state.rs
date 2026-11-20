//! Shared edit reconciliation for canonical buffer folds and window snapshots.
use crate::folds::{Fold, Folds};
use std::collections::HashSet;
use std::hash::Hash;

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

pub(super) trait FoldSnapshot {
    type Value: Copy + Eq;
    type Key: FoldCoordinate;
    fn try_visit<E>(&self, f: impl FnMut(Self::Key, Self::Value) -> Result<(), E>)
    -> Result<(), E>;
    fn visit(&self, mut f: impl FnMut(Self::Key, Self::Value)) {
        let result = self.try_visit(|key, value| {
            f(key, value);
            Ok::<(), !>(())
        });
        match result {
            Ok(()) => (),
            Err(impossible) => match impossible {},
        }
    }
    fn value(&self, key: Self::Key) -> Option<Self::Value>;
    fn assign(&mut self, key: Self::Key, value: Option<Self::Value>);
}
impl FoldSnapshot for Folds {
    type Value = Fold;
    type Key = usize;
    fn try_visit<E>(&self, mut f: impl FnMut(usize, Fold) -> Result<(), E>) -> Result<(), E> {
        for (key, value) in self.iter() {
            f(key, value)?;
        }
        Ok(())
    }
    fn value(&self, key: usize) -> Option<Fold> {
        self.get(key)
    }
    fn assign(&mut self, key: usize, value: Option<Fold>) {
        self.set(key, value);
    }
}
impl<K: FoldCoordinate> FoldSnapshot for HashSet<K> {
    type Value = ();
    type Key = K;
    fn try_visit<E>(&self, mut f: impl FnMut(K, ()) -> Result<(), E>) -> Result<(), E> {
        for &key in self {
            f(key, ())?;
        }
        Ok(())
    }
    fn value(&self, key: K) -> Option<()> {
        self.contains(&key).then_some(())
    }
    fn assign(&mut self, key: K, value: Option<()>) {
        if value.is_some() {
            self.insert(key);
        } else {
            self.remove(&key);
        }
    }
}
/// Merge actual local edits, preserving unrelated changes from another view.
/// The mode's snapshot supplies fold values; byte/symbol origin is explicit.
pub(super) fn merge_edits<S: FoldSnapshot>(
    canonical: &mut S,
    before: &S,
    after: &S,
    origin: usize,
) {
    before.visit(|key, value| {
        let next = after.value(key);
        if next != Some(value)
            && let Some(key) = key.checked_add(origin)
        {
            canonical.assign(key, next);
        }
    });
    after.visit(|key, value| {
        if before.value(key).is_none()
            && let Some(key) = key.checked_add(origin)
        {
            canonical.assign(key, Some(value));
        }
    });
}

/// Reversible preview edits, expressed in canonical coordinates. Undo does not
/// overwrite unrelated edits or a newer conflicting value from another window.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct FoldUndo<V: Copy + Eq, K: FoldCoordinate = usize> {
    changes: Option<std::sync::Arc<UndoChanges<V, K>>>,
}
type UndoChanges<V, K> = std::collections::HashMap<K, (Option<V>, Option<V>)>;
impl<V: Copy + Eq, K: FoldCoordinate> Default for FoldUndo<V, K> {
    fn default() -> Self {
        Self { changes: None }
    }
}
impl<V: Copy + Eq, K: FoldCoordinate> FoldUndo<V, K> {
    pub(super) fn record<S: FoldSnapshot<Value = V, Key = K>>(
        &mut self,
        before: &S,
        after: &S,
        origin: usize,
    ) {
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
        before.visit(|key, value| record(key, Some(value), after.value(key)));
        after.visit(|key, value| {
            if before.value(key).is_none() {
                record(key, None, Some(value));
            }
        });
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
    pub(super) fn mapped(
        &self,
        mut key: impl FnMut(K) -> Result<Option<K>, String>,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        let Some(changes) = &self.changes else {
            return Ok(Self::default());
        };
        let mut mapped = UndoChanges::new();
        let mut collisions = HashSet::new();
        for (&old, &values) in &**changes {
            permit.check()?;
            if let Some(new) = key(old)? {
                if collisions.contains(&new) {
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

    pub(super) fn apply<S: FoldSnapshot<Value = V, Key = K>>(
        &self,
        current: &mut S,
        origin: usize,
    ) {
        let Some(changes) = &self.changes else {
            return;
        };
        for (&key, &(before, produced)) in &**changes {
            if let Some(local) = key.checked_sub(origin)
                && current.value(local) == before
            {
                current.assign(local, produced);
            }
        }
    }
    pub(super) fn undo<S: FoldSnapshot<Value = V, Key = K>>(
        &mut self,
        current: &mut S,
        origin: usize,
    ) {
        let Some(changes) = self.changes.take() else {
            return;
        };
        for (&key, &(before, produced)) in &*changes {
            if let Some(local) = key.checked_sub(origin)
                && current.value(local) == produced
            {
                current.assign(local, before);
            }
        }
    }
}

#[cfg(test)]
mod tests;
