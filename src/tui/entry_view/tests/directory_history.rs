//! The directory window's history: `M-,` back and `C-M-,` forward.
use super::*;
use crate::tui::entry_view::history::HISTORY_ENTRIES_FOR_TEST;

mod follow_links;

const SIZE: ScreenSize = ScreenSize {
    width: 100,
    height: 30,
};

/// root/{alpha/{inner/, one.txt}, zeta.txt, chosen.org}
fn tree() -> (FileFixture, PathBuf, PathBuf) {
    let fixture = FileFixture::new();
    let alpha = fixture.join("alpha");
    std::fs::create_dir_all(alpha.join("inner")).unwrap();
    std::fs::write(alpha.join("one.txt"), "one\n").unwrap();
    std::fs::write(fixture.join("zeta.txt"), "zeta\n").unwrap();
    (fixture, alpha.clone(), alpha.join("one.txt"))
}

fn entries(nav: &mut Navigation) -> &mut EntryWindow {
    nav.app.entries.as_mut().expect("directory listing")
}

fn select(nav: &mut Navigation, path: &Path) {
    let entries = entries(nav);
    settle(entries);
    let index = entries
        .selectable_path_index(path, false)
        .unwrap_or_else(|| panic!("{} is not listed", path.display()));
    entries.select_index(index);
    settle(entries);
}

fn search(nav: &mut Navigation, query: &str, cursor: usize) {
    let entries = entries(nav);
    entries.query = query.to_owned();
    entries.input_cursor = cursor;
    entries.schedule();
    settle(entries);
}

/// Root, query, cursor, selected path and history lengths.
fn state(nav: &mut Navigation) -> (PathBuf, String, usize, PathBuf, (usize, usize)) {
    let entries = entries(nav);
    settle(entries);
    (
        entries.root().to_owned(),
        entries.query.clone(),
        entries.input_cursor,
        entries.selected_target().expect("a selection").0.clone(),
        entries.history.lengths(),
    )
}

fn install(nav: &mut Navigation, opening: Option<Opening>) {
    poll_opening(nav, &opening.expect("an opening"));
    settle(entries(nav));
}

/// Run a history command as `core/directory-history-back` and `-forward`
/// do: the entry command's action, then the shared opening.
fn travel(nav: &mut Navigation, direction: HistoryDirection) -> Result<(), &'static str> {
    let command = match direction {
        HistoryDirection::Back => Command::EntryHistoryBack,
        HistoryDirection::Forward => Command::EntryHistoryForward,
    };
    let Action::History(action) = entries(nav).named_command(command) else {
        panic!("{command:?} is not a history step");
    };
    assert_eq!(action, direction);
    let mut pending = None;
    Opening::travel(nav, &mut pending, direction, SIZE)?;
    if let Some(opening) = pending {
        install(nav, Some(opening));
    }
    Ok(())
}

fn back(nav: &mut Navigation) -> Result<(), &'static str> {
    travel(nav, HistoryDirection::Back)
}

fn forward(nav: &mut Navigation) -> Result<(), &'static str> {
    travel(nav, HistoryDirection::Forward)
}

