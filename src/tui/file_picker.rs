//! Project file completion with bounded preview work.

use super::async_open::{StreamJob, WorkerJob, WorkerPermit};
use super::{
    clip_ansi, completion_rows, faces, file_type_glyph, highlight_ranges, paint_search_prompt,
    paint_search_row, related_map, search_prompt, visible_width, App, FileLink, HeadingMatcher,
    PanelRows, SourceView, SEARCH_PROMPT_STYLE,
};
use crate::display_home_path;
use crate::document::{project_root, OutlineDocument, ViewKind};
use crossterm::{cursor::MoveTo, queue, style::Print};
use ignore::{WalkBuilder, WalkState};
use std::{
    collections::HashSet,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};
use unicode_width::UnicodeWidthChar;

const PREVIEW_BYTES: usize = 64 * 1024;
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
    "pyc", "pyo", "elc", "class", "o", "a", "so", "dylib", "dll", "beam", "exe", "bin", "wasm",
    "zip", "gz", "xz", "zst", "bz2", "7z", "tar", "jar", "pdf", "png", "jpg", "jpeg", "gif",
    "webp", "avif", "ico", "mp3", "mp4", "mov", "wav", "flac", "woff", "woff2", "ttf", "otf",
    "sqlite", "db",
];
pub(super) const MESSAGES_PATH: &str = "*Messages*.org";

fn known_junk(path: &Path) -> bool {
    path.components().any(|part| {
        JUNK_DIRECTORIES
            .iter()
            .any(|directory| part.as_os_str() == *directory)
    }) || path.extension().is_some_and(|extension| {
        JUNK_EXTENSIONS
            .iter()
            .any(|junk| extension.eq_ignore_ascii_case(junk))
    })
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

pub(super) struct FilePicker {
    kind: PickerKind,
    root: PathBuf,
    original_path: PathBuf,
    candidates: Vec<PathBuf>,
    search_labels: Vec<Arc<Vec<SearchLabel>>>,
    matches: Vec<usize>,
    pub(super) selected: usize,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    scan_job: Option<StreamJob<ScanUpdate>>,
    filter_job: Option<StreamJob<FilterUpdate>>,
    filter_pending_replace: bool,
    index_job: Option<StreamJob<Arc<CharIndex>>>,
    index: Option<Arc<CharIndex>>,
    filter_end: usize,
    pub(super) origin: Option<PickerOrigin>,
    preview_path: Option<PathBuf>,
    preview_source: Option<OutlineDocument<'static>>,
    pending_preview: Option<WorkerJob<LoadedPreview>>,
    requested_path: Option<PathBuf>,
    pub(super) pending_accept: bool,
    pub(super) status: Option<String>,
}

struct LoadedPreview {
    path: PathBuf,
    app: App,
    source_view: Option<SourceView>,
    contents: Option<OutlineDocument<'static>>,
}

#[derive(Clone)]
struct SearchLabel {
    text: String,
    folded: String,
    ascii: bool,
    ascii_chars: u128,
}

struct CharIndex {
    labels: Vec<SearchLabel>,
    chars: [Vec<u64>; 128],
}

impl CharIndex {
    fn build(chunks: Vec<Arc<Vec<SearchLabel>>>, cancel: &AtomicBool) -> Option<Self> {
        let count: usize = chunks.iter().map(|chunk| chunk.len()).sum();
        let mut index = Self {
            labels: Vec::with_capacity(count),
            chars: std::array::from_fn(|_| vec![0_u64; count.div_ceil(64)]),
        };
        for label in chunks.iter().flat_map(|chunk| chunk.iter()) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let row = index.labels.len();
            let mut mask = label.ascii_chars;
            while mask != 0 {
                let ch = mask.trailing_zeros() as usize;
                index.chars[ch][row / 64] |= 1_u64 << (row % 64);
                mask &= mask - 1;
            }
            index.labels.push(label.clone());
        }
        Some(index)
    }
}

enum ScanUpdate {
    Batch(Vec<(PathBuf, SearchLabel)>),
    Done,
    Error(String),
}

enum FilterUpdate {
    Batch(Vec<usize>),
    Done,
}

