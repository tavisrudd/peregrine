//! The session-wide buffer list `x b` (`core/consult-buffers`) switches among.
//!
//! Buffers belong to the session, not to a window: every live window's
//! buffers are listed, whichever window asks. Windows keep only their own
//! recency order and point. The list is a read-only snapshot over the buffer
//! registry's identities; nothing here reconstructs a buffer, and nothing
//! here touches the filesystem on the UI thread: an unloaded file that is
//! gone drops out when a worker check says so.
use super::*;
use crate::tui::buffer_store::LiveBuffer;
use crate::tui::window::WindowRef;
use std::collections::HashSet;

#[cfg(test)]
pub(in crate::tui) use tests::finish_existence_check;
#[cfg(test)]
pub(super) use tests::kill_fixture;

/// A borrowed buffer key: the resource's path and revision.
type KeyRef<'a> = (&'a Path, Option<&'a str>);

fn key_ref(mark: &FileMark) -> KeyRef<'_> {
    (&mark.path, mark.revision.as_deref())
}

fn resource_ref(key: &ResourceKey) -> KeyRef<'_> {
    (&key.0, key.1.as_deref())
}

/// The order `x b` lists buffers in: the invoking window's own recency,
/// then each other live window's buffers in frame tree order (its shown
/// buffer, then its recency), then the remaining registry buffers in stable
/// identity order. A buffer appears once, at its first place.
///
/// The coordinator chose this order on the user's go (C387); it is the one
/// place to change it. The alternative on record is Emacs's `buffer-list`
/// and `other-buffer` order: one session-wide most-recently-used list, the
/// current buffer last, and buffers no window shows before ones shown
/// elsewhere.
fn buffer_list_order<'a>(
    invoking: impl IntoIterator<Item = KeyRef<'a>>,
    peers: impl IntoIterator<Item = KeyRef<'a>>,
    registry: impl IntoIterator<Item = KeyRef<'a>>,
    capacity: usize,
) -> Vec<KeyRef<'a>> {
    let mut seen = HashSet::with_capacity(capacity);
    let mut order = Vec::with_capacity(capacity);
    for key in invoking.into_iter().chain(peers).chain(registry) {
        if seen.insert(key) {
            order.push(key);
        }
    }
    order
}

/// Where a listed buffer's text comes from, read from its registered
/// interpretation when it is loaded and from the mode loader otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum BufferOrigin {
    /// A file on disk, or a revision of one.
    File,
    /// The session makes its text, such as `*log*` or `*interaction-stats*`;
    /// showing it again generates the text afresh.
    Generated,
    /// A special buffer that is not generated, such as a frozen inspection;
    /// it is listed only while loaded.
    Special,
    /// A frontend controller resource, such as `cards:C354`.
    Resource,
    /// Standard input.
    Stdin,
}

/// One buffer `x b` can switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui) struct BufferEntry {
    pub(in crate::tui) key: BufferKey,
    /// The live registry identity; `None` when the buffer was unloaded to
    /// bound memory and switching to it reads its file again.
    pub(in crate::tui) id: Option<BufferId>,
    pub(in crate::tui) origin: BufferOrigin,
    /// The first window in frame tree order that shows it.
    pub(in crate::tui) shown_in: Option<WindowRef>,
}

/// The session's last known existence of files no buffer holds: the paths
/// the last check found gone, and the check under way. The buffer list
/// (`x b`) leaves out unloaded files and the project file picker
/// (`M-x find-project-file`) its recent files that are known gone. Both build from this last known
/// state, so building never touches the filesystem; the check runs on a
/// worker with the file monitor's disk probe.
#[derive(Default)]
pub(in crate::tui) struct UnloadedFiles {
    absent: HashSet<PathBuf>,
    check: Option<WorkerJob<HashSet<PathBuf>>>,
}