#[test]
fn back_and_forward_round_trip_through_enter_and_parent() {
    let (fixture, alpha, one) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    assert_eq!(back(&mut nav), Err("No earlier directory"));
    assert_eq!(forward(&mut nav), Err("No later directory"));

    // RET on alpha/ with a query whose cursor is not at its end.
    search(&mut nav, "alp", 1);
    select(&mut nav, &alpha);
    let Action::EnterDirectory(entered) = entries(&mut nav).named_command(Command::MenuAccept)
    else {
        panic!("RET on a directory enters it");
    };
    assert_eq!(entered, alpha);
    let opening =
        Opening::enter_directory(&mut nav, &crate::mode::DIRECTORY_MODE, entered, None, SIZE);
    install(&mut nav, opening);
    let (shown, query, _, initial, lengths) = state(&mut nav);
    assert_eq!(
        (shown, query.as_str(), lengths),
        (alpha.clone(), "", (1, 0))
    );
    assert_ne!(
        initial, one,
        "the restored selection below is not the default"
    );

    // C-l from a selected file inside alpha.
    select(&mut nav, &one);
    let Action::Root(parent) = entries(&mut nav).named_command(Command::EntryParent) else {
        panic!("C-l browses the parent");
    };
    let opening =
        Opening::reroot_from_directory(&mut nav, &crate::mode::DIRECTORY_MODE, parent, None, SIZE);
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).0, root);
    assert_eq!(state(&mut nav).3, alpha);
    assert_eq!(state(&mut nav).4, (2, 0));

    // Back restores alpha with one.txt selected, then the root with its
    // query, cursor and selection.
    back(&mut nav).unwrap();
    assert_eq!(
        state(&mut nav),
        (alpha.clone(), String::new(), 0, one.clone(), (1, 1))
    );
    back(&mut nav).unwrap();
    assert_eq!(
        state(&mut nav),
        (root.clone(), "alp".to_owned(), 1, alpha.clone(), (0, 2))
    );
    assert_eq!(back(&mut nav), Err("No earlier directory"));
    assert_eq!(
        state(&mut nav).4,
        (0, 2),
        "the end leaves history as it was"
    );

    // Forward retraces the steps.
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, alpha);
    assert_eq!(state(&mut nav).3, one);
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, root);
    assert_eq!(state(&mut nav).4, (2, 0));
    assert_eq!(forward(&mut nav), Err("No later directory"));

    // A new step after going back drops the later entries.
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).4, (1, 1));
    let opening = Opening::enter_directory(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        alpha.join("inner"),
        None,
        SIZE,
    );
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).4, (2, 0));
    assert_eq!(forward(&mut nav), Err("No later directory"));
}

#[test]
fn back_after_root_toggle_restores_the_zoom_and_its_endpoints() {
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join(".git")).unwrap();
    let child = fixture.join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("leaf.txt"), "leaf\n").unwrap();
    let start = child.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let mut nav = Navigation::new(
        App::new("* Start\n", &start, SIZE.width, SIZE.height),
        None,
        false,
        start,
    );
    let opening = Opening::start_project_at(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        Some(child.clone()),
        SIZE,
    );
    install(&mut nav, opening);
    select(&mut nav, &child.join("leaf.txt"));
    let policy = entries(&mut nav).root_policy().cloned();
    assert!(entries(&mut nav).root_zoomed);
    let opening = Opening::toggle_root(&mut nav, None, SIZE).unwrap();
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).0, fixture.path);
    assert!(!entries(&mut nav).root_zoomed);

    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, child);
    assert_eq!(state(&mut nav).3, child.join("leaf.txt"));
    assert!(
        entries(&mut nav).root_zoomed,
        "M-. returns from the zoom again"
    );
    assert_eq!(entries(&mut nav).root_policy().cloned(), policy);
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, fixture.path);
}

#[test]
fn steps_taken_while_an_opening_is_pending_chain_from_its_destination() {
    let (fixture, alpha, one) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    select(&mut nav, &alpha);
    let opening = Opening::enter_directory(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        alpha.clone(),
        None,
        SIZE,
    );
    install(&mut nav, opening);
    select(&mut nav, &one);
    let inner = alpha.join("inner");
    let opening = Opening::enter_directory(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        inner.clone(),
        None,
        SIZE,
    );
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).4, (2, 0));

    // Two quick backs: the second starts from the first one's destination.
    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert_eq!(pending.as_ref().unwrap().requested_root, alpha);
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert_eq!(pending.as_ref().unwrap().requested_root, root);
    install(&mut nav, pending.take());
    assert_eq!(state(&mut nav).0, root);
    assert_eq!(state(&mut nav).3, alpha);
    assert_eq!(state(&mut nav).4, (0, 2));
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, alpha);
    assert_eq!(state(&mut nav).3, one);

    // Back while an ordinary re-root is pending cancels it in place, and
    // forward then reaches the directory it was opening.
    let mut pending = Opening::enter_directory(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        inner.clone(),
        None,
        SIZE,
    );
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert!(
        pending.is_none(),
        "the listing on screen is the destination"
    );
    assert_eq!(state(&mut nav).0, alpha);
    assert_eq!(state(&mut nav).4, (1, 1));
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, inner);
}

