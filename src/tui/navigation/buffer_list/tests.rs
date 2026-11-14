use super::*;
use crate::tui::MessageLog;
use crate::tui::buffer::Fit;
use crate::tui::buffer_store::Provisional;
use crate::tui::window::{FrameId, WindowId};

const WIDTH: usize = 80;
const HEIGHT: usize = 24;
const LEFT: WindowRef = WindowRef::PRIMARY;
const RIGHT: WindowRef = WindowRef {
    frame: FrameId(0),
    window: WindowId::at(2),
};

struct Files {
    root: PathBuf,
}

impl Files {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("pere-buffer-list-{name}-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for (file, heading) in [("a.org", "Alpha"), ("b.org", "Beta"), ("c.org", "Gamma")] {
            let mut text = String::new();
            for line in 0..40 {
                text.push_str(&format!("* {heading} {line}\n{heading} body {line}\n\n"));
            }
            fs::write(root.join(file), text).unwrap();
        }
        Self { root }
    }

    fn path(&self, file: &str) -> PathBuf {
        self.root.join(file)
    }

    fn document(&self, file: &str) -> DocumentBuffer {
        let path = self.path(file);
        let raw = fs::read_to_string(&path).unwrap();
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, &path);
        let app = App::from_document(&document, &path, WIDTH, HEIGHT);
        DocumentBuffer::new(app, document)
    }

    fn navigation(&self, file: &str) -> Navigation {
        let document = self.document(file);
        let mut nav = Navigation::new(document.app, None, false, self.path(file));
        nav.switched_source = document.source;
        nav
    }

    fn show(&self, nav: &mut Navigation, file: &str) {
        let buffer = Buffer::Document(Box::new(self.document(file)));
        assert!(nav.switch_buffer((self.path(file), None), buffer, Leave::BACK));
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn paths(nav: &Navigation) -> Vec<PathBuf> {
    nav.buffer_list([LEFT, RIGHT]).paths()
}

fn generated(nav: &mut Navigation, path: &str, messages: &MessageLog) {
    let session = SessionData::with_log(messages);
    nav.open_generated(Path::new(path), &session, WIDTH, HEIGHT);
    nav.finish_generated_for_test(WIDTH, HEIGHT);
}

fn return_to(nav: &mut Navigation, key: BufferKey) {
    let buffer = nav.reuse(&key).expect("a live buffer");
    assert!(nav.switch_buffer(key, buffer, Leave::BACK));
}

/// Left shows a then b, right splits from it and shows c: each window
/// lists its own recency, then the other window's buffers, so a buffer
/// opened in one window can be chosen in the other.
fn two_windows(files: &Files) -> Navigation {
    let mut nav = files.navigation("a.org");
    files.show(&mut nav, "b.org");
    assert!(nav.split_window(RIGHT, WIDTH / 2, HEIGHT));
    assert!(nav.select_parked(RIGHT));
    files.show(&mut nav, "c.org");
    assert!(nav.select_parked(LEFT));
    nav
}

fn shared_kill_fixture(files: &Files, same_fallback: bool) -> (Navigation, usize, usize) {
    let mut nav = files.navigation("a.org");
    nav.app.set_point_row(12);
    let left_line = nav.location().mark.source_line;
    files.show(&mut nav, "b.org");
    assert!(nav.split_window(RIGHT, WIDTH, HEIGHT));
    assert!(nav.select_parked(RIGHT));
    if same_fallback {
        return_to(&mut nav, (files.path("a.org"), None));
    } else {
        files.show(&mut nav, "c.org");
    }
    nav.app.set_point_row(20);
    let right_line = nav.location().mark.source_line;
    return_to(&mut nav, (files.path("b.org"), None));
    assert!(nav.select_parked(LEFT));
    (nav, left_line, right_line)
}

pub(in crate::tui::navigation) fn kill_fixture(
    name: &str,
) -> (impl Drop + use<>, Navigation, SourceJob) {
    let files = Files::new(name);
    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let Visit::Pending(visit) = nav.prepare_window_kill(WIDTH, HEIGHT) else {
        panic!("shared kill must prepare")
    };
    (files, nav, visit.job)
}

fn finish_kill(nav: &mut Navigation, visit: Visit) -> Vec<String> {
    let mut pending = match visit {
        Visit::Shown => return Vec::new(),
        Visit::Pending(pending) => Some(pending),
        Visit::Failed(_, error) => panic!("{error}"),
    };
    let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while pending.is_some() {
        if let Some(update) = nav.poll_visit(
            &mut pending,
            crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
        ) {
            match update {
                super::super::VisitUpdate::Killed {
                    empty: false,
                    notices,
                } => return notices,
                super::super::VisitUpdate::Retrying { .. } => {}
                _ => panic!("unexpected kill outcome"),
            }
        }
        assert!(std::time::Instant::now() < due, "kill did not finish");
        std::thread::yield_now();
    }
    panic!("kill ended without publication")
}

#[test]
fn shared_kill_restores_each_window_history_and_point_atomically() {
    let files = Files::new("window-kill");
    for same in [false, true] {
        let (mut nav, left_line, right_line) = shared_kill_fixture(&files, same);
        let killed = nav.selected_id.unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        assert_eq!(
            nav.key(),
            (files.path("b.org"), None),
            "preparation does not publish"
        );
        assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert_eq!(nav.key(), (files.path("a.org"), None));
        assert_eq!(nav.location().mark.source_line, left_line);
        assert!(nav.store.resource_snapshot(killed).is_none());
        assert!(nav.select_parked(RIGHT));
        assert_eq!(
            nav.key(),
            (files.path(if same { "a.org" } else { "c.org" }), None)
        );
        assert_eq!(nav.location().mark.source_line, right_line);
        assert_eq!(nav.selected_window_ref(), RIGHT);
        assert!(!nav.window_buffers.contains(&(files.path("b.org"), None)));
        if same {
            assert_eq!(
                nav.attached_windows[&LEFT].state.selected_id,
                nav.selected_id
            );
        }
    }
}

#[test]
fn shared_kill_skips_dead_history_and_repeats_with_empty_peer_history() {
    let files = Files::new("window-kill-repeat");
    let (mut nav, _, right_line) = shared_kill_fixture(&files, false);
    let killed = nav.selected_id.unwrap();
    let mut dead = nav.location();
    dead.path = files.path("dead-inspection");
    dead.target = crate::tui::mark_ring::ReturnTarget::Retained(killed);
    let dead_key = (dead.path.clone(), None);
    let ring = &mut nav
        .attached_windows
        .get_mut(&RIGHT)
        .unwrap()
        .state
        .window_buffers;
    ring.record(&dead_key, Some(dead), None, false);
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    assert!(finish_kill(&mut nav, visit).is_empty());
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.key(), (files.path("c.org"), None));
    assert_eq!(nav.location().mark.source_line, right_line);
    // Reopen the killed file: a fresh identity must not revive the old one.
    files.show(&mut nav, "b.org");
    let reopened = nav.selected_id.unwrap();
    assert_ne!(reopened, killed);
    assert!(nav.select_parked(LEFT));
    return_to(&mut nav, (files.path("b.org"), None));
    nav.attached_windows
        .get_mut(&RIGHT)
        .unwrap()
        .state
        .window_buffers = Default::default();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    assert!(finish_kill(&mut nav, visit).is_empty());
    assert!(nav.store.resource_snapshot(reopened).is_none());
    assert_eq!(nav.key(), (files.path("a.org"), None));
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.key(), (files.path("a.org"), None));
}

