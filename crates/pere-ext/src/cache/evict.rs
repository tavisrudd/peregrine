//! Eviction: removing artifacts nobody uses.
//!
//! An entry's last use is its artifact's mtime, refreshed by a verified read
//! when older than an hour (`STAMP_INTERVAL`). Access times are unreliable
//! (`noatime`, `relatime`), and an artifact is never rewritten in place, so
//! its mtime is free to carry the stamp.
//!
//! A pass holds the cache lock exclusive, taken without waiting: when any
//! process is storing or stamping, the pass is skipped. So no store or stamp
//! overlaps a pass, an entry's artifact and `.sum` go together, and every
//! temporary file a pass sees was left by a crash. Lookups take no lock; a
//! lookup that opened an artifact before the pass unlinked it still reads it
//! whole, and one that finds the entry gone is a plain miss.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{valid_content_hash, ArtifactCache, Entry, ARTIFACT_SUFFIX, SUM_SUFFIX};
use crate::settings::Settings;

/// The marker whose mtime records the end of the last completed pass.
const MARKER: &str = "evicted";

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// When entries are removed and how often a pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// An entry in one of this build's engine directories goes when unused
    /// this long.
    pub unused: Duration,
    /// An entry in another engine's directory (another Wasmtime version,
    /// cache revision or target) goes when unused this long. Shorter than
    /// `unused`, but not zero: another installed viewer may still use it.
    pub other_engine_unused: Duration,
    /// A pass within this long of the last completed one does nothing.
    pub every: Duration,
    /// Maximum combined bytes of cache artifacts and their checksum files.
    pub max_bytes: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            unused: 30 * DAY,
            other_engine_unused: 7 * DAY,
            every: DAY,
            max_bytes: 256 * 1024 * 1024,
        }
    }
}

/// What an eviction pass did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Eviction {
    /// The last completed pass is younger than [`Policy::every`].
    NotDue,
    /// Another process is storing, stamping or evicting; try another time.
    Busy,
    /// Cancelled midway; the next preparation runs a pass again.
    Cancelled,
    Done {
        /// Entries removed (artifact and `.sum`).
        entries: usize,
        /// Temporary files and `.sum` files without an artifact removed.
        leftovers: usize,
        /// Emptied directories of other engines removed.
        directories: usize,
        /// The retained cache still exceeds the budget, or its size is unknown.
        over_budget: bool,
    },
}

