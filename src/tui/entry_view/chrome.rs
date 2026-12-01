//! Prepared entry labels, shared by every entry host. Only workers probe paths.
use crate::entry_source::LabelCache;
use crate::paths::{display_home_path, display_path};
use crate::worker::WorkerPermit;
use std::path::{Path, PathBuf};

pub(super) struct EntryChrome {
    pub(super) root: String,
    pub(super) initial: Option<(PathBuf, bool, String)>,
}
impl EntryChrome {
    pub(super) fn seed(root: &Path) -> Self {
        Self {
            root: pere_text::sanitize_label_owned(display_home_path(root)),
            initial: None,
        }
    }
    pub(super) fn prepare(
        root: &Path,
        selected: Option<(&Path, bool)>,
        cache: &LabelCache,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let root = label(root, cache, permit)?;
        let initial = selected
            .map(|(path, directory)| {
                label(path, cache, permit).map(|label| (path.to_owned(), directory, label))
            })
            .transpose()?;
        Ok(Self { root, initial })
    }
}

/// Resolve one raw path spelling on a worker, sharing the snapshot's cache.
pub(super) fn label(
    path: &Path,
    cache: &LabelCache,
    permit: &WorkerPermit,
) -> Result<String, String> {
    permit.check()?;
    let mut labels = cache.0.lock().map_err(|_| "Entry labels unavailable")?;
    Ok(labels
        .entry(path.as_os_str().to_owned())
        .or_insert_with(|| pere_text::sanitize_label_owned(display_path(path)))
        .clone())
}
