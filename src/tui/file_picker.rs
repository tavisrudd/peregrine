//! Project file completion with bounded preview work.

mod release;

use super::async_open::{Ended, WorkerJob, WorkerPermit};
use super::label::{color_directory_segments_into, compact_path_label, compact_path_label_into};
use super::navigation::buffer_list::visits_a_file;
use super::navigation::{BufferKey, Navigation};
use super::preview::{Landing, Preview, PreviewOptions, Target};
use super::visit_ring::{RingEntry, VisitRing};
use super::window::{FrameLayout, IconLabelRequest, LocationScope, ResponsivePolicy};
use super::{
    Orderless, SEARCH_PROMPT_STYLE,
    canvas::Canvas,
    search_ui::{SearchSelection, begin_result, end_result, match_patch},
    visible_width,
};
use super::{ScreenSize, ViewCommand, search_ui, source_view};
use crate::document::project_root;
use crate::file_link::map_path;
use crate::mode::ModeCapabilities as _;
use crate::mode::SessionData;
use crate::paths::display_home_path;
use crate::platform::ffi::OsStrExt;
use crossterm::event::{Event, KeyEventKind};
use pere_core::mode::Catalog;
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
            .map_or_default(|directory| directory.components().count()),
        relative_path_bytes: relative.as_os_str().as_bytes().len(),
    }
}

/// Prepare a candidate's display label and order facts from one root-relative
/// path calculation. Filtering itself only uses the cached label and rank.
fn candidate_facts(catalog: &Catalog, root: &Path, path: &Path) -> (CandidateLabel, CandidateRank) {
    let relative = path.strip_prefix(root).unwrap_or(path);
    candidate_facts_for_relative(catalog, path, relative)
}

