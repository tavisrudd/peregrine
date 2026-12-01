use super::super::entry_pointer;
use crate::directory::DirectorySource;
use crate::faces::DIRECTORY_SEARCH_COUNT;
use crate::tui::highlight_excerpt;
use crate::worker::pool::{Lane, lane, wait_idle};

use super::super::modeline::{ModelineCache, ModelineOptions};
use super::super::window::{FrameId, PanelRequest, WindowId};
use super::*;
use crate::alloc_count::count_allocations;
use crate::paths::display_path;
use crate::retirement::Retirement;
use crossterm::event::{KeyCode, KeyModifiers};
use pere_test_support::FixtureDir;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::{LazyLock, atomic::Ordering};
use std::time::{Duration, Instant};

mod directory_history;

const DIRECTORY_SOURCE: DirectorySource = DirectorySource {
    highlighter: highlight_excerpt,
};

impl EntryWindow {
    fn new(
        source: &'static dyn EntrySource,
        snapshot: Arc<dyn EntrySnapshot>,
        policy: EntryPolicy,
    ) -> Self {
        let mut entries = Self::from_snapshot(
            source,
            &crate::mode::DIRECTORY_MODE,
            OwnedSnapshot::new(snapshot),
            policy,
            None,
        );
        entries.set_registry(Arc::new(super::super::keymap::registry::Registry::default()));
        entries
    }
}

struct Source;
static SOURCE: Source = Source;
struct Snapshot {
    root: PathBuf,
    hidden: bool,
}
impl EntrySource for Source {
    fn load(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        permit.check()?;
        Ok(Arc::new(Snapshot {
            root: root.to_owned(),
            hidden: policy.hidden,
        }))
    }
}
impl EntrySnapshot for Snapshot {
    fn root(&self) -> &Path {
        &self.root
    }
    fn prepare(
        &self,
        query: &str,
        _: usize,
        selected: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        permit.check()?;
        let matcher = super::super::Orderless::new(query);
        let mut rows = vec![EntryRow {
            entry: None,
            selects: RowSelects::Nothing,
            link: None,
            hit_line_column: None,
            candidate: None,
            matched: false,
            text: "root/".to_owned(),
            highlights: Vec::new(),
            level: 0,
            target: Some((self.root.clone(), true)),
            location: None,
        }];
        for name in ["alpha", "beta", ".hidden"] {
            if name == ".hidden" && !self.hidden {
                continue;
            }
            if matcher.matches(name) {
                rows.push(EntryRow {
                    entry: None,
                    selects: RowSelects::Nothing,
                    link: None,
                    hit_line_column: None,
                    candidate: None,
                    matched: true,
                    text: format!("  {name}/"),
                    highlights: matcher
                        .ranges(name)
                        .into_iter()
                        .map(|(a, b)| (a + 2, b + 2))
                        .collect(),
                    level: 1,
                    target: Some((self.root.join(name), true)),
                    location: None,
                });
            }
            if name == "alpha" {
                rows.push(EntryRow {
                    entry: None,
                    selects: RowSelects::Nothing,
                    link: None,
                    hit_line_column: None,
                    candidate: None,
                    matched: false,
                    text: "    10 unlisted".to_owned(),
                    highlights: Vec::new(),
                    level: 2,
                    target: None,
                    location: None,
                });
            }
        }
        let selected = selected
            .filter(|path| {
                rows.iter()
                    .skip(1)
                    .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
            })
            .map(Path::to_owned)
            .or_else(|| {
                rows.iter()
                    .skip(1)
                    .find_map(|row| row.target.as_ref().map(|target| target.0.clone()))
            });
        Ok(EntryProjection {
            segments: Vec::new(),
            keyboard_start_row: 1,
            match_face: crate::faces::SEARCH_MATCH,
            matched: rows
                .iter()
                .skip(1)
                .filter(|row| row.target.is_some())
                .count(),
            rows,
            partial: false,
            overflow: false,
            selected,
        })
    }
}
fn window() -> EntryWindow {
    let mut window = EntryWindow::new(
        &SOURCE,
        Arc::new(Snapshot {
            root: PathBuf::from("/directory-fixture"),
            hidden: false,
        }),
        EntryPolicy::default(),
    );
    window.size = (54, 20);
    window.dirty &= !ENTRY_GEOMETRY;
    window.schedule();
    settle(&mut window);
    window
}

#[test]
fn prepared_entry_labels_preserve_paths_without_input_filesystem_probes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = FileFixture::new();
    std::fs::write(fixture.join(".git"), "gitdir: elsewhere").unwrap();
    let root = fixture.path.clone();
    let snapshot: Arc<dyn EntrySnapshot> = Arc::new(Snapshot {
        root: root.clone(),
        hidden: true,
    });
    let counter = Arc::new(AtomicUsize::new(0));
    let probes = counter.clone();
    let probe: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        probes.fetch_add(1, Ordering::Relaxed);
    });
    let worker_probe = probe.clone();
    let worker_counter = counter.clone();
    let worker_snapshot = OwnedSnapshot::new(snapshot.clone());
    let mut job = WorkerJob::spawn("entry-label-test", move |permit| {
        crate::paths::with_display_path_filesystem_probe(worker_probe, || {
            let mut projection = worker_snapshot.prepare(
                "",
                30,
                None,
                Some(&crate::test_fixtures::CATALOG),
                permit,
            )?;
            for name in ["界-é", "./missing", "missing", "control\nname"] {
                projection.rows.push(EntryRow {
                    entry: None,
                    selects: RowSelects::Nothing,
                    link: None,
                    hit_line_column: None,
                    candidate: None,
                    text: name.to_owned(),
                    highlights: Vec::new(),
                    level: 1,
                    matched: true,
                    target: Some((root.join(name), false)),
                    location: None,
                });
            }
            let prepared = Prepared::new(0, projection).prepare_chrome(&worker_snapshot, permit)?;
            assert_eq!(
                worker_snapshot.0.labels.0.lock().unwrap().len(),
                2,
                "preparation resolves the root and selected row only"
            );
            let probes = worker_counter.load(Ordering::Relaxed);
            let _repeated = EntryChrome::prepare(
                worker_snapshot.root(),
                None,
                &worker_snapshot.0.labels,
                permit,
            )?;
            assert_eq!(
                worker_counter.load(Ordering::Relaxed),
                probes,
                "the same snapshot reuses its resolved path labels"
            );
            Ok(prepared)
        })
    });
    job.wait_ready();
    let prepared = job.poll().unwrap().unwrap();
    assert!(
        counter.load(Ordering::Relaxed) > 0,
        "worker probes are injected"
    );
    let expected_root = crate::paths::display_path(&fixture);
    let expected: Vec<_> = prepared
        .selectable
        .iter()
        .map(|row| {
            crate::paths::display_path(&prepared.projection.rows[*row].target.as_ref().unwrap().0)
        })
        .collect();
    assert!(expected.iter().any(|label| label == "界-é"));
    counter.store(0, Ordering::Relaxed);
    crate::paths::with_display_path_filesystem_probe(probe, || {
        let mut entries = EntryWindow::new(&SOURCE, snapshot, EntryPolicy::default());
        entries.previewing = false;
        entries.install_projection(prepared);
        assert_eq!(entries.selection_work.chrome.root, expected_root);
        for (index, label) in expected.iter().enumerate() {
            entries.selected = index;
            entries.metadata_path = None;
            entries.select_metadata();
            if let Some(job) = entries.metadata_job.as_mut() {
                job.wait_ready();
                entries.poll();
            }
            assert_eq!(entries.modeline_path(), label);
        }
        assert_eq!(
            counter.load(Ordering::Relaxed),
            0,
            "input thread probed labels"
        );
    });
}

#[test]
fn interaction_readiness_tracks_query_but_excludes_discovery_and_metadata() {
    let mut entries = window();
    assert!(!entries.interaction_pending());
    entries.query = "alpha".to_owned();
    entries.schedule();
    assert!(entries.interaction_pending());
    assert!(entries.interaction_task_pending());
    settle(&mut entries);
    assert!(!entries.interaction_pending());
    assert!(!entries.interaction_task_pending());
    entries.size = (100, 20);
    entries.schedule();
    assert!(entries.job.is_some());
    assert!(entries.interaction_pending());
    assert!(entries.interaction_task_pending());
    settle(&mut entries);
    let (discovery, discovery_sender) = WorkerJob::expired_for_test();
    entries.buffer.current.lock().unwrap().discovery = Some(discovery);
    entries.dirty |= ENTRY_DISCOVERY;
    let (metadata, metadata_sender) = WorkerJob::expired_for_test();
    entries.metadata_job = Some(metadata);
    entries.dirty |= ENTRY_METADATA;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!entries.interaction_pending());
            assert!(!entries.interaction_task_pending());
        }
    });
    assert_eq!(allocations, 0);
    drop((discovery_sender, metadata_sender));
}
#[test]
fn ordinary_entry_host_publishes_while_its_first_preview_is_gated() {
    use std::sync::atomic::Ordering;
    let (source, gate) = gated_source_for_test(&SOURCE);
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join("alpha")).unwrap();
    std::fs::create_dir(fixture.join("beta")).unwrap();
    for width in [100, 54] {
        let layout = App::new("* Owner\n", &fixture.join("owner.org"), width, 30).frame_layout();
        let mut entries = EntryWindow::new(
            source,
            Arc::new(Snapshot {
                root: fixture.path.clone(),
                hidden: false,
            }),
            EntryPolicy::default(),
        );
        entries.fit(layout);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !entries.acceptance_ready() || entries.selected_target().is_none() {
            entries.poll();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(entries.preview.waiting(), "the worker gate is closed");
        assert!(!entries.interaction_pending(), "preview is not host work");
        assert!(!entries.interaction_task_pending());
        assert!(!entries.holding_preview_frame());
        let before = entries.allocations(layout);
        let mut canvas = Canvas::new(width, 30);
        entries.draw(&mut canvas, layout).unwrap();
        let text = (0..30)
            .map(|row| canvas.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("alpha") && text.contains("beta"), "{text}");
        assert_eq!(entries.minibuffer_prompt().unwrap().label, "Search: ");
        assert!(entries.preview.frame_layout().is_none());
        gate.store(true, Ordering::Release);
        settle(&mut entries);
        assert!(entries.preview.frame_layout().is_some());
        let after = entries.allocations(layout);
        assert_eq!(
            (before.entries, before.preview),
            (after.entries, after.preview)
        );
        gate.store(false, Ordering::Release);
        let previous = entries.preview.displayed_target().unwrap().key.clone();
        entries.named_command(Command::MenuNext);
        assert!(entries.preview.waiting());
        assert!(!entries.interaction_pending());
        assert!(!entries.holding_preview_frame());
        assert_eq!(entries.preview.displayed_target().unwrap().key, previous);
        assert_ne!(entries.selected_target().unwrap().0, previous.0);
        entries.pending_accept = true;
        assert!(
            entries.interaction_pending(),
            "acceptance retains its barrier"
        );
        entries.pending_accept = false;
        gate.store(true, Ordering::Release);
        settle(&mut entries);
        assert_ne!(entries.preview.displayed_target().unwrap().key, previous);
        gate.store(false, Ordering::Release);
    }
}

#[test]
fn asynchronous_preview_readiness_is_shared_by_attached_entry_windows() {
    use super::super::preview::PreviewReadiness;
    let fixture = FileFixture::new();
    let layout = App::new("* Owner\n", &fixture.join("owner.org"), 100, 30).frame_layout();
    let mut entries = fixture.entries();
    assert_eq!(entries.preview_readiness(), PreviewReadiness::Asynchronous);
    entries.load_preview_asynchronously();
    assert_eq!(entries.preview_readiness(), PreviewReadiness::Asynchronous);
    // Attached and handed-over windows share the ordinary asynchronous policy.
    assert_eq!(
        entries.attached().preview_readiness(),
        PreviewReadiness::Asynchronous
    );
    entries.fit(layout);
    settle(&mut entries);
    assert_eq!(
        entries.asynchronous_poll_interval(Instant::now()),
        ENTRY_WORK_POLL
    );
}
#[test]
fn query_preview_geometry_keeps_its_request_context_through_poll_and_flush() {
    let fixture = FileFixture::new();
    let owner_path = fixture.join("owner.org");
    let nav = Navigation::new(
        App::new("* Owner\n", &owner_path, 100, 30),
        None,
        false,
        owner_path,
    );
    let layout = nav.app.frame_layout();
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let opening = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let mut entries = {
        let _context = crate::event_trace::context_guard(opening);
        let mut entries = fixture.entries();
        // Ordinary directory opening initially selects the protected root.
        // The low-level fixture constructor otherwise selects its first
        // child and already reserves preview space before this query.
        entries.preferred_target = Some(EntryIdentity {
            path: fixture.path.clone(),
            location: None,
            matched: false,
        });
        entries.fit(layout);
        entries
    };
    settle(&mut entries);
    assert_eq!(
        entries.selected_target(),
        Some(&(fixture.path.clone(), true))
    );
    let full_width = entries.size.0;
    assert_eq!(entries.publication.accepted_context(), Some(opening));
    let mut canvas = Canvas::new(100, 30);
    entries.draw_inner(&mut canvas, layout).unwrap();
    entries.stage_preview_paint(owner, layout);
    entries.commit_preview_paint(Some(1), Instant::now());
    assert!(entries.publication.initial_published());

    let query = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    {
        let _context = crate::event_trace::context_guard(query);
        for character in "chosen".chars() {
            assert!(matches!(
                entries.command(Command::InputSelfInsert, key(KeyCode::Char(character))),
                Action::Handled
            ));
        }
    }
    assert!(crate::event_trace::current().is_none());
    settle(&mut entries);
    assert_eq!(
        entries.selected_target(),
        Some(&(fixture.join("chosen.org"), false))
    );
    assert!(
        entries.size.0 < full_width,
        "the selected preview forces a second listing projection"
    );
    assert_eq!(entries.publication.accepted_context(), Some(query));
    assert_eq!(entries.publication.preview_context(), Some(query));
    entries.draw_inner(&mut canvas, layout).unwrap();
    entries.stage_preview_paint(owner, layout);
    entries.commit_preview_paint(Some(2), Instant::now());
    assert!(!entries.publication.preview_pending());
}
fn settle(window: &mut EntryWindow) {
    let due = Instant::now() + Duration::from_secs(3);
    // Settle the available view; a controlled progressive-discovery test
    // may deliberately hold its buffer job while exercising these rows.
    while window.job.is_some()
        || window.query_job.is_some()
        || window.refresh.is_some()
        || window.preview.waiting()
        || window.metadata_job.is_some()
    {
        window.poll();
        assert!(Instant::now() < due, "entry worker did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn hosted_command_facts_follow_the_entry_owner_without_mutating_it() {
    let mut entries = window();
    entries.query = "retained query".to_owned();
    let facts = entries.command_capabilities();
    assert!(facts.supports_hosted(Command::EntryRefresh));
    assert!(!facts.supports_hosted(Command::EntryParent));
    assert!(!facts.supports_hosted(Command::InputSelfInsert));
    assert!(!facts.supports_hosted(Command::EntryToggleRoot));
    assert!(!facts.supports_hosted(Command::Help));
    assert_eq!(entries.query, "retained query");

    let narrowed = EntryCapabilities {
        narrows_directories: true,
    };
    assert!(narrowed.supports_hosted(Command::EntryParent));
    assert!(narrowed.supports_hosted(Command::ZoxideProjects));
    assert!(!facts.supports_hosted(Command::ZoxideProjects));
}

#[test]
fn named_entry_commands_use_command_identity_without_a_physical_key() {
    let mut named = window();
    let mut keyed = window();
    named.query = "a界z".to_owned();
    named.input_cursor = 1;
    keyed.query = named.query.clone();
    keyed.input_cursor = named.input_cursor;

    assert!(matches!(
        named.named_command(Command::InputDeleteForward),
        Action::Handled
    ));
    assert!(matches!(
        keyed.command(Command::InputDeleteForward, key(KeyCode::Up)),
        Action::Handled
    ));
    assert_eq!(named.query, "az");
    assert_eq!(
        (&named.query, named.input_cursor),
        (&keyed.query, keyed.input_cursor)
    );

    assert!(matches!(
        named.named_command(Command::InputStart),
        Action::Handled
    ));
    assert!(matches!(
        keyed.command(Command::InputStart, key(KeyCode::Right)),
        Action::Handled
    ));
    assert_eq!((named.input_cursor, keyed.input_cursor), (0, 0));

    let query = named.query.clone();
    assert!(matches!(
        named.named_command(Command::InputSelfInsert),
        Action::Pass
    ));
    assert_eq!(named.query, query);
}

#[test]
fn named_buffer_boundaries_use_entry_endpoints() {
    let mut named = window();
    let mut direct = window();
    for (command, last) in [(Command::End, true), (Command::Start, false)] {
        assert!(matches!(named.named_command(command), Action::Handled));
        direct.select_endpoint(last);
        assert_eq!(named.selected, direct.selected);
        assert_eq!(named.selected_target(), direct.selected_target());
        assert_eq!(named.tree.cursor, direct.tree.cursor);
    }
}

#[test]
fn named_entry_selection_and_paging_match_the_owner_operations() {
    let mut named = window();
    let mut direct = window();

    assert!(matches!(
        named.named_command(Command::SelectionEnd),
        Action::Handled
    ));
    assert!(matches!(
        direct.command(Command::SelectionEnd, key(KeyCode::Null)),
        Action::Handled
    ));
    assert_eq!(named.selected, direct.selected);
    assert_eq!(named.selected_target(), direct.selected_target());

    assert!(matches!(
        named.named_command(Command::PageDown),
        Action::Handled
    ));
    assert!(matches!(
        direct.command(Command::PageDown, key(KeyCode::Null)),
        Action::Handled
    ));
    assert_eq!(named.tree.cursor, direct.tree.cursor);
    assert_eq!(named.tree.top, direct.tree.top);
}

#[test]
fn spread_directory_rows_select_preview_open_and_step_as_their_files() {
    crate::test_fixtures::activate_catalog_faces();
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("pair")).unwrap();
    for name in ["pair/x.org", "pair/y.org"]
        .into_iter()
        .map(str::to_owned)
        .chain((0..10).map(|file| format!("z{file}.org")))
    {
        std::fs::write(fixture.join(name), "* Heading\n").unwrap();
    }
    let mut entries = fixture.entries();
    entries.previewing = false;
    let layout = FrameLayout::single(
        ScreenSize {
            width: 100,
            height: 8,
        },
        PanelRequest::default(),
        1,
    );
    entries.fit(layout);
    entries.query = "org".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert!(entries.projection.overflow);
    let index = |entries: &EntryWindow, name: &str| {
        entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join(name)
            })
            .unwrap_or_else(|| panic!("{name} is not selectable"))
    };
    let (x, y) = (index(&entries, "pair/x.org"), index(&entries, "pair/y.org"));
    for (selectable, name) in [(x, "x.org"), (y, "y.org")] {
        let row = &entries.projection.rows[entries.selectable[selectable]];
        assert!(pere_text::strip_ansi(&row.text).ends_with(&format!(" pair/{name}")));
        assert!(row.matched);
        assert!(entries.matches.contains(&selectable));
    }
    assert!(!entries.projection.rows.iter().any(|row| {
        row.target
            .as_ref()
            .is_some_and(|target| target.0 == fixture.join("pair"))
    }));
    // Match stepping, preview and opening act on each file.
    entries.select_index(x);
    assert!(entries.step_match(true));
    assert_eq!(entries.selected, y);
    assert_eq!(
        entries.selected_target(),
        Some(&(fixture.join("pair/y.org"), false))
    );
    assert_eq!(
        entries.preview_target().unwrap().key.0,
        fixture.join("pair/y.org")
    );
    assert!(matches!(
        entries.command(Command::MenuAccept, key(KeyCode::Enter)),
        Action::Handled
    ));
    assert!(entries.accepting);
    assert_eq!(
        entries.preview_target().unwrap().key.0,
        fixture.join("pair/y.org")
    );
    // Drawn, the leading directory keeps the directory face, the file
    // its own, and an unselected match only shades the name.
    entries.accepting = false;
    entries.previewing = false;
    entries.select_index(y);
    let mut canvas = Canvas::new(100, 8);
    entries.draw(&mut canvas, layout).unwrap();
    let cell = |canvas: &mut Canvas, text: &str, needle: &str| {
        let row = (0..8)
            .find(|row| canvas.row_text(*row).contains(text))
            .unwrap_or_else(|| panic!("{text} is not drawn"));
        let line = canvas.row_text(row);
        let column = line[..line.find(text).unwrap() + text.find(needle).unwrap()]
            .chars()
            .count();
        let cell = canvas.row(row)[column];
        (
            canvas.palette.rgb_of(cell.fg),
            canvas.palette.rgb_of(cell.bg),
            cell.attrs,
        )
    };
    let directory = crate::mode::directory_faces::DIRECTORY_ENTRY_DIRECTORY
        .id()
        .get();
    let org = crate::document::mode::org_faces::DIRECTORY_ENTRY_ORG
        .id()
        .get();
    let shade = crate::faces::DIRECTORY_SEARCH_MATCH.get();
    let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "pair");
    assert_eq!((fg, bg), (directory.fg, None));
    assert_ne!(attrs & pere_render::Face::BOLD, 0);
    let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "x.");
    assert_eq!((fg, bg, attrs & pere_render::Face::BOLD), (org.fg, None, 0));
    let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "org");
    assert_eq!(
        (fg, bg),
        (org.fg, shade.bg),
        "the match keeps the name's colour"
    );
    assert_eq!(attrs & pere_render::Face::BOLD, 0);
    let (_, bg, _) = cell(&mut canvas, "pair/y.org", "org");
    assert_eq!(
        bg,
        crate::faces::SEARCH_CURRENT_MATCH.bg,
        "the selected match"
    );
}

#[test]
fn match_movement_skips_context_but_includes_matching_directories() {
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("a-context")).unwrap();
    std::fs::create_dir_all(fixture.join("b-needle-dir")).unwrap();
    std::fs::create_dir_all(fixture.join("c-context")).unwrap();
    // The results fit the window, so every directory keeps its own row.
    for name in [
        "a-context/needle.org",
        "c-context/needle.org",
        "c-context/other-needle.org",
    ] {
        std::fs::write(fixture.join(name), "* Needle\n").unwrap();
    }
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    entries.schedule();
    settle(&mut entries);
    entries.select_index(0);
    assert_eq!(
        entries.next_matching_index(true),
        Some(1),
        "empty query skips the root"
    );
    assert_eq!(entries.next_matching_index(false), None);
    entries.query = "needle".to_owned();
    entries.schedule();
    settle(&mut entries);
    let index = |entries: &EntryWindow, name: &str| {
        entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join(name)
            })
            .unwrap()
    };
    let first = index(&entries, "a-context/needle.org");
    let directory = index(&entries, "b-needle-dir");
    let context = index(&entries, "c-context");
    let third = index(&entries, "c-context/needle.org");
    let last = index(&entries, "c-context/other-needle.org");
    assert_eq!(entries.matches, vec![first, directory, third, last]);
    entries.select_index(first);
    let query = entries.query.clone();
    entries.command(Command::EntryNextMatch, key(KeyCode::Null));
    assert_eq!(entries.selected, directory);
    assert!(entries.selected_target().unwrap().1);
    entries.command(Command::EntryNextMatch, key(KeyCode::Null));
    assert_eq!(entries.selected, third);
    assert!(entries.step_match(true));
    assert_eq!(entries.selected, last);
    assert!(!entries.step_match(true), "the last match does not wrap");
    entries.select_index(third);
    entries.command(Command::EntryPreviousMatch, key(KeyCode::Null));
    assert_eq!(entries.selected, directory);
    entries.command(Command::MenuNext, key(KeyCode::Down));
    assert_eq!(entries.selected, context, "arrows retain context rows");
    assert!(entries.step_match(false));
    assert_eq!(entries.selected, directory);
    let row = entries.selectable[context];
    assert!(entries.pointer_select(
        (0, row),
        TreeViewport {
            body_start: 0,
            height: 30,
            width: 100,
        }
    ));
    assert_eq!(entries.selected, context, "mouse retains context rows");
    assert!(entries.step_match(true));
    assert_eq!(entries.selected, third);
    entries.select_index(first);
    assert!(!entries.step_match(false), "the first match does not wrap");
    assert_eq!(entries.query, query);
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(entries.next_matching_index(true), Some(directory));
            assert_eq!(entries.next_matching_index(false), None);
        }
    });
    assert_eq!(allocations, 0);
    entries.query = "no-such-match".to_owned();
    entries.schedule();
    assert!(
        entries.step_match(true),
        "pending match intent is retained without moving old-query rows"
    );
    assert_eq!(entries.selected, first);
    settle(&mut entries);
    assert!(entries.matches.is_empty());
    assert!(!entries.step_match(true));
    assert!(!entries.step_match(false));
    assert!(entries.selected_target().is_none());
}

#[test]
fn directory_root_requires_pointer_selection_and_empty_roots_have_no_selection() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.size = (54, 20);
    entries.schedule();
    settle(&mut entries);
    let child = entries.selected_target().unwrap().0.clone();
    assert_eq!(child, fixture.join("chosen.org"));
    for command in [
        Command::MenuPrevious,
        Command::SelectionStart,
        Command::HalfPageUp,
    ] {
        entries.command(command, key(KeyCode::Null));
        assert_eq!(entries.selected_target().unwrap().0, child);
    }
    assert!(entries.pointer_select(
        (0, 0),
        TreeViewport {
            body_start: 0,
            height: 20,
            width: 54,
        }
    ));
    assert_eq!(entries.selected_target().unwrap().0, fixture.path);
    assert!(entries.preview_target().is_none());
    entries.schedule();
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        fixture.path,
        "explicit root survives refit"
    );
    assert!(entries.step(-1, false));
    assert_eq!(entries.selected_target().unwrap().0, child);
    assert!(!entries.step(-1, true), "wrapping cannot select the root");
    std::fs::remove_file(fixture.join("chosen.org")).unwrap();
    let mut empty = fixture.entries();
    empty.size = (54, 20);
    empty.schedule();
    settle(&mut empty);
    assert!(empty.selected_target().is_none());
    assert!(empty.preview_target().is_none());
    for command in [
        Command::MenuNext,
        Command::MenuPrevious,
        Command::SelectionStart,
        Command::SelectionEnd,
        Command::PageDown,
    ] {
        empty.command(command, key(KeyCode::Null));
        assert!(empty.selected_target().is_none());
    }
    assert!(empty.pointer_select(
        (0, 0),
        TreeViewport {
            body_start: 0,
            height: 20,
            width: 54,
        }
    ));
    assert_eq!(empty.selected_target().unwrap().0, fixture.path);
}

#[test]
fn attached_queries_and_selection_remain_window_local() {
    let mut first = window();
    first.select_endpoint(true);
    let mut second = first.attached();
    second.size = first.size;
    second.schedule();
    settle(&mut second);
    assert_eq!(
        second.selected_target().unwrap().0,
        PathBuf::from("/directory-fixture/beta")
    );
    assert!(Arc::ptr_eq(&first.buffer, &second.buffer));
    first.query = "alpha".to_owned();
    first.schedule();
    second.query = "beta".to_owned();
    second.schedule();
    settle(&mut first);
    settle(&mut second);
    assert_eq!(
        first.selected_target().unwrap().0,
        PathBuf::from("/directory-fixture/alpha")
    );
    assert_eq!(
        second.selected_target().unwrap().0,
        PathBuf::from("/directory-fixture/beta")
    );
    assert_eq!(first.query, "alpha");
    assert_eq!(second.query, "beta");
}

#[test]
fn latest_shared_refresh_wins_and_attached_windows_adopt_facts() {
    let mut first = window();
    let mut second = first.attached();
    second.size = first.size;
    first.query = "alpha".to_owned();
    first.schedule();
    settle(&mut first);
    second.query = "beta".to_owned();
    second.schedule();
    settle(&mut second);
    first.refresh(EntryPolicy {
        hidden: false,
        no_ignore: true,
    });
    second.refresh(EntryPolicy {
        hidden: true,
        no_ignore: false,
    });
    settle(&mut first); // Older completion must not publish its policy.
    assert_eq!(first.buffer.current.lock().unwrap().revision, 0);
    settle(&mut second);
    first.dirty |= ENTRY_DELIVERY;
    first.poll();
    settle(&mut first);
    let shared = first.buffer.current.lock().unwrap();
    assert_eq!(shared.revision, 1);
    assert!(shared.policy.hidden);
    assert!(!shared.policy.no_ignore);
    assert!(Arc::ptr_eq(&first.snapshot, &second.snapshot));
    assert_eq!(first.query, "alpha");
    assert_eq!(second.query, "beta");
}

#[test]
fn settled_entry_admission_never_enters_work_or_shared_locks() {
    let fixture = FileFixture::new();
    for width in [100, 54] {
        let mut entries = fixture.entries();
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        settle(&mut entries);
        entries.poll_selection(None);
        assert!(!entries.pending());
        let before = entries.admissions_for_test();
        let buffer = entries.buffer.clone();
        let _held = buffer.current.lock().unwrap();
        let (_, allocations) = count_allocations(|| {
            for _ in 0..100 {
                assert!(!entries.pending());
                assert!(!entries.waiting());
                assert!(!entries.interaction_pending());
                assert!(!entries.interaction_task_pending());
                assert!(!entries.poll());
                assert!(!entries.poll_selection(None));
            }
        });
        assert_eq!(entries.admissions_for_test(), before);
        assert_eq!(allocations, 0);
    }
}

