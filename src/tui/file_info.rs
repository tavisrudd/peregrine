//! Complete file facts. Filesystem and Git queries run behind a worker permit.

mod fetch;
mod model;
mod view;
use model::FileFacts;
pub(in crate::tui) use view::InfoRenderCache;
use view::{InfoSkin, RenderWorkspace};

use super::async_open::WorkerJob;
use crate::paths::display_home_path;
use std::path::PathBuf;

pub(super) struct FileInfo {
    job: Option<WorkerJob<FileFacts>>,
    facts: Option<FileFacts>,
    error: Option<String>,
    path: String,
    skin: InfoSkin,
    render_cache: Option<InfoRenderCache>,
    render_workspace: RenderWorkspace,
    render_dirty: bool,
    render_epoch: u64,
}

impl FileInfo {
    pub(super) fn open(path: PathBuf, selected_id: Option<String>) -> Self {
        let label = display_home_path(&path);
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
            render_workspace: RenderWorkspace::default(),
            render_dirty: true,
            render_epoch: 0,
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

    pub(super) fn cycle_skin(&mut self) -> &'static str {
        self.skin = self.skin.next();
        self.render_dirty = true;
        self.skin.name()
    }
}