/// The buffers `x b` lists, in [`buffer_list_order`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) struct SessionBuffers {
    pub(in crate::tui) entries: Vec<BufferEntry>,
}

impl SessionBuffers {
    /// The listed paths, which the buffer picker matches and previews.
    pub(in crate::tui) fn paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|entry| entry.key.0.clone())
            .collect()
    }
}

fn origin_of(mode: &'static MajorMode, path: &Path) -> BufferOrigin {
    if crate::frontend::is_virtual(path) {
        BufferOrigin::Resource
    } else if crate::paths::is_stdin_buffer(path) {
        BufferOrigin::Stdin
    } else if mode.is_generated() {
        BufferOrigin::Generated
    } else if mode.is_special() {
        BufferOrigin::Special
    } else {
        BufferOrigin::File
    }
}

/// A temporary buffer, such as the directory launcher or a listing that
/// closes when left, is never a switch target.
fn temporary(mode: &'static MajorMode) -> bool {
    mode.is_transient() || mode.closes_on_departure()
}

/// Whether a buffer at `path` would visit a file on disk, judged by its
/// name alone: not a generated, special, temporary, controller or stdin
/// buffer. Whether that file is there is [`Navigation::known_absent`]'s
/// question.
pub(in crate::tui) fn visits_a_file(catalog: &pere_core::mode::Catalog, path: &Path) -> bool {
    let mode = catalog.mode_for(path);
    !temporary(mode) && origin_of(mode, path) == BufferOrigin::File
}