#[test]
fn contended_refresh_retains_its_payload_and_peer_delivery() {
    let mut first = window();
    let mut peer = first.attached();
    peer.size = first.size;
    peer.schedule();
    settle(&mut peer);
    peer.poll_selection(None);
    first.refresh(EntryPolicy {
        hidden: true,
        no_ignore: false,
    });
    first.refresh.as_mut().unwrap().wait_ready();
    let buffer = first.buffer.clone();
    let old_generation = peer.delivered_generation;
    {
        let _held = buffer.current.lock().unwrap();
        first.poll();
        assert!(first.refresh_ready.is_some());
        assert!(first.refresh.is_some());
        assert_ne!(first.dirty & ENTRY_REFRESH, 0);
    }
    first.poll();
    assert!(first.refresh_ready.is_none());
    assert!(first.refresh.is_none());
    assert!(buffer.generation.load(std::sync::atomic::Ordering::Acquire) > old_generation);
    peer.dirty |= ENTRY_DELIVERY;
    {
        let _held = buffer.current.lock().unwrap();
        peer.poll();
        assert_eq!(peer.delivered_generation, old_generation);
        assert_ne!(peer.dirty & ENTRY_BUFFER_REVISION, 0);
    }
    peer.poll();
    settle(&mut first);
    settle(&mut peer);
    assert_eq!(peer.revision, first.revision);
    assert!(Arc::ptr_eq(&first.snapshot, &peer.snapshot));
    assert!(peer.refresh_policy.hidden);
}

#[test]
fn bury_retains_query_and_cancels_pending_acceptance() {
    let mut window = window();
    window.query = "alpha".to_owned();
    window.schedule();
    window.query = "beta".to_owned();
    window.schedule();
    settle(&mut window);
    assert_eq!(
        window.selected_target().unwrap().0,
        PathBuf::from("/directory-fixture/beta")
    );
    window.query = "alpha".to_owned();
    window.schedule();
    window.pending_accept = true;
    window.accepting = true;
    assert!(matches!(
        window.command(Command::BuryBuffer, key(KeyCode::Esc)),
        Action::Pass
    ));
    assert!(!window.pending_accept);
    assert!(!window.accepting);
    settle(&mut window);
    assert_eq!(window.query, "alpha");
    assert!(!window.take_pending_accept());
    assert!(!window.accepting);
    assert_eq!(
        window.selected_target().unwrap().0,
        PathBuf::from("/directory-fixture/alpha")
    );
}

#[test]
fn accept_waits_for_latest_projection_and_new_query_cancels_it() {
    let mut window = window();
    window.query = "beta".to_owned();
    window.schedule();
    window.command(Command::MenuAccept, key(KeyCode::Enter));
    assert!(!window.take_pending_accept());
    settle(&mut window);
    assert!(window.take_pending_accept());
    assert!(!window.take_pending_accept());
    assert!(
        matches!(window.command(Command::MenuAccept,key(KeyCode::Enter)),Action::EnterDirectory(path) if path==Path::new("/directory-fixture/beta"))
    );
    window.query = "alpha".to_owned();
    window.input_cursor = 5;
    window.schedule();
    window.command(Command::MenuAccept, key(KeyCode::Enter));
    window.command(Command::InputSelfInsert, key(KeyCode::Char('x')));
    settle(&mut window);
    assert!(!window.take_pending_accept());
    assert!(!window.accepting);
}

#[test]
fn accepting_a_nonempty_unmatched_query_requests_the_shared_notice() {
    let mut entries = window();
    entries.query = "zz-c924-no-such-file-987654".to_owned();
    entries.matches.clear();
    entries.selectable.clear();
    assert!(matches!(entries.accept_directory(true), Action::NoMatch));
    assert!(matches!(
        entries.command(Command::MenuAccept, key(KeyCode::Enter)),
        Action::NoMatch
    ));

    entries.query.clear();
    assert!(matches!(entries.accept_directory(true), Action::Handled));
}

#[test]
fn keyboard_selection_skips_omissions_and_root_accept_is_noop() {
    let mut window = window();
    assert_eq!(window.tree.cursor, 1);
    window.command(Command::MenuNext, key(KeyCode::Down));
    assert_eq!(window.tree.cursor, 3);
    window.command(Command::MenuPrevious, key(KeyCode::Up));
    assert_eq!(window.tree.cursor, 1);
    window.select_endpoint(false);
    assert_eq!(window.tree.cursor, 1);
    assert!(window.pointer_select(
        (0, 0),
        TreeViewport {
            body_start: 0,
            height: 20,
            width: 54,
        }
    ));
    assert!(matches!(
        window.command(Command::MenuAccept, key(KeyCode::Enter)),
        Action::Handled
    ));
    assert!(
        window
            .projection
            .rows
            .iter()
            .enumerate()
            .all(|(row, _)| window.projection.source_anchor(row).is_none())
    );
}

#[test]
fn returning_to_first_child_reveals_root_without_selecting_it() {
    let mut window = window();
    window.tree.top = 1;
    window.command(Command::MenuNext, key(KeyCode::Down));
    window.command(Command::MenuPrevious, key(KeyCode::Up));
    assert_eq!(window.tree.cursor, 1);
    assert_eq!(window.tree.top, 0);
    assert!(window.pointer_select(
        (0, 0),
        TreeViewport {
            body_start: 0,
            height: 20,
            width: 54
        }
    ));
    assert_eq!(window.tree.cursor, 0);
}

#[test]
fn query_clear_restores_root_and_newer_input_overrides_pending_restore() {
    let fixture = FileFixture::new();
    for width in [100, 54] {
        for clear in [
            Command::InputKillAll,
            Command::InputDeleteBackward,
            Command::InputKillLine,
        ] {
            let mut entries = incomplete_window(&fixture);
            entries.size = (width, 27);
            entries.query = "chosen".to_owned();
            entries.input_cursor = entries.query.len();
            entries.schedule();
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                fixture.join("chosen.org")
            );
            match clear {
                Command::InputKillAll => {
                    entries.command(
                        clear,
                        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                    );
                }
                Command::InputDeleteBackward => {
                    for _ in 0..6 {
                        entries.command(clear, key(KeyCode::Backspace));
                    }
                }
                _ => {
                    entries.command(
                        Command::InputStart,
                        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                    );
                    entries.command(
                        clear,
                        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                    );
                }
            }
            assert!(entries.query.is_empty());
            let mut attached = entries.attached();
            attached.size = entries.size;
            attached.schedule();
            settle(&mut entries);
            settle(&mut attached);
            for window in [&entries, &attached] {
                assert_eq!(
                    window.selected_target(),
                    Some(&(fixture.path.clone(), true))
                );
                assert_eq!(window.tree.top, 0);
                assert!(window.preview_target().is_none());
            }
            // Clear again, but move before the replacement projection lands.
            entries.query = "chosen".to_owned();
            entries.input_cursor = 6;
            entries.schedule();
            settle(&mut entries);
            entries.command(
                Command::InputKillAll,
                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            );
            entries.command(Command::MenuNext, key(KeyCode::Down));
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                fixture.join("chosen.org")
            );
            entries.command(Command::InputSelfInsert, key(KeyCode::Char('c')));
            entries.command(
                Command::InputKillAll,
                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            );
            entries.command(Command::InputSelfInsert, key(KeyCode::Char('c')));
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                fixture.join("chosen.org")
            );
        }
    }
}

#[test]
fn failed_replacement_keeps_preview_and_reports_error() {
    let mut window = window();
    let ready = Target {
        key: ("entry-ready-preview.org".into(), None),
        landing: Landing::Start,
        text: Some(Arc::new(
            Projection::plain(Cow::Borrowed("* Ready\nRetained body.\n")).into(),
        )),
        preparation: None,
        search: None,
    };
    window.dirty |= ENTRY_PREVIEW;
    window.preview.select(ready.clone(), 80, 20);
    settle(&mut window);
    let missing = Target {
        key: ("/missing-entry-replacement-fixture.org".into(), None),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    window.dirty |= ENTRY_PREVIEW;
    window.preview.select(missing, 80, 20);
    window.accepting = true;
    settle(&mut window);
    assert!(window.preview.frame_layout().is_some());
    let layout = FrameLayout::in_rect(
        super::super::window::FrameId(0),
        super::super::window::WindowId::FIRST,
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 30,
        },
        PanelRequest::default(),
        0,
    );
    let mut canvas = Canvas::default();
    canvas.begin_frame(100, 30);
    window.draw(&mut canvas, layout).unwrap();
    assert!(
        canvas
            .row_text(layout.rects.header.y)
            .contains("Preview failed")
    );
    assert!(
        canvas
            .row_text(layout.rects.header.y)
            .contains("missing-entry-replacement")
    );
    assert!(!window.accepting);
    assert!(window.take_accept(80, 20).is_none());
    window.dirty |= ENTRY_PREVIEW;
    window.preview.select(ready, 80, 20);
    settle(&mut window);
    canvas.begin_frame(100, 30);
    window.draw(&mut canvas, layout).unwrap();
    assert!(
        !canvas
            .row_text(layout.rects.header.y)
            .contains("Preview failed")
    );
    assert!(!canvas.row_text(layout.rects.header.y).contains("matches"));
}

#[test]
fn failed_preview_preserves_the_match_count() {
    for width in [100, 54] {
        let fixture = FileFixture::new();
        let chosen = fixture.join("chosen.org");
        let mut entries = fixture.entries();
        // The captured listing outlives this file; preview must read it afresh.
        fs::remove_file(&chosen).unwrap();
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.selected_target(), Some(&(chosen, false)));
        assert!(
            entries.preview.error().is_some(),
            "wait for the preview failure"
        );
        let notice = entries.minibuffer_notice().unwrap();
        assert_eq!(notice.text, "1 match");
        assert_eq!(notice.face, DIRECTORY_SEARCH_COUNT);
        let mut canvas = Canvas::new(width, 30);
        entries.draw(&mut canvas, layout).unwrap();
        assert!(!canvas.row_text(layout.rects.header.y).contains("matches"));
    }
}

#[test]
fn directory_window_exports_borrowed_input_without_painting_a_local_prompt() {
    let fixture = FileFixture::new();
    for width in [54, 100] {
        let mut entries = fixture.entries();
        entries.previewing = false;
        assert!(entries.metadata_details.is_empty());
        let mut layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        settle(&mut entries);
        let mut canvas = Canvas::new(width, 30);
        for input_active in [true, false, true] {
            layout.input_active = input_active;
            canvas.begin_frame(width, 30);
            let input = entries.minibuffer_prompt().unwrap();
            assert_eq!(input.label, "Search: ");
            assert_eq!(input.query.as_ptr(), entries.query.as_ptr());
            assert_eq!(input.cursor_byte, entries.input_cursor);
            assert_eq!(input.label_face, crate::faces::DIRECTORY_SEARCH_PROMPT);
            assert_eq!(input.suppressed_attrs, pere_render::Face::UNDERLINE);
            entries.draw(&mut canvas, layout).unwrap();
            let status = canvas.row_text(layout.rects.modeline.y);
            assert!(status.contains("chosen.org"), "{status}");
            assert!(status.contains(entries.modeline_details()), "{status}");
            assert!(status.contains(&entries.metadata_details), "{status}");
            assert!(!entries.metadata_details.is_empty());
            let cursor = canvas.style_of(&crate::faces::MINIBUFFER_CURSOR);
            for row in 0..30 {
                assert!(!canvas.row_text(row).contains("Search:"));
                assert!(!canvas.row(row).iter().any(|cell| cell.bg == cursor.bg));
            }
            let active = canvas.style_of(&crate::faces::MODELINE_BAR);
            assert_eq!(canvas.row(layout.rects.modeline.y)[width - 1].bg, active.bg);
        }
        let mut draw = || {
            canvas.begin_frame(width, 30);
            assert!(entries.minibuffer_prompt().is_some());
            entries.draw(&mut canvas, layout).unwrap();
            entries.poll();
        };
        draw();
        let (_, allocations) = count_allocations(|| {
            for _ in 0..20 {
                draw();
            }
        });
        assert_eq!(
            allocations, 0,
            "warm entry modeline, borrowed input and metadata polling"
        );
    }
}

#[test]
fn entry_navigation_uses_whole_body_and_preview_trees_export_no_input() {
    let mut entries = window();
    let mut layout = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        1,
    );
    for height in 0..8 {
        layout.rects.body = Rect {
            x: 4,
            y: 3,
            width: 54,
            height,
        };
        let expected =
            ResponsivePolicy::entry_preview(layout.rects.body, entries.preview_placement);
        assert_eq!(entries.allocations(layout).entries, expected.entries);
        assert_eq!(entries.allocations(layout).preview, expected.preview);
    }
    entries.presentation = EntryPresentation::Preview;
    assert_eq!(entries.allocations(layout).entries, layout.rects.body);
    assert!(entries.minibuffer_prompt().is_none());
    assert!(entries.metadata_job.is_none());
}

#[test]
fn same_selection_refresh_replaces_metadata_and_cancels_previous_worker() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = FileFixture::new();
    let path = fixture.join("chosen.org");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let mut entries = fixture.settled_entries(54);
    assert!(entries.metadata_details.starts_with("0640 "));
    let displayed = entries.metadata_details.clone();
    queue_metadata(&mut entries, "STALE");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    entries.refresh(EntryPolicy::default());
    assert!(entries.metadata_job.is_none());
    assert_eq!(entries.metadata_details, displayed);
    settle(&mut entries);
    assert_eq!(entries.selected_target().unwrap().0, path);
    assert!(entries.metadata_details.starts_with("0600 "));
    assert!(!entries.metadata_details.contains("STALE"));
}

#[test]
fn selection_metadata_stays_visible_until_replaced() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("second.org"), "* Second\n").unwrap();
    for width in [100, 54] {
        let mut entries = fixture.entries();
        entries.previewing = false;
        entries.fit(FrameLayout::single(
            ScreenSize { width, height: 30 },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        let displayed = entries.metadata_details.clone();
        let displayed_label = entries.modeline_path().to_owned();
        assert!(!displayed.is_empty());
        queue_metadata(&mut entries, "STALE");
        let second = entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row].target.as_ref().unwrap().0
                    == fixture.join("second.org")
            })
            .unwrap();
        entries.select_index(second);
        assert_eq!(
            entries.modeline_path(),
            displayed_label,
            "the preceding label and metadata stay together until replacement"
        );
        assert_eq!(entries.metadata_details, displayed);
        assert_eq!(
            entries.metadata_path.as_deref(),
            Some(fixture.join("second.org").as_path())
        );
        assert!(entries.metadata_job.is_some());

        // A stale result cannot replace either half of the displayed pair.
        let (stale, sender) = WorkerJob::expired_for_test();
        sender
            .send(Ok(SelectionChrome {
                label: "STALE LABEL".into(),
                details: "STALE DETAILS".into(),
            }))
            .unwrap();
        entries.metadata_job = Some(stale);
        entries.metadata_revision = entries.revision.wrapping_sub(1);
        entries.dirty |= ENTRY_METADATA;
        entries.poll();
        assert_eq!(entries.modeline_path(), displayed_label);
        assert_eq!(entries.metadata_details, displayed);
        entries.metadata_path = None;
        entries.select_metadata();
        entries.metadata_job.as_mut().unwrap().wait_ready();
        entries.poll();
        assert_eq!(
            entries.modeline_path(),
            display_path(&fixture.join("second.org"))
        );
        assert_ne!(entries.metadata_details, "STALE DETAILS");

        // Metadata-free providers replace both halves together too.
        Arc::get_mut(&mut entries.buffer).unwrap().source = &SOURCE;
        entries.metadata_revision = entries.revision.wrapping_add(1);
        entries.select_metadata();
        entries.metadata_job.as_mut().unwrap().wait_ready();
        entries.poll();
        assert!(entries.metadata_details.is_empty());
    }
}

#[test]
fn directory_selection_move_allocation_bound() {
    let fixture = FileFixture::new();
    fs::write(fixture.join("second.org"), "second").unwrap();
    let mut entries = fixture.settled_entries(54);
    let first = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join("chosen.org")
        })
        .unwrap();
    let second = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join("second.org")
        })
        .unwrap();
    let pool = lane(Lane::Normal);
    let starts = pool.observe_starts_for_test();
    let initial_starts = starts.load(Ordering::Relaxed);
    let mut allocations = 0;
    let mut max_move_allocations = 0;
    for step in 0..100 {
        // Publication can precede the worker returning to the idle pool.
        wait_idle(pool, 1);
        entries.selected = if step % 2 == 0 { second } else { first };
        let (_, move_allocations) = count_allocations(|| entries.select_metadata());
        allocations += move_allocations;
        max_move_allocations = max_move_allocations.max(move_allocations);
        entries.metadata_job.as_mut().unwrap().wait_ready();
        entries.poll();
    }
    let new_threads = starts.load(Ordering::Relaxed) - initial_starts;
    assert!(
        allocations <= 1000,
        "100 directory selection moves allocated {allocations}; maximum per move \
         {max_move_allocations}; normal-lane threads started during loop {new_threads}"
    );
}

#[test]
fn review_failed_replacement_publishes_current_label_and_unavailable() {
    let fixture = FileFixture::new();
    fs::write(fixture.join("second.org"), "second").unwrap();
    let mut entries = fixture.settled_entries(54);
    let second = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join("second.org")
        })
        .unwrap();
    entries.select_index(second);
    let (job, sender) = WorkerJob::expired_for_test();
    sender.send(Err("deadline".into())).unwrap();
    entries.metadata_job = Some(job);
    entries.dirty |= ENTRY_METADATA;
    entries.poll();
    assert_eq!(entries.metadata_details, "metadata unavailable");
    assert_eq!(
        entries.modeline_path(),
        pere_text::sanitize_label_owned(crate::paths::display_home_path(
            &fixture.join("second.org")
        ))
    );
}

#[test]
fn review_modeline_path_and_icon_follow_published_label() {
    let fixture = FileFixture::new();
    fs::create_dir(fixture.join("second-dir")).unwrap();
    let mut entries = fixture.settled_entries(54);
    let previous = entries.modeline_resource_path().unwrap().to_owned();
    let icon = entries.modeline_icon().glyph;
    let second = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join("second-dir")
        })
        .unwrap();
    entries.select_index(second);
    assert_eq!(entries.modeline_resource_path(), Some(previous.as_path()));
    assert_eq!(entries.modeline_icon().glyph, icon);
    entries.metadata_job.as_mut().unwrap().wait_ready();
    entries.poll();
    assert_eq!(
        entries.modeline_resource_path(),
        Some(fixture.join("second-dir").as_path())
    );
    assert_ne!(entries.modeline_icon().glyph, icon);
}

#[test]
fn review_selection_move_during_successful_refresh_publishes() {
    let fixture = FileFixture::new();
    fs::write(fixture.join("second.org"), "second").unwrap();
    let mut entries = fixture.settled_entries(54);
    entries.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    entries.refresh(EntryPolicy::default());
    let (job, sender) = WorkerJob::expired_for_test();
    entries.refresh = Some(job);
    let second = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.join("second.org")
        })
        .unwrap();
    entries.select_index(second);
    sender.send(Ok(entries.snapshot.clone())).unwrap();
    entries.poll();
    assert!(
        entries.metadata_job.is_some()
            || entries.modeline_path() == display_path(&fixture.join("second.org")),
        "refresh must resume or publish the moved selection"
    );
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        fixture.join("second.org")
    );
    assert_eq!(
        entries.modeline_path(),
        display_path(&fixture.join("second.org"))
    );
}

#[test]
fn review_first_projection_publishes_selected_label() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.previewing = false;
    let snapshot = entries.snapshot.clone();
    let mut job = WorkerJob::spawn("first-projection-test", move |permit| {
        let projection =
            snapshot.prepare("", 30, None, Some(&crate::test_fixtures::CATALOG), permit)?;
        Prepared::new(0, projection).prepare_chrome(&snapshot, permit)
    });
    job.wait_ready();
    entries.install_projection(job.poll().unwrap().unwrap());
    let selected = &entries.selected_target().unwrap().0;
    assert_ne!(selected, entries.root());
    assert_eq!(entries.modeline_path(), display_path(selected));
}

#[test]
fn failed_refresh_clears_retained_selection_metadata() {
    let fixture = FileFixture::new();
    let mut entries = fixture.settled_entries(54);
    let displayed = entries.metadata_details.clone();
    assert!(!displayed.is_empty());
    entries.refresh(EntryPolicy::default());
    assert_eq!(entries.metadata_details, displayed);
    fail_refresh(&mut entries, "missing directory");
    entries.poll();
    assert!(entries.metadata_details.is_empty());
    assert!(entries.metadata_job.is_none());
    assert!(entries.selected_target().is_none());
    assert!(entries.selection_label.is_empty());
}

#[test]
fn opted_in_refresh_failure_retains_live_query_and_recovers() {
    let mut entries = window();
    entries.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    entries.previewing = false;
    entries.refresh(EntryPolicy::default());
    let (refresh, sender) = WorkerJob::expired_for_test();
    entries.refresh = Some(refresh);
    entries.query = "beta".to_owned();
    entries.input_cursor = 2;
    entries.schedule();
    sender.send(Err("source failed".to_owned())).unwrap();
    settle(&mut entries);
    assert_eq!(entries.query, "beta");
    assert_eq!(entries.input_cursor, 2);
    assert_eq!(
        entries.selected_target().unwrap().0,
        entries.root().join("beta")
    );
    assert_eq!(entries.notice_error(), Some("source failed"));
    entries.query = "alpha".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.notice_error(), Some("source failed"));
    entries.refresh(EntryPolicy::default());
    settle(&mut entries);
    assert_eq!(entries.notice_error(), None);
    assert_eq!(
        entries.selected_target().unwrap().0,
        entries.root().join("alpha")
    );
}

#[test]
fn superseded_refresh_failure_cannot_replace_newer_feedback_or_choices() {
    let mut first = window();
    first.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    let mut second = first.attached();
    second.size = first.size;
    first.refresh(EntryPolicy::default());
    let (old, sender) = WorkerJob::expired_for_test();
    first.refresh = Some(old);
    second.refresh(EntryPolicy {
        hidden: true,
        no_ignore: false,
    });
    sender.send(Err("stale error".to_owned())).unwrap();
    settle(&mut first);
    settle(&mut second);
    first.dirty |= ENTRY_DELIVERY;
    first.poll();
    settle(&mut first);
    assert_eq!(first.notice_error(), None);
    assert!(
        first
            .projection
            .rows
            .iter()
            .any(|row| row.text.contains(".hidden"))
    );
}

#[test]
fn opted_in_failed_refresh_keeps_selection_metadata() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    entries.previewing = false;
    entries.fit(FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        1,
    ));
    settle(&mut entries);
    let selected = entries.selected_target().cloned();
    let metadata = entries.metadata_details.clone();
    assert!(!metadata.is_empty());
    entries.refresh(EntryPolicy::default());
    fail_refresh(&mut entries, "missing directory");
    settle(&mut entries);
    assert_eq!(entries.selected_target(), selected.as_ref());
    assert_eq!(entries.metadata_details, metadata);
    let layout = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        1,
    );
    let mut canvas = Canvas::new(54, 30);
    entries.draw(&mut canvas, layout).unwrap();
    let (_, allocations) = count_allocations(|| {
        for _ in 0..20 {
            canvas.begin_frame(54, 30);
            entries.draw(&mut canvas, layout).unwrap();
            assert_eq!(
                entries.minibuffer_notice().unwrap().text,
                "missing directory"
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn opted_in_initial_seed_failure_has_no_retained_choices() {
    let mut entries = EntryWindow::new(
        &SOURCE,
        Arc::new(Snapshot {
            root: "/initial-seed".into(),
            hidden: false,
        }),
        EntryPolicy::default(),
    );
    entries.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    entries.mark_initial_snapshot_as_seed();
    entries.refresh(EntryPolicy::default());
    fail_refresh(&mut entries, "initial failure");
    settle(&mut entries);
    assert!(entries.selected_target().is_none());
    assert_eq!(entries.notice_error(), Some("initial failure"));
}

#[test]
fn source_feedback_reaches_attached_windows_and_clears_on_recovery() {
    let mut first = window();
    first.set_refresh_failure_policy(RefreshFailurePolicy::RetainInstalled);
    let mut peer = first.attached();
    peer.size = first.size;
    peer.schedule();
    settle(&mut peer);
    first.refresh(EntryPolicy::default());
    fail_refresh(&mut first, "source failed");
    settle(&mut first);
    peer.dirty |= ENTRY_DELIVERY;
    peer.poll();
    assert_eq!(peer.notice_error(), Some("source failed"));
    peer.query = "beta".to_owned();
    peer.schedule();
    settle(&mut peer);
    assert_eq!(peer.notice_error(), Some("source failed"));
    first.refresh(EntryPolicy::default());
    settle(&mut first);
    peer.dirty |= ENTRY_DELIVERY;
    peer.poll();
    settle(&mut peer);
    assert_eq!(peer.notice_error(), None);
    assert_eq!(peer.query, "beta");
}

#[test]
fn selected_metadata_clears_without_selection_and_rejects_stale_revision() {
    let fixture = FileFixture::new();
    let mut entries = fixture.settled_entries(54);
    assert!(!entries.metadata_details.is_empty());
    queue_metadata(&mut entries, "STALE");
    entries.buffer.current.lock().unwrap().revision += 1;
    entries
        .buffer
        .generation
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    entries.dirty |= ENTRY_DELIVERY;
    entries.poll();
    assert!(!entries.metadata_details.contains("STALE"));
    entries.clear_query_results();
    assert!(entries.metadata_details.is_empty());
    assert!(entries.selection_label.is_empty());
    assert!(entries.metadata_job.is_none());
}

#[test]
fn prepared_root_path_retains_target_search_spans_and_warm_drawing() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_view::tests::prepared_root_path_retains_target_search_spans_and_warm_drawing",
    ) {
        return;
    }
    let fixture = FileFixture::named("项目-root-path");
    let mut entries = fixture.entries();
    entries.root_path = crate::paths::DirectoryPathLabel::new(&fixture, fixture.parent());
    entries.previewing = false;
    entries.query = "项目".to_owned();
    entries.fit(FrameLayout::single(
        ScreenSize {
            width: 100,
            height: 30,
        },
        PanelRequest::default(),
        1,
    ));
    settle(&mut entries);
    let mut projection = entries
        .snapshot
        .prepare(
            "",
            30,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let indent = crate::mode::listing_icon(&fixture, true)
        .glyph
        .chars()
        .count()
        + 1;
    let basename = fixture.file_name().unwrap().to_string_lossy();
    let start = indent + basename.find("项目").unwrap();
    projection.rows[0].highlights = vec![(start, start + 2)];
    let feedback = Arc::new(SourceFeedback::Notice("Limited choices"));
    entries.buffer.current.lock().unwrap().source_feedback = Some(feedback.clone());
    entries.source_feedback = Some(feedback);
    entries.install_projection(Prepared::new(entries.revision, projection));
    let row = &entries.projection.rows[0];
    let plain = pere_text::strip_ansi(&row.text);
    let label = crate::paths::DirectoryPathLabel::new(&fixture, fixture.parent());
    assert!(plain.contains(&format!("{}/", label.text)));
    assert_eq!(row.target.as_ref().unwrap().0, fixture.path);
    for &(start, end) in &row.highlights {
        let matched: String = plain.chars().skip(start).take(end - start).collect();
        assert_eq!(matched, "项目");
    }
    for width in [54, 100] {
        let mut canvas = Canvas::new(width, 30);
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        settle(&mut entries);
        entries.draw(&mut canvas, layout).unwrap();
        let (_, count) = count_allocations(|| {
            for _ in 0..20 {
                canvas.begin_frame(width, 30);
                entries.draw(&mut canvas, layout).unwrap();
                assert!(
                    entries
                        .minibuffer_notice()
                        .unwrap()
                        .text
                        .contains("Limited choices")
                );
            }
        });
        assert_eq!(count, 0, "prepared directory path drawing allocated");
    }
}

#[test]
fn preview_targets_follow_painted_cells_and_scroll_clears_hover() {
    let mut entries = window();
    entries.presentation = EntryPresentation::Preview;
    let layout = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 5,
        },
        PanelRequest::default(),
        1,
    );
    entries.fit(layout);
    settle(&mut entries);
    entries.projection.rows[1].text = format!("{}界", "a".repeat(53));
    let rect = entries.allocations(layout).entries;
    let mut canvas = Canvas::new(54, 5);
    entries.draw_inner(&mut canvas, layout).unwrap();
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 52, layout)
            .is_none(),
        "drawing alone does not commit row extents"
    );
    entry_pointer::commit_window(&mut entries, Some(1));
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 52, layout)
            .is_some()
    );
    // The clipped wide glyph's cell carries the row's `…`, which hides the
    // rest of the name and is not a target.
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 53, layout)
            .is_none()
    );
    entries.projection.rows[1].text = "b".repeat(54);
    entries.draw_inner(&mut canvas, layout).unwrap();
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 53, layout)
            .is_none(),
        "an unwritten frame cannot extend accepted hits"
    );
    entry_pointer::commit_window(&mut entries, None);
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 52, layout)
            .is_none()
    );
    entries.draw_inner(&mut canvas, layout).unwrap();
    entry_pointer::commit_window(&mut entries, Some(2));
    assert!(
        entries
            .preview_row_target(rect.y + 1, rect.x + 53, layout)
            .is_some()
    );
    assert!(entries.preview_row_hover(rect.y + 1, rect.x + 1, layout));
    assert!(entries.preview_hover_row.is_some());
    for _ in 0..2 {
        entries.draw_inner(&mut canvas, layout).unwrap();
        entry_pointer::commit_window(&mut entries, Some(3));
    }
    let (_, allocations) = count_allocations(|| {
        for _ in 0..20 {
            canvas.begin_frame(54, 5);
            entries.draw_inner(&mut canvas, layout).unwrap();
            entry_pointer::commit_window(&mut entries, Some(3));
        }
    });
    assert_eq!(allocations, 0, "warm committed extents reuse their buffers");
    let top = entries.tree.top;
    entries.scroll_preview(1);
    assert!(entries.tree.top > top);
    assert!(entries.preview_hover_row.is_none());
}

