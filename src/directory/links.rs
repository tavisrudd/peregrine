//! Symbolic links in a directory listing, read lazily: a link's target text
//! and what it resolves to are read on a worker the first time its row is
//! drawn, and kept in a cache the facts' clones share. The scan itself reads
//! only the root's own link.

use super::{EntryKind, Facts, LinkTarget};
use crate::paths::{absolute_from_working_directory, display_home_path};
use crate::platform::ffi::OsStrExt;
use crate::worker::WorkerPermit;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// Raw slash-separated components, preserving dots and the absolute root.
pub(crate) fn link_components(path: &OsStr) -> impl DoubleEndedIterator<Item = &OsStr> {
    let bytes = path.as_bytes();
    bytes
        .starts_with(b"/")
        .then_some(OsStr::new("/"))
        .into_iter()
        .chain(
            bytes
                .split(|byte| *byte == b'/')
                .filter(|part| !part.is_empty())
                .map(OsStr::from_bytes),
        )
}

/// The most bytes of a link's target text kept; the display narrows a
/// target long before this. A longer target keeps its last bytes, the end
/// that names what it points to.
pub(super) const LINK_TARGET_BYTES: usize = 512;

/// A link's sanitized target text and what it resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedLink {
    pub(crate) text: String,
    pub(crate) resolved: LinkTarget,
    /// The text lost its leading bytes to [`LINK_TARGET_BYTES`]; the
    /// display starts it with `…`.
    pub(crate) cut: bool,
}

impl ResolvedLink {
    pub(crate) fn view(&self) -> LinkView<'_> {
        LinkView {
            text: &self.text,
            resolved: self.resolved,
            cut: self.cut,
        }
    }
}

/// A borrowed [`ResolvedLink`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinkView<'a> {
    pub(crate) text: &'a str,
    pub(crate) resolved: LinkTarget,
    pub(crate) cut: bool,
}

#[derive(Clone, Copy)]
struct Record {
    text: (u32, u32),
    resolved: LinkTarget,
    cut: bool,
}

#[derive(Default)]
struct Inner {
    /// Keyed by the link's label offset, which sorting never moves and
    /// which a staged scan keeps when it restores a suspended visit.
    records: HashMap<u32, Record>,
    text: String,
}

/// Links resolved so far, append-only. Published facts are immutable and
/// shared, so the cache is interior-mutable; only workers take its lock,
/// each time for one lookup or one insert.
#[derive(Default)]
pub(crate) struct LinkCache {
    inner: Mutex<Inner>,
    /// Retained bytes, readable without the lock.
    bytes: AtomicUsize,
    /// Target text bytes and records, for presizing a projection's copy.
    text_bytes: AtomicUsize,
    records: AtomicUsize,
}

impl LinkCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    /// The mean target length cached so far, at least a typical 64 bytes:
    /// the room a projection's copy reserves per drawn link.
    fn typical_text(&self) -> usize {
        let records = self.records.load(Ordering::Relaxed);
        let text = self.text_bytes.load(Ordering::Relaxed);
        (text / records.max(1) + 1).max(64)
    }

    #[cfg(test)]
    pub(super) fn get(&self, key: u32) -> Option<ResolvedLink> {
        let inner = self.lock();
        let record = inner.records.get(&key)?;
        Some(ResolvedLink {
            text: inner.text[record.text.0 as usize..record.text.1 as usize].to_owned(),
            resolved: record.resolved,
            cut: record.cut,
        })
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().records.len()
    }

    /// Copy the record of `key` into `drawn` for `entry`; false when the
    /// link is not resolved yet.
    fn copy_into(&self, key: u32, entry: usize, drawn: &mut DrawnLinks) -> bool {
        let inner = self.lock();
        let Some(record) = inner.records.get(&key) else {
            return false;
        };
        drawn.push(
            entry,
            &inner.text[record.text.0 as usize..record.text.1 as usize],
            record.resolved,
            record.cut,
        );
        true
    }

    fn insert(&self, key: u32, text: &str, resolved: LinkTarget, cut: bool) {
        let mut inner = self.lock();
        if inner.records.contains_key(&key) {
            return;
        }
        let start = inner.text.len();
        inner.text.push_str(text);
        let end = inner.text.len();
        inner.records.insert(
            key,
            Record {
                text: (narrow(start), narrow(end)),
                resolved,
                cut,
            },
        );
        self.bytes.fetch_add(
            text.len() + std::mem::size_of::<(u32, Record)>(),
            Ordering::Relaxed,
        );
        self.text_bytes.fetch_add(text.len(), Ordering::Relaxed);
        self.records.fetch_add(1, Ordering::Relaxed);
    }

    /// Copy one record, when resolved, into another cache under a new key:
    /// a retained preview reuses what its source facts resolved.
    pub(super) fn copy_to(&self, key: u32, other: &Self, other_key: u32) {
        // Holding this cache's lock while `insert` takes `other`'s cannot
        // deadlock: `other` is the fresh cache of facts the retained preview
        // is still building on this worker, unshared until they are
        // published, so no thread can hold its lock and wait for this one.
        let inner = self.lock();
        if let Some(record) = inner.records.get(&key) {
            other.insert(
                other_key,
                &inner.text[record.text.0 as usize..record.text.1 as usize],
                record.resolved,
                record.cut,
            );
        }
    }
}

