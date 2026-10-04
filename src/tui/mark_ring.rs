//! One interpretation's local mark ring, shared by all its attached windows.
use std::sync::{Arc, Mutex};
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
