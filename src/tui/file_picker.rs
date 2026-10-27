//! Project file completion with bounded preview work.

mod release;

use super::async_open::{Ended, WorkerJob, WorkerPermit};
use super::label::{color_directory_segments_into, compact_path_label, compact_path_label_into};
use super::navigation::{BufferKey, Navigation};
use super::preview::{Landing, Preview, PreviewOptions, Target};
use super::visit_ring::{RingEntry, VisitRing};
use super::window::{FrameLayout, IconLabelRequest, LocationScope, ResponsivePolicy};
use super::{
    canvas::Canvas,
    search_ui::{
        begin_result, draw_query_prompt, end_result, match_patch, MenuInteraction, SearchSelection,
    },
    visible_width, Orderless, SEARCH_PROMPT_STYLE,
};
use super::{search_ui, source_view, ScreenSize, ViewCommand};
use crate::document::project_root;
use crate::file_link::map_path;
use crate::mode::{mode_for, SessionData};
use crate::paths::display_home_path;
use crate::platform::ffi::OsStrExt;
use crossterm::event::{Event, KeyEventKind};
use std::{
    cell::RefCell,
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The whole project scan, both `rg` runs together, stops at this deadline.
const SCAN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
use crate::paths::JUNK_DIRECTORIES;

/// Whether `path` names a generated or cache file, or has a hidden extension. Callers pass the path
/// relative to the picker root, so a root inside a directory named like a
/// cache (such as `…/target/proj`) still lists its files.
fn known_junk(path: &Path) -> bool {
    path.components().any(|part| {
        JUNK_DIRECTORIES
            .iter()
            .any(|directory| part.as_os_str() == *directory)
    }) || path
        .extension()
        .is_some_and(crate::mode::is_hidden_extension)
}

/// Cached raw relative-path facts used to rank project candidates.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct CandidateRank {
    directory_depth: usize,
    relative_path_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateSource {
    Existing(usize),
    Discovered(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RankedCandidate {
    rank: CandidateRank,
    ordinal: usize,
    source: CandidateSource,
}

fn candidate_rank(relative: &Path) -> CandidateRank {
    CandidateRank {
        directory_depth: relative
            .parent()
            .map_or(0, |directory| directory.components().count()),
        relative_path_bytes: relative.as_os_str().as_bytes().len(),
    }
}

/// Prepare a candidate's display label and order facts from one root-relative
/// path calculation. Filtering itself only uses the cached label and rank.
fn candidate_facts(root: &Path, path: &Path) -> (String, CandidateRank) {
    let relative = path.strip_prefix(root).unwrap_or(path);
    candidate_facts_for_relative(path, relative)
}

fn candidate_facts_for_relative(path: &Path, relative: &Path) -> (String, CandidateRank) {
    let rank = candidate_rank(relative);
    (candidate_label_for_relative(path, relative), rank)
}

/// Merge already-cached and worker-discovered ranks into the file sort order.
/// The ordinal keeps ties deterministic across the existing/discovered split.
/// Check cancellation rather than the expired command deadline so a timed-out
/// listing can still publish its complete entries during the worker grace period.
fn ranked_order(
    permit: &WorkerPermit,
    existing: &[CandidateRank],
    discovered: &[CandidateRank],
) -> Result<Vec<CandidateSource>, String> {
    let mut ranked = Vec::with_capacity(existing.len() + discovered.len());
    for (index, rank) in existing.iter().copied().enumerate() {
        if index % 256 == 0 && permit.cancelled() {
            return Err("cancelled".to_owned());
        }
        ranked.push(RankedCandidate {
            rank,
            ordinal: index,
            source: CandidateSource::Existing(index),
        });
    }
    for (index, rank) in discovered.iter().copied().enumerate() {
        if index % 256 == 0 && permit.cancelled() {
            return Err("cancelled".to_owned());
        }
        ranked.push(RankedCandidate {
            rank,
            ordinal: existing.len() + index,
            source: CandidateSource::Discovered(index),
        });
    }
    if permit.cancelled() {
        return Err("cancelled".to_owned());
    }
    ranked.sort_unstable_by_key(|candidate| (candidate.rank, candidate.ordinal));
    if permit.cancelled() {
        return Err("cancelled".to_owned());
    }
    let mut order = Vec::with_capacity(ranked.len());
    for (index, candidate) in ranked.into_iter().enumerate() {
        if index % 256 == 0 && permit.cancelled() {
            return Err("cancelled".to_owned());
        }
        order.push(candidate.source);
    }
    Ok(order)
}

#[derive(Clone, Copy)]
enum PickerKind {
    ProjectFiles,
    MarkedBuffers,
}

pub(super) type PickerOrigin = super::navigation::DisplayedParts;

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

/// The picker's existing initial-root sidecar remains a synchronous startup
/// query until its root and provisional candidates can be prepared together
/// by a worker. Link activation uses the permit-required resolver instead.
fn picker_related_alt_root(current: &Path) -> Option<PathBuf> {
    let absolute = if current.is_absolute() {
        current.to_owned()
    } else {
        std::env::current_dir().unwrap_or_default().join(current)
    };
    let nearest = absolute
        .ancestors()
        .find(|candidate| {
            candidate.join(".git").exists()
                || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
        })
        .or_else(|| absolute.parent())
        .unwrap_or(&absolute);
    let outermost = absolute
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .filter(|ancestor| ancestor.join(".git").exists())
        .last()
        .unwrap_or(nearest);
    for directory in absolute.parent().into_iter().flat_map(Path::ancestors) {
        let file = directory.join(".ov-related-map");
        if file
            .metadata()
            .is_ok_and(|metadata| metadata.len() <= 64 * 1024)
        {
            let contents = std::fs::read_to_string(file).unwrap_or_default();
            for line in contents.lines().map(str::trim) {
                if let Some(path) = line
                    .strip_prefix("alt-root:")
                    .and_then(|value| map_path(directory, value))
                    .filter(|path| path.is_dir())
                {
                    return Some(path);
                }
            }
        }
        if directory == outermost {
            break;
        }
    }
    None
}

pub(super) struct FilePicker {
    kind: PickerKind,
    root: PathBuf,
    /// The remembered invocation and project endpoints for this picker.
    root_policy: super::root_policy::RootPolicy,
    candidates: Vec<PathBuf>,
    /// Display label of each candidate, computed once per candidate and root.
    labels: Vec<String>,
    /// Relative-path sort keys, aligned with `candidates` and `labels`.
    candidate_ranks: Vec<CandidateRank>,
    /// Candidate indices ordered for nonempty project-file queries. The scan
    /// worker replaces its valid provisional listing order with the ranked order.
    ranked_candidates: Vec<usize>,
    matches: Vec<usize>,
    pub(super) selected: usize,
    /// An explicit user or root-history choice should survive scan updates.
    selection_explicit: bool,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    scan_job: Option<WorkerJob<ScanResult>>,
    /// Lifetime fence shared with every scan, including superseded work.
    release_ticket: Option<release::Ticket>,
    /// Whether the listing includes hidden files and folders: by default
    /// only for a root inside a project, where dot files are part of it.
    show_hidden: bool,
    /// The user's `M-h` choice, which a new root keeps; without one each
    /// root decides for itself.
    hidden_choice: Option<bool>,
    /// The selection's preview in the window.
    pub(super) preview: Preview,
    /// Why the last project scan may be incomplete, or why `M-.` stayed put.
    /// Kept apart from the preview's error, which the next preview replaces,
    /// so it stays visible until the next scan.
    scan_notice: Option<String>,
    /// The roots this picker searched from, for `C-<up>` and `C-<down>`.
    roots: VisitRing<RootVisit, MAX_ROOT_VISITS>,
    /// The file a root change asked to select, which the listing did not
    /// hold yet: the next scan selects it.
    wanted_selection: Option<WantedSelection>,
    /// What a frame reuses instead of rebuilding: the scope label and the
    /// storage that row and prompt text are written into.
    draw_cache: RefCell<DrawCache>,
}

/// The scope label with the inputs it was built from, and the buffers a
/// frame fills, so a warm frame allocates none of them. The label depends
/// on the root (and `$HOME`, which the process never changes), the screen
/// width and the hidden toggle, and is rebuilt only when one of those
/// differs from the key.
#[derive(Default)]
struct DrawCache {
    /// The key of `scope`; `None` until the first frame.
    key: Option<(PathBuf, usize, bool)>,
    scope: String,
    prompt: String,
    /// The compacted row label, then the same text coloured by directory.
    label: String,
    styled: String,
    ranges: Vec<(usize, usize)>,
}

/// How many roots the picker's root history keeps; older ones drop out.
/// Each entry holds a directory, a query and a selected path, never a
/// listing.
const MAX_ROOT_VISITS: usize = 32;

impl Drop for FilePicker {
    fn drop(&mut self) {
        let Some(ticket) = self.release_ticket.take() else {
            return;
        };
        // Leave preview/navigation teardown with its normal UI owner. The
        // listing and queued scan result can be large and retire together.
        let listing = (
            std::mem::take(&mut self.candidates),
            std::mem::take(&mut self.labels),
            std::mem::take(&mut self.candidate_ranks),
            std::mem::take(&mut self.ranked_candidates),
            std::mem::take(&mut self.matches),
            self.scan_job.take(),
        );
        release::retire(listing, ticket);
    }
}

/// Whether a root change is a new search, which the root history records
/// first, or a step through that history, which keeps its order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootChange {
    New,
    Step,
    Fresh,
}

/// A selection waiting for the scan: `path`, as long as the selection is
/// still `landed`, where the root change left it.
struct WantedSelection {
    path: PathBuf,
    landed: Option<PathBuf>,
}

impl RingEntry for RootVisit {
    type Key = PathBuf;
    fn key(&self) -> PathBuf {
        self.root.clone()
    }
    fn is(&self, root: &PathBuf) -> bool {
        self.root == *root
    }
}

/// A search the picker shows: the root it lists from, the query typed
/// there and the selected file.
#[derive(Clone)]
struct RootVisit {
    root: PathBuf,
    query: String,
    /// Byte offset of the cursor in `query`.
    input_cursor: usize,
    selected: Option<PathBuf>,
}

/// The candidates as a selection; the page keys move it a whole page.
impl SearchSelection for FilePicker {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
    /// A moving selection drops an `Enter` waiting for the preview and the
    /// previous preview's error.
    fn selection_key(&mut self) {
        self.selection_explicit = true;
        self.preview.pending_accept = false;
        self.preview.error = None;
    }
}

impl MenuInteraction for FilePicker {
    fn query_input(&mut self) -> (&mut String, &mut usize) {
        (&mut self.query, &mut self.input_cursor)
    }
    fn refresh_menu(&mut self) {
        self.refresh();
    }
    fn endpoint_intent(&mut self) {
        if self.match_count() > 0 {
            self.selection_explicit = true;
        }
    }
}

impl FilePicker {
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// An external directory choice starts a fresh search and new endpoints.
    pub(super) fn jump_to(&mut self, root: PathBuf, policy: super::root_policy::RootPolicy) {
        self.root_policy = policy;
        self.change_root(
            RootVisit {
                root,
                query: String::new(),
                input_cursor: 0,
                selected: None,
            },
            RootChange::Fresh,
        );
    }

    /// Handles one input while the picker is open: a directory command,
    /// query and selection edits, previews, and accepting or cancelling.
    /// Previews and an accepted file go through `nav`; the caller keeps the
    /// picker open on `Keep` and applies the other actions.
    #[cfg(test)]
    pub(super) fn handle(
        &mut self,
        input: Event,
        command: Option<ViewCommand>,
        nav: &mut Navigation,
        session: &SessionData,
        screen: ScreenSize,
        presented_layout: FrameLayout,
    ) -> Action {
        let command =
            command.or_else(|| search_ui::menu_test_command(super::keymap::Mode::FindFile, &input));
        self.handle_command(input, command, nav, session, screen, presented_layout)
    }

    pub(super) fn handle_command(
        &mut self,
        input: Event,
        command: Option<ViewCommand>,
        nav: &mut Navigation,
        session: &SessionData,
        screen: ScreenSize,
        presented_layout: FrameLayout,
    ) -> Action {
        if let (Some(ViewCommand::InputSelfInsert), Event::Paste(text)) = (command, &input) {
            let changed = search_ui::SearchSession::insert_query(
                &mut self.query,
                &mut self.input_cursor,
                Some(search_ui::QueryInsertion::Paste(text)),
            ) == source_view::QueryEdit::Changed;
            if changed {
                self.refresh();
                self.show_selection(nav, session, screen.height);
            }
            return Action::Keep;
        }
        if let Some(command) = command.filter(|command| {
            matches!(
                command,
                ViewCommand::FindFileParentDirectory
                    | ViewCommand::FindFileChildDirectory(_)
                    | ViewCommand::FindFileAnchorDirectory
                    | ViewCommand::FindFileToggleRoot
                    | ViewCommand::FindFileToggleHidden
                    | ViewCommand::FindFilePreviousRoot
                    | ViewCommand::FindFileNextRoot
            )
        }) {
            let changed = match command {
                ViewCommand::FindFileParentDirectory => self.parent_directory(),
                ViewCommand::FindFileChildDirectory(levels) => {
                    self.selected_child_directory(levels.into())
                }
                ViewCommand::FindFileAnchorDirectory => self.selected_directory(),
                ViewCommand::FindFileToggleRoot => match self.toggle_root() {
                    Ok(changed) => changed,
                    Err(message) => {
                        // The picker's own echo line, which it draws.
                        self.scan_notice = Some(message);
                        false
                    }
                },
                ViewCommand::FindFileToggleHidden => self.toggle_hidden(),
                ViewCommand::FindFilePreviousRoot => self.step_root(true),
                ViewCommand::FindFileNextRoot => self.step_root(false),
                _ => false,
            };
            if changed {
                self.show_selection(nav, session, screen.height);
            }
            return Action::Keep;
        }
        let mut changed = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(
                    command,
                    self.visible_candidate_rows(screen.height),
                ) {
                    A::Cancel => {
                        if nav.shows_transient() {
                            return Action::Quit;
                        }
                        self.preview.restore(nav);
                        return Action::Closed;
                    }
                    A::Accept => {
                        let Some(path) = self.selected_path().map(Path::to_owned) else {
                            search_ui::report_no_match(nav);
                            return Action::Keep;
                        };
                        self.selection_explicit = true;
                        self.show_selection(nav, session, screen.height);
                        if !self.preview.ready_for(&(path, None)) {
                            self.preview.pending_accept = true;
                            return Action::Keep;
                        }
                        let new_root = nav
                            .shows_transient()
                            .then(|| self.selected_path().map(Path::to_owned))
                            .flatten();
                        let Some((key, buffer)) = self.preview.accept(nav) else {
                            return Action::Closed;
                        };
                        nav.accept_picked(key, buffer);
                        // The event loop logs the switch as an open.
                        return Action::Accepted { new_root };
                    }
                    action => changed = self.apply_menu_action(action, key),
                }
            }
            Event::Mouse(mouse) => {
                let panel = presented_layout.frame_panel();
                changed = self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    self.candidate_row_start(panel.candidates.y),
                    panel.candidates.height,
                );
                if changed {
                    self.selection_key();
                }
            }
            Event::Resize(width, height) => {
                self.preview.resize(
                    nav,
                    width as usize,
                    height as usize,
                    self.panel_rows(height as usize),
                );
                changed = true;
            }
            _ => {}
        }
        if changed {
            self.show_selection(nav, session, screen.height);
        }
        Action::Keep
    }

    /// Preview the selection, leaving room for the picker below it.
    pub(super) fn show_selection(
        &mut self,
        nav: &mut Navigation,
        session: &SessionData,
        height: usize,
    ) {
        self.preview.set_picker_rows(nav, self.panel_rows(height));
        let Some(path) = self.selected_path().map(Path::to_owned) else {
            self.preview.clear(nav);
            return;
        };
        // A generated buffer, such as `*log*`, has no file: its mode's
        // generator makes the text the preview copies, at the data version
        // the shown buffer then keeps, and it opens at its end when its
        // newest data is there.
        let generator = mode_for(&path).generator();
        let text = generator.map(|generator| {
            nav.note_generated(&path, generator.version(session));
            Arc::new(generator.content(session))
        });
        let landing = if generator.is_some_and(|generator| generator.opens_at_end()) {
            Landing::End
        } else {
            Landing::Start
        };
        self.preview.select(
            Target {
                key: (path, None),
                landing,
                text,
                preparation: None,
                search: None,
            },
            nav,
        );
    }

    /// Find file from `current`, listing `recent` first; `origin` is the
    /// buffer on screen.
    #[cfg(test)]
    pub(super) fn new(current: &Path, recent: &[PathBuf], origin: BufferKey) -> Self {
        Self::with_navigation(current, recent, origin, None)
    }

    pub(super) fn with_navigation(
        current: &Path,
        recent: &[PathBuf],
        origin: BufferKey,
        navigation: Option<&crate::resource::NavigationContext>,
    ) -> Self {
        Self::starting_at(current, recent, origin, None, navigation)
    }

    /// A picker for the buffer `current`, searching from `root` when given
    /// and otherwise from the related-files root or project root.
    fn starting_at(
        current: &Path,
        recent: &[PathBuf],
        origin: BufferKey,
        root: Option<PathBuf>,
        navigation: Option<&crate::resource::NavigationContext>,
    ) -> Self {
        let root_policy = super::root_policy::RootPolicy::resolve(current, navigation, |path| {
            Ok::<_, std::convert::Infallible>(project_root(path))
        })
        .expect("infallible root discovery");
        let root = root
            .or_else(|| navigation.map(|context| context.search_root().to_owned()))
            .or_else(|| picker_related_alt_root(current))
            .or_else(|| root_policy.project_root.clone())
            .or_else(|| current.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        let mut candidates = Vec::new();
        let mut labels = Vec::new();
        let mut candidate_ranks = Vec::new();
        let mut seen = HashSet::new();
        for path in std::iter::once(current).chain(recent.iter().map(PathBuf::as_path)) {
            if !path.is_file() {
                continue;
            }
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            if known_junk(relative) || !seen.insert(path.to_owned()) {
                continue;
            }
            let (label, rank) = candidate_facts_for_relative(path, relative);
            candidates.push(path.to_owned());
            labels.push(label);
            candidate_ranks.push(rank);
        }
        let matches = (0..candidates.len()).collect();
        let show_hidden = hidden_by_default(&root);
        let ranked_candidates = (0..candidates.len()).collect();
        let release_ticket = Some(release::Ticket::new());
        let scan_job = spawn_scan(&root, show_hidden, &candidate_ranks, release_ticket.clone());
        let mut roots = VisitRing::default();
        roots.push_oldest(RootVisit {
            root: root.clone(),
            query: String::new(),
            input_cursor: 0,
            selected: None,
        });
        Self {
            kind: PickerKind::ProjectFiles,
            root,
            root_policy,
            labels,
            candidates,
            candidate_ranks,
            ranked_candidates,
            matches,
            selected: 0,
            selection_explicit: false,
            query: String::new(),
            input_cursor: 0,
            scan_job: Some(scan_job),
            release_ticket,
            show_hidden,
            hidden_choice: None,
            preview: Preview::new(PreviewOptions::FIND_FILE, origin),
            scan_notice: None,
            roots,
            wanted_selection: None,
            draw_cache: RefCell::default(),
        }
    }

    /// Construct a picker at an explicit root for adapter contract tests.
    #[cfg(test)]
    pub(super) fn from_directory(directory: &Path, origin: BufferKey) -> Self {
        Self::starting_at(
            &directory.join(crate::mode::LAUNCHER_NAME),
            &[],
            origin,
            Some(directory.to_owned()),
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn marked_buffers(current: &Path, marks: &[PathBuf], origin: BufferKey) -> Self {
        Self::marked_buffers_with_navigation(current, marks, origin, None)
    }

    pub(super) fn marked_buffers_with_navigation(
        current: &Path,
        marks: &[PathBuf],
        origin: BufferKey,
        navigation: Option<&crate::resource::NavigationContext>,
    ) -> Self {
        let mut root_policy =
            super::root_policy::RootPolicy::resolve(current, navigation, |path| {
                Ok::<_, std::convert::Infallible>(project_root(path))
            })
            .expect("infallible root discovery");
        if navigation.is_none() {
            root_policy.invocation_directory = current
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_owned);
        }
        let root = root_policy.initial_root().to_owned();
        let candidates = buffer_candidates(marks);
        let matches = (0..candidates.len()).collect();
        let labels = candidates
            .iter()
            .map(|path| candidate_label(&root, path))
            .collect();
        Self {
            kind: PickerKind::MarkedBuffers,
            root,
            root_policy,
            labels,
            candidates,
            candidate_ranks: Vec::new(),
            ranked_candidates: Vec::new(),
            matches,
            selected: 0,
            selection_explicit: false,
            query: String::new(),
            input_cursor: 0,
            scan_job: None,
            release_ticket: None,
            show_hidden: true,
            hidden_choice: None,
            preview: Preview::new(PreviewOptions::BUFFERS, origin),
            scan_notice: None,
            roots: VisitRing::default(),
            wanted_selection: None,
            draw_cache: RefCell::default(),
        }
    }

    /// Refresh open-buffer entries while retaining the query and selection.
    /// Call only when navigation's list changes, never on a warm frame.
    pub(super) fn refresh_buffers(&mut self, paths: &[PathBuf]) -> bool {
        if !matches!(self.kind, PickerKind::MarkedBuffers) {
            return false;
        }
        let candidates = buffer_candidates(paths);
        if self.candidates == candidates {
            return false;
        }
        let selected = self.selected_path().map(Path::to_owned);
        self.labels = candidates
            .iter()
            .map(|path| candidate_label(&self.root, path))
            .collect();
        self.candidates = candidates;
        self.refilter(selected.as_deref());
        true
    }

    /// Why the last scan may be incomplete, for the `*log*`.
    pub(super) fn scan_notice(&self) -> Option<&str> {
        self.scan_notice.as_deref()
    }

    /// The echo-area text: a preview problem first, then a scan notice.
    pub(super) fn echo(&self) -> Option<&str> {
        self.preview
            .error
            .as_deref()
            .or(self.scan_notice.as_deref())
    }

    pub(super) fn waiting(&self) -> bool {
        self.scan_job.is_some() || self.preview.waiting()
    }

    /// Query/listing work and explicit acceptance belong to the host;
    /// ordinary preview loading remains independently polled.
    pub(super) fn interaction_pending(&self) -> bool {
        self.scan_job.is_some() || self.preview.interaction_waiting()
    }

    fn push_candidate(&mut self, path: PathBuf, label: String, rank: CandidateRank) {
        self.labels.push(label);
        self.candidate_ranks.push(rank);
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
            Ok(mut result) => {
                // The picker retains the lifetime ticket throughout publication.
                let files = std::mem::take(&mut result.files);
                let labels = std::mem::take(&mut result.labels);
                let file_ranks = std::mem::take(&mut result.file_ranks);
                let ranked = std::mem::take(&mut result.ranked);
                let existing_count = result.existing_count;
                let notice = result.notice.take();
                assert_eq!(
                    files.len(),
                    labels.len(),
                    "scan labels must align with paths"
                );
                assert_eq!(
                    files.len(),
                    file_ranks.len(),
                    "scan rank facts must align with paths"
                );
                assert_eq!(
                    ranked.len(),
                    existing_count + files.len(),
                    "worker rank order must cover the captured and discovered candidates"
                );
                assert_eq!(
                    existing_count,
                    self.candidates.len(),
                    "project scan candidate basis changed before publication"
                );
                assert_eq!(
                    self.candidate_ranks.len(),
                    existing_count,
                    "project scan ranks no longer align with its candidates"
                );
                let mut selected_path = self
                    .selection_explicit
                    .then(|| self.selected_path().map(Path::to_owned))
                    .flatten();
                // A root revisited from the history selects the file it was
                // left on once the scan lists it, unless the selection moved.
                if let Some(wanted) = self.wanted_selection.take() {
                    if wanted.landed == selected_path {
                        selected_path = Some(wanted.path);
                        self.selection_explicit = true;
                    }
                }
                let mut seen: HashSet<_> = self.candidates.iter().cloned().collect();
                let mut discovered_to_candidate = Vec::with_capacity(files.len());
                for ((path, label), rank) in files.into_iter().zip(labels).zip(file_ranks) {
                    if seen.insert(path.clone()) {
                        let candidate_index = self.candidates.len();
                        self.push_candidate(path, label, rank);
                        discovered_to_candidate.push(Some(candidate_index));
                    } else {
                        discovered_to_candidate.push(None);
                    }
                }
                self.ranked_candidates = ranked
                    .into_iter()
                    .filter_map(|candidate| match candidate {
                        CandidateSource::Existing(index) => Some(index),
                        CandidateSource::Discovered(index) => discovered_to_candidate[index],
                    })
                    .collect();
                self.refilter(selected_path.as_deref());
                self.scan_notice = notice;
                // All listing ownership has moved into the still-live picker.
                // Avoid retiring the now-empty result in a separate worker.
                drop(result.release_ticket.take());
            }
            Err(error) => self.scan_notice = Some(error),
        }
        true
    }

    pub(super) fn panel_rows(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::HalfFrame,
        )
    }

    pub(super) fn visible_candidate_rows(&self, height: usize) -> usize {
        self.panel_rows(height)
    }

    pub(super) fn candidate_row_start(&self, results_row: usize) -> usize {
        results_row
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
        let Some(parent) = crate::frontend::directory(&self.root)
            .or_else(|| self.root.parent().map(Path::to_owned))
        else {
            return false;
        };
        self.change_root(self.new_search(parent), RootChange::New)
    }

    /// `M-o` and `M-1` to `M-4`: search `levels` directories down from the
    /// root toward the selected file, stopping at the file's directory. The
    /// query and the selected file stay.
    pub(super) fn selected_child_directory(&mut self, levels: usize) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        let Some(below) = self
            .selected_path()
            .and_then(Path::parent)
            .and_then(|directory| directory.strip_prefix(&self.root).ok())
            .map(|relative| relative.components().take(levels).collect::<PathBuf>())
            .filter(|below| !below.as_os_str().is_empty())
        else {
            return false;
        };
        let root = self.root.join(below);
        self.change_root(
            RootVisit {
                root,
                ..self.root_visit()
            },
            RootChange::New,
        )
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
        self.change_root(self.new_search(directory), RootChange::New)
    }

    /// Search from the home directory, or from the project root when the
    /// search already starts at home, as `M-.` toggles a shell between its
    /// launch directory and the project root. `Err` is the echo message
    /// when there is nowhere else to go.
    pub(super) fn toggle_root(&mut self) -> Result<bool, String> {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return Ok(false);
        }
        let target = self
            .root_policy
            .toggle_target(&self.root)
            .map_err(str::to_owned)?
            .to_owned();
        Ok(self.change_root(self.new_search(target), RootChange::New))
    }

    /// The search on screen: its root, query and selected file.
    fn root_visit(&self) -> RootVisit {
        RootVisit {
            root: self.root.clone(),
            query: self.query.clone(),
            input_cursor: self.input_cursor,
            selected: self.selected_path().map(Path::to_owned),
        }
    }

    /// A new search from `root` with an empty query, keeping the selected
    /// file when it is under `root`.
    fn new_search(&self, root: PathBuf) -> RootVisit {
        RootVisit {
            root,
            query: String::new(),
            input_cursor: 0,
            selected: self.selected_path().map(Path::to_owned),
        }
    }

    /// `C-<up>` and `C-<down>`: search again from the root before or after
    /// this one in the picker's root history, with the query and selected
    /// file it was left with, wrapping at both ends as `[` and `]` do.
    pub(super) fn step_root(&mut self, back: bool) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        let Some(target) = self
            .roots
            .neighbour(back, None)
            .and_then(|index| self.roots.get(index))
            .cloned()
        else {
            self.scan_notice = Some("No other directory".to_owned());
            return false;
        };
        self.change_root(target, RootChange::Step)
    }

    /// The one place the root changes, and the one place that records it
    /// in the root history: the picker searches from `target.root` with its
    /// query, keeps the candidates already listed under it, selects
    /// `target.selected` (now, or when the scan lists it), and scans the
    /// new root in the background.
    fn change_root(&mut self, target: RootVisit, change: RootChange) -> bool {
        let RootVisit {
            root,
            query,
            input_cursor,
            selected,
        } = target;
        if (root == self.root && change != RootChange::Fresh) || root.as_os_str().is_empty() {
            return false;
        }
        let left = self.root_visit();
        self.root = root;
        self.show_hidden = self
            .hidden_choice
            .unwrap_or_else(|| hidden_by_default(&self.root));
        self.drop_stale_candidates();
        self.input_cursor = input_cursor;
        self.query = query;
        self.selection_explicit = selected.is_some();
        self.scan_notice = None;
        self.preview.pending_accept = false;
        self.refilter(selected.as_deref());
        let landed = self.selected_path().map(Path::to_owned);
        self.wanted_selection = selected
            .filter(|wanted| landed.as_ref() != Some(wanted))
            .map(|path| WantedSelection { path, landed });
        self.scan_job = Some(spawn_scan(
            &self.root,
            self.show_hidden,
            &self.candidate_ranks,
            self.release_ticket.clone(),
        ));
        let shown = self.root.clone();
        let listed = self.root_visit();
        self.roots
            .record(&shown, Some(listed), Some(left), change == RootChange::Step);
        true
    }

    /// Keeps the candidates under the root, and without hidden ones while
    /// those are off, and recomputes their labels.
    fn drop_stale_candidates(&mut self) {
        let root = &self.root;
        let show_hidden = self.show_hidden;
        let mut labels = Vec::with_capacity(self.candidates.len());
        let mut candidate_ranks = Vec::with_capacity(self.candidates.len());
        self.candidates.retain(|path| {
            let Ok(relative) = path.strip_prefix(root) else {
                return false;
            };
            if !show_hidden && is_hidden(relative) {
                return false;
            }
            let (label, rank) = candidate_facts_for_relative(path, relative);
            labels.push(label);
            candidate_ranks.push(rank);
            true
        });
        self.labels = labels;
        self.candidate_ranks = candidate_ranks;
        // Until the scan publishes the merged order, preserve a valid index
        // sequence. The scan worker will replace it with the ranked order.
        self.ranked_candidates = (0..self.candidates.len()).collect();
    }

    /// Lists and matches hidden files and folders, or stops, and scans
    /// again; the query and the selected file stay.
    pub(super) fn toggle_hidden(&mut self) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles) {
            return false;
        }
        self.show_hidden = !self.show_hidden;
        self.hidden_choice = Some(self.show_hidden);
        let selected_path = self.selected_path().map(Path::to_owned);
        self.selection_explicit = selected_path.is_some();
        self.drop_stale_candidates();
        self.scan_notice = None;
        self.refilter(selected_path.as_deref());
        self.scan_job = Some(spawn_scan(
            &self.root,
            self.show_hidden,
            &self.candidate_ranks,
            self.release_ticket.clone(),
        ));
        true
    }

    /// After the user edits the query: re-filter from the top and drop any
    /// deferred Enter, which belonged to the old query.
    pub(super) fn refresh(&mut self) {
        self.preview.pending_accept = false;
        self.preview.error = None;
        self.selection_explicit = false;
        self.wanted_selection = None;
        self.refilter(None);
    }

    /// Re-filters the candidates for the current query, keeping `keep`
    /// selected when it still matches. Unlike [`FilePicker::refresh`] it
    /// leaves a deferred Enter alone, so background updates
    /// such as a finished scan cannot drop them.
    fn refilter(&mut self, keep: Option<&Path>) {
        let query = crate::search_pattern::syntax::Query::parse(&self.query);
        let has_terms = !query.groups.is_empty();
        let matcher = Orderless::from_query(&query, crate::search_pattern::QueryOptions::PATH);
        self.matches.clear();
        if matches!(self.kind, PickerKind::ProjectFiles) && has_terms {
            self.matches.extend(
                self.ranked_candidates
                    .iter()
                    .copied()
                    .filter(|index| matcher.matches(&self.labels[*index])),
            );
        } else {
            self.matches.extend(
                self.labels
                    .iter()
                    .enumerate()
                    .filter_map(|(index, label)| matcher.matches(label).then_some(index)),
            );
        }
        self.selected = keep
            .and_then(|path| {
                self.matches
                    .iter()
                    .position(|index| self.candidates[*index] == path)
            })
            .unwrap_or(0);
    }

    /// The prompt's scope: the root directory's name at phone width, a
    /// compacted path otherwise.
    fn scope_label(&self, width: usize) -> String {
        let scope = self.root_label(width);
        if self.show_hidden || !self.is_project_files() {
            scope
        } else {
            format!("{scope} hidden off")
        }
    }

    fn root_label(&self, width: usize) -> String {
        match (self.kind, ResponsivePolicy::location_scope(width)) {
            (PickerKind::ProjectFiles, LocationScope::Basename) => {
                let name = self.root.file_name().unwrap_or_default().to_string_lossy();
                format!("Find file ({})", ov_text::sanitize_label(&name))
            }
            (PickerKind::ProjectFiles, LocationScope::Compact { path_cells }) => format!(
                "Find file {}",
                compact_path_label(&display_home_path(&self.root), path_cells)
            ),
            (PickerKind::MarkedBuffers, _) => "Buffers".to_owned(),
        }
    }

    /// Leave room below the window for the picker.
    pub(super) fn adjust_viewport(&mut self, nav: &mut Navigation, height: usize) {
        self.preview.set_picker_rows(nav, self.panel_rows(height));
    }

    pub(super) fn draw(
        &self,
        canvas: &mut Canvas,
        screen: ScreenSize,
        layout: FrameLayout,
    ) -> io::Result<()> {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        let mut cache = self.draw_cache.borrow_mut();
        let cache = &mut *cache;
        let key_matches = cache.key.as_ref().is_some_and(|(root, key_width, hidden)| {
            *root == self.root && *key_width == screen.width && *hidden == self.show_hidden
        });
        if !key_matches {
            cache.scope = self.scope_label(screen.width);
            cache.key = Some((self.root.clone(), screen.width, self.show_hidden));
        }
        cache.prompt.clear();
        cache.prompt.push_str(SEARCH_PROMPT_STYLE.ansi);
        search_ui::selection_counter_into(
            &mut cache.prompt,
            self.selected,
            self.matches.len(),
            if self.is_project_files() {
                self.candidates.len().max(99_999)
            } else {
                self.candidates.len()
            },
        );
        cache.prompt.push_str("  ");
        cache.prompt.push_str(&cache.scope);
        cache.prompt.push_str(":\x1b[0m ");
        draw_query_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &cache.prompt,
            &self.query,
            self.input_cursor,
            panel.prompt.width,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let candidates_start = self.candidate_row_start(0);
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher =
            Orderless::with_options(&self.query, crate::search_pattern::QueryOptions::PATH);
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            let path = &self.candidates[index];
            let crate::mode::Icon {
                glyph,
                face: icon_face,
                ..
            } = mode_for(path).icon();
            let presentation = ResponsivePolicy::file_icon(IconLabelRequest {
                allocated_columns: width,
                glyph_cells: visible_width(glyph),
            });
            let show_icon = presentation.show_glyph;
            compact_path_label_into(
                &self.labels[index],
                presentation.label_cells,
                &mut cache.label,
            );
            color_directory_segments_into(&cache.label, &mut cache.styled);
            let row = candidates_start + display_row;
            let selected = first + display_row == self.selected;
            let content_width = width.saturating_sub(1);
            let mut column = begin_result(canvas, row, selected);
            if show_icon {
                column = canvas.text_face(
                    row,
                    column,
                    glyph,
                    content_width.saturating_sub(column),
                    &icon_face,
                );
                column = canvas.text(row, column, " ", content_width.saturating_sub(column));
            }
            canvas.text_mapped(
                row,
                column,
                &cache.styled,
                content_width.saturating_sub(column),
            );
            matcher.ranges_into(&cache.label, 0, &mut cache.ranges);
            canvas.patch_chars(row, &cache.ranges, match_patch(selected));
            end_result(canvas, row, content_width, selected);
        }
        search_ui::draw_blank_results(
            canvas,
            candidates_start,
            self.matches.len().saturating_sub(first).min(rows),
            rows,
            width.saturating_sub(1),
            self.matches.is_empty(),
        );
        Ok(())
    }
}