fn candidate_facts_for_relative(
    catalog: &Catalog,
    path: &Path,
    relative: &Path,
) -> (CandidateLabel, CandidateRank) {
    let rank = candidate_rank(relative);
    (candidate_label_for_relative(catalog, path, relative), rank)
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
    let absolute = crate::paths::absolute_from_working_directory(current);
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
        let file = directory.join(".pere-related-map");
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
    /// Display label and icon of each candidate, computed once per candidate
    /// and root from the mode the session catalog selects for it.
    labels: Vec<CandidateLabel>,
    /// The session catalog that selects each candidate's mode.
    catalog: Arc<Catalog>,
    /// Relative-path sort keys, aligned with `candidates` and `labels`.
    candidate_ranks: Vec<CandidateRank>,
    /// Candidate indices ordered for nonempty project-file queries. The scan
    /// worker replaces its valid provisional listing order with the ranked order.
    ranked_candidates: Vec<usize>,
    matches: Vec<usize>,
    filter_history: super::entry_view::FilterHistory,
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
    fn endpoint_intent(&mut self) {
        if self.match_count() > 0 {
            self.selection_explicit = true;
        }
    }
    /// A moving selection drops an `Enter` waiting for the preview and the
    /// previous preview's error.
    fn selection_key(&mut self) {
        self.selection_explicit = true;
        self.preview.pending_accept = false;
        self.preview.error = None;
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
                    action => changed = search_ui::menu_action!(self, action, key),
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
        let generator = nav.registry.modes.mode_for(&path).generator();
        let preparation = generator.map(|generator| {
            Arc::new(super::entry_view::Retired::new(generator.request(session)))
                as Arc<dyn super::preview::TargetPreparation>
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
                text: None,
                preparation,
                search: None,
            },
            nav,
        );
    }

    /// Find file from `current`, listing `recent` first; `origin` is the
    /// buffer on screen.
    #[cfg(test)]
    pub(super) fn new(current: &Path, recent: &[PathBuf], origin: BufferKey) -> Self {
        Self::with_navigation(
            current,
            recent,
            &HashSet::new(),
            origin,
            None,
            crate::test_fixtures::catalog(),
        )
    }

    /// Find file from `current`, listing `recent` first except the files in
    /// `known_absent`, the last check's answer (see
    /// [`Navigation::known_absent`]); `origin` is the buffer on screen.
    pub(super) fn with_navigation(
        current: &Path,
        recent: &[PathBuf],
        known_absent: &HashSet<PathBuf>,
        origin: BufferKey,
        navigation: Option<&crate::resource::NavigationContext>,
        catalog: Arc<Catalog>,
    ) -> Self {
        Self::starting_at(
            current,
            recent,
            known_absent,
            origin,
            (None, navigation),
            catalog,
        )
    }

    /// A picker for the buffer `current`, searching from `root` when given
    /// and otherwise from the related-files root or project root. It lists
    /// `current` and `recent` from last known state and never stats them:
    /// one known gone drops when [`Self::drop_known_absent`] hears so.
    fn starting_at(
        current: &Path,
        recent: &[PathBuf],
        known_absent: &HashSet<PathBuf>,
        origin: BufferKey,
        (root, navigation): (Option<PathBuf>, Option<&crate::resource::NavigationContext>),
        catalog: Arc<Catalog>,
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
            if known_absent.contains(path) || !visits_a_file(&catalog, path) {
                continue;
            }
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            if known_junk(relative) || !seen.insert(path.to_owned()) {
                continue;
            }
            let (label, rank) = candidate_facts_for_relative(&catalog, path, relative);
            candidates.push(path.to_owned());
            labels.push(label);
            candidate_ranks.push(rank);
        }
        let matches = (0..candidates.len()).collect();
        let show_hidden = hidden_by_default(&root);
        let ranked_candidates = (0..candidates.len()).collect();
        let release_ticket = Some(release::Ticket::new());
        let scan_job = spawn_scan(
            &root,
            show_hidden,
            &candidate_ranks,
            release_ticket.clone(),
            catalog.clone(),
        );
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
            catalog,
            candidates,
            candidate_ranks,
            ranked_candidates,
            matches,
            filter_history: Default::default(),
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
            &HashSet::new(),
            origin,
            (Some(directory.to_owned()), None),
            crate::test_fixtures::catalog(),
        )
    }

    #[cfg(test)]
    pub(super) fn marked_buffers(current: &Path, marks: &[PathBuf], origin: BufferKey) -> Self {
        Self::marked_buffers_with_navigation(
            current,
            marks,
            origin,
            None,
            crate::test_fixtures::catalog(),
        )
    }

    pub(super) fn marked_buffers_with_navigation(
        current: &Path,
        marks: &[PathBuf],
        origin: BufferKey,
        navigation: Option<&crate::resource::NavigationContext>,
        catalog: Arc<Catalog>,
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
            .map(|path| candidate_label(&catalog, &root, path))
            .collect();
        Self {
            kind: PickerKind::MarkedBuffers,
            root,
            root_policy,
            labels,
            catalog,
            candidates,
            candidate_ranks: Vec::new(),
            ranked_candidates: Vec::new(),
            matches,
            filter_history: Default::default(),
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
        self.filter_history.clear();
        self.labels = candidates
            .iter()
            .map(|path| candidate_label(&self.catalog, &self.root, path))
            .collect();
        self.candidates = candidates;
        self.refilter(selected.as_deref());
        true
    }

    /// The files listed so far, in candidate order.
    pub(super) fn candidate_paths(&self) -> &[PathBuf] {
        &self.candidates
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

    fn push_candidate(&mut self, path: PathBuf, label: CandidateLabel, rank: CandidateRank) {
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
                if let Some(wanted) = self.wanted_selection.take()
                    && wanted.landed == selected_path
                {
                    selected_path = Some(wanted.path);
                    self.selection_explicit = true;
                }
                self.filter_history.clear();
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
            self.catalog.clone(),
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
        self.filter_history.clear();
        let root = &self.root;
        let catalog = &self.catalog;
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
            let (label, rank) = candidate_facts_for_relative(catalog, path, relative);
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

    /// Drops the project files that the session's last existence check
    /// found gone (see [`Navigation::check_files`]), keeping the query and
    /// the selected file when it stays. True when a row went. Call only
    /// when that answer changes, never on a warm frame.
    pub(super) fn drop_known_absent(&mut self, absent: &HashSet<PathBuf>) -> bool {
        if !matches!(self.kind, PickerKind::ProjectFiles)
            || absent.is_empty()
            || !self.candidates.iter().any(|path| absent.contains(path))
        {
            return false;
        }
        let selected = self.selected_path().map(Path::to_owned);
        self.filter_history.clear();
        let candidates = std::mem::take(&mut self.candidates);
        let labels = std::mem::take(&mut self.labels);
        let ranks = std::mem::take(&mut self.candidate_ranks);
        // Each old candidate index's new one, `None` for a dropped row.
        let mut moved = Vec::with_capacity(candidates.len());
        for ((path, label), rank) in candidates.into_iter().zip(labels).zip(ranks) {
            if absent.contains(&path) {
                moved.push(None);
            } else {
                moved.push(Some(self.candidates.len()));
                self.push_candidate(path, label, rank);
            }
        }
        self.ranked_candidates = self
            .ranked_candidates
            .iter()
            .filter_map(|old| moved[*old])
            .collect();
        // A scan under way merges against the candidates it was given;
        // scan again from the ones that stay.
        if self.scan_job.is_some() {
            self.scan_job = Some(spawn_scan(
                &self.root,
                self.show_hidden,
                &self.candidate_ranks,
                self.release_ticket.clone(),
                self.catalog.clone(),
            ));
        }
        self.refilter(selected.as_deref());
        true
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
            self.catalog.clone(),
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
        let ranked = matches!(self.kind, PickerKind::ProjectFiles) && !query.groups.is_empty();
        let ordinary = if ranked { 0..0 } else { 0..self.labels.len() };
        let ordered = if ranked {
            self.ranked_candidates.as_slice()
        } else {
            &[]
        };
        self.filter_history.filter(
            &self.query,
            crate::search_pattern::QueryOptions::PATH,
            ranked,
            &mut self.matches,
            ordinary.chain(ordered.iter().copied()),
            |index, matcher| matcher.matches(&self.labels[index].text),
        );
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
                format!("Find file ({})", pere_text::sanitize_label(&name))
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
        crate::tui::search_ui::draw_minibuffer_query(
            canvas,
            panel.prompt,
            &cache.prompt,
            &self.query,
            self.input_cursor,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let candidates_start = self.candidate_row_start(0);
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher =
            Orderless::with_options(&self.query, crate::search_pattern::QueryOptions::PATH);
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            let pere_core::mode::Icon {
                glyph,
                face: icon_face,
                ..
            } = self.labels[index].icon;
            let presentation = ResponsivePolicy::file_icon(IconLabelRequest {
                allocated_columns: width,
                glyph_cells: visible_width(glyph),
            });
            let show_icon = presentation.show_glyph;
            compact_path_label_into(
                &self.labels[index].text,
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
fn prepare_candidate_facts(
    catalog: &Catalog,
    root: &Path,
    paths: &[PathBuf],
) -> (Vec<CandidateLabel>, Vec<CandidateRank>) {
    let mut labels = Vec::with_capacity(paths.len());
    let mut ranks = Vec::with_capacity(paths.len());
    for path in paths {
        let (label, rank) = candidate_facts(catalog, root, path);
        labels.push(label);
        ranks.push(rank);
    }
    (labels, ranks)
}

/// A candidate's display label and icon, both from the one mode selection
/// made when the candidate is prepared; painting reuses them.
struct CandidateLabel {
    text: String,
    icon: pere_core::mode::Icon,
}

fn candidate_label(catalog: &Catalog, root: &Path, path: &Path) -> CandidateLabel {
    let relative = path.strip_prefix(root).unwrap_or(path);
    candidate_label_for_relative(catalog, path, relative)
}

fn candidate_label_for_relative(catalog: &Catalog, path: &Path, relative: &Path) -> CandidateLabel {
    let mode = catalog.mode_for(path);
    let text = crate::frontend::label(path)
        .or_else(|| crate::paths::stdin_name(path))
        .or_else(|| mode.buffer_name(path))
        .unwrap_or_else(|| display_home_path(relative));
    CandidateLabel {
        text,
        icon: mode.icon(),
    }
}

/// Worker-prepared file labels and rank order for a project scan. `notice`
/// says why its listing may be incomplete.
struct ScanResult {
    files: Vec<PathBuf>,
    labels: Vec<CandidateLabel>,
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
    catalog: &Catalog,
) -> Result<ScanResult, String> {
    let mut labels = Vec::with_capacity(files.len());
    let mut file_ranks = Vec::with_capacity(files.len());
    for (index, path) in files.iter().enumerate() {
        if index % 256 == 0 && permit.cancelled() {
            return Err("cancelled".to_owned());
        }
        let (label, rank) = candidate_facts(catalog, root, path);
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
    catalog: Arc<Catalog>,
) -> WorkerJob<ScanResult> {
    let scan_root = root.to_owned();
    let existing_ranks = existing_ranks.to_vec();
    WorkerJob::spawn_waking_with_deadline("Project scan", SCAN_DEADLINE, move |permit| {
        // Locals unwind in reverse order: captured ranks must go before the
        // lifetime ticket, including when scanning panics.
        let scan_ticket = release_ticket;
        let scan_ranks = existing_ranks;
        let result = match scan_project(permit, &scan_root, hidden, &scan_ranks, &catalog) {
            Ok(result) => Ok(result),
            Err(error) if !permit.cancelled() => prepare_scan_result(
                permit,
                &scan_root,
                &scan_ranks,
                Vec::new(),
                Some(error),
                &catalog,
            ),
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
    catalog: &Catalog,
) -> Result<ScanResult, String> {
    if let Some(uri) = crate::frontend::uri(root) {
        let client = crate::frontend::active().ok_or("controller disconnected")?;
        let files = client
            .list(permit, &uri)
            .map_err(|error| error.to_string())?;
        return prepare_scan_result(permit, root, existing_ranks, files, None, catalog);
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
    prepare_scan_result(permit, root, existing_ranks, files, notice, catalog)
}

fn include_listing(
    permit: &WorkerPermit,
    root: &Path,
    include_file: &Path,
    hidden: bool,
) -> Result<(Vec<PathBuf>, bool), String> {
    let snapshot = crate::loading::read_file_snapshot_bounded(include_file, permit, 1024 * 1024)
        .map_err(|error| {
            format!(
                "Could not read {}: {error}",
                display_home_path(include_file)
            )
        })?;
    let source = snapshot.bytes.text().map_err(|error| {
        format!(
            "Could not read {}: {error}",
            display_home_path(include_file)
        )
    })?;
    let mut include_paths = include_entries(root, source, || permit.check())?;
    include_paths.sort();
    include_paths.dedup();
    if include_paths.is_empty() {
        return Ok((Vec::new(), false));
    }
    rg_files(permit, root, &include_paths, true, hidden)
}

/// Normalize and validate entries, checking cancellation before each path probe.
fn include_entries(
    root: &Path,
    source: &str,
    mut check: impl FnMut() -> Result<(), String>,
) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for line in source.lines() {
        check()?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let path = normalize_lexically(&root.join(line));
        let path = path.strip_prefix(root).map_or(path.clone(), Path::to_owned);
        if root.join(&path).exists() {
            paths.push(path);
        }
    }
    Ok(paths)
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
        return Err(pere_text::external_message(&output.stderr));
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
mod tests;
