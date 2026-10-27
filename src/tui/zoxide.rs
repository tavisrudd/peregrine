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
}
impl Snapshot {
    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            tree: entry_view::path_tree::PathTree::default(),
        }
    }
    /// Ranked, deduplicated history in zoxide order; the shared tree owns grouping.
    fn from_paths(root: &Path, paths: Vec<PathBuf>, permit: &WorkerPermit) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("Zoxide returned no directories".to_owned());
        }
        if paths.len() > CHOICE_LIMIT {
            return Err("Zoxide returned too many directory choices".to_owned());
        }
        let mut snapshot = Self::empty(root.to_owned());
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
    fn narrows_directories(&self) -> bool {
        true
    }
    fn prepare_scoped_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        scope: Option<&Path>,
        _permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        Ok(Some(Arc::new(Query {
            snapshot: self,
            query: query.to_owned(),
            scope: scope.map(Path::to_owned),
            projects_only: options.projects_only,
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
        _options: EntrySearchOptions,
        _permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        Ok(Some(Arc::new(Query {
            snapshot: self,
            query: query.to_owned(),
            scope: None,
            projects_only: _options.projects_only,
        })))
    }
}
struct Query {
    scope: Option<PathBuf>,
    projects_only: bool,
    snapshot: Arc<Snapshot>,
    query: String,
}
impl EntryQuery for Query {
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.snapshot.tree.project(
            &self.query,
            self.scope.as_deref(),
            self.projects_only,
            (budget, columns),
            selected,
            permit,
        )
    }
}

pub(super) enum Action {
    Keep,
    Cancel,
    Accept { root: PathBuf, policy: RootPolicy },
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
    entries: EntryWindow,
    validation: Option<WorkerJob<Destination>>,
    ready: Action,
    validation_error: Option<String>,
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
            entries,
            validation: None,
            ready: Action::Keep,
            validation_error: None,
        };
        menu.entries.fit(menu.layout(screen));
        menu.entries.command(Command::EntryRefresh, null_key());
        menu
    }
    pub(super) fn applicable(&self, nav: &Navigation) -> bool {
        self.owner == nav.selected_window_ref() && nav.shows(&self.origin)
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
    pub(super) fn fit(&mut self, layout: FrameLayout) {
        self.entries.fit(layout);
    }
    pub(super) fn waiting(&self) -> bool {
        self.validation.is_some() || self.entries.waiting()
    }
    pub(super) fn pending_work(&self) -> bool {
        self.validation.is_some() || self.entries.pending()
    }
    /// Selection work, excluding progressive entry discovery and idle metadata.
    pub(super) fn interaction_pending(&self) -> bool {
        self.validation.is_some() || self.entries.interaction_pending()
    }
    pub(super) fn interaction_task_pending(&self) -> bool {
        self.validation.is_some() || self.entries.interaction_task_pending()
    }
    /// How long the run loop waits for input while the menu has work:
    /// validation uses the ordinary work interval, everything else follows
    /// the entry window's policy.
    pub(super) fn poll_interval(&self) -> std::time::Duration {
        if self.validation.is_some() {
            entry_view::ENTRY_WORK_POLL
        } else {
            self.entries.poll_interval()
        }
    }
    pub(super) fn error(&self) -> Option<&str> {
        self.validation_error
            .as_deref()
            .or_else(|| self.entries.notice_error())
    }
    pub(super) fn poll(&mut self) -> bool {
        let mut changed = self.entries.poll();
        if let Some(result) = self.validation.as_ref().and_then(WorkerJob::poll) {
            self.validation = None;
            match result {
                Ok(destination) => {
                    self.ready = Action::Accept {
                        root: destination.root,
                        policy: destination.policy,
                    }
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
    pub(super) fn take_action(&mut self) -> Action {
        std::mem::replace(&mut self.ready, Action::Keep)
    }
    pub(super) fn revoke_validation(&mut self) {
        self.validation = None;
        self.ready = Action::Keep;
        self.validation_error = None;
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
    pub(super) fn command(&mut self, command: Command, key: KeyEvent) -> Action {
        self.revoke_validation();
        if matches!(
            command,
            Command::MenuCancel | Command::BuryBuffer | Command::KillBuffer | Command::Quit
        ) {
            return Action::Cancel;
        }
        let action = self.entries.command(command, key);
        if matches!(action, entry_view::Action::EnterDirectory(_)) {
            self.accept();
        }
        Action::Keep
    }
    pub(super) fn command_text(&mut self, command: Command, text: &str) -> Action {
        self.revoke_validation();
        self.entries.command_text(command, text);
        Action::Keep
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
fn null_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn choices_are_only_zoxide_paths_and_preserve_raw_lookup_spelling() {
        let snapshot = Snapshot::from_output(
            Path::new("/origin"),
            b"/a directory\n/a/link/../x\n/a directory\n",
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let all = snapshot
            .prepare("", 30, None, &WorkerPermit::for_test())
            .unwrap();
        assert_eq!(all.matched, 2);
        assert!(all
            .rows
            .iter()
            .any(|row| row.target.as_ref().is_some_and(
                |(path, _)| path.as_os_str() == Path::new("/a/link/../x").as_os_str()
            )));
        let projection = snapshot
            .prepare("directory", 30, None, &WorkerPermit::for_test())
            .unwrap();
        assert_eq!(projection.rows.len(), 1);
        assert_eq!(
            projection.rows[0].target,
            Some((PathBuf::from("/a directory"), true))
        );
        assert_eq!(projection.keyboard_start_row, 0);
    }
    #[test]
    fn malformed_empty_and_excessive_choices_are_explicit_errors() {
        let permit = WorkerPermit::for_test();
        for bytes in [b"".as_slice(), b"relative\n", b"/bad\0name\n"] {
            assert!(Snapshot::from_output(Path::new("/origin"), bytes, &permit).is_err());
        }
        let mut output = Vec::new();
        for index in 0..=CHOICE_LIMIT {
            output.extend_from_slice(format!("/{index}\n").as_bytes());
        }
        assert!(Snapshot::from_output(Path::new("/origin"), &output, &permit).is_err());
    }
    #[test]
    fn invalid_query_retains_no_false_matches() {
        let snapshot = Snapshot::from_output(
            Path::new("/origin"),
            b"/one\n/two\n",
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert!(snapshot
            .prepare("/[/", 30, None, &WorkerPermit::for_test())
            .is_err());
    }
    #[test]
    fn compact_rows_match_hidden_full_paths_and_retain_exact_targets() {
        let permit = WorkerPermit::for_test();
        let path = "/long-parent/界/target-directory";
        let snapshot = Snapshot::from_output(
            Path::new("/origin"),
            format!("{path}\n").as_bytes(),
            &permit,
        )
        .unwrap();
        for query in ["long-parent", "target"] {
            let projection = snapshot.project(query, 8, 26, None, &permit).unwrap();
            let row = &projection.rows[0];
            let text = ov_text::strip_ansi(&row.text);
            assert!(text.contains("target-directory/"));
            assert!(crate::render::visible_width(&text) <= 26);
            assert_eq!(
                row.target.as_ref().unwrap().0.as_os_str(),
                Path::new(path).as_os_str()
            );
            for &(start, end) in &row.highlights {
                assert!(start < end && end <= text.chars().count());
            }
        }
    }

    #[test]
    fn menu_applicability_borrows_registered_and_fallback_identity() {
        let path = PathBuf::from("/zoxide-origin-with-a-long-界-name.org");
        let mut nav = Navigation::new(
            super::super::App::new("* Host\n", &path, 100, 30),
            None,
            false,
            path.clone(),
        );
        let mut menu = menu(Snapshot::empty(path.clone()), &SOURCE);
        menu.origin = nav.key();
        menu.owner = nav.selected_window_ref();
        for fallback in [false, true] {
            if fallback {
                let id = nav
                    .displayed_identity
                    .as_ref()
                    .unwrap()
                    .runtime()
                    .unwrap()
                    .buffer;
                nav.store.kill(id).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    assert!(menu.applicable(&nav));
                }
            });
            assert_eq!(allocations, 0);
            nav.current_revision = Some("changed".into());
            if fallback {
                assert!(!menu.applicable(&nav));
            } else {
                assert!(menu.applicable(&nav), "registry remains authoritative");
            }
            nav.current_revision = None;
        }
        menu.owner.frame = super::super::window::FrameId(menu.owner.frame.0 + 1);
        assert!(!menu.applicable(&nav));
        menu.owner = nav.selected_window_ref();
        menu.origin.0.push("different");
        assert!(!menu.applicable(&nav));
    }

    #[test]
    fn settled_menu_retires_unowned_collection_work() {
        let mut menu = menu(Snapshot::empty(PathBuf::from("/zoxide-idle")), &SOURCE);
        menu.fit(menu.layout(ScreenSize {
            width: 100,
            height: 30,
        }));
        wait_for(&mut menu, |menu| !menu.pending_work());
        let before = menu.entries.admissions_for_test();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!menu.pending_work());
                assert!(!menu.poll());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(menu.entries.admissions_for_test(), before);
    }

    #[test]
    fn menu_construction_does_not_probe_label_filesystem() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        crate::paths::with_display_path_filesystem_probe(
            Arc::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }),
            || {
                let _menu = Menu::new(
                    PathBuf::from("/unopened-界-root"),
                    ("origin.org".into(), None),
                    WindowRef {
                        frame: super::super::window::FrameId(0),
                        window: super::super::window::WindowId::FIRST,
                    },
                    None,
                    ScreenSize {
                        width: 100,
                        height: 30,
                    },
                    String::new(),
                );
                assert_eq!(count.load(Ordering::Relaxed), 0);
            },
        );
    }

    fn menu(snapshot: Snapshot, source: &'static dyn EntrySource) -> Menu {
        let mut entries = EntryWindow::from_snapshot(
            source,
            crate::mode::launcher_mode(),
            OwnedSnapshot::new(Arc::new(snapshot)),
            EntryPolicy::default(),
            None,
        );
        entries.show_root_preview();
        Menu {
            previous: None,
            cancel_pick: false,
            origin: ("/origin".into(), None),
            owner: WindowRef {
                frame: super::super::window::FrameId(0),
                window: super::super::window::WindowId::FIRST,
            },
            entries,
            validation: None,
            ready: Action::Keep,
            validation_error: None,
        }
    }
    fn wait_for(menu: &mut Menu, predicate: impl Fn(&Menu) -> bool) {
        while !predicate(menu) {
            let mut waited = menu.entries.wait_ready();
            if let Some(job) = menu.validation.as_mut() {
                job.wait_ready();
                waited = true;
            }
            menu.poll();
            assert!(waited || predicate(menu), "no pending menu facts to await");
        }
    }
    #[test]
    fn preparation_allocations_have_a_linear_ceiling() {
        for count in [16, 256] {
            let output: String = (0..count)
                .map(|index| format!("/zoxide-choice-{index}\n"))
                .collect();
            let permit = WorkerPermit::for_test();
            let snapshot =
                Snapshot::from_output(Path::new("/origin"), output.as_bytes(), &permit).unwrap();
            let (projection, allocations) = crate::alloc_count::count_allocations(|| {
                snapshot.prepare("choice", count, None, &permit).unwrap()
            });
            assert_eq!(projection.matched, count);
            // Each worker row owns its label, styled path, path and match ranges.
            // Fixed query parsing and geometrically growing row storage have a
            // separate cap.
            assert!(
                allocations <= (count as u64) * 16 + 128,
                "{count}: {allocations}"
            );
        }
    }
    #[test]
    fn narrowing_restores_queries_focus_and_rejects_stale_double_enter() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("src/b/one/first/file.org", b"* First"),
            ("src/b/one/second/file.org", b"* Second"),
            ("src/b/two/file.org", b"* Two"),
            ("src/a/file.org", b"* Other"),
        ]);
        let root = fixture.path();
        let output = format!(
            "{}/src/b/one/first\n{}/src/a\n{}/src/b/two\n{}/src/b/one/second\n",
            root.display(),
            root.display(),
            root.display(),
            root.display()
        );
        let snapshot =
            Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test()).unwrap();
        let mut menu = menu(snapshot, &SOURCE);
        menu.fit(menu.layout(ScreenSize {
            width: 100,
            height: 30,
        }));
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        assert_eq!(menu.entries.selected_target().unwrap().0, root.join("src"));
        menu.command_text(Command::InputSelfInsert, "b/");
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            root.join("src/b")
        );
        menu.command(Command::MenuAccept, null_key());
        assert_eq!(menu.minibuffer_prompt().unwrap().query, "");
        assert!(matches!(menu.take_action(), Action::Keep));
        // Editing and then Enter narrows again; it must not choose the old root.
        menu.command_text(Command::InputSelfInsert, "one");
        menu.command(Command::MenuAccept, null_key());
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            root.join("src/b/one")
        );
        assert!(menu.validation.is_none());
        menu.command(Command::EntryParent, null_key());
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(menu.minibuffer_prompt().unwrap().query, "one");
        menu.command(Command::EntryParent, null_key());
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(menu.minibuffer_prompt().unwrap().query, "b/");
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            root.join("src/b")
        );
        // The second Enter can arrive before the first projection settles.
        menu.command(Command::MenuAccept, null_key());
        menu.command(Command::MenuAccept, null_key());
        wait_for(&mut menu, |menu| {
            matches!(menu.ready, Action::Accept { .. })
        });
        let Action::Accept { root: accepted, .. } = menu.take_action() else {
            unreachable!()
        };
        assert_eq!(accepted, root.join("src/b"));
    }

    #[test]
    fn leaf_projects_accept_once_even_with_preview_children() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("src/ergodis-private/.git/config", b""),
            ("src/ergodis-private/child/file.org", b"* Child"),
            ("src/ergodis/.git/config", b""),
            ("src/ergodis-dev/.git/config", b""),
            ("src/ergodis-public/.git/config", b""),
        ]);
        let root = fixture.path();
        let output: String = [
            "ergodis-private",
            "ergodis",
            "ergodis-dev",
            "ergodis-public",
        ]
        .iter()
        .map(|name| format!("{}/src/{name}\n", root.display()))
        .collect();
        for width in [100, 54] {
            for projects_only in [false, true] {
                let snapshot =
                    Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test())
                        .unwrap();
                let mut menu = menu(snapshot, &SOURCE);
                menu.fit(menu.layout(ScreenSize { width, height: 30 }));
                wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
                if projects_only {
                    menu.command(Command::ZoxideProjects, null_key());
                    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
                } else {
                    assert_eq!(menu.entries.selected_target().unwrap().0, root.join("src"));
                    menu.command(Command::MenuNext, null_key());
                }
                assert_eq!(
                    menu.entries.selected_target().unwrap().0,
                    root.join("src/ergodis-private")
                );
                menu.command(Command::MenuAccept, null_key());
                wait_for(&mut menu, |menu| {
                    matches!(menu.ready, Action::Accept { .. })
                });
                let Action::Accept { root: accepted, .. } = menu.take_action() else {
                    unreachable!()
                };
                assert_eq!(accepted, root.join("src/ergodis-private"));
            }
        }
    }

    #[test]
    fn deferred_enter_accepts_a_new_leaf_after_narrowing_a_shared_stem() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("src/one/file.org", b"* One"),
            ("src/two/file.org", b"* Two"),
        ]);
        let root = fixture.path();
        let output = format!("{}/src/one\n{}/src/two\n", root.display(), root.display());
        let snapshot =
            Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test()).unwrap();
        let mut menu = menu(snapshot, &SOURCE);
        menu.fit(menu.layout(ScreenSize {
            width: 100,
            height: 30,
        }));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        menu.command(Command::MenuAccept, null_key());
        assert!(
            menu.validation.is_none(),
            "shared stem narrows on first Enter"
        );
        menu.command_text(Command::InputSelfInsert, "two");
        menu.command(Command::MenuAccept, null_key());
        wait_for(&mut menu, |menu| {
            matches!(menu.ready, Action::Accept { .. })
        });
        let Action::Accept { root: accepted, .. } = menu.take_action() else {
            unreachable!()
        };
        assert_eq!(accepted, root.join("src/two"));
    }

    /// Previews ordinary directories only after its gate opens.
    struct GatedPreviewSource {
        open: std::sync::atomic::AtomicBool,
    }
    impl EntrySource for GatedPreviewSource {
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            SOURCE.load(root, policy, permit)
        }
        fn load_preview(
            &self,
            root: &Path,
            policy: EntryPolicy,
            rows: usize,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            while !self.open.load(std::sync::atomic::Ordering::SeqCst) {
                permit.check()?;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            SOURCE.load_preview(root, policy, rows, permit)
        }
        fn selection_metadata(&self) -> bool {
            true
        }
    }
    fn preview_text(menu: &mut Menu, layout: FrameLayout) -> (String, String) {
        let pair = menu.entries.allocations(layout);
        let mut canvas = Canvas::new(100, 30);
        canvas.begin_frame(layout.rects.total.width, layout.rects.total.height);
        menu.draw(&mut canvas, layout).unwrap();
        let text = |rect: super::super::canvas::Rect| {
            (rect.y..rect.y + rect.height)
                .map(|row| {
                    canvas
                        .row_text(row)
                        .chars()
                        .skip(rect.x)
                        .take(rect.width)
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        (text(pair.entries), text(pair.preview))
    }
    #[test]
    fn tree_publishes_before_its_asynchronous_preview_and_keeps_the_layout() {
        static GATED: GatedPreviewSource = GatedPreviewSource {
            open: std::sync::atomic::AtomicBool::new(false),
        };
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("one/first-child.org", b"* First"),
            ("two/second-child.org", b"* Second"),
        ]);
        let root = fixture.path();
        let output = format!("{}/one\n{}/two\n", root.display(), root.display());
        for width in [100, 54] {
            let snapshot =
                Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test()).unwrap();
            let mut synchronous = menu(snapshot, &GATED);
            synchronous.entries.set_preview_readiness_for_test(
                super::super::preview::PreviewReadiness::Synchronous,
            );
            let snapshot =
                Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test()).unwrap();
            let mut asynchronous = menu(snapshot, &GATED);
            asynchronous.entries.load_preview_asynchronously();
            let layout = asynchronous.layout(ScreenSize { width, height: 30 });
            for menu in [&mut synchronous, &mut asynchronous] {
                menu.fit(layout);
                wait_for(menu, |menu| {
                    menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
                });
                assert!(menu.waiting(), "the gated preview is still loading");
            }
            // The explicit synchronous control keeps the preview inside both barriers.
            assert!(synchronous.interaction_pending());
            assert!(synchronous.interaction_task_pending());
            assert!(synchronous.entries.holding_preview_frame());
            // The zoxide option publishes the tree and settles the interaction.
            assert!(!asynchronous.interaction_pending());
            assert!(!asynchronous.interaction_task_pending());
            assert!(!asynchronous.entries.holding_preview_frame());
            assert_eq!(
                asynchronous.poll_interval(),
                asynchronous.entries.poll_interval()
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..64 {
                    assert!(!asynchronous.interaction_pending());
                    assert!(!asynchronous.interaction_task_pending());
                    assert!(!asynchronous.entries.holding_preview_frame());
                    asynchronous.poll_interval();
                    asynchronous.poll();
                }
            });
            assert_eq!(allocations, 0);
            let before = asynchronous.entries.allocations(layout);
            assert!(before.preview.width > 0 && before.preview.height > 0);
            let (rows, preview) = preview_text(&mut asynchronous, layout);
            assert!(rows.contains("one") && rows.contains("two"), "{rows}");
            // The pane keeps its ordinary border; nothing is drawn inside it.
            let border = |c: char| ('\u{2500}'..='\u{257f}').contains(&c);
            assert!(
                preview.chars().all(|c| c == ' ' || c == '\n' || border(c)),
                "an unready preview is plain empty space: {preview:?}"
            );
            let frame_of = |text: &str| -> String {
                text.chars()
                    .map(|c| if border(c) || c == '\n' { c } else { ' ' })
                    .collect()
            };
            let empty_frame = frame_of(&preview);
            GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
            for menu in [&mut synchronous, &mut asynchronous] {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while menu.waiting() {
                    menu.poll();
                    assert!(std::time::Instant::now() < deadline, "preview did not load");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let after = asynchronous.entries.allocations(layout);
            assert_eq!(
                (before.entries, before.preview),
                (after.entries, after.preview)
            );
            // The shared ancestor is focused first; its preview lists both.
            assert_eq!(
                asynchronous
                    .entries
                    .selected_target()
                    .unwrap()
                    .0
                    .as_os_str(),
                root.as_os_str()
            );
            let (_, preview) = preview_text(&mut asynchronous, layout);
            assert!(preview.contains("two"), "{preview}");
            assert_eq!(
                frame_of(&preview).lines().next(),
                empty_frame.lines().next(),
                "filling the pane does not move its border"
            );
            // Moving the selection keeps the complete previous preview until
            // its replacement is ready, without a frame hold or an interaction.
            GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
            asynchronous.command(Command::MenuNext, null_key());
            wait_for(&mut asynchronous, |menu| menu.entries.acceptance_ready());
            assert_eq!(
                asynchronous.entries.selected_target().unwrap().0,
                root.join("one")
            );
            assert!(asynchronous.waiting());
            assert!(!asynchronous.interaction_pending());
            assert!(!asynchronous.entries.holding_preview_frame());
            let (_, retained) = preview_text(&mut asynchronous, layout);
            assert_eq!(retained, preview);
            GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
            while asynchronous.waiting() {
                asynchronous.poll();
                std::thread::sleep(Duration::from_millis(1));
            }
            let (_, preview) = preview_text(&mut asynchronous, layout);
            assert!(preview.contains("first-child"), "{preview}");
            GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The production configuration: `Menu::new` loads previews asynchronously.
    fn asynchronous_menu(snapshot: Snapshot, source: &'static dyn EntrySource) -> Menu {
        let mut menu = menu(snapshot, source);
        menu.entries.load_preview_asynchronously();
        menu
    }
    fn gated_fixture(
        files: &[(&str, &[u8])],
        choices: &[&str],
    ) -> (crate::test_fixtures::FixtureDir, Snapshot) {
        let fixture = crate::test_fixtures::FixtureDir::new(files);
        let output: String = choices
            .iter()
            .map(|choice| format!("{}/{choice}\n", fixture.path().display()))
            .collect();
        let snapshot =
            Snapshot::from_output(fixture.path(), output.as_bytes(), &WorkerPermit::for_test())
                .unwrap();
        (fixture, snapshot)
    }
    struct GateGuard(&'static GatedPreviewSource);
    impl Drop for GateGuard {
        fn drop(&mut self) {
            self.0.open.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    struct FittedGatedFixture {
        _gate: GateGuard,
        menu: Menu,
        files: crate::test_fixtures::FixtureDir,
    }
    fn fitted_gated_fixture(
        files: &[(&str, &[u8])],
        choices: &[&str],
        gate: &'static GatedPreviewSource,
        width: usize,
    ) -> FittedGatedFixture {
        let guard = GateGuard(gate);
        let (files, snapshot) = gated_fixture(files, choices);
        let mut menu = asynchronous_menu(snapshot, gate);
        menu.fit(menu.layout(ScreenSize { width, height: 30 }));
        FittedGatedFixture {
            _gate: guard,
            menu,
            files,
        }
    }
    fn settle_preview(menu: &mut Menu) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while menu.waiting() {
            menu.poll();
            assert!(std::time::Instant::now() < deadline, "preview did not load");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    const SHORT: Duration = Duration::from_millis(1);

    #[test]
    fn asynchronous_poll_interval_is_short_only_within_the_preview_grace() {
        static GATED: GatedPreviewSource = GatedPreviewSource {
            open: std::sync::atomic::AtomicBool::new(false),
        };
        let mut gated = fitted_gated_fixture(
            &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
            &["one", "two"],
            &GATED,
            100,
        );
        let (fixture, menu) = (&gated.files, &mut gated.menu);
        wait_for(menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        assert!(menu.waiting());
        let started = menu.entries.preview_load_started_for_test().unwrap();
        assert_eq!(menu.entries.asynchronous_poll_interval(started), SHORT);
        assert_eq!(
            menu.entries.asynchronous_poll_interval(
                started + super::super::preview::ASYNCHRONOUS_POLL_GRACE
            ),
            entry_view::ENTRY_WORK_POLL,
            "a load outlasting its grace stops waking the loop every millisecond"
        );
        // Progressive discovery keeps the ordinary work interval.
        let discovery = menu.entries.hold_discovery_for_test(true);
        assert_eq!(
            menu.entries.asynchronous_poll_interval(started),
            entry_view::ENTRY_WORK_POLL
        );
        menu.entries.hold_discovery_for_test(false);
        drop(discovery);
        assert_eq!(menu.entries.asynchronous_poll_interval(started), SHORT);
        // Validation keeps the ordinary work interval.
        menu.command(Command::MenuNext, null_key());
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            fixture.path().join("one")
        );
        menu.command(Command::MenuAccept, null_key());
        assert!(menu.validation.is_some());
        assert_eq!(menu.poll_interval(), entry_view::ENTRY_WORK_POLL);
        wait_for(menu, |menu| matches!(menu.ready, Action::Accept { .. }));
        assert!(menu.waiting(), "acceptance does not wait for the preview");
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(menu);
        assert!(menu.entries.preview_load_started_for_test().is_none());
        assert_eq!(
            menu.entries.asynchronous_poll_interval(started),
            entry_view::ENTRY_WORK_POLL
        );
        assert_eq!(menu.poll_interval(), entry_view::ENTRY_WORK_POLL);
    }

    #[test]
    fn asynchronous_enter_validates_and_accepts_while_the_first_preview_loads() {
        static GATED: GatedPreviewSource = GatedPreviewSource {
            open: std::sync::atomic::AtomicBool::new(false),
        };
        let mut gated = fitted_gated_fixture(
            &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
            &["one", "two"],
            &GATED,
            54,
        );
        let (fixture, menu) = (&gated.files, &mut gated.menu);
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        // A failed validation keeps the menu while the preview still loads.
        menu.command(Command::MenuNext, null_key());
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        let one = fixture.path().join("one");
        assert_eq!(menu.entries.selected_target().unwrap().0, one);
        std::fs::rename(&one, fixture.path().join("moved")).unwrap();
        menu.command(Command::MenuAccept, null_key());
        assert!(menu.interaction_pending(), "validation is foreground work");
        wait_for(menu, |menu| menu.validation_error.is_some());
        assert!(matches!(menu.take_action(), Action::Keep));
        assert!(menu.waiting(), "the gated preview is still loading");
        assert!(!menu.interaction_pending());
        // Enter before the query's rows exist is deferred, then accepted.
        menu.command_text(Command::InputSelfInsert, "two");
        menu.command(Command::MenuAccept, null_key());
        wait_for(menu, |menu| matches!(menu.ready, Action::Accept { .. }));
        let Action::Accept { root: accepted, .. } = menu.take_action() else {
            unreachable!()
        };
        assert_eq!(accepted, fixture.path().join("two"));
        assert!(menu.waiting(), "the gated preview is still loading");
        assert!(!menu.interaction_pending());
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(menu);
        assert!(!menu.interaction_pending());
    }

    #[test]
    fn asynchronous_projects_toggle_settles_without_the_preview() {
        static GATED: GatedPreviewSource = GatedPreviewSource {
            open: std::sync::atomic::AtomicBool::new(false),
        };
        let mut gated = fitted_gated_fixture(
            &[
                ("plain/file.org", b"* Plain"),
                ("project/.git/config", b""),
                ("project/file.org", b"* Project"),
            ],
            &["plain", "project"],
            &GATED,
            100,
        );
        let (fixture, menu) = (&gated.files, &mut gated.menu);
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        menu.command(Command::ZoxideProjects, null_key());
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        assert!(menu.entries.projects_only());
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            fixture.path().join("project")
        );
        assert!(menu.waiting());
        assert!(!menu.interaction_pending());
        assert!(!menu.interaction_task_pending());
        assert!(!menu.entries.holding_preview_frame());
        menu.command(Command::ZoxideProjects, null_key());
        wait_for(menu, |menu| menu.entries.acceptance_ready());
        assert!(!menu.entries.projects_only());
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(menu);
    }

    #[test]
    fn late_selected_preview_publication_keeps_its_cause_and_exact_target() {
        use crate::event_trace::{context_guard, new_event_id, Context};
        static GATED: GatedPreviewSource = GatedPreviewSource {
            open: std::sync::atomic::AtomicBool::new(false),
        };
        let (_fixture, snapshot) = gated_fixture(
            &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
            &["one", "two"],
        );
        let host_path = std::env::temp_dir().join("c739-zoxide-host.org");
        let nav = Navigation::new(
            super::super::App::new("* Host\n", &host_path, 100, 30),
            None,
            false,
            host_path,
        );
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let jump = Context::root(new_event_id());
        let mut menu = {
            let _context = context_guard(jump);
            asynchronous_menu(snapshot, &GATED)
        };
        let layout = menu.layout(ScreenSize {
            width: 100,
            height: 30,
        });
        menu.fit(layout);
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        let mut serial = 0;
        let mut flush = |menu: &mut Menu| {
            serial += 1;
            let mut canvas = Canvas::new(100, 30);
            canvas.begin_frame(100, 30);
            menu.draw(&mut canvas, layout).unwrap();
            menu.entries.stage_preview_paint(owner, layout);
            menu.entries
                .commit_preview_paint(Some(serial), std::time::Instant::now());
        };
        // Rows publish first; the preview record stays pending under M-z.
        flush(&mut menu);
        assert_eq!(menu.entries.pending_preview_publication(), Some(jump));
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(&mut menu);
        flush(&mut menu);
        assert_eq!(
            menu.entries.pending_preview_publication(),
            None,
            "the late preview publishes under the completed M-z cause"
        );
        // A retained previous preview never publishes for a new selection.
        GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
        let step = Context::root(new_event_id());
        {
            let _context = context_guard(step);
            menu.command(Command::MenuNext, null_key());
        }
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert!(menu.waiting());
        flush(&mut menu);
        assert_eq!(menu.entries.pending_preview_publication(), Some(step));
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(&mut menu);
        flush(&mut menu);
        assert_eq!(menu.entries.pending_preview_publication(), None);
    }

    #[test]
    fn idle_menu_poll_allocates_nothing() {
        let mut menu = menu(Snapshot::empty("/origin".into()), &SOURCE);
        menu.poll();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                menu.poll();
            }
        });
        assert_eq!(allocations, 0);
    }
    struct FailedSource;
    impl EntrySource for FailedSource {
        fn load(
            &self,
            _root: &Path,
            _policy: EntryPolicy,
            _permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            Err("Zoxide fixture query failed".to_owned())
        }
    }
    #[test]
    fn shared_loader_failure_keeps_the_menu_and_reports_its_error() {
        static FAILED: FailedSource = FailedSource;
        let mut menu = menu(Snapshot::empty("/origin".into()), &FAILED);
        menu.entries.command(Command::EntryRefresh, null_key());
        wait_for(&mut menu, |menu| menu.error().is_some());
        assert_eq!(menu.error(), Some("Zoxide fixture query failed"));
        assert!(matches!(menu.take_action(), Action::Keep));
        assert!(menu.entries.selected_target().is_none());
    }
    #[cfg(unix)]
    #[test]
    fn acceptance_enforces_the_captured_symlink_policy() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("real/file.org", b"* Real")]);
        let real = fixture.path().join("real");
        let link = fixture.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let permit = WorkerPermit::for_test();
        let followed = validate_destination(link.clone(), false, &permit).unwrap();
        assert_eq!(followed.root, link);
        assert_eq!(followed.policy.invocation_directory, link);
        assert_eq!(
            validate_destination(link.clone(), true, &permit).err(),
            Some("Selected zoxide path is not a directory".to_owned())
        );
        assert_eq!(
            validate_destination(real.clone(), true, &permit)
                .unwrap()
                .root,
            real
        );
        assert!(
            validate_destination(fixture.path().join("missing"), false, &permit)
                .err()
                .unwrap()
                .starts_with("Directory unavailable")
        );
    }
    #[test]
    fn same_directory_has_a_shared_preview_and_validated_fresh_root_policy() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("dir/child.org", b"* Child\n")]);
        let root = fixture.path().join("dir");
        let snapshot = Snapshot::from_output(
            &root,
            format!("{}\n", root.display()).as_bytes(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let mut menu = menu(snapshot, &SOURCE);
        let layout = menu.layout(ScreenSize {
            width: 100,
            height: 30,
        });
        menu.fit(layout);
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        assert!(menu.entries.allocations(layout).preview.width > 0);
        assert!(matches!(
            menu.command(Command::MenuAccept, null_key()),
            Action::Keep
        ));
        wait_for(&mut menu, |menu| {
            matches!(menu.ready, Action::Accept { .. })
        });
        let Action::Accept {
            root: accepted,
            policy,
        } = menu.take_action()
        else {
            panic!("expected directory acceptance");
        };
        assert_eq!(accepted.as_os_str(), root.as_os_str());
        assert_eq!(policy.invocation_directory.as_os_str(), root.as_os_str());
    }
    #[test]
    fn failed_destination_validation_keeps_choices_and_can_be_cancelled() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("file", b"ordinary file")]);
        let path = fixture.path().join("file");
        let snapshot = Snapshot::from_output(
            fixture.path(),
            format!("{}\n", path.display()).as_bytes(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let mut menu = menu(snapshot, &SOURCE);
        let layout = menu.layout(ScreenSize {
            width: 100,
            height: 30,
        });
        menu.fit(layout);
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        menu.command(Command::MenuAccept, null_key());
        wait_for(&mut menu, |menu| menu.validation_error.is_some());
        assert!(matches!(menu.take_action(), Action::Keep));
        assert_eq!(
            menu.entries.selected_target().unwrap().0.as_os_str(),
            path.as_os_str()
        );
        assert!(matches!(
            menu.command(Command::MenuCancel, null_key()),
            Action::Cancel
        ));
    }
}
