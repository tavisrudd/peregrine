//! Project file completion with bounded preview work.

use super::async_open::{Ended, Latest, LatestWorker, WorkerJob, WorkerPermit};
use super::navigation::{BufferList, Navigation, PreviewedBuffer};
use super::{
    clip_ansi, faces, file_type_glyph, fixed_panel_rows, highlight_ranges, paint_search_prompt,
    paint_search_row, related_map, search_prompt, selection_counter, visible_width, App, FileLink,
    HeadingMatcher, PanelRows, SourceView, SEARCH_PROMPT_STYLE,
};
use super::{search_ui, source_view, ScreenSize, ViewCommand};
use crate::document::{project_root, OutlineDocument, ViewKind};
use crate::paths::display_home_path;
use crossterm::{
    cursor::MoveTo,
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    queue,
    style::Print,
};
use std::os::unix::ffi::OsStrExt;
use std::{
    collections::HashSet,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
};
use unicode_width::UnicodeWidthChar;

const PREVIEW_BYTES: usize = 64 * 1024;
/// The whole project scan, both `rg` runs together, stops at this deadline.
const SCAN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
const JUNK_DIRECTORIES: &[&str] = &[
    ".git",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    "venv",
    ".tox",
    "node_modules",
    "target",
    ".next",
];
const JUNK_EXTENSIONS: &[&str] = &[
    "pyc", "pyo", "elc", "class", "o", "a", "so", "dylib", "dll", "beam",
];
pub(super) const LOG_PATH: &str = "*log*.org";

/// Whether `path` names a generated or cache file. Callers pass the path
/// relative to the picker root, so a root inside a directory named like a
/// cache (such as `…/target/proj`) still lists its files.
fn known_junk(path: &Path) -> bool {
    path.components().any(|part| {
        JUNK_DIRECTORIES
            .iter()
            .any(|directory| part.as_os_str() == *directory)
    }) || path
        .extension()
        .is_some_and(|extension| JUNK_EXTENSIONS.iter().any(|junk| extension == *junk))
}

#[derive(Clone, Copy)]
enum PickerKind {
    ProjectFiles,
    MarkedBuffers,
}

pub(super) struct PickerOrigin {
    pub(super) app: App,
    pub(super) source_view: Option<SourceView>,
    pub(super) stage_rx: Option<mpsc::Receiver<App>>,
}

/// What the event loop does after the picker handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The picker stays open.
    Keep,
    /// The picker closed and the window shows what it showed before.
    Closed,
    /// Cancelled in the directory launcher at its start: quit the program.
    Quit,
    /// The selected file is open in the window. `new_root` is the file the
    /// directory launcher picked, which becomes the root that `q` returns to.
    Accepted { new_root: Option<PathBuf> },
}

pub(super) struct FilePicker {
    kind: PickerKind,
    root: PathBuf,
    original_path: PathBuf,
    candidates: Vec<PathBuf>,
    /// Display label of each candidate, computed once per candidate and root.
    labels: Vec<String>,
    matches: Vec<usize>,
    pub(super) selected: usize,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    scan_job: Option<WorkerJob<ScanResult>>,
    pub(super) origin: Option<PickerOrigin>,
    preview_path: Option<PathBuf>,
    preview_source: Option<OutlineDocument<'static>>,
    /// The preview is a buried buffer, shown as it was left; it goes back
    /// to the buffer list when the preview moves on.
    preview_buried: Option<PreviewedBuffer>,
    /// The one preview worker; started on the first preview.
    previewer: Option<LatestWorker<PreviewRequest, LoadedPreview>>,
    requested_path: Option<PathBuf>,
    pub(super) pending_accept: bool,
    pub(super) status: Option<String>,
    /// Why the last project scan may be incomplete. Kept apart from
    /// `status`, which previews replace, so it stays visible until the next
    /// scan.
    scan_notice: Option<String>,
}

struct PreviewRequest {
    path: PathBuf,
    messages: Option<String>,
    width: usize,
    height: usize,
}

struct LoadedPreview {
    path: PathBuf,
    app: App,
    source_view: Option<SourceView>,
    contents: Option<OutlineDocument<'static>>,
}

