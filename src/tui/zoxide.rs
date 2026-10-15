//! Noninteractive zoxide facts presented by the shared generated-entry controller.
use super::canvas::Canvas;
use super::entry_view::{
    self, EntryPolicy, EntryProjection, EntryQuery, EntryRow, EntrySearchOptions, EntrySnapshot,
    EntrySource, EntryWindow, OwnedSnapshot,
};
use super::file_picker::FilePicker;
use super::keymap::Command;
use super::label::{color_directory_segments, compact_path_label};
use super::navigation::{BufferKey, Navigation};
use super::root_policy::RootPolicy;
use super::window::{
    BodyMinimum, CandidateCapacity, FrameLayout, LayoutRequest, PanelSpace, ResponsivePolicy,
    WindowRef,
};
use super::ScreenSize;
use crate::worker::{WorkerJob, WorkerPermit};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const CHOICE_LIMIT: usize = 4096;
const PROCESS_LIMIT: Duration = Duration::from_secs(5);
static SOURCE: ZoxideSource = ZoxideSource;

struct ZoxideSource;
impl EntrySource for ZoxideSource {
    fn load(
        &self,
        root: &Path,
        _policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        let mut command = std::process::Command::new("zoxide");
        command.args(["query", "--list"]).current_dir(root);
        let output = permit
            .run_bounded(&mut command, PROCESS_LIMIT, OUTPUT_BYTES, 16 * 1024)
            .map_err(|error| format!("Zoxide query failed: {error}"))?;
        if !output.success() {
            let message = ov_text::sanitize_label_owned(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            );
            return Err(if message.is_empty() {
                "Zoxide query failed or exceeded its limit".to_owned()
            } else {
                format!("Zoxide query failed: {message}")
            });
        }
        Ok(Arc::new(Snapshot::from_output(
            root,
            &output.stdout,
            permit,
        )?))
    }
    fn load_preview(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        // Preview reads ordinary directory facts; it never queries or augments choices.
        crate::directory::DirectorySource.load_preview(root, policy, permit)
    }
    fn selection_metadata(&self) -> bool {
        true
    }
}

struct Choice {
    path: PathBuf,
    label: String,
}
struct Snapshot {
    root: PathBuf,
    choices: Vec<Choice>,
}
impl Snapshot {
    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            choices: Vec::new(),
        }
    }
    fn from_output(root: &Path, output: &[u8], permit: &WorkerPermit) -> Result<Self, String> {
        let mut snapshot = Self::empty(root.to_owned());
        let mut seen = HashSet::new();
        for bytes in output
            .split(|byte| *byte == b'\n')
            .filter(|bytes| !bytes.is_empty())
        {
            permit.check()?;
            if bytes.contains(&0) {
                return Err("Zoxide returned a NUL in a directory path".to_owned());
            }
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(
                std::str::from_utf8(bytes).map_err(|_| "Zoxide returned a non-UTF-8 path")?,
            );
            if !path.is_absolute() {
                return Err("Zoxide returned a relative directory path".to_owned());
            }
            if !seen.insert(path.as_os_str().to_owned()) {
                continue;
            }
            if snapshot.choices.len() == CHOICE_LIMIT {
                return Err("Zoxide returned too many directory choices".to_owned());
            }
            let label = crate::paths::display_home_path(&path);
            snapshot.choices.push(Choice { path, label });
        }
        if snapshot.choices.is_empty() {
            return Err("Zoxide returned no directories".to_owned());
        }
        Ok(snapshot)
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
        let matcher = crate::search_pattern::Orderless::with_options(
            query,
            crate::search_pattern::QueryOptions::PATH,
        );
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut rows = Vec::new();
        for choice in &self.choices {
            permit.check()?;
            if matcher.matches(choice.label.as_str()) {
                let label = compact_path_label(&choice.label, columns.saturating_sub(2));
                let highlights = matcher
                    .ranges(&label)
                    .into_iter()
                    .map(|(start, end)| (start + 2, end + 2))
                    .collect();
                rows.push(EntryRow {
                    candidate: None,
                    text: format!("  {}", color_directory_segments(&label)),
                    highlights,
                    level: 0,
                    matched: true,
                    target: Some((choice.path.clone(), true)),
                    location: None,
                    gutter: super::outline_tree::TreeGutter::default(),
                });
            }
        }
        let selected = selected
            .filter(|selected| {
                rows.iter().any(|row| {
                    row.target
                        .as_ref()
                        .is_some_and(|target| target.0.as_os_str() == selected.as_os_str())
                })
            })
            .map(Path::to_owned)
            .or_else(|| {
                rows.first()
                    .and_then(|row| row.target.as_ref().map(|target| target.0.clone()))
            });
        Ok(EntryProjection {
            keyboard_start_row: 0,
            matched: rows.len(),
            overflow: rows.len() > budget,
            rows,
            partial: false,
            selected,
        })
    }
}