fn search_label(root: &Path, path: &Path) -> SearchLabel {
    let label = if path == Path::new(MESSAGES_PATH) {
        "*Messages*".to_owned()
    } else {
        display_home_path(path.strip_prefix(root).unwrap_or(path))
    };
    SearchLabel {
        ascii_chars: ascii_char_mask(label.as_bytes()),
        text: label.clone(),
        folded: label.to_ascii_lowercase(),
        ascii: label.is_ascii(),
    }
}

fn ascii_char_mask(bytes: &[u8]) -> u128 {
    bytes.iter().fold(0_u128, |mask, byte| {
        let lower = byte.to_ascii_lowercase();
        if lower < 128 {
            mask | (1_u128 << lower)
        } else {
            mask
        }
    })
}

fn filter_in_batches(
    _permit: &WorkerPermit,
    query: &str,
    labels: &[Arc<Vec<SearchLabel>>],
    index: Option<&CharIndex>,
    offset: usize,
    cancel: &AtomicBool,
    send: mpsc::SyncSender<FilterUpdate>,
) {
    let matcher = HeadingMatcher::new(query);
    let plain_terms: Option<Vec<_>> = query
        .split_whitespace()
        .map(|term| {
            term.bytes()
                .all(|byte| byte.is_ascii_alphanumeric())
                .then(|| term.to_ascii_lowercase())
        })
        .collect();
    let required_chars = plain_terms.as_ref().map(|terms| {
        terms
            .iter()
            .fold(0_u128, |mask, term| mask | ascii_char_mask(term.as_bytes()))
    });
    let mut batch = Vec::new();
    if let (Some(index), Some(terms), Some(required)) = (index, &plain_terms, required_chars) {
        let matcher = HeadingMatcher::new(query);
        for word_index in 0..index.labels.len().div_ceil(64) {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut possible = !0_u64;
            let mut mask = required;
            while mask != 0 {
                let ch = mask.trailing_zeros() as usize;
                possible &= index.chars[ch][word_index];
                mask &= mask - 1;
            }
            while possible != 0 {
                let row = word_index * 64 + possible.trailing_zeros() as usize;
                possible &= possible - 1;
                if row < offset || row >= index.labels.len() {
                    continue;
                }
                let label = &index.labels[row];
                if if label.ascii {
                    terms.iter().all(|term| label.folded.contains(term))
                } else {
                    matcher.matches(&label.text)
                } {
                    batch.push(row);
                }
                if batch.len() >= 512
                    && send
                        .send(FilterUpdate::Batch(std::mem::take(&mut batch)))
                        .is_err()
                {
                    return;
                }
            }
        }
        if !batch.is_empty() && send.send(FilterUpdate::Batch(batch)).is_err() {
            return;
        }
        let _ = send.send(FilterUpdate::Done);
        return;
    }
    for (index, label) in labels
        .iter()
        .flat_map(|chunk| chunk.iter())
        .enumerate()
        .skip(offset)
    {
        if index % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return;
        }
        let matched = match &plain_terms {
            Some(terms) if label.ascii => {
                label.ascii_chars & required_chars.unwrap_or(0) == required_chars.unwrap_or(0)
                    && terms.iter().all(|term| label.folded.contains(term))
            }
            _ => matcher.matches(&label.text),
        };
        if matched {
            batch.push(index);
        }
        if index % 2048 == 2047
            && !batch.is_empty()
            && send
                .send(FilterUpdate::Batch(std::mem::take(&mut batch)))
                .is_err()
        {
            return;
        }
    }
    if !batch.is_empty() && send.send(FilterUpdate::Batch(batch)).is_err() {
        return;
    }
    let _ = send.send(FilterUpdate::Done);
}

