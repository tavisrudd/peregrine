//! Complete file facts. Filesystem and Git queries run behind a worker permit.

mod fetch;
mod model;
mod view;
use model::FileFacts;
use view::InfoRenderCache;
use view::InfoSkin;

use super::async_open::{WorkerJob, WorkerPermit};
use crate::paths::display_home_path;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::path::{Path, PathBuf};

/// Concise filesystem facts for a selected directory-tree entry.
pub(super) struct SelectionInfo {
    pub(super) details: String,
}

/// Reads metadata only, following symlinks to their target as full file info does.
/// No file contents or Git history are collected.
pub(super) fn selection_info(path: &Path, permit: &WorkerPermit) -> Result<SelectionInfo, String> {
    fetch::selection_info(path, permit)
}

/// What the event loop does after the panel handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The panel stays open.
    Keep,
    /// `s` switched the colour skin to this one; the panel stays open.
    Skin(&'static str),
    /// Esc, `q` or `C-g` closed the panel.
    Close,
}

pub(super) struct FileInfo {
    job: Option<WorkerJob<FileFacts>>,
    facts: Option<FileFacts>,
    error: Option<String>,
    path: String,
    skin: InfoSkin,
    /// Boxed: the retained canvas would make every overlay value large.
    render_cache: Option<Box<InfoRenderCache>>,
    render_dirty: bool,
}

impl FileInfo {
    /// The worker fetches filesystem metadata, never opaque provider metadata.
    pub(super) fn supported(resource: &crate::resource::ResourceData) -> bool {
        resource.authority.is_none()
            && (resource.backing_path.is_some() || resource.revision.is_some())
    }

    pub(super) fn open(path: PathBuf, selected_id: Option<String>) -> Self {
        let label = crate::paths::stdin_name(&path).unwrap_or_else(|| display_home_path(&path));
        let job = WorkerJob::spawn("File info", move |permit| {
            fetch::load(permit, &path, selected_id)
        });
        Self {
            job: Some(job),
            facts: None,
            error: None,
            path: label,
            skin: InfoSkin::Neutral,
            render_cache: None,
            render_dirty: true,
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        self.job = None;
        self.render_dirty = true;
        match result {
            Ok(facts) => self.facts = Some(facts),
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn waiting(&self) -> bool {
        self.job.is_some()
    }

    /// Handles one input while the panel is open; every input stays with
    /// the panel.
    pub(super) fn handle(&mut self, input: &Event) -> Action {
        match input {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && key.modifiers.is_empty()
                    && key.code == KeyCode::Char('s') =>
            {
                Action::Skin(self.cycle_skin())
            }
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && (key.code == KeyCode::Esc
                        || key.code == KeyCode::Char('q') && key.modifiers.is_empty()
                        || key.code == KeyCode::Char('g')
                            && key.modifiers.contains(KeyModifiers::CONTROL)) =>
            {
                Action::Close
            }
            _ => Action::Keep,
        }
    }

    pub(super) fn cycle_skin(&mut self) -> &'static str {
        self.skin = self.skin.next();
        self.render_dirty = true;
        self.skin.name()
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, FileInfo};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn handle_cycles_the_skin_and_closes_on_escape_q_and_c_g() {
        let mut info = FileInfo::open(std::env::temp_dir(), None);
        assert!(matches!(
            info.handle(&key(KeyCode::Char('s'), KeyModifiers::NONE)),
            Action::Skin(_)
        ));
        assert_eq!(
            info.handle(&key(KeyCode::Char('x'), KeyModifiers::NONE)),
            Action::Keep
        );
        for close in [
            key(KeyCode::Esc, KeyModifiers::NONE),
            key(KeyCode::Char('q'), KeyModifiers::NONE),
            key(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(info.handle(&close), Action::Close);
        }
    }
}