impl FilePicker {
    /// Handles one input while the picker is open: a directory command,
    /// query and selection edits, previews, and accepting or cancelling.
    /// Previews and an accepted file go through `nav`; the caller keeps the
    /// picker open on `Keep` and applies the other actions.
    pub(super) fn handle(
        &mut self,
        input: Event,
        command: Option<ViewCommand>,
        nav: &mut Navigation,
        messages: &mut MessageLog,
        screen: ScreenSize,
        launcher_path: Option<&Path>,
    ) -> Action {
        if let Some(command) = command {
            let changed = match command {
                ViewCommand::FindFileParentDirectory => self.parent_directory(),
                ViewCommand::FindFileChildDirectory => self.selected_child_directory(),
                ViewCommand::FindFileAnchorDirectory => self.selected_directory(),
                _ => false,
            };
            if changed {
                if let Err(error) = self.preview(
                    &mut nav.app,
                    &mut nav.source_view,
                    &mut nav.stage_rx,
                    messages,
                    &mut nav.buffers,
                ) {
                    self.status = Some(format!("Preview failed: {error}"));
                }
                self.adjust_viewport(&mut nav.app, &mut nav.source_view);
            }
            return Action::Keep;
        }
        let mut changed = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
                {
                    if launcher_path == Some(nav.current_path.as_path()) {
                        return Action::Quit;
                    }
                    self.restore(
                        &mut nav.app,
                        &mut nav.source_view,
                        &mut nav.stage_rx,
                        &mut nav.buffers,
                    );
                    return Action::Closed;
                }
                if key.code == KeyCode::Enter {
                    let selected = self.selected_path().map(Path::to_owned);
                    if let Some(path) = selected {
                        if let Err(error) = self.preview(
                            &mut nav.app,
                            &mut nav.source_view,
                            &mut nav.stage_rx,
                            messages,
                            &mut nav.buffers,
                        ) {
                            self.status = Some(format!("Preview failed: {error}"));
                            self.adjust_viewport(&mut nav.app, &mut nav.source_view);
                            return Action::Keep;
                        }
                        if !self.ready_for(&path) && path != nav.current_path {
                            self.pending_accept = true;
                            return Action::Keep;
                        }
                        if let Some(origin) = self.origin.take() {
                            let new_root = (launcher_path == Some(nav.current_path.as_path()))
                                .then(|| path.clone());
                            nav.accept_picked(
                                origin,
                                path,
                                self.take_preview_buried(),
                                self.take_preview_source(),
                                screen.width,
                                screen.height,
                            );
                            messages
                                .push(format!("Opened {}", display_home_path(&nav.current_path)));
                            return Action::Accepted { new_root };
                        }
                        self.restore(
                            &mut nav.app,
                            &mut nav.source_view,
                            &mut nav.stage_rx,
                            &mut nav.buffers,
                        );
                        return Action::Closed;
                    }
                    return Action::Keep;
                }
                if let Some(pages) = page_key_direction(key) {
                    let rows = self.visible_candidate_rows(screen.height).max(1);
                    self.step(pages * rows as isize, false);
                    changed = true;
                } else if let Some(direction) = search_ui::selection_key_direction(key) {
                    self.step(direction, search_ui::selection_key_wrap(key));
                    changed = true;
                } else if source_view::edit_query(&mut self.query, &mut self.input_cursor, key)
                    == source_view::QueryEdit::Changed
                {
                    self.refresh();
                    changed = true;
                }
            }
            Event::Mouse(mouse) => {
                let (body_start, viewport) = nav.source_view.as_ref().map_or_else(
                    || (super::HEADER_ROWS, nav.app.viewport_height()),
                    |view| {
                        let (_, _, start, viewport) = view.panel_geometry();
                        (start, viewport)
                    },
                );
                let panel = PanelRows::after_viewport(body_start, viewport, screen.height);
                if let Some(selected) = search_ui::mouse_selection(
                    mouse.kind,
                    mouse.row as usize,
                    self.candidate_row_start(panel.results),
                    self.visible_candidate_rows(screen.height),
                    self.match_count(),
                    self.selected,
                ) {
                    self.selected = selected;
                    changed = true;
                }
            }
            Event::Resize(width, height) => {
                if let Some(view) = &mut nav.source_view {
                    view.resize(width as usize, height as usize);
                } else {
                    nav.app.reflow(width as usize, height as usize);
                }
                changed = true;
            }
            _ => {}
        }
        if changed {
            if let Err(error) = self.preview(
                &mut nav.app,
                &mut nav.source_view,
                &mut nav.stage_rx,
                messages,
                &mut nav.buffers,
            ) {
                self.status = Some(format!("Preview failed: {error}"));
            }
            self.adjust_viewport(&mut nav.app, &mut nav.source_view);
        }
        Action::Keep
    }

    pub(super) fn new(current: &Path, recent: &[PathBuf]) -> Self {
        let project = project_root(current);
        let root = related_map(current, &super::link_repo_roots(current))
            .alt_root
            .or(project)
            .or_else(|| current.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        for path in std::iter::once(current).chain(recent.iter().map(PathBuf::as_path)) {
            if path.is_file()
                && path
                    .strip_prefix(&root)
                    .is_ok_and(|relative| !known_junk(relative))
                && seen.insert(path.to_owned())
            {
                candidates.push(path.to_owned());
            }
        }
        let matches = (0..candidates.len()).collect();
        let scan_root = root.clone();
        let scan_job =
            WorkerJob::spawn_with_deadline("Project scan", SCAN_DEADLINE, move |permit| {
                scan_project(permit, &scan_root)
            });
        let labels = candidates
            .iter()
            .map(|path| candidate_label(&root, path))
            .collect();
        Self {
            kind: PickerKind::ProjectFiles,
            root,
            original_path: current.to_owned(),
            labels,
            candidates,
            matches,
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            scan_job: Some(scan_job),
            origin: None,
            preview_path: None,
            preview_source: None,
            preview_buried: None,
            previewer: None,
            requested_path: None,
            pending_accept: false,
            status: None,
            scan_notice: None,
        }
    }

    pub(super) fn from_directory(directory: &Path) -> Self {
        Self::new(&directory.join("*files*.org"), &[])
    }

    pub(super) fn marked_buffers(current: &Path, marks: &[PathBuf]) -> Self {
        let root = project_root(current)
            .or_else(|| current.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        for path in marks {
            if path.is_file()
                && !known_junk(path.strip_prefix(&root).unwrap_or(path))
                && seen.insert(path.clone())
            {
                candidates.push(path.clone());
            }
        }
        let matches = (0..candidates.len()).collect();
        let labels = candidates
            .iter()
            .map(|path| candidate_label(&root, path))
            .collect();
        Self {
            kind: PickerKind::MarkedBuffers,
            root,
            original_path: current.to_owned(),
            labels,
            candidates,
            matches,
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            scan_job: None,
            origin: None,
            preview_path: None,
            preview_source: None,
            preview_buried: None,
            previewer: None,
            requested_path: None,
            pending_accept: false,
            status: None,
            scan_notice: None,
        }
    }

    pub(super) fn log(current: &Path) -> Self {
        let mut picker = Self::marked_buffers(current, &[]);
        picker.push_candidate(PathBuf::from(LOG_PATH));
        picker.matches.push(0);
        picker
    }

    /// Why the last scan may be incomplete, for the `*log*`.
    pub(super) fn scan_notice(&self) -> Option<&str> {
        self.scan_notice.as_deref()
    }

    /// The echo-area text: a preview problem first, then a scan notice.
    pub(super) fn echo(&self) -> Option<&str> {
        self.status.as_deref().or(self.scan_notice.as_deref())
    }

    pub(super) fn waiting(&self) -> bool {
        self.scan_job.is_some() || self.previewer.as_ref().is_some_and(LatestWorker::pending)
    }

    fn push_candidate(&mut self, path: PathBuf) {
        self.labels.push(candidate_label(&self.root, &path));
        self.candidates.push(path);
    }

    pub(super) fn is_project_files(&self) -> bool {
        matches!(self.kind, PickerKind::ProjectFiles)
    }

    /// Merges a finished project scan. Returns true when one landed; the
    /// caller then previews the selection, which the scan may have changed
    /// (in launcher mode it is the first selection there is).
    pub(super) fn poll_scan(&mut self) -> bool {
        let Some(job) = &self.scan_job else {
            return false;
        };
        let Some(result) = job.poll() else {
            return false;
        };
        self.scan_job = None;
        match result {
            Ok(ScanResult { files, notice }) => {
                let selected_path = self.selected_path().map(Path::to_owned);
                let mut seen: HashSet<_> = self.candidates.iter().cloned().collect();
                for path in files {
                    if seen.insert(path.clone()) {
                        self.push_candidate(path);
                    }
                }
                self.refilter(selected_path.as_deref());
                self.scan_notice = notice;
            }
            Err(error) => self.scan_notice = Some(error),
        }
        true
    }

    pub(super) fn panel_rows(&self, height: usize) -> usize {
        fixed_panel_rows(height, height / 2)
    }

    pub(super) fn visible_candidate_rows(&self, height: usize) -> usize {
        self.panel_rows(height)
    }

    pub(super) fn candidate_row_start(&self, results_row: usize) -> usize {
        results_row
    }

    pub(super) fn match_count(&self) -> usize {
        self.matches.len()
    }

    pub(super) fn selected_path(&self) -> Option<&Path> {
        self.matches
            .get(self.selected)
            .map(|index| self.candidates[*index].as_path())
    }

    pub(super) fn parent_directory(&mut self) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        let Some(parent) = self.root.parent().map(Path::to_owned) else {
            return false;
        };
        self.change_root(parent)
    }

    pub(super) fn selected_child_directory(&mut self) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        let Some(first) = self
            .selected_path()
            .and_then(|path| path.strip_prefix(&self.root).ok())
            .and_then(|relative| {
                let mut components = relative.components();
                let first = components.next()?;
                components.next().map(|_| first)
            })
        else {
            return false;
        };
        self.change_root(self.root.join(first))
    }

    pub(super) fn selected_directory(&mut self) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        let Some(directory) = self
            .selected_path()
            .and_then(Path::parent)
            .map(Path::to_owned)
        else {
            return false;
        };
        self.change_root(directory)
    }

    fn change_root(&mut self, root: PathBuf) -> bool {
        if root == self.root || root.as_os_str().is_empty() {
            return false;
        }
        let selected_path = self.selected_path().map(Path::to_owned);
        self.root = root;
        self.candidates.retain(|path| path.starts_with(&self.root));
        self.labels = self
            .candidates
            .iter()
            .map(|path| candidate_label(&self.root, path))
            .collect();
        self.query.clear();
        self.input_cursor = 0;
        self.status = None;
        self.scan_notice = None;
        self.pending_accept = false;
        self.refilter(selected_path.as_deref());
        let scan_root = self.root.clone();
        self.scan_job = Some(WorkerJob::spawn_with_deadline(
            "Project scan",
            SCAN_DEADLINE,
            move |permit| scan_project(permit, &scan_root),
        ));
        true
    }

    pub(super) fn ready_for(&self, path: &Path) -> bool {
        self.preview_path.as_deref() == Some(path)
    }

    /// After the user edits the query: re-filter from the top and drop the
    /// status and any deferred Enter, which belonged to the old query.
    pub(super) fn refresh(&mut self) {
        self.status = None;
        self.pending_accept = false;
        self.refilter(None);
    }

    /// Re-filters the candidates for the current query, keeping `keep`
    /// selected when it still matches. Unlike [`FilePicker::refresh`] it
    /// leaves the status and a deferred Enter alone, so background updates
    /// such as a finished scan cannot drop them.
    fn refilter(&mut self, keep: Option<&Path>) {
        let matcher = HeadingMatcher::new(&self.query);
        self.matches = self
            .labels
            .iter()
            .enumerate()
            .filter_map(|(index, label)| matcher.matches(label).then_some(index))
            .collect();
        self.selected = keep
            .and_then(|path| {
                self.matches
                    .iter()
                    .position(|index| self.candidates[*index] == path)
            })
            .unwrap_or(0);
    }

    pub(super) fn step(&mut self, direction: isize, wrap: bool) {
        self.status = None;
        self.pending_accept = false;
        if let Some(next) =
            super::search_ui::stepped_index(self.selected, self.matches.len(), direction, wrap)
        {
            self.selected = next;
        }
    }

    /// The prompt's scope: the root directory's name at phone width, a
    /// compacted path otherwise.
    fn scope_label(&self, width: usize) -> String {
        match (self.kind, width < 64) {
            (PickerKind::ProjectFiles, true) => {
                let name = self.root.file_name().unwrap_or_default().to_string_lossy();
                format!("Find file ({})", crate::input_safety::sanitize_label(&name))
            }
            (PickerKind::ProjectFiles, false) => format!(
                "Find file {}",
                compact_path_label(&display_home_path(&self.root), width / 3)
            ),
            (PickerKind::MarkedBuffers, _) => "Buffers".to_owned(),
        }
    }

    pub(super) fn adjust_viewport(&self, app: &mut App, source_view: &mut Option<SourceView>) {
        let rows = self.panel_rows(app.height);
        if let Some(view) = source_view {
            view.set_external_picker_rows(Some(rows));
        } else {
            app.picker_rows = Some(rows);
        }
    }

    pub(super) fn preview(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
        messages: &MessageLog,
        buffers: &mut BufferList,
    ) -> io::Result<()> {
        let Some(path) = self.selected_path().map(Path::to_owned) else {
            return Ok(());
        };
        if path == self.original_path {
            self.restore(app, source_view, stage_rx, buffers);
            return Ok(());
        }
        if self.preview_path.as_deref() == Some(&path) {
            // Back on the file an earlier load showed while a newer one was
            // pending (a held key shows each preview as it lands).
            if let Some(previewer) = &mut self.previewer {
                previewer.cancel();
            }
            self.requested_path = None;
            return Ok(());
        }
        if self.requested_path.as_deref() == Some(&path) {
            return Ok(());
        }
        self.pending_accept = false;
        let key = (path.clone(), None);
        if let Some(buffer) = buffers.take(&key) {
            // A buffer the window left shows as it was left, at once.
            if let Some(previewer) = &mut self.previewer {
                previewer.cancel();
            }
            self.requested_path = None;
            let (previewed, next_app, next_source, next_stage) =
                PreviewedBuffer::split(key, buffer);
            self.install_preview(
                app,
                source_view,
                stage_rx,
                buffers,
                (next_app, next_source, next_stage),
            );
            self.preview_buried = Some(previewed);
            self.preview_path = Some(path);
            self.preview_source = None;
            self.status = None;
            self.adjust_viewport(app, source_view);
            return Ok(());
        }
        let width = app.width;
        let height = app.height;
        // The log is copied only when it is the file being previewed.
        let messages = (path == Path::new(LOG_PATH)).then(|| messages.source());
        self.request_preview(PreviewRequest {
            path: path.clone(),
            messages,
            width,
            height,
        });
        self.requested_path = Some(path);
        self.status = None;
        self.adjust_viewport(app, source_view);
        Ok(())
    }

    fn request_preview(&mut self, request: PreviewRequest) {
        self.previewer
            .get_or_insert_with(|| {
                LatestWorker::spawn("File preview", |permit, request| {
                    let PreviewRequest {
                        path,
                        messages,
                        width,
                        height,
                    } = request;
                    load_preview(permit, path, messages, width, height)
                })
            })
            .request(request);
    }

    pub(super) fn poll_preview(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
        buffers: &mut BufferList,
    ) -> Option<bool> {
        let (result, current) = match self.previewer.as_mut()?.poll()? {
            Latest::Current(result) => (result, true),
            // A load the selection moved past while it ran: show it anyway,
            // so the preview follows a held key, and keep waiting for the
            // latest one.
            Latest::Stale(loaded) => (Ok(loaded), false),
        };
        let requested_path = if current {
            self.requested_path.take()
        } else {
            self.requested_path.clone()
        };
        let loaded = match result {
            Ok(loaded) if !current || self.selected_path() == Some(loaded.path.as_path()) => loaded,
            Ok(_) => return Some(false),
            Err(error) => {
                self.status = Some(format!(
                    "Preview failed for {}: {error}",
                    display_home_path(requested_path.as_deref().unwrap_or(Path::new("<unknown>")))
                ));
                self.pending_accept = false;
                self.adjust_viewport(app, source_view);
                return Some(false);
            }
        };
        if loaded.source_view.is_some()
            && (loaded.app.width != app.width || loaded.app.height != app.height)
        {
            if !current {
                return Some(false);
            }
            let path = loaded.path;
            self.request_preview(PreviewRequest {
                path: path.clone(),
                messages: None,
                width: app.width,
                height: app.height,
            });
            self.requested_path = Some(path);
            return Some(false);
        }
        let mut next_app = loaded.app;
        let mut next_source = loaded.source_view;
        if next_app.width != app.width || next_app.height != app.height {
            next_app.reflow(app.width, app.height);
            if let Some(view) = &mut next_source {
                view.resize(app.width, app.height);
            }
        }
        self.install_preview(
            app,
            source_view,
            stage_rx,
            buffers,
            (next_app, next_source, None),
        );
        self.preview_path = Some(loaded.path);
        self.preview_source = loaded.contents;
        self.status = None;
        self.adjust_viewport(app, source_view);
        Some(current && std::mem::take(&mut self.pending_accept))
    }

    /// Show `next` as the preview. The window's own view moves to `origin`
    /// the first time; a buried buffer shown before goes back to `buffers`.
    fn install_preview(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
        buffers: &mut BufferList,
        next: (App, Option<SourceView>, Option<mpsc::Receiver<App>>),
    ) {
        let (next_app, next_source, next_stage) = next;
        let shown_app = std::mem::replace(app, next_app);
        let shown_source = std::mem::replace(source_view, next_source);
        let shown_stage = std::mem::replace(stage_rx, next_stage);
        if self.origin.is_none() {
            self.origin = Some(PickerOrigin {
                app: shown_app,
                source_view: shown_source,
                stage_rx: shown_stage,
            });
        } else if let Some(previewed) = self.preview_buried.take() {
            let (key, buffer) = previewed.join(shown_app, shown_source, shown_stage);
            buffers.bury(key, buffer);
        }
    }

    pub(super) fn restore(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
        buffers: &mut BufferList,
    ) {
        if let Some(origin) = self.origin.take() {
            let shown_app = std::mem::replace(app, origin.app);
            let shown_source = std::mem::replace(source_view, origin.source_view);
            let shown_stage = std::mem::replace(stage_rx, origin.stage_rx);
            if let Some(previewed) = self.preview_buried.take() {
                let (key, buffer) = previewed.join(shown_app, shown_source, shown_stage);
                buffers.bury(key, buffer);
            }
        }
        self.preview_path = None;
        self.preview_source = None;
        if let Some(previewer) = &mut self.previewer {
            previewer.cancel();
        }
        self.requested_path = None;
        self.pending_accept = false;
        app.picker_rows = None;
        if let Some(view) = source_view {
            view.set_external_picker_rows(None);
        }
    }

    pub(super) fn take_preview_source(&mut self) -> Option<OutlineDocument<'static>> {
        self.preview_source.take()
    }

    pub(super) fn take_preview_buried(&mut self) -> Option<PreviewedBuffer> {
        self.preview_buried.take()
    }

    pub(super) fn draw(
        &self,
        output: &mut impl Write,
        app: &App,
        source_view: Option<&SourceView>,
    ) -> io::Result<()> {
        let (width, height, body_start, viewport) = source_view.map_or_else(
            || {
                (
                    app.width,
                    app.height,
                    super::HEADER_ROWS,
                    app.viewport_height(),
                )
            },
            SourceView::panel_geometry,
        );
        let rows = self.visible_candidate_rows(height);
        let panel = PanelRows::after_viewport(body_start, viewport, height);
        let scope = self.scope_label(width);
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  {scope}:\x1b[0m {}",
            selection_counter(
                self.selected,
                self.matches.len(),
                if self.is_project_files() {
                    self.candidates.len().max(99_999)
                } else {
                    self.candidates.len()
                }
            ),
            search_prompt(&self.query, self.query[..self.input_cursor].chars().count()),
        );
        queue!(
            output,
            MoveTo(0, panel.prompt as u16),
            Print(paint_search_prompt(&prompt, width))
        )?;
        let candidates_start = self.candidate_row_start(panel.results);
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = HeadingMatcher::new(&self.query);
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            let path = &self.candidates[index];
            let (glyph, icon_face) = file_type_glyph(path);
            let content_width = width.saturating_sub(3);
            let icon_width = visible_width(glyph) + 1;
            let show_icon = content_width > icon_width;
            let label = compact_path_label(
                &self.labels[index],
                content_width.saturating_sub(if show_icon { icon_width } else { 0 }),
            );
            let styled_label = color_directory_segments(&label);
            let highlighted = highlight_ranges(
                &styled_label,
                matcher.ranges(&label).unwrap_or_default(),
                first + display_row == self.selected,
            );
            let highlighted = if show_icon {
                format!("{}{glyph}\x1b[0m {highlighted}", icon_face.ansi)
            } else {
                highlighted
            };
            let row = paint_search_row(
                &highlighted,
                width.saturating_sub(1),
                first + display_row == self.selected,
            );
            queue!(
                output,
                MoveTo(0, (candidates_start + display_row) as u16),
                Print(clip_ansi(&row, width))
            )?;
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            queue!(
                output,
                MoveTo(0, (candidates_start + row) as u16),
                Print(paint_search_row("", width.saturating_sub(1), false))
            )?;
        }
        Ok(())
    }
}