#[test]
fn shared_kill_waits_without_warm_allocations_and_failure_uses_emergency() {
    let files = Files::new("window-kill-failure");
    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let killed = nav.selected_id.unwrap();
    let mut visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    let Visit::Pending(pending) = &mut visit else {
        panic!("shared kill must prepare");
    };
    let SourceJob::Kill(job) = &mut pending.job else {
        panic!("existing visit owns the batch");
    };
    let release = job.hold_for_test(&(files.path("c.org"), None));
    for _ in 0..8 {
        assert!(pending.job.poll().is_none());
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(pending.job.poll().is_none());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(nav.selected_id, Some(killed));
    assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));
    nav.app.reflow(WIDTH, HEIGHT);
    release.send(()).unwrap();
    assert!(finish_kill(&mut nav, visit).is_empty());

    let (mut nav, left_line, _) = shared_kill_fixture(&files, false);
    let killed = nav.selected_id.unwrap();
    let mut visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    let Visit::Pending(pending) = &mut visit else {
        panic!("shared kill must prepare");
    };
    let SourceJob::Kill(job) = &mut pending.job else {
        unreachable!()
    };
    job.fail_for_test(&(files.path("c.org"), None));
    let notices = finish_kill(&mut nav, visit);
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("c.org") && notices[0].contains("Window"));
    assert!(nav.store.resource_snapshot(killed).is_none());
    assert_eq!(nav.key(), (files.path("a.org"), None));
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.key(), (files.path("a.org"), None));
    assert_eq!(nav.location().mark.source_line, left_line);
}