impl std::fmt::Debug for LinkCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never take the lock to format: a UI-thread debug print must not wait.
        f.debug_struct("LinkCache")
            .field("bytes", &self.retained_bytes())
            .finish_non_exhaustive()
    }
}

fn narrow(value: usize) -> u32 {
    u32::try_from(value).expect("link cache text stays within u32")
}

/// The links of one projection's drawn rows, copied out of the cache so the
/// rows format without its lock. Sorted by entry.
#[derive(Default)]
pub(crate) struct DrawnLinks {
    text: String,
    records: Vec<(u32, Range<u32>, LinkTarget, bool)>,
}

impl DrawnLinks {
    fn push(&mut self, entry: usize, text: &str, resolved: LinkTarget, cut: bool) {
        let start = self.text.len();
        self.text.push_str(text);
        self.records.push((
            narrow(entry),
            narrow(start)..narrow(self.text.len()),
            resolved,
            cut,
        ));
    }

    pub(crate) fn get(&self, entry: usize) -> Option<LinkView<'_>> {
        let entry = u32::try_from(entry).ok()?;
        let index = self
            .records
            .binary_search_by_key(&entry, |record| record.0)
            .ok()?;
        let (_, range, resolved, cut) = &self.records[index];
        Some(LinkView {
            text: &self.text[range.start as usize..range.end as usize],
            resolved: *resolved,
            cut: *cut,
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Links read from the file system on this thread.
    pub(super) static LINK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Resolve the `count` links among `entries` (source entries in increasing order),
/// reading each one not yet in the cache, and return all of them for the
/// rows that draw them. Runs on a worker; never call it on the UI thread.
pub(super) fn resolve_drawn(
    facts: &Facts,
    count: usize,
    entries: impl Iterator<Item = usize>,
    permit: &WorkerPermit,
) -> Result<DrawnLinks, String> {
    // Presized for `count` links of the cache's mean target length, so a
    // warm projection's copy does not grow.
    let mut drawn = DrawnLinks {
        text: String::with_capacity(count * facts.links.typical_text()),
        records: Vec::with_capacity(count),
    };
    let mut reader: Option<LinkReader> = None;
    let mut open_parent = None;
    let mut directory = PathBuf::new();
    for entry in entries {
        let node = &facts.nodes[entry];
        if node.kind != EntryKind::Symlink {
            continue;
        }
        permit.check()?;
        let key = node.label.start;
        if facts.links.copy_into(key, entry, &mut drawn) {
            continue;
        }
        let Some(parent) = node.parent() else {
            continue;
        };
        let reader = reader.get_or_insert_with(LinkReader::default);
        // Entries of one directory are contiguous, so its descriptor is
        // opened once for all its drawn links.
        if open_parent != Some(parent) {
            facts.write_path(parent, &mut directory);
            reader.open(&directory);
            open_parent = Some(parent);
        }
        if reader.transient {
            // Out of descriptors or memory, or interrupted: not a fact about
            // the link. It stays unresolved, its row draws as a plain name,
            // and a later projection reads it again.
            continue;
        }
        let resolved = reader.read(OsStr::from_bytes(&facts.names[node.name()]));
        let (text, cut) = link_text(reader.text());
        facts.links.insert(key, &text, resolved, cut);
        drawn.push(entry, &text, resolved, cut);
    }
    Ok(drawn)
}

/// The root's own link when `root` is one: read when the scan starts.
pub(super) fn read_root(root: &Path) -> Option<ResolvedLink> {
    let mut reader = LinkReader::default();
    let resolved = reader.read_root(root)?;
    let (text, cut) = link_text(reader.text());
    Some(ResolvedLink {
        text: text.into_owned(),
        resolved,
        cut,
    })
}

/// The stored form of a link's target text: decoded and sanitized like a
/// label, and cut to its last [`LINK_TARGET_BYTES`] at a character
/// boundary; true when cut.
fn link_text(raw: &[u8]) -> (Cow<'_, str>, bool) {
    let decoded = OsStr::from_bytes(raw).to_string_lossy();
    let mut text = match decoded {
        Cow::Borrowed(text) => pere_text::sanitize_label(text),
        Cow::Owned(text) => Cow::Owned(pere_text::sanitize_label_owned(text)),
    };
    if text.len() <= LINK_TARGET_BYTES {
        return (text, false);
    }
    let start = text.ceil_char_boundary(text.len() - LINK_TARGET_BYTES);
    match &mut text {
        Cow::Borrowed(borrowed) => *borrowed = &borrowed[start..],
        Cow::Owned(owned) => {
            owned.drain(..start);
        }
    }
    (text, true)
}

/// Reads links relative to one held `O_PATH` descriptor of their directory,
/// so the directory's own path is not walked again for each link.
#[derive(Default)]
struct LinkReader {
    directory: Option<rustix::fd::OwnedFd>,
    /// The directory failed to open for a passing reason (`EMFILE`,
    /// `ENFILE`, `ENOMEM`, `EINTR`), so its links are left unread.
    transient: bool,
    /// Room for the longest link text the kernel stores, allocated on the
    /// first link read.
    buffer: Vec<u8>,
    /// The length of the last link's text in `buffer`; 0 when unreadable.
    len: usize,
}

/// Linux stores at most `PATH_MAX` - 1 bytes of link text.
const LINK_TEXT_BYTES: usize = 4096;

impl LinkReader {
    fn text(&self) -> &[u8] {
        &self.buffer[..self.len]
    }

    fn open(&mut self, directory: &Path) {
        use rustix::fs::{Mode, OFlags};
        let opened = rustix::fs::open(
            directory,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        );
        self.transient = opened.as_ref().err().is_some_and(|&error| transient(error));
        self.directory = opened.ok();
    }

    /// Read the link `name` in the open directory.
    fn read(&mut self, name: &OsStr) -> LinkTarget {
        #[cfg(test)]
        LINK_READS.with(|reads| reads.set(reads.get() + 1));
        let Some(directory) = self.directory.take() else {
            self.len = 0;
            return LinkTarget::Unreadable;
        };
        let resolved = if self.read_text(&directory, name) {
            resolve(&directory, name)
        } else {
            LinkTarget::Unreadable
        };
        self.directory = Some(directory);
        resolved
    }

    /// Read `root` when it is itself a link; `None` when it is not one.
    fn read_root(&mut self, root: &Path) -> Option<LinkTarget> {
        let root = root.as_os_str();
        self.read_text(rustix::fs::CWD, root)
            .then(|| resolve(rustix::fs::CWD, root))
    }

    fn read_text(&mut self, directory: impl rustix::fd::AsFd, name: &OsStr) -> bool {
        if self.buffer.is_empty() {
            self.buffer.resize(LINK_TEXT_BYTES, 0);
        }
        self.len = rustix::fs::readlinkat_raw(directory, name, &mut self.buffer[..]).unwrap_or(0);
        self.len != 0
    }
}

/// Resolve a followed link or one of its displayed target segments on a worker.
pub(crate) fn resolve_follow(
    link: &Path,
    from_end: Option<usize>,
    permit: &WorkerPermit,
) -> Result<(PathBuf, LinkTarget), String> {
    let link = absolute_from_working_directory(link);
    permit.check()?;
    if !fs::symlink_metadata(&link)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Selected row is not a symbolic link".to_owned());
    }
    let destination = if let Some(index) = from_end.filter(|index| *index > 0) {
        let raw = fs::read_link(&link).map_err(|e| e.to_string())?;
        let keep = link_components(raw.as_os_str())
            .count()
            .checked_sub(index)
            .filter(|keep| *keep > 0)
            .ok_or("Link target has fewer components than the clicked segment")?;
        let prefix: PathBuf = link_components(raw.as_os_str()).take(keep).collect();
        link.parent().ok_or("Link has no parent")?.join(prefix)
    } else {
        link.clone()
    };
    let target = fs::canonicalize(&destination).map_err(|error| {
        let reason = match error.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => "broken link".to_owned(),
            _ if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                "link loop".to_owned()
            }
            _ => error.to_string(),
        };
        format!("Cannot follow {}: {reason}", display_home_path(&link))
    })?;
    permit.check()?;
    let metadata = fs::metadata(&target).map_err(|e| e.to_string())?;
    Ok((target, classify(metadata.is_dir(), metadata.is_file())))
}