#[test]
fn the_history_is_bounded_and_ends_with_directory_mode() {
    let (fixture, alpha, _) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    for step in 0..HISTORY_ENTRIES_FOR_TEST + 6 {
        let target = if step % 2 == 0 { &alpha } else { &root };
        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            target.clone(),
            None,
            SIZE,
        );
        install(&mut nav, opening);
    }
    assert_eq!(state(&mut nav).4, (HISTORY_ENTRIES_FOR_TEST, 0));
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).4, (HISTORY_ENTRIES_FOR_TEST - 1, 1));

    // Leaving closes the directory buffer; a new opening starts fresh.
    let visit = nav.bury_buffer(SIZE.width, SIZE.height).unwrap();
    nav.finish_visit_for_test(visit, SIZE.width, SIZE.height);
    assert!(nav.app.entries.is_none());
    let opening = Opening::start(&nav, &crate::mode::DIRECTORY_MODE, root.clone(), SIZE);
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).4, (0, 0));
    assert_eq!(back(&mut nav), Err("No earlier directory"));
}

#[test]
fn a_split_window_keeps_its_own_copy_of_the_history() {
    let (fixture, alpha, _) = tree();
    let mut nav = directory_navigation(&fixture.path, SIZE);
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, alpha, None, SIZE);
    install(&mut nav, opening);
    let mut peer = entries(&mut nav).attached();
    assert_eq!(peer.history.lengths(), (1, 0));
    peer.history
        .record(entries(&mut nav).history_location().unwrap());
    assert_eq!(entries(&mut nav).history.lengths(), (1, 0));
}

/// Settle rows and the background discovery of the whole tree.
fn discover(nav: &mut Navigation) {
    let due = Instant::now() + Duration::from_secs(10);
    let entries = entries(nav);
    while entries.discovery_pending() || entries.pending_rows() || entries.waiting() {
        entries.poll();
        assert!(Instant::now() < due, "discovery did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A restored or kept query installs its projection over the complete
/// tree: no partial first projection that the rest of discovery reshapes.
#[test]
fn saved_queries_install_over_the_complete_tree() {
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join(".git")).unwrap();
    for index in 0..40 {
        let deep = fixture.join(format!("d{index:02}/sub/deep"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(format!("needle{index:02}.txt")), "x\n").unwrap();
    }
    let root = fixture.path.clone();
    let needle = root.join("d39/sub/deep/needle39.txt");
    let small = ScreenSize {
        width: 100,
        height: 8,
    };
    let mut nav = directory_navigation(&root, small);
    discover(&mut nav);
    search(&mut nav, "needle", 6);
    discover(&mut nav);
    select(&mut nav, &needle);
    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        root.join("d00"),
        None,
        small,
    );
    install(&mut nav, opening);

    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, small).unwrap();
    poll_opening(&mut nav, pending.as_ref().unwrap());
    let shown = entries(&mut nav);
    assert!(shown.snapshot.discovery_complete());
    assert!(!shown.pending_rows(), "installed rows are final");
    assert_eq!(shown.query, "needle");
    assert_eq!(shown.selected_target().unwrap().0, needle);

    // M-. from a zoom keeps the query, applied before installation too.
    let start = root.join("d05/sub/start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let mut nav = Navigation::new(
        App::new("* Start\n", &start, small.width, small.height),
        None,
        false,
        start,
    );
    let opening = Opening::start_project_at(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        Some(root.join("d05")),
        small,
    );
    install(&mut nav, opening);
    search(&mut nav, "needle", 3);
    let opening = Opening::toggle_root(&mut nav, None, small).unwrap();
    poll_opening(&mut nav, opening.as_ref().unwrap());
    let shown = entries(&mut nav);
    assert_eq!(shown.root(), root);
    assert!(shown.snapshot.discovery_complete());
    assert!(
        !shown.pending_rows(),
        "the kept query is not re-run after install"
    );
    assert_eq!((shown.query.as_str(), shown.input_cursor), ("needle", 3));
    assert_eq!(shown.selected_target().unwrap().0, root);
    assert_eq!(shown.projection.matched, 40);
}

fn preview_shown(nav: &mut Navigation) -> bool {
    let snapshot = entries(nav).preview_for_test().work_snapshot_for_test();
    snapshot
        .iter()
        .any(|(name, value)| *name == "shown" && *value)
}

/// A step that lands on a previewable selection keeps the previous complete
/// preview in the pane until the restored selection's preview is ready.
#[test]
fn a_step_keeps_the_previous_preview_until_the_new_one_is_ready() {
    let (fixture, alpha, one) = tree();
    let root = fixture.path.clone();
    let zeta = root.join("zeta.txt");
    let mut nav = directory_navigation(&root, SIZE);
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    select(&mut nav, &zeta);
    assert!(preview_shown(&mut nav));
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, alpha, None, SIZE);
    install(&mut nav, opening);
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    select(&mut nav, &one);
    assert!(preview_shown(&mut nav), "one.txt's preview is shown");

    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    poll_opening(&mut nav, pending.as_ref().unwrap());
    assert_eq!(entries(&mut nav).selected_target().unwrap().0, zeta);
    assert!(
        preview_shown(&mut nav),
        "the pane keeps one.txt's preview instead of an empty first fill"
    );
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    settle(entries(&mut nav));
    let target = entries(&mut nav).preview_target().unwrap();
    assert!(entries(&mut nav).preview_for_test().ready_for(&target));
}

