//! Prepared entry labels, shared by every entry host. Only preparation probes paths.
use super::EntryRow;
use crate::worker::WorkerPermit;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Snapshot-owned memoization; only preparation workers acquire this lock.
#[derive(Default)]
pub(super) struct LabelCache(Mutex<HashMap<PathBuf, String>>);

pub(super) struct EntryChrome {
    pub(super) root: String,
    pub(super) selection: Vec<String>,
}
impl EntryChrome {
    pub(super) fn prepare(
        root: &Path,
        rows: &[EntryRow],
        cache: &LabelCache,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        permit.check()?;
        let mut labels = cache.0.lock().map_err(|_| "Entry labels unavailable")?;
        let mut label = |path: &Path| {
            labels
                .entry(path.to_owned())
                .or_insert_with(|| crate::paths::display_path(path))
                .clone()
        };
        let root = label(root);
        let selection = rows
            .iter()
            .map(|row| {
                permit.check()?;
                Ok(row
                    .target
                    .as_ref()
                    .map_or_else(String::new, |(path, _)| label(path)))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { root, selection })
    }
}
