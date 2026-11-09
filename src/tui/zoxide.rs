//! Native zoxide facts presented by the shared generated-entry controller.
mod database;
use super::canvas::Canvas;
use super::entry_view::{
    self, EntryPolicy, EntryProjection, EntryQuery, EntrySearchOptions, EntrySnapshot, EntrySource,
    EntryWindow, OwnedSnapshot,
};
use super::file_picker::FilePicker;
use super::keymap::Command;
use super::navigation::{BufferKey, Navigation};
use super::overlay::{BackgroundWork, EntryHost};
use super::root_policy::RootPolicy;
use super::window::{
    BodyMinimum, CandidateCapacity, FrameLayout, LayoutRequest, PanelSpace, ResponsivePolicy,
    WindowRef,
};
use super::ScreenSize;
use crate::worker::{WorkerJob, WorkerPermit};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
pub(super) use database::Settings;
use database::CHOICE_LIMIT;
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
        crate::directory::DirectorySource.load_preview(root, policy, rows, permit)
    }
    fn selection_metadata(&self) -> bool {
        true
    }
}

struct Snapshot {
    root: PathBuf,
    tree: entry_view::path_tree::PathTree,
    overflow: bool,
}
impl Snapshot {
    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            tree: entry_view::path_tree::PathTree::default(),
            overflow: false,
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
            entry_view::path_tree::PathTree::from_paths(paths, permit)
        })?;
        Ok(snapshot)
    }
    #[cfg(test)]
    fn from_output(root: &Path, output: &[u8], permit: &WorkerPermit) -> Result<Self, String> {
        Self::from_paths(root, database::ordered_output(output, permit)?, permit)
    }
}
impl Snapshot {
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
        let candidates = entry_view::refining_candidates(
            query,
            crate::search_pattern::QueryOptions::PATH,
            bases,
        );
        let prepared =
            self.tree
                .prepare_query(query, scope, options.projects_only, candidates, permit)?;
        Ok(Some(Arc::new(Query {
            snapshot: self,
            prepared,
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
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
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
struct Query {
    snapshot: Arc<Snapshot>,
    prepared: entry_view::path_tree::PreparedPathQuery,
}
impl EntryQuery for Query {
    fn cache_retained_bytes(&self) -> Option<usize> {
        Some(self.prepared.retained_bytes() + std::mem::size_of::<Self>())
    }
    fn candidate_indices(&self) -> Option<&[u32]> {
        Some(self.prepared.candidates())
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
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.snapshot
            .tree
            .project_prepared(&self.prepared, (budget, columns), selected, permit)
    }
}

pub(super) use super::overlay::Completion as Action;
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
    validation_error: Option<String>,
    /// Rows its minibuffer takes beyond the echo row while the query wraps.
    minibuffer_extra: usize,
}
impl Menu {
    pub(super) fn new(
        cwd: PathBuf,
        origin: BufferKey,
        window: WindowRef,
        previous: Option<Box<FilePicker>>,
        screen: ScreenSize,
        query: String,
    ) -> Self {
        let snapshot = OwnedSnapshot::new(Arc::new(Snapshot::empty(cwd)));
        let mut entries = EntryWindow::from_snapshot(
            &SOURCE,
            crate::mode::launcher_mode(),
            snapshot,
            EntryPolicy::default(),
            None,
        )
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
            validation_error: None,
            minibuffer_extra: 0,
        };
        menu.entries.fit(menu.layout(screen));
        menu.entries.command(Command::EntryRefresh, null_key());
        menu
    }
    pub(super) fn capture_origin(&mut self, nav: &Navigation) {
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
                minibuffer_extra: self.minibuffer_extra,
            },
            BodyMinimum(1),
            false,
        );
        request.frame = self.owner.frame;
        request.window = self.owner.window;
        ResponsivePolicy::resolve(request)
    }
    pub(super) fn minibuffer_extra(&self) -> usize {
        self.minibuffer_extra
    }
    /// Give the wrapped query `extra` rows above the echo row and refit the
    /// entries to the rows left.
    pub(super) fn set_minibuffer_extra(&mut self, extra: usize, screen: ScreenSize) {
        if self.minibuffer_extra != extra {
            self.minibuffer_extra = extra;
            self.entries.fit(self.layout(screen));
        }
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
                    self.ready = Some(Action::Accept {
                        root: destination.root,
                        policy: destination.policy,
                    })
                }
                Err(error) => self.validation_error = Some(error),
            }
            changed = true;
        }
        if self.entries.take_pending_accept() {
            if matches!(
                self.entries.named_command(Command::MenuAccept),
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
mod tests;
