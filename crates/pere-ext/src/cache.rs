//! The on-disk cache of compiled artifacts, without Wasmtime: where entries
//! live, how they are written whole, and how a read is verified.
//!
//! ```text
//! <root>/<settings>-<engine12>/<sha256 of the wasm>.cwasm
//! <root>/<settings>-<engine12>/<sha256 of the wasm>.sum
//! ```
//!
//! `<settings>` is [`Settings::encode`]. `<engine12>` is the first 12 hex
//! digits of a SHA-256 over the full pinned Wasmtime version, the target and
//! the settings and a hand-bumped revision of the engine configuration, so an
//! upgrade or a settings change starts a new directory.
//! The `.sum` holds a checksum of the artifact: Wasmtime's own load check
//! covers the header and engine metadata but not the code, and a damaged
//! code byte can crash the process inside `deserialize`.
//!
//! `<root>/cache.lock` is an advisory lock shared by every process: a store
//! and a hit's last-use stamp hold it shared, an eviction pass
//! ([`ArtifactCache::evict`]) holds it exclusive. A pass therefore never
//! overlaps a store or a stamp. Lookups take no lock and never remove
//! anything: a damaged entry is replaced by the store after its recompile.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::settings::Settings;
use crate::WASMTIME_VERSION;

/// Compiled artifacts under one root directory.
#[derive(Clone, Debug)]
pub struct ArtifactCache {
    root: PathBuf,
}

/// One cache entry: the artifact and its checksum file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub artifact: PathBuf,
    pub sum: PathBuf,
}

/// The name endings of an entry's artifact and checksum files, and of a
/// store's temporary files (which also start with a dot).
pub(crate) const ARTIFACT_SUFFIX: &str = ".cwasm";
pub(crate) const SUM_SUFFIX: &str = ".sum";
pub(crate) const TEMPORARY_SUFFIX: &str = ".tmp";

impl Entry {
    /// The entry for content hash `content` in engine directory `dir`.
    pub(crate) fn in_dir(dir: &Path, content: &str) -> Self {
        Self {
            artifact: dir.join(format!("{content}{ARTIFACT_SUFFIX}")),
            sum: dir.join(format!("{content}{SUM_SUFFIX}")),
        }
    }
}

/// Why a lookup did not produce a loaded artifact. Each is recompiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No artifact, or one that vanished during the lookup (another process
    /// removed or replaced it).
    Absent,
    /// The artifact is unreadable, its `.sum` is missing or wrong, or the
    /// checksum does not match the bytes read. The entry stays until the
    /// recompile's store replaces it.
    Damaged(String),
    /// The checksum matched, but Wasmtime refused the artifact for this
    /// engine (another execution mode, a stale engine, a CPU feature it
    /// lacks). The entry stays until the recompile's store replaces it.
    Refused(String),
}

/// An artifact read once and checked against its `.sum`. Load from
/// `bytes`, never from the file again: the file may be replaced after the
/// check.
#[derive(Debug)]
pub struct Verified {
    pub bytes: Vec<u8>,
}

/// Which file a read saw, so a `.sum` that vanished with its artifact is
/// told apart from one missing beside an artifact still there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

/// Lowercase hex SHA-256 of Wasm bytes: the content part of a cache key.
/// The extension manifest computes it once at install time, so a warm
/// lookup never hashes the Wasm.
pub fn content_hash(wasm: &[u8]) -> String {
    hex(&Sha256::digest(wasm))
}