#[test]
fn shared_kill_source_history_uses_the_same_visit_publication() {
    let files = Files::new("window-kill-source");
    let path = files.path("previous.rs");
    fs::write(
        &path,
        (0..40)
            .map(|index| format!("fn previous_{index}() {{}}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let mut nav = files.navigation("a.org");
    nav.app.set_point_row(12);
    files.show(&mut nav, "b.org");
    assert!(nav.split_window(RIGHT, WIDTH, HEIGHT));
    assert!(nav.select_parked(RIGHT));
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut source = SourceView::open(&link, WIDTH, HEIGHT).unwrap();
    source.go_to(14);
    let expected = source.mark();
    assert!(nav.switch_buffer(
        (path.clone(), None),
        Buffer::Source(Box::new(source)),
        Leave::BACK
    ));
    return_to(&mut nav, (files.path("b.org"), None));
    assert!(nav.select_parked(LEFT));
    let killed = nav.selected_id.unwrap();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    assert!(finish_kill(&mut nav, visit).is_empty());
    assert!(nav.store.resource_snapshot(killed).is_none());
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.key(), (path, None));
    let shown = nav.source_view.as_ref().unwrap();
    assert_eq!(
        (shown.mark().line, shown.mark().column),
        (expected.line, expected.column)
    );
}

#[test]
fn shared_kill_revalidates_window_owners_and_resizes_before_publication() {
    let files = Files::new("window-kill-owners");
    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    let third = WindowRef {
        frame: LEFT.frame,
        window: WindowId::at(3),
    };
    assert!(nav.split_window(third, WIDTH, HEIGHT));
    assert!(finish_kill(&mut nav, visit).is_empty());
    assert_eq!(
        nav.attached_windows[&third].state.selected_id,
        nav.selected_id
    );
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.key(), (files.path("c.org"), None));

    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let killed = nav.selected_id.unwrap();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    files.show(&mut nav, "c.org");
    let Visit::Pending(pending) = visit else {
        unreachable!()
    };
    let mut slot = Some(pending);
    let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(super::super::VisitUpdate::ReturnFailed(message)) = nav.poll_visit(
            &mut slot,
            crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
        ) {
            assert!(message.contains("superseded"));
            break;
        }
        assert!(std::time::Instant::now() < due);
        std::thread::yield_now();
    }
    assert_eq!(nav.key(), (files.path("c.org"), None));
    assert!(nav.store.resource_snapshot(killed).is_some());
    assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));

    let (mut nav, left_line, _) = shared_kill_fixture(&files, false);
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    nav.app.record_resize(54, 20);
    nav.parked_view_mut(RIGHT).unwrap().fit_parked(54, 20);
    let Visit::Pending(pending) = visit else {
        unreachable!()
    };
    let mut slot = Some(pending);
    let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(super::super::VisitUpdate::Killed {
            empty: false,
            notices,
        }) = nav.poll_visit(
            &mut slot,
            crate::tui::ScreenSize {
                width: 54,
                height: 20,
            },
        ) {
            assert!(notices.is_empty());
            break;
        }
        assert!(std::time::Instant::now() < due);
        std::thread::yield_now();
    }
    assert_eq!(nav.app.fitted(), (54, 20));
    assert_eq!(nav.location().mark.source_line, left_line);
    assert_eq!(nav.attached_windows[&RIGHT].fitted(), (54, 20));
}

#[test]
fn shared_kill_reloads_changed_history_and_cancellation_keeps_the_origins() {
    let files = Files::new("window-kill-disk");
    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let path = files.path("c.org");
    let changed = "* Changed previous buffer\nNew contents.\n";
    fs::write(&path, changed).unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
        .unwrap();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    assert!(finish_kill(&mut nav, visit).is_empty());
    assert!(nav.select_parked(RIGHT));
    assert_eq!(nav.app.buffer.resource().text().unwrap(), changed);

    let (mut nav, _, _) = shared_kill_fixture(&files, false);
    let killed = nav.selected_id;
    let mut visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    let Visit::Pending(pending) = &mut visit else {
        unreachable!()
    };
    let SourceJob::Kill(job) = &mut pending.job else {
        unreachable!()
    };
    let release = job.hold_for_test(&(files.path("c.org"), None));
    drop(visit);
    let _ = release.send(());
    assert_eq!(nav.selected_id, killed);
    assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, killed);
}

