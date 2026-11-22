//! Native zoxide facts presented by the shared generated-entry controller.
use crate::directory::DirectorySource;
use crate::root_policy::RootPolicy;
use crate::tui::highlight_excerpt;
mod database;
use super::ScreenSize;
use super::canvas::Canvas;
use super::entry_view::{self, EntryWindow};
use super::file_picker::FilePicker;
use super::keymap::Command;
use super::navigation::{BufferKey, Navigation};
use super::overlay::{BackgroundWork, EntryHost};
use crate::entry_source::{
    EntryPolicy, EntryProjection, EntryQuery, EntrySearchOptions, EntrySnapshot, EntrySource,
    OwnedSnapshot,
};

use super::window::{
    BodyMinimum, CandidateCapacity, FrameLayout, LayoutRequest, PanelSpace, ResponsivePolicy,
    WindowRef,
};
use crate::worker::{WorkerJob, WorkerPermit};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use database::CHOICE_LIMIT;
pub(super) use database::Settings;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

static SOURCE: ZoxideSource = ZoxideSource {
    settings: OnceLock::new(),
};

/// Capture the zoxide source policy (environment and startup directory) once,
/// when the session starts; later menus never observe a changed policy.
pub(super) fn capture_startup_settings(settings: Arc<Settings>) {
    let _ = SOURCE.settings.set(settings);
}

struct ZoxideSource {
    settings: OnceLock<Arc<Settings>>,
}
impl ZoxideSource {
    fn settings(&self) -> Result<&Settings, String> {
        #[cfg(test)]
        self.settings.get_or_init(|| Arc::new(Settings::empty()));
        self.settings
            .get()
            .map(Arc::as_ref)
            .ok_or_else(|| "Zoxide settings were not captured at startup".to_owned())
    }
}
impl EntrySource for ZoxideSource {
    fn load(
        &self,
        root: &Path,
        _policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        let paths = self.settings()?.load(permit)?;
        Ok(Arc::new(Snapshot::from_paths(root, paths, permit)?))
    }
    fn load_preview(
        &self,
        root: &Path,
        policy: EntryPolicy,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        // Preview reads ordinary directory facts; it never queries or augments choices.
        DirectorySource {
            highlighter: highlight_excerpt,
        }
        .load_preview(root, policy, rows, permit)
    }
    fn selection_metadata(&self) -> bool {
        true
    }
}

struct Snapshot {
    root: PathBuf,
    tree: entry_view::path_tree::PathTree,
    desired_width: usize,
    overflow: bool,
    /// The `x d` scan limits a path query's listing reads under.
    listing_limits: crate::directory::Limits,
}
impl Snapshot {
    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            tree: entry_view::path_tree::PathTree::default(),
            desired_width: 0,
            overflow: false,
            listing_limits: crate::directory::Limits {
                depth: 1,
                ..Default::default()
            },
        }
    }
    /// Ranked, deduplicated history in zoxide order; the shared tree owns grouping.
    fn from_paths(
        root: &Path,
        mut paths: Vec<PathBuf>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("Zoxide returned no directories".to_owned());
        }
        let overflow = paths.len() > CHOICE_LIMIT;
        paths.truncate(CHOICE_LIMIT);
        let mut snapshot = Self::empty(root.to_owned());
        snapshot.overflow = overflow;
        // Git marker probes run here; their own stage keeps cold opens attributable.
        snapshot.tree = permit.trace_stage("zoxide-path-tree", || {
            entry_view::path_tree::PathTree::from_paths_forest(paths, permit)
        })?;
        snapshot.desired_width = snapshot.tree.forest_width(permit)?;
        Ok(snapshot)
    }
    #[cfg(test)]
    fn from_output(root: &Path, output: &[u8], permit: &WorkerPermit) -> Result<Self, String> {
        Self::from_paths(root, database::ordered_output(output, permit)?, permit)
    }
}
impl Snapshot {
    /// A query that starts like a path (`/`, `~/`, `./`, `../`) lists the real
    /// directory before its last `/` instead of the ranked choices; the text
    /// after that `/` filters the subdirectory names. Relative paths resolve
    /// against the menu's directory. Runs on the query worker.
    fn path_listing(
        &self,
        query: &str,
        permit: &WorkerPermit,
    ) -> Result<
        Option<(
            entry_view::path_tree::PathTree,
            entry_view::path_tree::PreparedPathQuery,
        )>,
        String,
    > {
        let Some((directory, filter)) = path_query(&self.root, query) else {
            return Ok(None);
        };
        let (paths, partial) = permit.trace_stage("zoxide-path-listing", || {
            subdirectories(
                &directory,
                filter.starts_with('.'),
                self.listing_limits,
                permit,
            )
        })?;
        let mut tree = entry_view::path_tree::PathTree::from_paths(paths, permit)?;
        tree.use_end_elision();
        let prepared = tree.prepare_listing(&directory, filter, partial, permit)?;
        Ok(Some((tree, prepared)))
    }
    fn project(
        &self,
        query: &str,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.tree
            .project(query, None, false, (budget, columns), selected, permit)
    }
}