impl Navigation {
    /// The session's buffer list as the selected window sees it.
    /// `tree_order` is the frame's live windows in frame tree order,
    /// including windows a narrow terminal does not show; the selected
    /// window may be among them.
    pub(in crate::tui) fn buffer_list(
        &self,
        tree_order: impl IntoIterator<Item = WindowRef>,
    ) -> SessionBuffers {
        let live: Vec<LiveBuffer<'_>> = self.store.live_buffers().collect();
        // Spellings of one file name one live buffer: a window's or buried
        // entry's visit reaches it too, so it is listed once.
        let find = |key: KeyRef<'_>| {
            live.iter()
                .find(|buffer| resource_ref(buffer.key) == key)
                .or_else(|| {
                    let id = self.visit_owner(key.0, key.1)?;
                    live.iter().find(|buffer| buffer.id == id)
                })
        };
        let shown_by = |reference: WindowRef| -> Option<KeyRef<'_>> {
            let state = if reference == self.selected {
                &self.primary
            } else {
                let window = self.attached_windows.get(&reference)?;
                if !self.store.window_applicable(&window.attachment) {
                    return None;
                }
                &window.state
            };
            state.selected_id?;
            Some((&state.current_path, state.current_revision.as_deref()))
        };
        let peers: Vec<(WindowRef, &WindowState)> = tree_order
            .into_iter()
            .filter(|reference| *reference != self.selected)
            .filter_map(|reference| {
                let window = self.attached_windows.get(&reference)?;
                Some((reference, &window.state))
            })
            .collect();
        let capacity = self.window_buffers.iter().len()
            + peers
                .iter()
                .map(|(_, state)| state.window_buffers.iter().len() + 1)
                .sum::<usize>()
            + live.len();
        let peer_keys = peers.iter().flat_map(|(reference, state)| {
            shown_by(*reference)
                .into_iter()
                .chain(state.window_buffers.iter().map(key_ref))
        });
        let order = buffer_list_order(
            self.window_buffers.iter().map(key_ref),
            peer_keys,
            live.iter().map(|buffer| resource_ref(buffer.key)),
            capacity,
        );
        let mut listed = Vec::with_capacity(live.len());
        let entries = order
            .into_iter()
            .filter_map(|key| {
                let loaded = find(key);
                if let Some(buffer) = loaded {
                    if listed.contains(&buffer.id) {
                        return None;
                    }
                    listed.push(buffer.id);
                }
                let mode = loaded.map_or_else(
                    || self.registry.modes.mode_for(key.0),
                    |buffer| buffer.interpretation,
                );
                if temporary(mode) || key.0 == Path::new("*frontend*") {
                    return None;
                }
                let origin = origin_of(mode, key.0);
                // An unloaded buffer is listed only when switching to it can
                // make it again: its file is not known to be gone, or the
                // session generates its text. Whether the file is gone is the
                // last worker check's answer; building never stats it.
                if loaded.is_none()
                    && match origin {
                        BufferOrigin::File => {
                            key.1.is_none() && self.unloaded_files.absent.contains(key.0)
                        }
                        BufferOrigin::Special => true,
                        _ => false,
                    }
                {
                    return None;
                }
                let shown_in = std::iter::once(self.selected)
                    .chain(peers.iter().map(|(reference, _)| *reference))
                    .find(|reference| {
                        shown_by(*reference).is_some_and(|shown| {
                            shown == key
                                || loaded.is_some_and(|buffer| {
                                    self.visit_owner(shown.0, shown.1) == Some(buffer.id)
                                })
                        })
                    });
                Some(BufferEntry {
                    key: (key.0.to_owned(), key.1.map(str::to_owned)),
                    id: loaded.map(|buffer| buffer.id),
                    origin,
                    shown_in,
                })
            })
            .collect();
        SessionBuffers { entries }
    }

    /// Check on a worker whether the unloaded files `list` names are on
    /// disk; see [`Self::check_files`].
    pub(in crate::tui) fn check_unloaded_files(&mut self, list: &SessionBuffers) {
        let unloaded = list.entries.iter().filter(|entry| {
            entry.id.is_none() && entry.origin == BufferOrigin::File && entry.key.1.is_none()
        });
        self.check_files(unloaded.map(|entry| entry.key.0.clone()));
    }

    /// Check on a worker whether `paths`, and the files an earlier check
    /// found gone, are on disk. Lists show them as last known meanwhile;
    /// [`Self::poll_unloaded_files`] takes the answer. A new check replaces
    /// (and cancels) one still running; since every check covers the files
    /// known gone, the answer replaces the last one whole.
    pub(in crate::tui) fn check_files(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .chain(self.unloaded_files.absent.iter().cloned())
            .collect();
        self.unloaded_files.check = (!paths.is_empty()).then(|| {
            WorkerJob::spawn_waking("File existence check", move |permit| {
                let mut absent = HashSet::new();
                for path in paths {
                    permit.check()?;
                    if !matches!(
                        crate::tui::file_monitor::disk_state(&path),
                        crate::resource::DiskState::Present(_)
                    ) {
                        absent.insert(path);
                    }
                }
                Ok(absent)
            })
        });
        if self.unloaded_files.check.is_none() {
            self.unloaded_files.absent.clear();
        }
    }

    /// The files the last check found gone; building a list never stats.
    pub(in crate::tui) fn known_absent(&self) -> &HashSet<PathBuf> {
        &self.unloaded_files.absent
    }

    /// Take a finished [`Self::check_files`] answer. True when it
    /// changed which files are known gone, so an open buffer list or
    /// project file picker drops them.
    pub(in crate::tui) fn poll_unloaded_files(&mut self) -> bool {
        let Some(result) = self.unloaded_files.check.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        self.unloaded_files.check = None;
        // A failed check leaves the last known state.
        let Ok(absent) = result else {
            return false;
        };
        let changed = absent != self.unloaded_files.absent;
        self.unloaded_files.absent = absent;
        changed
    }

    /// Forget a killed buffer from every window's buffer order, so no
    /// window lists or steps to it again.
    pub(super) fn forget_in_every_window(&mut self, key: &BufferKey) {
        self.window_buffers.forget(key);
        for window in self.attached_windows.values_mut() {
            window.state.window_buffers.forget(key);
        }
    }
}

#[cfg(test)]
mod tests;
