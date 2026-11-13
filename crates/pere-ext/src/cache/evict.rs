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
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{
    valid_content_hash, ArtifactCache, Entry, ARTIFACT_SUFFIX, SUM_SUFFIX, TEMPORARY_SUFFIX,
};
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
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            unused: 30 * DAY,
            other_engine_unused: 7 * DAY,
            every: DAY,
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
    },
}

impl ArtifactCache {
    /// Run an eviction pass when one is due at `now`: remove entries unused
    /// for longer than `policy` allows, crash leftovers, and emptied
    /// directories of other engines. Only names the cache writes are
    /// touched. `cancelled` is checked before each file.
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
        for item in listing.flatten() {
            if !item.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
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
            let Some((entries, leftovers)) = sweep(&item.path(), limit, now, cancelled) else {
                return Ok(Eviction::Cancelled);
            };
            done.0 += entries;
            done.1 += leftovers;
            // Fails unless empty: only an emptied directory goes.
            if !ours && fs::remove_dir(item.path()).is_ok() {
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
        })
    }

    /// Whether the last completed pass, recorded by the marker's mtime, is
    /// at least [`Policy::every`] before `now` (or there was none).
    fn due(&self, policy: &Policy, now: SystemTime) -> bool {
        let last = fs::metadata(self.root.join(MARKER)).and_then(|m| m.modified());
        !last.is_ok_and(|last| now.duration_since(last).unwrap_or_default() < policy.every)
    }
}

/// Sweep one engine directory; `None` when cancelled.
fn sweep(
    dir: &Path,
    limit: Duration,
    now: SystemTime,
    cancelled: &dyn Fn() -> bool,
) -> Option<(usize, usize)> {
    let (mut entries, mut leftovers) = (0, 0);
    let Ok(listing) = fs::read_dir(dir) else {
        return Some((0, 0));
    };
    for item in listing.flatten() {
        if cancelled() {
            return None;
        }
        if !item.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let path = item.path();
        if let Some(hash) = content_of(name, ARTIFACT_SUFFIX) {
            let unused = item
                .metadata()
                .and_then(|m| m.modified())
                .map(|used| now.duration_since(used).unwrap_or_default());
            if unused.is_ok_and(|unused| unused >= limit) && fs::remove_file(&path).is_ok() {
                // Its pair goes with it; no store can run meanwhile.
                let _ = fs::remove_file(Entry::in_dir(dir, hash).sum);
                entries += 1;
            }
        } else if let Some(hash) = content_of(name, SUM_SUFFIX) {
            let orphan = fs::symlink_metadata(Entry::in_dir(dir, hash).artifact)
                .is_err_and(|e| e.kind() == ErrorKind::NotFound);
            if orphan && fs::remove_file(&path).is_ok() {
                leftovers += 1;
            }
        } else if name.starts_with('.')
            && name.ends_with(TEMPORARY_SUFFIX)
            && fs::remove_file(&path).is_ok()
        {
            // A store's temporary file: with no store running, a crash's.
            leftovers += 1;
        }
    }
    Some((entries, leftovers))
}

/// The content hash a cache file name `name` carries before `suffix`.
fn content_of<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    name.strip_suffix(suffix)
        .filter(|hash| valid_content_hash(hash))
}

#[cfg(test)]
mod tests;
