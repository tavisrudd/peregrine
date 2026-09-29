//! File paths shaped for display: project-relative or `~`-relative, with
//! terminal controls replaced.

use crate::input_safety;
use std::env;
use std::path::{Path, PathBuf};

pub(crate) fn display_path(path: &Path) -> String {
    let absolute = path.canonicalize().unwrap_or_else(|_| {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    });
    if let Some(root) = absolute.ancestors().find(|candidate| {
        candidate.join(".git").exists()
            || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
    }) {
        if let Ok(relative) = absolute.strip_prefix(root) {
            return input_safety::sanitize_label_owned(relative.display().to_string());
        }
    }
    display_home_path(&absolute)
}

/// Abbreviate only absolute paths. This is for display; keep the original
/// `Path` for loading, links, and history.
/// A path for display: relative to `$HOME` when below it, with terminal
/// controls in file names replaced (see `input_safety::sanitize_label`).
pub(crate) fn display_home_path(path: &Path) -> String {
    input_safety::sanitize_label_owned(home_relative_path(path))
}

fn home_relative_path(path: &Path) -> String {
    if path.is_absolute() {
        if let Some(home) = env::var_os("HOME") {
            if let Ok(relative) = path.strip_prefix(Path::new(&home)) {
                return if relative.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", relative.display())
                };
            }
        }
    }
    path.display().to_string()
}