#[test]
fn each_window_lists_every_window_buffer_in_the_agreed_order() {
    let files = Files::new("order");
    let (a, b, c) = (
        files.path("a.org"),
        files.path("b.org"),
        files.path("c.org"),
    );
    let mut nav = two_windows(&files);
    assert_eq!(paths(&nav), [b.clone(), a.clone(), c.clone()]);
    let list = nav.buffer_list([LEFT, RIGHT]);
    let entry = |path: &Path| {
        list.entries
            .iter()
            .find(|entry| entry.key.0 == path)
            .unwrap()
            .clone()
    };
    assert_eq!(entry(&b).shown_in, Some(LEFT));
    assert_eq!(entry(&c).shown_in, Some(RIGHT));
    assert_eq!(entry(&a).shown_in, None);
    assert_eq!(entry(&c).origin, BufferOrigin::File);
    for entry in &list.entries {
        let id = entry.id.expect("every listed buffer is loaded");
        let key = nav.store.resource_snapshot(id).unwrap();
        assert_eq!((&key.0, &key.1), (&entry.key.0, &entry.key.1));
    }
    assert!(nav.select_parked(RIGHT));
    assert_eq!(paths(&nav), [c, b.clone(), a]);
    // The order of the frame tree decides between peers, and a window a
    // narrow terminal suspends still counts.
    assert_eq!(nav.buffer_list([RIGHT, LEFT]).paths(), paths(&nav));
    assert!(nav.select_parked(LEFT));
    assert_eq!(nav.buffer_list([LEFT]).paths()[0], b);
}

#[test]
fn generated_buffers_are_listed_and_temporary_identities_are_not() {
    let files = Files::new("generated");
    let messages = MessageLog::default();
    let mut nav = two_windows(&files);
    let (a, b, c) = (
        files.path("a.org"),
        files.path("b.org"),
        files.path("c.org"),
    );
    let (log, stats) = (
        PathBuf::from(crate::mode::LOG_PATH),
        PathBuf::from(crate::mode::INTERACTION_STATS_PATH),
    );
    generated(&mut nav, crate::mode::LOG_PATH, &messages);
    return_to(&mut nav, (b.clone(), None));
    assert!(nav.select_parked(RIGHT));
    generated(&mut nav, crate::mode::INTERACTION_STATS_PATH, &messages);
    assert!(nav.select_parked(LEFT));
    assert_eq!(
        paths(&nav),
        [b.clone(), log.clone(), a.clone(), stats.clone(), c.clone()]
    );
    let list = nav.buffer_list([LEFT, RIGHT]);
    for path in [&log, &stats] {
        let entry = list.entries.iter().find(|entry| &entry.key.0 == path);
        assert_eq!(entry.unwrap().origin, BufferOrigin::Generated);
    }
    // A provisional preview registration is not canonical, and a
    // temporary listing that closes when left is no switch target.
    let preview = nav
        .store
        .register(
            Provisional {
                key: ResourceKey(files.path("preview.org"), None),
                payload: (),
            },
            &crate::mode::ORG_MODE,
        )
        .unwrap();
    let listing = nav
        .store
        .register(
            Provisional {
                key: ResourceKey(files.root.clone(), None),
                payload: (),
            },
            &crate::mode::DIRECTORY_MODE,
        )
        .unwrap();
    nav.store
        .set_canonical(listing.lease.runtime().buffer)
        .unwrap();
    assert_eq!(paths(&nav), [b, log, a, stats, c]);
    drop((preview, listing));
}

#[test]
fn a_killed_buffer_leaves_every_window_list_and_its_id_is_not_reused() {
    let files = Files::new("kill");
    let mut nav = two_windows(&files);
    let (a, b, c) = (
        files.path("a.org"),
        files.path("b.org"),
        files.path("c.org"),
    );
    // The right window's own order still holds b from before the split.
    assert!(
        nav.attached_windows[&RIGHT]
            .state
            .window_buffers
            .contains(&(b.clone(), None))
    );
    let killed = nav.selected_id.unwrap();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    nav.finish_visit_for_test(visit, WIDTH, HEIGHT);
    assert_eq!(paths(&nav), [a.clone(), c.clone()]);
    assert!(nav.select_parked(RIGHT));
    assert_eq!(paths(&nav), [c.clone(), a.clone()]);
    assert!(nav.select_parked(LEFT));
    files.show(&mut nav, "b.org");
    let reopened = nav.buffer_list([LEFT, RIGHT]);
    assert_eq!(reopened.paths(), [b, a, c]);
    assert!(nav.store.resource_snapshot(killed).is_none());
    assert!(
        reopened
            .entries
            .iter()
            .all(|entry| entry.id != Some(killed))
    );
}

