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
    pub(super) fn push_oldest(&mut self, entry: T) {
        self.entries.push(entry);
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
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Entry(&'static str, u32);

    impl RingEntry for Entry {
        type Key = &'static str;
        fn key(&self) -> &'static str {
            self.0
        }
        fn is(&self, key: &&'static str) -> bool {
            self.0 == *key
        }
    }

    fn names<const N: usize>(ring: &VisitRing<Entry, N>) -> Vec<&'static str> {
        ring.iter().map(|entry| entry.0).collect()
    }

    fn switch<const N: usize>(ring: &mut VisitRing<Entry, N>, from: Entry, to: &'static str) {
        ring.record(&to, Some(Entry(to, 0)), Some(from), false);
    }

    #[test]
    fn a_switch_puts_the_shown_entry_first_and_the_left_one_after_it() {
        let mut ring = VisitRing::<Entry, 3>::default();
        ring.push_oldest(Entry("a", 0));
        switch(&mut ring, Entry("a", 1), "b");
        switch(&mut ring, Entry("b", 1), "c");
        assert_eq!(names(&ring), ["c", "b", "a"]);
        // Back to `a` moves it to the front; the limit drops the oldest.
        switch(&mut ring, Entry("c", 1), "a");
        assert_eq!(names(&ring), ["a", "c", "b"]);
        switch(&mut ring, Entry("a", 2), "d");
        assert_eq!(names(&ring), ["d", "a", "c"]);
        assert_eq!(ring.get(1), Some(&Entry("a", 2)));
    }

    #[test]
    fn steps_keep_the_order_wrap_and_store_what_was_left() {
        let mut ring = VisitRing::<Entry, 10>::default();
        ring.push_oldest(Entry("a", 0));
        assert_eq!(ring.neighbour(true, None), None);
        switch(&mut ring, Entry("a", 1), "b");
        switch(&mut ring, Entry("b", 1), "c");
        let back = ring.neighbour(true, None).unwrap();
        assert_eq!(ring.get(back), Some(&Entry("b", 1)));
        ring.record(&"b", None, Some(Entry("c", 7)), true);
        assert_eq!(names(&ring), ["c", "b", "a"]);
        assert_eq!(ring.get(0), Some(&Entry("c", 7)));
        // Back wraps from the oldest to the newest; forward from the newest
        // to the oldest.
        let back = ring.neighbour(true, None).unwrap();
        ring.record(
            &ring.get(back).unwrap().key(),
            None,
            Some(Entry("b", 2)),
            true,
        );
        assert_eq!(ring.neighbour(true, None), Some(0));
        assert_eq!(ring.neighbour(false, Some(&"c")), Some(2));
        // A switch after stepping back reorders as any switch does.
        switch(&mut ring, Entry("a", 3), "d");
        assert_eq!(names(&ring), ["d", "a", "c", "b"]);
        assert_eq!(ring.neighbour(true, None), Some(1));
    }
}
