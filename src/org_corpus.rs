//! Shared inventory policy for live test corpora and retained snapshots.

use std::path::{Path, PathBuf};

/// Every Org file below the root, including untracked notes, with the same
/// hidden-directory and build-output exclusions in both corpus modes.
// The build script uses the directory inventory; runtime corpus tests need
// only files. This module is compiled separately in those two targets.
#[allow(dead_code)]
pub(crate) fn files(root: &Path) -> Vec<PathBuf> {
    inventory(root).0
}

/// Org files and the visited directories, under the same exclusion policy.
pub(crate) fn inventory(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    fn collect(directory: &Path, found: &mut Vec<PathBuf>, directories: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        directories.push(directory.to_path_buf());
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_dir() {
                if !name.starts_with('.') && name != "target" {
                    collect(&path, found, directories);
                }
            } else if path.extension().is_some_and(|extension| extension == "org") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    let mut directories = Vec::new();
    collect(root, &mut found, &mut directories);
    found.sort();
    directories.sort();
    (found, directories)
}

#[cfg(test)]
#[path = "org_corpus/tests.rs"]
mod tests;