/// The listed buffers, once each. Navigation's buffer list already decided
/// which buffers can be switched to, from their registered identities, so
/// nothing here stats a path: generated buffers and frontend resources have
/// no local file.
fn buffer_candidates(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .iter()
        .filter(|path| seen.insert(*path))
        .cloned()
        .collect()
}

#[cfg(test)]
fn prepare_candidate_facts(root: &Path, paths: &[PathBuf]) -> (Vec<String>, Vec<CandidateRank>) {
    let mut labels = Vec::with_capacity(paths.len());
    let mut ranks = Vec::with_capacity(paths.len());
    for path in paths {
        let (label, rank) = candidate_facts(root, path);
        labels.push(label);
        ranks.push(rank);
    }
    (labels, ranks)
}

fn candidate_label(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    candidate_label_for_relative(path, relative)
}

fn candidate_label_for_relative(path: &Path, relative: &Path) -> String {
    if let Some(uri) = crate::frontend::label(path) {
        return uri;
    }
    if let Some(name) = crate::paths::stdin_name(path) {
        return name;
    }
    if let Some(name) = mode_for(path).buffer_name(path) {
        return name;
    }
    display_home_path(relative)
}

/// Worker-prepared file labels and rank order for a project scan. `notice`
/// says why its listing may be incomplete.
struct ScanResult {
    files: Vec<PathBuf>,
    labels: Vec<String>,
    file_ranks: Vec<CandidateRank>,
    ranked: Vec<CandidateSource>,
    existing_count: usize,
    notice: Option<String>,
    release_ticket: Option<release::Ticket>,
}