fn candidate_label(root: &Path, path: &Path) -> String {
    if path == Path::new(LOG_PATH) {
        return "*log*".to_owned();
    }
    display_home_path(path.strip_prefix(root).unwrap_or(path))
}

fn compact_path_label(label: &str, width: usize) -> String {
    if visible_width(label) <= width {
        return label.to_owned();
    }
    let mut used = 1;
    let mut chars = Vec::new();
    for ch in label.chars().rev() {
        let size = ch.width().unwrap_or(0);
        if used + size > width {
            break;
        }
        chars.push(ch);
        used += size;
    }
    let tail: String = chars.into_iter().rev().collect();
    format!("…{tail}")
}

fn color_directory_segments(label: &str) -> String {
    let Some((directory, basename)) = label.rsplit_once('/') else {
        return label.to_owned();
    };
    let directory = &label[..directory.len() + 1];
    let segment_count = directory.bytes().filter(|byte| *byte == b'/').count();
    let mut styled = String::with_capacity(label.len() + segment_count * 24);
    for (index, segment) in directory.split_inclusive('/').enumerate() {
        let face = match segment_count - index - 1 {
            0 => &faces::FILE_PICKER_DIRECTORY_NEAR,
            1 => &faces::FILE_PICKER_DIRECTORY_MIDDLE,
            2 => &faces::FILE_PICKER_DIRECTORY_FAR,
            _ => &faces::FILE_PICKER_DIRECTORY_DISTANT,
        };
        styled.push_str(face.ansi);
        styled.push_str(segment);
    }
    styled.push_str("\x1b[0m");
    styled.push_str(basename);
    styled
}