/// A directory deleted after it was shown does not block the steps beyond it.
#[test]
fn a_step_to_a_removed_directory_drops_it_from_the_history() {
    let (fixture, alpha, _) = tree();
    let root = fixture.path.clone();
    let beta = root.join("beta");
    std::fs::create_dir(&beta).unwrap();
    std::fs::write(beta.join("two.txt"), "two\n").unwrap();
    let mut nav = directory_navigation(&root, SIZE);
    for target in [alpha.clone(), beta.clone()] {
        let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, target, None, SIZE);
        install(&mut nav, opening);
    }
    assert_eq!(state(&mut nav).4, (2, 0));
    std::fs::remove_dir_all(&alpha).unwrap();

    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    poll_opening(&mut nav, pending.as_ref().unwrap());
    assert_eq!(state(&mut nav).0, beta, "the shown listing stays");
    assert_eq!(state(&mut nav).4, (1, 0), "alpha left the history");
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, root);
    assert_eq!(state(&mut nav).4, (0, 1));
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, beta);
}

/// Text typed while a re-root is pending is what going back restores.
#[test]
fn the_departed_listing_is_recorded_as_it_is_at_installation() {
    let (fixture, alpha, _) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, alpha, None, SIZE);
    search(&mut nav, "zet", 2);
    install(&mut nav, opening);
    back(&mut nav).unwrap();
    let (shown, query, cursor, selected, _) = state(&mut nav);
    assert_eq!(
        (shown, query.as_str(), cursor, selected),
        (root.clone(), "zet", 2, root.join("zeta.txt"))
    );
}

/// An opening that fails or is dropped leaves the history as it was.
#[test]
fn failed_and_cancelled_openings_leave_the_history_unchanged() {
    let (fixture, alpha, _) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, alpha, None, SIZE);
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).4, (1, 0));
    let failing = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        root.join("missing"),
        None,
        SIZE,
    )
    .unwrap();
    poll_opening(&mut nav, &failing);
    assert_eq!(state(&mut nav).4, (1, 0));
    drop(Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        root.clone(),
        None,
        SIZE,
    ));
    assert_eq!(state(&mut nav).4, (1, 0));
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, root);
}

/// A root path segment click and a zoxide jump are history steps too.
#[test]
fn segment_clicks_and_zoxide_jumps_are_steps() {
    let (fixture, alpha, one) = tree();
    let root = fixture.path.clone();
    let inner = alpha.join("inner");
    let mut nav = directory_navigation(&inner, SIZE);
    // The root row's segment for the fixture root browses it, as a click does.
    let segment = entries(&mut nav)
        .root_segments
        .targets
        .iter()
        .find(|target| target.directory == root)
        .map(|target| target.start)
        .expect("a segment for the fixture root");
    let clicked = entries(&mut nav).root_segment(segment).unwrap().to_owned();
    assert_eq!(clicked, root);
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, clicked, None, SIZE);
    install(&mut nav, opening);
    select(&mut nav, &alpha);
    let policy = RootPolicy {
        invocation_directory: alpha.clone(),
        project_root: None,
    };
    let opening = Opening::jump(&mut nav, alpha.clone(), policy, SIZE);
    install(&mut nav, opening);
    select(&mut nav, &one);
    assert_eq!(state(&mut nav).4, (2, 0));
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, root);
    assert_eq!(state(&mut nav).3, alpha);
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, inner);
    forward(&mut nav).unwrap();
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, alpha);
    assert_eq!(state(&mut nav).3, one);
}