impl Drop for ScanResult {
    fn drop(&mut self) {
        let Some(ticket) = self.release_ticket.take() else {
            return;
        };
        release::retire(
            (
                std::mem::take(&mut self.files),
                std::mem::take(&mut self.labels),
                std::mem::take(&mut self.file_ranks),
                std::mem::take(&mut self.ranked),
                self.notice.take(),
            ),
            ticket,
        );
    }
}

fn prepare_scan_result(
    permit: &WorkerPermit,
    root: &Path,
    existing_ranks: &[CandidateRank],
    files: Vec<PathBuf>,
    notice: Option<String>,
) -> Result<ScanResult, String> {
    let mut labels = Vec::with_capacity(files.len());
    let mut file_ranks = Vec::with_capacity(files.len());
    for (index, path) in files.iter().enumerate() {
        if index % 256 == 0 && permit.cancelled() {
            return Err("cancelled".to_owned());
        }
        let (label, rank) = candidate_facts(root, path);
        labels.push(label);
        file_ranks.push(rank);
    }
    if permit.cancelled() {
        return Err("cancelled".to_owned());
    }
    let ranked = ranked_order(permit, existing_ranks, &file_ranks)?;
    Ok(ScanResult {
        files,
        labels,
        file_ranks,
        ranked,
        existing_count: existing_ranks.len(),
        notice,
        release_ticket: None,
    })
}

/// Whether a root lists hidden files without being asked: inside a project
/// (a `.git` at or above it, or a controller's root) they are part of it.
fn hidden_by_default(root: &Path) -> bool {
    crate::frontend::uri(root).is_some() || project_root(&root.join("_")).is_some()
}

/// Whether a path relative to the root passes through a dot file or folder.
fn is_hidden(relative: &Path) -> bool {
    relative.components().any(|part| {
        part.as_os_str()
            .as_encoded_bytes()
            .first()
            .is_some_and(|byte| *byte == b'.')
    })
}

fn spawn_scan(
    root: &Path,
    hidden: bool,
    existing_ranks: &[CandidateRank],
    release_ticket: Option<release::Ticket>,
) -> WorkerJob<ScanResult> {
    let scan_root = root.to_owned();
    let existing_ranks = existing_ranks.to_vec();
    WorkerJob::spawn_waking_with_deadline("Project scan", SCAN_DEADLINE, move |permit| {
        // Locals unwind in reverse order: captured ranks must go before the
        // lifetime ticket, including when scanning panics.
        let scan_ticket = release_ticket;
        let scan_ranks = existing_ranks;
        let result = match scan_project(permit, &scan_root, hidden, &scan_ranks) {
            Ok(result) => Ok(result),
            Err(error) if !permit.cancelled() => {
                prepare_scan_result(permit, &scan_root, &scan_ranks, Vec::new(), Some(error))
            }
            Err(error) => Err(error),
        };
        drop(scan_ranks);
        match result {
            Ok(mut result) => {
                result.release_ticket = scan_ticket;
                Ok(result)
            }
            Err(error) => {
                drop(scan_ticket);
                Err(error)
            }
        }
    })
}