#[test]
fn prepared_tree_draw_has_zero_warm_allocations() {
    let mut window = window();
    window.query = "alpha".to_owned();
    window.schedule();
    settle(&mut window);
    for width in [54, 100] {
        let mut canvas = Canvas::default();
        let mut draw = || {
            canvas.begin_frame(width, 20);
            window.tree.draw_with_selection(
                &window.projection,
                &mut canvas,
                TreeViewport {
                    body_start: 0,
                    height: 20,
                    width,
                },
                None,
                TreeDrawing {
                    focused: true,
                    active: true,
                    selection: TreeSelection::Marker,
                },
            );
        };
        draw();
        let (_, count) = count_allocations(|| {
            for _ in 0..20 {
                draw();
            }
        });
        assert_eq!(count, 0);
    }
}

#[test]
fn filesystem_adapter_classifies_symlinks_and_refuses_special_files() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("pere-entry-kinds-{}", std::process::id()));
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::fs::write(root.join("file.rs"), "text").unwrap();
    symlink(root.join("empty"), root.join("directory-link")).unwrap();
    symlink(root.join("file.rs"), root.join("file-link")).unwrap();
    symlink(root.join("missing"), root.join("broken-link")).unwrap();
    let fifo = root.join("pipe");
    crate::test_fixtures::test_fifo(&fifo, 0o600);
    let permit = WorkerPermit::for_test();
    let facts = crate::directory::Facts::scan(
        &root,
        crate::directory::Policy::default(),
        crate::directory::Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let projection = EntrySnapshot::prepare(
        &facts,
        "",
        40,
        None,
        Some(&crate::test_fixtures::CATALOG),
        &permit,
    )
    .unwrap();
    let target = |name: &str| {
        projection
            .rows
            .iter()
            .find(|row| {
                // A link row reads `name -> target`; match the name.
                pere_text::strip_ansi(&row.text)
                    .split(" -> ")
                    .next()
                    .unwrap()
                    .trim_end_matches('/')
                    .ends_with(name)
            })
            .unwrap()
            .target
            .clone()
    };
    assert_eq!(
        target("directory-link"),
        Some((root.join("directory-link"), true))
    );
    assert_eq!(target("file-link"), Some((root.join("file-link"), false)));
    assert_eq!(
        target("broken-link"),
        Some((root.join("broken-link"), false))
    );
    assert_eq!(target("pipe"), None);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retirement_enqueue_racing_idle_transition_starts_another_drain() {
    struct Probe(std::sync::mpsc::Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(WorkerPermit::current().is_some()).unwrap();
        }
    }
    let batch = Arc::new(RetirementBatch::default());
    let (at_idle, idle) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    *batch.before_idle.lock().unwrap() = Some(Box::new(move || {
        at_idle.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(3)).unwrap();
    }));
    let (send, received) = std::sync::mpsc::channel();
    batch.enqueue(Probe(send.clone()));
    assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
    idle.recv_timeout(Duration::from_secs(3)).unwrap();
    let (contended, observed) = std::sync::mpsc::channel();
    let other = Arc::clone(&batch);
    let thread = std::thread::spawn(move || {
        TEST_RETIREMENT_CONTENTION.set(Some(contended));
        other.enqueue(Probe(send));
    });
    observed.recv_timeout(Duration::from_secs(3)).unwrap();
    release.send(()).unwrap();
    thread.join().unwrap();
    assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
}

#[test]
fn rejected_retirement_submission_clears_running_and_drops_on_caller() {
    struct Probe(std::sync::mpsc::Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(WorkerPermit::current().is_some()).unwrap();
        }
    }
    let batch = Arc::new(RetirementBatch::default());
    let (send, received) = std::sync::mpsc::channel();
    WorkerJob::<()>::fail_next_start_for_test();
    batch.enqueue(Probe(send.clone()));
    assert!(!received.recv_timeout(Duration::from_secs(3)).unwrap());
    batch.enqueue(Probe(send));
    assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
}

#[test]
fn panicking_retirement_drain_clears_running_and_frees_later_values() {
    struct Probe(std::sync::mpsc::Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(WorkerPermit::current().is_some()).unwrap();
        }
    }
    struct PanicOnDrop(std::sync::mpsc::Sender<()>);
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            self.0.send(()).unwrap();
            panic!("scripted retirement drop failure");
        }
    }
    let batch = Arc::new(RetirementBatch::default());
    let (dropping, panicked) = std::sync::mpsc::channel();
    batch.enqueue(PanicOnDrop(dropping));
    panicked.recv_timeout(Duration::from_secs(3)).unwrap();
    // Whether this lands before or after the unwinding drain abandons the
    // queue, it is freed on a worker; a drain stuck `running` never frees it.
    let (send, received) = std::sync::mpsc::channel();
    batch.enqueue(Probe(send));
    assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
}

#[test]
fn presented_retirement_outlives_the_open_deadline_and_frees_its_payload() {
    struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);
    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }
    let (dropped, freed) = std::sync::mpsc::channel();
    let (entered, started) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let mut retirement = Retirement::<Vec<Probe>>::default();
    retirement.pending().push(Probe(dropped));
    retirement.gate = Some(Box::new(move || {
        assert_eq!(WorkerPermit::current().unwrap().deadline(), None);
        entered.send(()).unwrap();
        held.recv_timeout(Duration::from_secs(3)).unwrap();
    }));
    assert!(retirement.jobs.is_empty(), "the frame has not presented");
    assert!(freed.try_recv().is_err());
    retirement.after_present();
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    // Exercise the UI timeout poll after the old 15 s deadline and grace,
    // without making the suite spend real time waiting for a slow drop.
    let later = Instant::now() + crate::worker::OPEN_DEADLINE + Duration::from_secs(60);
    assert!(retirement.jobs[0].poll_at_for_test(later).is_none());
    assert!(freed.try_recv().is_err());
    release.send(()).unwrap();
    let thread = freed.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_ne!(thread, std::thread::current().id());
    retirement.jobs[0].wait_result().unwrap();
}

#[test]
fn cancelling_a_ready_bulk_projection_retires_the_entire_payload_on_worker() {
    struct Probe(std::sync::mpsc::Sender<(std::thread::ThreadId, bool)>);
    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.0.send((
                std::thread::current().id(),
                WorkerPermit::current().is_some(),
            ));
        }
    }
    let projection = Snapshot {
        root: PathBuf::from("/queued-projection"),
        hidden: false,
    }
    .prepare(
        "",
        20,
        None,
        Some(&crate::test_fixtures::CATALOG),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let prepared = Prepared::new(7, projection);
    assert!(!prepared.projection.rows.is_empty());
    assert!(!prepared.selectable.is_empty());
    assert!(!prepared.matches.is_empty());
    let (send, received) = std::sync::mpsc::channel();
    let (job, queued) = WorkerJob::expired_for_test();
    assert!(
        queued
            .send(Ok(Retired::new((prepared, Probe(send)))))
            .is_ok()
    );
    // The ready result remains unread when cancellation drops its receiver.
    drop(job);
    let (thread, worker_owned) = received.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_ne!(thread, std::thread::current().id());
    assert!(worker_owned, "all bundled fields retire under WorkerPermit");
}

#[test]
fn final_snapshot_owner_is_released_on_worker() {
    struct Probe {
        source: Snapshot,
        dropped: std::sync::mpsc::Sender<std::thread::ThreadId>,
    }
    impl EntrySnapshot for Probe {
        fn root(&self) -> &Path {
            self.source.root()
        }
        fn prepare(
            &self,
            query: &str,
            budget: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.source.prepare(
                query,
                budget,
                selected,
                Some(&crate::test_fixtures::CATALOG),
                permit,
            )
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.dropped.send(std::thread::current().id());
        }
    }
    let (send, recv) = std::sync::mpsc::channel();
    let (queued_send, queued_recv) = std::sync::mpsc::channel();
    let (job, sender) = WorkerJob::expired_for_test();
    sender
        .send(Ok(OwnedSnapshot::new(Arc::new(Probe {
            source: Snapshot {
                root: PathBuf::from("/queued-drop-fixture"),
                hidden: false,
            },
            dropped: queued_send,
        }))))
        .unwrap();
    let mut window = EntryWindow::new(
        &SOURCE,
        Arc::new(Probe {
            source: Snapshot {
                root: PathBuf::from("/drop-fixture"),
                hidden: false,
            },
            dropped: send,
        }),
        EntryPolicy::default(),
    );
    window.buffer.current.lock().unwrap().discovery = Some(job);
    window.dirty |= ENTRY_DISCOVERY;
    let ui_thread = std::thread::current().id();
    drop(window);
    assert_ne!(
        queued_recv.recv_timeout(Duration::from_secs(3)).unwrap(),
        ui_thread
    );
    assert_ne!(
        recv.recv_timeout(Duration::from_secs(3)).unwrap(),
        ui_thread
    );
}

fn warmed_project(
    fixture: &FileFixture,
    size: ScreenSize,
) -> (speculative::Prepared, OwnedSnapshot) {
    let path = fixture.join("chosen.org");
    let nav = Navigation::new(
        App::new("* Origin\n", &path, size.width, size.height),
        None,
        false,
        path.clone(),
    );
    let key = nav.entry_prefetch_key(size).unwrap();
    let mut cache = speculative::SpeculativeOpen::new(true);
    let (send, receive) = std::sync::mpsc::channel();
    cache.prepare(key, move |permit| {
        let mut pair = prepare_speculative_project(
            Arc::new(super::super::keymap::registry::Registry::default()),
            &path,
            None,
            size,
            permit,
        )?
        .expect("small fixture is eligible");
        let snapshot = pair.1.entry_window().unwrap().snapshot.clone();
        send.send(snapshot).unwrap();
        Ok(Some(pair))
    });
    cache.wait_ready_for_test();
    let snapshot = receive.recv_timeout(Duration::from_secs(3)).unwrap();
    (cache.take_ready(key).unwrap(), snapshot)
}

#[test]
fn speculative_open_reuses_only_after_fresh_facts_and_observes_ignore_edits() {
    for change in ["unchanged", "ignore", "exclude", "added", "removed", "kind"] {
        let fixture = FileFixture::new();
        std::fs::write(fixture.join(".ignore"), "").unwrap();
        if change == "exclude" {
            std::fs::create_dir_all(fixture.join(".git/info")).unwrap();
            std::fs::write(fixture.join(".git/info/exclude"), "").unwrap();
        }
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let (warmed, previous) = warmed_project(&fixture, size);
        let root_modified = std::fs::metadata(&fixture).unwrap().modified().unwrap();
        match change {
            "ignore" => {
                std::fs::write(fixture.join(".ignore"), "chosen.org\n").unwrap();
                assert_eq!(
                    std::fs::metadata(&fixture).unwrap().modified().unwrap(),
                    root_modified,
                    "root timestamps do not witness ignore-file content edits"
                );
            }
            "exclude" => std::fs::write(fixture.join(".git/info/exclude"), "chosen.org\n").unwrap(),
            "added" => std::fs::write(fixture.join("added.org"), "* Added\n").unwrap(),
            "removed" => std::fs::remove_file(fixture.join("chosen.org")).unwrap(),
            "kind" => {
                std::fs::remove_file(fixture.join("chosen.org")).unwrap();
                std::fs::create_dir(fixture.join("chosen.org")).unwrap();
            }
            _ => {}
        }
        let path = fixture.join("chosen.org");
        let host = WindowRef {
            frame: FrameId(3),
            window: WindowId::new(2, 4),
        };
        let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
            prepare_project_provider(
                Arc::new(super::super::keymap::registry::Registry::default()),
                &crate::mode::DIRECTORY_MODE,
                &path,
                None,
                None,
                size,
                Some(warmed),
                host,
                permit,
            )
        });
        job.wait_ready();
        let (_, mut buffer) = job.poll().unwrap().unwrap();
        let layout = buffer.frame_layout();
        assert_eq!((layout.frame, layout.window), (host.frame, host.window));
        let entries = buffer.entry_window().unwrap();
        assert_eq!(
            Arc::ptr_eq(&previous, &entries.snapshot),
            change == "unchanged",
            "only identical fresh facts may reuse prepared rows: {change}"
        );
        let chosen = entries.projection.rows.iter().find_map(|row| {
            row.target
                .as_ref()
                .filter(|(path, _)| path.ends_with("chosen.org"))
        });
        assert_eq!(
            chosen.is_some(),
            !matches!(change, "ignore" | "exclude" | "removed")
        );
        if change == "kind" {
            assert!(chosen.unwrap().1);
        }
        if change == "added" {
            assert!(entries.projection.rows.iter().any(|row| {
                row.target
                    .as_ref()
                    .is_some_and(|(path, _)| path.ends_with("added.org"))
            }));
        }
        assert_eq!(entries.selected_target().unwrap().0, fixture.path);
        assert!(entries.preview_target().is_none());
    }
}

#[test]
fn speculative_partial_prefix_adopts_fresh_discovery_owner() {
    let fixture = FileFixture::new();
    for index in 0..40 {
        let directory = fixture.join(format!("child-{index:02}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("member.org"), "* Member\n").unwrap();
    }
    let size = ScreenSize {
        width: 100,
        height: 30,
    };
    let (warmed, previous) = warmed_project(&fixture, size);
    assert!(!previous.discovery_complete());
    let path = fixture.join("chosen.org");
    let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
        prepare_project_provider(
            Arc::new(super::super::keymap::registry::Registry::default()),
            &crate::mode::DIRECTORY_MODE,
            &path,
            None,
            None,
            size,
            Some(warmed),
            WindowRef::PRIMARY,
            permit,
        )
    });
    job.wait_ready();
    let (_, mut buffer) = job.poll().unwrap().unwrap();
    let entries = buffer.entry_window().unwrap();
    assert!(Arc::ptr_eq(&previous, &entries.snapshot));
    assert!(entries.buffer.current.lock().unwrap().discovery.is_some());
    let due = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        buffer.poll_geometry(Duration::ZERO);
        buffer.poll_background(Duration::ZERO);
        let entries = buffer.entry_window().unwrap();
        if entries.snapshot.discovery_complete()
            && entries.query_job.is_none()
            && entries.job.is_none()
        {
            break;
        }
        assert!(std::time::Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(buffer.entry_window().unwrap().projection.matched, 81);
}

#[test]
fn speculative_preparation_declines_unproved_symlink_targets() {
    let fixture = FileFixture::new();
    std::os::unix::fs::symlink("chosen.org", fixture.join("alias.org")).unwrap();
    let path = fixture.join("chosen.org");
    let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
        Ok(prepare_speculative_project(
            Arc::new(super::super::keymap::registry::Registry::default()),
            &path,
            None,
            ScreenSize {
                width: 100,
                height: 30,
            },
            permit,
        )?
        .is_none())
    });
    job.wait_ready();
    assert!(job.poll().unwrap().unwrap());
}

/// Install a finished metadata worker holding `details` as the pending job.
fn queue_metadata(entries: &mut EntryWindow, details: &str) {
    let (job, sender) = WorkerJob::expired_for_test();
    sender
        .send(Ok(SelectionChrome {
            label: entries
                .metadata_path
                .as_ref()
                .map_or_else(String::new, |path| display_path(path)),
            details: details.to_owned(),
        }))
        .unwrap();
    entries.metadata_job = Some(job);
    entries.dirty |= ENTRY_METADATA;
}

/// Make the pending refresh of `entries` fail with `message`.
fn fail_refresh(entries: &mut EntryWindow, message: &str) {
    let (refresh, sender) = WorkerJob::expired_for_test();
    sender.send(Err(message.to_owned())).unwrap();
    entries.refresh = Some(refresh);
}

const CHOSEN: &[u8] = b"* Chosen\nPreview body\n";

