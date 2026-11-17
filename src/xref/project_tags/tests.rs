use super::*;
use crate::worker::WorkerJob;
use std::sync::atomic::{AtomicUsize, Ordering};

static RUST_TAGS: TagsGrammar =
    TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/rust.scm"));
static OTHER_RUST_TAGS: TagsGrammar =
    TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/rust.scm"));
static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    std::env::temp_dir().join(format!(
        "pere-project-tags-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn repeated_request_reuses_facts_but_replacement_and_grammar_do_not() {
    let path = fixture();
    std::fs::write(&path, b"fn first() {}\n").unwrap();
    let language = tree_sitter_rust::LANGUAGE.into();
    let permit = WorkerPermit::for_test();
    let (first_resource, first) = read(&path, &RUST_TAGS, &language, &permit).unwrap();
    let (same_resource, same) = read(&path, &RUST_TAGS, &language, &permit).unwrap();
    assert!(!Arc::ptr_eq(&first_resource, &same_resource));
    assert!(Arc::ptr_eq(&first, &same));
    assert_eq!(&first_resource.bytes[first[0].name.clone()], b"first");

    let (_, other_grammar) = read(&path, &OTHER_RUST_TAGS, &language, &permit).unwrap();
    assert!(!Arc::ptr_eq(&first, &other_grammar));

    let replacement = path.with_extension("replacement");
    std::fs::write(&replacement, b"fn later() {}\n").unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    let (later_resource, later) = read(&path, &RUST_TAGS, &language, &permit).unwrap();
    assert!(!Arc::ptr_eq(&first, &later));
    assert_eq!(&later_resource.bytes[later[0].name.clone()], b"later");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn entry_and_byte_limits_evict_oldest_facts() {
    let path = fixture();
    std::fs::write(&path, b"").unwrap();
    let stamp = FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
    let facts = Arc::new(Vec::new());
    let mut cache = Cache::default();
    for index in 0..=MAX_ENTRIES {
        cache.insert(
            Path::new(&format!("candidate-{index}")),
            &stamp,
            &RUST_TAGS,
            Arc::clone(&facts),
        );
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert!(
        cache
            .get(Path::new("candidate-0"), &stamp, &RUST_TAGS)
            .is_none()
    );
    assert!(
        cache
            .get(
                Path::new(&format!("candidate-{MAX_ENTRIES}")),
                &stamp,
                &RUST_TAGS
            )
            .is_some()
    );

    let mut cache = Cache::default();
    let long = "x".repeat(MAX_FACT_BYTES / 2 + 1);
    let first = PathBuf::from(format!("a{long}"));
    let second = PathBuf::from(format!("b{long}"));
    cache.insert(&first, &stamp, &RUST_TAGS, Arc::clone(&facts));
    cache.insert(&second, &stamp, &RUST_TAGS, facts);
    assert_eq!(cache.entries.len(), 1);
    assert!(cache.bytes <= MAX_FACT_BYTES);
    assert!(cache.get(&first, &stamp, &RUST_TAGS).is_none());
    assert!(cache.get(&second, &stamp, &RUST_TAGS).is_some());

    let mut cache = Cache::default();
    let reserved = Arc::new(Vec::<Definition>::with_capacity(
        MAX_FACT_BYTES / size_of::<Definition>() + 1,
    ));
    assert!(reserved.is_empty());
    cache.insert(Path::new("reserved"), &stamp, &RUST_TAGS, reserved);
    assert!(
        cache.entries.is_empty(),
        "reserved capacity exceeds the byte cap"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cancelled_worker_cannot_publish_facts() {
    let path = fixture();
    std::fs::write(&path, b"fn actual() {}\n").unwrap();
    let stamp = FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let worker_path = path.clone();
    let job = WorkerJob::spawn_service("Cancelled project tags fixture", move |permit| {
        ready_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
        result_tx
            .send(read(
                &worker_path,
                &RUST_TAGS,
                &tree_sitter_rust::LANGUAGE.into(),
                permit,
            ))
            .unwrap();
        Ok(())
    });
    ready_rx.recv().unwrap();
    drop(job);
    resume_tx.send(()).unwrap();
    assert!(matches!(result_rx.recv().unwrap(), Err(Error::Tags(error)) if error == "cancelled"));
    assert!(
        cache()
            .lock()
            .unwrap()
            .get(&path, &stamp, &RUST_TAGS)
            .is_none()
    );
    std::fs::remove_file(path).unwrap();
}
