//! File-system rules shared by the viewer and its leaf crates.
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Ending of the dot-prefixed temporary files [`write_atomic`] makes.
pub const TEMPORARY_SUFFIX: &str = ".tmp";
static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// Replaces `path` with `bytes` through a uniquely named temporary file
/// (process id plus counter) renamed into place, so readers and concurrent
/// writers only ever see one complete payload.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let temporary = path.with_file_name(format!(
        ".{}.{}.{}{TEMPORARY_SUFFIX}",
        name.to_string_lossy(),
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::File::create_new(&temporary)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&temporary, path))
        .inspect_err(|_| drop(std::fs::remove_file(&temporary)))
}

/// `xdg` when non-empty, else `home/home_relative`, from startup captures.
pub fn xdg_dir(xdg: Option<&OsStr>, home: Option<&Path>, home_relative: &str) -> Option<PathBuf> {
    let xdg = xdg.filter(|value| !value.is_empty());
    xdg.map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(home_relative)))
}

#[cfg(test)]
mod tests;