/// A directory holding `chosen.org`, removed on drop also when the test
/// panics; it derefs to the fixture path. `_guard` is held only for its `Drop`.
struct FileFixture {
    path: PathBuf,
    _guard: FixtureDir,
}
impl FileFixture {
    fn new() -> Self {
        let dir = FixtureDir::new(&[("chosen.org", CHOSEN)]);
        Self {
            path: dir.path().to_owned(),
            _guard: dir,
        }
    }
    /// The fixture lives in a directory called `name` (any Unicode).
    fn named(name: &str) -> Self {
        let dir = FixtureDir::new(&[(&format!("{name}/chosen.org"), CHOSEN)]);
        Self {
            path: dir.path().join(name),
            _guard: dir,
        }
    }
    /// The directory's entries, fitted `width` wide, not previewing, with
    /// first projection and metadata settled.
    fn settled_entries(&self, width: usize) -> EntryWindow {
        let mut entries = self.entries();
        entries.previewing = false;
        entries.fit(FrameLayout::single(
            ScreenSize { width, height: 30 },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        entries
    }
    fn entries(&self) -> EntryWindow {
        let facts = crate::directory::Facts::scan(
            &self.path,
            crate::directory::Policy::default(),
            crate::directory::Limits::default(),
            &WorkerPermit::for_test(),
            highlight_excerpt,
        )
        .unwrap();
        EntryWindow::new(&DIRECTORY_SOURCE, Arc::new(facts), EntryPolicy::default())
    }
    fn target(&self) -> Target {
        Target {
            key: (self.path.join("chosen.org"), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        }
    }
}
impl std::ops::Deref for FileFixture {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.path
    }
}
impl AsRef<Path> for FileFixture {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

#[test]
fn directory_modeline_follows_selected_row_icon() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("ordinary.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(fixture.join("chain/nested")).unwrap();
    std::fs::write(fixture.join("chain/nested/final.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(fixture.join("directory")).unwrap();
    let mut entries = fixture.entries();
    entries.previewing = false;
    for width in [54, 100] {
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        entries.schedule();
        settle(&mut entries);
        for (name, directory) in [
            ("ordinary.rs", false),
            ("chain/nested/final.rs", false),
            ("directory", true),
        ] {
            let target = fixture.join(name);
            let index = entries
                .selectable
                .iter()
                .position(|row| {
                    entries.projection.rows[*row].target.as_ref()
                        == Some(&(target.clone(), directory))
                })
                .unwrap_or_else(|| panic!("missing {name}"));
            entries.select_index(index);
            settle(&mut entries);
            let mut canvas = Canvas::new(width, 30);
            entries.draw_inner(&mut canvas, layout).unwrap();
            let modeline = canvas.row_text(layout.rects.modeline.y);
            let glyph = crate::mode::listing_icon(&target, directory).glyph;
            assert!(modeline.starts_with(glyph), "{name}: {modeline}");
        }
    }
}

#[test]
fn compacted_file_row_supplies_its_icon_to_the_modeline() {
    let fixture = FileFixture::new();
    for index in 0..30 {
        let directory = fixture.join(format!("chain{index:02}"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("final.rs"), "fn main() {}\n").unwrap();
    }
    let mut entries = fixture.entries();
    entries.previewing = false;
    let layout = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 8,
        },
        PanelRequest::default(),
        1,
    );
    entries.fit(layout);
    entries.query = "final".to_owned();
    entries.schedule();
    settle(&mut entries);
    let index = entries
        .selectable
        .iter()
        .position(|row| {
            pere_text::strip_ansi(&entries.projection.rows[*row].text).contains("/final.rs")
        })
        .expect("a compacted file row");
    entries.select_index(index);
    let target = entries.selected_target().unwrap();
    assert!(!target.1);
    let glyph = crate::mode::listing_icon(&target.0, false).glyph;
    let mut canvas = Canvas::new(54, 8);
    entries.draw_inner(&mut canvas, layout).unwrap();
    assert!(canvas.row_text(layout.rects.modeline.y).starts_with(glyph));
}

#[test]
fn directory_seed_is_unprepared_and_uses_the_complete_buffer_key() {
    let fixture = FileFixture::new();
    let source = &DIRECTORY_SOURCE;
    let (seed_key, seed_buffer) = prepare_seed_provider(
        source,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions::default(),
        ScreenSize {
            width: 54,
            height: 30,
        },
    )
    .unwrap()
    .unwrap();
    let Buffer::Document(seed_document) = seed_buffer else {
        panic!("directory seed is a document provider")
    };
    let seed = seed_document.app.entries.as_ref().unwrap();
    assert!(seed.opening_pending());
    assert!(seed.unprepared);
    assert!(seed.projection.rows.is_empty());
    assert!(seed.query_facts.is_none());
    assert!(seed.query_job.is_none());
    assert!(seed.job.is_none());
    assert!(seed.refresh.is_none());
    assert!(seed.metadata_job.is_none());
    assert!(!seed.preview.waiting());

    let (full_key, _full_buffer) = prepare_entry_provider(
        source,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions::default(),
        ScreenSize {
            width: 54,
            height: 30,
        },
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(seed_key, full_key);
}

#[test]
fn resumed_source_location_drives_preview_and_acceptance_until_selection_changes() {
    let fixture = FileFixture::new();
    let path = fixture.join("chosen.org");
    let startup = PickStartup {
        query: "chosen.org".to_owned(),
        types: crate::pick::Types::DEFAULT,
        lighter: "Pick".to_owned(),
        preferred: Some(path.clone()),
        location: Some(crate::navigation_target::PathLocation {
            path: path.clone(),
            line: 2,
            column: 4,
        }),
    };
    let (_, buffer) = prepare_entry_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions {
            invocation: EntryInvocation::Launcher,
            pick_startup: Some(startup),
            ..EntryProviderOptions::default()
        },
        ScreenSize {
            width: 100,
            height: 30,
        },
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let Buffer::Document(mut document) = buffer else {
        panic!("picker opens a document provider")
    };
    let mut entries = document.app.entries.take().unwrap();
    let candidate = entries.focused_candidate().unwrap();
    let crate::selection::Target::Location {
        path: selected,
        hint,
    } = &candidate.target
    else {
        panic!("resumed location is the focused candidate")
    };
    assert_eq!(selected, &path);
    let resource = crate::loading::read_file_snapshot_bounded(
        &path,
        &WorkerPermit::for_test(),
        4 * 1024 * 1024,
    )
    .unwrap();
    assert_eq!(resource.line_column(hint.byte), Some((2, 4)));
    std::assert_matches!(entries.preview_target().unwrap().landing, Landing::Source(ref preview) if preview == hint
    );
    entries.select_index(entries.selected);
    std::assert_matches!(
        entries.focused_candidate().unwrap().target,
        crate::selection::Target::File(_)
    );
    std::assert_matches!(entries.preview_target().unwrap().landing, Landing::Start);
}

#[test]
fn initial_pick_query_is_admitted_with_stable_preview_geometry() {
    let fixture = FileFixture::new();
    let source = &DIRECTORY_SOURCE;
    let startup = PickStartup {
        query: "chosen".to_owned(),
        types: crate::pick::Types::DEFAULT,
        lighter: "Pick".to_owned(),
        preferred: None,
        location: None,
    };

    for width in [100, 54] {
        let size = ScreenSize { width, height: 30 };
        let (_, seed_buffer) = prepare_seed_provider(
            source,
            &crate::mode::DIRECTORY_MODE,
            &fixture,
            EntryPolicy::default(),
            EntryProviderOptions {
                pick_startup: Some(startup.clone()),
                ..EntryProviderOptions::default()
            },
            size,
        )
        .unwrap()
        .unwrap();
        let Buffer::Document(seed_document) = seed_buffer else {
            panic!("directory seed is a document provider")
        };
        let seed_app = &seed_document.app;
        let seed = seed_app.entries.as_ref().unwrap();
        assert!(seed.opening_pending());
        assert_eq!(seed.query, startup.query);
        assert_eq!(seed.input_cursor, startup.query.len());
        assert!(seed.search_options.occurrences);
        assert_eq!(seed.pick_types, Some(startup.types));
        assert!(seed.preview_rect.width > 0 && seed.preview_rect.height > 0);
        let seed_layout = seed.allocations(seed_app.frame_layout());

        let (_, full_buffer) = prepare_entry_provider(
            source,
            &crate::mode::DIRECTORY_MODE,
            &fixture,
            EntryPolicy::default(),
            EntryProviderOptions {
                invocation: EntryInvocation::Launcher,
                pick_startup: Some(startup.clone()),
                ..EntryProviderOptions::default()
            },
            size,
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(full_document) = full_buffer else {
            panic!("directory provider is a document buffer")
        };
        let full_app = &full_document.app;
        let full = full_app.entries.as_ref().unwrap();
        assert_eq!(full.query, startup.query);
        assert_eq!(full.query_key.as_ref().unwrap().query, startup.query);
        assert!(!full.selectable.is_empty());
        let full_layout = full.allocations(full_app.frame_layout());
        assert_eq!(seed_layout.entries, full_layout.entries);
        assert_eq!(seed_layout.preview, full_layout.preview);
        assert_eq!(seed.size, full.size);
    }
}

#[test]
fn invalid_initial_pick_query_keeps_the_loaded_listing_for_recovery() {
    let fixture = FileFixture::new();
    let startup = PickStartup {
        query: "/chosen/g".to_owned(),
        types: crate::pick::Types::DEFAULT,
        lighter: "Pick".to_owned(),
        preferred: None,
        location: None,
    };
    let (_, buffer) = prepare_entry_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions {
            invocation: EntryInvocation::Launcher,
            pick_startup: Some(startup.clone()),
            ..EntryProviderOptions::default()
        },
        ScreenSize {
            width: 100,
            height: 30,
        },
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let Buffer::Document(mut document) = buffer else {
        panic!("directory provider is a document provider")
    };
    let entries = document.app.entries.as_mut().unwrap();
    for _ in 0..8 {
        if entries.acceptance_ready() {
            break;
        }
        entries.wait_ready();
    }
    assert!(entries.acceptance_ready());
    assert_eq!(entries.query, startup.query);
    assert_eq!(entries.query_key.as_ref().unwrap().query, startup.query);
    assert!(entries.query_facts.is_some());
    assert!(entries.startup_query_error.is_some());
    assert!(entries.notice_is_error);
    assert!(entries.notice.contains("Unsupported regex flags: g"));
    assert!(
        entries
            .projection
            .rows
            .iter()
            .any(|row| row.text.contains("chosen.org"))
    );
    assert!(
        entries
            .projection
            .rows
            .iter()
            .any(|row| row.selects != RowSelects::Nothing)
    );
    assert!(!entries.selectable.is_empty());
}

/// Install a discovery job that publishes whatever snapshot the test sends.
fn hold_discovery(
    entries: &mut EntryWindow,
) -> std::sync::mpsc::Sender<Result<OwnedSnapshot, String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let job = WorkerJob::spawn("test-entry-completion", move |permit| {
        loop {
            permit.check()?;
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("test completion sender closed".to_owned());
                }
            }
        }
    });
    entries.buffer.current.lock().unwrap().discovery = Some(job);
    entries.dirty |= ENTRY_DISCOVERY;
    sender
}

fn incomplete_window(fixture: &FileFixture) -> EntryWindow {
    let mut facts = crate::directory::Facts::scan(
        fixture,
        crate::directory::Policy::default(),
        crate::directory::Limits::default(),
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    facts.discovery_complete = false;
    let mut entries = EntryWindow::new(&DIRECTORY_SOURCE, Arc::new(facts), EntryPolicy::default());
    entries.preferred_target = Some(EntryIdentity {
        path: fixture.path.clone(),
        location: None,
        matched: false,
    });
    entries.size = (100, 27);
    entries.schedule();
    settle(&mut entries);
    entries
}

#[test]
fn pending_discovery_without_matches_keeps_the_preview_allocation() {
    let fixture = FileFixture::new();
    for width in [100, 54] {
        let mut entries = incomplete_window(&fixture);
        let _sender = hold_discovery(&mut entries);
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(&mut entries);
        let shown = entries.allocations(layout);
        assert!(shown.preview.width > 0 && shown.preview.height > 0);
        entries.query = "later".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert!(entries.query_facts.is_some());
        assert!(entries.discovery_pending());
        assert!(entries.selected_target().is_none());
        assert_eq!(entries.allocations(layout).entries, shown.entries);
        assert_eq!(entries.allocations(layout).preview, shown.preview);
    }
}

#[test]
fn pending_resume_survives_two_partial_projections_without_accepting_another_row() {
    let fixture = FileFixture::new();
    let path = fixture.join("chosen.org");
    let other = fixture.join("other.org");
    std::fs::write(&other, "* Other\n").unwrap();
    let mut entries = incomplete_window(&fixture);
    entries.startup_location = Some(
        resolve_startup_location(
            &crate::navigation_target::PathLocation {
                path: path.clone(),
                line: 2,
                column: 2,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap(),
    );
    let partial = || EntryProjection {
        segments: Vec::new(),
        keyboard_start_row: 0,
        match_face: crate::faces::SEARCH_MATCH,
        rows: vec![EntryRow {
            entry: None,
            selects: RowSelects::Nothing,
            link: None,
            hit_line_column: None,
            candidate: Some(crate::directory::candidate_for(
                other.clone(),
                None,
                "other.org".to_owned(),
            )),
            text: "other.org".to_owned(),
            highlights: Vec::new(),
            level: 1,
            matched: true,
            target: Some((other.clone(), false)),
            location: None,
        }],
        matched: 1,
        partial: true,
        overflow: false,
        selected: Some(other.clone()),
    };
    for _ in 0..2 {
        entries.install_projection(Prepared::new(entries.revision, partial()));
        entries.pending_accept = true;
        settle(&mut entries);
        assert!(!entries.pick_ready());
        assert!(entries.focused_candidate().is_none());
        assert!(entries.preview_target().is_none());
        assert!(!entries.take_pending_accept());
        assert!(entries.pending_accept);
        for _ in 0..3 {
            assert!(!entries.poll(), "unrelated preview must stay idle");
        }
    }
    entries.query = "chosen.org".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.selected_target().unwrap().0, path);
    std::assert_matches!(
        entries.focused_candidate().unwrap().target,
        crate::selection::Target::Location { .. }
    );
    assert!(entries.take_pending_accept());
    assert!(!entries.take_pending_accept());
}

#[test]
fn initial_directory_provider_selects_root_with_blank_preview_and_idle_poll() {
    let fixture = FileFixture::new();
    for width in [100, 54] {
        let size = ScreenSize { width, height: 30 };
        let (_, mut buffer) = prepare_entry_provider(
            &DIRECTORY_SOURCE,
            &crate::mode::DIRECTORY_MODE,
            &fixture,
            EntryPolicy::default(),
            EntryProviderOptions::default(),
            size,
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(document) = &mut buffer else {
            unreachable!()
        };
        let layout = document.app.frame_layout();
        let entries = document.app.entries.as_mut().unwrap();
        settle(entries);
        assert_eq!(
            entries.selected_target(),
            Some(&(fixture.path.clone(), true))
        );
        assert!(entries.preview_target().is_none());
        assert!(entries.preview.frame_layout().is_none());
        assert_eq!(entries.allocations(layout).entries, layout.rects.body);
        let mut canvas = Canvas::new(width, 30);
        entries.draw(&mut canvas, layout).unwrap();
        let text: String = (0..30).map(|row| canvas.row_text(row)).collect();
        assert!(text.contains("chosen.org"));
        assert!(!text.contains("Preview body"));
        let (_, allocations) = count_allocations(|| {
            for _ in 0..100 {
                assert!(!entries.poll());
            }
        });
        assert_eq!(
            allocations, 0,
            "blank root cannot repeatedly restart preview"
        );
        entries.command(Command::MenuNext, key(KeyCode::Down));
        assert!(entries.preview_rect.width > 0 && entries.preview_rect.height > 0);
        settle(entries);
        assert!(entries.preview.ready_for(&fixture.target()));
    }
}

#[test]
fn directory_auxiliary_inset_fits_all_providers_and_admits_only_body() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("chosen.md"), "# Markdown\nPreview body\n").unwrap();
    std::fs::write(fixture.join("chosen.rs"), "fn preview_body() {}\n").unwrap();
    std::fs::create_dir(fixture.join("child")).unwrap();
    std::fs::write(fixture.join("child/inside.org"), "* Inside\n").unwrap();
    let mut entries = fixture.entries();
    for query in ["chosen.org", "chosen.md", "chosen.rs", "child/$"] {
        entries.query = query.to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.selected_target().unwrap().1, query == "child/$");
        for (width, height) in [(100, 30), (54, 30), (100, 10), (180, 10), (100, 30)] {
            let layout =
                FrameLayout::single(ScreenSize { width, height }, PanelRequest::default(), 1);
            entries.fit(layout);
            entries.select_preview();
            settle(&mut entries);
            let outer = entries.allocations(layout).preview;
            let allocation = entries.preview_allocation(outer);
            let provider = allocation.layout(layout);
            let fitted = entries.preview.frame_layout().expect("prepared provider");
            assert_eq!(
                fitted.rects.body.width, provider.rects.body.width,
                "{query}"
            );
            assert_eq!(
                fitted.rects.body.height, provider.rects.body.height,
                "{query}"
            );
            assert_eq!(provider.rects.header.height, 0);
            assert_eq!(provider.echo.height, 0);
            let compact_right = width >= 80 && outer.height < 12;
            assert_eq!(
                provider.rects.body.y,
                outer.y + usize::from(width >= 80 && !compact_right)
            );
            assert_eq!(provider.rects.modeline.height, 0);
            assert_eq!(
                provider.rects.body.y + provider.rects.body.height,
                outer.y + outer.height - usize::from(!compact_right)
            );
            let mut canvas = Canvas::new(width, height);
            entries.draw(&mut canvas, layout).unwrap();
            if compact_right {
                assert_eq!(provider.rects.body, outer);
                assert!(!canvas.row_text(outer.y).contains("┌"));
            } else if width >= 80 {
                assert!(canvas.row_text(outer.y).contains("┌"), "{query}");
                assert!(canvas.row_text(outer.y + outer.height - 1).contains("┘"));
            } else {
                assert!(!canvas.row_text(outer.y).contains("┌"));
                assert!(canvas.row_text(outer.y + outer.height - 1).contains("─"));
            }
            for row in outer.y..outer.y + outer.height {
                for column in outer.x..outer.x + outer.width {
                    let body = provider.rects.body;
                    let expected = row >= body.y
                        && row < body.y + body.height
                        && column >= body.x
                        && column < body.x + body.width;
                    assert_eq!(entries.preview_contains(layout, row, column), expected);
                }
            }
            let (_, allocations) = count_allocations(|| {
                for _ in 0..20 {
                    canvas.begin_frame(width, height);
                    entries.draw(&mut canvas, layout).unwrap();
                }
            });
            assert_eq!(allocations, 0, "warm inset provider {query} at {width}");
        }
    }
}

#[test]
fn directory_status_keeps_whole_flags_at_phone_width() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.query = "test".to_owned();
    entries.input_cursor = entries.query.len();
    entries.notice = "5 matches · limited scan · limited results".to_owned();
    entries.notice_is_match_count = true;
    let mut canvas = Canvas::new(54, 1);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 54,
        height: 1,
    };
    super::super::frame_echo::draw_minibuffer_prompt(
        &mut canvas,
        rect,
        entries.minibuffer_prompt().unwrap(),
        entries.minibuffer_notice(),
    );
    let row = canvas.row_text(0);
    assert!(row.contains("5 matches · limited scan …"), "{row:?}");
    assert!(!row.contains("limited results"), "{row:?}");
    let (_, allocations) = count_allocations(|| {
        for _ in 0..20 {
            super::super::frame_echo::draw_minibuffer_prompt(
                &mut canvas,
                rect,
                entries.minibuffer_prompt().unwrap(),
                entries.minibuffer_notice(),
            );
        }
    });
    assert_eq!(allocations, 0);

    let mut wide = Canvas::new(100, 1);
    super::super::frame_echo::draw_minibuffer_prompt(
        &mut wide,
        Rect { width: 100, ..rect },
        entries.minibuffer_prompt().unwrap(),
        entries.minibuffer_notice(),
    );
    assert!(wide.row_text(0).contains(&entries.notice));
}

#[test]
fn navigation_counts_require_a_query_and_never_show_scroll() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    settle(&mut entries);
    for query in ["", "   ", "chosen", ""] {
        entries.query = query.to_owned();
        entries.schedule();
        settle(&mut entries);
        entries.projection.overflow = true;
        let projection = entries
            .query_facts
            .as_ref()
            .unwrap()
            .project(
                entries.size.1,
                entries.size.0,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let mut prepared = Prepared::new(entries.revision, projection);
        prepared.projection.overflow = true;
        entries.install_projection(prepared);
        assert_eq!(entries.notice.contains("match"), !query.trim().is_empty());
        assert!(!entries.notice.contains("scroll"));
        if !query.trim().is_empty() {
            let notice = entries.minibuffer_notice().unwrap();
            assert_eq!(notice.query_gap, 9);
            assert_eq!(notice.face, crate::faces::DIRECTORY_SEARCH_COUNT);
            entries.collection_error = Some("Collection unavailable".to_owned());
            let notice = entries.minibuffer_notice().unwrap();
            assert_eq!(notice.query_gap, 2);
            assert_eq!(notice.face, crate::faces::SEARCH_RESULT);
            entries.collection_error = None;
        }
    }
    let projection = entries
        .query_facts
        .as_ref()
        .unwrap()
        .project(
            entries.size.1,
            entries.size.0,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let mut prepared = Prepared::new(entries.revision, projection);
    prepared.projection.partial = true;
    entries.install_projection(prepared);
    assert_eq!(entries.notice, "Limited scan");
    assert_eq!(
        entries.minibuffer_notice().unwrap().face,
        crate::faces::SEARCH_RESULT
    );
}

#[test]
fn discovery_completion_preserves_root_and_peer_query_after_origin_closes() {
    let fixture = FileFixture::new();
    let mut origin = incomplete_window(&fixture);
    assert!(origin.notice.is_empty());
    assert_eq!(origin.selected_target().unwrap().0, fixture.path);
    let sender = hold_discovery(&mut origin);
    assert!(
        origin.waiting(),
        "uncollected discovery needs bounded input waits"
    );
    let mut root_peer = origin.attached();
    root_peer.size = (54, 27);
    root_peer.schedule();
    settle(&mut root_peer);
    let mut query_peer = origin.attached();
    query_peer.query = "later".to_owned();
    query_peer.size = (100, 27);
    query_peer.schedule();
    settle(&mut query_peer);
    assert!(query_peer.selected_target().is_none());
    query_peer.command(Command::MenuAccept, key(KeyCode::Enter));
    assert!(query_peer.pending_accept);
    assert!(!query_peer.take_pending_accept());
    drop(origin);
    std::fs::write(fixture.join("later.org"), "* Later\n").unwrap();
    let snapshot = DIRECTORY_SOURCE
        .load(&fixture, EntryPolicy::default(), &WorkerPermit::for_test())
        .unwrap();
    root_peer.query = "chosen".to_owned();
    root_peer.input_cursor = 6;
    root_peer.schedule();
    settle(&mut root_peer);
    root_peer.command(
        Command::InputKillAll,
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    );
    sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
    let due = Instant::now() + Duration::from_secs(3);
    while !root_peer.snapshot.discovery_complete() {
        root_peer.poll();
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    settle(&mut root_peer);
    query_peer.poll();
    settle(&mut query_peer);
    assert!(root_peer.snapshot.discovery_complete());
    assert_eq!(root_peer.selected_target().unwrap().0, fixture.path);
    assert!(root_peer.preview_target().is_none());
    assert_eq!(query_peer.query, "later");
    assert_eq!(
        query_peer.selected_target().unwrap().0,
        fixture.join("later.org")
    );
    assert!(root_peer.notice.is_empty());
    assert!(query_peer.notice.contains("1 match"));
    assert!(query_peer.take_pending_accept());
    assert!(!query_peer.take_pending_accept());
}

#[test]
fn discovery_rerun_before_first_flush_is_follow_up_work() {
    let fixture = FileFixture::new();
    let mut entries = incomplete_window(&fixture);
    assert!(entries.publication.has_rows());
    assert!(!entries.publication.initial_published());
    assert!(!entries.interaction_pending());
    let sender = hold_discovery(&mut entries);
    let snapshot = DIRECTORY_SOURCE
        .load(&fixture, EntryPolicy::default(), &WorkerPermit::for_test())
        .unwrap();
    sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
    // Land discovery and schedule its rerun without polling the rerun job,
    // so the check below cannot race the worker finishing.
    let due = Instant::now() + Duration::from_secs(5);
    while !entries.land_discovery() {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(entries.adopt_buffer_revision());
    assert!(entries.snapshot.discovery_complete());
    // The rerun is scheduled and unfinished, yet startup may end here.
    assert!(entries.query_job.is_some() || entries.job.is_some());
    assert!(!entries.interaction_pending());
    assert!(!entries.interaction_task_pending());
    // A user query is foreground work again.
    entries.query = "x".to_owned();
    entries.schedule();
    assert!(entries.interaction_pending());
    settle(&mut entries);
    assert!(!entries.interaction_pending());
}
#[test]
fn discovery_over_an_unsatisfied_query_keeps_its_interaction_pending() {
    let fixture = FileFixture::new();
    let mut entries = incomplete_window(&fixture);
    assert!(entries.publication.has_rows());
    let sender = hold_discovery(&mut entries);
    let snapshot = DIRECTORY_SOURCE
        .load(&fixture, EntryPolicy::default(), &WorkerPermit::for_test())
        .unwrap();
    sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
    // A typed query is outstanding when discovery lands. Landing and
    // adopting it never poll the query job, so the check cannot race the
    // worker finishing that query.
    entries.query = "x".to_owned();
    entries.schedule();
    assert!(entries.interaction_pending());
    let due = Instant::now() + Duration::from_secs(5);
    while !entries.land_discovery() {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(entries.adopt_buffer_revision());
    assert!(entries.snapshot.discovery_complete());
    assert!(
        entries.interaction_pending(),
        "typed query interaction ended before its rows arrived"
    );
    assert_ne!(entries.publication.reason(), publication::Reason::Discovery);
    settle(&mut entries);
    assert!(!entries.interaction_pending());
}
#[test]
fn discovery_failure_is_shared_and_survives_query_and_refit() {
    let fixture = FileFixture::new();
    let mut entries = incomplete_window(&fixture);
    let mut peer = entries.attached();
    peer.size = (54, 20);
    peer.schedule();
    settle(&mut peer);
    let (job, sender) = WorkerJob::expired_for_test();
    entries.buffer.current.lock().unwrap().discovery = Some(job);
    entries.dirty |= ENTRY_DISCOVERY;
    sender
        .send(Err("test discovery failure".to_owned()))
        .unwrap();
    entries.poll();
    settle(&mut entries);
    peer.poll();
    settle(&mut peer);
    assert!(entries.notice.contains("test discovery failure"));
    assert!(peer.notice.contains("test discovery failure"));
    peer.query = "chosen".to_owned();
    peer.size = (100, 27);
    peer.schedule();
    settle(&mut peer);
    assert!(peer.notice.contains("refresh to retry"));
}

#[test]
fn entry_root_tasks_cover_prefetch_fallback_and_project_opening() {
    use crate::event_trace::{self as trace, AttributeValue, Context, Phase, Record, Status};

    // The recorder installs once per process. Isolate this real capture from
    // parallel tests and leave their tracing policy unchanged.
    const CASE: &str = "PERE_TEST_ENTRY_ROOT_TASKS";
    if std::env::var_os(CASE).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tui::entry_view::tests::entry_root_tasks_cover_prefetch_fallback_and_project_opening",
                "--nocapture",
            ])
            .env(CASE, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut reader = trace::start_session(
        trace::DEFAULT_CAPTURE_CAPACITY,
        trace::DEFAULT_QUEUED_BATCHES,
        Instant::now(),
    )
    .unwrap();
    let fixture = FileFixture::new();
    let origin = fixture.join("chosen.org");
    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let launch = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: fixture.path.clone(),
        root: EntryRootStart::Explicit(fixture.path.clone()),
        pick_startup: None,
        query: String::new(),
    };
    let contexts = std::array::from_fn::<_, 3, _>(|_| Context::root(trace::new_event_id()));
    for (path, context) in contexts.into_iter().enumerate() {
        let _context = trace::context_guard(context);
        match path {
            0 | 1 => {
                let prefetch = (path == 0).then(|| launch.prefetch().unwrap());
                let mut nav = Navigation::new(
                    App::new("* Origin\n", &origin, size.width, size.height),
                    None,
                    false,
                    origin.clone(),
                );
                launch.admit_seed(&mut nav, size).unwrap();
                let opening = Opening::start_launcher(
                    &nav,
                    launch.clone(),
                    EntryPolicy::default(),
                    size,
                    prefetch,
                )
                .unwrap();
                let unrelated = Context::root(trace::new_event_id());
                let _ambient = trace::context_guard(unrelated);
                poll_opening(&mut nav, &opening);
                assert_eq!(trace::current(), Some(unrelated));
            }
            _ => {
                load_project_entries(
                    &DIRECTORY_SOURCE,
                    &origin,
                    None,
                    None,
                    size,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
            }
        }
        trace::flush();
    }
    let mut records = Vec::new();
    // Worker result publication precedes its final trace flush. Wait for
    // actual lower-stage records rather than racing that flush or sleeping
    // for an assumed startup duration.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        while let Ok(batch) = reader.try_recv() {
            records.extend(batch.records[..batch.len].iter().flatten().copied());
        }
        let resolutions = records
            .iter()
            .filter(|record| {
                matches!(
                    record,
                    Record::Span { id, phase: Phase::Stage, .. }
                        if contexts.iter().any(|owner| owner.event_id == *id)
                ) && records.iter().any(|attribute| {
                    matches!(
                        (record, attribute),
                        (Record::Span { span, .. }, Record::Attribute {
                            context, key: "pere.stage.name",
                            value: AttributeValue::Text("directory root resolution"),
                        }) if *span == context.span_id
                    )
                })
            })
            .count();
        if resolutions == contexts.len() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "root-stage trace was not published"
        );
        std::thread::yield_now();
    }
    assert_eq!(reader.counter_handle().dropped_count(), 0);
    for context in contexts {
        let named = |key, name| {
            records
                .iter()
                .filter_map(|record| match record {
                    Record::Attribute {
                        context: owner,
                        key: actual_key,
                        value: AttributeValue::Text(actual_name),
                    } if owner.event_id == context.event_id
                        && *actual_key == key
                        && *actual_name == name =>
                    {
                        Some(*owner)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let roots = named("pere.task.name", "entry-roots");
        let resolution = named("pere.stage.name", "directory root resolution");
        let admission = named("pere.stage.name", "entry opening admission");
        if context == contexts[2] {
            assert!(admission.is_empty(), "loading alone does not admit a view");
        } else {
            assert_eq!(admission.len(), 1, "admission retains the opening's cause");
            assert!(
                records.iter().any(|record| matches!(
                    record,
                    Record::Span { id, span, phase: Phase::Stage, parent, .. }
                        if *id == context.event_id && *span == admission[0].span_id
                            && *parent == Some(context.span_id)
                )),
                "admission closes under the initiating event root"
            );
        }
        assert_eq!(roots.len(), 1, "one root task per actual root call");
        assert_eq!(resolution.len(), 1, "one lower-level root stage");
        assert!(
            records.iter().any(|record| matches!(
                record,
                Record::Span { id, span, parent, phase: Phase::Stage, .. }
                    if *id == context.event_id && *parent == Some(roots[0].span_id)
                        && *span == resolution[0].span_id
            )),
            "root resolution must be nested inside its task"
        );
        assert!(
            records.iter().any(|record| matches!(
                record,
                Record::Span { id, span, phase: Phase::WorkerTask, status: Status::Ok, .. }
                    if *id == context.event_id && *span == roots[0].span_id
            )),
            "the root task must close successfully for its initiating event"
        );
    }
}

#[test]
fn prefetched_launcher_opening_matches_the_unprefetched_one() {
    let fixture = FileFixture::new();
    let nested = fixture.join("nested");
    std::fs::create_dir_all(nested.join("deeper")).unwrap();
    std::fs::create_dir_all(fixture.join(".git")).unwrap();
    std::fs::write(nested.join("deeper/leaf.md"), "leaf").unwrap();
    std::fs::write(nested.join("note.org"), "* Note\n").unwrap();
    std::fs::write(fixture.join(".hidden.org"), "* Hidden\n").unwrap();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let open = |launch: &EntryLaunch, policy: EntryPolicy, prefetch: Option<LaunchPrefetch>| {
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, size.width, size.height),
            None,
            false,
            origin.clone(),
        );
        launch.admit_seed(&mut nav, size).unwrap();
        let opening =
            Opening::start_launcher(&nav, launch.clone(), policy, size, prefetch).unwrap();
        poll_opening(&mut nav, &opening);
        let entries = nav.app.entries.as_ref().unwrap();
        let rows: Vec<String> = entries
            .projection
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        (
            entries.root().to_owned(),
            entries.root_policy().cloned(),
            rows,
        )
    };
    for root in [
        EntryRootStart::Project,
        EntryRootStart::Explicit(nested.clone()),
    ] {
        let launch = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: nested.clone(),
            root,
            pick_startup: None,
            query: String::new(),
        };
        let plain = open(&launch, EntryPolicy::default(), None);
        let prefetched = open(&launch, EntryPolicy::default(), launch.prefetch());
        assert!(plain.2.iter().any(|row| row.contains("note.org")));
        assert_eq!(prefetched, plain);
    }
    // A prefetch read under the default policy never serves another one.
    let launch = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: fixture.path.clone(),
        root: EntryRootStart::Explicit(fixture.path.clone()),
        pick_startup: None,
        query: String::new(),
    };
    let hidden = EntryPolicy {
        hidden: true,
        no_ignore: false,
    };
    let (_, _, rows) = open(&launch, hidden, launch.prefetch());
    assert!(
        rows.iter().any(|row| row.contains(".hidden.org")),
        "{rows:?}"
    );
    assert_eq!(rows, open(&launch, hidden, None).2);
}

#[test]
fn launcher_admission_replaces_seed_and_resolves_each_start_root() {
    let fixture = FileFixture::new();
    let nested = fixture.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(fixture.join(".git")).unwrap();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let size = ScreenSize {
        width: 54,
        height: 30,
    };

    for (name, invocation, root_start, expected_root, expected_project) in [
        (
            "project",
            nested.clone(),
            EntryRootStart::Project,
            fixture.path.clone(),
            Some(fixture.path.clone()),
        ),
        (
            "explicit",
            fixture.path.clone(),
            EntryRootStart::Explicit(nested.clone()),
            nested.clone(),
            Some(fixture.path.clone()),
        ),
    ] {
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, size.width, size.height),
            None,
            false,
            origin.clone(),
        );
        let launch = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: invocation.clone(),
            root: root_start,
            pick_startup: None,
            query: String::new(),
        };
        let opening = launch.admit(&mut nav, size).unwrap().unwrap();
        let seed_key = nav.key();
        let seed_runtime = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        assert!(nav.app.entries.as_ref().unwrap().opening_pending());
        poll_opening(&mut nav, &opening);
        assert_eq!(nav.app.entries.as_ref().unwrap().root(), expected_root);
        let policy = nav.app.entries.as_ref().unwrap().root_policy().unwrap();
        assert_eq!(policy.invocation_directory, invocation);
        assert_eq!(policy.project_root, expected_project);
        assert!(nav.store.resource_snapshot(seed_runtime).is_none());
        if name == "explicit" {
            assert_eq!(
                nav.key(),
                seed_key,
                "an explicit DIR keeps its resource key"
            );
        } else {
            assert_ne!(nav.key(), seed_key, "project root changes the provider key");
        }
        assert!(!nav.buffer_paths().contains(&seed_key.0));
    }

    let outside = FileFixture::new();
    let mut nav = Navigation::new(
        App::new("* Origin\n", &origin, size.width, size.height),
        None,
        false,
        origin,
    );
    let opening = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: outside.path.clone(),
        root: EntryRootStart::Project,
        pick_startup: None,
        query: String::new(),
    }
    .admit(&mut nav, size)
    .unwrap()
    .unwrap();
    let seed_key = nav.key();
    let seed_runtime = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    poll_opening(&mut nav, &opening);
    assert_eq!(nav.key(), seed_key);
    assert!(nav.store.resource_snapshot(seed_runtime).is_none());
    assert_eq!(nav.app.entries.as_ref().unwrap().root(), outside.path);
    assert_eq!(
        nav.app
            .entries
            .as_ref()
            .unwrap()
            .root_policy()
            .unwrap()
            .project_root,
        None
    );
}

#[test]
fn launcher_query_seeds_the_listing_before_and_after_opening() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("alpha.org"), "* Alpha\n").unwrap();
    std::fs::write(fixture.join("beta.org"), "* Beta\n").unwrap();
    let origin = fixture.join("alpha.org");
    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let mut nav = Navigation::new(
        App::new("* Alpha\n", &origin, size.width, size.height),
        None,
        false,
        origin.clone(),
    );
    let opening = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: fixture.path.clone(),
        root: EntryRootStart::Explicit(fixture.path.clone()),
        pick_startup: None,
        query: "bet".to_owned(),
    }
    .admit(&mut nav, size)
    .unwrap()
    .unwrap();
    assert_eq!(nav.app.entries.as_ref().unwrap().query, "bet");
    poll_opening(&mut nav, &opening);
    let entries = nav.app.entries.as_ref().unwrap();
    assert_eq!(entries.query, "bet");
    assert_eq!(entries.input_cursor, 3);
    // An ordinary session listing, not a pick.
    assert!(entries.pick_types.is_none());
}

#[test]
fn failed_launcher_refresh_retries_root_resolution_from_the_saved_request() {
    let fixture = FileFixture::new();
    let nested = fixture.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(fixture.join(".git")).unwrap();
    let broken_root = fixture.join("temporary-file-root");
    std::fs::write(&broken_root, "not a directory").unwrap();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let mut nav = Navigation::new(
        App::new("* Origin\n", &origin, size.width, size.height),
        None,
        false,
        origin,
    );
    let request = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: nested.clone(),
        root: EntryRootStart::Explicit(broken_root.clone()),
        pick_startup: None,
        query: String::new(),
    };
    let first_opening = request.admit(&mut nav, size).unwrap().unwrap();
    poll_opening(&mut nav, &first_opening);
    {
        let failed_seed = nav.app.entries.as_ref().unwrap();
        assert!(failed_seed.unprepared);
        assert!(failed_seed.root_policy().is_none());
    }

    std::fs::remove_file(&broken_root).unwrap();
    std::fs::create_dir(&broken_root).unwrap();

    let (retry, policy) = {
        let entries = nav.app.entries.as_mut().unwrap();
        assert!(entries.unprepared);
        match entries.command(Command::EntryRefresh, key(KeyCode::Null)) {
            Action::RetryLauncher(request, policy) => (request, policy),
            _ => panic!("failed launcher refresh must retry its saved launch"),
        }
    };
    let opening = retry.retry(&mut nav, policy, size).unwrap();
    assert!(nav.app.entries.as_ref().unwrap().opening_pending());
    poll_opening(&mut nav, &opening);

    let entries = nav.app.entries.as_ref().unwrap();
    assert_eq!(entries.root(), broken_root);
    let policy = entries.root_policy().unwrap();
    assert_eq!(policy.invocation_directory, nested);
    assert_eq!(policy.project_root, Some(fixture.path.clone()));
    assert_eq!(policy.toggle_target(entries.root()), Ok(nested.as_path()));
}

#[test]
fn cancelled_seed_never_runs_a_query_and_explicit_refresh_retries_discovery() {
    let fixture = FileFixture::new();
    let (_, seed_buffer) = prepare_seed_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions::default(),
        ScreenSize {
            width: 54,
            height: 30,
        },
    )
    .unwrap()
    .unwrap();
    let Buffer::Document(document) = seed_buffer else {
        panic!("directory seed is a document provider")
    };
    let mut entries = document.app.entries.unwrap();
    entries.cancel_opening();
    entries.query = "chosen".to_owned();
    entries.schedule();
    assert!(!entries.opening_pending());
    assert!(entries.unprepared);
    assert!(entries.query_job.is_none());
    assert!(entries.job.is_none());
    assert!(entries.refresh.is_none());

    entries.refresh(EntryPolicy::default());
    assert!(!entries.unprepared);
    assert!(entries.refresh.is_some());
    settle(&mut entries);
    assert!(entries.selected_target().is_some());
}

#[test]
fn failed_seed_keeps_pasted_query_without_searching_seed_facts() {
    let fixture = FileFixture::new();
    let (_, seed_buffer) = prepare_seed_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions::default(),
        ScreenSize {
            width: 54,
            height: 30,
        },
    )
    .unwrap()
    .unwrap();
    let Buffer::Document(document) = seed_buffer else {
        panic!("directory seed is a document provider")
    };
    let mut entries = document.app.entries.unwrap();
    entries.fail_opening("temporary scan failure".to_owned());

    assert!(matches!(
        entries.command_text(Command::InputSelfInsert, "query\ntext"),
        Action::Handled
    ));
    assert_eq!(entries.query, "querytext");
    assert!(entries.query_job.is_none());
    assert!(entries.job.is_none());
    assert!(entries.projection.rows.is_empty());
    assert!(!entries.preview.waiting());
}

#[test]
fn ordinary_directory_search_accepts_paste_through_shared_query_editor() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    assert_eq!(entries.invocation, EntryInvocation::Buffer);
    assert!(matches!(
        entries.command_text(Command::InputSelfInsert, "chosen\nfile"),
        Action::Handled
    ));
    assert_eq!(entries.query, "chosenfile");
    assert_eq!(entries.input_cursor, "chosenfile".len());
    assert!(entries.query_job.is_some());
}

