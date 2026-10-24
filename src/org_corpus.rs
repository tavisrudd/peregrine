//! Shared inventory policy for live test corpora and retained snapshots.

use std::path::{Path, PathBuf};

/// Every Org file below the root, including untracked notes, with the same
/// hidden-directory and build-output exclusions in both corpus modes.
pub(crate) fn files(root: &Path) -> Vec<PathBuf> {
    fn collect(directory: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_dir() {
                if !name.starts_with('.') && name != "target" {
                    collect(&path, found);
                }
            } else if path.extension().is_some_and(|extension| extension == "org") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    collect(root, &mut found);
    found.sort();
    found
}
