//! Prepared entry labels, shared by every entry host. Only preparation probes paths.
use super::EntryRow;
use crate::entry_source::LabelCache;
use crate::worker::WorkerPermit;
use std::path::Path;

pub(super) struct EntryChrome {
    pub(super) root: String,
    pub(super) selection: Vec<String>,
}
impl EntryChrome {
    pub(super) fn seed(root: &Path) -> Self {
        Self {
            root: pere_text::sanitize_label_owned(crate::paths::display_home_path(root)),
            selection: Vec::new(),
        }
    }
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
                // Entry identity retains raw spelling, including missing-path aliases.
                .entry(path.as_os_str().to_owned())
                .or_insert_with(|| {
                    pere_text::sanitize_label_owned(crate::paths::display_path(path))
                })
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