#[test]
fn failed_ordinary_reroot_keeps_the_complete_entry_view() {
    let fixture = FileFixture::new();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let mut nav = Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let first = Opening::start(
        &nav,
        &crate::mode::DIRECTORY_MODE,
        fixture.path.clone(),
        size,
    )
    .unwrap();
    poll_opening(&mut nav, &first);
    let entries = nav.app.entries.as_mut().unwrap();
    entries.query = "chosen".to_owned();
    entries.schedule();
    settle(entries);
    let target = entries.selected_target().unwrap().0.clone();
    let rows = entries.projection.rows.len();
    assert!(rows > 0);

    let missing = fixture.join("missing-root");
    let opening = Opening::start(&nav, &crate::mode::DIRECTORY_MODE, missing, size).unwrap();
    poll_opening(&mut nav, &opening);
    let entries = nav.app.entries.as_ref().unwrap();
    assert_eq!(entries.query, "chosen");
    assert_eq!(entries.selected_target().unwrap().0, target);
    assert_eq!(entries.projection.rows.len(), rows);
    assert!(!entries.unprepared);
}

#[test]
fn launcher_accept_records_root_only_after_the_shared_accept_succeeds() {
    let fixture = FileFixture::new();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let size = ScreenSize {
        width: 100,
        height: 30,
    };
    let mut nav = Navigation::new(
        App::new("* Origin\n", &origin, size.width, size.height),
        None,
        false,
        origin.clone(),
    );
    let opening = EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: fixture.path.clone(),
        root: EntryRootStart::Explicit(fixture.path.clone()),
        pick_startup: None,
        query: String::new(),
    }
    .admit(&mut nav, size)
    .unwrap()
    .unwrap();
    assert!(!nav.permits_split());
    poll_opening(&mut nav, &opening);
    let path = fixture.join("chosen.org");
    let document = OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        Projection::plain(Cow::Borrowed("* Chosen\n")),
    )
    .unwrap();
    let buffer = Buffer::Document(Box::new(DocumentBuffer::new(
        App::from_document(&document, &path, size.width, size.height),
        document,
    )));
    assert!(nav.accept_picked((path.clone(), None), buffer));
    assert_eq!(nav.take_launcher_accepted_root(), Some(path.clone()));
    assert!(nav.app.entries.is_none());
}

fn poll_opening(nav: &mut Navigation, opening: &Opening) {
    let due = Instant::now() + Duration::from_secs(3);
    while opening.poll(nav).is_none() {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn opening_owner_poll_is_allocation_free_when_idle_and_consumes_completion_once() {
    let fixture = FileFixture::new();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let mut nav = Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
    let mut empty = None;
    let (_, allocations) = count_allocations(|| {
        for _ in 0..8 {
            assert!(!Opening::poll_or_cancel(&mut empty, &mut nav, false));
        }
    });
    assert_eq!(allocations, 0, "idle opening-owner poll");

    let size = ScreenSize {
        width: 54,
        height: 30,
    };
    let mut opening = Some(
        Opening::start(
            &nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.path.clone(),
            size,
        )
        .unwrap(),
    );
    let due = Instant::now() + Duration::from_secs(3);
    loop {
        if Opening::poll_or_cancel(&mut opening, &mut nav, false) {
            break;
        }
        assert!(Instant::now() < due, "entry opening did not complete");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(opening.is_none());
    assert!(nav.app.entries.is_some());
    assert_eq!(nav.telemetry_path(), fixture.as_path());
    assert_ne!(nav.telemetry_path(), nav.current_path.as_path());
    assert!(!Opening::poll_or_cancel(&mut opening, &mut nav, false));
}

#[test]
fn opening_owner_discards_overlay_and_stale_window_results() {
    let fixture = FileFixture::new();
    let origin = fixture.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    let size = ScreenSize {
        width: 54,
        height: 30,
    };

    let mut overlay_nav = Navigation::new(
        App::new("* Origin\n", &origin, 54, 30),
        None,
        false,
        origin.clone(),
    );
    let mut overlay_opening = Some(
        Opening::start(
            &overlay_nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.path.clone(),
            size,
        )
        .unwrap(),
    );
    assert!(!Opening::poll_or_cancel(
        &mut overlay_opening,
        &mut overlay_nav,
        true,
    ));
    assert!(overlay_opening.is_none());
    assert_eq!(overlay_nav.current_path, origin);

    let mut stale_nav =
        Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
    let mut stale_opening = Some(
        Opening::start(
            &stale_nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.path.clone(),
            size,
        )
        .unwrap(),
    );
    let replacement = fixture.join("replacement.org");
    let text = "* Replacement\n";
    std::fs::write(&replacement, text).unwrap();
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, &replacement);
    let buffer = Buffer::Document(Box::new(DocumentBuffer::new(
        App::from_document(&document, &replacement, size.width, size.height),
        document,
    )));
    assert!(stale_nav.switch_buffer((replacement.clone(), None), buffer, Leave::BACK,));
    assert!(!Opening::poll_or_cancel(
        &mut stale_opening,
        &mut stale_nav,
        false,
    ));
    assert!(stale_opening.is_none());
    assert_eq!(stale_nav.current_path, replacement);
    assert!(stale_nav.app.entries.is_none());
}

#[test]
fn accepting_file_with_zero_area_preview_completes_at_window_size() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.size = (54, 1);
    entries.query = "chosen".to_owned();
    entries.schedule();
    entries.command(Command::MenuAccept, key(KeyCode::Enter));
    assert!(!entries.take_pending_accept());
    settle(&mut entries);
    assert!(entries.take_pending_accept());
    assert!(entries.preview.ready_for(&fixture.target()));
    entries.command(Command::MenuAccept, key(KeyCode::Enter));
    let (key, _provider) = entries
        .take_accept(54, 30)
        .expect("zero-area preview must remain openable");
    assert_eq!(key.0, fixture.join("chosen.org"));
    assert!(!entries.accepting);
}

#[test]
fn prepared_app_resize_retains_entry_query_selection_and_preview() {
    let fixture = FileFixture::new();
    let mode = &crate::mode::DIRECTORY_MODE;
    let path = fixture.join("*directory*.org");
    let document = OutlineDocument::from_projection(
        mode,
        Projection::plain(Cow::Owned("Directory\n".to_owned())),
    )
    .unwrap();
    let mut app = App::from_document(&document, &path, 120, 30);
    let mut entries = fixture.entries();
    entries.fit(app.frame_layout());
    entries.query = "chosen".to_owned();
    entries.schedule();
    settle(&mut entries);
    app.entries = Some(entries);
    for width in [54, 120] {
        let document = app.buffer.prepared_document().clone();
        let stage_path = path.clone();
        let stage = WorkerJob::spawn("entry-resize-test", move |permit| {
            permit.check()?;
            Ok(App::from_document(&document, &stage_path, width, 30))
        })
        .wait_result()
        .unwrap();
        app.adopt_stage(stage);
        let layout = app.frame_layout();
        let entries = app
            .entries
            .as_mut()
            .expect("same-preparation adoption retains entry controller");
        assert_eq!(entries.query, "chosen");
        assert_eq!(
            entries.selected_target().unwrap().0,
            fixture.join("chosen.org")
        );
        settle(entries);
        assert!(entries.preview.ready_for(&fixture.target()));
        assert_eq!(
            entries.preview_rect,
            ResponsivePolicy::entry_preview(layout.rects.body, EntryPreviewPlacement::Responsive)
                .preview
        );
    }
    let unrelated = App::new("Different contents\n", &path, 54, 30);
    app.adopt_stage(unrelated);
    assert!(
        app.entries.is_none(),
        "replacement preparation must not inherit stale entry facts"
    );
}

#[test]
fn rerooting_preserves_the_file_return_target() {
    let fixture = FileFixture::new();
    let start = fixture.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let child = fixture.join("child");
    std::fs::create_dir_all(&child).unwrap();
    for width in [120, 54] {
        let mut nav = Navigation::new(
            App::new("* Start\n", &start, width, 30),
            None,
            false,
            start.clone(),
        );
        let mut departed = None;
        for root in [fixture.path.clone(), child.clone()] {
            let opening = Opening::start(
                &nav,
                &crate::mode::DIRECTORY_MODE,
                root,
                ScreenSize { width, height: 30 },
            )
            .unwrap();
            poll_opening(&mut nav, &opening);
            if let Some(previous) = departed.take() {
                assert!(nav.store.resource_snapshot(previous).is_none());
            }
            departed = Some(
                nav.displayed_identity
                    .as_ref()
                    .unwrap()
                    .runtime()
                    .unwrap()
                    .buffer,
            );
            assert!(!nav.buffer_paths().contains(&nav.current_path));
        }
        assert!(nav.app.entries.is_some());
        let visit = nav.bury_buffer(width, 30).unwrap();
        nav.finish_visit_for_test(visit, width, 30);
        assert_eq!(nav.current_path, start);
        assert!(nav.app.entries.is_none());
        assert!(nav.store.resource_snapshot(departed.unwrap()).is_none());
    }
}

#[test]
fn directory_reroot_consumes_idle_parent_and_child_preparations() {
    for target_child in [false, true] {
        let fixture = FileFixture::new();
        let root = fixture.join("nested");
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("member.org"), "* Member\n").unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut nav = directory_navigation(&root, size);
        let entries = nav.app.entries.as_mut().unwrap();
        settle(entries);
        let index = entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row]
                    .target
                    .as_ref()
                    .is_some_and(|(path, _)| path == &child)
            })
            .unwrap();
        entries.select_index(index);
        settle(entries);
        nav.after_entry_present(size);
        assert!(nav.entry_prefetch.has_ticket_for_test());
        nav.entry_prefetch.wait_ready_for_test();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                nav.after_entry_present(size);
            }
        });
        assert_eq!(
            allocations, 0,
            "unchanged directory admission must not allocate"
        );
        let target = if target_child {
            child
        } else {
            fixture.path.clone()
        };
        let snapshot = nav.entry_prefetch.snapshot_for_test(&target);
        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            target.clone(),
            None,
            size,
        )
        .unwrap();
        assert!(!nav.entry_prefetch.has_ticket_for_test());
        poll_opening(&mut nav, &opening);
        let entries = nav.app.entries.as_ref().unwrap();
        assert_eq!(entries.root(), target);
        assert!(entries.query.is_empty());
        assert!(
            Arc::ptr_eq(&snapshot, &entries.snapshot),
            "fresh identical facts reuse prepared rows"
        );
    }
}

#[test]
fn project_opening_retains_root_endpoints_across_pending_toggle_and_enter_reroot() {
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join(".git")).unwrap();
    let invocation = fixture.join("nested");
    let child = invocation.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let start = invocation.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    std::fs::write(child.join("chosen.org"), "* Chosen\n").unwrap();
    let size = ScreenSize {
        width: 100,
        height: 30,
    };
    // A modeline segment opens at the selected directory with the same
    // project and invocation endpoints as an ordinary directory opening.
    let mut segment_nav = Navigation::new(
        App::new("* Start\n", &start, size.width, size.height),
        None,
        false,
        start.clone(),
    );
    let mut opening =
        super::super::segment_targets::open(&mut segment_nav, child.clone(), size).unwrap();
    opening.job.wait_ready();
    assert!(opening.poll(&mut segment_nav).is_some());
    let entries = segment_nav.app.entries.as_ref().unwrap();
    assert_eq!(entries.root(), child);
    let policy = entries.root_policy().unwrap();
    assert_eq!(policy.invocation_directory, invocation);
    assert_eq!(policy.project_root.as_deref(), Some(fixture.as_path()));
    assert!(entries.root_zoomed);
    let mut keymap =
        super::super::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[super::super::keymap::Mode::EntrySearch],
    );
    let toggle = crossterm::event::KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
    assert_eq!(
        keymap.feed(toggle),
        super::super::keymap::Resolution::Command(Command::EntryToggleRoot)
    );
    assert!(matches!(
        segment_nav
            .app
            .entries
            .as_mut()
            .unwrap()
            .command(Command::EntryToggleRoot, toggle),
        Action::ToggleRoot
    ));
    let mut returned = Opening::toggle_root(&mut segment_nav, None, size)
        .unwrap()
        .unwrap();
    returned.job.wait_ready();
    assert!(returned.poll(&mut segment_nav).is_some());
    assert_eq!(
        segment_nav.app.entries.as_ref().unwrap().root(),
        fixture.path
    );
    let mut toggled = Opening::toggle_root(&mut segment_nav, None, size)
        .unwrap()
        .unwrap();
    toggled.job.wait_ready();
    assert!(toggled.poll(&mut segment_nav).is_some());
    assert_eq!(segment_nav.app.entries.as_ref().unwrap().root(), invocation);

    let mut nav = Navigation::new(
        App::new("* Start\n", &start, size.width, size.height),
        None,
        false,
        start.clone(),
    );

    let opening = Opening::start_project(&mut nav, &crate::mode::DIRECTORY_MODE, size).unwrap();
    poll_opening(&mut nav, &opening);
    let entries = nav.app.entries.as_ref().unwrap();
    let policy = entries.root_policy().unwrap().clone();
    assert_eq!(entries.root(), fixture.path);
    assert_eq!(policy.invocation_directory, invocation);
    assert_eq!(policy.project_root.as_deref(), Some(fixture.as_path()));

    let entries = nav.app.entries.as_mut().unwrap();
    entries.query = "child".to_owned();
    entries.schedule();
    assert!(matches!(
        entries.command(Command::MenuAccept, key(KeyCode::Enter)),
        Action::Handled
    ));
    assert!(entries.pending_accept);
    assert!(matches!(
        entries.command(Command::EntryToggleRoot, key(KeyCode::Char('.'))),
        Action::ToggleRoot
    ));
    entries.cancel_accept();
    assert!(!entries.pending_accept);

    // A second toggle while the first root scan is pending starts from
    // that request, so it returns to the project's root endpoint.
    let first = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        invocation.clone(),
        Some(policy.clone()),
        size,
    )
    .unwrap();
    assert_eq!(
        first.requested_toggle_root(),
        Some(Ok(fixture.path.clone()))
    );
    let second = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        fixture.path.clone(),
        Some(policy.clone()),
        size,
    )
    .unwrap();
    drop(first);
    poll_opening(&mut nav, &second);
    assert_eq!(nav.app.entries.as_ref().unwrap().root(), fixture.path);

    let entries = nav.app.entries.as_mut().unwrap();
    let child_index = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row]
                .target
                .as_ref()
                .is_some_and(|target| target.0 == child)
        })
        .expect("child directory row");
    entries.select_index(child_index);
    settle(entries);
    assert!(matches!(
        entries.command(Command::MenuAccept, key(KeyCode::Enter)),
        Action::EnterDirectory(ref path) if path == &child
    ));
    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        child.clone(),
        Some(policy.clone()),
        size,
    )
    .unwrap();
    poll_opening(&mut nav, &opening);
    let entries = nav.app.entries.as_ref().unwrap();
    assert_eq!(entries.root_policy(), Some(&policy));
    assert_eq!(
        policy.toggle_target(entries.root()),
        Ok(invocation.as_path())
    );

    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        invocation.clone(),
        Some(policy.clone()),
        size,
    )
    .unwrap();
    poll_opening(&mut nav, &opening);
    let entries = nav.app.entries.as_ref().unwrap();
    assert_eq!(policy.toggle_target(entries.root()), Ok(fixture.as_path()));
}

const DIRECTORY_TEST_SIZE: ScreenSize = ScreenSize {
    width: 120,
    height: 30,
};

fn directory_navigation(root: &Path, size: ScreenSize) -> Navigation {
    let start = root.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let mut nav = Navigation::new(
        App::new("* Start\n", &start, size.width, size.height),
        None,
        false,
        start,
    );
    let opening =
        Opening::start(&nav, &crate::mode::DIRECTORY_MODE, root.to_owned(), size).unwrap();
    poll_opening(&mut nav, &opening);
    nav
}

#[test]
fn initial_focus_lookup_has_no_per_row_allocations() {
    let initial = PathBuf::from("/initial");
    let mut projection = EntryProjection {
        segments: Vec::new(),
        keyboard_start_row: 1,
        match_face: crate::faces::SEARCH_MATCH,
        rows: (0..4096)
            .map(|index| EntryRow {
                entry: None,
                selects: RowSelects::Nothing,
                link: None,
                hit_line_column: None,
                candidate: None,
                text: String::new(),
                highlights: Vec::new(),
                level: 0,
                matched: false,
                target: Some((
                    if index == 4095 {
                        initial.clone()
                    } else {
                        "/other".into()
                    },
                    true,
                )),
                location: None,
            })
            .collect(),
        matched: 0,
        partial: false,
        overflow: false,
        selected: None,
    };
    let (_, allocations) = count_allocations(|| projection.prefer_initial(initial));
    assert_eq!(allocations, 0);
    assert_eq!(projection.selected.as_deref(), Some(Path::new("/initial")));
}

#[test]
fn zoom_return_preserves_live_query_cursor_and_initial_focus() {
    use super::super::navigation::Navigation;

    fn open(mut opening: Opening, nav: &mut Navigation) {
        opening.job.wait_ready();
        assert!(opening.poll(nav).is_some());
    }
    for nested_origin in [false, true] {
        let fixture = FileFixture::new();
        std::fs::create_dir(fixture.join(".git")).unwrap();
        let child = fixture.join("nested/child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("inside.rs"), "inside\n").unwrap();
        let start = if nested_origin {
            fixture.join("nested/start.org")
        } else {
            fixture.join("start.org")
        };
        std::fs::write(&start, "* Start\n").unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut nav = Navigation::new(
            App::new("* Start\n", &start, size.width, size.height),
            None,
            false,
            start,
        );
        let opening = Opening::start_project(&mut nav, &crate::mode::DIRECTORY_MODE, size).unwrap();
        open(opening, &mut nav);
        let policy = nav.app.entries.as_ref().unwrap().root_policy().cloned();
        let entered = Opening::enter_directory(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            child.clone(),
            policy,
            size,
        )
        .unwrap();
        assert_eq!(
            entered.requested_toggle_root(),
            Some(Ok(fixture.path.clone()))
        );
        open(entered, &mut nav);
        assert!(nav.app.entries.as_ref().unwrap().root_zoomed);
        assert!(nav.app.entries.as_ref().unwrap().attached().root_zoomed);
        let policy = nav.app.entries.as_ref().unwrap().root_policy().cloned();
        let parent = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            child.parent().unwrap().to_owned(),
            policy,
            size,
        )
        .unwrap();
        assert!(parent.root_zoomed);
        open(parent, &mut nav);
        assert!(nav.app.entries.as_ref().unwrap().root_zoomed);
        let entries = nav.app.entries.as_mut().unwrap();
        entries.query = "missing".into();
        entries.input_cursor = 3;
        entries.schedule();
        let returned = Opening::toggle_root(&mut nav, None, size).unwrap().unwrap();
        // Edits arriving before publication belong to the same window.
        let entries = nav.app.entries.as_mut().unwrap();
        entries.query = "missing-new".into();
        entries.input_cursor = 5;
        entries.schedule();
        open(returned, &mut nav);
        let entries = nav.app.entries.as_mut().unwrap();
        while entries.waiting() {
            if let Some(job) = entries.buffer.current.lock().unwrap().discovery.as_mut() {
                job.wait_ready();
            }
            if let Some(job) = entries.query_job.as_mut() {
                job.wait_ready();
            }
            if let Some(job) = entries.job.as_mut() {
                job.wait_ready();
            }
            entries.poll();
        }
        assert_eq!(entries.root(), fixture.path);
        assert_eq!(entries.query, "missing-new");
        assert_eq!(entries.input_cursor, 5);
        assert!(!entries.root_zoomed);
        assert_eq!(
            entries.selected_target(),
            Some(&(fixture.path.clone(), true))
        );
        assert_eq!(entries.tree.top, 0);
        assert!(entries.preview_selection().is_none());
        assert!(entries.attached().keep_initial_focus);
        // A fresh edit revokes the explicit root preference.
        entries.command(Command::InputSelfInsert, key(KeyCode::Char('x')));
        assert!(!entries.keep_initial_focus);
    }
}

/// A selection made in another window (as `S` in a file makes it) reaches a
/// parked window's listing on its next poll: its marks and its count, with
/// no dirty bit raised in it.
#[test]
fn a_parked_listing_marks_selections_made_in_another_window() {
    use super::super::window::{FrameId, WindowId};
    let fixture = FileFixture::new();
    let mut nav = directory_navigation(&fixture, DIRECTORY_TEST_SIZE);
    nav.app
        .entries
        .as_mut()
        .unwrap()
        .poll_selection(Some(&mut nav.selections));
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(peer, 54, 20).unwrap();
    assert!(nav.select_parked(peer));
    let chosen = fixture.join("chosen.org");
    nav.selections
        .collect(
            crate::directory::candidate_for(chosen.clone(), None, String::new()),
            crate::tui::selection::Captured::bare(),
        )
        .unwrap();
    let (window, selections) = nav
        .attached_window_with_selections(WindowRef::PRIMARY)
        .unwrap();
    let entries = window.view.entry_window().unwrap();
    assert_eq!(entries.dirty & ENTRY_COLLECTION, 0);
    assert!(entries.poll_selection(selections));
    let row = entries
        .projection
        .rows
        .iter()
        .position(|row| row.target.as_ref().is_some_and(|(path, _)| *path == chosen))
        .unwrap();
    assert!(
        entries.row_gutter(row).background.is_some(),
        "the parked listing marks it"
    );
    assert!(entries.collection_status.starts_with("1 selected"));
}

/// The selections belong to the session: a peer window's listing shows the
/// same collection, rerooting keeps it, and leaving the listing keeps it.
#[test]
fn selections_belong_to_the_session_and_survive_reroot_and_leaving() {
    use super::super::window::{FrameId, WindowId};
    let fixture = FileFixture::new();
    let mut nav = directory_navigation(&fixture, DIRECTORY_TEST_SIZE);
    let candidate =
        crate::directory::candidate_for(fixture.join("chosen.org"), None, "chosen".to_owned());
    nav.selections
        .collect(candidate, crate::tui::selection::Captured::bare())
        .unwrap();
    let session = nav.selections.id();
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(peer, 54, 20).unwrap();
    assert!(nav.select_parked(peer));
    assert_eq!(nav.selections.id(), session);
    assert_eq!(nav.selections.len(), 1);
    let entries = nav.app.entries.as_mut().unwrap();
    entries.dirty |= ENTRY_COLLECTION;
    entries.poll_selection(Some(&mut nav.selections));
    assert_eq!(
        entries.collection.as_ref().map(|value| value.members.len()),
        Some(1),
        "the peer listing shows the session's selections"
    );
    assert!(nav.select_parked(WindowRef::PRIMARY));
    std::fs::create_dir_all(fixture.join("child")).unwrap();
    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        fixture.join("child"),
        None,
        ScreenSize {
            width: 120,
            height: 30,
        },
    )
    .unwrap();
    poll_opening(&mut nav, &opening);
    assert_eq!(nav.selections.len(), 1);
    assert_eq!(nav.selections.id(), session);
    let visit = nav.bury_buffer(120, 30).unwrap();
    nav.finish_visit_for_test(visit, 120, 30);
    assert_eq!(nav.selections.len(), 1);
    assert_eq!(nav.selections.id(), session);
}

/// An accepting exit from the listing with nothing selected, `M-q`
/// (`core/session-exit-cd`) or `M--` (`core/exit`), returns the focused row
/// as the one selection, the target `Tab` would select: a file row its
/// file, a directory row its directory, a content hit its position. With a
/// selection made it returns only the collection; a cancel never adds the
/// row.
#[test]
fn an_accepting_exit_from_the_listing_with_nothing_selected_returns_the_focused_row() {
    use crate::session_result::{Intent, Selection};
    use crate::tui::quit_wait::ExitIntent;
    use crate::tui::session_result::gather;
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("sub")).unwrap();
    let mut nav = directory_navigation(&fixture, DIRECTORY_TEST_SIZE);
    settle(nav.app.entries.as_mut().unwrap());
    let focus = |nav: &mut Navigation, path: &Path| {
        let entries = nav.app.entries.as_mut().unwrap();
        let row = entries
            .projection
            .rows
            .iter()
            .rposition(|row| row.target.as_ref().is_some_and(|(at, _)| at == path))
            .unwrap();
        entries.selectable = (0..entries.projection.rows.len()).collect();
        entries.selected = row;
    };
    // The selections each accepting exit returns; both must agree.
    let accepted = |nav: &Navigation| {
        let [quit, cd] = [
            (ExitIntent::Quit, Intent::Quit),
            (ExitIntent::Cd, Intent::Cd),
        ]
        .map(|(exit, intent)| {
            let result = gather(nav, Path::new("/start"), exit).unwrap();
            assert_eq!(result.intent, intent);
            assert_eq!(result.cwd.as_deref(), Some(fixture.path.as_path()));
            assert_eq!(result.dropped, 0);
            result.selections
        });
        assert_eq!(quit, cd);
        let cancel = gather(nav, Path::new("/start"), ExitIntent::Cancel).unwrap();
        assert_eq!(cancel, crate::session_result::SessionResult::cancel());
        cd
    };

    let file = fixture.join("chosen.org");
    focus(&mut nav, &file);
    assert_eq!(accepted(&nav), [Selection::File(file.clone())]);

    let directory = fixture.join("sub");
    focus(&mut nav, &directory);
    assert_eq!(accepted(&nav), [Selection::Directory(directory)]);

    // A content-search hit row returns its position with its line and column.
    let entries = nav.app.entries.as_mut().unwrap();
    let stamp = crate::resource::FileStamp::from_metadata(&std::fs::metadata(&file).unwrap());
    entries.projection.rows.push(EntryRow {
        entry: entries.snapshot.entry_at(&file),
        selects: RowSelects::Location,
        link: None,
        hit_line_column: Some((1, 3)),
        candidate: None,
        text: String::new(),
        highlights: Vec::new(),
        level: 1,
        matched: true,
        target: Some((file.clone(), false)),
        location: Some(SourceHint { stamp, byte: 2 }),
    });
    focus(&mut nav, &file);
    assert_eq!(
        accepted(&nav),
        [Selection::Location {
            path: file.clone(),
            line: 1,
            column: 3,
            byte: 2,
            stale: false,
        }]
    );

    // With anything selected, only the collection.
    let start = fixture.join("start.org");
    nav.selections
        .collect(
            crate::directory::candidate_for(start.clone(), None, "start".to_owned()),
            crate::tui::selection::Captured::bare(),
        )
        .unwrap();
    assert_eq!(accepted(&nav), [Selection::File(start)]);
}

#[test]
fn attached_directory_keeps_its_provider_until_last_window_closes() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let fixture = FileFixture::new();
    let mut nav = directory_navigation(&fixture, DIRECTORY_TEST_SIZE);
    let directory = nav.key();
    let runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::new(1, 0),
    };
    assert!(nav.split_window(peer, 60, 30));
    {
        let entries = nav.parked_entry_window(peer).unwrap().2;
        entries.query = "peer-only".to_owned();
        entries.schedule();
    }
    nav.app.entries.as_mut().unwrap().query = "selected-only".to_owned();
    // Reopening the same root has the same ResourceKey but a fresh
    // provider. The peer still owns its original live interpretation.
    let opening = Opening::start(
        &nav,
        &crate::mode::DIRECTORY_MODE,
        fixture.path.clone(),
        ScreenSize {
            width: 120,
            height: 30,
        },
    )
    .unwrap();
    poll_opening(&mut nav, &opening);
    assert_eq!(nav.key(), directory);
    let reopened = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
    assert_ne!(reopened.buffer, runtime.buffer);
    assert!(nav.store.validate(runtime).is_ok());
    assert_eq!(nav.parked_entry_window(peer).unwrap().2.query, "peer-only");

    let visit = nav.bury_buffer(120, 30).unwrap();
    nav.finish_visit_for_test(visit, 120, 30);
    assert_eq!(nav.current_path, fixture.join("start.org"));
    assert!(!nav.buffer_paths().contains(&directory.0));
    assert!(nav.store.validate(reopened).is_err());
    assert!(nav.store.resource_snapshot(reopened.buffer).is_none());
    assert!(nav.store.validate(runtime).is_ok());
    assert_eq!(nav.parked_entry_window(peer).unwrap().2.query, "peer-only");
    assert!(nav.select_parked(peer));
    assert_eq!(nav.key(), directory);
    assert_eq!(
        nav.displayed_identity.as_ref().unwrap().runtime(),
        Some(runtime)
    );
    assert_eq!(nav.app.entries.as_ref().unwrap().query, "peer-only");
    assert!(nav.select_parked(WindowRef::PRIMARY));
    assert!(nav.delete_parked(peer, false));
    // Observe disposal before a registry query can reconcile stale leases.
    assert!(nav.store.resource_snapshot(runtime.buffer).is_none());
    assert!(nav.store.validate(runtime).is_err());
    assert!(nav.store.canonical(&directory.into()).is_none());
    assert_eq!(nav.current_path, fixture.join("start.org"));
}