impl EntrySnapshot for Snapshot {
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
        })))
    }
}
struct Query {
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
        self.snapshot
            .project(&self.query, budget, columns, selected, permit)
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
        self.owner == nav.selected_window_ref() && self.origin == nav.key()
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
            self.accept();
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
        self.validation = Some(WorkerJob::spawn_waking(
            "zoxide-destination",
            move |permit| {
                permit.check()?;
                let metadata = std::fs::metadata(&root)
                    .map_err(|error| format!("Directory unavailable: {error}"))?;
                if !metadata.is_dir() {
                    return Err("Selected zoxide path is not a directory".to_owned());
                }
                let mut policy =
                    RootPolicy::resolve(&root.join("*zoxide-origin*"), None, |path| {
                        crate::document::project_root_with_permit(path, permit)
                    })?;
                policy.invocation_directory = root.clone();
                permit.check()?;
                Ok(Destination { root, policy })
            },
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
        if matches!(action, entry_view::Action::EnterDirectory(_))
            || (command == Command::MenuAccept && self.entries.acceptance_ready())
        {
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
            prompt.label = "Zoxide: ";
            prompt
        })
    }
}
fn null_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choices_are_only_zoxide_paths_and_preserve_raw_lookup_spelling() {
        let snapshot = Snapshot::from_output(
            Path::new("/origin"),
            b"/a directory\n/a/link/../x\n/a directory\n",
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(snapshot.choices.len(), 2);
        assert_eq!(
            snapshot.choices[1].path.as_os_str(),
            Path::new("/a/link/../x").as_os_str()
        );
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
    fn compact_rows_reserve_the_marker_and_match_full_paths() {
        let permit = WorkerPermit::for_test();
        let path = "/long-parent-that-will-be-hidden/target-directory";
        let snapshot = Arc::new(
            Snapshot::from_output(
                Path::new("/origin"),
                format!("{path}\n").as_bytes(),
                &permit,
            )
            .unwrap(),
        );
        for query in ["long-parent", "target"] {
            let facts = Arc::clone(&snapshot)
                .prepare_query(query, EntrySearchOptions::default(), &permit)
                .unwrap()
                .unwrap();
            let projection = facts.project(30, 24, None, &permit).unwrap();
            let row = &projection.rows[0];
            let text = ov_text::strip_ansi(&row.text);
            assert!(text.starts_with("  …"));
            assert!(text.ends_with("target-directory"));
            assert!(crate::render::visible_width(&text) <= 24);
            assert_eq!(
                row.target.as_ref().unwrap().0.as_os_str(),
                Path::new(path).as_os_str()
            );
            for &(start, end) in &row.highlights {
                assert!(start >= 2 && end <= text.chars().count());
                let highlighted: String = text.chars().skip(start).take(end - start).collect();
                assert!(highlighted.contains("target"));
            }
        }
    }

    #[test]
    fn compact_unicode_paths_keep_directory_faces_and_match_cells() {
        let permit = WorkerPermit::for_test();
        let path = "/long-parent/界/target-directory";
        let snapshot = Snapshot::from_output(
            Path::new("/origin"),
            format!("{path}\n").as_bytes(),
            &permit,
        )
        .unwrap();
        let projection = snapshot.project("target", 8, 26, None, &permit).unwrap();
        let row = &projection.rows[0];
        let text = ov_text::strip_ansi(&row.text);
        assert_eq!(text, "  …ent/界/target-directory");
        let match_byte = text.find("target").unwrap();
        let match_char = text[..match_byte].chars().count();
        assert_eq!(row.highlights, vec![(match_char, match_char + 6)]);

        let mut tree = super::super::outline_tree::OutlineTree::new(1);
        tree.cursor = 1;
        let mut canvas = Canvas::new(26, 1);
        let expected_match_background = canvas.style_of(&super::super::faces::SEARCH_MATCH).bg;
        let expected_near_foreground = canvas
            .style_of(&super::super::faces::FILE_PICKER_DIRECTORY_NEAR)
            .fg;
        let expected_middle_foreground = canvas
            .style_of(&super::super::faces::FILE_PICKER_DIRECTORY_MIDDLE)
            .fg;
        let near_byte = text.find("界").unwrap();
        let near_column = crate::render::visible_width(&text[..near_byte]);
        let match_column = crate::render::visible_width(&text[..match_byte]);
        tree.draw_with_selection(
            &projection,
            &mut canvas,
            super::super::outline_tree::TreeViewport {
                body_start: 0,
                height: 1,
                width: 26,
            },
            None,
            super::super::outline_tree::TreeDrawing {
                focused: true,
                active: true,
                selection: super::super::outline_tree::TreeSelection::None,
            },
        );
        let painted = canvas.row(0);
        assert_eq!(painted[2].fg, expected_middle_foreground);
        assert_eq!(painted[near_column].fg, expected_near_foreground);
        assert_eq!(painted[match_column].bg, expected_match_background);
        assert_ne!(painted[match_column - 1].bg, expected_match_background);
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
            assert_eq!(projection.rows.len(), count);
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
    fn path_coloring_adds_one_bounded_allocation_per_choice() {
        let labels: Vec<String> = (0..256)
            .map(|index| format!("/parent-{index}/nested/choice"))
            .collect();
        // Resolve the shared theme faces before counting per-choice strings.
        std::hint::black_box(color_directory_segments(&labels[0]));
        for count in [16, 256] {
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                let mut bytes = 0;
                for label in &labels[..count] {
                    bytes += color_directory_segments(label).len();
                }
                std::hint::black_box(bytes);
            });
            assert_eq!(allocations, count as u64);
        }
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