/// PageDown and PageUp move the selection a page of candidates, clamped at
/// the ends of the list.
fn page_key_direction(key: KeyEvent) -> Option<isize> {
    if !key.modifiers.is_empty() {
        return None;
    }
    match key.code {
        KeyCode::PageDown => Some(1),
        KeyCode::PageUp => Some(-1),
        _ => None,
    }
}

fn load_preview(
    permit: &WorkerPermit,
    path: PathBuf,
    messages: Option<String>,
    width: usize,
    height: usize,
) -> Result<LoadedPreview, String> {
    let (app, source_view, contents) = if let Some(messages) = messages {
        let contents = OutlineDocument::from_source(ViewKind::Org, &messages, &path).into_owned();
        let mut app = App::from_document(&contents, &path, width, height);
        app.cursor = app.content_range().1.saturating_sub(1);
        app.top = app
            .cursor
            .saturating_sub(app.viewport_height().saturating_sub(1));
        (app, None, Some(contents))
    } else if ViewKind::of(&path).is_outline() {
        let raw = String::from_utf8(
            crate::input_safety::read_text_bytes(&path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        // A newer selection cancels this request; stop between stages.
        permit.check()?;
        let contents = OutlineDocument::from_source(ViewKind::of(&path), &raw, &path).into_owned();
        permit.check()?;
        let end = preview_end(&contents);
        let app = App::from_document(&contents.section(0..end), &path, width, height);
        (app, None, Some(contents))
    } else {
        let mut view = SourceView::open(
            &FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
            },
            width,
            height,
        )
        .map_err(|error| error.to_string())?;
        view.wait_for_first_viewport(permit)?;
        (App::new("", &path, width, height), Some(view), None)
    };
    Ok(LoadedPreview {
        path,
        app,
        source_view,
        contents,
    })
}

/// Entries kept in the in-memory `*log*`; older ones are dropped.
const LOG_LIMIT: usize = 1000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LogLevel {
    Info,
    Warning,
    Error,
}

/// The session's `*log*`: echo-area messages with a level, bounded to the
/// most recent [`LOG_LIMIT`] entries.
#[derive(Default)]
pub(super) struct MessageLog {
    entries: std::collections::VecDeque<(LogLevel, String)>,
}

impl MessageLog {
    pub(super) fn new(first: String) -> Self {
        let mut log = Self::default();
        log.push(first);
        log
    }

    /// Records an echo-area message, classed by its wording.
    pub(super) fn push(&mut self, text: String) {
        let level = guessed_level(&text);
        self.push_at(level, text);
    }

    /// Records a message known to report a failure, such as a panic notice.
    pub(super) fn push_error(&mut self, text: String) {
        self.push_at(LogLevel::Error, text);
    }

    /// Records a message about a partial result, such as a project scan cut
    /// short or an include scan that failed.
    pub(super) fn push_warning(&mut self, text: String) {
        self.push_at(LogLevel::Warning, text);
    }

    fn push_at(&mut self, level: LogLevel, text: String) {
        if self.entries.len() == LOG_LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back((level, text));
    }

    pub(super) fn last(&self) -> Option<&str> {
        self.entries.back().map(|(_, text)| text.as_str())
    }

    /// The Org text of the `*log*` buffer.
    fn source(&self) -> String {
        let mut source = String::new();
        for (level, text) in &self.entries {
            for line in text.lines() {
                if !source.is_empty() {
                    source.push('\n');
                }
                source.push_str(match level {
                    LogLevel::Error => "ERROR  ",
                    LogLevel::Warning => "WARN   ",
                    LogLevel::Info => "INFO   ",
                });
                // Messages include panic notices and external tool errors.
                source.push_str(&crate::input_safety::sanitize_label(line));
            }
        }
        source
    }
}

/// Echo messages that report a failure say so before their first colon or
/// semicolon ("Preview failed for x: …"), end with "failed" or "timed out"
/// ("Definition search timed out"), or start with "Could not" or "Cannot".
/// Only those parts are read, so a file name such as `error-handling.org` in
/// an "Opened" message is not taken for an error.
fn guessed_level(text: &str) -> LogLevel {
    let lower = text.trim_end().to_ascii_lowercase();
    if lower.starts_with("could not")
        || lower.starts_with("cannot ")
        || lower.ends_with(" failed")
        || lower.ends_with(" timed out")
    {
        return LogLevel::Error;
    }
    let Some(end) = lower.find([':', ';']) else {
        return LogLevel::Info;
    };
    let lead = &lower[..end];
    if ["failed", "error", "panicked", "timed out"]
        .iter()
        .any(|word| lead.contains(word))
    {
        LogLevel::Error
    } else {
        LogLevel::Info
    }
}

fn preview_end(contents: &str) -> usize {
    if contents.len() <= PREVIEW_BYTES {
        return contents.len();
    }
    let mut end = PREVIEW_BYTES;
    while !contents.is_char_boundary(end) {
        end -= 1;
    }
    contents[..end].rfind('\n').map_or(end, |index| index + 1)
}

/// The files a project scan found. `notice` says why the listing may be
/// incomplete: a deadline cut a run short, or the include scan failed.
struct ScanResult {
    files: Vec<PathBuf>,
    notice: Option<String>,
}

fn scan_project(permit: &WorkerPermit, root: &Path) -> Result<ScanResult, String> {
    let (mut files, timed_out) = rg_files(permit, root, &[], false)?;
    let mut notice = timed_out.then(|| "Project scan timed out; the list is partial".to_owned());
    let include_file = root.join(".fzfxinclude");
    if notice.is_none() && include_file.is_file() {
        match include_listing(permit, root, &include_file) {
            Ok((included, false)) => files.extend(included),
            Ok((included, true)) => {
                files.extend(included);
                notice = Some("Include scan timed out; the list is partial".to_owned());
            }
            // The main listing is still good; keep it and say what failed.
            Err(error) => notice = Some(format!("Include scan failed: {error}")),
        }
    }
    files.retain(|path| !known_junk(path.strip_prefix(root).unwrap_or(path)));
    files.sort();
    files.dedup();
    Ok(ScanResult { files, notice })
}

fn include_listing(
    permit: &WorkerPermit,
    root: &Path,
    include_file: &Path,
) -> Result<(Vec<PathBuf>, bool), String> {
    let source = std::fs::read_to_string(include_file).map_err(|error| {
        format!(
            "Could not read {}: {error}",
            display_home_path(include_file)
        )
    })?;
    // Entries are normalized, so `../proj/notes`, `/abs/proj/notes` and
    // `notes` for the same directory list its files once.
    let mut include_paths: Vec<PathBuf> = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let path = normalize_lexically(&root.join(line));
            path.strip_prefix(root).map_or(path.clone(), Path::to_owned)
        })
        .filter(|path| root.join(path).exists())
        .collect();
    include_paths.sort();
    include_paths.dedup();
    if include_paths.is_empty() {
        return Ok((Vec::new(), false));
    }
    rg_files(permit, root, &include_paths, true)
}