#[test]
fn overlay_cancel_preserves_directory_and_failed_replacement_keeps_it_live() {
    use super::super::navigation::{Buffer, DocumentBuffer};
    let fixture = FileFixture::new();
    let mut nav = directory_navigation(&fixture, DIRECTORY_TEST_SIZE);
    let directory = nav.key();
    let runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
    nav.app.entries.as_mut().unwrap().query = "kept-query".to_owned();
    let mut preview =
        super::super::preview::Preview::new(PreviewOptions::FIND_FILE, directory.clone());
    preview.select(fixture.target(), &mut nav);
    preview.settle(&mut nav);
    assert!(preview.shows(&fixture.target()));
    assert_eq!(
        nav.visible_file_resource().unwrap().backing_path.as_ref(),
        Some(&fixture.join("chosen.org"))
    );
    assert!(nav.app.source.contains("Preview body"));
    assert_eq!(nav.current_path, directory.0);
    preview.restore(&mut nav);
    assert_eq!(nav.key(), directory);
    assert_eq!(nav.app.entries.as_ref().unwrap().query, "kept-query");
    assert_eq!(
        nav.displayed_identity.as_ref().unwrap().runtime(),
        Some(runtime)
    );
    assert!(nav.store.validate(runtime).is_ok());

    let next_key = (fixture.join("dead.org"), None);
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "* Dead\n", &next_key.0);
    let app = App::from_document(&document, &next_key.0, 120, 30);
    let prepared = nav.admit_provider(super::super::buffer_store::Provider::provisional(
        next_key.clone().into(),
        Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
    ));
    let dead = prepared.runtime().unwrap();
    nav.store.kill(dead.buffer).unwrap();
    nav.switch_buffer(next_key, prepared, Leave::FORWARD);
    assert_eq!(nav.key(), directory);
    assert_eq!(nav.app.entries.as_ref().unwrap().query, "kept-query");
    assert!(nav.store.validate(runtime).is_ok());
}

#[test]
fn opening_file_then_quit_returns_directly_to_origin() {
    let fixture = FileFixture::new();
    let start = fixture.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let mut nav = Navigation::new(
        App::new("* Start\n", &start, 120, 30),
        None,
        false,
        start.clone(),
    );
    let opening = Opening::start(
        &nav,
        &crate::mode::DIRECTORY_MODE,
        fixture.path.clone(),
        ScreenSize {
            width: 120,
            height: 30,
        },
    )
    .unwrap();
    let due = Instant::now() + Duration::from_secs(3);
    while opening.poll(&mut nav).is_none() {
        assert!(Instant::now() < due, "directory opening did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    let directory_key = nav.key();
    assert!(nav.is_virtual());
    assert!(!directory_key.0.exists());
    let layout = nav.app.frame_layout();
    let entries = nav.app.entries.as_mut().unwrap();
    entries.query = "chosen".to_owned();
    entries.schedule();
    settle(entries);
    entries.fit(layout);
    settle(entries);
    entries.command(Command::MenuAccept, key(KeyCode::Enter));
    let (key, provider) = entries.take_accept(120, 30).unwrap();
    nav.switch_buffer(key, provider, Leave::FORWARD);
    assert_eq!(nav.current_path, fixture.join("chosen.org"));
    assert!(!nav.is_virtual());
    assert!(!nav.buffer_paths().contains(&directory_key.0));
    assert!(nav.store.canonical(&directory_key.clone().into()).is_none());
    let visit = nav.bury_buffer(120, 30).unwrap();
    nav.finish_visit_for_test(visit, 120, 30);
    assert_eq!(nav.current_path, start);
    assert!(nav.app.entries.is_none());
}

#[test]
fn a_selected_directory_previews_contents_and_enter_reroots() {
    let fixture = FileFixture::new();
    let directory = fixture.join("folder");
    std::fs::create_dir_all(directory.join("deep")).unwrap();
    std::fs::write(directory.join("child.rs"), "fn child() {}\n").unwrap();
    std::fs::write(directory.join("deep/nested.org"), "* Nested\n").unwrap();
    for width in [100, 54] {
        let mut entries = fixture.entries();
        let layout =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        entries.fit(layout);
        entries.query = "folder".to_owned();
        entries.schedule();
        settle(&mut entries);
        entries.fit(layout);
        settle(&mut entries);
        assert_eq!(
            entries.selected_target().unwrap(),
            &(directory.clone(), true)
        );
        let target = entries.preview_target().unwrap();
        assert!(target.preparation.is_some());
        assert!(entries.preview.ready_for(&target));
        assert!(
            matches!(entries.command(Command::MenuAccept,key(KeyCode::Enter)), Action::EnterDirectory(path) if path==directory)
        );
        let mut canvas = Canvas::new(width, 30);
        entries
            .preview
            .draw_in(
                &mut canvas,
                FrameLayout::in_rect(
                    layout.frame,
                    layout.window,
                    entries.preview_rect,
                    PanelRequest::default(),
                    0,
                ),
            )
            .unwrap();
        let preview_rows: String = (0..30).map(|row| canvas.row_text(row)).collect();
        assert!(preview_rows.contains("child.rs"));
        assert!(preview_rows.contains("deep/"));
        assert!(!preview_rows.contains("Search:"));
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert!(entries.preview.ready_for(&fixture.target()));
    }
}

#[test]
fn directory_preview_motion_uses_shared_tree_rows_and_restores_checkpoint() {
    use super::super::preview_point::PreviewCheckpoint;
    let fixture = FileFixture::new();
    for file in 0..80 {
        std::fs::write(
            fixture.join(format!("entry{file:02}.rs")),
            "fn entry() {}\n",
        )
        .unwrap();
    }
    let (key, mut buffer) = prepare_entry_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions {
            presentation: EntryPresentation::Preview,

            ..EntryProviderOptions::default()
        },
        ScreenSize {
            width: 54,
            height: 14,
        },
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let checkpoint = buffer.view_mut().preview_checkpoint(&key);
    let PreviewCheckpoint::Viewport(original) = checkpoint else {
        panic!("generated tree must retain its viewport independently of source marks");
    };
    assert!(original.end > original.height);
    let selected = buffer.entry_window().unwrap().selected;
    for _ in 0..4 {
        buffer.view_mut().scroll_preview(1);
    }
    let moved = buffer.entry_window().unwrap().preview_rows();
    assert_eq!(moved.top, original.top + 4);
    assert_eq!(buffer.entry_window().unwrap().selected, selected);
    buffer
        .view_mut()
        .restore_preview_checkpoint(&PreviewCheckpoint::Viewport(original));
    assert_eq!(buffer.entry_window().unwrap().preview_rows(), original);
}

#[test]
fn prepared_provider_geometry_matches_its_attached_entry_chrome() {
    let fixture = FileFixture::new();
    struct ProbeSource(Arc<Mutex<Vec<(usize, usize)>>>);
    struct ProbeSnapshot {
        inner: Arc<dyn EntrySnapshot>,
        bounds: Arc<Mutex<Vec<(usize, usize)>>>,
    }
    struct ProbeQuery {
        inner: Arc<dyn EntryQuery>,
        bounds: Arc<Mutex<Vec<(usize, usize)>>>,
    }
    impl EntrySource for ProbeSource {
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            Ok(Arc::new(ProbeSnapshot {
                inner: DIRECTORY_SOURCE.load(root, policy, permit)?,
                bounds: self.0.clone(),
            }))
        }
        fn load_preview(
            &self,
            root: &Path,
            policy: EntryPolicy,
            rows: usize,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            Ok(Arc::new(ProbeSnapshot {
                inner: DIRECTORY_SOURCE.load_preview(root, policy, rows, permit)?,
                bounds: self.0.clone(),
            }))
        }
    }
    impl EntrySnapshot for ProbeSnapshot {
        fn root(&self) -> &Path {
            self.inner.root()
        }
        fn prepare(
            &self,
            query: &str,
            budget: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.inner.prepare(
                query,
                budget,
                selected,
                Some(&crate::test_fixtures::CATALOG),
                permit,
            )
        }
        fn prepare_query(
            self: Arc<Self>,
            query: &str,
            options: EntrySearchOptions,
            permit: &WorkerPermit,
        ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
            let inner = self
                .inner
                .clone()
                .prepare_query(query, options, permit)?
                .unwrap();
            Ok(Some(Arc::new(ProbeQuery {
                inner,
                bounds: self.bounds.clone(),
            })))
        }
    }
    impl EntryQuery for ProbeQuery {
        fn project(
            &self,
            rows: usize,
            columns: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.bounds.lock().unwrap().push((columns, rows));
            self.inner
                .project(rows, columns, selected, _catalog, permit)
        }
    }
    let bounds = Arc::new(Mutex::new(Vec::new()));
    let source = Box::leak(Box::new(ProbeSource(bounds.clone())));
    for (width, height, rows) in [(100, 30, 4), (54, 30, 3), (12, 3, 1)] {
        bounds.lock().unwrap().clear();
        let root = fixture.path.clone();
        let picker = super::super::buffer::PickerRows {
            rows,
            contents_only: true,
            current_line: false,
        };
        let target = Target {
            key: (source.buffer_path(&root), None),
            landing: Landing::Start,
            text: None,
            search: None,
            preparation: Some(Arc::new(EntryPreparation {
                source,
                mode: &crate::mode::DIRECTORY_MODE,
                snapshot: OwnedSnapshot::new(Arc::new(Snapshot {
                    root: root.clone(),
                    hidden: false,
                })),
                root,
                policy: EntryPolicy::default(),
                revision: 0,
            })),
        };
        let mut buffer = super::super::preview::candidate_for_test(Request {
            registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
            target,
            width,
            height,
            picker,
        });
        let Buffer::Document(document) = buffer.payload_mut() else {
            panic!("entry provider")
        };
        let layout = document.app.frame_layout();
        let entries = document.app.entries.as_mut().unwrap();
        let body = entries.allocations(layout).entries;
        assert_eq!(
            bounds.lock().unwrap().as_slice(),
            &[(body.width, body.height.max(1))]
        );
        assert!(entries.query_job.is_none() && entries.job.is_none());
        let (_, allocations) = count_allocations(|| entries.fit(layout));
        assert_eq!(allocations, 0);
        assert!(entries.query_job.is_none() && entries.job.is_none());
        let mut actual = Canvas::new(width, height);
        entries.draw(&mut actual, layout).unwrap();
        let target = entries.selected_target().cloned();
        let row_targets: Vec<_> = entries
            .projection
            .rows
            .iter()
            .map(|row| (row.text.clone(), row.target.clone()))
            .collect();

        // Refit the same directory from its ordinary carrier to establish
        // the independently applied final-layout oracle.
        let (_, mut oracle) = prepare_entry_provider(
            &DIRECTORY_SOURCE,
            &crate::mode::DIRECTORY_MODE,
            &fixture,
            EntryPolicy::default(),
            EntryProviderOptions {
                presentation: EntryPresentation::Preview,
                ..EntryProviderOptions::default()
            },
            ScreenSize { width, height },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(document) = &mut oracle else {
            panic!("entry provider")
        };
        super::super::buffer::PickerPanel::set_picker(&mut document.app, Some(picker));
        let oracle_layout = document.app.frame_layout();
        let oracle_entries = document.app.entries.as_mut().unwrap();
        oracle_entries.fit(oracle_layout);
        settle(oracle_entries);
        let mut expected = Canvas::new(width, height);
        oracle_entries.draw(&mut expected, oracle_layout).unwrap();
        assert_eq!(target, oracle_entries.selected_target().cloned());
        assert_eq!(
            row_targets,
            oracle_entries
                .projection
                .rows
                .iter()
                .map(|row| (row.text.clone(), row.target.clone()))
                .collect::<Vec<_>>()
        );
        for row in 0..height {
            assert_eq!(actual.row_text(row), expected.row_text(row));
        }
    }
    for width in [100, 54] {
        for presentation in [EntryPresentation::Navigation, EntryPresentation::Preview] {
            let host = WindowRef {
                frame: super::super::window::FrameId(3),
                window: super::super::window::WindowId::new(2, 4),
            };
            let (_, mut buffer) = prepare_entry_provider(
                &DIRECTORY_SOURCE,
                &crate::mode::DIRECTORY_MODE,
                &fixture,
                EntryPolicy::default(),
                EntryProviderOptions {
                    host: Some(host),
                    presentation,
                    ..EntryProviderOptions::default()
                },
                ScreenSize { width, height: 30 },
                &WorkerPermit::for_test(),
            )
            .unwrap();
            let Buffer::Document(document) = &mut buffer else {
                panic!("entry provider")
            };
            let layout = document.app.frame_layout();
            assert_eq!(layout.frame, host.frame);
            assert_eq!(layout.window, host.window);
            let entries = document.app.entries.as_mut().unwrap();
            let pair = entries.allocations(layout);
            let fitted = entries.fitted_layout.unwrap();
            assert_eq!(fitted.rects.header, layout.rects.header);
            assert_eq!(fitted.rects.body, layout.rects.body);
            assert_eq!(entries.size, (pair.entries.width, pair.entries.height));
            assert_eq!(entries.preview_rect, pair.preview);
            if presentation == EntryPresentation::Navigation {
                assert_eq!(
                    entries.selected_target().unwrap(),
                    &(fixture.path.clone(), true)
                );
                assert_eq!(
                    pair.entries, layout.rects.body,
                    "initial root has no preview"
                );
            }
            assert!(entries.query_job.is_none() && entries.job.is_none());
            let generation = entries.projection_generation;
            let facts = entries.query_facts.as_ref().unwrap().0.clone();
            entries.fit(layout);
            assert!(
                entries.query_job.is_none() && entries.job.is_none(),
                "first UI fit must reuse the worker-prepared geometry"
            );
            assert_eq!(entries.projection_generation, generation);
            assert!(Arc::ptr_eq(
                &facts,
                &entries.query_facts.as_ref().unwrap().0
            ));
        }
    }
}

#[test]
fn a_directory_provider_reuses_the_tree_painter_and_holds_resized_projection() {
    let fixture = FileFixture::new();
    for file in 0..10 {
        std::fs::write(fixture.join(format!("entry{file}.rs")), "fn entry() {}\n").unwrap();
    }
    let (_, mut buffer) = prepare_entry_provider(
        &DIRECTORY_SOURCE,
        &crate::mode::DIRECTORY_MODE,
        &fixture,
        EntryPolicy::default(),
        EntryProviderOptions {
            presentation: EntryPresentation::Preview,

            ..EntryProviderOptions::default()
        },
        ScreenSize {
            width: 80,
            height: 20,
        },
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let Buffer::Document(document) = &mut buffer else {
        panic!("entry provider");
    };
    let entries = document.app.entries.as_ref().unwrap();
    assert!(entries.job.is_none());
    assert!(!entries.previewing);
    assert!(entries.preview.frame_layout().is_none());
    assert_eq!(
        entries.allocations(document.app.frame_layout()).entries,
        document.app.frame_layout().rects.body
    );
    buffer.fit_parked(32, 10);
    buffer.poll_background(std::time::Duration::ZERO);
    // A paused projection result cannot publish, even after unrelated carrier
    // reflow completed. Its existing window-owned job remains the only slot.
    let Buffer::Document(document) = &mut buffer else {
        unreachable!();
    };
    let entries = document.app.entries.as_mut().unwrap();
    entries.schedule();
    assert!(entries.holding_preview_frame());
    assert!(buffer.geometry_pending());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while buffer.geometry_pending() {
        buffer.poll_geometry(std::time::Duration::ZERO);
        buffer.poll_background(std::time::Duration::ZERO);
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let Buffer::Document(document) = &buffer else {
        unreachable!();
    };
    let entries = document.app.entries.as_ref().unwrap();
    assert_eq!(
        entries.size,
        (
            document.app.frame_layout().rects.body.width,
            document.app.frame_layout().rects.body.height
        )
    );
    assert!(!entries.holding_preview_frame());
}

/// A directory preview scanned for one pane height loads again when its
/// pane changes to a height its facts do not cover, holding its frame
/// meanwhile, and then shows the rows a preview first loaded at that size
/// shows.
#[test]
fn a_resized_directory_preview_loads_the_rows_it_shows_before_drawing() {
    // EntrySource is retained with a static lifetime by the real controller.
    // Keep this small test-local provider alive; each gate is taken and freed.
    struct ReloadGate {
        started: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    struct ReloadSource {
        gate: Mutex<Option<ReloadGate>>,
    }
    impl EntrySource for ReloadSource {
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            DIRECTORY_SOURCE.load(root, policy, permit)
        }
        fn selection_metadata(&self) -> bool {
            DIRECTORY_SOURCE.selection_metadata()
        }
        fn load_preview(
            &self,
            root: &Path,
            policy: EntryPolicy,
            rows: usize,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            let snapshot = DIRECTORY_SOURCE.load_preview(root, policy, rows, permit)?;
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.started.send(()).map_err(|error| error.to_string())?;
                gate.release.recv().map_err(|error| error.to_string())?;
                permit.check()?;
            }
            Ok(snapshot)
        }
    }
    let source: &'static ReloadSource = Box::leak(Box::new(ReloadSource {
        gate: Mutex::new(None),
    }));
    let fixture = FileFixture::new();
    for top in ["alpha", "beta", "gamma"] {
        // More rows than the tall pane shows, so no height covers all.
        for sub in 0..15 {
            let directory = fixture.join(top).join(format!("sub{sub}"));
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("leaf.rs"), "fn leaf() {}\n").unwrap();
            std::fs::write(directory.join("other.rs"), "fn other() {}\n").unwrap();
        }
    }
    let prepare = |source: &'static dyn EntrySource, height| {
        prepare_entry_provider(
            source,
            &crate::mode::DIRECTORY_MODE,
            &fixture,
            EntryPolicy::default(),
            EntryProviderOptions {
                presentation: EntryPresentation::Preview,
                ..EntryProviderOptions::default()
            },
            ScreenSize { width: 80, height },
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .1
    };
    let rows = |buffer: &mut Buffer| -> Vec<String> {
        let entries = buffer.entry_window().unwrap();
        entries
            .projection
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect()
    };
    let settle = |buffer: &mut Buffer| {
        while buffer.geometry_pending() {
            let Buffer::Document(document) = buffer else {
                unreachable!();
            };
            let mut waited = false;
            if let Some(stage) = document.stage_rx.as_mut() {
                stage.wait_ready();
                waited = true;
            }
            waited |= document.app.entries.as_mut().unwrap().wait_ready();
            assert!(waited, "pending geometry must have a publication to await");
            buffer.poll_geometry(Duration::ZERO);
            buffer.poll_background(Duration::ZERO);
        }
    };
    let mut tall = prepare(&DIRECTORY_SOURCE, 40);
    let mut short = prepare(&DIRECTORY_SOURCE, 6);
    assert_ne!(rows(&mut short), rows(&mut tall));
    for hold_across_poll in [true, false] {
        let mut buffer = prepare(source, 6);
        // The load height's slack covers the window chrome below it, so
        // the first projection needs no second load.
        let entries = buffer.entry_window().unwrap();
        assert!(entries.snapshot.covers_rows(entries.size.1));
        assert!(!entries.snapshot.covers_rows(40));
        for (height, expected) in [(40, &mut tall), (6, &mut short)] {
            let previous_rows = rows(&mut buffer);
            let (started, start) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel();
            *source.gate.lock().unwrap() = Some(ReloadGate {
                started,
                release: released,
            });
            buffer.fit_parked(80, height);
            // Split fit from poll to force both legal completion orders.
            // The immediate order never polls an unpublished reload.
            let layout = buffer.frame_layout();
            buffer.entry_window().unwrap().fit(layout);
            start.recv().unwrap();
            if hold_across_poll {
                buffer.poll_background(Duration::ZERO);
                // Even a completed carrier reflow cannot release a frame
                // whose replacement entry facts have not been published.
                loop {
                    let Buffer::Document(document) = &mut buffer else {
                        unreachable!();
                    };
                    let Some(stage) = document.stage_rx.as_mut() else {
                        break;
                    };
                    stage.wait_ready();
                    buffer.poll_geometry(Duration::ZERO);
                }
                assert!(buffer.entry_window().unwrap().refresh.is_some());
                assert!(buffer.geometry_pending());
                assert!(buffer.entry_window().unwrap().holding_preview_frame());
                assert_eq!(rows(&mut buffer), previous_rows);
            }
            release.send(()).unwrap();
            buffer
                .entry_window()
                .unwrap()
                .refresh
                .as_mut()
                .unwrap()
                .wait_ready();
            buffer.poll_background(Duration::ZERO);
            // The old pending-slot assertion is false in this controlled
            // order: poll can consume an already published reload.
            assert!(buffer.entry_window().unwrap().refresh.is_none());
            settle(&mut buffer);
            assert!(!buffer.geometry_pending());
            let entries = buffer.entry_window().unwrap();
            assert!(entries.snapshot.covers_rows(entries.size.1));
            assert!(entries.refresh.is_none());
            assert!(entries.query_job.is_none());
            assert!(entries.job.is_none());
            assert!(!entries.holding_preview_frame());
            assert_eq!(rows(&mut buffer), rows(expected));
        }
    }
}

#[test]
fn pointer_selection_ignores_omissions_and_cancels_acceptance_for_real_rows() {
    let mut entries = window();
    settle(&mut entries);
    entries.projection.rows.push(EntryRow {
        entry: None,
        selects: RowSelects::Nothing,
        link: None,
        hit_line_column: None,
        candidate: None,
        matched: false,
        text: "… unlisted".to_owned(),
        highlights: Vec::new(),
        level: 1,
        target: None,
        location: None,
    });
    entries.tree.range_end = entries.projection.rows.len();
    let viewport = TreeViewport {
        body_start: 0,
        height: 30,
        width: 54,
    };
    let omission = entries.projection.rows.len() - 1;
    let before = (entries.tree.cursor, entries.selected);
    assert!(!entries.pointer_select((0, omission), viewport));
    assert_eq!((entries.tree.cursor, entries.selected), before);
    entries.accepting = true;
    entries.pending_accept = true;
    let row = entries.selectable[0];
    assert!(entries.pointer_select((0, row), viewport));
    assert!(!entries.accepting && !entries.pending_accept);
}

struct CountingSnapshot {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    base_calls: Arc<std::sync::atomic::AtomicUsize>,
    projections: Arc<std::sync::atomic::AtomicUsize>,
    cancelled: Arc<std::sync::atomic::AtomicUsize>,
    release: Arc<std::sync::atomic::AtomicBool>,
    root: PathBuf,
    cache_bytes: Option<usize>,
}
impl EntrySnapshot for CountingSnapshot {
    fn root(&self) -> &Path {
        &self.root
    }
    fn prepare(
        &self,
        _: &str,
        _: usize,
        _: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        _: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        Err("query capability owns preparation".to_owned())
    }
    fn prepare_query(
        self: Arc<Self>,
        query: &str,
        _: EntrySearchOptions,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        use std::sync::atomic::Ordering;
        self.calls.fetch_add(1, Ordering::Relaxed);
        while matches!(query, "alpha" | "a") && !self.release.load(Ordering::Relaxed) {
            if let Err(error) = permit.check() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Some(Arc::new(CountingQuery {
            root: self.root.clone(),
            query: query.to_owned(),
            projections: self.projections.clone(),
            cache_bytes: self.cache_bytes,
        })))
    }
    fn prepare_scoped_from(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        _scope: Option<&Path>,
        bases: &[Option<(&str, &dyn EntryQuery)>],
        _session: Option<&(dyn std::any::Any + Send + Sync)>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        if bases.iter().any(Option::is_some) {
            self.base_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.prepare_query(query, options, permit)
    }
}
struct CountingQuery {
    root: PathBuf,
    query: String,
    projections: Arc<std::sync::atomic::AtomicUsize>,
    cache_bytes: Option<usize>,
}
impl EntryQuery for CountingQuery {
    fn cache_retained_bytes(&self) -> Option<usize> {
        self.cache_bytes
    }
    fn project(
        &self,
        budget: usize,
        _columns: usize,
        selected: Option<&Path>,
        _catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.projections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Snapshot {
            root: self.root.clone(),
            hidden: false,
        }
        .prepare(
            &self.query,
            budget,
            selected,
            Some(&crate::test_fixtures::CATALOG),
            permit,
        )
    }
}
fn counting_window() -> (EntryWindow, Arc<CountingSnapshot>) {
    counting_window_with_cache(None)
}
fn counting_window_with_cache(cache_bytes: Option<usize>) -> (EntryWindow, Arc<CountingSnapshot>) {
    LazyLock::force(&crate::test_fixtures::CATALOG);
    let snapshot = Arc::new(CountingSnapshot {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        base_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        projections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        cancelled: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        release: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        root: PathBuf::from("/counting-directory"),
        cache_bytes,
    });
    let mut window = EntryWindow::new(&SOURCE, snapshot.clone(), EntryPolicy::default());
    window.query = "alpha".to_owned();
    window.size = (100, 20);
    window.schedule();
    let due = Instant::now() + Duration::from_secs(3);
    while snapshot.calls.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    (window, snapshot)
}
#[test]
fn replacement_query_retires_old_facts_on_its_own_worker_even_when_cancelled() {
    struct ProbeQuery(std::sync::mpsc::Sender<(std::thread::ThreadId, String, bool)>);
    impl EntryQuery for ProbeQuery {
        fn project(
            &self,
            _: usize,
            _: usize,
            _: Option<&Path>,
            _: Option<&pere_core::mode::Catalog>,
            _: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            Err("superseded query must not project".into())
        }
    }
    impl Drop for ProbeQuery {
        fn drop(&mut self) {
            let thread = std::thread::current();
            let _ = self.0.send((
                thread.id(),
                crate::worker::current_thread_name().unwrap_or_default(),
                WorkerPermit::current().is_some(),
            ));
        }
    }
    struct RecordingSnapshot {
        source: Snapshot,
        prepared: std::sync::mpsc::Sender<std::thread::ThreadId>,
    }
    impl EntrySnapshot for RecordingSnapshot {
        fn root(&self) -> &Path {
            self.source.root()
        }
        fn prepare(
            &self,
            query: &str,
            budget: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.source.prepare(
                query,
                budget,
                selected,
                Some(&crate::test_fixtures::CATALOG),
                permit,
            )
        }
        fn prepare_query(
            self: Arc<Self>,
            _: &str,
            _: EntrySearchOptions,
            _: &WorkerPermit,
        ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
            let _ = self.prepared.send(std::thread::current().id());
            Ok(None)
        }
    }
    for cancelled in [false, true] {
        let (retired, dropped) = std::sync::mpsc::channel();
        let (started, preparation) = std::sync::mpsc::channel();
        let mut window = EntryWindow::new(
            &SOURCE,
            Arc::new(RecordingSnapshot {
                source: Snapshot {
                    root: PathBuf::from("/replacement-query-retirement"),
                    hidden: false,
                },
                prepared: started,
            }),
            EntryPolicy::default(),
        );
        window.presentation = EntryPresentation::Preview;
        window.size = (100, 20);
        window.query_facts = Some(OwnedQuery::new(Arc::new(ProbeQuery(retired))));
        window.query = "beta".to_owned();
        window.schedule();
        if cancelled {
            window.query_job = None;
        }
        let (thread, label, worker_owned) = dropped.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_ne!(thread, std::thread::current().id());
        assert!(worker_owned);
        assert_eq!(
            label,
            crate::worker::thread_name("entry-query"),
            "replacement uses its own worker, not a separate entry-retire thread"
        );
        if !cancelled {
            assert_eq!(
                preparation.recv_timeout(Duration::from_secs(3)).unwrap(),
                thread
            );
            settle(&mut window);
            assert_eq!(
                window.selected_target().unwrap().0,
                PathBuf::from("/replacement-query-retirement/beta")
            );
        }
    }
}

#[test]
fn definition_generation_rejects_stale_replay_for_every_query_component() {
    use std::sync::atomic::Ordering;
    for change in ["query", "projects", "scope", "occurrences", "directory"] {
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.query = "a".to_owned();
        window.schedule();
        window.named_command(Command::EntryNextMatch);
        let held = window.selection_work.pending.pop_front().unwrap();
        let generation = held.definition_generation;
        match change {
            "query" => window.query.clear(),
            "projects" => window.search_options.projects_only = true,
            "scope" => {
                window.search_options.scope = crate::search_pattern::syntax::MatchScope::File
            }
            "occurrences" => window.search_options.occurrences = true,
            "directory" => window.directory_scope = Some(snapshot.root.join("nested")),
            _ => unreachable!(),
        }
        // Programmatic replacement converges on the same setter as named
        // editing, even after refresh has removed the scheduling key.
        window.query_key = None;
        window.schedule();
        // Exercise the replay guard independently of eager stale disposal.
        window.selection_work.pending.push_back(held);
        window.named_command(Command::MenuAccept);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha"),
            "{change}"
        );
        assert!(window.take_pending_accept(), "{change}");
        assert_eq!(
            window.selection_work.definition_generation,
            generation.wrapping_add(1),
            "{change}"
        );
    }
}

#[test]
fn definition_generation_survives_noop_cursor_geometry_and_refresh() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.previewing = false;
    window.query = "a".to_owned();
    window.input_cursor = 1;
    window.schedule();
    let generation = window.selection_work.definition_generation;
    window.named_command(Command::EntryNextMatch);
    window.named_command(Command::InputForwardChar);
    window.command_text(Command::InputSelfInsert, "");
    window.named_command(Command::InputBackwardChar);
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            window.set_query_definition();
        }
    });
    assert_eq!(allocations, 0);
    window.size = (54, 20);
    window.schedule();
    assert_eq!(window.selection_work.pending.len(), 1);
    assert_eq!(window.selection_work.definition_generation, generation);
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("beta")
    );

    let query_generation = window.query_generation;
    window.named_command(Command::EntryRefresh);
    window.named_command(Command::EntryPreviousMatch);
    settle(&mut window);
    assert!(window.query_generation > query_generation);
    assert_eq!(window.selection_work.definition_generation, generation);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
}