fn scan_project(
    permit: &WorkerPermit,
    root: &Path,
    hidden: bool,
    existing_ranks: &[CandidateRank],
) -> Result<ScanResult, String> {
    if let Some(uri) = crate::frontend::uri(root) {
        let client = crate::frontend::active().ok_or("controller disconnected")?;
        let files = client
            .list(permit, &uri)
            .map_err(|error| error.to_string())?;
        return prepare_scan_result(permit, root, existing_ranks, files, None);
    }
    let (mut files, timed_out) = rg_files(permit, root, &[], false, hidden)?;
    let mut notice = timed_out.then(|| "Project scan timed out; the list is partial".to_owned());
    let include_file = root.join(".fzfxinclude");
    if notice.is_none() && include_file.is_file() {
        match include_listing(permit, root, &include_file, hidden) {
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
    files.retain(|path| !crate::mode::is_binary(path));
    files.sort();
    files.dedup();
    prepare_scan_result(permit, root, existing_ranks, files, notice)
}

fn include_listing(
    permit: &WorkerPermit,
    root: &Path,
    include_file: &Path,
    hidden: bool,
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
    rg_files(permit, root, &include_paths, true, hidden)
}

/// Lists files under `root` with `rg`. The flag is true when the run hit its
/// deadline: the list then holds every complete entry written until then.
fn rg_files(
    permit: &WorkerPermit,
    root: &Path,
    paths: &[PathBuf],
    no_ignore: bool,
    hidden: bool,
) -> Result<(Vec<PathBuf>, bool), String> {
    let mut command = crate::paths::file_listing_command(root, no_ignore, hidden);
    if !paths.is_empty() {
        command.arg("--").args(paths);
    }
    let output = permit
        .run(&mut command, SCAN_DEADLINE, 64 * 1024 * 1024)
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
        return Err(ov_text::external_message(&output.stderr));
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
    fn test_layout(screen: crate::tui::ScreenSize) -> crate::tui::window::FrameLayout {
        use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};

        FrameLayout::single(
            screen,
            PanelRequest {
                active: true,
                rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::HalfFrame),
            },
            1,
        )
    }

    use super::{
        candidate_facts, ranked_order, Action, CandidateSource, FilePicker, RootChange,
        SearchSelection, SessionData,
    };
    use crate::tui::label::color_directory_segments;
    use crate::tui::message_log::MessageLog;
    use crate::tui::{
        canvas::Canvas,
        navigation::{Buffer, Navigation},
        App, ScreenSize,
    };
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::{
        fs,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    /// The buffer on screen when a test's picker opens, where no test
    /// selects it.
    fn test_origin() -> (PathBuf, Option<String>) {
        (PathBuf::from("/nonexistent/ov-picker-origin.org"), None)
    }

    /// A window on `origin`, `height` rows tall.
    fn window(origin: &Path, height: usize) -> Navigation {
        let app = App::new("* Origin\n", origin, 80, height);
        Navigation::new(app, None, false, origin.to_owned())
    }

    fn release_test_picker(
        root: &Path,
    ) -> (
        FilePicker,
        std::sync::mpsc::Receiver<super::release::Observation>,
    ) {
        let mut picker = FilePicker::from_directory(root, test_origin());
        picker.scan_job.as_mut().unwrap().wait_ready();
        assert!(picker.poll_scan());
        let (send, receive) = std::sync::mpsc::channel();
        picker.release_ticket = Some(super::release::Ticket::with_observer(move |observation| {
            send.send(observation).unwrap();
        }));
        (picker, receive)
    }

    fn queued_release_scan(picker: &mut FilePicker, files: Vec<PathBuf>) {
        let root = picker.root.clone();
        let ranks = picker.candidate_ranks.clone();
        let ticket = picker.release_ticket.clone();
        let mut job = super::WorkerJob::spawn("picker-release-test-result", move |permit| {
            let result = super::prepare_scan_result(permit, &root, &ranks, files, None);
            drop(ranks);
            let mut result = result?;
            result.release_ticket = ticket;
            Ok(result)
        });
        job.wait_ready();
        picker.scan_job = Some(job);
    }

    fn assert_final_release(receive: &std::sync::mpsc::Receiver<super::release::Observation>) {
        let observation = receive.recv().unwrap();
        assert!(observation.worker);
        assert_eq!(
            observation.trim_attempted,
            cfg!(all(target_os = "linux", target_env = "gnu"))
        );
        assert!(matches!(receive.recv(), Err(std::sync::mpsc::RecvError)));
    }

    #[test]
    fn cancel_retires_queued_listing_after_superseded_scan_releases() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
        let (mut picker, receive) = release_test_picker(fixture.path());
        let ticket = picker.release_ticket.clone();
        let ranks = picker.candidate_ranks.clone();
        let (proceed, wait) = std::sync::mpsc::channel();
        let (started, start) = std::sync::mpsc::channel();
        let superseded = super::WorkerJob::spawn("picker-release-test-old", move |_| {
            started.send(()).unwrap();
            wait.recv().unwrap();
            drop(ranks);
            drop(ticket);
            Ok(())
        });
        start.recv().unwrap();
        // Replacing a scan cancels its handle while its temporary storage may
        // remain live until its next cancellation boundary.
        drop(superseded);
        queued_release_scan(&mut picker, vec![fixture.path().join("entry.org")]);
        let screen = ScreenSize {
            width: 80,
            height: 30,
        };
        let origin = test_origin().0;
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        let action = picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        );
        assert_eq!(action, Action::Closed);
        assert_eq!(nav.location().path, origin);
        drop(picker);
        assert!(matches!(
            receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        proceed.send(()).unwrap();
        assert_final_release(&receive);
    }

    #[test]
    fn accepted_picker_releases_after_opening_a_ready_preview() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("entry.org", b"* Entry\n"),
            ("origin.org", b"* Origin\n"),
        ]);
        let (mut picker, receive) = release_test_picker(fixture.path());
        let origin = fixture.path().join("origin.org");
        let target = fixture.path().join("entry.org");
        picker.selected = picker
            .matches
            .iter()
            .position(|index| picker.candidates[*index] == target)
            .unwrap();
        picker.preview =
            super::Preview::new(super::PreviewOptions::FIND_FILE, (origin.clone(), None));
        let screen = ScreenSize {
            width: 80,
            height: 30,
        };
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        picker.show_selection(&mut nav, &session, screen.height);
        picker.preview.settle(&mut nav);
        let action = picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        );
        assert_eq!(action, Action::Accepted { new_root: None });
        assert_eq!(nav.location().path, target);
        assert!(matches!(
            receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(picker);
        assert_final_release(&receive);
    }

    #[test]
    fn parked_picker_retains_listing_and_query_until_final_replacement() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
        let (mut picker, receive) = release_test_picker(fixture.path());
        picker.query = "entry".into();
        picker.input_cursor = picker.query.len();
        let candidates = picker.candidates.clone();
        let mut overlay = crate::tui::overlay::Overlay::FilePicker(Box::new(picker));
        let parked = overlay.take_file_picker().unwrap();
        assert_eq!(parked.candidates, candidates);
        assert_eq!(parked.query, "entry");
        assert!(matches!(
            receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        // Zoxide cancellation restores this same owned picker rather than
        // rebuilding its listing or closing its release fence.
        overlay = crate::tui::overlay::Overlay::FilePicker(parked);
        assert!(matches!(
            receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(overlay);
        assert_final_release(&receive);
    }

    #[test]
    fn successful_scan_merge_keeps_release_fence_until_picker_closes() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("entry.org", b"* Entry\n")]);
        let (mut picker, receive) = release_test_picker(fixture.path());
        let discovered = fixture.path().join("discovered.org");
        queued_release_scan(&mut picker, vec![discovered.clone()]);
        assert!(picker.poll_scan());
        assert!(picker.candidates.contains(&discovered));
        assert!(picker.scan_job.is_none());
        assert!(matches!(
            receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(picker);
        assert_final_release(&receive);
    }

    #[test]
    fn drawn_file_icon_retains_strict_measured_boundary() {
        let path = PathBuf::from("x.org");
        let mut picker = FilePicker::from_directory(Path::new("/nonexistent"), test_origin());
        picker.candidates = vec![path.clone()];
        picker.labels = vec!["x.org".into()];
        picker.matches = vec![0];
        let glyph = crate::mode::mode_for(&path).icon().glyph;
        let boundary = crate::tui::visible_width(glyph) + 4;
        for width in [boundary, boundary + 1] {
            let screen = ScreenSize { width, height: 30 };
            let layout = test_layout(screen);
            let mut canvas = Canvas::new(width, 30);
            picker.draw(&mut canvas, screen, layout).unwrap();
            assert_eq!(
                canvas.row_text(layout.panel.candidates.y).contains(glyph),
                width > boundary
            );
        }
    }

    #[test]
    fn panel_draw_and_mouse_use_their_explicit_layouts() {
        use crate::tui::{search_ui, window::CandidateCapacity};
        let root = std::env::temp_dir().join(format!("ov-c305-panel-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<_> = (0..32)
            .map(|i| {
                let path = root.join(format!("item{i:02}.org"));
                std::fs::write(&path, "* Item\n").unwrap();
                path
            })
            .collect();
        let mut picker = FilePicker::marked_buffers(&paths[0], &paths, test_origin());
        let app = App::new("* Heading\n", &paths[0], 54, 30);
        let mut nav = Navigation::new(app, None, false, paths[0].clone());
        let messages = MessageLog::default();
        let matches = picker.matches.clone();
        search_ui::check_presented_panel_mouse(
            CandidateCapacity::HalfFrame,
            |event, screen, layout, empty| {
                picker.selected = 0;
                picker.matches = if empty { Vec::new() } else { matches.clone() };
                picker.handle(
                    event,
                    None,
                    &mut nav,
                    &SessionData::with_log(&messages),
                    screen,
                    layout,
                );
                picker.selected
            },
        );
        search_ui::check_resolved_panel_draw(
            CandidateCapacity::HalfFrame,
            |canvas, screen, layout, empty| {
                picker.matches = if empty { Vec::new() } else { matches.clone() };
                picker.draw(canvas, screen, layout).unwrap();
            },
        );
        drop(picker);
        drop(nav);
        std::fs::remove_dir_all(root).unwrap();
    }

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
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let app = App::new("* Origin\n", &file, 80, 24);
        let mut nav = Navigation::new(app, None, false, file.clone());
        let mut picker = FilePicker::from_directory(&dir, test_origin());
        let action = picker.handle(
            esc.clone(),
            None,
            &mut nav,
            &session,
            screen,
            test_layout(screen),
        );
        assert_eq!(action, Action::Closed);
        // In the directory launcher's buffer, cancelling quits.
        let launcher = dir.join(crate::mode::LAUNCHER_NAME);
        let app = App::new("", &launcher, 80, 24);
        let mut nav = Navigation::new(app, None, false, launcher);
        let mut picker = FilePicker::from_directory(&dir, test_origin());
        let action = picker.handle(esc, None, &mut nav, &session, screen, test_layout(screen));
        assert_eq!(action, Action::Quit);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn page_keys_move_the_selection_a_page_and_the_preview_follows() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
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
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::FindFile],
            &[],
        );
        let mut resolved_event = |key, command| {
            assert_eq!(keymap.feed(key), Resolution::Command(command));
            Event::Key(key)
        };
        let messages = MessageLog::default();
        let app = App::new("* Origin\n", &origin, 80, 24);
        let mut nav = Navigation::new(app, None, false, origin.clone());
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        picker.query = "note".to_owned();
        picker.refresh();
        let page = crate::tui::half_page(picker.visible_candidate_rows(screen.height));
        let last = picker.match_count() - 1;
        assert!(page > 1 && page * 2 < last, "page {page}, last {last}");
        let start = picker.selected;
        let press_event = |picker: &mut FilePicker, nav: &mut Navigation, input: Event| {
            let action = picker.handle(
                input,
                None,
                nav,
                &SessionData::with_log(&messages),
                screen,
                test_layout(screen),
            );
            assert_eq!(action, Action::Keep);
        };
        let press = |picker: &mut FilePicker, nav: &mut Navigation, code, kind| {
            press_event(picker, nav, key(code, kind));
        };
        let query = picker.query.clone();
        let input_cursor = picker.input_cursor;
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                Command::HalfPageDown,
            ),
        );
        assert_eq!(picker.selected, start + page);
        assert_eq!(picker.query, query, "paging leaves the query unchanged");
        assert_eq!(picker.input_cursor, input_cursor);
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
                Command::SelectionStart,
            ),
        );
        assert_eq!(picker.selected, 0);
        assert_eq!(picker.query, query, "Home leaves the query unchanged");
        assert_eq!(picker.input_cursor, input_cursor);
        let last = picker.match_count() - 1;
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
                Command::SelectionEnd,
            ),
        );
        assert_eq!(picker.selected, last);
        assert_eq!(picker.query, query, "End leaves the query unchanged");
        assert_eq!(picker.input_cursor, input_cursor);
        picker.preview.pending_accept = true;
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
                Command::SelectionEnd,
            ),
        );
        assert!(
            picker.preview.pending_accept,
            "an endpoint no-op preserves acceptance"
        );
        picker.preview.pending_accept = false;
        // Leave the legacy page-key assertions at their original starting
        // point after exercising the new endpoint commands.
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
                Command::SelectionStart,
            ),
        );
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                Command::HalfPageDown,
            ),
        );
        assert_eq!(picker.selected, start + page);
        press(
            &mut picker,
            &mut nav,
            KeyCode::PageDown,
            KeyEventKind::Press,
        );
        assert_eq!(picker.selected, start + 2 * page);
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
                Command::HalfPageUp,
            ),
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
        picker.preview.settle(&mut nav);
        let selected = picker.selected_path().unwrap().to_owned();
        assert!(
            picker.preview.ready_for(&(selected, None)),
            "the preview follows the page key"
        );
        for _ in 0..10 {
            press(&mut picker, &mut nav, KeyCode::PageUp, KeyEventKind::Press);
        }
        assert_eq!(picker.selected, 0, "clamped at the start");
        picker.query = "no-matching-file".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 0);
        let empty_query = picker.query.clone();
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                Command::HalfPageDown,
            ),
        );
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
                Command::HalfPageUp,
            ),
        );
        assert_eq!(picker.selected, 0, "empty result lists stay at zero");
        assert_eq!(picker.query, empty_query);
        picker.query = "note-00".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 1);
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                Command::HalfPageDown,
            ),
        );
        press_event(
            &mut picker,
            &mut nav,
            resolved_event(
                KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
                Command::HalfPageUp,
            ),
        );
        assert_eq!(picker.selected, 0, "a one-result list stays selected");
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
            test_origin(),
        );
        assert_eq!(picker.selected_path(), Some(current.as_path()));
        picker.query = "rs beta".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(recent.as_path()));
        // Affixes apply to the path; the picker has no annotation to match.
        for (query, expected) in [
            ("^src", Some(&recent)),
            ("!src", Some(&current)),
            ("^beta", None),
            (",nb", None),
            ("~sbr", Some(&recent)),
        ] {
            picker.query = query.to_owned();
            picker.refresh();
            assert_eq!(
                picker.selected_path().filter(|_| picker.match_count() == 1),
                expected.map(PathBuf::as_path),
                "{query}"
            );
        }
        picker.query = "&zzz".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 2, "no annotation to match");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flat_picker_paste_filters_query_without_accepting_embedded_newline() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("alphaz.org", b"* Alpha Z\n")]);
        let current = fixture.path().join("alphaz.org");
        let mut picker = FilePicker::new(&current, &[], test_origin());
        let screen = ScreenSize {
            width: 100,
            height: 30,
        };
        let origin = test_origin().0;
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);

        assert_eq!(
            picker.handle(
                Event::Paste("alpha\n".to_owned()),
                Some(crate::tui::ViewCommand::InputSelfInsert),
                &mut nav,
                &session,
                screen,
                test_layout(screen),
            ),
            Action::Keep
        );
        assert_eq!(picker.query, "alpha");
        let key = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
        assert_eq!(
            picker.handle(
                Event::Key(key),
                None,
                &mut nav,
                &session,
                screen,
                test_layout(screen),
            ),
            Action::Keep
        );
        assert_eq!(picker.query, "alphaz");
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(current.as_path()));
    }

    #[test]
    fn picker_junk_check_and_mode_binary_rule_read_one_extension_list() {
        for extension in crate::mode::HIDDEN_EXTENSIONS {
            for name in [
                format!("x.{extension}"),
                format!("x.{}", extension.to_uppercase()),
            ] {
                assert!(super::known_junk(Path::new(&name)), "{name}");
                assert!(crate::mode::is_binary(Path::new(&name)), "{name}");
            }
        }
        // Formerly only in the picker's own list, and only in lower case.
        for name in ["a.beam", "a.ELC", "a.Pyo"] {
            assert!(super::known_junk(Path::new(name)), "{name}");
        }
        assert!(!super::known_junk(Path::new("a.svg")));
        assert!(!super::known_junk(Path::new("a.rs")));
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
        let mut picker = FilePicker::new(&current, &[], test_origin());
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

    fn toggle_fixture(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-{name}-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("notes/deep")).unwrap();
        fs::write(root.join("top.md"), "# Top\n").unwrap();
        fs::write(root.join("notes/deep/leaf.org"), "* Leaf\n").unwrap();
        root
    }

    #[test]
    fn external_directory_choice_resets_same_root_and_installs_new_endpoints() {
        let root = toggle_fixture("zoxide-fresh-root");
        let mut picker = FilePicker::from_directory(&root, test_origin());
        picker.scan_job.as_mut().unwrap().wait_ready();
        assert!(picker.poll_scan());
        picker.query = "top".to_owned();
        picker.input_cursor = 2;
        picker.refresh();
        picker.jump_to(
            root.clone(),
            super::super::root_policy::RootPolicy {
                invocation_directory: root.clone(),
                project_root: Some(root.clone()),
            },
        );
        assert_eq!(picker.root(), root);
        assert!(picker.query.is_empty());
        assert_eq!(picker.input_cursor, 0);
        assert!(!picker.selection_explicit);
        assert!(picker.wanted_selection.is_none());
        assert_eq!(picker.root_policy.invocation_directory, root);
        picker.scan_job.as_mut().unwrap().wait_ready();
        assert!(picker.poll_scan());
        assert_eq!(
            picker.toggle_root(),
            Err("The project root is this directory".to_owned())
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toggle_root_alternates_between_the_buffers_directory_and_the_project_root() {
        let root = toggle_fixture("toggle-file");
        let current = root.join("notes/deep/leaf.org");
        let mut picker = FilePicker::new(&current, &[], test_origin());
        assert_eq!(picker.root, root);
        assert_eq!(picker.toggle_root(), Ok(true));
        assert_eq!(picker.root, root.join("notes/deep"));
        assert_eq!(picker.toggle_root(), Ok(true));
        assert_eq!(picker.root, root);
        // From an unrelated directory the first press goes home.
        picker.change_root(picker.new_search(root.join("notes")), RootChange::New);
        assert_eq!(picker.toggle_root(), Ok(true));
        assert_eq!(picker.root, root.join("notes/deep"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toggle_root_from_a_directory_start_uses_the_start_directory() {
        let root = toggle_fixture("toggle-dir");
        let start = root.join("notes");
        let mut picker = FilePicker::from_directory(&start, test_origin());
        assert_eq!(picker.root, start);
        assert_eq!(picker.toggle_root(), Ok(true));
        assert_eq!(picker.root, root);
        assert_eq!(picker.toggle_root(), Ok(true));
        assert_eq!(picker.root, start);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_directory_start_lists_that_directorys_files_not_the_projects() {
        let root = toggle_fixture("start-dir");
        let start = root.join("notes");
        let mut picker = FilePicker::from_directory(&start, test_origin());
        assert_eq!(picker.root, start);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let listed: Vec<_> = picker
            .candidates
            .iter()
            .map(|path| path.strip_prefix(&start).unwrap().to_owned())
            .collect();
        assert!(
            listed.contains(&PathBuf::from("deep/leaf.org")),
            "{listed:?}"
        );
        assert!(
            picker
                .candidates
                .iter()
                .all(|path| path.starts_with(&start)),
            "{listed:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toggle_root_says_so_when_home_is_the_project_root() {
        let root = toggle_fixture("toggle-same");
        let mut picker = FilePicker::new(&root.join("top.md"), &[], test_origin());
        assert_eq!(
            picker.toggle_root(),
            Err("The project root is this directory".to_owned())
        );
        assert_eq!(picker.root, root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toggle_root_without_a_project_says_so() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ov-toggle-none-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.md");
        fs::write(&file, "# A\n").unwrap();
        let mut picker = FilePicker::new(&file, &[], test_origin());
        if picker.root_policy.project_root.is_none() {
            assert!(picker.toggle_root().is_err());
        }
        fs::remove_dir_all(dir).unwrap();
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
        let picker = FilePicker::new(&current, &[], test_origin());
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
        let mut picker = FilePicker::from_directory(&root, test_origin());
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
        let mut picker = FilePicker::marked_buffers(Path::new("note.org"), &[], test_origin());
        picker.matches = vec![0; 100];
        assert_eq!(picker.panel_rows(80), 40);
        assert_eq!(picker.panel_rows(24), 12);
        assert_eq!(picker.panel_rows(10), 5);
    }

    #[test]
    fn project_scan_keeps_picker_geometry_stable() {
        let mut picker =
            FilePicker::from_directory(Path::new("/tmp/ov-picker-layout"), test_origin());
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
    fn startup_buffers_include_explicit_files_in_ignored_directories() {
        let root = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("node_modules/explicit.js", b"const value = 1;\n"),
        ]);
        let paths = [
            root.path().join(".git/config"),
            root.path().join("node_modules/explicit.js"),
        ];
        let picker = FilePicker::marked_buffers(&paths[0], &paths, test_origin());
        assert_eq!(picker.candidates, paths);
    }

    #[test]
    fn startup_buffer_refresh_keeps_query_selection_and_argument_order() {
        let root = crate::test_fixtures::FixtureDir::new(&[
            ("first.org", b"* Heading\n"),
            ("second.org", b"* Heading\n"),
            ("third.org", b"* Heading\n"),
        ]);
        let first = root.path().join("first.org");
        let second = root.path().join("second.org");
        let third = root.path().join("third.org");
        let mut picker =
            FilePicker::marked_buffers(&first, &[first.clone(), second.clone()], test_origin());
        picker.query = ".org".to_owned();
        picker.input_cursor = picker.query.len();
        picker.refilter(Some(&second));
        assert_eq!(picker.selected_path(), Some(second.as_path()));
        assert!(picker.refresh_buffers(&[first.clone(), third.clone(), second.clone()]));
        assert_eq!(
            picker.candidates,
            [first.clone(), third.clone(), second.clone()]
        );
        assert_eq!(picker.query, ".org");
        assert_eq!(picker.input_cursor, 4);
        assert_eq!(picker.selected_path(), Some(second.as_path()));
        assert!(picker.refresh_buffers(&[first.clone(), third.clone()]));
        assert_eq!(picker.match_count(), 2);
        assert!(picker.selected_path().is_some());
    }

    #[test]
    fn marked_buffers_deduplicate_files_and_filter_by_query() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ov-buffer-{}-{unique}.org", std::process::id()));
        fs::write(&path, "* Heading\n").unwrap();
        let mut picker =
            FilePicker::marked_buffers(&path, &[path.clone(), path.clone()], test_origin());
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
    fn accepting_an_empty_buffer_picker_publishes_the_shared_notice() {
        let origin = PathBuf::from("/nonexistent/ov-empty-buffer-picker.org");
        let mut nav = window(&origin, 24);
        let mut picker = FilePicker::marked_buffers(&origin, &[], test_origin());
        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let action = picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None,
            &mut nav,
            &session,
            size,
            test_layout(size),
        );
        assert!(matches!(action, Action::Keep));
        assert_eq!(nav.app.echo_message.as_deref(), Some("No match"));
    }

    #[test]
    fn marked_buffers_keep_virtual_resources_and_refresh_their_selection() {
        let root = crate::test_fixtures::FixtureDir::new(&[("open.org", b"* Open\n")]);
        let file = root.path().join("open.org");
        let first = crate::frontend::virtual_path("cards:C354").unwrap();
        let second = crate::frontend::virtual_path("cards:C353").unwrap();
        assert!(!first.exists());
        assert!(!second.exists());

        let mut picker = FilePicker::marked_buffers(
            &first,
            &[first.clone(), file.clone(), first.clone(), second.clone()],
            test_origin(),
        );
        assert_eq!(
            picker.candidates,
            [first.clone(), file.clone(), second.clone()]
        );
        picker.query = "C353".to_owned();
        picker.refresh();
        assert_eq!(picker.match_count(), 1);
        assert_eq!(picker.selected_path(), Some(second.as_path()));

        picker.query = "cards".to_owned();
        picker.refresh();
        picker.selected = 1;
        assert_eq!(picker.selected_path(), Some(second.as_path()));
        assert!(picker.refresh_buffers(&[
            second.clone(),
            first.clone(),
            second.clone(),
            file.clone(),
        ]));
        assert_eq!(picker.query, "cards");
        assert_eq!(picker.match_count(), 2);
        assert_eq!(picker.candidates, [second.clone(), first, file]);
        assert_eq!(picker.selected_path(), Some(second.as_path()));
    }

    #[test]
    fn narrow_prompt_sanitizes_the_root_directory_name() {
        let picker = FilePicker::from_directory(Path::new("/tmp/ev\x1b[31mRED"), test_origin());
        assert_eq!(picker.root_label(54), "Find file (ev?[31mRED)");
        assert!(!picker.root_label(100).contains('\x1b'));
        assert_eq!(picker.root_label(63), picker.root_label(54));
        assert!(!picker.root_label(64).contains("Find file ("));
        assert_eq!(picker.root_label(64), picker.root_label(65));
    }

    #[test]
    fn log_stays_out_of_buffer_search() {
        let picker = FilePicker::marked_buffers(Path::new("note.org"), &[], test_origin());
        assert_eq!(picker.match_count(), 0);
    }

    /// Any generated buffer, not only `*log*`, previews the text its mode's
    /// generator makes from the session data, and accepting keeps it.
    #[test]
    fn a_generated_buffer_previews_the_text_its_mode_generates() {
        let mut messages = MessageLog::default();
        messages.push("first".to_owned());
        messages.push("second".to_owned());
        let (origin, _) = test_origin();
        let tally = PathBuf::from(crate::mode::TALLY_PATH);
        let mut picker = FilePicker::marked_buffers(&origin, &[], test_origin());
        picker.labels.push("*tally*".to_owned());
        picker.candidates.push(tally.clone());
        picker.matches.push(0);
        assert_eq!(picker.labels, ["*tally*"]);
        let mut nav = window(&origin, 24);
        let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
            directory: "/session-launch".into(),
            project_root: None,
        });
        let mut session = SessionData::with_log(&messages);
        session.navigation = Some(&defaults);
        picker.show_selection(&mut nav, &session, 24);
        picker.preview.settle(&mut nav);
        assert!(picker.preview.ready_for(&(tally.clone(), None)));
        assert_eq!(nav.app.buffer.path(), tally);
        assert!(nav.app.source.contains("2 messages"), "{}", nav.app.source);
        assert!(nav.filesystem_navigation_context().is_none());
        assert!(std::sync::Arc::ptr_eq(
            nav.app
                .buffer
                .prepared_document()
                .resource()
                .navigation
                .as_ref()
                .unwrap(),
            &defaults,
        ));
        picker.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), origin);
        assert!(nav.filesystem_navigation_context().is_none());
        picker.show_selection(&mut nav, &session, 24);
        picker.preview.settle(&mut nav);
        assert!(picker.preview.ready_for(&(tally.clone(), None)));
        let Some(((path, None), Buffer::Document(document))) = picker
            .preview
            .accept(&mut nav)
            .map(|(key, provider)| (key, provider.split().1))
        else {
            panic!("a generated buffer is a document");
        };
        assert_eq!(path, tally);
        assert!(document.app.source.contains("2 messages"));
        assert!(std::sync::Arc::ptr_eq(
            document
                .app
                .buffer
                .prepared_document()
                .resource()
                .navigation
                .as_ref()
                .unwrap(),
            &defaults,
        ));
    }

    /// A generated buffer opened by `?` or `g l` is made afresh, not
    /// taken from its buried copy: `*help*` opened from another buffer lists
    /// that buffer's keys. Its data version is recorded, so the refresh once
    /// it is shown does not make it a second time.
    #[test]
    fn a_generated_buffer_is_made_afresh_over_its_buried_copy() {
        let mut messages = MessageLog::default();
        messages.push("first".to_owned());
        let (origin, _) = test_origin();
        let tally = PathBuf::from(crate::mode::TALLY_PATH);
        let mut nav = window(&origin, 24);
        let stale = crate::tui::App::new("* Stale\n", &tally, 80, 24);
        nav.buffers.bury(
            (tally.clone(), None),
            Buffer::Document(Box::new(crate::tui::navigation::DocumentBuffer {
                app: stale,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
        );
        let session = SessionData::with_log(&messages);
        nav.open_generated(&tally, &session, 80, 24);
        assert_eq!(nav.current_path, tally);
        assert!(nav.app.source.contains("1 messages"), "{}", nav.app.source);
        assert!(!nav.refresh_generated(&session));
        assert!(nav.buffers.take(&(tally, None)).is_none());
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
        let mut picker =
            FilePicker::marked_buffers(&origin, std::slice::from_ref(&markdown), test_origin());
        picker.query = "target.md".to_owned();
        picker.refresh();
        let mut nav = window(&origin, 24);
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.preview.settle(&mut nav);
        assert_eq!(nav.app.outline.len(), 2);
        assert_eq!(nav.app.outline[1].path, "Parent / Child");
        let Some((_, Buffer::Document(document))) = picker
            .preview
            .accept(&mut nav)
            .map(|(key, provider)| (key, provider.split().1))
        else {
            panic!("a Markdown preview is a document");
        };
        assert!(document.source.unwrap().starts_with("* Parent\n"));
        assert_eq!(
            nav.app.buffer.path(),
            origin,
            "accepting puts the origin back first"
        );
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
        let mut picker = FilePicker::marked_buffers(&origin, &[rust], test_origin());
        picker.query = "sample.rs".to_owned();
        picker.refresh();
        let mut nav = window(&origin, 12);
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 12);
        assert!(nav.source_view.is_none());
        picker.preview.settle(&mut nav);
        let mut view = nav.source_view.take().unwrap();
        assert!(view.first_viewport_ready());
        let mut frame = Canvas::new(80, 12);
        view.draw(&mut frame).unwrap();
        assert!(frame.row_ansi(1).contains("\x1b[38;2;"));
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
        let mut picker = FilePicker::from_directory(&root, test_origin());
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
        let mut picker = FilePicker::marked_buffers(&origin, &[binary], test_origin());
        let mut nav = window(&origin, 24);
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.preview.settle(&mut nav);
        assert!(nav.source_view.is_none());
        assert_eq!(nav.app.buffer.path(), origin);
        assert!(picker
            .echo()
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
        let mut picker =
            FilePicker::marked_buffers(&origin, &[first, second.clone()], test_origin());
        let mut nav = window(&origin, 24);
        picker.query = "one.md".to_owned();
        picker.refresh();
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.query = "two.md".to_owned();
        picker.refresh();
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        // The first load may show on the way; the second one ends it.
        picker.preview.settle(&mut nav);
        assert!(picker.preview.ready_for(&(second, None)));
        assert_eq!(nav.app.outline[0].path, "Second");
        fs::remove_dir_all(root).unwrap();
    }

    /// `x b` in one window lists a buffer another window shows; choosing it
    /// reuses that buffer, folds included, through the guarded reuse, while
    /// each window keeps its own point, and cancelling leaves the other
    /// window as it was.
    #[test]
    fn switching_to_another_window_buffer_shares_folds_and_keeps_each_window_point() {
        use crate::tui::navigation::{DocumentBuffer, Leave};
        use crate::tui::window::{FrameId, WindowId, WindowRef};
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-peer-buffer-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let (a, c) = (root.join("a.org"), root.join("c.org"));
        let mut text = String::new();
        for line in 0..40 {
            text.push_str(&format!("* Gamma {line}\nGamma body {line}\n\n"));
        }
        fs::write(&a, "* Alpha\nAlpha body\n").unwrap();
        fs::write(&c, &text).unwrap();
        let right = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        let mut nav = Navigation::new(
            App::new("* Alpha\nAlpha body\n", &a, 80, 24),
            None,
            false,
            a.clone(),
        );
        assert!(nav.split_window(right, 40, 24));
        assert!(nav.select_parked(right));
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &text, &c);
        let app = App::from_document(&document, &c, 80, 24);
        assert!(nav.switch_buffer(
            (c.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
            Leave::FORWARD,
        ));
        // Fold the first heading, then put point in a later body.
        nav.app.set_point_row(0);
        nav.app
            .key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        nav.app.set_point_row(8);
        let (right_point, folded) = (nav.app.cursor, nav.app.folded.clone());
        assert!(!folded.is_empty());
        assert!(nav.select_parked(WindowRef::PRIMARY));
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        // Folds belong to the buffer; point is this window's own, at the
        // buffer's start until this window has shown it.
        let open = |nav: &mut Navigation, point: usize| {
            let list = nav.buffer_list([WindowRef::PRIMARY, right]).paths();
            assert_eq!(list[0], nav.current_path);
            assert!(list.contains(&c));
            let mut picker = FilePicker::marked_buffers(&nav.current_path, &list, nav.key());
            picker.query = "c.org".to_owned();
            picker.refresh();
            picker.show_selection(nav, &session, 24);
            picker.preview.settle(nav);
            assert_eq!(nav.app.buffer.path(), c);
            assert_eq!((nav.app.cursor, &nav.app.folded), (point, &folded));
            picker
        };
        let accept = |nav: &mut Navigation, picker: &mut FilePicker| {
            let layout = nav.app.frame_layout();
            let screen = ScreenSize {
                width: 80,
                height: 24,
            };
            let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let action = picker.handle(enter, None, nav, &session, screen, layout);
            assert!(matches!(action, Action::Accepted { .. }));
        };
        let start = nav.app.cursor;
        let mut picker = open(&mut nav, start);
        picker.preview.restore(&mut nav);
        assert_eq!(nav.app.buffer.path(), a);
        assert!(nav.select_parked(right));
        assert_eq!(nav.current_path, c);
        assert_eq!((nav.app.cursor, &nav.app.folded), (right_point, &folded));
        assert!(nav.select_parked(WindowRef::PRIMARY));

        let mut picker = open(&mut nav, start);
        accept(&mut nav, &mut picker);
        assert_eq!(nav.current_path, c);
        assert!(nav.parked_view(right).is_some());
        nav.app.set_point_row(14);
        let left_point = nav.app.cursor;
        let buffer = nav.reuse(&(a.clone(), None)).unwrap();
        assert!(nav.switch_buffer((a.clone(), None), buffer, Leave::FORWARD));
        // Coming back, this window finds the buffer where it left it.
        let mut picker = open(&mut nav, left_point);
        accept(&mut nav, &mut picker);
        assert_eq!((nav.app.cursor, &nav.app.folded), (left_point, &folded));
        assert!(nav.select_parked(right));
        assert_eq!(nav.current_path, c);
        assert_eq!((nav.app.cursor, &nav.app.folded), (right_point, &folded));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_error_stays_out_of_completion_rows() {
        let path = std::path::Path::new("/tmp/ov-preview-error-test.org");
        let mut picker = FilePicker::marked_buffers(path, &[], test_origin());
        picker.query = "search".to_owned();
        picker.input_cursor = 6;
        picker.preview.error = Some("Preview failed: invalid UTF-8".to_owned());
        let app = App::new("* Heading\n", path, 80, 20);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        picker.adjust_viewport(&mut nav, 20);
        let app = &nav.app;
        let layout = app.frame_layout();
        let panel = layout.frame_panel();
        let mut frame = Canvas::new(80, 20);
        picker
            .draw(
                &mut frame,
                ScreenSize {
                    width: 80,
                    height: 20,
                },
                layout,
            )
            .unwrap();
        let prompt = ov_text::strip_ansi(&frame.row_ansi(panel.prompt.y));
        let candidates = ov_text::strip_ansi(&frame.row_ansi(panel.candidates.y));
        assert!(prompt.contains("search"));
        assert!(!prompt.contains("Preview failed"));
        assert!(!candidates.contains("Preview failed"));
        assert_eq!(picker.echo(), Some("Preview failed: invalid UTF-8"));
        assert_eq!(
            picker.candidate_row_start(panel.candidates.y),
            panel.candidates.y
        );
    }

    #[test]
    fn file_results_use_colored_type_icons_and_selected_chevron() {
        let path = std::env::temp_dir().join(format!("ov-picker-icon-{}.rs", std::process::id()));
        fs::write(&path, "fn main() {}\n").unwrap();
        let mut picker =
            FilePicker::marked_buffers(&path, std::slice::from_ref(&path), test_origin());
        let app = App::new("* Heading\n", &path, 80, 20);
        let mut nav = Navigation::new(app, None, false, path.clone());
        picker.adjust_viewport(&mut nav, 20);
        let app = &nav.app;
        let layout = app.frame_layout();
        let panel = layout.frame_panel();
        let mut frame = Canvas::new(80, 20);
        picker
            .draw(
                &mut frame,
                ScreenSize {
                    width: 80,
                    height: 20,
                },
                layout,
            )
            .unwrap();
        let result = frame.row_ansi(panel.candidates.y);
        let icon = frame.row(panel.candidates.y)[2];
        assert_eq!(
            frame.palette.rgb_of(icon.fg),
            Some([222, 143, 74]),
            "{result:?}"
        );
        assert!(ov_text::strip_ansi(&result).starts_with("»  "));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_result_directories_fade_with_distance_from_basename() {
        let label = "outer/middle/near/file.rs";
        let styled = color_directory_segments(label);
        assert_eq!(ov_text::strip_ansi(&styled), label);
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
        let mut picker = FilePicker::new(&file, &[], test_origin());
        assert_eq!(picker.root, root);
        picker.query = "example".to_owned();
        picker.refresh();
        assert!(picker.selected_child_directory(1));
        assert_eq!(picker.root, root.join("outer"));
        assert_eq!(picker.query, "example");
        assert_eq!(picker.selected_path(), Some(file.as_path()));
        assert!(picker.parent_directory());
        assert!(picker.query.is_empty());
        assert!(picker.selected_directory());
        assert_eq!(picker.root, root.join("outer/inner"));
        assert!(!picker.selected_child_directory(1));
        assert!(picker.parent_directory());
        assert_eq!(picker.root, root.join("outer"));
        fs::remove_dir_all(root).unwrap();
    }

    /// `M-1` to `M-4` move the root that many directories toward the
    /// selected file and stop at its directory, keeping the query and the
    /// selected file.
    /// `C-<up>` and `C-<down>` step through the roots this picker searched
    /// from, restoring each one's query and selected file, also when only
    /// the scan lists that file again; both ends wrap.
    #[test]
    fn root_history_steps_back_and_forward_restoring_query_and_selection() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-file-roots-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("outer/example.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "# Example\n").unwrap();
        let top = root.join("top.md");
        fs::write(&top, "# Top\n").unwrap();
        let mut picker = FilePicker::new(&file, &[], test_origin());
        assert!(!picker.step_root(true));
        assert_eq!(picker.scan_notice(), Some("No other directory"));
        finish_scan(&mut picker);
        picker.query = "top".to_owned();
        picker.input_cursor = 3;
        picker.refresh();
        assert_eq!(picker.selected_path(), Some(top.as_path()));

        let outer = root.join("outer");
        assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
        finish_scan(&mut picker);
        assert_eq!(picker.selected_path(), Some(file.as_path()));

        // Back at the root, the query is restored at once; `top.md` left
        // the listing with the move down and comes back with the scan.
        assert!(picker.step_root(true));
        assert_eq!(picker.root, root);
        assert_eq!((picker.query.as_str(), picker.input_cursor), ("top", 3));
        assert_eq!(picker.selected_path(), None);
        finish_scan(&mut picker);
        assert_eq!(picker.selected_path(), Some(top.as_path()));

        // Both ends wrap, and stepping keeps the order.
        assert!(picker.step_root(true));
        assert_eq!(picker.root, outer);
        assert!(picker.query.is_empty());
        assert!(picker.step_root(true));
        assert_eq!(picker.root, root);
        assert!(picker.step_root(false));
        assert_eq!(picker.root, outer);
        let order: Vec<_> = picker
            .roots
            .iter()
            .map(|visit| visit.root.clone())
            .collect();
        assert_eq!(order, [outer, root.clone()]);

        let mut buffers =
            FilePicker::marked_buffers(&file, std::slice::from_ref(&file), test_origin());
        assert!(!buffers.step_root(true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn child_directory_moves_by_a_count_and_stops_at_the_files_directory() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-file-levels-{unique}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("a/b/c/deep.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "# Deep\n").unwrap();
        for (levels, expected) in [(1, "a"), (2, "a/b"), (3, "a/b/c"), (4, "a/b/c")] {
            let mut picker = FilePicker::new(&file, &[], test_origin());
            assert_eq!(picker.root, root);
            picker.query = "deep".to_owned();
            picker.input_cursor = 2;
            picker.refresh();
            assert!(picker.selected_child_directory(levels), "{levels}");
            assert_eq!(picker.root, root.join(expected), "{levels}");
            assert_eq!(picker.query, "deep", "{levels}");
            assert_eq!(picker.input_cursor, 2, "{levels}");
            assert_eq!(picker.selected_path(), Some(file.as_path()), "{levels}");
        }
        // At the file's directory every count stays put.
        let mut picker = FilePicker::new(&file, &[], test_origin());
        assert!(picker.selected_child_directory(4));
        for levels in 1..=4 {
            assert!(!picker.selected_child_directory(levels), "{levels}");
        }
        assert_eq!(picker.root, root.join("a/b/c"));
        fs::remove_dir_all(root).unwrap();
    }

    /// A directory outside any project: a hidden folder with a file, a
    /// hidden file, and visible files, one under a visible folder.
    fn hidden_fixture(name: &str, git: bool) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-{name}-{unique}"));
        fs::create_dir_all(root.join(".secret")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        if git {
            fs::create_dir_all(root.join(".git")).unwrap();
        }
        fs::write(root.join(".secret/vault.org"), "* Vault\n").unwrap();
        fs::write(root.join(".dotfile.org"), "* Dot\n").unwrap();
        fs::write(root.join("open.org"), "* Open\n").unwrap();
        fs::write(root.join("sub/plain.org"), "* Plain\n").unwrap();
        root
    }

    fn finish_scan(picker: &mut FilePicker) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn prepared_scan_job(
        picker: &FilePicker,
        name: &'static str,
        files: Vec<PathBuf>,
    ) -> super::WorkerJob<super::ScanResult> {
        let root = picker.root.clone();
        let existing_ranks = picker.candidate_ranks.clone();
        super::WorkerJob::spawn(name, move |permit| {
            super::prepare_scan_result(permit, &root, &existing_ranks, files, None)
        })
    }

    fn listed(picker: &FilePicker) -> Vec<String> {
        let mut names: Vec<String> = picker
            .candidates
            .iter()
            .map(|path| {
                path.strip_prefix(&picker.root)
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn outside_a_project_the_scan_omits_hidden_files_and_the_prompt_says_so() {
        let root = hidden_fixture("hidden-off", false);
        let mut picker = FilePicker::from_directory(&root, test_origin());
        finish_scan(&mut picker);
        assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
        for width in [100, 54] {
            assert!(
                picker.scope_label(width).ends_with("hidden off"),
                "{}",
                picker.scope_label(width)
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inside_a_project_hidden_files_stay_listed() {
        let root = hidden_fixture("hidden-project", true);
        let mut picker = FilePicker::from_directory(&root, test_origin());
        finish_scan(&mut picker);
        assert_eq!(
            listed(&picker),
            [
                ".dotfile.org",
                ".secret/vault.org",
                "open.org",
                "sub/plain.org"
            ]
        );
        assert!(!picker.scope_label(100).contains("hidden"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_query_order_prefers_depth_then_raw_path_length_and_stable_index() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("a/b/tui.rs", b"fn deep() {}\n"),
            ("src/tui.rs", b"fn shallow() {}\n"),
            ("src/tui/deep.rs", b"fn deeper() {}\n"),
            ("very-long-directory/tui.rs", b"fn long_shallow() {}\n"),
            ("a/é.rs", b"fn short_unicode() {}\n"),
            ("a/中.rs", b"fn long_unicode() {}\n"),
            ("z/tie.rs", b"fn first_tie() {}\n"),
            ("a/tie.rs", b"fn second_tie() {}\n"),
        ]);
        let root = fixture.path();
        let current = root.join("a/b/tui.rs");
        let recent = [
            "very-long-directory/tui.rs",
            "src/tui/deep.rs",
            "src/tui.rs",
            "a/中.rs",
            "a/é.rs",
            "z/tie.rs",
            "a/tie.rs",
        ]
        .map(|path| root.join(path));
        let mut picker = FilePicker::new(&current, &recent, test_origin());
        finish_scan(&mut picker);

        picker.query = "tui rs".to_owned();
        picker.refresh();
        assert_eq!(
            picker
                .matches
                .iter()
                .map(|index| picker.candidates[*index]
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned())
                .collect::<Vec<_>>(),
            [
                "src/tui.rs",
                "very-long-directory/tui.rs",
                "a/b/tui.rs",
                "src/tui/deep.rs"
            ],
            "directory depth precedes byte length; byte length orders peers"
        );

        picker.query = "tie rs".to_owned();
        picker.refresh();
        assert_eq!(
            picker
                .matches
                .iter()
                .map(|index| picker.candidates[*index]
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned())
                .collect::<Vec<_>>(),
            ["z/tie.rs", "a/tie.rs"],
            "equal depth and path length keep the original candidate order"
        );

        picker.query = "rs".to_owned();
        picker.refresh();
        let unicode_positions = [root.join("a/é.rs"), root.join("a/中.rs")].map(|path| {
            picker
                .matches
                .iter()
                .position(|index| picker.candidates[*index] == path)
                .unwrap()
        });
        assert!(
            unicode_positions[0] < unicode_positions[1],
            "relative path byte length, not rendered character count, ranks Unicode names"
        );

        picker.query.clear();
        picker.refresh();
        assert_eq!(
            picker.matches,
            (0..picker.candidates.len()).collect::<Vec<_>>(),
            "an empty query keeps current/recent listing order"
        );
        picker.query = "   ".to_owned();
        picker.refresh();
        assert_eq!(
            picker.matches,
            (0..picker.candidates.len()).collect::<Vec<_>>(),
            "a query with no terms keeps current/recent listing order"
        );
        picker.query = " | | ".to_owned();
        picker.refresh();
        assert_eq!(
            picker.matches,
            (0..picker.candidates.len()).collect::<Vec<_>>(),
            "empty OR groups keep current/recent listing order"
        );
    }

    #[test]
    fn keyboard_choice_survives_a_better_async_candidate() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("deep/a-needle.rs", b"fn first() {}\n"),
            ("deep/b-needle.rs", b"fn second() {}\n"),
            ("needle.rs", b"fn shallow() {}\n"),
            ("origin.org", b"* Origin\n"),
        ]);
        let root = fixture.path();
        let first = root.join("deep/a-needle.rs");
        let chosen = root.join("deep/b-needle.rs");
        let shallow = root.join("needle.rs");
        let origin = root.join("origin.org");
        let mut picker = FilePicker::new(
            &first,
            std::slice::from_ref(&chosen),
            (origin.clone(), None),
        );
        picker.query = "needle".to_owned();
        picker.refresh();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        assert_eq!(
            picker.handle(
                Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                None,
                &mut nav,
                &SessionData::with_log(&messages),
                screen,
                test_layout(screen),
            ),
            super::Action::Keep
        );
        assert_eq!(picker.selected_path(), Some(chosen.as_path()));

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "ranked arrow test",
            vec![shallow],
        ));
        finish_scan(&mut picker);
        assert_eq!(picker.selected_path(), Some(chosen.as_path()));
    }

    #[test]
    fn pointer_choice_survives_a_better_async_candidate() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("deep/a-needle.rs", b"fn first() {}\n"),
            ("deep/b-needle.rs", b"fn second() {}\n"),
            ("needle.rs", b"fn shallow() {}\n"),
            ("origin.org", b"* Origin\n"),
        ]);
        let root = fixture.path();
        let first = root.join("deep/a-needle.rs");
        let chosen = root.join("deep/b-needle.rs");
        let shallow = root.join("needle.rs");
        let origin = root.join("origin.org");
        let mut picker = FilePicker::new(
            &first,
            std::slice::from_ref(&chosen),
            (origin.clone(), None),
        );
        picker.query = "needle".to_owned();
        picker.refresh();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = test_layout(screen);
        let panel = layout.frame_panel();
        let row = (picker.candidate_row_start(panel.candidates.y) + 1) as u16;
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        assert_eq!(
            picker.handle(
                Event::Mouse(crossterm::event::MouseEvent {
                    kind: crossterm::event::MouseEventKind::Down(
                        crossterm::event::MouseButton::Left,
                    ),
                    column: 0,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
                None,
                &mut nav,
                &SessionData::with_log(&messages),
                screen,
                layout,
            ),
            super::Action::Keep
        );
        assert_eq!(picker.selected_path(), Some(chosen.as_path()));

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "ranked pointer test",
            vec![shallow],
        ));
        finish_scan(&mut picker);
        assert_eq!(picker.selected_path(), Some(chosen.as_path()));
    }

    #[test]
    fn a_failed_scan_still_ranks_the_known_files() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("nested/z.rs", b"fn z() {}\n"),
            ("a.rs", b"fn a() {}\n"),
        ]);
        let root = fixture.path();
        let later = root.join("nested/z.rs");
        let first = root.join("a.rs");
        let mut picker = FilePicker::new(&later, std::slice::from_ref(&first), test_origin());
        picker.query = "rs".to_owned();
        picker.refresh();
        // A missing scan root fails before discovery. Existing candidates and
        // their cached facts remain usable and must still get their rank order.
        picker.scan_job = Some(super::spawn_scan(
            &root.join("missing"),
            false,
            &picker.candidate_ranks,
            picker.release_ticket.clone(),
        ));
        finish_scan(&mut picker);
        assert_eq!(picker.candidates, [later, first]);
        assert_eq!(picker.matches, [1, 0]);
        assert!(picker.scan_notice.is_some());
    }

    #[test]
    fn scan_publishes_worker_order_even_when_every_discovered_path_is_a_duplicate() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("nested/z.rs", b"fn z() {}\n"),
            ("a.rs", b"fn a() {}\n"),
        ]);
        let root = fixture.path();
        let later = root.join("nested/z.rs");
        let first = root.join("a.rs");
        let mut picker = FilePicker::new(&later, std::slice::from_ref(&first), test_origin());
        picker.query = "rs".to_owned();
        picker.refresh();
        assert_eq!(
            picker.matches,
            [0, 1],
            "pending scan uses valid listing order"
        );

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "duplicate ranked scan test",
            vec![later.clone(), first.clone()],
        ));
        finish_scan(&mut picker);

        assert_eq!(picker.candidates, [later, first]);
        assert_eq!(picker.matches, [1, 0]);
    }

    #[test]
    fn ranking_preparation_is_bounded_and_repeated_filtering_reuses_match_capacity() {
        let root = Path::new("/project");
        let candidates: Vec<_> = (0..512)
            .map(|index| root.join(format!("dir-{}/file-{index:04}.rs", index % 8)))
            .collect();
        let ranks: Vec<_> = candidates
            .iter()
            .map(|path| candidate_facts(root, path).1)
            .collect();
        let permit = super::WorkerPermit::for_test();
        let (ranked, preparation_allocations) =
            crate::alloc_count::count_allocations(|| ranked_order(&permit, &[], &ranks).unwrap());
        assert_eq!(ranked.len(), candidates.len());
        assert!(
            preparation_allocations <= 2,
            "worker rank ordering allocated {preparation_allocations} times"
        );

        let mut picker = FilePicker::from_directory(root, test_origin());
        picker.candidates = candidates;
        (picker.labels, picker.candidate_ranks) =
            super::prepare_candidate_facts(root, &picker.candidates);
        picker.ranked_candidates = ranked
            .into_iter()
            .map(|candidate| match candidate {
                CandidateSource::Existing(index) | CandidateSource::Discovered(index) => index,
            })
            .collect();
        picker.matches = (0..picker.candidates.len()).collect();
        picker.query = "rs".to_owned();
        picker.refresh();
        let ranked_before = picker.ranked_candidates.clone();
        let capacity = picker.matches.capacity();
        let (_, broad_allocations) =
            crate::alloc_count::count_allocations(|| picker.refilter(None));
        picker.query = "not-a-match".to_owned();
        picker.refilter(None);
        assert!(picker.matches.is_empty());
        assert_eq!(picker.matches.capacity(), capacity);
        picker.query = "rs".to_owned();
        let (_, broad_again_allocations) =
            crate::alloc_count::count_allocations(|| picker.refilter(None));
        assert_eq!(picker.matches.len(), picker.candidates.len());
        assert_eq!(picker.matches.capacity(), capacity);
        assert_eq!(picker.ranked_candidates, ranked_before);
        assert_eq!(
            broad_again_allocations, broad_allocations,
            "repeated broad filtering has no ranking rebuild or match-growth work"
        );
    }

    #[test]
    fn an_untouched_query_default_adopts_a_better_async_result() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("deep/needle.rs", b"fn deep() {}\n"),
            ("needle.rs", b"fn shallow() {}\n"),
        ]);
        let root = fixture.path();
        let current = root.join("deep/needle.rs");
        let shallow = root.join("needle.rs");
        let mut picker = FilePicker::new(&current, &[], test_origin());
        picker.query = "needle".to_owned();
        picker.refresh();
        assert_eq!(picker.selected_path(), Some(current.as_path()));

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "ranked picker test",
            vec![shallow],
        ));
        finish_scan(&mut picker);

        assert_eq!(
            picker.selected_path(),
            Some(root.join("needle.rs").as_path())
        );
    }

    #[test]
    fn a_noop_home_choice_survives_a_better_async_candidate_without_cancelling_enter() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("deep/needle.rs", b"fn deep() {}\n"),
            ("needle.rs", b"fn shallow() {}\n"),
            ("origin.org", b"* Origin\n"),
        ]);
        let root = fixture.path();
        let current = root.join("deep/needle.rs");
        let shallow = root.join("needle.rs");
        let origin = root.join("origin.org");
        let mut picker = FilePicker::new(&current, &[], (origin.clone(), None));
        picker.query = "needle".to_owned();
        picker.refresh();
        picker.preview.pending_accept = true;
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        assert_eq!(
            picker.handle(
                Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
                None,
                &mut nav,
                &SessionData::with_log(&messages),
                screen,
                test_layout(screen),
            ),
            super::Action::Keep
        );
        assert_eq!(picker.selected_path(), Some(current.as_path()));
        assert!(
            picker.preview.pending_accept,
            "Home on the first match is a no-op"
        );

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "ranked Home test",
            vec![shallow],
        ));
        finish_scan(&mut picker);

        assert_eq!(picker.selected_path(), Some(current.as_path()));
        assert!(picker.preview.pending_accept);
    }

    #[test]
    fn an_entered_selection_survives_async_ranking_and_keeps_pending_acceptance() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            (".git/config", b"[core]\n"),
            ("deep/needle.rs", b"fn deep() {}\n"),
            ("needle.rs", b"fn shallow() {}\n"),
            ("origin.org", b"* Origin\n"),
        ]);
        let root = fixture.path();
        let current = root.join("deep/needle.rs");
        let shallow = root.join("needle.rs");
        let origin = root.join("origin.org");
        let mut picker = FilePicker::new(&current, &[], (origin.clone(), None));
        picker.query = "needle".to_owned();
        picker.refresh();
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let mut nav = window(&origin, screen.height);
        let messages = MessageLog::default();
        let action = picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None,
            &mut nav,
            &SessionData::with_log(&messages),
            screen,
            test_layout(screen),
        );
        assert_eq!(action, super::Action::Keep);
        assert!(picker.preview.pending_accept);
        assert_eq!(picker.selected_path(), Some(current.as_path()));

        picker.scan_job = Some(prepared_scan_job(
            &picker,
            "ranked pending-enter test",
            vec![shallow],
        ));
        finish_scan(&mut picker);

        assert_eq!(picker.selected_path(), Some(current.as_path()));
        assert!(picker.preview.pending_accept);
    }

    #[test]
    fn toggling_hidden_rescans_both_ways_and_keeps_the_query_and_selection() {
        let root = hidden_fixture("hidden-toggle", false);
        let mut picker = FilePicker::from_directory(&root, test_origin());
        finish_scan(&mut picker);
        picker.query = "org".to_owned();
        picker.input_cursor = 3;
        picker.refresh();
        let kept = root.join("sub/plain.org");
        let position = picker
            .matches
            .iter()
            .position(|index| picker.candidates[*index] == kept)
            .unwrap();
        picker.selected = position;
        assert!(picker.toggle_hidden());
        finish_scan(&mut picker);
        assert_eq!(listed(&picker).len(), 4, "{:?}", listed(&picker));
        assert!(!picker.scope_label(100).contains("hidden off"));
        assert_eq!(picker.query, "org");
        assert_eq!(picker.selected_path(), Some(kept.as_path()));
        // Hidden files are matched too, not only listed.
        picker.query = "vault".to_owned();
        picker.refresh();
        assert_eq!(
            picker.selected_path(),
            Some(root.join(".secret/vault.org").as_path())
        );
        picker.query = "org".to_owned();
        picker.refilter(Some(&kept));
        assert!(picker.toggle_hidden());
        // The hidden entries go at once, before the rescan lands.
        assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
        finish_scan(&mut picker);
        assert_eq!(listed(&picker), ["open.org", "sub/plain.org"]);
        assert_eq!(picker.query, "org");
        assert_eq!(picker.selected_path(), Some(kept.as_path()));
        assert!(picker.scope_label(54).ends_with("hidden off"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_root_decides_hidden_again_unless_the_user_chose() {
        let outer = hidden_fixture("hidden-root", false);
        let project = outer.join("proj");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(project.join(".hid")).unwrap();
        fs::write(project.join(".hid/h.org"), "* H\n").unwrap();
        let mut picker = FilePicker::from_directory(&outer, test_origin());
        assert!(!picker.show_hidden);
        assert!(picker.change_root(picker.new_search(project.clone()), RootChange::New));
        assert!(picker.show_hidden);
        finish_scan(&mut picker);
        assert!(listed(&picker).contains(&".hid/h.org".to_owned()));
        assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
        assert!(!picker.show_hidden);
        // An explicit choice sticks across roots.
        assert!(picker.toggle_hidden());
        assert!(picker.show_hidden);
        assert!(picker.change_root(picker.new_search(project), RootChange::New));
        assert!(picker.show_hidden);
        assert!(picker.toggle_hidden());
        assert!(picker.change_root(picker.new_search(outer.clone()), RootChange::New));
        assert!(!picker.show_hidden);
        fs::remove_dir_all(outer).unwrap();
    }

    #[test]
    fn hidden_means_a_dot_name_anywhere_in_the_relative_path() {
        for hidden in [".a", "x/.b/c", "x/.c"] {
            assert!(super::is_hidden(Path::new(hidden)), "{hidden}");
        }
        for shown in ["a", "x/b.org", "a.b/c"] {
            assert!(!super::is_hidden(Path::new(shown)), "{shown}");
        }
    }

    #[test]
    fn a_project_scan_lists_no_binary_files() {
        let root = std::env::temp_dir().join(format!("ov-binary-scan-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for (name, bytes) in [
            ("keep.txt", &b"text"[..]),
            ("keep.svg", b"<svg/>"),
            ("pic.png", b"x"),
            ("data.gz", b"x"),
            ("blob", b"a\0b"),
        ] {
            fs::write(root.join(name), bytes).unwrap();
        }
        let scan = super::scan_project(&super::WorkerPermit::for_test(), &root, true, &[]).unwrap();
        let names: Vec<_> = scan
            .files
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["keep.svg", "keep.txt"]);
        fs::remove_dir_all(&root).unwrap();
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
            move |permit| super::scan_project(permit, &scan_root, true, &[]),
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
            .as_ref()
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
        let mut picker = FilePicker::from_directory(&root, test_origin());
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
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, 24);
        // Key repeat: a move every 15 ms, polled between moves as the event
        // loop does. A debounce that waits for 30 ms of quiet would show
        // nothing until the run ended.
        let mut shown = Vec::new();
        for _ in 0..files.len() {
            picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
            std::thread::sleep(std::time::Duration::from_millis(15));
            while picker.preview.poll(&mut nav).is_some() {}
            if let Some(line) = nav.app.outline.first() {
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

    /// Org files `note-00.org`… with `body_lines` lines each.
    fn notes(root: &Path, count: usize, body_lines: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|index| {
                let path = root.join(format!("note-{index:02}.org"));
                fs::write(
                    &path,
                    format!("* Note {index}\n{}", "body\n".repeat(body_lines)),
                )
                .unwrap();
                path
            })
            .collect()
    }

    #[test]
    fn after_a_run_stops_only_the_landed_selection_is_published() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-stop-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files = notes(&root, 12, 4000);
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, 24);
        // A held key: a move every 5 ms, polled between moves.
        for _ in 0..files.len() - 1 {
            picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
            std::thread::sleep(std::time::Duration::from_millis(5));
            while picker.preview.poll(&mut nav).is_some() {}
            picker.step(1, false);
        }
        // The run stops on the last file: whatever older load finishes now,
        // nothing but the landed file is ever published.
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        let landed = "Note 11".to_owned();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut published = Vec::new();
        while picker.preview.waiting() {
            if picker.preview.poll(&mut nav).is_some() {
                published.push(nav.app.outline[0].path.clone());
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(published, [landed]);
        fs::remove_dir_all(root).unwrap();
    }

    /// Runs `moves` inputs over the preview of small Org notes as a held key
    /// or wheel faster than the event loop polls: every load finishes
    /// before the next input and nothing is polled until the run stops.
    /// Returns what the first poll after the run publishes.
    fn run_without_polls(moves: usize, input: impl Fn(&FilePicker, usize) -> Event) -> String {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-pile-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files = notes(&root, moves + 1, 1);
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, screen.height);
        picker.show_selection(&mut nav, &session, screen.height);
        for _ in 0..moves {
            picker.preview.wait_loaded();
            let event = input(&picker, screen.height);
            assert_eq!(
                picker.handle(event, None, &mut nav, &session, screen, test_layout(screen)),
                Action::Keep
            );
        }
        picker.preview.wait_loaded();
        // One poll: the landed file's own load is there, behind the loads
        // of every file the run passed.
        assert!(picker.preview.poll(&mut nav).is_some(), "nothing published");
        let shown = nav.app.outline[0].path.clone();
        fs::remove_dir_all(root).unwrap();
        shown
    }

    #[test]
    fn a_held_key_that_outruns_the_polls_lands_on_its_selection_at_once() {
        let down =
            |_: &FilePicker, _: usize| Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(run_without_polls(8, down), "Note 8");
    }

    #[test]
    fn a_wheel_run_that_outruns_the_polls_lands_on_its_selection_at_once() {
        let wheel = |picker: &FilePicker, height: usize| {
            let panel = test_layout(ScreenSize { width: 80, height }).frame_panel();
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollDown,
                column: 4,
                row: picker.candidate_row_start(panel.candidates.y) as u16,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(run_without_polls(8, wheel), "Note 8");
    }

    #[test]
    fn loaded_preview_adoption_does_not_wait_for_a_second_frame_clock() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-adoption-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files = notes(&root, 4, 1);
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, 24);
        // The frame's output clock is tested by frame pacing. Lending an
        // interval to nested preparation must not gate state adoption too.
        picker
            .preview
            .set_frame_interval(std::time::Duration::from_secs(10));
        for _ in 0..files.len() {
            let expected = picker.selected_path().unwrap().to_owned();
            picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
            picker.preview.wait_loaded();
            assert!(picker.preview.poll(&mut nav).is_some());
            assert!(!picker.preview.waiting());
            assert_eq!(nav.app.buffer.path(), expected);
            picker.step(1, false);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ready_previews_adopt_during_scroll_runs_at_phone_and_desktop_widths() {
        use crate::tui::input_pace::Motion;
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ov-preview-scroll-adoption-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        fs::write(&origin, "* Origin\n").unwrap();
        let files = notes(&root, 4, 1);
        for width in [54, 100] {
            let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
            let mut nav = window(&origin, 24);
            nav.window_mut().fit(width, 24);
            picker
                .preview
                .set_frame_interval(std::time::Duration::from_secs(10));
            for _ in 0..files.len() {
                nav.pace.motion(Motion::Line(1), std::time::Instant::now());
                let expected = picker.selected_path().unwrap().to_owned();
                picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
                picker.preview.wait_loaded();
                assert!(picker.preview.poll(&mut nav).is_some());
                assert!(!picker.preview.waiting());
                assert_eq!(nav.app.buffer.path(), expected);
                picker.step(1, false);
            }
        }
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
        let mut picker = FilePicker::marked_buffers(&origin, &files, test_origin());
        let mut nav = window(&origin, 24);
        for _ in 0..files.len() {
            picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
            picker.step(1, false);
        }
        picker.show_selection(&mut nav, &SessionData::with_log(&MessageLog::default()), 24);
        picker.preview.settle(&mut nav);
        let last = files.last().unwrap();
        assert!(picker.preview.ready_for(&(last.clone(), None)));
        assert_eq!(nav.app.outline[0].path, "Note 29");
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
        let mut picker = FilePicker::new(&current, std::slice::from_ref(&target), test_origin());
        picker.step(1, false);
        assert_eq!(picker.selected_path(), Some(target.as_path()));
        // Enter while the preview is still loading, and a status to keep.
        picker.preview.pending_accept = true;
        picker.preview.error = Some("Preview failed for x: y".to_owned());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll_scan() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(picker.match_count() > 20);
        assert_eq!(picker.selected_path(), Some(target.as_path()));
        assert!(picker.preview.pending_accept);
        assert_eq!(picker.echo(), Some("Preview failed for x: y"));
        // Editing the query is what resets them.
        picker.query = "a-0".to_owned();
        picker.refresh();
        assert!(!picker.preview.pending_accept);
        assert!(picker.preview.error.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_utf8_names_and_include_aliases_list_real_files_once() {
        use crate::platform::ffi::OsStrExt;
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
        let mut picker = FilePicker::from_directory(&root, test_origin());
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
    #[test]
    fn published_navigation_overrides_virtual_defaults_and_keeps_explicit_roots() {
        let root = toggle_fixture("provider-navigation");
        let home = root.join("notes/deep");
        let navigation = crate::resource::NavigationContext {
            directory: home.clone(),
            project_root: Some(root.clone()),
        };
        let current = crate::frontend::virtual_path("cards:other-project/packet.org").unwrap();
        let target = root.join("top.md");
        let mut picker = FilePicker::with_navigation(
            &current,
            std::slice::from_ref(&target),
            test_origin(),
            Some(&navigation),
        );
        assert_eq!(picker.root, root);
        assert_eq!(picker.root_policy.invocation_directory, home);
        assert_eq!(picker.selected_path(), Some(target.as_path()));
        assert!(picker.toggle_root().unwrap());
        assert_eq!(picker.root, home);
        assert!(picker.toggle_root().unwrap());
        assert_eq!(picker.root, root);
        let explicit = crate::frontend::root(&current).unwrap();
        let explicit_picker = FilePicker::starting_at(
            &current,
            &[],
            test_origin(),
            Some(explicit.clone()),
            Some(&navigation),
        );
        assert_eq!(explicit_picker.root, explicit);
        assert_eq!(explicit_picker.root_policy.project_root, Some(root.clone()));
        let launcher = FilePicker::from_directory(&explicit, test_origin());
        assert_eq!(launcher.root, explicit);
        let default = FilePicker::with_navigation(&current, &[], test_origin(), None);
        assert_eq!(default.root, explicit);
        let marks = FilePicker::marked_buffers_with_navigation(
            &current,
            &[current.clone(), target],
            test_origin(),
            Some(&navigation),
        );
        assert_eq!(marks.root, root);
        assert_eq!(marks.match_count(), 2);
        drop((picker, explicit_picker, launcher, default, marks));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_only_navigation_does_not_infer_a_project_from_the_resource_uri() {
        let root = toggle_fixture("directory-only-navigation");
        let navigation = crate::resource::NavigationContext {
            directory: root.join("notes/deep"),
            project_root: None,
        };
        let current = crate::frontend::virtual_path("cards:project/single.org").unwrap();
        let picker = FilePicker::with_navigation(&current, &[], test_origin(), Some(&navigation));
        assert_eq!(picker.root, navigation.directory);
        assert_eq!(
            picker.root_policy.invocation_directory,
            navigation.directory
        );
        assert!(picker.root_policy.project_root.is_none());
        drop(picker);
        fs::remove_dir_all(root).unwrap();
    }

    /// A picker under `$HOME` with long nested labels, so the root label shows
    /// `~` and every row label truncates at phone width.
    fn drawing_picker(query: &str) -> FilePicker {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set for tests"));
        let root = home.join("ov-c707");
        let mut picker = FilePicker::from_directory(&root, test_origin());
        picker.candidates = (0..40)
            .map(|index| {
                root.join(format!(
                    "gamma-directory/delta-directory/epsilon-directory/file-{index:02}.rs"
                ))
            })
            .collect();
        (picker.labels, picker.candidate_ranks) =
            super::prepare_candidate_facts(&root, &picker.candidates);
        picker.ranked_candidates = (0..picker.candidates.len()).collect();
        picker.query = query.to_owned();
        picker.input_cursor = query.len();
        picker.refresh();
        picker
    }

    #[test]
    fn endpoint_intent_preserves_pending_accept_and_errors_only_for_noops() {
        use crate::tui::search_ui::{MenuInteraction, SearchKeyAction};
        for (query, last, explicit, changed) in [
            ("missing", false, false, false),
            ("file", false, true, false),
            ("file", true, true, true),
        ] {
            let mut picker = drawing_picker(query);
            picker.preview.pending_accept = true;
            picker.preview.error = Some("previous error".into());
            assert_eq!(
                picker.apply_menu_action(
                    SearchKeyAction::Endpoint(last),
                    KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
                ),
                changed
            );
            assert_eq!(picker.selection_explicit, explicit);
            assert_eq!(picker.preview.pending_accept, !changed);
            assert_eq!(picker.preview.error.is_some(), !changed);
        }
    }

    #[test]
    fn resolved_commands_own_file_query_and_cancellation() {
        use crate::tui::keymap::Command;
        let mut picker = drawing_picker("file");
        picker.input_cursor = 0;
        let screen = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut nav = window(Path::new("/nonexistent/origin.org"), screen.height);
        let messages = MessageLog::default();
        let session = SessionData::with_log(&messages);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert_eq!(
            picker.handle_command(
                key(KeyCode::Esc),
                Some(Command::InputEnd),
                &mut nav,
                &session,
                screen,
                test_layout(screen)
            ),
            Action::Keep
        );
        assert_eq!(picker.input_cursor, 4);
        for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Backspace] {
            assert_eq!(
                picker.handle_command(
                    key(code),
                    None,
                    &mut nav,
                    &session,
                    screen,
                    test_layout(screen)
                ),
                Action::Keep
            );
            assert_eq!(picker.query, "file");
        }
        assert_eq!(
            picker.handle_command(
                key(KeyCode::Char('!')),
                Some(Command::MenuCancel),
                &mut nav,
                &session,
                screen,
                test_layout(screen)
            ),
            Action::Closed
        );
    }

    /// A warmed frame allocates only what the matcher costs to build, which
    /// C172 owns: no scope label, prompt, row label or range allocation.
    #[test]
    fn warmed_draw_allocates_only_the_matcher() {
        for width in [100, 54] {
            let picker = drawing_picker("file");
            let screen = ScreenSize { width, height: 30 };
            let layout = test_layout(screen);
            let mut canvas = Canvas::new(width, 30);
            picker.draw(&mut canvas, screen, layout).unwrap();
            assert!(picker.matches.len() >= layout.panel.candidates.height);
            let (_, matcher) = crate::alloc_count::count_allocations(|| {
                std::hint::black_box(crate::tui::Orderless::with_options(
                    &picker.query,
                    crate::search_pattern::QueryOptions::PATH,
                ))
            });
            let (_, drawn) = crate::alloc_count::count_allocations(|| {
                picker.draw(&mut canvas, screen, layout).unwrap()
            });
            let prompt = canvas.row_text(layout.panel.prompt.y);
            let first = canvas.row_text(layout.panel.candidates.y);
            // Not vacuous: the frame shows the `~` scope and cut row labels.
            if width == 100 {
                assert!(prompt.contains("Find file ~/"), "{prompt:?}");
            }
            assert!(first.contains("file-"), "{first:?}");
            assert_eq!(first.contains('…'), width == 54, "{first:?}");
            assert_eq!(
                drawn, matcher,
                "width {width}: draw allocated {drawn} times, the matcher {matcher}"
            );
        }
    }

    #[test]
    fn scope_label_is_cached_per_root_width_and_hidden_flag() {
        let mut picker = drawing_picker("file");
        let draw = |picker: &FilePicker, width: usize| {
            let screen = ScreenSize { width, height: 30 };
            let layout = test_layout(screen);
            let mut canvas = Canvas::new(width, 30);
            picker.draw(&mut canvas, screen, layout).unwrap();
            canvas.row_text(layout.panel.prompt.y)
        };
        let sentinel = |picker: &FilePicker| {
            picker.draw_cache.borrow_mut().scope = "SENTINEL".to_owned();
        };
        let before = draw(&picker, 100);
        assert!(before.contains("Find file ~/"), "{before:?}");
        // A repeated frame reuses the label rather than building it again.
        sentinel(&picker);
        assert!(draw(&picker, 100).contains("SENTINEL"));
        // A different width, root or hidden flag rebuilds it.
        let narrow = draw(&picker, 54);
        assert!(!narrow.contains("SENTINEL"), "{narrow:?}");
        sentinel(&picker);
        assert!(draw(&picker, 54).contains("SENTINEL"));
        assert!(!draw(&picker, 100).contains("SENTINEL"));
        sentinel(&picker);
        picker.show_hidden = !picker.show_hidden;
        let toggled = draw(&picker, 100);
        assert!(!toggled.contains("SENTINEL"), "{toggled:?}");
        assert_eq!(toggled.contains("hidden off"), !picker.show_hidden);
        sentinel(&picker);
        picker.root = picker.root.join("gamma-directory");
        let moved = draw(&picker, 100);
        assert!(!moved.contains("SENTINEL"), "{moved:?}");
        assert!(moved.contains("gamma-directory"), "{moved:?}");
    }
}