fn classify(directory: bool, file: bool) -> LinkTarget {
    if directory {
        LinkTarget::Directory
    } else if file {
        LinkTarget::File
    } else {
        LinkTarget::Other
    }
}

/// Whether a directory failed to open for a passing reason, which says
/// nothing about its links.
fn transient(error: rustix::io::Errno) -> bool {
    use rustix::io::Errno;
    matches!(
        error,
        Errno::MFILE | Errno::NFILE | Errno::NOMEM | Errno::INTR
    )
}

/// What the link resolves to. The one stat follows the whole chain but
/// never triggers an automount of the final component, and asks for no
/// synchronisation with a network file system's server.
fn resolve(directory: impl rustix::fd::AsFd, name: &OsStr) -> LinkTarget {
    use rustix::fs::{AtFlags, FileType, StatxFlags};
    match rustix::fs::statx(
        directory,
        name,
        AtFlags::NO_AUTOMOUNT | AtFlags::STATX_DONT_SYNC,
        StatxFlags::TYPE,
    ) {
        Ok(stat) => {
            let kind = FileType::from_raw_mode(u32::from(stat.stx_mode));
            classify(kind == FileType::Directory, kind == FileType::RegularFile)
        }
        Err(rustix::io::Errno::ACCESS) => LinkTarget::Denied,
        Err(_) => LinkTarget::Broken,
    }
}

#[cfg(test)]
mod tests;
