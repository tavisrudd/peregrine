//! Shared edit reconciliation for canonical buffer folds and window snapshots.
use crate::folds::{Fold, Folds};
use std::collections::HashSet;

pub(super) trait FoldSnapshot {
    type Value: Copy + Eq;
    fn try_visit<E>(&self, f: impl FnMut(usize, Self::Value) -> Result<(), E>) -> Result<(), E>;
    fn visit(&self, mut f: impl FnMut(usize, Self::Value)) {
        let result = self.try_visit(|key, value| {
            f(key, value);
            Ok::<(), std::convert::Infallible>(())
        });
        match result {
            Ok(()) => (),
            Err(impossible) => match impossible {},
        }
    }
    fn value(&self, key: usize) -> Option<Self::Value>;
    fn assign(&mut self, key: usize, value: Option<Self::Value>);
}
impl FoldSnapshot for Folds {
    type Value = Fold;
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
impl FoldSnapshot for HashSet<usize> {
    type Value = ();
    fn try_visit<E>(&self, mut f: impl FnMut(usize, ()) -> Result<(), E>) -> Result<(), E> {
        for &key in self {
            f(key, ())?;
        }
        Ok(())
    }
    fn value(&self, key: usize) -> Option<()> {
        self.contains(&key).then_some(())
    }
    fn assign(&mut self, key: usize, value: Option<()>) {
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
        if next != Some(value) {
            if let Some(key) = key.checked_add(origin) {
                canonical.assign(key, next);
            }
        }
    });
    after.visit(|key, value| {
        if before.value(key).is_none() {
            if let Some(key) = key.checked_add(origin) {
                canonical.assign(key, Some(value));
            }
        }
    });
}

/// Reversible preview edits, expressed in canonical coordinates. Undo does not
/// overwrite unrelated edits or a newer conflicting value from another window.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct FoldUndo<V: Copy + Eq> {
    changes: Option<std::sync::Arc<UndoChanges<V>>>,
}
type UndoChanges<V> = std::collections::HashMap<usize, (Option<V>, Option<V>)>;
impl<V: Copy + Eq> Default for FoldUndo<V> {
    fn default() -> Self {
        Self { changes: None }
    }
}
impl<V: Copy + Eq> FoldUndo<V> {
    pub(super) fn record<S: FoldSnapshot<Value = V>>(
        &mut self,
        before: &S,
        after: &S,
        origin: usize,
    ) {
        let mut record = |key: usize, old, new| {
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
        mut key: impl FnMut(usize) -> Result<Option<usize>, String>,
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

    pub(super) fn apply<S: FoldSnapshot<Value = V>>(&self, current: &mut S, origin: usize) {
        let Some(changes) = &self.changes else {
            return;
        };
        for (&key, &(before, produced)) in &**changes {
            if let Some(local) = key.checked_sub(origin) {
                if current.value(local) == before {
                    current.assign(local, produced);
                }
            }
        }
    }
    pub(super) fn undo<S: FoldSnapshot<Value = V>>(&mut self, current: &mut S, origin: usize) {
        let Some(changes) = self.changes.take() else {
            return;
        };
        for (&key, &(before, produced)) in &*changes {
            if let Some(local) = key.checked_sub(origin) {
                if current.value(local) == produced {
                    current.assign(local, before);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_undo_capture_shares_an_immutable_snapshot_without_allocating() {
        let before = (0..100_000).collect::<HashSet<_>>();
        let mut undo = FoldUndo::default();
        undo.record(&before, &HashSet::new(), 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let snapshot = undo.clone();
                assert!(undo.same_snapshot(&snapshot));
            }
        });
        assert_eq!(allocations, 0);
        let mut snapshot = undo.clone();
        undo.record(&HashSet::from([100_001]), &HashSet::new(), 0);
        assert!(!undo.same_snapshot(&snapshot));
        let mut restored = HashSet::new();
        snapshot.undo(&mut restored, 0);
        assert_eq!(restored, before);
    }

    #[test]
    fn mapped_fold_undo_keeps_conditional_values_and_drops_colliding_keys() {
        let before = (0..4).collect::<HashSet<_>>();
        let after = HashSet::new();
        let mut undo = FoldUndo::default();
        undo.record(&before, &after, 0);
        let permit = crate::worker::WorkerPermit::for_test();
        let mut mapped = undo
            .mapped(
                |key| {
                    Ok(match key {
                        0 => Some(10),
                        1 | 2 => Some(20),
                        _ => None,
                    })
                },
                &permit,
            )
            .unwrap();
        let mut current = HashSet::from([99]);
        mapped.undo(&mut current, 0);
        assert_eq!(current, HashSet::from([10, 99]));
        let mut undo = undo
            .mapped(|key| Ok((key == 0).then_some(10)), &permit)
            .unwrap();
        let mut conflicting = HashSet::from([10, 99]);
        undo.undo(&mut conflicting, 0);
        assert_eq!(conflicting, HashSet::from([10, 99]));
    }

    #[test]
    fn fallible_fold_visitors_stop_at_the_first_error() {
        fn stopped<S: FoldSnapshot>(snapshot: &S) {
            let mut visited = 0;
            let result = snapshot.try_visit(|_, _| {
                visited += 1;
                if visited == 3 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err("cancelled"));
            assert_eq!(visited, 3);
            let mut total = 0;
            snapshot.visit(|_, _| total += 1);
            assert_eq!(total, 1024);
        }
        let keys = (0..1024).collect::<HashSet<_>>();
        stopped(&keys);
        let mut folds = Folds::default();
        for key in 0..1024 {
            folds.assign(key, Some(Fold::Subtree));
        }
        stopped(&folds);
    }
}
