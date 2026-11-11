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

use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Why a lookup did not produce a loaded artifact. Each is recompiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No artifact, or one that vanished during the lookup (another process
    /// removed or replaced it).
    Absent,
    /// The artifact is unreadable, its `.sum` is missing or wrong, or the
    /// checksum does not match the bytes read. The entry was removed, except
    /// when the artifact could not even be opened or examined (such as
    /// permission denied), where nothing identifies the file to remove.
    Damaged(String),
    /// The checksum matched, but Wasmtime refused the artifact for this
    /// engine (another execution mode, a stale engine, a CPU feature it
    /// lacks). The entry was removed.
    Refused(String),
}

/// An artifact read once and checked against its `.sum`. Load from
/// `bytes`, never from the file again: the file may be replaced after the
/// check.
#[derive(Debug)]
pub struct Verified {
    pub bytes: Vec<u8>,
    identity: Identity,
}

/// Which file a read saw, so a removal does not take a newer file that
/// another process stored under the same name meanwhile.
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
        let dir = self.root.join(Self::engine_dir_name(settings));
        Ok(Entry {
            artifact: dir.join(format!("{content}.cwasm")),
            sum: dir.join(format!("{content}.sum")),
        })
    }

    /// Read the artifact once and check it against its `.sum`. A damaged
    /// entry is removed; a missing one, or one that vanishes while it is
    /// read, is [`Miss::Absent`] and left alone.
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
        let identity = match file.metadata() {
            Ok(metadata) => Identity::of(&metadata),
            Err(e) => return Err(Miss::Damaged(format!("stat: {e}"))),
        };
        let mut bytes = Vec::new();
        if let Err(e) = file.read_to_end(&mut bytes) {
            return Err(self.discard(entry, identity, format!("read: {e}")));
        }
        let expected = match std::fs::read_to_string(&entry.sum) {
            Ok(sum) => sum,
            // Removed with its artifact by another process after the open:
            // the entry is gone, not damaged.
            Err(e) if e.kind() == ErrorKind::NotFound && !still_there(entry, identity) => {
                return Err(Miss::Absent)
            }
            Err(e) => return Err(self.discard(entry, identity, format!("checksum file: {e}"))),
        };
        if expected != checksum(&bytes) {
            return Err(self.discard(entry, identity, "checksum mismatch".to_owned()));
        }
        Ok(Verified { bytes, identity })
    }

    /// Remove an entry whose verified artifact Wasmtime refused.
    pub fn refuse(&self, entry: &Entry, verified: Verified, reason: String) -> Miss {
        self.remove(entry, verified.identity);
        Miss::Refused(reason)
    }

    fn discard(&self, entry: &Entry, identity: Identity, reason: String) -> Miss {
        self.remove(entry, identity);
        Miss::Damaged(reason)
    }

    /// Unlink the entry if its artifact is still the file that was read.
    /// Only ever unlink: a process that mapped the old file keeps running
    /// it, while truncating it in place would kill that process.
    fn remove(&self, entry: &Entry, identity: Identity) {
        if !still_there(entry, identity) {
            return;
        }
        let _ = std::fs::remove_file(&entry.artifact);
        // A fresh artifact stored meanwhile keeps its `.sum`.
        if std::fs::symlink_metadata(&entry.artifact).is_err() {
            let _ = std::fs::remove_file(&entry.sum);
        }
    }

    /// Write an entry whole: the `.sum`, then the artifact, each written
    /// to a unique temporary file in the same directory and renamed into
    /// place. A crash between the renames leaves an artifact that fails its
    /// check and is recompiled, never one that loads unchecked.
    pub fn store(&self, entry: &Entry, artifact: &[u8]) -> Result<(), String> {
        let dir = entry
            .artifact
            .parent()
            .ok_or_else(|| format!("{}: no parent directory", entry.artifact.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_atomic(&entry.sum, checksum(artifact).as_bytes())?;
        write_atomic(&entry.artifact, artifact)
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
        ".{name}.{}.{}.tmp",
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

#[cfg(test)]
mod tests;
