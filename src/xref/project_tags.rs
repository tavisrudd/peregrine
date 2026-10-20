//! Bounded worker-side cache of immutable project declaration facts.
//!
//! Every request first reads a coherent, bounded disk snapshot. A cached fact
//! range is reused only for that snapshot's path, file generation and exact
//! static tags grammar; source bytes never live in this cache.

use super::tags::{self, Definition, TagsGrammar};
use crate::platform::ffi::OsStrExt;
use crate::{
    loading::read_file_snapshot_bounded,
    resource::{FileStamp, ResourceData},
    worker::WorkerPermit,
};
use std::{
    collections::VecDeque,
    mem::size_of,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use tree_sitter::Language;

const SOURCE_LIMIT: usize = 2 << 20;
const MAX_ENTRIES: usize = 256;
const MAX_FACT_BYTES: usize = 8 << 20;

#[derive(Debug)]
pub(crate) enum Error {
    Read,
    Tags(String),
}

struct Entry {
    path: PathBuf,
    stamp: FileStamp,
    grammar: &'static TagsGrammar,
    facts: Arc<Vec<Definition>>,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl Cache {
    fn get(
        &mut self,
        path: &Path,
        stamp: &FileStamp,
        grammar: &'static TagsGrammar,
    ) -> Option<Arc<Vec<Definition>>> {
        let at = self.entries.iter().position(|entry| {
            entry.path == path && entry.stamp == *stamp && std::ptr::eq(entry.grammar, grammar)
        })?;
        let entry = self.entries.remove(at).expect("cache position exists");
        let facts = Arc::clone(&entry.facts);
        self.entries.push_back(entry);
        Some(facts)
    }

    fn insert(
        &mut self,
        path: &Path,
        stamp: &FileStamp,
        grammar: &'static TagsGrammar,
        facts: Arc<Vec<Definition>>,
    ) {
        // Vec capacity, not length, is the allocation this cache retains.
        // Count the entry and Arc header as well as path and fact storage.
        let bytes = size_of::<Entry>()
            .saturating_add(size_of::<Vec<Definition>>() + 2 * size_of::<usize>())
            .saturating_add(path.as_os_str().as_bytes().len())
            .saturating_add(facts.capacity().saturating_mul(size_of::<Definition>()));
        if bytes > MAX_FACT_BYTES {
            return;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes.saturating_add(bytes) > MAX_FACT_BYTES
        {
            let oldest = self
                .entries
                .pop_front()
                .expect("capacity requires an entry");
            self.bytes -= oldest.bytes;
        }
        self.entries.push_back(Entry {
            path: path.to_owned(),
            stamp: stamp.clone(),
            grammar,
            facts,
            bytes,
        });
        self.bytes += bytes;
    }
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::default()))
}

/// Read fresh bytes for this request, then reuse only facts proved by the
/// coherent snapshot's file stamp. Parsing happens outside the short cache
/// lock, and cancelled or expired workers cannot publish their results.
pub(crate) fn read(
    path: &Path,
    grammar: &'static TagsGrammar,
    language: &Language,
    permit: &WorkerPermit,
) -> Result<(Arc<ResourceData>, Arc<Vec<Definition>>), Error> {
    permit.check().map_err(Error::Tags)?;
    let snapshot =
        read_file_snapshot_bounded(path, permit, SOURCE_LIMIT).map_err(|_| Error::Read)?;
    permit.check().map_err(Error::Tags)?;
    let stamp = snapshot
        .file_stamp
        .as_ref()
        .expect("bounded ordinary-file snapshot has a stamp");
    if let Some(facts) = cache()
        .lock()
        .expect("project tags cache lock")
        .get(path, stamp, grammar)
    {
        permit.check().map_err(Error::Tags)?;
        return Ok((snapshot, facts));
    }

    let prepared = Arc::new(
        tags::all_definitions(grammar, language, &snapshot.bytes[..], permit)
            .map_err(Error::Tags)?,
    );
    permit.check().map_err(Error::Tags)?;
    let mut cache = cache().lock().expect("project tags cache lock");
    permit.check().map_err(Error::Tags)?;
    if let Some(facts) = cache.get(path, stamp, grammar) {
        permit.check().map_err(Error::Tags)?;
        return Ok((snapshot, facts));
    }
    cache.insert(path, stamp, grammar, Arc::clone(&prepared));
    if let Err(error) = permit.check() {
        // Cancellation arriving during publication revokes this insertion.
        if let Some(at) = cache
            .entries
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.facts, &prepared))
        {
            let removed = cache.entries.remove(at).expect("published entry exists");
            cache.bytes -= removed.bytes;
        }
        return Err(Error::Tags(error));
    }
    Ok((snapshot, prepared))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::WorkerJob;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/rust.scm"));
    static OTHER_RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/rust.scm"));
    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        std::env::temp_dir().join(format!(
            "ov-project-tags-{}-{}",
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
        assert!(cache
            .get(Path::new("candidate-0"), &stamp, &RUST_TAGS)
            .is_none());
        assert!(cache
            .get(
                Path::new(&format!("candidate-{MAX_ENTRIES}")),
                &stamp,
                &RUST_TAGS
            )
            .is_some());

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
        assert!(
            matches!(result_rx.recv().unwrap(), Err(Error::Tags(error)) if error == "cancelled")
        );
        assert!(cache()
            .lock()
            .unwrap()
            .get(&path, &stamp, &RUST_TAGS)
            .is_none());
        std::fs::remove_file(path).unwrap();
    }
}