impl EntrySnapshot for Snapshot {
    fn entry_at(&self, path: &Path) -> Option<usize> {
        self.tree.entry_at(path)
    }
    fn indexes_entries(&self) -> bool {
        true
    }
    fn source_notice(&self) -> Option<&'static str> {
        self.overflow.then_some("Limited to best 4,096 choices")
    }
    fn narrows_directories(&self) -> bool {
        true
    }
    fn prepare_scoped_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        scope: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_scoped_from(query, options, scope, &[], None, permit)
    }
    fn prepare_scoped_from(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        scope: Option<&Path>,
        bases: &[Option<(&str, &dyn EntryQuery)>],
        _session: Option<&(dyn std::any::Any + Send + Sync)>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        if let Some((tree, prepared)) = self.path_listing(query, permit)? {
            let desired_width =
                tree.listing_width(prepared.listing_base().expect("listing base"), permit)?;
            return Ok(Some(Arc::new(Query {
                tree: QueryTree::Listing(tree),
                prepared,
                desired_width,
            })));
        }
        let candidates = entry_view::refining_candidates(
            query,
            crate::search_pattern::QueryOptions::PATH,
            bases,
        );
        let prepared =
            self.tree
                .prepare_query(query, scope, options.projects_only, candidates, permit)?;
        let desired_width = self.desired_width;
        Ok(Some(Arc::new(Query {
            tree: QueryTree::Ranked(self),
            prepared,
            desired_width,
        })))
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn prepare(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        if let Some((tree, prepared)) = self.path_listing(query, permit)? {
            return tree.project_prepared(&prepared, (budget, usize::MAX), selected, permit);
        }
        self.project(query, budget, usize::MAX, selected, permit)
    }
    fn prepare_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_scoped_query(query, options, None, permit)
    }
}
/// A query matches the ranked zoxide tree, or a path query's own listing of
/// one real directory, read when the query ran.
enum QueryTree {
    Ranked(Arc<Snapshot>),
    Listing(entry_view::path_tree::PathTree),
}
struct Query {
    tree: QueryTree,
    prepared: entry_view::path_tree::PreparedPathQuery,
    desired_width: usize,
}
impl Query {
    fn tree(&self) -> &entry_view::path_tree::PathTree {
        match &self.tree {
            QueryTree::Ranked(snapshot) => &snapshot.tree,
            QueryTree::Listing(tree) => tree,
        }
    }
}
impl EntryQuery for Query {
    fn desired_listing_width(&self) -> usize {
        self.desired_width
    }
    fn cache_retained_bytes(&self) -> Option<usize> {
        matches!(self.tree, QueryTree::Ranked(_))
            .then(|| self.prepared.retained_bytes() + std::mem::size_of::<Self>())
    }
    fn reads_file_contents(&self) -> bool {
        // A listing reflects the directory when it was read; a later identical
        // query reads it again.
        matches!(self.tree, QueryTree::Listing(_))
    }
    fn lists_entry(&self, entry: usize) -> Option<bool> {
        // A listing's rows belong to its own tree and carry no entry index.
        Some(matches!(self.tree, QueryTree::Ranked(_)) && self.prepared.shows(entry))
    }
    fn candidate_indices(&self) -> Option<&[u32]> {
        // Listing identities belong to their own tree, never the ranked one.
        matches!(self.tree, QueryTree::Ranked(_)).then(|| self.prepared.candidates())
    }
    #[cfg(test)]
    fn candidate_visits(&self) -> Option<usize> {
        Some(self.prepared.visits())
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.tree()
            .project_prepared(&self.prepared, (budget, columns), selected, permit)
    }
}