#[test]
fn refresh_query_edit_cancels_superseded_match_intent() {
    let mut entries = window();
    entries.query = "al".to_owned();
    entries.input_cursor = 2;
    entries.schedule();
    settle(&mut entries);
    entries.named_command(Command::EntryRefresh);
    assert!(entries.query_key.is_none());
    assert!(entries.refresh.is_some());
    entries.named_command(Command::EntryNextMatch);
    entries.named_command(Command::InputDeleteBackward);
    assert_eq!(entries.query, "a");
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        entries.root().join("alpha")
    );
}

#[test]
fn refresh_definition_changes_cancel_intent_without_a_query_key() {
    struct NarrowingSnapshot(Snapshot);
    impl EntrySnapshot for NarrowingSnapshot {
        fn root(&self) -> &Path {
            self.0.root()
        }
        fn narrows_directories(&self) -> bool {
            true
        }
        fn prepare(
            &self,
            query: &str,
            budget: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.0.prepare(
                query,
                budget,
                selected,
                Some(&crate::test_fixtures::CATALOG),
                permit,
            )
        }
    }
    for change in [
        "projects",
        "scope",
        "occurrences",
        "narrow",
        "parent",
        "paste",
        "revision",
    ] {
        let mut entries = EntryWindow::new(
            &SOURCE,
            Arc::new(NarrowingSnapshot(Snapshot {
                root: PathBuf::from("/refresh-definition"),
                hidden: false,
            })),
            EntryPolicy::default(),
        );
        entries.size = (100, 20);
        entries.schedule();
        settle(&mut entries);
        if change == "revision" {
            entries.command_text(Command::InputSelfInsert, "a");
            settle(&mut entries);
            entries.named_command(Command::EntryNextMatch);
            assert_eq!(
                entries.selected_target().unwrap().0,
                entries.root().join("beta")
            );
            entries.revision += 1;
            entries.schedule();
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                entries.root().join("beta")
            );
            entries.command_text(Command::InputSelfInsert, " ");
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                entries.root().join("alpha")
            );
            continue;
        }
        if change == "parent" {
            assert!(matches!(entries.accept_directory(true), Action::Handled));
            settle(&mut entries);
            assert!(entries.directory_scope.is_some());
        }
        entries.named_command(Command::EntryRefresh);
        assert!(entries.query_key.is_none());
        assert!(entries.refresh.is_some());
        entries.named_command(Command::EntryNextMatch);
        assert_eq!(entries.selection_work.pending.len(), 1);
        match change {
            "projects" => {
                entries.named_command(Command::ZoxideProjects);
            }
            "scope" => {
                entries.named_command(Command::EntryContentScope);
            }
            "occurrences" => {
                entries.named_command(Command::EntryContentView);
            }
            "narrow" => {
                assert!(matches!(entries.accept_directory(true), Action::Handled));
                assert!(entries.directory_scope.is_some());
            }
            "parent" => {
                entries.named_command(Command::EntryParent);
                assert!(entries.directory_scope.is_none());
            }
            "paste" => {
                entries.command_text(Command::InputSelfInsert, "a");
            }
            _ => unreachable!(),
        }
        assert!(entries.selection_work.pending.is_empty(), "{change}");
        settle(&mut entries);
    }
}

#[test]
fn refresh_cursor_only_edit_preserves_current_match_intent() {
    let mut entries = window();
    entries.query = "a".to_owned();
    entries.input_cursor = 1;
    entries.schedule();
    settle(&mut entries);
    entries.named_command(Command::EntryRefresh);
    entries.named_command(Command::EntryNextMatch);
    entries.named_command(Command::InputBackwardChar);
    assert_eq!(entries.input_cursor, 0);
    assert_eq!(entries.selection_work.pending.len(), 1);
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        entries.root().join("beta")
    );
}

#[test]
fn pending_match_order_and_later_accept_survive_publication() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.previewing = false;
    window.query = "a".to_owned();
    window.schedule();
    window.named_command(Command::EntryPreviousMatch);
    window.named_command(Command::EntryNextMatch);
    window.named_command(Command::MenuAccept);
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("beta")
    );
    assert!(window.take_pending_accept(), "RET follows queued movement");
    assert!(!window.take_pending_accept());
}

#[test]
fn relative_movement_does_not_overtake_a_pending_match_intent() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.previewing = false;
    window.presentation = EntryPresentation::Preview;
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    window.query.clear();
    window.schedule();
    settle(&mut window);
    snapshot.release.store(false, Ordering::Relaxed);
    window.query = "a".to_owned();
    window.schedule();
    window.named_command(Command::EntryNextMatch);
    window.named_command(Command::MenuPrevious);
    window.named_command(Command::MenuAccept);
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
    assert!(window.take_pending_accept());
}

#[test]
fn pending_match_intents_are_cancelled_by_new_query_and_bury() {
    use std::sync::atomic::Ordering;
    for bury in [false, true] {
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.query = "a".to_owned();
        window.schedule();
        window.named_command(Command::EntryNextMatch);
        if bury {
            window.named_command(Command::BuryBuffer);
        } else {
            window.query.clear();
            window.schedule();
        }
        assert!(window.selection_work.pending.is_empty());
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
    }
}

#[test]
fn pending_match_backlog_is_bounded_and_warm_enqueue_does_not_allocate() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.previewing = false;
    window.named_command(Command::EntryNextMatch);
    window.clear_selection_intents();
    let (_, allocations) = count_allocations(|| {
        for _ in 0..MAX_PENDING_SELECTION {
            window.named_command(Command::EntryNextMatch);
        }
    });
    assert_eq!(allocations, 0);
    let capacity = window.selection_work.pending.capacity();
    window.named_command(Command::EntryNextMatch);
    assert_eq!(window.selection_work.pending.len(), MAX_PENDING_SELECTION);
    assert_eq!(window.selection_work.pending.capacity(), capacity);
    assert!(window.notice_is_error);
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
}

#[test]
fn completed_query_installs_its_first_projection_in_one_poll() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.previewing = false;
    snapshot.release.store(true, Ordering::Relaxed);
    window.query_job.as_mut().unwrap().wait_ready();
    assert!(window.query_facts.is_none());
    assert!(window.projection.rows.is_empty());
    assert!(window.poll());
    assert!(window.query_job.is_none());
    assert!(
        window.job.is_none(),
        "no second projection worker is needed"
    );
    assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
    assert_eq!(snapshot.projections.load(Ordering::Relaxed), 1);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
    if let Some(job) = window.metadata_job.as_mut() {
        job.wait_ready();
        window.poll();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(!window.poll());
    });
    assert_eq!(allocations, 0);
}

#[test]
fn resizing_pending_and_ready_queries_reuses_prepared_facts() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.size = (54, 10);
    window.schedule();
    assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
    assert!(window.query_job.is_some());
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(
        snapshot.projections.load(Ordering::Relaxed),
        2,
        "the obsolete fused geometry is replaced using the same query facts"
    );
    let before = window.query_facts.as_ref().unwrap().0.clone();
    window.size = (100, 25);
    window.schedule();
    settle(&mut window);
    assert!(Arc::ptr_eq(
        &before,
        &window.query_facts.as_ref().unwrap().0
    ));
    assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
    assert_eq!(snapshot.projections.load(Ordering::Relaxed), 3);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
}

#[test]
fn completed_query_history_reuses_only_matching_bounded_identity() {
    let (mut window, snapshot) = counting_window_with_cache(Some(128));
    snapshot
        .release
        .store(true, std::sync::atomic::Ordering::Relaxed);
    settle(&mut window);
    let key = window.query_key.clone().unwrap();
    let facts = window.query_facts.clone().unwrap();
    let mut history = QueryHistory::default();
    history.admit(
        key.clone(),
        &window.snapshot,
        Instant::now(),
        facts.clone(),
        128,
    );
    assert!(history.exact(&key, &window.snapshot).is_some());

    let same_size_replacement = OwnedSnapshot::new(snapshot);
    assert!(history.exact(&key, &same_size_replacement).is_none());
    let mut changed = key.clone();
    changed.revision += 1;
    assert!(history.exact(&changed, &window.snapshot).is_none());
    changed = key.clone();
    changed.directory_scope = Some("other".into());
    assert!(history.exact(&changed, &window.snapshot).is_none());
    changed = key.clone();
    changed.policy.hidden.toggle();
    assert!(history.exact(&changed, &window.snapshot).is_none());
    changed = key.clone();
    changed.options.occurrences.toggle();
    assert!(history.exact(&changed, &window.snapshot).is_none());

    for index in 0..QUERY_HISTORY_ENTRIES {
        changed = key.clone();
        changed.query.push_str(&index.to_string());
        history.admit(
            changed.clone(),
            &window.snapshot,
            Instant::now(),
            facts.clone(),
            128,
        );
    }
    assert!(history.exact(&key, &window.snapshot).is_none());
    assert!(history.exact(&changed, &window.snapshot).is_some());
    history.admit(
        key.clone(),
        &window.snapshot,
        Instant::now(),
        facts.clone(),
        QUERY_HISTORY_BYTES / 2,
    );
    history.admit(
        changed.clone(),
        &window.snapshot,
        Instant::now(),
        facts.clone(),
        QUERY_HISTORY_BYTES / 2,
    );
    assert!(history.exact(&key, &window.snapshot).is_none());
    assert!(history.exact(&changed, &window.snapshot).is_some());
    history.admit(
        key.clone(),
        &window.snapshot,
        Instant::now(),
        facts,
        QUERY_HISTORY_BYTES,
    );
    assert!(
        history.entries.is_empty(),
        "oversized query must not be retained"
    );
    assert_eq!(history.bytes, 0);
}

#[test]
fn cancelled_intermediate_query_keeps_the_last_completed_base() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window_with_cache(Some(128));
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    let completed = window.query_facts.as_ref().unwrap().0.clone();
    assert_eq!(window.query_history.borrow().entries.len(), 1);
    snapshot.release.store(false, Ordering::Relaxed);
    window.query = "a".to_owned();
    window.schedule();
    let due = Instant::now() + Duration::from_secs(3);
    while snapshot.calls.load(Ordering::Relaxed) < 2 {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    window.query = "alpha".to_owned();
    window.schedule();
    assert!(window.query_job.is_none());
    assert!(window.job.is_some());
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(snapshot.calls.load(Ordering::Relaxed), 2);
    assert!(Arc::ptr_eq(
        &completed,
        &window.query_facts.as_ref().unwrap().0
    ));
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
}

#[test]
fn completed_base_reaches_the_next_query_worker() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window_with_cache(Some(128));
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(snapshot.base_calls.load(Ordering::Relaxed), 0);
    window.query = "beta".to_owned();
    window.schedule();
    settle(&mut window);
    assert_eq!(snapshot.base_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("beta")
    );
}

#[test]
fn directory_query_edits_install_the_same_rows_as_a_fresh_query() {
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("sub")).unwrap();
    // Bodies vary so that each refined content key drops some files.
    let bodies = [
        "text\n",
        "text\npermit\n",
        "texture\npermission\n",
        "perm\n",
    ];
    for name in ["alpha", "alpine", "other"] {
        for index in 0..20 {
            std::fs::write(
                fixture.join(format!("{name}-{index:02}.org")),
                bodies[index % bodies.len()],
            )
            .unwrap();
        }
        std::fs::write(fixture.join("sub").join(format!("{name}.org")), "text\n").unwrap();
    }
    // Content search skips a file past its per-file byte bound, marking each
    // content result partial; refined results must say so too.
    std::fs::write(
        fixture.join("alpha-large.org"),
        "permit\n".repeat(700 * 1024),
    )
    .unwrap();
    // Discovery is still pending, so the first query's base belongs to the
    // incomplete snapshot that publication replaces below.
    let mut window = incomplete_window(&fixture);
    window.presentation = EntryPresentation::Preview;
    window.size = (54, 12);
    /// Compare the installed result with a fresh full query of the same
    /// snapshot, scope and the selection the edit started from.
    fn assert_fresh(window: &EntryWindow, selected: Option<&Path>, label: &str) {
        let permit = WorkerPermit::for_test();
        let fresh = Arc::clone(&window.snapshot)
            .prepare_scoped_query(
                &window.query,
                window.search_options,
                window.directory_scope.as_deref(),
                &permit,
            )
            .unwrap()
            .unwrap()
            .project(
                window.size.1,
                window.size.0,
                selected,
                Some(&crate::test_fixtures::CATALOG),
                &permit,
            )
            .unwrap();
        let rows = |rows: &[EntryRow]| {
            rows.iter()
                .map(|row| {
                    (
                        row.target.clone(),
                        row.matched,
                        row.level,
                        pere_text::strip_ansi(&row.text),
                        row.highlights.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&window.projection.rows), rows(&fresh.rows), "{label}");
        assert_eq!(window.projection.matched, fresh.matched, "{label}");
        assert_eq!(window.projection.partial, fresh.partial, "{label}");
        assert_eq!(window.projection.selected, fresh.selected, "{label}");
        let history = window.query_history.borrow();
        assert!(history.entries.len() <= QUERY_HISTORY_ENTRIES, "{label}");
        assert!(history.bytes <= QUERY_HISTORY_BYTES, "{label}");
    }
    /// Apply one edit and return the previous result's survivor count.
    fn edit(window: &mut EntryWindow, query: &str) -> Option<usize> {
        let selected = window.selected_identity().map(|identity| identity.path);
        let old_candidates = window
            .query_history
            .borrow()
            .entries
            .last()
            .and_then(|entry| entry.value.query().candidate_indices().map(<[u32]>::len));
        window.query = query.to_owned();
        window.schedule();
        settle(window);
        assert_fresh(window, selected.as_deref(), query);
        old_candidates
    }

    edit(&mut window, "al");
    let sender = hold_discovery(&mut window);
    let snapshot = DIRECTORY_SOURCE
        .load(&fixture, EntryPolicy::default(), &WorkerPermit::for_test())
        .unwrap();
    sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
    let selected = window.selected_identity().map(|identity| identity.path);
    let due = Instant::now() + Duration::from_secs(5);
    while !window.snapshot.discovery_complete() {
        window.poll();
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(1));
    }
    settle(&mut window);
    assert_fresh(&window, selected.as_deref(), "discovery publication");

    // Appends, Backspace, mid-query insertion, AND groups, alternatives,
    // negation, simple regex, anchors and content separators.
    for query in ["a", "al", "alp"] {
        edit(&mut window, query);
    }
    // A proved refinement visits only the previous survivors.
    let survivors = edit(&mut window, "alph");
    assert_eq!(
        window
            .query_facts
            .as_ref()
            .unwrap()
            .query()
            .candidate_visits(),
        survivors
    );
    for query in [
        "al", "lph", "alph", "al ph", "al | cho", "!alpha", "!alph", "a.", "a.*", "al$", "al#",
        "al#te", "al#text", "al", "zzz",
    ] {
        edit(&mut window, query);
    }

    // Content keys: a proved refinement of a complete content result
    // searches only the files it matched, and its paths among its survivors.
    let content_files = |window: &EntryWindow| {
        let query: &dyn std::any::Any = window.query_facts.as_ref().unwrap().query();
        let facts = &query
            .downcast_ref::<DirectoryQueryProjection>()
            .unwrap()
            .facts;
        (
            facts.content_candidates().unwrap(),
            facts.content_groups().count(),
        )
    };
    let mut previous = None;
    for (query, refines) in [
        ("#pe", false),
        ("#per", true),
        ("#perm", true),
        ("#permi", true),
        ("#permis", true),
        ("#perm", false),
        ("#perm !mis", true),
        ("al #perm", false),
        ("alp #permi", true),
        ("alp #permit", true),
        ("alp #permitx", true),
        ("alp #permit", false),
        ("#text | permit", false),
        ("#text", true),
        ("#/te.t/", false),
        ("#/te.t/ x", false),
    ] {
        edit(&mut window, query);
        let (searched, matched) = content_files(&window);
        match previous {
            Some(previous) if refines => {
                assert!(
                    searched <= previous,
                    "{query} searched {searched} of {previous}"
                )
            }
            _ => assert!(
                searched > matched || matched == 0,
                "{query} searched {searched}"
            ),
        }
        previous = Some(matched);
    }
    let history = window.query_history.borrow();
    assert!(
        history
            .exact(window.query_key.as_ref().unwrap(), &window.snapshot)
            .is_none(),
        "a content result never stands in for a later identical query"
    );
    drop(history);

    // Whole-file scope and occurrence view narrow the same way.
    let options = window.search_options;
    for (scope, occurrences) in [
        (crate::search_pattern::syntax::MatchScope::File, false),
        (options.scope, true),
    ] {
        window.search_options.scope = scope;
        window.search_options.occurrences = occurrences;
        edit(&mut window, "#pe");
        let mut previous = content_files(&window).1;
        for query in ["#per", "#perm", "#permi"] {
            edit(&mut window, query);
            let (searched, matched) = content_files(&window);
            assert!(searched <= previous, "{query} {scope:?} {occurrences}");
            previous = matched;
        }
    }
    window.search_options = options;

    // A content edit that adds a match: a base older than the retained-preview
    // window is not narrowed from, so the refining key reads every file.
    let newly_matching = fixture.join("other-04.org");
    let lists_newly_matching = |window: &EntryWindow| {
        window.projection.rows.iter().any(|row| {
            row.target
                .as_ref()
                .is_some_and(|target| target.0 == newly_matching)
        })
    };
    let clock = window.clock.inject();
    edit(&mut window, "#perm");
    assert!(!lists_newly_matching(&window));
    std::fs::write(&newly_matching, "permit\n").unwrap();
    *clock.lock().unwrap() +=
        super::super::preview::RETAINED_PREVIEW_AGE + Duration::from_millis(1);
    edit(&mut window, "#permi");
    assert!(lists_newly_matching(&window));

    // Within the window, a base from an ended search session is not narrowed
    // from either: clearing the query mid-burst starts a new listing.
    let newly_matching = fixture.join("other-08.org");
    std::fs::write(&newly_matching, "permit\n").unwrap();
    let selected = window.selected_identity().map(|identity| identity.path);
    window.query = String::new();
    window.schedule();
    window.query = "#permit".to_owned();
    window.schedule();
    settle(&mut window);
    assert_fresh(&window, selected.as_deref(), "new session");
    assert!(lists_newly_matching(&window));

    // A root change searches the new scope and narrows within it.
    window.directory_scope = Some(fixture.join("sub"));
    for query in ["al", "alp", "alph"] {
        edit(&mut window, query);
    }
    window.directory_scope = None;
    edit(&mut window, "alp");

    // A same-size replacement: renaming one file keeps the entry count, and
    // the refreshed snapshot must not reuse indices from the old one.
    std::fs::rename(fixture.join("other-00.org"), fixture.join("alpha-99.org")).unwrap();
    window.refresh(window.refresh_policy);
    settle(&mut window);
    edit(&mut window, "alph");
    assert!(window.projection.rows.iter().any(|row| {
        row.target
            .as_ref()
            .is_some_and(|target| target.0.ends_with("alpha-99.org"))
    }));

    // Fast typing cancels intermediate jobs; the installed result still
    // equals a fresh search and only the last completed query is retained.
    let selected = window.selected_identity().map(|identity| identity.path);
    for query in ["a", "al", "alp", "alph", "alpha"] {
        window.query = query.to_owned();
        window.schedule();
    }
    settle(&mut window);
    assert_fresh(&window, selected.as_deref(), "burst");
    let history = window.query_history.borrow();
    assert_eq!(history.entries.len(), 1);
    assert_eq!(history.entries[0].key.query, "alpha");
    assert!(history.bytes > 0 && history.bytes <= QUERY_HISTORY_BYTES);
}

#[test]
fn completed_query_history_invalidates_on_domain_and_source_changes() {
    use std::sync::atomic::Ordering;
    for change in [
        "options",
        "scope",
        "refresh",
        "peer refresh",
        "attach",
        "revision",
        "feedback",
    ] {
        let (mut window, snapshot) = counting_window_with_cache(Some(128));
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(window.query_history.borrow().entries.len(), 1, "{change}");
        match change {
            "options" => {
                window.search_options.occurrences = true;
                window.schedule();
            }
            "scope" => {
                window.directory_scope = Some(snapshot.root.join("other"));
                window.schedule();
            }
            "refresh" => window.refresh(window.refresh_policy),
            "attach" => {
                let peer = window.attached();
                assert!(peer.query_facts.is_some());
            }
            "revision" | "feedback" | "peer refresh" => {
                {
                    let mut shared = window.buffer.current.lock().unwrap();
                    if change == "revision" {
                        shared.revision += 1;
                        shared.snapshot = OwnedSnapshot::new(snapshot.clone());
                    } else if change == "feedback" {
                        shared.source_feedback = Some(Arc::new(SourceFeedback::RefreshError(
                            "retained refresh failed".to_owned(),
                        )));
                    } else {
                        shared.refresh_generation += 1;
                    }
                }
                window.buffer.generation.fetch_add(1, Ordering::Release);
                window.adopt_buffer_revision();
            }
            _ => unreachable!(),
        }
        assert!(window.query_history.borrow().entries.is_empty(), "{change}");
    }
}
#[test]
fn pending_relative_movement_carries_identity_without_restarting_query() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    window.presentation = EntryPresentation::Preview;
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    window.query.clear();
    window.schedule();
    settle(&mut window);
    let alpha = snapshot.root.join("alpha");
    let beta = snapshot.root.join("beta");
    let alpha_index = window
        .selectable
        .iter()
        .position(|row| {
            window.projection.rows[*row]
                .target
                .as_ref()
                .is_some_and(|target| target.0 == alpha)
        })
        .unwrap();
    let beta_index = window
        .selectable
        .iter()
        .position(|row| {
            window.projection.rows[*row]
                .target
                .as_ref()
                .is_some_and(|target| target.0 == beta)
        })
        .unwrap();
    window.select_index(alpha_index);
    let queries = snapshot.calls.load(Ordering::Relaxed);
    let projections = snapshot.projections.load(Ordering::Relaxed);
    snapshot.release.store(false, Ordering::Relaxed);
    window.query = "a".to_owned();
    window.schedule();
    let captured_generation = window.projection_generation;
    // MenuNext is shared by keyboard movement and the entry wheel route.
    window.named_command(Command::MenuNext);
    window.named_command(Command::MenuNext);
    assert_eq!(window.selected, beta_index);
    assert_eq!(
        window.projection_generation, captured_generation,
        "movement must not supersede the pending query projection"
    );
    assert!(window.query_job.is_some());
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    assert_eq!(window.selected_target().unwrap().0, beta);
    assert_eq!(
        snapshot.calls.load(Ordering::Relaxed),
        queries + 1,
        "retained-row selection does not repeat the query"
    );
    assert_eq!(
        snapshot.projections.load(Ordering::Relaxed),
        projections + 1,
        "the original projection installs with the carried selection identity"
    );
}

#[test]
fn changed_domain_movement_precedes_deferred_acceptance() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct DomainSnapshot {
        root: PathBuf,
        release: Arc<AtomicBool>,
    }
    impl EntrySnapshot for DomainSnapshot {
        fn root(&self) -> &Path {
            &self.root
        }
        fn narrows_directories(&self) -> bool {
            true
        }
        fn prepare(
            &self,
            _: &str,
            _: usize,
            _: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            _: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            unreachable!("query capability owns preparation")
        }
        fn prepare_query(
            self: Arc<Self>,
            _: &str,
            options: EntrySearchOptions,
            permit: &WorkerPermit,
        ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
            while options.projects_only && !self.release.load(Ordering::Relaxed) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Some(Arc::new(DomainQuery {
                root: self.root.clone(),
                projects_only: options.projects_only,
            })))
        }
    }
    struct DomainQuery {
        root: PathBuf,
        projects_only: bool,
    }
    impl EntryQuery for DomainQuery {
        fn project(
            &self,
            _: usize,
            _: usize,
            selected: Option<&Path>,
            _catalog: Option<&pere_core::mode::Catalog>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            permit.check()?;
            let names: &[&str] = if self.projects_only {
                &["first-project", "last-project"]
            } else {
                &[
                    "nonproject-a",
                    "first-project",
                    "nonproject-b",
                    "last-project",
                    "nonproject-z",
                ]
            };
            let rows: Vec<_> = names
                .iter()
                .map(|name| EntryRow {
                    entry: None,
                    selects: RowSelects::Nothing,
                    link: None,
                    hit_line_column: None,
                    candidate: None,
                    text: (*name).to_owned(),
                    highlights: Vec::new(),
                    level: 0,
                    matched: true,
                    target: Some((self.root.join(name), true)),
                    location: None,
                })
                .collect();
            let selected = selected
                .filter(|path| {
                    rows.iter()
                        .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
                })
                .map(Path::to_owned);
            Ok(EntryProjection {
                segments: Vec::new(),
                keyboard_start_row: 0,
                match_face: crate::faces::SEARCH_MATCH,
                matched: rows.len(),
                rows,
                partial: false,
                overflow: false,
                selected,
            })
        }
    }
    for movement in [Command::SelectionEnd, Command::MenuNext] {
        let release = Arc::new(AtomicBool::new(false));
        let root = PathBuf::from("/domain-intent");
        let mut window = EntryWindow::new(
            &SOURCE,
            Arc::new(DomainSnapshot {
                root: root.clone(),
                release: release.clone(),
            }),
            EntryPolicy::default(),
        );
        window.presentation = EntryPresentation::Preview;
        window.size = (100, 20);
        window.schedule();
        settle(&mut window);
        window.named_command(Command::ZoxideProjects);
        assert!(window.query_job.is_some());
        window.named_command(movement);
        assert!(matches!(
            window.named_command(Command::MenuAccept),
            Action::Handled
        ));
        assert!(window.pending_accept);
        release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert!(window.take_pending_accept());
        assert!(!window.take_pending_accept());
        let Action::EnterDirectory(destination) = window.named_command(Command::MenuAccept) else {
            panic!("deferred acceptance did not choose a directory");
        };
        assert_eq!(destination, root.join("last-project"), "{movement:?}");
    }
}

#[test]
fn attached_pending_query_can_prepare_and_replaced_query_cancels() {
    use std::sync::atomic::Ordering;
    let (mut window, snapshot) = counting_window();
    let mut attached = window.attached();
    attached.size = (54, 20);
    attached.schedule();
    assert!(attached.query_job.is_some());
    window.query = "beta".to_owned();
    window.schedule();
    snapshot.release.store(true, Ordering::Relaxed);
    settle(&mut window);
    settle(&mut attached);
    assert_eq!(
        window.selected_target().unwrap().0,
        snapshot.root.join("beta")
    );
    assert_eq!(
        attached.selected_target().unwrap().0,
        snapshot.root.join("alpha")
    );
    // Cancellation publication, not the worker's completion order, decides
    // which query the original window may show.
    assert_eq!(window.query_key.as_ref().unwrap().query, "beta");
}
fn opened_location(opened: &OwnedBuffer) -> super::super::buffer::PointPlace {
    use super::super::buffer::StorePoint;
    match &**opened {
        Buffer::Source(view) => view.point_place().unwrap(),
        Buffer::Document(document) => document.app.point_place().unwrap(),
    }
}
#[test]
fn content_query_placement_tracks_prepared_syntax_and_refits_shared_preview() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("hash#hit.rs"), "// needle\n").unwrap();
    let mut entries = fixture.entries();
    let app = App::new("* Origin\n", &fixture.join("start.org"), 120, 30);
    let layout = app.frame_layout();
    entries.fit(layout);
    settle(&mut entries);
    for query in ["#", "# needle", "hash # needle", "hash\\#hit", "/#/", "[#]"] {
        entries.query = query.to_owned();
        entries.schedule();
        settle(&mut entries);
        let facts = entries.query_facts.as_ref().unwrap().0.clone();
        entries.fit(layout);
        let pair = entries.allocations(layout);
        let above = matches!(query, "#" | "# needle" | "hash # needle");
        assert_eq!(
            pair.preview.width == layout.rects.body.width,
            above,
            "{query}"
        );
        if above {
            assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
        } else {
            assert_eq!(pair.preview.y, pair.entries.y);
            assert!(pair.preview.x > pair.entries.x);
        }
        settle(&mut entries);
        assert!(Arc::ptr_eq(
            &facts,
            &entries.query_facts.as_ref().unwrap().0
        ));
    }
    // Pending replacement retains the last fitted policy, without re-parsing.
    entries.query = "# needle".to_owned();
    entries.schedule();
    settle(&mut entries);
    entries.fit(layout);
    let mut attached = entries.attached();
    attached.fit(layout);
    assert_eq!(attached.preview_placement, EntryPreviewPlacement::Above);
    entries.query = "hash".to_owned();
    entries.schedule();
    entries.fit(layout);
    assert_eq!(entries.preview_placement, EntryPreviewPlacement::Above);
    settle(&mut entries);
    entries.fit(layout);
    assert_eq!(entries.preview_placement, EntryPreviewPlacement::Responsive);
}

