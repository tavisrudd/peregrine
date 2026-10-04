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
#[derive(Clone)]
pub(super) struct FoldUndo<V: Copy + Eq> {
    changes: Option<Box<UndoChanges<V>>>,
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
                .get_or_insert_with(|| Box::new(UndoChanges::new()));
            let change = changes.entry(key).or_insert((old, new));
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
        for (key, (before, produced)) in *changes {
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
