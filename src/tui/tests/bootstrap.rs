//! Deferred startup admission is a one-shot token, not a runtime owner.

use super::DeferredExtras;
use std::path::PathBuf;

#[test]
fn successful_admission_returns_extra_files_once() {
    let files = [PathBuf::from("one.org"), PathBuf::from("two.rs")];
    let mut extras = DeferredExtras::new(&files);

    assert_eq!(extras.take_ready(true), Some(files.as_slice()));
    assert!(extras.take_ready(true).is_none());
    assert!(extras.take_ready(true).is_none());
}

#[test]
fn pending_initial_source_does_not_consume_extra_file_admission() {
    let files = [PathBuf::from("extra.org")];
    let mut extras = DeferredExtras::new(&files);

    assert!(extras.take_ready(false).is_none());
    assert!(extras.take_ready(false).is_none());
    assert_eq!(extras.take_ready(true), Some(files.as_slice()));
    assert!(extras.take_ready(true).is_none());
}

#[test]
fn empty_extras_never_admit_a_load() {
    let mut empty = DeferredExtras::new(&[]);
    assert!(empty.take_ready(true).is_none());
    assert!(empty.take_ready(true).is_none());
}

#[test]
fn pending_and_spent_admission_checks_allocate_nothing() {
    let files = [PathBuf::from("extra.org")];
    let mut pending = DeferredExtras::new(&files);
    let mut spent = DeferredExtras::new(&files);
    assert_eq!(spent.take_ready(true), Some(files.as_slice()));

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(pending.take_ready(false).is_none());
            assert!(spent.take_ready(true).is_none());
        }
    });
    assert_eq!(allocations, 0);
}