/// A step over a pending M-. keeps its query, and an unprepared seed has
/// nothing to step from and says so.
#[test]
fn pending_toggles_keep_their_query_and_seeds_say_they_have_no_history() {
    let fixture = FileFixture::new();
    std::fs::create_dir(fixture.join(".git")).unwrap();
    let child = fixture.join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("leaf.txt"), "leaf\n").unwrap();
    let start = child.join("start.org");
    std::fs::write(&start, "* Start\n").unwrap();
    let mut nav = Navigation::new(
        App::new("* Start\n", &start, SIZE.width, SIZE.height),
        None,
        false,
        start,
    );
    let opening = Opening::start_project_at(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        Some(child.clone()),
        SIZE,
    );
    install(&mut nav, opening);
    search(&mut nav, "leaf", 4);
    let mut pending = Opening::toggle_root(&mut nav, None, SIZE).unwrap();
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert!(
        pending.is_none(),
        "back from the pending toggle is the shown zoom"
    );
    forward(&mut nav).unwrap();
    let (shown, query, cursor, _, _) = state(&mut nav);
    assert_eq!(
        (shown, query.as_str(), cursor),
        (fixture.path.clone(), "leaf", 4)
    );

    entries(&mut nav).unprepared = true;
    let mut pending = None;
    assert_eq!(
        Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE),
        Err("No directory history until the listing opens")
    );
    assert!(pending.is_none());
}

/// The entry point for openings that land on a chosen entry selects it and
/// records the step.
#[test]
fn a_reroot_can_select_a_chosen_entry() {
    let (fixture, alpha, one) = tree();
    let mut nav = directory_navigation(&fixture.path, SIZE);
    let opening = Opening::reroot_selecting(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        alpha.clone(),
        None,
        Some(one.clone()),
        SIZE,
    );
    install(&mut nav, opening);
    let (shown, _, _, selected, lengths) = state(&mut nav);
    assert_eq!((shown, selected, lengths), (alpha, one, (1, 0)));
}

#[test]
fn parent_selection_falls_back_when_the_child_is_hidden() {
    let fixture = FileFixture::new();
    let hidden = fixture.join(".config");
    std::fs::create_dir_all(&hidden).unwrap();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&hidden, SIZE);
    nav.clear_echo();
    let Action::Root(parent) = entries(&mut nav).named_command(Command::EntryParent) else {
        panic!("C-l browses the parent");
    };
    let opening =
        Opening::reroot_from_directory(&mut nav, &crate::mode::DIRECTORY_MODE, parent, None, SIZE);
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).3, root);
    assert!(nav.echo_message().is_none());
}

const PHONE: ScreenSize = ScreenSize {
    width: 54,
    height: 30,
};

fn holding(nav: &mut Navigation) -> bool {
    entries(nav).preview_for_test().holding_frame()
}

/// At phone width the M-x menu shrinks the preview, which leaves the shown
/// provider unready; a step taken through M-x still keeps it, refitted, and
/// the frame holds the last complete preview instead of an empty pane.
#[test]
fn a_step_keeps_an_unready_preview_and_holds_the_frame() {
    let (fixture, alpha, one) = tree();
    let root = fixture.path.clone();
    let zeta = root.join("zeta.txt");
    let mut nav = directory_navigation(&root, PHONE);
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    select(&mut nav, &zeta);
    let opening = Opening::reroot(&mut nav, &crate::mode::DIRECTORY_MODE, alpha, None, PHONE);
    install(&mut nav, opening);
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    select(&mut nav, &one);
    assert!(preview_shown(&mut nav));
    // The menu takes rows from the window: the shown provider refits.
    entries(&mut nav).preview_for_test().resize(PHONE.width, 9);
    assert!(holding(&mut nav), "a refit provider is not ready");

    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Forward, PHONE).unwrap_err();
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, PHONE).unwrap();
    poll_opening(&mut nav, pending.as_ref().unwrap());
    assert_eq!(entries(&mut nav).selected_target().unwrap().0, zeta);
    assert!(preview_shown(&mut nav), "the unready provider was kept");
    assert!(
        holding(&mut nav),
        "the frame holds rather than show an empty pane"
    );
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    settle(entries(&mut nav));
    let target = entries(&mut nav).preview_target().unwrap();
    assert!(entries(&mut nav).preview_for_test().ready_for(&target));
}