impl ArtifactCache {
    /// Run an eviction pass when one is due at `now`: remove entries unused
    /// for longer than `policy` allows, crash leftovers, and emptied
    /// directories of other engines. Then remove least recently stamped
    /// entries until the budget fits, keeping those used in the last day.
    /// Only names the cache writes are touched. `cancelled` is checked
    /// between files and removals.
    ///
    /// Does file I/O on the whole cache; the viewer runs it at the end of
    /// its low-priority preparation job.
    pub fn evict(
        &self,
        policy: &Policy,
        now: SystemTime,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Eviction, String> {
        self.evict_with(policy, now, cancelled, &|| {})
    }

    /// [`Self::evict`], running `before_lock` between the first due check
    /// and taking the lock, so a test can finish another pass there.
    fn evict_with(
        &self,
        policy: &Policy,
        now: SystemTime,
        cancelled: &dyn Fn() -> bool,
        before_lock: &dyn Fn(),
    ) -> Result<Eviction, String> {
        // A cheap check first, so a pass that is not due takes no lock.
        if !self.due(policy, now) {
            return Ok(Eviction::NotDue);
        }
        before_lock();
        let lock = match self.open_lock() {
            Ok(lock) => lock,
            // Nothing stored yet.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Eviction::NotDue),
            Err(e) => return Err(format!("{}: {e}", self.root.display())),
        };
        if lock.try_lock().is_err() {
            return Ok(Eviction::Busy);
        }
        // Again under the lock: another process may have completed a pass
        // since the first check.
        if !self.due(policy, now) {
            return Ok(Eviction::NotDue);
        }
        let marker = self.root.join(MARKER);
        let listing =
            fs::read_dir(&self.root).map_err(|e| format!("{}: {e}", self.root.display()))?;
        let current: HashSet<String> = Settings::ALL
            .iter()
            .map(|settings| Self::engine_dir_name(*settings))
            .collect();
        let mut done = (0, 0, 0);
        let mut retained = Vec::new();
        let mut other_dirs = Vec::new();
        let mut size_unknown = false;
        for item in listing {
            if cancelled() {
                return Ok(Eviction::Cancelled);
            }
            let Ok(item) = item else {
                size_unknown = true;
                continue;
            };
            match item.file_type() {
                Ok(kind) if kind.is_dir() => {}
                Ok(_) => continue,
                Err(_) => {
                    size_unknown = true;
                    continue;
                }
            }
            let ours = item
                .file_name()
                .to_str()
                .is_some_and(|n| current.contains(n));
            let limit = if ours {
                policy.unused
            } else {
                policy.other_engine_unused
            };
            let Some((entries, leftovers)) = sweep(
                &item.path(),
                limit,
                now,
                cancelled,
                &mut retained,
                &mut size_unknown,
            ) else {
                return Ok(Eviction::Cancelled);
            };
            done.0 += entries;
            done.1 += leftovers;
            if !ours {
                other_dirs.push(item.path());
            }
        }
        let mut total = retained
            .iter()
            .fold(0u64, |total, entry| total.saturating_add(entry.size));
        retained.sort_unstable_by(|a, b| {
            a.used
                .cmp(&b.used)
                .then_with(|| a.artifact.cmp(&b.artifact))
        });
        for entry in retained {
            if cancelled() {
                return Ok(Eviction::Cancelled);
            }
            if total <= policy.max_bytes {
                break;
            }
            if entry
                .used
                .is_some_and(|used| now.duration_since(used).unwrap_or_default() >= DAY)
            {
                if let Some(sum_removed) = remove_entry(&entry.artifact, &entry.sum) {
                    total = total.saturating_sub(entry.artifact_size);
                    if sum_removed {
                        total = total.saturating_sub(entry.sum_size);
                    }
                    done.0 += 1;
                }
            }
        }
        for dir in other_dirs {
            if cancelled() {
                return Ok(Eviction::Cancelled);
            }
            // Fails unless empty: only an emptied directory goes.
            if fs::remove_dir(dir).is_ok() {
                done.2 += 1;
            }
        }
        // Completed: the marker records it. Written under the lock.
        File::create(&marker)
            .and_then(|file| file.set_modified(now))
            .map_err(|e| format!("{}: {e}", marker.display()))?;
        drop(lock);
        Ok(Eviction::Done {
            entries: done.0,
            leftovers: done.1,
            directories: done.2,
            over_budget: size_unknown || total > policy.max_bytes,
        })
    }

    /// Whether the last completed pass, recorded by the marker's mtime, is
    /// at least [`Policy::every`] before `now` (or there was none).
    fn due(&self, policy: &Policy, now: SystemTime) -> bool {
        let last = fs::metadata(self.root.join(MARKER)).and_then(|m| m.modified());
        !last.is_ok_and(|last| now.duration_since(last).unwrap_or_default() < policy.every)
    }
}

struct Retained {
    artifact: PathBuf,
    sum: PathBuf,
    used: Option<SystemTime>,
    artifact_size: u64,
    sum_size: u64,
    size: u64,
}

/// Sweep one engine directory; `None` when cancelled.
fn sweep(
    dir: &Path,
    limit: Duration,
    now: SystemTime,
    cancelled: &dyn Fn() -> bool,
    retained: &mut Vec<Retained>,
    size_unknown: &mut bool,
) -> Option<(usize, usize)> {
    let (mut entries, mut leftovers) = (0, 0);
    let Ok(listing) = fs::read_dir(dir) else {
        *size_unknown = true;
        return Some((0, 0));
    };
    for item in listing {
        if cancelled() {
            return None;
        }
        let Ok(item) = item else {
            *size_unknown = true;
            continue;
        };
        match item.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                *size_unknown = true;
                continue;
            }
        }
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let path = item.path();
        if let Some(hash) = content_of(name, ARTIFACT_SUFFIX) {
            let metadata = item.metadata();
            let used = metadata
                .as_ref()
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            let unused = used.map(|used| now.duration_since(used).unwrap_or_default());
            let sum = Entry::in_dir(dir, hash).sum;
            let removed = unused
                .filter(|unused| *unused >= limit)
                .and_then(|_| remove_entry(&path, &sum));
            if let Some(sum_removed) = removed {
                *size_unknown |= !sum_removed;
                entries += 1;
            } else {
                let artifact_size = metadata.map(|metadata| metadata.len()).unwrap_or_else(|_| {
                    *size_unknown = true;
                    0
                });
                let sum_size = match fs::symlink_metadata(&sum) {
                    Ok(metadata) => metadata.len(),
                    Err(error) if error.kind() == ErrorKind::NotFound => 0,
                    Err(_) => {
                        *size_unknown = true;
                        0
                    }
                };
                retained.push(Retained {
                    artifact: path,
                    sum,
                    used,
                    artifact_size,
                    sum_size,
                    size: artifact_size.saturating_add(sum_size),
                });
            }
        } else if let Some(hash) = content_of(name, SUM_SUFFIX) {
            let orphan = fs::symlink_metadata(Entry::in_dir(dir, hash).artifact)
                .is_err_and(|e| e.kind() == ErrorKind::NotFound);
            if orphan {
                match fs::remove_file(&path) {
                    Ok(()) => leftovers += 1,
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(_) => *size_unknown = true,
                }
            }
        } else if name.starts_with('.') && name.ends_with(pere_text::fs::TEMPORARY_SUFFIX) {
            // A store's temporary file: with no store running, a crash's.
            if fs::remove_file(&path).is_ok() {
                leftovers += 1;
            } else {
                *size_unknown = true;
            }
        }
    }
    Some((entries, leftovers))
}

/// Remove one artifact and its checksum under the exclusive cache lock.
/// The result records whether the checksum is absent after removal.
fn remove_entry(artifact: &Path, sum: &Path) -> Option<bool> {
    fs::remove_file(artifact).ok()?;
    Some(match fs::remove_file(sum) {
        Ok(()) => true,
        Err(error) => error.kind() == ErrorKind::NotFound,
    })
}

/// The content hash a cache file name `name` carries before `suffix`.
fn content_of<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    name.strip_suffix(suffix)
        .filter(|hash| valid_content_hash(hash))
}

#[cfg(test)]
mod tests;