/// Lists files under `root` with `rg`. The flag is true when the run hit its
/// deadline: the list then holds every complete entry written until then.
fn rg_files(
    permit: &WorkerPermit,
    root: &Path,
    paths: &[PathBuf],
    no_ignore: bool,
) -> Result<(Vec<PathBuf>, bool), String> {
    let mut command = Command::new("rg");
    command
        .args(["--no-config", "--files", "--null", "--hidden"])
        .current_dir(root);
    if no_ignore {
        command.args(["--no-ignore", "-L"]);
    }
    for directory in JUNK_DIRECTORIES {
        command.arg("-g").arg(format!("!**/{directory}/**"));
    }
    for extension in JUNK_EXTENSIONS {
        command.arg("-g").arg(format!("!**/*.{extension}"));
    }
    if !paths.is_empty() {
        command.arg("--").args(paths);
    }
    let output = permit
        .run(&mut command, SCAN_DEADLINE)
        .map_err(|error| format!("Could not list project files: {error}"))?;
    let timed_out = match output.ended {
        Ended::TimedOut => true,
        Ended::Cancelled | Ended::Stopped => return Err("Project scan cancelled".to_owned()),
        Ended::Exited(_) => false,
    };
    // A followed include symlink can contain inaccessible or disappearing paths.
    // ripgrep still writes the files it found; keep those usable results.
    let partial_listing = output.code() == Some(2) && !output.stdout.is_empty();
    if !timed_out && !output.success() && output.code() != Some(1) && !partial_listing {
        return Err(crate::input_safety::external_message(&output.stderr));
    }
    let mut files = listed_paths(root, &output.stdout, timed_out);
    if !paths.is_empty() {
        // Include entries may name paths through `..`.
        for file in &mut files {
            *file = normalize_lexically(file);
        }
    }
    Ok((files, timed_out))
}

/// Paths from `rg --null` output. A run cut short may end inside an entry,
/// so without a final NUL the last entry is dropped.
fn listed_paths(root: &Path, stdout: &[u8], cut_short: bool) -> Vec<PathBuf> {
    let complete = if cut_short {
        stdout
            .iter()
            .rposition(|byte| *byte == 0)
            .map_or(&stdout[..0], |end| &stdout[..end])
    } else {
        stdout
    };
    complete
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        // Names are bytes on Unix; a lossy conversion would name a file
        // that does not exist.
        .map(|entry| root.join(std::ffi::OsStr::from_bytes(entry)))
        .collect()
}