impl FilePicker {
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
                && path.starts_with(&root)
                && !known_junk(path)
                && seen.insert(path.to_owned())
            {
                candidates.push(path.to_owned());
            }
        }
        let matches = (0..candidates.len()).collect();
        let search_labels = vec![Arc::new(
            candidates
                .iter()
                .map(|path| search_label(&root, path))
                .collect(),
        )];
        let scan_root = root.clone();
        let scan_seed = candidates.clone();
        let scan_job = StreamJob::spawn(move |permit, cancel, send| {
            scan_project(permit, &scan_root, scan_seed, cancel, send);
        });
        Self {
            kind: PickerKind::ProjectFiles,
            root,
            original_path: current.to_owned(),
            candidates,
            search_labels,
            matches,
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            scan_job: Some(scan_job),
            filter_job: None,
            filter_pending_replace: false,
            index_job: None,
            index: None,
            filter_end: 0,
            origin: None,
            preview_path: None,
            preview_source: None,
            pending_preview: None,
            requested_path: None,
            pending_accept: false,
            status: None,
        }
    }

    pub(super) fn from_directory(directory: &Path) -> Self {
        Self::new(&directory.join("*Files*.org"), &[])
    }

    pub(super) fn marked_buffers(current: &Path, marks: &[PathBuf]) -> Self {
        let root = project_root(current)
            .or_else(|| current.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        for path in marks {
            if path.is_file() && !known_junk(path) && seen.insert(path.clone()) {
                candidates.push(path.clone());
            }
        }
        let matches = (0..candidates.len()).collect();
        let search_labels = vec![Arc::new(
            candidates
                .iter()
                .map(|path| search_label(&root, path))
                .collect(),
        )];
        Self {
            kind: PickerKind::MarkedBuffers,
            root,
            original_path: current.to_owned(),
            candidates,
            search_labels,
            matches,
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            scan_job: None,
            filter_job: None,
            filter_pending_replace: false,
            index_job: None,
            index: None,
            filter_end: 0,
            origin: None,
            preview_path: None,
            preview_source: None,
            pending_preview: None,
            requested_path: None,
            pending_accept: false,
            status: None,
        }
    }

    pub(super) fn messages(current: &Path) -> Self {
        let mut picker = Self::marked_buffers(current, &[]);
        picker.candidates.push(PathBuf::from(MESSAGES_PATH));
        picker.search_labels.push(Arc::new(vec![search_label(
            &picker.root,
            Path::new(MESSAGES_PATH),
        )]));
        picker.matches.push(0);
        picker
    }

    pub(super) fn waiting(&self) -> bool {
        self.scan_job.is_some()
            || self.filter_job.is_some()
            || self.index_job.is_some()
            || self.pending_preview.is_some()
    }

    pub(super) fn is_project_files(&self) -> bool {
        matches!(self.kind, PickerKind::ProjectFiles)
    }

    pub(super) fn poll_scan(&mut self) -> bool {
        let Some(job) = &self.scan_job else {
            return false;
        };
        match job.try_recv() {
            Ok(ScanUpdate::Batch(batch)) => {
                let from = self.candidates.len();
                let mut labels = Vec::with_capacity(batch.len());
                for (path, label) in batch {
                    self.candidates.push(path);
                    labels.push(label);
                }
                self.search_labels.push(Arc::new(labels));
                if self.query.trim().is_empty() && self.filter_job.is_none() {
                    self.matches.extend(from..self.candidates.len());
                } else if self.filter_job.is_none() {
                    self.start_filter(from);
                }
                from < 64
            }
            Ok(ScanUpdate::Done) | Err(mpsc::TryRecvError::Disconnected) => {
                self.scan_job = None;
                self.start_index();
                if self.filter_job.is_none() && self.filter_pending_replace {
                    self.matches.clear();
                    self.filter_pending_replace = false;
                }
                true
            }
            Ok(ScanUpdate::Error(error)) => {
                self.status = Some(error);
                self.scan_job = None;
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        self.matches.len().min(height / 2)
    }

    pub(super) fn panel_rows(&self, height: usize) -> usize {
        // Keep the viewport fixed while a scan or filter arrives.
        let rows =
            if self.is_project_files() && (self.scan_job.is_some() || self.filter_job.is_some()) {
                height / 2
            } else {
                self.rows(height)
            };
        completion_rows(height, rows, height / 2)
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
        let mut pinned = Vec::new();
        if let Some(path) = selected_path
            .as_ref()
            .filter(|path| path.starts_with(&self.root))
        {
            pinned.push(path.clone());
        }
        for path in &self.candidates {
            if pinned.len() >= 64 {
                break;
            }
            if path.starts_with(&self.root) && !pinned.contains(path) {
                pinned.push(path.clone());
            }
        }
        self.candidates = pinned;
        self.search_labels = vec![Arc::new(
            self.candidates
                .iter()
                .map(|path| search_label(&self.root, path))
                .collect(),
        )];
        self.query.clear();
        self.index_job = None;
        self.index = None;
        self.input_cursor = 0;
        self.refresh();
        if let Some(path) = selected_path {
            if let Some(selected) = self
                .matches
                .iter()
                .position(|index| self.candidates[*index] == path)
            {
                self.selected = selected;
            }
        }
        let scan_root = self.root.clone();
        let scan_seed = self.candidates.clone();
        self.scan_job = Some(StreamJob::spawn(move |permit, cancel, send| {
            scan_project(permit, &scan_root, scan_seed, cancel, send);
        }));
        true
    }

    pub(super) fn ready_for(&self, path: &Path) -> bool {
        self.preview_path.as_deref() == Some(path)
    }

    pub(super) fn refresh(&mut self) {
        self.status = None;
        self.pending_accept = false;
        self.filter_job = None;
        self.selected = 0;
        if self.query.trim().is_empty() && self.candidates.len() <= 64 {
            self.matches.clear();
            self.matches.extend(0..self.candidates.len());
            self.filter_pending_replace = false;
            return;
        }
        self.filter_pending_replace = true;
        self.start_filter(0);
    }

    fn start_filter(&mut self, from: usize) {
        let query = self.query.clone();
        let labels = self.search_labels.clone();
        let index = self.index.clone();
        self.filter_end = self.candidates.len();
        self.filter_job = Some(StreamJob::spawn(move |permit, cancel, send| {
            filter_in_batches(
                permit,
                &query,
                &labels,
                index.as_deref(),
                from,
                cancel,
                send,
            );
        }));
    }

    fn start_index(&mut self) {
        let labels = self.search_labels.clone();
        self.index_job = Some(StreamJob::spawn(move |_permit, cancel, send| {
            if let Some(index) = CharIndex::build(labels, cancel) {
                let _ = send.send(Arc::new(index));
            }
        }));
    }

    pub(super) fn poll_index(&mut self) {
        let Some(job) = &self.index_job else { return };
        match job.try_recv() {
            Ok(index) => {
                self.index = Some(index);
                self.index_job = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => self.index_job = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    pub(super) fn poll_filter(&mut self) -> bool {
        let Some(job) = &self.filter_job else {
            return false;
        };
        let mut changed = false;
        let mut done = false;
        for _ in 0..8 {
            match job.try_recv() {
                Ok(FilterUpdate::Batch(batch)) => {
                    let replacing = self.filter_pending_replace;
                    let before = self.matches.len();
                    if self.filter_pending_replace {
                        self.matches.clear();
                        self.filter_pending_replace = false;
                    }
                    self.matches.extend(batch);
                    changed |= replacing || before < 64 || self.selected + 64 >= before;
                }
                Ok(FilterUpdate::Done) | Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if done {
            self.filter_job = None;
            if self.filter_end < self.candidates.len() {
                self.start_filter(self.filter_end);
            } else if self.scan_job.is_none() && self.filter_pending_replace {
                self.matches.clear();
                self.filter_pending_replace = false;
            }
            changed = true;
        }
        changed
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

    fn label(&self, path: &Path) -> String {
        if path == Path::new(MESSAGES_PATH) {
            return "*Messages*".to_owned();
        }
        display_home_path(path.strip_prefix(&self.root).unwrap_or(path))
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
        messages: &str,
    ) -> io::Result<()> {
        let Some(path) = self.selected_path().map(Path::to_owned) else {
            return Ok(());
        };
        if path == self.original_path {
            self.restore(app, source_view, stage_rx);
            self.adjust_viewport(app, source_view);
            return Ok(());
        }
        if self.preview_path.as_deref() == Some(&path) {
            return Ok(());
        }
        if self.requested_path.as_deref() == Some(&path) {
            return Ok(());
        }
        self.pending_accept = false;
        let width = app.width;
        let height = app.height;
        let message_text = (path == Path::new(MESSAGES_PATH)).then(|| message_log_source(messages));
        let worker_path = path.clone();
        self.pending_preview = Some(WorkerJob::spawn("File preview", move |permit| {
            load_preview(permit, worker_path, message_text, width, height)
        }));
        self.requested_path = Some(path);
        self.status = None;
        self.adjust_viewport(app, source_view);
        Ok(())
    }

    pub(super) fn poll_preview(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
    ) -> Option<bool> {
        let result = self.pending_preview.as_ref()?.poll()?;
        self.pending_preview = None;
        let requested_path = self.requested_path.take();
        let loaded = match result {
            Ok(loaded) if self.selected_path() == Some(loaded.path.as_path()) => loaded,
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
            let path = loaded.path;
            let width = app.width;
            let height = app.height;
            let worker_path = path.clone();
            self.pending_preview = Some(WorkerJob::spawn("File preview", move |permit| {
                load_preview(permit, worker_path, None, width, height)
            }));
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
        if self.origin.is_none() {
            self.origin = Some(PickerOrigin {
                app: std::mem::replace(app, next_app),
                source_view: std::mem::replace(source_view, next_source),
                stage_rx: stage_rx.take(),
            });
        } else {
            *app = next_app;
            *source_view = next_source;
        }
        self.preview_path = Some(loaded.path);
        self.preview_source = loaded.contents;
        self.status = None;
        self.adjust_viewport(app, source_view);
        Some(std::mem::take(&mut self.pending_accept))
    }

    pub(super) fn restore(
        &mut self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        stage_rx: &mut Option<mpsc::Receiver<App>>,
    ) {
        if let Some(origin) = self.origin.take() {
            *app = origin.app;
            *source_view = origin.source_view;
            *stage_rx = origin.stage_rx;
        }
        self.preview_path = None;
        self.preview_source = None;
        self.pending_preview = None;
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
                    app.header_rows(),
                    app.viewport_height(),
                )
            },
            SourceView::panel_geometry,
        );
        let rows = self.visible_candidate_rows(height);
        let panel = PanelRows::after_viewport(body_start, viewport, height);
        let name = self.root.file_name().unwrap_or_default().to_string_lossy();
        let scope = match (self.kind, width < 64) {
            (PickerKind::ProjectFiles, true) => format!("Find file ({name})"),
            (PickerKind::ProjectFiles, false) => format!(
                "Find file {}",
                compact_path_label(&display_home_path(&self.root), width / 3)
            ),
            (PickerKind::MarkedBuffers, _) => "Buffers".to_owned(),
        };
        let count = super::search_ui::selection_counter(
            if self.matches.is_empty() {
                0
            } else {
                self.selected + 1
            },
            (self.scan_job.is_none() && self.filter_job.is_none() && !self.filter_pending_replace)
                .then_some(self.matches.len()),
        );
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{count}  {scope}:\x1b[0m {}",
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
            let full_label = self.label(path);
            let label = compact_path_label(
                &full_label,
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
        let contents = OutlineDocument::from_source(ViewKind::of(&path), &raw, &path).into_owned();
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
        view.wait_for_first_viewport(permit, std::time::Duration::from_secs(14))?;
        (App::new("", &path, width, height), Some(view), None)
    };
    Ok(LoadedPreview {
        path,
        app,
        source_view,
        contents,
    })
}

fn message_log_source(messages: &str) -> String {
    messages
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            let level = if lower.contains("failed")
                || lower.contains("error")
                || lower.starts_with("could not")
                || lower.starts_with("cannot ")
            {
                "ERROR"
            } else {
                "INFO "
            };
            format!("{level}  {line}")
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn scan_project(
    _permit: &WorkerPermit,
    root: &Path,
    seed: Vec<PathBuf>,
    cancel: &AtomicBool,
    send: mpsc::SyncSender<ScanUpdate>,
) {
    let mut seen: HashSet<PathBuf> = seed.into_iter().collect();
    let mut batch = Vec::new();
    let mut first_batch = true;
    let mut last_send = std::time::Instant::now();
    let mut emit = |path: PathBuf| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if !known_junk(&path) && seen.insert(path.clone()) {
            batch.push((path.clone(), search_label(root, &path)));
            let limit = if first_batch { 32 } else { 1024 };
            if batch.len() >= limit || last_send.elapsed() >= std::time::Duration::from_millis(8) {
                if send
                    .send(ScanUpdate::Batch(std::mem::take(&mut batch)))
                    .is_err()
                {
                    return false;
                }
                first_batch = false;
                last_send = std::time::Instant::now();
            }
        }
        true
    };
    if let Err(error) = walk_files(root, root, cancel, &mut emit) {
        let _ = send.send(ScanUpdate::Error(error));
        return;
    }
    let include_file = root.join(".fzfxinclude");
    if include_file.is_file() {
        let source = match std::fs::read_to_string(&include_file) {
            Ok(source) => source,
            Err(error) => {
                let _ = send.send(ScanUpdate::Error(format!(
                    "Could not read {}: {error}",
                    include_file.display()
                )));
                return;
            }
        };
        let include_paths: Vec<PathBuf> = source
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(PathBuf::from)
            .filter(|path| root.join(path).exists())
            .collect();
        if !include_paths.is_empty() {
            for path in include_paths {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(error) = walk_files_parallel(root, &root.join(path), cancel, &mut emit) {
                    let _ = send.send(ScanUpdate::Error(error));
                    return;
                }
            }
        }
    }
    if !batch.is_empty() && send.send(ScanUpdate::Batch(batch)).is_err() {
        return;
    }
    let _ = send.send(ScanUpdate::Done);
}

fn walk_files(
    root: &Path,
    start: &Path,
    cancel: &AtomicBool,
    on_file: &mut impl FnMut(PathBuf) -> bool,
) -> Result<(), String> {
    let mut builder = WalkBuilder::new(start);
    builder.hidden(false);
    builder.filter_entry({
        let root = root.to_owned();
        move |entry| !known_junk(entry.path().strip_prefix(&root).unwrap_or(entry.path()))
    });
    let mut files = 0;
    let mut first_error = None;
    for result in builder.build() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        match result {
            Ok(entry) => {
                let file_type = entry.file_type();
                if file_type.is_some_and(|kind| kind.is_file())
                    || file_type.is_some_and(|kind| kind.is_symlink()) && entry.path().is_file()
                {
                    files += 1;
                    if !on_file(entry.into_path()) {
                        return Ok(());
                    }
                }
            }
            Err(error) => {
                first_error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    if files == 0 {
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(())
}

struct ParallelWalkBatch {
    send: mpsc::SyncSender<Result<Vec<PathBuf>, String>>,
    paths: Vec<PathBuf>,
    limit: usize,
}

impl ParallelWalkBatch {
    fn push(&mut self, path: PathBuf) -> bool {
        self.paths.push(path);
        if self.paths.len() < self.limit {
            return true;
        }
        self.limit = 128;
        self.flush()
    }

    fn flush(&mut self) -> bool {
        self.paths.is_empty() || self.send.send(Ok(std::mem::take(&mut self.paths))).is_ok()
    }
}

impl Drop for ParallelWalkBatch {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

fn walk_files_parallel(
    root: &Path,
    start: &Path,
    cancel: &AtomicBool,
    on_file: &mut impl FnMut(PathBuf) -> bool,
) -> Result<(), String> {
    let mut builder = WalkBuilder::new(start);
    builder.hidden(false).follow_links(true).threads(8);
    builder.filter_entry({
        let root = root.to_owned();
        move |entry| !known_junk(entry.path().strip_prefix(&root).unwrap_or(entry.path()))
    });
    let (send, recv) = mpsc::sync_channel::<Result<Vec<PathBuf>, String>>(16);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            builder.build_parallel().run(|| {
                let send = send.clone();
                let mut batch = ParallelWalkBatch {
                    send,
                    paths: Vec::with_capacity(128),
                    limit: 32,
                };
                Box::new(move |result: Result<ignore::DirEntry, ignore::Error>| {
                    if cancel.load(Ordering::Relaxed) {
                        return WalkState::Quit;
                    }
                    match result {
                        Ok(entry) => {
                            let file_type = entry.file_type();
                            if (file_type.is_some_and(|kind| kind.is_file())
                                || file_type.is_some_and(|kind| kind.is_symlink())
                                    && entry.path().is_file())
                                && !batch.push(entry.into_path())
                            {
                                return WalkState::Quit;
                            }
                        }
                        Err(error) => {
                            if batch.send.send(Err(error.to_string())).is_err() {
                                return WalkState::Quit;
                            }
                        }
                    }
                    WalkState::Continue
                })
            });
        });
        let mut files = 0;
        let mut first_error = None;
        while let Ok(update) = recv.recv() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            match update {
                Ok(paths) => {
                    files += paths.len();
                    for path in paths {
                        if !on_file(path) {
                            return Ok(());
                        }
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if files == 0 {
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::{color_directory_segments, message_log_source, FilePicker};
    use crate::tui::{split_frame_rows, strip_ansi, App, PanelRows};
    use std::{
        fs,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    fn finish_filter(picker: &mut FilePicker) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while picker.filter_job.is_some() {
            picker.poll_filter();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn finish_scan(picker: &mut FilePicker) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while picker.scan_job.is_some() {
            picker.poll_scan();
            picker.poll_filter();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        finish_filter(picker);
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
        finish_filter(&mut picker);
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(recent.as_path()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restoring_original_preview_keeps_picker_rows_visible() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ov-picker-restore-{unique}.org"));
        fs::write(&path, "* Original\n").unwrap();
        let mut picker = FilePicker::marked_buffers(&path, std::slice::from_ref(&path));
        let mut app = App::new("* Original\n", &path, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        picker.adjust_viewport(&mut app, &mut source_view);
        picker.query = " ".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        assert!(app.picker_rows.is_some());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_new_query_discards_batches_from_the_previous_filter() {
        let mut picker = FilePicker::marked_buffers(Path::new("note.org"), &[]);
        picker.candidates = (0..8_000)
            .map(|index| PathBuf::from(format!("/tmp/alpha-{index:05}.org")))
            .collect();
        picker.search_labels = vec![std::sync::Arc::new(
            picker
                .candidates
                .iter()
                .map(|path| super::search_label(&picker.root, path))
                .collect(),
        )];
        picker.query = "alpha".to_owned();
        picker.refresh();
        picker.query = "unmatched".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        assert_eq!(picker.match_count(), 0);
        picker.query = "alpha".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        assert_eq!(picker.match_count(), 8_000);
    }

    #[test]
    fn large_filter_sends_ordered_result_batches() {
        let labels: Vec<_> = (0..5_000)
            .map(|index| {
                super::search_label(
                    Path::new("/tmp"),
                    Path::new(&format!("/tmp/alpha-{index:05}.org")),
                )
            })
            .collect();
        let labels = vec![std::sync::Arc::new(labels)];
        let job = super::StreamJob::spawn(move |permit, cancel, send| {
            super::filter_in_batches(permit, "alpha", &labels, None, 0, cancel, send);
        });
        let mut batches = 0;
        let mut indices = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match job.try_recv() {
                Ok(super::FilterUpdate::Batch(batch)) => {
                    batches += 1;
                    indices.extend(batch);
                }
                Ok(super::FilterUpdate::Done) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("filter worker stopped"),
            }
        }
        assert!(batches > 1);
        assert_eq!(indices, (0..5_000).collect::<Vec<_>>());
    }

    #[test]
    fn character_index_intersects_terms_without_changing_match_order() {
        let labels = vec![std::sync::Arc::new(
            [
                "alpha.rs",
                "alpha-beta.rs",
                "beta-alpha.py",
                "beta.rs",
                "αlpha-beta.org",
            ]
            .iter()
            .map(|name| super::search_label(Path::new("/tmp"), &Path::new("/tmp").join(name)))
            .collect(),
        )];
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let index = std::sync::Arc::new(super::CharIndex::build(labels.clone(), &cancel).unwrap());
        let collect = |indexed: bool| {
            let labels = labels.clone();
            let index = index.clone();
            let job = super::StreamJob::spawn(move |permit, cancel, send| {
                super::filter_in_batches(
                    permit,
                    "alpha beta",
                    &labels,
                    indexed.then_some(index.as_ref()),
                    0,
                    cancel,
                    send,
                );
            });
            let mut rows = Vec::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                match job.try_recv() {
                    Ok(super::FilterUpdate::Batch(batch)) => rows.extend(batch),
                    Ok(super::FilterUpdate::Done) => break,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("filter stopped"),
                }
            }
            rows
        };
        assert_eq!(collect(true), collect(false));
        assert_eq!(collect(true), vec![1, 2]);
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
        finish_scan(&mut picker);
        assert!(picker.status.is_none(), "{:?}", picker.status);
        assert!(picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/review.org")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tall_file_picker_uses_up_to_half_the_screen() {
        let mut picker = FilePicker::messages(Path::new("note.org"));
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
        finish_filter(&mut picker);
        assert_eq!(picker.match_count(), 0);
        picker.query = "messages".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        assert_eq!(picker.match_count(), 0);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn messages_use_log_levels_and_stay_out_of_buffer_search() {
        assert_eq!(
            message_log_source("Opened note.org\nCould not open missing.org\nLink failed: missing"),
            "INFO   Opened note.org\nERROR  Could not open missing.org\nERROR  Link failed: missing"
        );
        let picker = FilePicker::marked_buffers(Path::new("note.org"), &[]);
        assert_eq!(picker.match_count(), 0);
        let messages = FilePicker::messages(Path::new("note.org"));
        assert_eq!(messages.match_count(), 1);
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
        finish_filter(&mut picker);
        let mut app = App::new("* Origin\n", &origin, 80, 24);
        let mut source_view = None;
        let mut stage_rx = None;
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx)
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
        finish_filter(&mut picker);
        let mut app = App::new("* Origin\n", &origin, 80, 12);
        let mut source_view = None;
        let mut stage_rx = None;
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        assert!(source_view.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx)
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
        fs::create_dir_all(root.join("notes/scratch")).unwrap();
        fs::write(
            root.join(".gitignore"),
            "ignored.py\nnotes/\nnotes/parent-ignored.org\n",
        )
        .unwrap();
        fs::write(root.join(".ignore"), "ignored-by-ignore.rs\n").unwrap();
        fs::write(root.join("notes/.gitignore"), "scratch/\n").unwrap();
        fs::write(root.join("notes/.ignore"), "draft.org\n").unwrap();
        fs::write(
            root.join(".fzfxinclude"),
            "# Include project notes\nnotes\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("notes/plan.org"), "* Plan\n").unwrap();
        fs::write(root.join("notes/parent-ignored.org"), "* Ignore me too\n").unwrap();
        fs::write(root.join("notes/draft.org"), "* Ignore this draft\n").unwrap();
        fs::write(root.join("notes/scratch/ignored.org"), "* Ignore me\n").unwrap();
        fs::write(root.join("notes/cache.pyc"), b"\0bytecode").unwrap();
        fs::write(root.join("ignored.py"), "print('ignored')\n").unwrap();
        fs::write(root.join("ignored-by-ignore.rs"), "fn ignored() {}\n").unwrap();
        fs::write(root.join("picture.PNG"), b"\x89PNG").unwrap();
        fs::write(root.join("cache.pyc"), b"\0bytecode").unwrap();
        fs::write(root.join("__pycache__/module.pyc"), b"\0bytecode").unwrap();
        let mut picker = FilePicker::from_directory(&root);
        finish_scan(&mut picker);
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
            .any(|path| path.ends_with("notes/scratch/ignored.org")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/parent-ignored.org")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("notes/draft.org")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("ignored.py")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("ignored-by-ignore.rs")));
        assert!(!picker
            .candidates
            .iter()
            .any(|path| path.ends_with("picture.PNG")));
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
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx)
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
        picker.query = "one.md".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        picker.query = "two.md".to_owned();
        picker.refresh();
        finish_filter(&mut picker);
        picker
            .preview(&mut app, &mut source_view, &mut stage_rx, "")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while picker
            .poll_preview(&mut app, &mut source_view, &mut stage_rx)
            .is_none()
        {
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
        let panel = PanelRows::after_viewport(app.header_rows(), app.viewport_height(), 20);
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
        let panel = PanelRows::after_viewport(app.header_rows(), app.viewport_height(), 20);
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
        finish_filter(&mut picker);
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
}
