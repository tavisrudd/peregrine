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

#[test]
fn oldest_admission_respects_capacity() {
    let mut ring = VisitRing::<Entry, 2>::default();
    assert!(ring.push_oldest(Entry("a", 0)));
    assert!(ring.push_oldest(Entry("b", 0)));
    assert!(!ring.push_oldest(Entry("c", 0)));
    assert_eq!(names(&ring), ["a", "b"]);
    assert!(!VisitRing::<Entry, 0>::default().push_oldest(Entry("a", 0)));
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