#[test]
fn occurrence_view_preserves_locations_through_resize_and_opens_selected_line() {
    let fixture = FileFixture::new();
    let path = fixture.join("hit.rs");
    std::fs::write(
        &path,
        "// needle needle FIRST\n// other\n// needle SECOND\n",
    )
    .unwrap();
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    entries.query = "hit.rs # needle".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 1);
    entries.command(Command::EntryContentView, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 2);
    assert_eq!(entries.projection.rows.len(), 3);
    assert!(!entries.projection.rows[0].matched);
    assert!(entries.projection.rows[0].target.is_some());
    assert_eq!(
        entries.selected_identity().unwrap().location.unwrap().byte,
        3
    );
    entries.command(Command::EntryNextMatch, key(KeyCode::Null));
    settle(&mut entries);
    let second = entries.selected_identity().unwrap().location.unwrap();
    assert_eq!(second.byte, 35);
    entries.size = (54, 20);
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.selected_identity().unwrap().location, Some(second));
    entries.command(Command::MenuAccept, key(KeyCode::Enter));
    settle(&mut entries);
    let (_, opened) = entries.take_accept(54, 20).unwrap();
    assert_eq!(opened_location(&opened).line, 3);
}

#[test]
fn occurrence_view_toggle_keeps_query_scope_and_filename_only_tree() {
    let fixture = FileFixture::new();
    std::fs::write(
        fixture.join("split.rs"),
        "// alpha\n// beta\n// alpha beta\n",
    )
    .unwrap();
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    entries.query = "split.rs # alpha beta".to_owned();
    entries.schedule();
    settle(&mut entries);
    entries.command(Command::EntryContentView, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 1);
    entries.command(Command::EntryContentScope, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 3);
    assert!(entries.notice.contains("whole-file content"));
    assert!(!entries.projection.rows[0].highlights.is_empty());
    entries.query = "split.rs # !absent".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 1);
    assert_eq!(entries.projection.rows.len(), 1);
    assert!(entries.projection.rows[0].matched);
    assert_eq!(
        entries.selected_identity().unwrap().location.unwrap().byte,
        0
    );
    entries.query = "split.rs # alpha beta".to_owned();
    entries.schedule();
    settle(&mut entries);
    entries.command(Command::EntryContentView, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.query, "split.rs # alpha beta");
    assert_eq!(
        entries.search_options.scope,
        crate::search_pattern::syntax::MatchScope::File
    );
    assert_eq!(entries.projection.matched, 1);
    entries.query = "split.rs".to_owned();
    entries.schedule();
    settle(&mut entries);
    let text: Vec<_> = entries
        .projection
        .rows
        .iter()
        .map(|row| row.text.clone())
        .collect();
    entries.command(Command::EntryContentView, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(
        text,
        entries
            .projection
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        entries
            .query_facts
            .as_ref()
            .unwrap()
            .preview_search()
            .is_none()
    );
}

#[test]
fn directory_content_scope_and_preview_acceptance_share_the_normal_loader() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("hit.rs"), "// intro\nfn alpha_beta() {}\n").unwrap();
    std::fs::write(fixture.join("split.rs"), "// alpha\n// beta\n").unwrap();
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    entries.query = "# alpha beta".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 1);
    assert_eq!(entries.selected_target().unwrap().0, fixture.join("hit.rs"));
    entries.command(Command::MenuAccept, key(KeyCode::Enter));
    settle(&mut entries);
    let (path, opened) = entries
        .take_accept(100, 30)
        .expect("shared preview accepted");
    assert_eq!(path.0, fixture.join("hit.rs"));
    let location = opened_location(&opened);
    assert_eq!(location.line, 2);
    let mut attached = entries.attached();
    attached.size = (54, 20);
    attached.schedule();
    settle(&mut attached);
    entries.command(Command::EntryContentScope, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 2);
    assert_eq!(attached.projection.matched, 1);
    assert_eq!(
        attached.search_options.scope,
        crate::search_pattern::syntax::MatchScope::Line
    );
    assert!(entries.notice.contains("whole-file"));
    entries.command(Command::EntryContentScope, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 1);
}
#[test]
fn content_preview_locations_survive_mode_loading_and_phone_resize() {
    for extension in ["rs", "org", "md"] {
        let fixture = FileFixture::new();
        let path = fixture.join(format!("hit.{extension}"));
        let heading = match extension {
            "org" => "* Heading\n",
            "md" => "# Heading\n",
            _ => "// Heading\n",
        };
        let text = format!("{heading}{}\n界needle\n", "earlier line\n\n".repeat(20));
        std::fs::write(&path, &text).unwrap();
        let expected = text[..text.find("needle").unwrap()]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        let mut entries = fixture.entries();
        entries.size = (100, 30);
        entries.preview_rect = Rect {
            x: 50,
            y: 1,
            width: 50,
            height: 20,
        };
        entries.query = "# needle".to_owned();
        entries.schedule();
        settle(&mut entries);
        let facts = entries.query_facts.as_ref().unwrap().0.clone();
        entries.size = (54, 10);
        entries.preview_rect = Rect {
            x: 0,
            y: 1,
            width: 54,
            height: 14,
        };
        entries.preview.resize(54, 14);
        entries.schedule();
        settle(&mut entries);
        assert!(Arc::ptr_eq(
            &facts,
            &entries.query_facts.as_ref().unwrap().0
        ));
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        settle(&mut entries);
        let (_, opened) = entries.take_accept(54, 30).unwrap();
        assert_eq!(opened_location(&opened).line, expected, "{extension}");
    }
}

#[test]
fn content_query_edits_share_the_search_session_listing() {
    let fixture = FileFixture::new();
    std::fs::write(fixture.join("another.org"), "Preview body\n").unwrap();
    let mut entries = fixture.entries();
    entries.previewing = false;
    entries.size = (54, 15);
    entries.query = "#Pre".to_owned();
    entries.schedule();
    let session = entries.query_session.as_ref().unwrap().data.clone();
    let listing_runs = entries.query_session.as_ref().unwrap().listing_runs.clone();
    entries.query = "#Prev".to_owned();
    entries.schedule();
    assert!(Arc::ptr_eq(
        &session,
        &entries.query_session.as_ref().unwrap().data
    ));
    settle(&mut entries);
    assert_eq!(entries.projection.matched, 2);
    assert_eq!(listing_runs.load(std::sync::atomic::Ordering::Relaxed), 1);
    entries.query = "#Pre".to_owned();
    entries.schedule();
    settle(&mut entries);
    assert!(Arc::ptr_eq(
        &session,
        &entries.query_session.as_ref().unwrap().data
    ));
    assert_eq!(listing_runs.load(std::sync::atomic::Ordering::Relaxed), 1);
    entries.directory_scope = Some(fixture.join("scope"));
    entries.schedule();
    let scoped = entries.query_session.as_ref().unwrap().data.clone();
    assert!(!Arc::ptr_eq(&session, &scoped));
    entries.refresh_policy.hidden = true;
    entries.schedule();
    assert!(!Arc::ptr_eq(
        &scoped,
        &entries.query_session.as_ref().unwrap().data
    ));
    entries.query.clear();
    entries.schedule();
    assert!(entries.query_session.is_none());
    entries.query = "#Preview".to_owned();
    entries.schedule();
    assert!(!Arc::ptr_eq(
        &session,
        &entries.query_session.as_ref().unwrap().data
    ));
    settle(&mut entries);
}

#[test]
fn entry_preview_uses_retained_subtree_and_falls_back_for_other_sources() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountSource(AtomicUsize);
    impl EntrySource for CountSource {
        fn reuse_preview_facts(&self) -> bool {
            true
        }
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            DIRECTORY_SOURCE.load(root, policy, permit)
        }
        fn load_preview(
            &self,
            root: &Path,
            policy: EntryPolicy,
            rows: usize,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            DIRECTORY_SOURCE.load_preview(root, policy, rows, permit)
        }
    }
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("child")).unwrap();
    std::fs::write(fixture.join("child/file.org"), "body").unwrap();
    for index in 0..12 {
        let nested = fixture.join(format!("child/d{index:02}"));
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("file.org"), "body").unwrap();
    }
    let permit = WorkerPermit::for_test();
    let source = Box::leak(Box::new(CountSource(AtomicUsize::new(0))));
    let snapshot = source
        .load(&fixture, EntryPolicy::default(), &permit)
        .unwrap();
    let root = fixture.join("child");
    let request = Request {
        registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
        target: fixture.target(),
        width: 54,
        height: 3,
        picker: super::super::buffer::PickerRows {
            rows: 3,
            contents_only: true,
            current_line: false,
        },
    };
    let mut preparation = EntryPreparation {
        source,
        mode: &crate::mode::DIRECTORY_MODE,
        root,
        policy: EntryPolicy::default(),
        revision: 0,
        snapshot: OwnedSnapshot::new(snapshot),
    };
    let mut buffer = preparation.prepare(&permit, &request).unwrap();
    assert_eq!(source.0.load(Ordering::Relaxed), 0);
    let Buffer::Document(document) = &mut buffer else {
        panic!("entry preview")
    };
    let entries = document.app.entries.as_mut().unwrap();
    entries.size = (54, 30);
    assert!(entries.load_preview_for_height());
    settle(entries);
    assert_eq!(source.0.load(Ordering::Relaxed), 0);
    preparation.snapshot = OwnedSnapshot::new(Arc::new(Snapshot {
        root: fixture.path.clone(),
        hidden: false,
    }));
    preparation.prepare(&permit, &request).unwrap();
    assert_eq!(source.0.load(Ordering::Relaxed), 1);
}

#[test]
fn shared_filter_narrowing_allocations_do_not_grow_per_candidate() {
    let run = |count| {
        let mut history = FilterHistory::default();
        let mut matches = Vec::with_capacity(count);
        history.filter(
            "a",
            crate::search_pattern::QueryOptions::default(),
            false,
            &mut matches,
            0..count,
            |_, matcher| matcher.matches("abc"),
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            history.filter(
                "ab",
                crate::search_pattern::QueryOptions::default(),
                false,
                &mut matches,
                0..count,
                |_, matcher| matcher.matches("abc"),
            );
        });
        assert_eq!(matches.len(), count);
        allocations
    };
    assert_eq!(run(16), run(4096));
}

#[test]
fn first_directory_search_key_lays_the_listing_out_once() {
    let fixture = FileFixture::new();
    std::fs::create_dir_all(fixture.join("sub")).unwrap();
    for name in ["alpha", "beta"] {
        std::fs::write(fixture.join(format!("{name}.org")), "text\n").unwrap();
        std::fs::write(fixture.join("sub").join(format!("{name}.org")), "text\n").unwrap();
    }
    for width in [100, 54] {
        let layout = App::new("* Owner\n", &fixture.join("owner.org"), width, 30).frame_layout();
        let mut entries = fixture.entries();
        // An `x d` opening focuses the root, which shows no preview.
        entries.preferred_target = Some(EntryIdentity {
            path: fixture.path.clone(),
            location: None,
            matched: false,
        });
        entries.fit(layout);
        settle(&mut entries);
        assert_eq!(entries.selected_target().unwrap().0, fixture.path);
        // The first key selects a file and so adds its preview; clearing the
        // query returns to the root and removes it.
        for (query, selected) in [("a", fixture.join("alpha.org")), ("", fixture.path.clone())] {
            let before = entries.layouts_started;
            let size = entries.size;
            if query.is_empty() {
                entries.command(Command::InputDeleteBackward, key(KeyCode::Backspace));
            } else {
                entries.command(Command::InputSelfInsert, key(KeyCode::Char('a')));
            }
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap().0,
                selected,
                "{width} {query:?}"
            );
            assert_eq!(entries.layouts_started - before, 1, "{width} {query:?}");
            // The one layout used the allocation of the selection it made.
            let entries_rect = entries.allocations(layout).entries;
            assert_eq!(entries.size, (entries_rect.width, entries_rect.height));
            assert_ne!(entries.size, size, "the preview moved: {width} {query:?}");
        }
    }
}

fn listed_paths(entries: &EntryWindow) -> Vec<String> {
    entries
        .projection
        .rows
        .iter()
        .filter_map(|row| row.target.as_ref())
        .filter(|(path, _)| path != entries.root())
        .map(|(path, directory)| {
            let name = path.strip_prefix(entries.root()).unwrap().display();
            if *directory {
                format!("{name}/")
            } else {
                name.to_string()
            }
        })
        .collect()
}

fn pick_options(types: crate::pick::Types) -> crate::pick::Options {
    crate::pick::Options {
        single: false,
        format: crate::pick::Format::Text,
        types,
        invocation_cwd: PathBuf::new(),
        initial_query: String::new(),
        resume: None,
    }
}

#[test]
fn pick_types_directory_lists_no_files_and_c_t_cycles_entry_kinds() {
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join("sub")).unwrap();
    std::fs::write(fixture.join("sub/inner.txt"), "inner\n").unwrap();
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    assert_eq!(entries.pick_lighter, "");
    entries.configure_pick(&pick_options(crate::pick::Types::DIRECTORY), None);
    settle(&mut entries);
    assert_eq!(entries.pick_lighter, "Pick: directory");
    assert_eq!(listed_paths(&entries), ["sub/"]);
    assert_eq!(entries.minibuffer_prompt().unwrap().label, "Directories: ");

    // Directories -> Mixed keeps the query and lists both kinds.
    entries.query = "sub".to_owned();
    entries.input_cursor = 3;
    entries.schedule();
    settle(&mut entries);
    entries.command(Command::EntryCycleKinds, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.query, "sub");
    assert_eq!(entries.minibuffer_prompt().unwrap().label, "Search: ");
    assert_eq!(listed_paths(&entries), ["sub/", "sub/inner.txt"]);

    // Mixed -> Files: the directory stays as a context row above its file.
    entries.command(Command::EntryCycleKinds, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(entries.minibuffer_prompt().unwrap().label, "Files: ");
    assert_eq!(entries.query, "sub");
    let rows = entries.projection.rows.iter().filter(|row| row.matched);
    assert!(
        rows.clone()
            .all(|row| row.target.as_ref().is_some_and(|(_, directory)| !directory))
    );
    assert!(listed_paths(&entries).contains(&"sub/".to_owned()));

    // Files -> Directories again.
    entries.command(Command::EntryCycleKinds, key(KeyCode::Null));
    settle(&mut entries);
    assert_eq!(listed_paths(&entries), ["sub/"]);
}

/// After `M-p` ends a pick, the listing shows its exit hint as it shows the
/// match count, while the query is empty; a query's count replaces it.
#[test]
fn ended_pick_shows_its_hint_in_the_match_count_place() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.size = (100, 30);
    entries.configure_pick(&pick_options(crate::pick::Types::DEFAULT), None);
    settle(&mut entries);
    entries.end_pick("hint text");
    assert_eq!(entries.pick_lighter, "");
    let notice = entries.minibuffer_notice().unwrap();
    assert_eq!(notice.text, "hint text");
    assert_eq!(notice.face, crate::faces::DIRECTORY_SEARCH_COUNT);
    entries.query = "a".to_owned();
    entries.input_cursor = 1;
    entries.schedule();
    settle(&mut entries);
    assert_ne!(
        entries.minibuffer_notice().map(|notice| notice.text),
        Some("hint text")
    );
}

#[test]
fn entry_kinds_start_from_the_pick_types() {
    use crate::entry_source::EntryKinds;
    use crate::pick::Types;
    let both = Types::FILE.union(Types::DIRECTORY);
    assert_eq!(Types::DIRECTORY.entry_kinds(), EntryKinds::Directories);
    assert_eq!(Types::FILE.entry_kinds(), EntryKinds::Files);
    assert_eq!(Types::LOCATION.entry_kinds(), EntryKinds::Files);
    assert_eq!(both.entry_kinds(), EntryKinds::Mixed);
    assert_eq!(Types::DEFAULT.entry_kinds(), EntryKinds::Mixed);
    assert_eq!(Types::PATHS.entry_kinds(), EntryKinds::Mixed);
}

/// A directory listing of `count` files and its unfiltered projection.
fn flat_listing(count: usize) -> (FixtureDir, EntryWindow) {
    let fixture = FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    for index in 0..count {
        std::fs::write(
            fixture.path().join(format!("file-{index:04}.txt")),
            "text\n",
        )
        .unwrap();
    }
    std::fs::create_dir(fixture.path().join("sub")).unwrap();
    let permit = WorkerPermit::for_test();
    let facts = crate::directory::Facts::scan(
        fixture.path(),
        crate::directory::Policy::default(),
        crate::directory::Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let projection = EntrySnapshot::prepare(
        &facts,
        "",
        count + 2,
        None,
        Some(&crate::test_fixtures::CATALOG),
        &permit,
    )
    .unwrap();
    let mut window = EntryWindow::new(&DIRECTORY_SOURCE, Arc::new(facts), EntryPolicy::default());
    window.projection = projection;
    (fixture, window)
}

/// Selected rows are marked through the listing's overlay, rebuilt only
/// when the collection changes: projecting rows never builds a selection
/// record, the status refresh does no per-row work, and drawing a listing
/// with selections reads the marks of the painted rows without allocating.
#[test]
fn listing_selection_marks_allocate_nothing_per_row() {
    let mut rebuilds = Vec::new();
    for count in [64, 256] {
        let (fixture, mut window) = flat_listing(count);
        assert!(
            window
                .projection
                .rows
                .iter()
                .all(|row| row.candidate.is_none())
        );
        let mut session = crate::tui::selection::SelectionSession::new();
        for index in (0..count).step_by(8) {
            let path = fixture.path().join(format!("file-{index:04}.txt"));
            let candidate = crate::directory::candidate_for(path, None, String::new());
            session
                .collect(candidate, crate::tui::selection::Captured::bare())
                .unwrap();
        }
        window.collection = Some(session.snapshot());
        let ((), cold) = count_allocations(|| window.refresh_selection_status());
        rebuilds.push((count, cold));
        let marked = (0..window.projection.rows.len())
            .filter(|row| window.row_gutter(*row).background.is_some())
            .count();
        assert_eq!(marked, count / 8);
        assert_eq!(
            window.collection_status,
            selection::collection_status(count / 8, count / 8)
        );
        let ((), warm) = count_allocations(|| window.refresh_selection_status());
        assert_eq!(warm, 0, "a warm refresh allocates nothing at {count} rows");
        // Drawing reads the marks of the painted rows only, with no allocation.
        let layout = FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest::default(),
            1,
        );
        window.previewing = false;
        window.fit(layout);
        let mut canvas = Canvas::new(100, 30);
        let mut draw = || {
            canvas.begin_frame(100, 30);
            window.draw(&mut canvas, layout).unwrap();
        };
        draw();
        let ((), drawn) = count_allocations(|| {
            for _ in 0..10 {
                draw();
            }
        });
        assert_eq!(drawn, 0, "drawing marked rows allocates at {count} rows");
    }
    // The cold rebuild scales with the selections (one in eight rows), not
    // with the rows: four times the rows may cost at most four times the
    // selections' allocations plus the status line.
    let (small, large) = (rebuilds[0].1, rebuilds[1].1);
    assert!(large <= small * 4 + 8, "{rebuilds:?}");
}

/// Under `--types directory`, selecting a file row collects the file's
/// directory.
#[test]
fn directory_only_pick_collects_a_files_directory() {
    let (fixture, mut window) = flat_listing(2);
    window.pick_types = Some(crate::pick::Types::DIRECTORY);
    let mut session = crate::tui::selection::SelectionSession::new();
    window.selectable = (0..window.projection.rows.len()).collect();
    window.selected = window
        .projection
        .rows
        .iter()
        .position(|row| {
            row.target
                .as_ref()
                .is_some_and(|(path, _)| path.ends_with("file-0001.txt"))
        })
        .unwrap();
    assert!(window.selection_command(Command::SelectionDwim, Some(&mut session)));
    assert_eq!(window.collection_error, None);
    let directory = crate::selection::Target::Directory(fixture.path().to_owned());
    assert_eq!(session.members().len(), 1);
    assert_eq!(session.members()[0].target, directory);
}

/// Tab (selection-dwim) builds the focused row's record only when it is
/// selected: a file row its file, a directory row its directory.
#[test]
fn tab_selects_file_and_directory_rows_from_their_targets() {
    let (fixture, mut window) = flat_listing(3);
    let mut session = crate::tui::selection::SelectionSession::new();
    window.collection = Some(session.snapshot());
    let row_of = |window: &EntryWindow, name: &str| {
        window
            .projection
            .rows
            .iter()
            .position(|row| {
                row.target
                    .as_ref()
                    .is_some_and(|(path, _)| path.ends_with(name))
            })
            .unwrap()
    };
    for (name, kind) in [("file-0001.txt", 1), ("sub", 2)] {
        let row = row_of(&window, name);
        window.selectable = (0..window.projection.rows.len()).collect();
        window.selected = row;
        let candidate = window.focused_candidate().unwrap();
        assert_eq!(candidate.target.kind(), kind, "{name}");
        assert_eq!(candidate.target.path(), fixture.path().join(name));
        session
            .toggle(candidate, crate::tui::selection::Captured::bare())
            .unwrap();
    }
    // A content-search hit row selects its position.
    let path = fixture.path().join("file-0002.txt");
    let stamp = crate::resource::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
    window.projection.rows.push(EntryRow {
        entry: window.snapshot.entry_at(&path),
        selects: RowSelects::Location,
        link: None,
        hit_line_column: Some((1, 3)),
        candidate: None,
        text: String::new(),
        highlights: Vec::new(),
        level: 1,
        matched: true,
        target: Some((path.clone(), false)),
        location: Some(SourceHint { stamp, byte: 2 }),
    });
    window.selectable = (0..window.projection.rows.len()).collect();
    window.selected = window.projection.rows.len() - 1;
    let hit = window.focused_candidate().unwrap();
    assert_eq!(hit.target.byte(), Some(2));
    assert!(hit.label.ends_with(":1:3"), "{}", hit.label);
    // The selection keeps the hit's line and column for the session result.
    let (_, captured) = window.focused_selection().unwrap();
    assert_eq!(captured.line_column, Some((1, 3)));
    session
        .toggle(hit, crate::tui::selection::Captured::bare())
        .unwrap();
    assert_eq!(session.len(), 3);
    window.collection = Some(session.snapshot());
    window.refresh_selection_status();
    let last = window.projection.rows.len() - 1;
    assert!(window.row_gutter(last).background.is_some());
    // Without a content query the position has no row of its own, so it
    // counts as not listed while its file and the directory do.
    assert_eq!(window.collection_status, selection::collection_status(3, 2));
    // The file row of the same file is not the position.
    let file_row = row_of(&window, "file-0002.txt");
    assert!(window.row_gutter(file_row).background.is_none());
    for name in ["file-0001.txt", "sub"] {
        let row = row_of(&window, name);
        assert!(window.row_gutter(row).background.is_some(), "{name}");
    }
}

#[test]
fn directory_preview_keeps_forty_percent_allocation() {
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.show_root_preview();
    let layout = App::new("* Origin\n", &fixture.join("origin.org"), 100, 30).frame_layout();
    entries.fit(layout);
    settle(&mut entries);
    assert_eq!(
        entries.allocations(layout).entries.width,
        layout.rects.body.width / 5 * 2
    );
    assert_eq!(entries.size.0, entries.allocations(layout).entries.width);
}

#[test]
fn pending_query_width_does_not_reallocate_installed_rows() {
    struct WidthQuery;
    impl EntryQuery for WidthQuery {
        fn desired_listing_width(&self) -> usize {
            90
        }
        fn project(
            &self,
            _: usize,
            _: usize,
            _: Option<&Path>,
            _: Option<&pere_core::mode::Catalog>,
            _: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            unreachable!("the retained query has not projected yet")
        }
    }
    let fixture = FileFixture::new();
    let mut entries = fixture.entries();
    entries.show_root_preview();
    let layout = App::new("* Origin\n", &fixture.join("origin.org"), 100, 30).frame_layout();
    entries.fit(layout);
    settle(&mut entries);
    let original = entries.allocations(layout).entries.width;
    assert_eq!(original, 40);
    // An exact query-history hit replaces facts before its projection arrives.
    entries.query_facts = Some(OwnedQuery::new(Arc::new(WidthQuery)));
    entries.dirty |= ENTRY_GEOMETRY;
    entries.fit(layout);
    assert_eq!(entries.allocations(layout).entries.width, original);
    assert_eq!(entries.size.0, original);
}

#[test]
fn query_refinement_upgrades_to_disjoint_match_and_resize_keeps_manual_cursor() {
    let fixture = FileFixture::new();
    for rel in [
        "dot_config/nushell/sway.nu",
        "dot_config/sway/bar-select",
        "dot_config/sway/config",
    ] {
        let path = fixture.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "set $mod Mod4\n").unwrap();
    }
    let mut entries = fixture.entries();
    let wide = App::new("* Origin\n", &fixture.join("origin.org"), 100, 30).frame_layout();
    let narrow = App::new("* Origin\n", &fixture.join("origin.org"), 54, 30).frame_layout();
    entries.fit(wide);
    settle(&mut entries);

    // 1. Type `conf sway`: selects `dot_config/sway/`.
    for ch in "conf sway".chars() {
        entries.command(
            Command::InputSelfInsert,
            KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
        );
    }
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        fixture.join("dot_config/sway")
    );

    // 2. Refine to `conf sway config`: upgrades selection to `dot_config/sway/config`
    //    while keeping `dot_config/sway/` and `bar-select` visible.
    for ch in " config".chars() {
        entries.command(
            Command::InputSelfInsert,
            KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
        );
    }
    settle(&mut entries);
    assert_eq!(
        entries.selected_target().unwrap().0,
        fixture.join("dot_config/sway/config")
    );
    let visible_targets: Vec<PathBuf> = entries
        .projection
        .rows
        .iter()
        .filter_map(|row| row.target.as_ref().map(|(path, _)| path.clone()))
        .collect();
    assert!(visible_targets.contains(&fixture.join("dot_config/sway")));
    assert!(visible_targets.contains(&fixture.join("dot_config/sway/bar-select")));
    assert!(visible_targets.contains(&fixture.join("dot_config/nushell/sway.nu")));

    // 3. Manually move cursor up to lower-precedence `dot_config/sway/bar-select`.
    entries.named_command(Command::MenuPrevious);
    assert_eq!(
        entries.selected_target().unwrap().0,
        fixture.join("dot_config/sway/bar-select")
    );

    // 4. Resize terminal (100 -> 54 -> 100 cols) without changing the query:
    //    explicit cursor on `bar-select` must NOT snap back to `config`.
    for layout in [narrow, wide] {
        entries.fit(layout);
        settle(&mut entries);
        assert_eq!(
            entries.selected_target().unwrap().0,
            fixture.join("dot_config/sway/bar-select")
        );
    }
}

#[cfg(unix)]
#[test]
fn linked_profile_root_keeps_its_spelling_in_narrow_modeline() {
    let dir = FixtureDir::new(&[(
        "nix/store/3q0s3ask9cqbq1mcy7xfihp8p3ag-profile/chosen.org",
        CHOSEN,
    )]);
    let root = dir.path().join(".nix-profile");
    symlink(
        dir.path()
            .join("nix/store/3q0s3ask9cqbq1mcy7xfihp8p3ag-profile"),
        &root,
    )
    .unwrap();
    let fixture = FileFixture {
        path: root,
        _guard: dir,
    };
    let mut entries = fixture.settled_entries(54);
    entries.selected = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row]
                .target
                .as_ref()
                .is_some_and(|target| target.0 == fixture.path)
        })
        .unwrap();
    entries.select_metadata();
    entries.metadata_job.as_mut().unwrap().wait_ready();
    entries.poll();
    let label = entries.modeline_path().to_owned();
    let mut cache = ModelineCache::default();
    let line = pere_text::strip_ansi(cache.text_with_options(
        &label,
        entries.buffer.mode,
        54,
        ModelineOptions {
            details: "0555 1969-12-31 16:00",
            resource_path: Some(&fixture.path),
            show_major_mode_name: false,
            ..Default::default()
        },
    ));
    assert!(line.contains(".nix-profile"), "{line}");
    assert!(!line.contains("3q0s3ask"), "{line}");

    let child = fixture.path.join("chosen.org");
    entries.selected = entries
        .selectable
        .iter()
        .position(|row| {
            entries.projection.rows[*row]
                .target
                .as_ref()
                .is_some_and(|target| target.0 == child)
        })
        .unwrap();
    entries.select_metadata();
    entries.metadata_job.as_mut().unwrap().wait_ready();
    entries.poll();
    assert_eq!(entries.modeline_path(), display_path(&child));
}

#[test]
fn a_root_that_is_a_link_draws_its_target_after_the_path() {
    let label = crate::paths::DirectoryPathLabel::new(Path::new("/proj/result"), None);
    let icon = crate::mode::listing_icon(Path::new(""), true);
    let segments = super::super::segment_targets::PathTargets::default();
    let plain = |link: &str| {
        pere_text::strip_ansi(&EntryWindow::root_row_text(&label, icon, &segments, link))
    };
    assert_eq!(
        plain(""),
        format!("{} {}/", icon.glyph, label.text.trim_end_matches('/'))
    );
    // The name is the link: no trailing `/` before the arrow.
    assert_eq!(
        plain(" -> /nix/store/hello/"),
        format!(
            "{} {} -> /nix/store/hello/",
            icon.glyph,
            label.text.trim_end_matches('/')
        )
    );
}
