//! Bounded worker-side cache of immutable project declaration facts.
//!
//! Every request first reads a coherent, bounded disk snapshot. A cached fact
//! range is reused only for that snapshot's path, file generation and exact
//! static tags grammar; source bytes never live in this cache.

use crate::platform::ffi::OsStrExt;
use crate::{
    loading::read_file_snapshot_bounded,
    resource::{FileStamp, ResourceData},
    worker::WorkerPermit,
};
use pere_syntax::tags::{self, Definition, TagsGrammar};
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
mod tests;