/// A re-root that lands on the root row shows no preview, so it keeps none:
/// the next selection never paints the previous listing's preview.
#[test]
fn a_landing_on_the_root_row_keeps_no_preview() {
    let (fixture, alpha, _) = tree();
    let root = fixture.path.clone();
    let mut nav = directory_navigation(&root, SIZE);
    let layout = nav.app.frame_layout();
    entries(&mut nav).fit(layout);
    select(&mut nav, &root.join("zeta.txt"));
    assert!(preview_shown(&mut nav));
    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        alpha.clone(),
        None,
        SIZE,
    );
    poll_opening(&mut nav, opening.as_ref().unwrap());
    assert_eq!(entries(&mut nav).selected_target().unwrap().0, alpha);
    assert!(
        !preview_shown(&mut nav),
        "zeta.txt's preview was not carried"
    );
}

/// An empty-query step lists in tree order, so it starts from the
/// first-frame navigation load when that load already reached the saved
/// selection, and waits for the complete scan only when it has not.
#[test]
fn empty_query_steps_use_the_navigation_load_when_it_reaches_the_selection() {
    let fixture = FileFixture::new();
    for index in 0..40 {
        let deep = fixture.join(format!("d{index:02}/sub/deep"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(format!("needle{index:02}.txt")), "x\n").unwrap();
    }
    let root = fixture.path.clone();
    let small = ScreenSize {
        width: 100,
        height: 8,
    };
    // Back to a top-level directory: the navigation load reached it.
    let d02 = root.join("d02");
    let mut nav = directory_navigation(&root, small);
    discover(&mut nav);
    select(&mut nav, &d02);
    let opening = Opening::reroot(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        root.join("d00"),
        None,
        small,
    );
    install(&mut nav, opening);
    let mut pending = None;
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, small).unwrap();
    poll_opening(&mut nav, pending.as_ref().unwrap());
    let shown = entries(&mut nav);
    assert!(!shown.snapshot.discovery_complete(), "no complete scan");
    assert_eq!(shown.selected_target().unwrap().0, d02);
    assert!(!shown.pending_rows(), "installed rows are final");

    // A deep entry the first frame does not reach waits for the whole tree.
    let deep = root.join("d39/sub/deep/needle39.txt");
    let opening = Opening::reroot_selecting(
        &mut nav,
        &crate::mode::DIRECTORY_MODE,
        root.clone(),
        None,
        Some(deep.clone()),
        small,
    );
    poll_opening(&mut nav, opening.as_ref().unwrap());
    let shown = entries(&mut nav);
    assert!(shown.snapshot.discovery_complete());
    assert_eq!(shown.selected_target().unwrap().0, deep);
    assert!(!shown.pending_rows(), "installed rows are final");
}

#[test]
fn repeated_history_with_a_query_hiding_every_row_uses_the_full_body() {
    let (fixture, alpha, _) = tree();
    for width in [100, 54] {
        let size = ScreenSize { width, height: 20 };
        let mut nav = directory_navigation(&fixture.path, size);
        search(&mut nav, "unmatched", 3);
        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            alpha.clone(),
            None,
            size,
        );
        install(&mut nav, opening);
        search(&mut nav, "unmatched", 3);
        for direction in [HistoryDirection::Back, HistoryDirection::Forward].repeat(2) {
            let mut pending = None;
            Opening::travel(&mut nav, &mut pending, direction, size).unwrap();
            install(&mut nav, pending);
            let layout = nav.app.frame_layout();
            let entries = entries(&mut nav);
            assert_eq!(entries.query, "unmatched");
            assert!(entries.preview_target().is_none());
            assert_eq!(entries.allocations(layout).entries, layout.rects.body);
            assert_eq!(entries.allocations(layout).preview.width, 0);
        }
    }
}