/// The directory a path query names, mapped lexically (as Bash's `cd` does)
/// by the shared link path mapping, and the name filter after its last `/`.
fn path_query<'q>(base: &Path, query: &'q str) -> Option<(PathBuf, &'q str)> {
    if !["/", "~/", "./", "../"]
        .iter()
        .any(|prefix| query.starts_with(prefix))
    {
        return None;
    }
    let (directory, filter) = query.split_at(query.rfind('/')? + 1);
    Some((crate::file_link::map_path(base, directory)?, filter))
}

/// `directory` followed by its subdirectories, as the directory listing finds
/// them: one level of the `x d` scan with its ignore rules, hidden names only
/// when `hidden`, and whether the scan stopped at its `limits` (the listing
/// is partial, as in `x d`). An unreadable directory is an error.
fn subdirectories(
    directory: &Path,
    hidden: bool,
    limits: crate::directory::Limits,
    permit: &WorkerPermit,
) -> Result<(Vec<PathBuf>, bool), String> {
    let policy = crate::directory::Policy {
        hidden,
        no_ignore: false,
    };
    let Ok(facts) =
        crate::directory::Facts::scan(directory, policy, limits, permit, highlight_excerpt)
    else {
        permit.check()?;
        return Ok((Vec::new(), false));
    };
    // Depth one reads only the root, so an unreadable directory is the root.
    if facts.unreadable_directories != 0 {
        return Err(format!("Directory unreadable: {}", directory.display()));
    }
    let mut paths = Vec::with_capacity(facts.len());
    paths.push(directory.to_owned());
    // Depth one admits only the directory's own children after its root node.
    paths.extend(
        (1..facts.len())
            .filter(|&entry| match facts.kind(entry) {
                crate::directory::EntryKind::Directory => true,
                // A symlink lists when it reaches a directory, as `cd` follows it.
                crate::directory::EntryKind::Symlink => facts.path(entry).is_dir(),
                _ => false,
            })
            .map(|entry| facts.path(entry)),
    );
    // The depth limit is this listing's design; only a node or byte limit
    // leaves directory entries unlisted.
    let partial = matches!(
        facts.limit,
        Some(crate::directory::Limit::Nodes | crate::directory::Limit::Bytes)
    );
    Ok((paths, partial))
}

