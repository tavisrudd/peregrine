//! Deferred startup admission is a one-shot token, not a runtime owner.

use super::DeferredExtras;
use std::path::PathBuf;

#[test]
fn successful_admission_returns_extra_files_once() {
    let files = [PathBuf::from("one.org"), PathBuf::from("two.rs")];
    let mut extras = DeferredExtras::new(&files);

    assert_eq!(extras.take_ready(), Some(files.as_slice()));
    assert!(extras.take_ready().is_none());
    assert!(extras.take_ready().is_none());
}

#[test]
fn empty_extras_never_admit_a_load() {
    let mut empty = DeferredExtras::new(&[]);
    assert!(empty.take_ready().is_none());
    assert!(empty.take_ready().is_none());
}

#[test]
fn spent_admission_checks_allocate_nothing() {
    let files = [PathBuf::from("extra.org")];
    let mut spent = DeferredExtras::new(&files);
    assert_eq!(spent.take_ready(), Some(files.as_slice()));

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(spent.take_ready().is_none());
        }
    });
    assert_eq!(allocations, 0);
}
