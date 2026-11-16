use super::*;

trait Speak: Sync {
    fn word(&self) -> &'static str;
}

struct Loud;
impl Speak for Loud {
    fn word(&self) -> &'static str {
        "LOUD"
    }
}

impl Capability for dyn Speak {
    type Value = Self;
}

struct NumbersSlot;
impl Capability for NumbersSlot {
    type Value = [u8];
}

static LOUD: Loud = Loud;
static ENTRIES: &[Entry] = crate::capabilities![
    dyn Speak => &LOUD,
    NumbersSlot => &[1, 2, 3],
];

#[test]
fn a_lookup_finds_its_own_key_and_type() {
    assert_eq!(find::<dyn Speak>(ENTRIES).map(Speak::word), Some("LOUD"));
    assert_eq!(find::<NumbersSlot>(ENTRIES), Some(&[1, 2, 3][..]));
}

#[test]
fn a_missing_key_finds_nothing() {
    assert!(find::<NumbersSlot>(&ENTRIES[..1]).is_none());
    assert!(find::<dyn Speak>(&[]).is_none());
}

#[test]
fn runtime_entries_answer_like_static_ones() {
    let entry = Entry::leaked::<dyn Speak>(&LOUD);
    assert!(entry.same_key(&ENTRIES[0]));
    assert!(!entry.same_key(&ENTRIES[1]));
    assert_eq!(entry.get::<dyn Speak>().map(Speak::word), Some("LOUD"));
}