pub(super) use super::overlay::Completion as Action;
/// What Enter on the menu's focused directory does, set by the entry point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Open the directory's listing; choosing continues there (`pere pick`).
    #[default]
    Continue,
    /// Accept the directory as the result, with no shared-stem narrowing
    /// (`pere zoxide` and the jump from a document or listing).
    Accept,
}
struct Destination {
    root: PathBuf,
    policy: RootPolicy,
}
pub(super) struct Menu {
    pub(super) previous: Option<Box<FilePicker>>,
    pub(super) cancel_pick: bool,
    origin: BufferKey,
    owner: WindowRef,
    origin_witness: Option<super::buffer_store::IdentityWitness>,
    entries: EntryWindow,
    validation: Option<WorkerJob<Destination>>,
    ready: Option<Action>,
    choice: Choice,
    /// The last command was `M-RET`, which continues into the listing.
    listing_requested: bool,
    validation_error: Option<String>,
}
impl Menu {
    /// A menu whose entry window is in `mode`, the launcher mode of the
    /// session's catalog.
    pub(super) fn new(
        mode: &'static pere_core::mode::MajorMode,
        cwd: PathBuf,
        origin: BufferKey,
        window: WindowRef,
        previous: Option<Box<FilePicker>>,
        screen: ScreenSize,
        query: String,
    ) -> Self {
        let snapshot = OwnedSnapshot::new(Arc::new(Snapshot::empty(cwd)));
        let mut entries =
            EntryWindow::from_snapshot(&SOURCE, mode, snapshot, EntryPolicy::default(), None)
                .with_initial_query(query);
        entries.set_refresh_failure_policy(entry_view::RefreshFailurePolicy::RetainInstalled);
        entries.mark_initial_snapshot_as_seed();
        entries.show_root_preview();
        // The tree publishes without waiting for the selected directory's
        // preview; that load is follow-up work (window plan,
        // decision-zoxide-async-preview).
        entries.load_preview_asynchronously();
        let mut menu = Self {
            previous,
            cancel_pick: false,
            origin,
            owner: window,
            origin_witness: None,
            entries,
            validation: None,
            ready: None,
            choice: Choice::Continue,
            listing_requested: false,
            validation_error: None,
        };
        menu.entries.fit(menu.layout(screen));
        menu.entries.command(Command::EntryRefresh, null_key());
        menu
    }
    pub(super) fn set_choice(&mut self, choice: Choice) {
        self.choice = choice;
        self.entries
            .set_shared_stem_narrowing(choice == Choice::Continue);
    }
    pub(super) fn capture_origin(&mut self, nav: &Navigation) {
        self.entries.set_registry(nav.registry.clone());
        self.origin_witness = nav
            .displayed_identity
            .as_ref()
            .map(|identity| identity.witness());
    }
    pub(super) fn layout(&self, size: ScreenSize) -> FrameLayout {
        let mut request = LayoutRequest::for_screen(
            size,
            PanelSpace {
                active: false,
                capacity: CandidateCapacity::Exact(0),
            },
            BodyMinimum(1),
            false,
        );
        request.frame = self.owner.frame;
        request.window = self.owner.window;
        ResponsivePolicy::resolve(request)
    }
    pub(super) fn entries_mut(&mut self) -> &mut EntryWindow {
        &mut self.entries
    }
    /// Selection work, excluding progressive entry discovery and idle metadata.
    pub(super) fn interaction_pending(&self) -> bool {
        self.validation.is_some() || self.entries.interaction_pending()
    }
    pub(super) fn interaction_task_pending(&self) -> bool {
        self.validation.is_some() || self.entries.interaction_task_pending()
    }
    pub(super) fn error(&self) -> Option<&str> {
        self.validation_error
            .as_deref()
            .or_else(|| self.entries.notice_error())
    }
    pub(super) fn echo(&self) -> Option<&str> {
        self.error()
            .or_else(|| self.entries.minibuffer_notice().map(|notice| notice.text))
    }
    #[cfg(test)]
    fn take_action(&mut self) -> Option<Action> {
        self.ready.take()
    }
    #[cfg(test)]
    pub(super) fn set_action(&mut self, action: Action) {
        self.ready = Some(action);
    }
    fn accept(&mut self) {
        let Some((root, true)) = self.entries.selected_target().cloned() else {
            self.validation_error = Some("No zoxide directory selected".to_owned());
            return;
        };
        let settings = match SOURCE.settings() {
            Ok(settings) => settings,
            Err(error) => {
                self.validation_error = Some(error);
                return;
            }
        };
        let resolve_symlinks = settings.resolve_symlinks();
        self.validation = Some(WorkerJob::spawn_waking(
            "zoxide-destination",
            move |permit| validate_destination(root, resolve_symlinks, permit),
        ));
    }
    pub(super) fn draw(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> std::io::Result<()> {
        self.entries.draw(canvas, layout)?;
        if let Some(error) = &self.validation_error {
            canvas
                .region(layout.rects.header)
                .text(0, 0, error, layout.rects.header.width);
        }
        Ok(())
    }
    pub(super) fn minibuffer_prompt(&self) -> Option<super::window::MinibufferPrompt<'_>> {
        self.entries.minibuffer_prompt().map(|mut prompt| {
            prompt.label = if self.entries.projects_only() {
                "Zoxide projects: "
            } else {
                "Zoxide: "
            };
            prompt
        })
    }
}
/// Validate an accepted target with the captured `_ZO_RESOLVE_SYMLINKS` policy,
/// the same rule that admitted ranked history, then prepare its root policy.
fn validate_destination(
    root: PathBuf,
    resolve_symlinks: bool,
    permit: &WorkerPermit,
) -> Result<Destination, String> {
    permit.trace_stage("zoxide-destination-validation", || {
        let metadata = if resolve_symlinks {
            std::fs::symlink_metadata(&root)
        } else {
            std::fs::metadata(&root)
        }
        .map_err(|error| format!("Directory unavailable: {error}"))?;
        if !metadata.is_dir() {
            return Err("Selected zoxide path is not a directory".to_owned());
        }
        Ok(())
    })?;
    let mut policy = permit.trace_stage("zoxide-destination-project", || {
        RootPolicy::resolve(&root.join("*zoxide-origin*"), None, |path| {
            crate::document::project_root_with_permit(path, permit)
        })
    })?;
    policy.invocation_directory = root.clone();
    permit.check()?;
    Ok(Destination { root, policy })
}
impl BackgroundWork for Menu {
    fn entry_host(&mut self) -> Option<&mut dyn EntryHost> {
        Some(self)
    }
    fn capture_origin(&mut self, nav: &Navigation) {
        Menu::capture_origin(self, nav);
    }
    fn applicable(&self, nav: &Navigation) -> bool {
        self.owner == nav.selected_window_ref() && nav.shows_resource(&self.origin)
    }
    fn pending_work(&self) -> bool {
        self.validation.is_some() || self.entries.pending()
    }
    fn wait_interval(&self) -> Option<std::time::Duration> {
        if self.validation.is_some() {
            Some(entry_view::ENTRY_WORK_POLL)
        } else {
            self.entries.waiting().then(|| self.entries.poll_interval())
        }
    }
    fn poll(&mut self) -> bool {
        let mut changed = self.entries.poll();
        if let Some(result) = self.validation.as_ref().and_then(WorkerJob::poll) {
            self.validation = None;
            match result {
                Ok(destination) => {
                    let (root, policy) = (destination.root, destination.policy);
                    // A picker under the menu takes the root; only the menu
                    // alone can hand its directory over as the result.
                    self.ready = Some(
                        if self.choice == Choice::Accept
                            && !self.listing_requested
                            && self.previous.is_none()
                        {
                            Action::Finish { root, policy }
                        } else {
                            Action::Accept { root, policy }
                        },
                    );
                }
                Err(error) => self.validation_error = Some(error),
            }
            changed = true;
        }
        if self.entries.take_pending_accept() {
            let command = if self.listing_requested {
                Command::ZoxideOpenListing
            } else {
                Command::MenuAccept
            };
            if matches!(
                self.entries.named_command(command),
                entry_view::Action::EnterDirectory(_)
            ) {
                self.accept();
            }
            changed = true;
        }
        changed
    }
    fn fit(&mut self, screen: ScreenSize, interval: std::time::Duration) {
        self.entries.set_preview_frame_interval(interval);
        let layout = self.layout(screen);
        self.entries.fit(layout);
    }
    fn take_completion(&mut self) -> Option<(Action, Option<Box<FilePicker>>, bool)> {
        self.ready
            .take()
            .map(|action| (action, self.previous.take(), self.cancel_pick))
    }
}
impl EntryHost for Menu {
    fn capabilities(&self) -> entry_view::EntryCapabilities {
        self.entries.command_capabilities()
    }
    fn admission_applicable(&self, nav: &Navigation) -> bool {
        self.applicable(nav)
            && self.origin_witness.as_ref().is_some_and(|witness| {
                nav.displayed_identity
                    .as_ref()
                    .is_some_and(|identity| witness.matches(identity))
            })
    }
    fn entries_mut(&mut self) -> &mut EntryWindow {
        Menu::entries_mut(self)
    }
    fn command(&mut self, command: Command, key: Option<KeyEvent>) -> entry_view::Action {
        if entry_view::EntryCapabilities::cancels_hosted(command) {
            self.revoke_validation();
            self.ready = Some(Action::Cancel);
            return entry_view::Action::Handled;
        }
        if !(command == Command::InputSelfInsert && key.is_some())
            && !self.capabilities().supports_hosted(command)
        {
            return entry_view::Action::Pass;
        }
        self.listing_requested = command == Command::ZoxideOpenListing;
        let action = self.entries.command_with_key(command, key);
        if matches!(action, entry_view::Action::Pass) {
            return entry_view::Action::Pass;
        }
        self.revoke_validation();
        if matches!(action, entry_view::Action::EnterDirectory(_)) {
            self.accept();
        }
        entry_view::Action::Handled
    }
    fn paste(&mut self, text: &str) {
        self.revoke_validation();
        self.entries.command_text(Command::InputSelfInsert, text);
    }
    fn revoke_validation(&mut self) {
        self.validation = None;
        self.ready = None;
        self.validation_error = None;
    }
}

fn null_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)
}

#[cfg(test)]
pub(super) mod tests;