/// Whether `text` has the form [`content_hash`] produces. Anything else is
/// refused before it becomes part of a path.
pub fn valid_content_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The checksum stored in a `.sum` file, with its algorithm named. CRC-32
/// detects every single-bit flip and burst up to 32 bits and misses other
/// random damage with probability 2^-32; it guards against a damaged disk,
/// not an attacker, who could as well write a valid artifact.
pub(crate) fn checksum(artifact: &[u8]) -> String {
    format!("crc32:{:08x}", crc32fast::hash(artifact))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

/// Bump when [`Settings::config`] changes the compiled code without a
/// Wasmtime upgrade, so artifacts from before and after the change land in
/// different directories instead of being refused and deleted in turn by
/// viewers of either version that share the cache.
const CACHE_REVISION: &str = "1";

/// Distinguishes temporary files of concurrent stores in one process.
static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// The lock file every store, stamp and eviction pass coordinates on.
const LOCK: &str = "cache.lock";

/// A hit refreshes its entry's last-use stamp (the artifact's mtime) only
/// when the stamp is older than this, so most hits write nothing.
pub(crate) const STAMP_INTERVAL: Duration = Duration::from_secs(60 * 60);

impl ArtifactCache {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `$XDG_CACHE_HOME/peregrine/wasm`, else `$HOME/.cache/peregrine/wasm`,
    /// from values the caller captured at startup.
    pub fn default_root(
        xdg_cache_home: Option<&OsStr>,
        home: Option<&Path>,
    ) -> Result<PathBuf, String> {
        xdg_cache_home
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join(".cache")))
            .map(|dir| dir.join("peregrine/wasm"))
            .ok_or_else(|| "no cache directory (set XDG_CACHE_HOME or HOME)".to_owned())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory name for one engine: `<settings>-<engine12>`.
    pub fn engine_dir_name(settings: Settings) -> String {
        let mut hasher = Sha256::new();
        for part in [
            WASMTIME_VERSION,
            CACHE_REVISION,
            std::env::consts::ARCH,
            std::env::consts::OS,
            settings.encode(),
        ] {
            hasher.update(part.as_bytes());
            hasher.update([0]);
        }
        let digest = hex(&hasher.finalize());
        format!("{}-{}", settings.encode(), &digest[..12])
    }

    /// The entry for Wasm with content hash `content` under `settings`.
    pub fn entry(&self, settings: Settings, content: &str) -> Result<Entry, String> {
        if !valid_content_hash(content) {
            return Err(format!("not a SHA-256 content hash: {content:?}"));
        }
        Ok(Entry::in_dir(
            &self.root.join(Self::engine_dir_name(settings)),
            content,
        ))
    }

    /// Read the artifact once and check it against its `.sum`. A missing
    /// entry, or one that vanishes while it is read, is [`Miss::Absent`].
    /// Nothing is removed. A verified artifact whose last-use stamp is older
    /// than an hour gets a fresh one.
    pub fn read_verified(&self, entry: &Entry) -> Result<Verified, Miss> {
        let file = match File::open(&entry.artifact) {
            Ok(file) => file,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Err(Miss::Absent)
            }
            Err(e) => return Err(Miss::Damaged(format!("open: {e}"))),
        };
        self.verify_open(entry, file)
    }

    /// The rest of [`Self::read_verified`], from an artifact already open.
    /// Separate so a test can remove the entry between the open and the
    /// `.sum` read, as another process would.
    fn verify_open(&self, entry: &Entry, mut file: File) -> Result<Verified, Miss> {
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(e) => return Err(Miss::Damaged(format!("stat: {e}"))),
        };
        let identity = Identity::of(&metadata);
        let mut bytes = Vec::new();
        if let Err(e) = file.read_to_end(&mut bytes) {
            return Err(Miss::Damaged(format!("read: {e}")));
        }
        let expected = match std::fs::read_to_string(&entry.sum) {
            Ok(sum) => sum,
            // Removed with its artifact by another process after the open:
            // the entry is gone, not damaged.
            Err(e) if e.kind() == ErrorKind::NotFound && !still_there(entry, identity) => {
                return Err(Miss::Absent)
            }
            Err(e) => return Err(Miss::Damaged(format!("checksum file: {e}"))),
        };
        if expected != checksum(&bytes) {
            return Err(Miss::Damaged("checksum mismatch".to_owned()));
        }
        if let Ok(modified) = metadata.modified() {
            self.stamp(&file, modified, SystemTime::now());
        }
        Ok(Verified { bytes })
    }

    /// Record a use of the artifact open as `file`: set its mtime to `now`
    /// when it is older than [`STAMP_INTERVAL`]. The stamp holds the lock
    /// shared and is skipped while an eviction pass holds it, so a pass sees
    /// every stamp made before it started. A failed stamp only makes the
    /// entry look older.
    fn stamp(&self, file: &File, modified: SystemTime, now: SystemTime) {
        if now
            .duration_since(modified)
            .map_or(true, |age| age < STAMP_INTERVAL)
        {
            return;
        }
        let Ok(lock) = self.open_lock() else {
            return;
        };
        if lock.try_lock_shared().is_ok() {
            let _ = file.set_modified(now);
        }
    }

    /// Open (creating it if needed) the lock file. The root must exist.
    pub(crate) fn open_lock(&self) -> std::io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(LOCK))
    }

    /// Write an entry whole, holding the lock shared so no eviction pass
    /// runs meanwhile: the `.sum`, then the artifact, each written to a
    /// unique temporary file in the same directory and renamed into place.
    /// A crash between the renames leaves an artifact that fails its check
    /// and is recompiled, never one that loads unchecked.
    pub fn store(&self, entry: &Entry, artifact: &[u8]) -> Result<(), String> {
        let dir = entry
            .artifact
            .parent()
            .ok_or_else(|| format!("{}: no parent directory", entry.artifact.display()))?;
        let root = &self.root;
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let lock = self
            .open_lock()
            .and_then(|lock| lock.lock_shared().map(|()| lock))
            .map_err(|e| format!("{}: {e}", root.join(LOCK).display()))?;
        // Created under the lock: a pass may remove an empty directory of
        // another engine, which is this one for another viewer.
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_atomic(&entry.sum, checksum(artifact).as_bytes())?;
        let stored = write_atomic(&entry.artifact, artifact);
        drop(lock);
        stored
    }
}

fn still_there(entry: &Entry, identity: Identity) -> bool {
    std::fs::symlink_metadata(&entry.artifact).is_ok_and(|m| Identity::of(&m) == identity)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| format!("{}: no file name", path.display()))?;
    let temporary = path.with_file_name(format!(
        ".{name}.{}.{}{TEMPORARY_SUFFIX}",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let written = File::create_new(&temporary)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&temporary, path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        format!("{}: {e}", path.display())
    })
}

mod evict;
pub use evict::{Eviction, Policy};

#[cfg(test)]
mod tests;
