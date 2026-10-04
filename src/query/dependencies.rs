//! Dependency checks and fresh evaluation, always under a worker permit.
use super::*;
use std::time::SystemTime;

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
    let mut command = crate::paths::file_listing_command(root, false);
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
            crate::input_safety::external_message(&output.stderr)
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