/// Resolves `.` and `..` components without touching the filesystem.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::{color_directory_segments, Action, BufferList, FilePicker, MessageLog};
    use crate::tui::{
        navigation::Navigation, presenter::split_frame_rows, strip_ansi, App, PanelRows, ScreenSize,
    };
    use std::{
        fs,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    #[test]
    fn handle_cancels_to_the_origin_or_quits_the_launcher() {
        let dir = std::env::temp_dir().join(format!("ov-picker-handle-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.org");
        fs::write(&file, "* A\n").unwrap();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let esc = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        let mut messages = MessageLog::new(String::new());
        let app = App::new("* Origin\n", &file, 80, 24);
        let mut nav = Navigation::new(app, None, false, file.clone(), None);
        let mut picker = FilePicker::from_directory(&dir);
        let action = picker.handle(esc.clone(), None, &mut nav, &mut messages, screen, None);
        assert_eq!(action, Action::Closed);
        let app = App::new("* Origin\n", &file, 80, 24);
        let mut nav = Navigation::new(app, None, false, file.clone(), Some(file.clone()));
        let mut picker = FilePicker::from_directory(&dir);
        let action = picker.handle(esc, None, &mut nav, &mut messages, screen, Some(&file));
        assert_eq!(action, Action::Quit);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn page_keys_move_the_selection_a_page_and_the_preview_follows() {
        use crossterm::event::{
            Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers,
        };
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ov-picker-page-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let origin = dir.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files: Vec<_> = (0..40)
            .map(|index| {
                let path = dir.join(format!("note-{index:02}.org"));
                fs::write(&path, format!("* Note {index}\n")).unwrap();
                path
            })
            .collect();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let key = |code, kind| {
            Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind,
                state: KeyEventState::NONE,
            })
        };
        let mut messages = MessageLog::new(String::new());
        let app = App::new("* Origin\n", &origin, 80, 24);
        let mut nav = Navigation::new(app, None, false, origin.clone(), None);
        let mut picker = FilePicker::marked_buffers(&origin, &files);
        let page = picker.visible_candidate_rows(screen.height);
        let last = picker.match_count() - 1;
        assert!(page > 1 && page * 2 < last, "page {page}, last {last}");
        let start = picker.selected;
        let mut press = |picker: &mut FilePicker, nav: &mut Navigation, code, kind| {
            let action = picker.handle(key(code, kind), None, nav, &mut messages, screen, None);
            assert_eq!(action, Action::Keep);
        };
        press(
            &mut picker,
            &mut nav,
            KeyCode::PageDown,
            KeyEventKind::Press,
        );
        assert_eq!(picker.selected, start + page);
        // A kitty-protocol release does not move it again; a repeat does.
        press(
            &mut picker,
            &mut nav,
            KeyCode::PageDown,
            KeyEventKind::Release,
        );
        assert_eq!(picker.selected, start + page);
        press(
            &mut picker,
            &mut nav,
            KeyCode::PageDown,
            KeyEventKind::Repeat,
        );
        assert_eq!(picker.selected, start + 2 * page);
        press(&mut picker, &mut nav, KeyCode::PageUp, KeyEventKind::Press);
        assert_eq!(picker.selected, start + page);
        for _ in 0..10 {
            press(
                &mut picker,
                &mut nav,
                KeyCode::PageDown,
                KeyEventKind::Press,
            );
        }
        assert_eq!(picker.selected, last, "clamped at the end");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker.waiting() {
            picker.poll_preview(
                &mut nav.app,
                &mut nav.source_view,
                &mut nav.stage_rx,
                &mut nav.buffers,
            );
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let selected = picker.selected_path().unwrap().to_owned();
        assert!(
            picker.ready_for(&selected),
            "the preview follows the page key"
        );
        for _ in 0..10 {
            press(&mut picker, &mut nav, KeyCode::PageUp, KeyEventKind::Press);
        }
        assert_eq!(picker.selected, 0, "clamped at the start");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recent_project_files_are_first_and_match_orderless_terms() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-files-{}-{unique}", std::process::id()));
        fs::create_dir_all(root.join(".git")).unwrap();
        let current = root.join("notes/alpha.org");
        let recent = root.join("src/beta.rs");
        fs::create_dir_all(current.parent().unwrap()).unwrap();
        fs::create_dir_all(recent.parent().unwrap()).unwrap();
        fs::write(&current, "* Alpha\n").unwrap();
        fs::write(&recent, "fn beta() {}\n").unwrap();
        let mut picker = FilePicker::new(
            &current,
            &[PathBuf::from("/outside/file.rs"), recent.clone()],
        );
        assert_eq!(picker.selected_path(), Some(current.as_path()));
        picker.query = "rs beta".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(recent.as_path()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn root_inside_a_junk_named_directory_still_lists_its_files() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let outer = std::env::temp_dir().join(format!("ov-junk-ancestor-{unique}"));
        let root = outer.join("target/proj");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        let current = root.join("notes/alpha.org");
        fs::write(&current, "* Alpha\n").unwrap();
        fs::write(root.join("beta.md"), "# Beta\n").unwrap();
        fs::write(root.join("target/built.rs"), "fn built() {}\n").unwrap();
        let mut picker = FilePicker::new(&current, &[]);
        assert_eq!(picker.root, root);
        assert_eq!(picker.selected_path(), Some(current.as_path()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let listed: Vec<_> = picker
            .candidates
            .iter()
            .map(|path| path.strip_prefix(&root).unwrap().to_owned())
            .collect();
        assert!(
            listed.contains(&PathBuf::from("notes/alpha.org")),
            "{listed:?}"
        );
        assert!(listed.contains(&PathBuf::from("beta.md")), "{listed:?}");
        assert!(
            !listed.contains(&PathBuf::from("target/built.rs")),
            "{listed:?}"
        );
        fs::remove_dir_all(outer).unwrap();
    }

    #[test]
    fn related_map_alt_root_sets_initial_project_picker_root() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-alt-root-{unique}"));
        let notes = root.join(".claude/notes");
        fs::create_dir_all(notes.join("review")).unwrap();
        fs::create_dir_all(notes.join(".git")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(notes.join(".ov-related-map"), "alt-root: ../..\n").unwrap();
        let current = notes.join("review/review.org");
        fs::write(&current, "* Review\n").unwrap();
        let picker = FilePicker::new(&current, &[]);
        assert_eq!(picker.root, root);
        assert_eq!(picker.selected_path(), Some(current.as_path()));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn included_directory_keeps_files_when_a_symlink_target_is_missing() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-broken-include-{unique}"));
        fs::create_dir_all(root.join(".claude/notes")).unwrap();
        fs::write(root.join(".fzfxinclude"), "notes\n").unwrap();
        fs::write(root.join(".claude/notes/review.org"), "* Review\n").unwrap();
        std::os::unix::fs::symlink(".claude/notes", root.join("notes")).unwrap();
        std::os::unix::fs::symlink("missing", root.join(".claude/notes/broken")).unwrap();
        let mut picker = FilePicker::from_directory(&root);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(picker.echo().is_none(), "{:?}", picker.echo());
        assert!(picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/review.org")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tall_file_picker_uses_up_to_half_the_screen() {
        let mut picker = FilePicker::log(Path::new("note.org"));
        picker.matches = vec![0; 100];
        assert_eq!(picker.panel_rows(80), 40);
        assert_eq!(picker.panel_rows(24), 12);
        assert_eq!(picker.panel_rows(10), 5);
    }

    #[test]
    fn project_scan_keeps_picker_geometry_stable() {
        let mut picker = FilePicker::from_directory(Path::new("/tmp/ov-picker-layout"));
        assert_eq!(picker.panel_rows(80), 40);
        picker.scan_job = None;
        picker.matches = vec![0; 50];
        assert_eq!(picker.panel_rows(80), 40);
        picker.matches.clear();
        assert_eq!(picker.panel_rows(80), 40);
        picker.matches.push(0);
        assert_eq!(picker.panel_rows(80), 40);
    }

    #[test]
    fn marked_buffers_hide_messages_and_deduplicate_files() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ov-buffer-{}-{unique}.org", std::process::id()));
        fs::write(&path, "* Heading\n").unwrap();
        let mut picker = FilePicker::marked_buffers(&path, &[path.clone(), path.clone()]);
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(path.as_path()));
        picker.query = "no-such-candidate".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 0);
        picker.query = "messages".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 0);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn narrow_prompt_sanitizes_the_root_directory_name() {
        let picker = FilePicker::from_directory(Path::new("/tmp/ev\x1b[31mRED"));
        assert_eq!(picker.scope_label(54), "Find file (ev?[31mRED)");
        assert!(!picker.scope_label(100).contains('\x1b'));
    }

    #[test]
    fn log_uses_levels_and_stays_out_of_buffer_search() {
        let mut log = MessageLog::new("Opened note.org".to_owned());
        for text in [
            "Could not open missing.org",
            "Link failed: missing",
            "Opened error-handling.org",
            "Preview failed for failed.org: binary file",
        ] {
            log.push(text.to_owned());
        }
        log.push_error("Internal error: thread 'ov-x' panicked".to_owned());
        log.push_warning("Project scan timed out; the list is partial".to_owned());
        log.push("Search failed".to_owned());
        log.push("Definition search timed out".to_owned());
        assert_eq!(
            log.source(),
            "INFO   Opened note.org\nERROR  Could not open missing.org\nERROR  Link failed: missing\n\
             INFO   Opened error-handling.org\nERROR  Preview failed for failed.org: binary file\n\
             ERROR  Internal error: thread 'ov-x' panicked\n\
             WARN   Project scan timed out; the list is partial\n\
             ERROR  Search failed\nERROR  Definition search timed out"
        );
        let mut log = MessageLog::default();
        log.push("worker failed: \x1b]2;PWNED\x07\tat\rline".to_owned());
        assert_eq!(log.source(), "ERROR  worker failed: ?]2;PWNED? at?line");
        for index in 0..super::LOG_LIMIT + 5 {
            log.push(format!("Opened {index}.org"));
        }
        assert_eq!(log.entries.len(), super::LOG_LIMIT);
        assert_eq!(log.last(), Some("Opened 1004.org"));
        let picker = FilePicker::marked_buffers(Path::new("note.org"), &[]);
        assert_eq!(picker.match_count(), 0);
        let log = FilePicker::log(Path::new("note.org"));
        assert_eq!(log.match_count(), 1);
        assert_eq!(log.labels, ["*log*"]);
    }

    #[test]
    fn markdown_preview_and_acceptance_keep_the_shared_outline() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-md-picker-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let markdown = root.join("target.md");
        fs::write(&origin, "* Origin\n").unwrap();
        fs::write(&markdown, "# Parent\nIntro\n## Child\nBody\n").unwrap();
        let mut picker = FilePicker::marked_buffers(&origin, std::slice::from_ref(&markdown));
        picker.query = "target.md".to_owned();
        picker.refresh();
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers)
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.outline.len(), 2);
        assert_eq!(app.outline[1].path, "Parent / Child");
        assert!(picker
            .take_preview_source()
            .unwrap()
            .starts_with("* Parent\n"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_preview_is_presented_only_after_visible_syntax_is_ready() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-rust-preview-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let rust = root.join("sample.rs");
        fs::write(&origin, "* Origin\n").unwrap();
        let source = (0..500)
            .map(|index| format!("fn item_{index}() -> usize {{ {index} }}\n"))
            .collect::<String>();
        fs::write(&rust, source).unwrap();
        let mut picker = FilePicker::marked_buffers(&origin, &[rust]);
        picker.query = "sample.rs".to_owned();
        picker.refresh();
        let mut app = App::new("* Origin\n", &origin, 80, 12);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        assert!(source_view.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers)
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut view = source_view.unwrap();
        assert!(view.first_viewport_ready());
        let mut frame = Vec::new();
        view.draw(&mut frame).unwrap();
        let mut rows = Vec::new();
        split_frame_rows(&frame, &mut rows, 12);
        assert!(String::from_utf8_lossy(&rows[1]).contains("\x1b[38;2;"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_scan_honors_gitignore_includes_and_generated_cache_exclusions() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-ignore-scan-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("__pycache__")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join(".gitignore"), "ignored.py\nnotes/\n").unwrap();
        fs::write(
            root.join(".fzfxinclude"),
            "# Include project notes\nnotes\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("notes/plan.org"), "* Plan\n").unwrap();
        fs::write(root.join("notes/cache.pyc"), b"\0bytecode").unwrap();
        fs::write(root.join("ignored.py"), "print('ignored')\n").unwrap();
        fs::write(root.join("cache.pyc"), b"\0bytecode").unwrap();
        fs::write(root.join("__pycache__/module.pyc"), b"\0bytecode").unwrap();
        let mut picker = FilePicker::from_directory(&root);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(picker
            .candidates
            .iter()
            .any(|path| path.ends_with("src/main.rs")));
        assert!(picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/plan.org")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("ignored.py")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("cache.pyc")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn binary_preview_keeps_the_current_view_and_reports_an_error() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-binary-preview-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let binary = root.join("blob.dat");
        fs::write(&origin, "* Origin\n").unwrap();
        fs::write(&binary, b"header\n\0\x1b[2Jcorrupt").unwrap();
        let mut picker = FilePicker::marked_buffers(&origin, &[binary]);
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers)
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(source_view.is_none());
        assert_eq!(app.path, origin);
        assert!(picker
            .status
            .as_deref()
            .is_some_and(|status| status.contains("binary file")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn superseded_preview_cannot_replace_the_selected_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-stale-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let first = root.join("one.md");
        let second = root.join("two.md");
        fs::write(&first, "# First\n").unwrap();
        fs::write(&second, "# Second\n").unwrap();
        let mut picker = FilePicker::marked_buffers(&origin, &[first, second.clone()]);
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        picker.query = "one.md".to_owned();
        picker.refresh();
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        picker.query = "two.md".to_owned();
        picker.refresh();
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        // The first load may show on the way; the second one ends it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while picker.waiting() {
            picker.poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(picker.ready_for(&second));
        assert_eq!(app.outline[0].path, "Second");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_error_stays_out_of_completion_rows() {
        let path = std::path::Path::new("/tmp/ov-preview-error-test.org");
        let mut picker = FilePicker::marked_buffers(path, &[]);
        picker.query = "search".to_owned();
        picker.input_cursor = 6;
        picker.status = Some("Preview failed: invalid UTF-8".to_owned());
        let mut app = App::new("* Heading\n", path, 80, 20);
        let mut source_view = None;
        picker.adjust_viewport(&mut app, &mut source_view);
        let panel = PanelRows::after_viewport(crate::tui::HEADER_ROWS, app.viewport_height(), 20);
        let mut frame = Vec::new();
        picker.draw(&mut frame, &app, None).unwrap();
        let mut rows = Vec::new();
        split_frame_rows(&frame, &mut rows, 20);
        let prompt = strip_ansi(&String::from_utf8_lossy(&rows[panel.prompt]));
        let candidates = strip_ansi(&String::from_utf8_lossy(&rows[panel.results]));
        assert!(prompt.contains("search"));
        assert!(!prompt.contains("Preview failed"));
        assert!(!candidates.contains("Preview failed"));
        assert_eq!(
            picker.status.as_deref(),
            Some("Preview failed: invalid UTF-8")
        );
        assert_eq!(picker.candidate_row_start(panel.results), panel.results);
    }

    #[test]
    fn file_results_use_colored_type_icons_and_selected_chevron() {
        let path = std::env::temp_dir().join(format!("ov-picker-icon-{}.rs", std::process::id()));
        fs::write(&path, "fn main() {}\n").unwrap();
        let picker = FilePicker::marked_buffers(&path, std::slice::from_ref(&path));
        let mut app = App::new("* Heading\n", &path, 80, 20);
        let mut source_view = None;
        picker.adjust_viewport(&mut app, &mut source_view);
        let panel = PanelRows::after_viewport(crate::tui::HEADER_ROWS, app.viewport_height(), 20);
        let mut frame = Vec::new();
        picker.draw(&mut frame, &app, None).unwrap();
        let mut rows = Vec::new();
        split_frame_rows(&frame, &mut rows, 20);
        let result = String::from_utf8_lossy(&rows[panel.results]);
        assert!(result.contains("\x1b[38;2;222;143;74m"));
        assert!(strip_ansi(&result).starts_with("»  "));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_result_directories_fade_with_distance_from_basename() {
        let label = "outer/middle/near/file.rs";
        let styled = color_directory_segments(label);
        assert_eq!(strip_ansi(&styled), label);
        assert!(styled.contains("\x1b[38;2;163;163;163mouter/"));
        assert!(styled.contains("\x1b[38;2;181;181;181mmiddle/"));
        assert!(styled.contains("\x1b[38;2;199;199;199mnear/"));
        assert!(styled.ends_with("\x1b[0mfile.rs"));
    }

    #[test]
    fn find_file_scope_moves_by_parent_child_and_selected_directory() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-file-scope-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("outer/inner/example.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "# Example\n").unwrap();
        let mut picker = FilePicker::new(&file, &[]);
        assert_eq!(picker.root, root);
        picker.query = "example".to_owned();
        picker.refresh();
        assert!(picker.selected_child_directory());
        assert_eq!(picker.root, root.join("outer"));
        assert!(picker.query.is_empty());
        assert_eq!(picker.selected_path(), Some(file.as_path()));
        assert!(picker.selected_directory());
        assert_eq!(picker.root, root.join("outer/inner"));
        assert!(!picker.selected_child_directory());
        assert!(picker.parent_directory());
        assert_eq!(picker.root, root.join("outer"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cut_short_listing_drops_only_its_unterminated_last_entry() {
        let root = Path::new("/r");
        assert_eq!(
            super::listed_paths(root, b"a.rs\0b.rs\0c.r", true),
            [root.join("a.rs"), root.join("b.rs")]
        );
        assert_eq!(
            super::listed_paths(root, b"a.rs\0b.rs\0", true),
            [root.join("a.rs"), root.join("b.rs")]
        );
        assert!(super::listed_paths(root, b"a.r", true).is_empty());
        assert_eq!(
            super::listed_paths(root, b"a.rs", false),
            [root.join("a.rs")]
        );
    }

    #[test]
    fn a_timed_out_scan_is_a_partial_listing_not_an_error() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-scan-deadline-{unique}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.md"), "# A\n").unwrap();
        let scan_root = root.clone();
        // A deadline already past: the rg run is killed at once.
        let job = super::WorkerJob::spawn_with_deadline(
            "Project scan",
            std::time::Duration::ZERO,
            move |permit| super::scan_project(permit, &scan_root),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let result = loop {
            if let Some(result) = job.poll() {
                break result;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        let scanned = result.expect("a timed-out scan still returns its listing");
        assert!(scanned
            .notice
            .is_some_and(|notice| notice.contains("partial")));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_include_scan_keeps_the_main_listing() {
        use std::os::unix::fs::PermissionsExt;
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-include-fails-{unique}"));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join(".fzfxinclude"), "locked\n").unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let mut picker = FilePicker::from_directory(&root);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(picker
            .candidates
            .iter()
            .any(|path| path.ends_with("src/main.rs")));
        assert!(
            picker
                .echo()
                .is_some_and(|status| status.starts_with("Include scan failed")),
            "{:?}",
            picker.echo()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_follows_a_held_key_during_the_run() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-held-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files: Vec<_> = (0..20)
            .map(|index| {
                let path = root.join(format!("note-{index:02}.org"));
                fs::write(&path, format!("* Note {index}\n{}", "body\n".repeat(200))).unwrap();
                path
            })
            .collect();
        let mut picker = FilePicker::marked_buffers(&origin, &files);
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        // Key repeat: a move every 15 ms, polled between moves as the event
        // loop does. A debounce that waits for 30 ms of quiet would show
        // nothing until the run ended.
        let mut shown = Vec::new();
        for _ in 0..files.len() {
            picker
                .preview(
                    &mut app,
                    &mut source_view,
                    &mut stage_rx,
                    &MessageLog::default(),
                    &mut buffers,
                )
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
            while picker
                .poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers)
                .is_some()
            {}
            if let Some(line) = app.outline.first() {
                if shown.last() != Some(&line.path) {
                    shown.push(line.path.clone());
                }
            }
            picker.step(1, false);
        }
        assert!(
            shown.len() >= 3,
            "the preview stood still during the run: {shown:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rapid_selection_ends_on_the_final_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-burst-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files: Vec<_> = (0..30)
            .map(|index| {
                let path = root.join(format!("note-{index:02}.org"));
                fs::write(&path, format!("* Note {index}\n{}", "body\n".repeat(2000))).unwrap();
                path
            })
            .collect();
        let mut picker = FilePicker::marked_buffers(&origin, &files);
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        let mut buffers = BufferList::default();
        for _ in 0..files.len() {
            picker
                .preview(
                    &mut app,
                    &mut source_view,
                    &mut stage_rx,
                    &MessageLog::default(),
                    &mut buffers,
                )
                .unwrap();
            picker.step(1, false);
        }
        picker
            .preview(
                &mut app,
                &mut source_view,
                &mut stage_rx,
                &MessageLog::default(),
                &mut buffers,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker.waiting() {
            picker.poll_preview(&mut app, &mut source_view, &mut stage_rx, &mut buffers);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let last = files.last().unwrap();
        assert!(picker.ready_for(last));
        assert_eq!(app.outline[0].path, "Note 29");
        assert!(!picker.waiting());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_landing_scan_keeps_a_pending_enter_the_selection_and_the_status() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-pending-enter-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let current = root.join("origin.org");
        let target = root.join("target.md");
        fs::write(&current, "* Origin\n").unwrap();
        fs::write(&target, "# Target\n").unwrap();
        for index in 0..20 {
            fs::write(root.join(format!("a-{index:02}.md")), "# A\n").unwrap();
        }
        let mut picker = FilePicker::new(&current, std::slice::from_ref(&target));
        picker.step(1, false);
        assert_eq!(picker.selected_path(), Some(target.as_path()));
        // Enter while the preview is still loading, and a status to keep.
        picker.pending_accept = true;
        picker.status = Some("Preview failed for x: y".to_owned());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(picker.match_count() > 20);
        assert_eq!(picker.selected_path(), Some(target.as_path()));
        assert!(picker.pending_accept);
        assert_eq!(picker.status.as_deref(), Some("Preview failed for x: y"));
        // Editing the query is what resets them.
        picker.query = "a-0".to_owned();
        picker.refresh();
        assert!(!picker.pending_accept);
        assert!(picker.status.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_utf8_names_and_include_aliases_list_real_files_once() {
        use std::os::unix::ffi::OsStrExt;
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-names-{unique}"));
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join(".gitignore"), "notes/\n").unwrap();
        let odd = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.org"));
        // Some filesystems (this host's /tmp) refuse names that are not UTF-8.
        let odd_created = fs::write(&odd, "* Odd\n").is_ok();
        fs::write(root.join("notes/plan.org"), "* Plan\n").unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        fs::write(
            root.join(".fzfxinclude"),
            format!(
                "notes\n./notes\n../{name}/notes\n{}\n",
                root.join("notes").display()
            ),
        )
        .unwrap();
        let mut picker = FilePicker::from_directory(&root);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if odd_created {
            assert!(picker.candidates.contains(&odd), "{:?}", picker.candidates);
        }
        assert_eq!(
            super::listed_paths(&root, b"caf\xe9.org\0", false),
            std::slice::from_ref(&odd)
        );
        assert!(picker.candidates.iter().all(|path| path.exists()));
        let plans = picker
            .candidates
            .iter()
            .filter(|path| path.ends_with("notes/plan.org"))
            .count();
        assert_eq!(plans, 1, "{:?}", picker.candidates);
        fs::remove_dir_all(root).unwrap();
    }
}
