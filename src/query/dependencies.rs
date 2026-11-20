//! Dependency checks and fresh evaluation, always under a worker permit.
use super::{MAX_BYTES, MAX_FILES, QueryIndex};
use crate::worker::WorkerPermit;
use std::time::{Duration, SystemTime};
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    readonly: bool,
    #[cfg(unix)]
    unix: (u64, i64, i64, u32),
}
pub(super) fn stamp(permit: &WorkerPermit, path: &Path) -> Result<Stamp, String> {
    permit.check()?;
    let metadata = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Ok(Stamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        readonly: metadata.permissions().readonly(),
        #[cfg(unix)]
        unix: (
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
            metadata.mode(),
        ),
    })
}
pub(super) fn scan(permit: &WorkerPermit, root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut command = crate::paths::file_listing_command(root, false, true);
    let mut bytes = Vec::new();
    let mut file_count = 0;
    let output = permit
        .run_streaming(&mut command, Duration::from_secs(5), |chunk| {
            file_count += chunk.iter().filter(|b| **b == 0).count();
            bytes.extend_from_slice(chunk);
            bytes.len() < MAX_BYTES && file_count <= MAX_FILES
        })
        .map_err(|e| e.to_string())?;
    if !output.success() && output.code() != Some(1) {
        return Err(format!(
            "scope scan failed: {}",
            pere_text::external_message(&output.stderr)
        ));
    }
    #[cfg(unix)]
    let paths = {
        use std::os::unix::ffi::OsStrExt;
        bytes
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| root.join(std::ffi::OsStr::from_bytes(p)))
            .collect::<Vec<_>>()
    };
    #[cfg(not(unix))]
    let paths = String::from_utf8(bytes)
        .map_err(|e| e.to_string())?
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(|p| root.join(p))
        .collect::<Vec<_>>();
    Ok(paths)
}

pub(super) fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    // Sort only the dependency listing. Indexing retains discovery order so
    // canonical-path caches keep the same insertion costs as ordinary loads.
    paths.sort_unstable_by(|left, right| left.as_os_str().cmp(right.as_os_str()));
    paths
}

/// Persistent dependency facts use packed paths. Dropping a published cache
/// frees a fixed set of contiguous allocations, not one object per record/path.
#[derive(Default)]
pub(super) struct Fingerprint {
    paths: Vec<u8>,
    inputs: Vec<(Range<usize>, Option<Stamp>)>,
    scopes: Vec<(Range<usize>, Range<usize>)>,
    members: Vec<Range<usize>>,
}
fn path_bytes(path: &Path) -> Result<&[u8], String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(path.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        path.to_str()
            .map(str::as_bytes)
            .ok_or_else(|| "Query dependency path is not UTF-8".into())
    }
}
impl Fingerprint {
    fn push(&mut self, path: &Path, permit: &WorkerPermit) -> Result<Range<usize>, String> {
        let bytes = path_bytes(path)?;
        let start = self.paths.len();
        if start.saturating_add(bytes.len()) > MAX_BYTES {
            return Err("query dependency path budget exceeded".into());
        }
        for chunk in bytes.chunks(65536) {
            permit.check()?;
            self.paths.extend_from_slice(chunk);
        }
        Ok(start..self.paths.len())
    }
    pub(super) fn from_index(index: QueryIndex, permit: &WorkerPermit) -> Result<Self, String> {
        let mut value = Self::default();
        for (path, stamp) in index.inputs {
            permit.check()?;
            let range = value.push(&path, permit)?;
            value.inputs.push((range, stamp));
        }
        for (root, members) in index.scopes {
            permit.check()?;
            let root = value.push(&root, permit)?;
            let start = value.members.len();
            for member in members {
                permit.check()?;
                let range = value.push(&member, permit)?;
                value.members.push(range);
            }
            value.scopes.push((root, start..value.members.len()));
        }
        // Remaining transient records and source snapshots retire on this worker.
        Ok(value)
    }
    fn path(&self, range: Range<usize>) -> &Path {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(&self.paths[range]))
        }
        #[cfg(not(unix))]
        {
            Path::new(std::str::from_utf8(&self.paths[range]).expect("validated dependency path"))
        }
    }
    pub(super) fn changed(&self, permit: &WorkerPermit) -> Result<bool, String> {
        for (range, previous) in &self.inputs {
            permit.check()?;
            if stamp(permit, self.path(range.clone())).ok().as_ref() != previous.as_ref() {
                return Ok(true);
            }
        }
        for (root, members) in &self.scopes {
            permit.check()?;
            let current = sorted(scan(permit, self.path(root.clone()))?);
            if current.len() != members.len() {
                return Ok(true);
            }
            for (current, previous) in current.iter().zip(&self.members[members.clone()]) {
                permit.check()?;
                let bytes = path_bytes(current)?;
                let previous = &self.paths[previous.clone()];
                if bytes.len() != previous.len() {
                    return Ok(true);
                }
                for (left, right) in bytes.chunks(65536).zip(previous.chunks(65536)) {
                    permit.check()?;
                    if left != right {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}
