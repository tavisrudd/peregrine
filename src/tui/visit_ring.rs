//! A visit ring: what a window or picker showed, most recent first, with
//! a step cursor on the entry on screen. `[` and `]` step a window through
//! its buffers with it, and `C-<up>` and `C-<down>` step the file picker
//! through its roots.
//!
//! Stepping moves the cursor and wraps at both ends; the order stays, so
//! back, back, forward walks back two entries and forward one. Any other
//! switch puts the entry shown first and the entry left after it, drops
//! older copies of both, and keeps at most `LIMIT` entries. The entry left
//! is stored as it was left, so stepping back restores it.

/// An entry of a [`VisitRing`], identified by a key: a buffer by its path
/// and revision, a picker root by its directory.
pub(super) trait RingEntry {
    type Key: PartialEq;
    fn key(&self) -> Self::Key;
    /// Whether this entry is the one `key` names.
    fn is(&self, key: &Self::Key) -> bool;
}

pub(super) struct VisitRing<T, const LIMIT: usize> {
    entries: Vec<T>,
    /// The entry on screen while stepping; the newest after a switch.
    step: usize,
}

impl<T: Clone, const LIMIT: usize> Clone for VisitRing<T, LIMIT> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            step: self.step,
        }
    }
}

impl<T, const LIMIT: usize> Default for VisitRing<T, LIMIT> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            step: 0,
        }
    }
}

impl<T: RingEntry + Clone, const LIMIT: usize> VisitRing<T, LIMIT> {
    pub(super) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.entries.iter()
    }

    /// The entries, for a change that keeps each entry's key.
    pub(super) fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.entries.iter_mut()
    }

    pub(super) fn get(&self, index: usize) -> Option<&T> {
        self.entries.get(index)
    }

    pub(super) fn position(&self, key: &T::Key) -> Option<usize> {
        self.entries.iter().position(|entry| entry.is(key))
    }

    pub(super) fn contains(&self, key: &T::Key) -> bool {
        self.position(key).is_some()
    }

    /// Adds `entry` as the oldest, as a buffer opened in the background is
    /// listed behind the ones shown.
    pub(super) fn push_oldest(&mut self, entry: T) -> bool {
        if self.entries.len() >= LIMIT {
            return false;
        }
        self.entries.push(entry);
        true
    }

    /// Drops the entries `key` names; the step stays where it is.
    pub(super) fn forget(&mut self, key: &T::Key) {
        self.entries.retain(|entry| !entry.is(key));
    }

    /// Puts the step on the entry `here` names, or on the newest.
    pub(super) fn step_to(&mut self, here: &T::Key) {
        self.step = self.position(here).unwrap_or(0);
    }

    /// The index one step back (older) or forward (newer) from `from`, or
    /// from the step, wrapping at both ends. `None` with nowhere else to go.
    pub(super) fn neighbour(&self, back: bool, from: Option<&T::Key>) -> Option<usize> {
        let len = self.entries.len();
        if len < 2 {
            return None;
        }
        let base = from.and_then(|key| self.position(key)).unwrap_or(self.step);
        Some(if back {
            (base + 1) % len
        } else {
            (base + len - 1) % len
        })
    }

    /// Records a switch to the entry `shown` names. A step (`step`) keeps
    /// the order: it stores `left` in its entry and moves the step onto
    /// `shown`. Any other switch, or a step to an entry no longer listed,
    /// puts `listed` (the entry shown, unless it is not to be listed) first
    /// and `left` after it.
    pub(super) fn record(
        &mut self,
        shown: &T::Key,
        listed: Option<T>,
        left: Option<T>,
        step: bool,
    ) {
        if step {
            if let Some(left) = &left {
                let left_key = left.key();
                if let Some(entry) = self.entries.iter_mut().find(|entry| entry.is(&left_key)) {
                    *entry = left.clone();
                }
            }
            if let Some(index) = self.position(shown) {
                self.step = index;
                return;
            }
        }
        let left = left.filter(|left| !left.is(shown));
        let left_key = left.as_ref().map(T::key);
        self.entries
            .retain(|entry| !entry.is(shown) && left_key.as_ref().is_none_or(|key| !entry.is(key)));
        if let Some(left) = left {
            self.entries.insert(0, left);
        }
        if let Some(listed) = listed {
            self.entries.insert(0, listed);
        }
        self.entries.truncate(LIMIT);
        self.step = 0;
    }
}

#[cfg(test)]
mod tests;