/// Wait for the session's file existence check, returning whether its
/// answer changed which files are known gone. An answer that changes
/// nothing returns false at once rather than waiting out the deadline.
pub(in crate::tui) fn finish_existence_check(nav: &mut Navigation) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while nav.unloaded_files.check.is_some() {
        if nav.poll_unloaded_files() {
            return true;
        }
        assert!(
            std::time::Instant::now() < until,
            "existence check timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    false
}

#[test]
fn building_the_list_lists_unloaded_files_as_last_known_without_a_disk_check() {
    let files = Files::new("unloaded");
    let mut nav = files.navigation("a.org");
    let (a, b) = (files.path("a.org"), files.path("b.org"));
    let missing = files.path("missing.org");
    nav.reserve_background(&b);
    nav.reserve_background(&missing);
    // No check has run, so nothing is known gone: building the list does
    // not stat `missing.org`, and lists it as last known.
    let list = nav.buffer_list([LEFT]);
    assert_eq!(list.paths(), [a.clone(), b.clone(), missing.clone()]);
    assert_eq!(list.entries[1].id, None);
    assert_eq!(list.entries[1].origin, BufferOrigin::File);
    assert_eq!(list.entries[2].id, None);
    // The worker's answer drops it.
    nav.check_unloaded_files(&list);
    assert!(finish_existence_check(&mut nav));
    assert_eq!(nav.buffer_list([LEFT]).paths(), [a, b]);
}

#[test]
fn a_deleted_unloaded_file_drops_after_the_check_and_returns_when_recreated() {
    let files = Files::new("deleted");
    let mut nav = files.navigation("a.org");
    let (a, b, c) = (
        files.path("a.org"),
        files.path("b.org"),
        files.path("c.org"),
    );
    nav.reserve_background(&b);
    nav.reserve_background(&c);
    let list = nav.buffer_list([LEFT]);
    nav.check_unloaded_files(&list);
    assert!(!finish_existence_check(&mut nav), "every file is there");
    let text = fs::read(&b).unwrap();
    fs::remove_file(&b).unwrap();
    // Until the check answers, the list keeps its last known rows.
    let list = nav.buffer_list([LEFT]);
    assert_eq!(list.paths(), [a.clone(), b.clone(), c.clone()]);
    nav.check_unloaded_files(&list);
    assert!(finish_existence_check(&mut nav));
    let list = nav.buffer_list([LEFT]);
    assert_eq!(list.paths(), [a.clone(), c.clone()]);
    // A check also covers files found gone before, so a recreated file
    // comes back.
    fs::write(&b, text).unwrap();
    nav.check_unloaded_files(&list);
    assert!(finish_existence_check(&mut nav));
    assert_eq!(nav.buffer_list([LEFT]).paths(), [a, b, c]);
}

#[test]
fn closing_a_window_keeps_its_buffers_listed_once() {
    let files = Files::new("close");
    let mut nav = two_windows(&files);
    let (a, b, c) = (
        files.path("a.org"),
        files.path("b.org"),
        files.path("c.org"),
    );
    assert!(nav.delete_parked(RIGHT, false));
    // c's provider is buried; the registry keeps it listed after the
    // window and its own order are gone.
    assert_eq!(nav.buffer_list([LEFT]).paths(), [b, a, c]);
}

#[test]
fn building_the_list_allocates_once_per_entry() {
    let files = Files::new("allocations");
    let nav = two_windows(&files);
    let list = nav.buffer_list([LEFT, RIGHT]);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            std::hint::black_box(nav.buffer_list([LEFT, RIGHT]));
        }
    });
    // The registry view, the peer list, the dedup set and the order,
    // the entries, then one path per entry.
    let bound = 64 * (6 + list.entries.len() as u64);
    assert!(allocations <= bound, "{allocations} > {bound}");
}

#[test]
fn unloaded_buffers_take_their_mode_from_the_session_catalog() {
    use crate::tui::keymap::registry::{DerivedMode, registered_mode_keymap_with};
    let files = Files::new("registered");
    let mut nav = files.navigation("a.org");
    let launcher = files.path("x.derived");
    nav.reserve_background(&launcher);
    // Without the registration a `.derived` file is an ordinary file.
    assert!(paths(&nav).contains(&launcher));
    assert!(visits_a_file(&nav.registry.modes, &launcher));
    // A registered mode derived from the transient launcher is never listed.
    let (keymap, _, _) = registered_mode_keymap_with(DerivedMode::of(&crate::mode::FILES_MODE));
    nav.registry = keymap.registry().clone();
    assert!(!paths(&nav).contains(&launcher));
    assert!(!visits_a_file(&nav.registry.modes, &launcher));
}
