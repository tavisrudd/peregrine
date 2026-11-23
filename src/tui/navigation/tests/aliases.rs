//! Symlinked and canonical spellings of one file share one live buffer
//! (window plan, =decision-resource-alias-identity=).
use super::*;
use crate::retirement::Retired;
use crate::tui::PositionData;
use crate::tui::buffer::LineLinks;
use crate::tui::link_activation::LinkActivation;
use crate::tui::window::WindowRef;
use std::os::unix::fs::symlink;

/// `b.org` reached through `alias/b.org`, a symlink in its own directory
/// beside a distinct `alias/a.org` sentinel, and through `b-alias.txt`, a
/// symlink with another extension.
fn aliases(files: &Files) -> (PathBuf, PathBuf) {
    let directory = files.root.join("alias");
    fs::create_dir_all(&directory).unwrap();
    std::os::unix::fs::symlink(&files.b, directory.join("b.org")).unwrap();
    fs::write(directory.join("a.org"), "* Gamma\nalias sentinel\n").unwrap();
    let text = files.root.join("b-alias.txt");
    std::os::unix::fs::symlink(&files.b, &text).unwrap();
    (directory.join("b.org"), text)
}

/// One buffer for `b.org` with two spellings in a real two-window frame:
/// the left window visits it canonically and the right one, selected,
/// visits `alias/b.org`.
struct TwoSpellings {
    files: Files,
    alias: PathBuf,
    session: crate::tui::frame_state::SessionRuntime,
    primary: crate::tui::window::WindowRef,
    peer: crate::tui::window::WindowRef,
    id: BufferId,
}

fn two_spellings(name: &str) -> TwoSpellings {
    let files = Files::new(name);
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let id = nav.selected_id.unwrap();
    let mut session = session_for(nav, &files);
    let (primary, peer) = crate::tui::frame_state::tests::split_and_select(&mut session);
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&alias, Some("more"))).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    TwoSpellings {
        files,
        alias,
        session,
        primary,
        peer,
        id,
    }
}

#[test]
fn window_lookup_finds_an_aliased_visit() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        primary,
        peer,
        ..
    } = two_spellings("alias-window-lookup");
    let nav = &session.navigation;
    assert_eq!(nav.window_showing_resource(&alias, None), Some(peer));
    assert_eq!(nav.window_showing_resource(&files.b, None), Some(peer));
    assert_eq!(nav.window_showing_resource(&alias, Some("other")), None);

    assert!(session.select_window(primary.window));
    session
        .navigation
        .follow_now(&link_to(&files.a, None))
        .unwrap();
    let nav = &session.navigation;
    assert_eq!(nav.window_showing_resource(&alias, None), Some(peer));
    assert_eq!(nav.window_showing_resource(&files.b, None), Some(peer));
    assert_eq!(nav.window_showing_resource(&files.a, None), Some(primary));
    assert_eq!(
        nav.window_showing_resource(&files.root.join("missing"), None),
        None
    );
}

fn source_link_origin(view: &SourceView) -> PathBuf {
    view.link_origin(
        view.position_path(),
        (view.position_path().to_owned(), None),
        WindowRef::PRIMARY,
        LinkActivation {
            link: String::new(),
            prepared_offset: None,
            external: false,
            pointer: None,
        },
    )
    .physical_origin
}

fn view_path(view: &Buffer) -> PathBuf {
    match view {
        Buffer::Document(document) => document.app.buffer.path().to_owned(),
        Buffer::Source(view) => source_link_origin(view),
    }
}

fn view_label(view: &Buffer) -> &str {
    use crate::tui::modeline::ModelineData;
    match view {
        Buffer::Document(document) => document.app.modeline_path(),
        Buffer::Source(view) => view.modeline_path(),
    }
}

/// The label a view of `resource` in `mode` shows under `visit`.
fn label_under(
    mode: &'static pere_core::mode::MajorMode,
    visit: &Path,
    resource: &crate::resource::ResourceData,
) -> String {
    crate::tui::modeline::resource_label(mode, visit, resource.revision.as_deref(), resource)
}

/// Wrap `nav` in a session so tests can run the frame's own preparation.
fn session_for(nav: Navigation, files: &Files) -> crate::tui::frame_state::SessionRuntime {
    crate::tui::frame_state::tests::session_around(nav, files.root.clone(), WIDTH, 20)
}

/// One real frame preparation, which is where the frame binds views.
fn prepare_frame(session: &mut crate::tui::frame_state::SessionRuntime) {
    let mut scratch = Box::<crate::tui::frame_present::FrameScratch>::default();
    let _ = crate::tui::frame_present::prepare(session, false, false, scratch.as_mut()).unwrap();
}

/// Every window's view names its own window's spelling, by path and label;
/// a view on screen that is not the selected buffer's keeps its own path.
fn assert_views_follow_visits(nav: &Navigation) {
    let own = nav
        .displayed_identity
        .as_ref()
        .and_then(ProviderIdentity::runtime)
        .map(|runtime| runtime.buffer)
        == nav.selected_id;
    if own {
        let (path, label, mode, resource) = match &nav.source_view {
            Some(view) => {
                use crate::tui::modeline::ModelineData;
                (
                    source_link_origin(view),
                    view.modeline_path(),
                    view.major_mode(),
                    view.buffer.resource().clone(),
                )
            }
            None => {
                use crate::tui::modeline::ModelineData;
                (
                    nav.app.buffer.path().to_owned(),
                    nav.app.modeline_path(),
                    nav.app.buffer.major_mode(),
                    nav.app.buffer.resource().clone(),
                )
            }
        };
        assert_eq!(path, nav.current_path);
        if resource.identity.is_some() {
            assert_eq!(label, label_under(mode, &nav.current_path, &resource));
        }
    }
    for window in nav.attached_windows.values() {
        if window.state.selected_id.is_none() {
            continue;
        }
        let views = std::iter::once(&window.view).chain(window.alternate_view());
        for view in views {
            assert_eq!(view_path(view), window.state.current_path);
            let resource = view.resource_data();
            if resource.identity.is_some() {
                assert_eq!(
                    view_label(view),
                    label_under(view.major_mode(), &window.state.current_path, &resource)
                );
            }
        }
    }
}

/// Where following `b.org`'s link back to `a.org` leads from the selected
/// window, through the real activation and link transaction.
fn followed_from_b(nav: &mut Navigation) -> PathBuf {
    let raw = fs::read_to_string(nav.app.buffer.path()).unwrap();
    let document = nav.app.buffer.prepared_document().clone();
    crate::tui::link_activation::base_directory_tests::followed_path(
        nav,
        &document,
        &raw,
        "file:a.org::*Gamma",
    )
}

fn modeline(nav: &mut Navigation) -> String {
    pere_text::strip_ansi(nav.app.modeline_text(WIDTH, 0))
}

fn fold_first_heading(nav: &mut Navigation) {
    nav.app.select_heading(0);
    nav.app.set_fold(Some(true));
    assert!(nav.app.folded.contains(&0));
}

#[test]
fn spellings_share_one_buffer_and_folds_but_keep_their_visit() {
    let files = Files::new("alias-share");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let canonical = nav.selected_id.expect("b is registered");
    fold_first_heading(&mut nav);

    // Displayed: the alias names the buffer on screen, so only the visit
    // changes, and `q` history keeps the canonical spelling it left.
    nav.follow_now(&link_to(&alias, Some("more"))).unwrap();
    assert_eq!(nav.selected_id, Some(canonical));
    assert_eq!(nav.key(), (alias.clone(), None));
    assert!(nav.shows(&(alias.clone(), None)) && nav.shows(&(files.b.clone(), None)));
    assert!(nav.app.folded.contains(&0));
    assert_eq!(nav.file_history.last().unwrap().path, files.b);
    // The window's view, its modeline and its link preview name the visit.
    assert_eq!(nav.app.buffer.path(), alias);
    let label = modeline(&mut nav);
    assert!(label.contains("alias/b.org"), "{label}");

    // Buried: leaving for a.org buries the buffer under its alias visit; the
    // canonical spelling opens fresh, proves the same identity and shows the
    // buried buffer with its folds instead of a second buffer.
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    assert!(nav.buffers.contains(&(alias.clone(), None)));
    nav.follow_now(&link_to(&files.b, Some("more"))).unwrap();
    assert_eq!(nav.selected_id, Some(canonical));
    assert_eq!(nav.key(), (files.b.clone(), None));
    assert!(nav.app.folded.contains(&0));
    assert!(!nav.buffers.contains(&(alias.clone(), None)));
    let live: Vec<_> = nav
        .store
        .live_buffers()
        .filter(|buffer| buffer.id == canonical)
        .collect();
    assert_eq!(live.len(), 1);
}

#[test]
fn an_alias_with_another_extension_reuses_the_open_mode() {
    let files = Files::new("alias-mode");
    let (_, text) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    fold_first_heading(&mut nav);
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    // The `.txt` spelling opens a source view on its own; the live Org
    // buffer's interpretation wins.
    let Follow::Open(job) = nav
        .follow_source_link(
            FileLink {
                line: Some(5),
                ..link_to(&text, None)
            },
            WIDTH,
            HEIGHT,
        )
        .unwrap()
    else {
        panic!("a fresh spelling opens off the UI thread");
    };
    nav.finish_source_open(wait_for_open(&job));
    assert_eq!(nav.selected_id, Some(canonical));
    assert_eq!(nav.key(), (text, None));
    assert!(std::ptr::eq(
        nav.major_mode(),
        &crate::document::mode::ORG_MODE
    ));
    assert!(nav.source_view.is_none());
    assert!(nav.app.folded.contains(&0));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
}

#[test]
fn killing_an_alias_visit_kills_the_shared_buffer() {
    let files = Files::new("alias-kill");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    nav.follow_now(&link_to(&alias, None)).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    nav.forget_killed_buffer(&(alias.clone(), None));
    assert!(!nav.store.is_canonical(canonical));
    assert!(!nav.buffers.contains(&(alias.clone(), None)));
    // A later open admits a new buffer rather than resurrecting the old one.
    nav.follow_now(&link_to(&alias, None)).unwrap();
    assert_ne!(nav.selected_id, Some(canonical));
    assert_eq!(nav.key(), (alias, None));
}

#[test]
fn a_revision_never_aliases_the_disk_file() {
    let files = Files::new("alias-revision");
    let (alias, _) = aliases(&files);
    let mut store = BufferStore::default();
    let resource =
        crate::loading::read_file_snapshot(&files.b, &crate::worker::WorkerPermit::for_test())
            .unwrap();
    let identity = resource
        .identity
        .clone()
        .expect("disk snapshots prove identity");
    let revision = store
        .register(
            Provisional {
                key: ResourceKey(files.b.clone(), Some("HEAD".into())),
                payload: (),
            },
            &crate::document::mode::ORG_MODE,
        )
        .unwrap();
    let runtime = revision.lease.runtime();
    store.admit_resource(runtime, resource.clone()).unwrap();
    store.set_canonical(runtime.buffer).unwrap();
    assert_eq!(store.aliased(&identity), None);
    let alias_snapshot =
        crate::loading::read_file_snapshot(&alias, &crate::worker::WorkerPermit::for_test())
            .unwrap();
    assert_eq!(alias_snapshot.identity, Some(identity));
}

/// Policy (Tavis, 2026-11-04; window plan, =decision-resource-alias-identity=):
/// a saved mark whose buffer is gone follows its raw spelling as it resolves
/// now. A retargeted symlink opens the new target at the mark's saved line;
/// it is not refused.
#[test]
fn a_saved_mark_follows_a_retargeted_symlink_to_its_saved_line() {
    let files = Files::new("alias-mark-retarget");
    let link = files.root.join("link.org");
    std::os::unix::fs::symlink(&files.a, &link).unwrap();
    let other = files.root.join("other.org");
    let text: String = (0..120)
        .map(|line| format!("other line {line}\n"))
        .collect();
    fs::write(&other, text).unwrap();
    let mut nav = navigation_at(&files.b);
    nav.follow_now(&link_to(&link, None)).unwrap();
    let row = nav.app.view.row_for_line(69).unwrap();
    nav.app.set_point_row(row);
    let saved = nav.location();
    assert_eq!(saved.path, link);
    assert_eq!(saved.mark.source_line, 69);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.forget_killed_buffer(&(link.clone(), None));
    nav.release_unloaded_marks();
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.key(), (link, None));
    assert!(nav.app.source.starts_with("other line 0\n"));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 69);
}

#[test]
fn the_buffer_list_names_an_aliased_buffer_once() {
    let files = Files::new("alias-buffer-list");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    nav.follow_now(&link_to(&alias, Some("more"))).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let list = nav.buffer_list(std::iter::empty());
    let shared: Vec<_> = list
        .entries
        .iter()
        .filter(|entry| entry.id == Some(canonical))
        .collect();
    assert_eq!(shared.len(), 1, "one entry for both spellings");
    assert!(
        !list
            .entries
            .iter()
            .any(|entry| entry.id.is_none() && (entry.key.0 == alias || entry.key.0 == files.b))
    );
}

#[test]
fn warm_visit_lookups_allocate_nothing() {
    let files = Files::new("alias-alloc");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&alias, Some("more"))).unwrap();
    let key = (files.b.clone(), None);
    let (shown, allocations) = crate::alloc_count::count_allocations(|| {
        nav.shows_resource(&key) && nav.visit_owner(&alias, None) == nav.selected_id
    });
    assert!(shown);
    assert_eq!(allocations, 0);
}

/// Point on `b.org`'s link row with the link preview on, after a frame.
fn preview_link(session: &mut crate::tui::frame_state::SessionRuntime) -> Option<PathBuf> {
    let nav = &mut session.navigation;
    if nav.app.link_preview.is_none() {
        nav.app.toggle_link_preview();
    }
    let row = nav.app.link_hits()[0].row;
    nav.app.set_point_row(row);
    prepare_frame(session);
    let app = &mut session.navigation.app;
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(WIDTH, HEIGHT);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview_request_path().map(Path::to_owned)
}

/// Two windows on one buffer under two spellings each follow, preview and
/// name their own spelling, also after a reload in the other window, after
/// `q` and after `b`; each keeps its own point.
#[test]
fn two_windows_keep_their_spelling_through_reload_return_and_marks() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        primary,
        peer,
        id,
    } = two_spellings("alias-two-windows");
    let alias_a = alias.parent().unwrap().join("a.org");
    session.navigation.app.toggle_link_preview();
    assert_eq!(preview_link(&mut session).as_deref(), Some(alias.as_path()));
    let peer_line = session.navigation.app.current_mark().unwrap().source_line;
    assert_views_follow_visits(&session.navigation);
    // Reload in the peer rebuilds the primary's attached view from it.
    let nav = &mut session.navigation;
    let Some(Visit::Pending(pending)) = nav.reload(WIDTH, HEIGHT) else {
        panic!("reload starts")
    };
    let opened = pending.job.wait_result().unwrap();
    assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
    prepare_frame(&mut session);
    assert_views_follow_visits(&session.navigation);
    let nav = &mut session.navigation;
    assert_eq!(followed_from_b(nav), alias_a);
    assert!(modeline(nav).contains("alias/b.org"));
    assert!(session.select_window(primary.window));
    let nav = &mut session.navigation;
    nav.app.set_point_row(nav.app.view.row_for_line(4).unwrap());
    prepare_frame(&mut session);
    assert_views_follow_visits(&session.navigation);
    let nav = &mut session.navigation;
    assert_eq!(nav.selected_id, Some(id));
    assert_eq!(nav.key(), (files.b.clone(), None));
    assert!(!modeline(nav).contains("alias/b.org"));
    assert_eq!(followed_from_b(nav), files.a);
    let primary_line = nav.app.current_mark().unwrap().source_line;
    assert_ne!(primary_line, peer_line, "each window keeps its own point");
    // The peer follows into its own sibling, returns with `q`, and still
    // resolves and previews from its spelling; `b` brings the mark back the
    // same way.
    assert!(session.select_window(peer.window));
    let nav = &mut session.navigation;
    let mark = nav.location();
    assert!(nav.app.link_preview.is_some(), "preview on before follow");
    nav.follow_now(&link_to(&alias_a, None)).unwrap();
    assert!(nav.app.source.contains("alias sentinel"));
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(nav, visit);
    assert_eq!(nav.key(), (alias.clone(), None));
    assert!(
        nav.app.link_preview.is_some(),
        "preview mode survives q return"
    );
    prepare_frame(&mut session);
    assert_views_follow_visits(&session.navigation);
    assert_eq!(followed_from_b(&mut session.navigation), alias_a);
    assert_eq!(preview_link(&mut session).as_deref(), Some(alias.as_path()));
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&alias_a, None)).unwrap();
    let visit = nav.visit(mark, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(nav, visit);
    assert_eq!(nav.key(), (alias.clone(), None));
    assert_eq!(nav.selected_id, Some(id));
    prepare_frame(&mut session);
    assert_views_follow_visits(&session.navigation);
    assert_eq!(followed_from_b(&mut session.navigation), alias_a);
    assert_eq!(preview_link(&mut session).as_deref(), Some(alias.as_path()));
}

/// Navigation operations that install, rebuild or move views never leave a
/// view on another window's spelling once the frame has prepared; the test
/// never runs the writer itself.
#[test]
fn every_view_shows_its_windows_spelling_through_navigation() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        primary,
        peer,
        ..
    } = two_spellings("alias-walk");
    let step = |session: &mut crate::tui::frame_state::SessionRuntime| {
        prepare_frame(session);
        assert_views_follow_visits(&session.navigation);
    };
    step(&mut session);
    // A source view of another file, then back with `q`.
    let nav = &mut session.navigation;
    let Follow::Open(job) = nav
        .follow_source_link(link_to(&files.rust, None), WIDTH, HEIGHT)
        .unwrap()
    else {
        panic!("the source file opens off the UI thread");
    };
    nav.finish_source_open(wait_for_open(&job));
    assert!(nav.source_view.is_some());
    step(&mut session);
    let nav = &mut session.navigation;
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(nav, visit);
    step(&mut session);
    // A picker preview of another file placed in the window keeps its own
    // path and label, then the buffer comes back.
    let preview = open_document(&files.a);
    let nav = &mut session.navigation;
    let shown = nav.replace_display(DisplayedParts {
        identity: ProviderIdentity::provisional((files.a.clone(), None).into()),
        app: preview.app,
        source_view: None,
        stage_rx: None,
    });
    prepare_frame(&mut session);
    let nav = &mut session.navigation;
    assert_eq!(nav.app.buffer.path(), files.a);
    assert!(modeline(nav).contains("a.org"));
    drop(nav.replace_display(shown));
    step(&mut session);
    // A second split from the alias window copies its spelling.
    let third = crate::tui::window::WindowRef {
        frame: crate::tui::window::FrameId(0),
        window: crate::tui::window::WindowId::at(98),
    };
    let nav = &mut session.navigation;
    assert!(nav.split_window(third, WIDTH, HEIGHT));
    step(&mut session);
    assert_eq!(
        session.navigation.attached_windows[&third]
            .state
            .current_path,
        alias
    );
    // A mode change in the alias window parks the other windows' old views.
    let visit = session.navigation.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut session.navigation, visit);
    step(&mut session);
    let visit = session.navigation.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut session.navigation, visit);
    step(&mut session);
    // The primary reaches the alias spelling in place, then the canonical
    // one again; the other windows keep theirs.
    assert!(session.select_window(primary.window));
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&alias, Some("B2"))).unwrap();
    step(&mut session);
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&files.b, Some("B1"))).unwrap();
    step(&mut session);
    assert_eq!(
        session.navigation.attached_windows[&peer]
            .state
            .current_path,
        alias
    );
    // Killing the shared buffer from one spelling moves every window on.
    session
        .navigation
        .forget_killed_buffer(&(alias.clone(), None));
    step(&mut session);
}

/// The frame's preparation runs the writer: a view left on another spelling
/// is back on its window's before the frame paints.
#[test]
fn frame_preparation_binds_every_view() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        ..
    } = two_spellings("alias-prepare");
    session.navigation.app.visit_as(&files.b);
    for window in session.navigation.attached_windows.values_mut() {
        window.view.visit_as(&alias);
    }
    prepare_frame(&mut session);
    assert_views_follow_visits(&session.navigation);
    assert_eq!(session.navigation.app.buffer.path(), alias);
}

/// The warm writer with two windows on two spellings allocates nothing.
#[test]
fn warm_bind_window_visits_allocates_nothing() {
    let TwoSpellings { mut session, .. } = two_spellings("alias-bind-alloc");
    let nav = &mut session.navigation;
    nav.bind_window_visits();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            nav.bind_window_visits();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn selected_source_receives_window_visit_without_changing_document_shell() {
    let files = Files::new("alias-source-bind");
    let alias = files.root.join("source-alias.rs");
    symlink(&files.rust, &alias).unwrap();
    let mut nav = navigation_at(&files.a);
    match nav
        .follow_source_link(link_to(&files.rust, None), WIDTH, HEIGHT)
        .unwrap()
    {
        Follow::Open(job) => nav.finish_source_open(wait_for_open(&job)),
        Follow::Shown => panic!("source must open"),
    }
    let shell_path = nav.app.buffer.path().to_path_buf();
    assert_eq!(
        source_link_origin(nav.source_view.as_ref().unwrap()),
        files.rust
    );
    nav.primary.current_path = alias.clone();

    nav.bind_window_visits();

    assert_eq!(nav.primary.current_path, alias);
    assert_eq!(source_link_origin(nav.source_view.as_ref().unwrap()), alias);
    assert_eq!(nav.app.buffer.path(), shell_path);
}

/// Link spelling rule (supervisor's call): a link naming another spelling of
/// the file a window shows makes that spelling the window's visit, both ways
/// and on the in-place routes.
#[test]
fn a_link_to_another_spelling_of_the_shown_file_moves_the_visit() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        id,
        ..
    } = two_spellings("alias-link-rule");
    let nav = &mut session.navigation;
    // The alias window follows a canonical link to a heading in place, and
    // `q` restores the alias spelling, visit and modeline.
    nav.follow_now(&link_to(&files.b, Some("B2"))).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    assert_eq!(nav.key(), (files.b.clone(), None));
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(!modeline(nav).contains("alias/b.org"));
    let visit = nav
        .bury_buffer(WIDTH, HEIGHT)
        .expect("the alias visit is in history");
    finish_pending_visit(nav, visit);
    assert_eq!(nav.selected_id, Some(id));
    assert_eq!(nav.key(), (alias.clone(), None));
    nav.bind_window_visits();
    assert_eq!(nav.app.buffer.path(), alias);
    assert!(modeline(nav).contains("alias/b.org"));
    // And back: the canonical spelling follows the alias link, and `q`
    // restores the canonical spelling.
    nav.follow_now(&link_to(&files.b, Some("B2"))).unwrap();
    nav.follow_now(&link_to(&alias, Some("B1"))).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    assert_eq!(nav.key(), (alias.clone(), None));
    assert_eq!(nav.app.buffer.path(), alias);
    let visit = nav
        .bury_buffer(WIDTH, HEIGHT)
        .expect("the canonical visit is in history");
    finish_pending_visit(nav, visit);
    assert_eq!(nav.key(), (files.b.clone(), None));
    nav.bind_window_visits();
    assert!(!modeline(nav).contains("alias/b.org"));
    nav.follow_now(&link_to(&alias, Some("B1"))).unwrap();
    assert_eq!(nav.key(), (alias.clone(), None));
    // A source view shown in place follows the same rule, and its landing
    // mark records the followed spelling.
    let text = files.root.join("code-alias.rs");
    std::os::unix::fs::symlink(&files.rust, &text).unwrap();
    let open = |nav: &mut Navigation, path: &Path| {
        let link = FileLink {
            line: Some(3),
            ..link_to(path, None)
        };
        match nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() {
            Follow::Open(job) => nav.finish_source_open(wait_for_open(&job)),
            Follow::Shown => {}
        }
    };
    open(nav, &files.rust);
    let source = nav.selected_id;
    open(nav, &text);
    assert_eq!(nav.selected_id, source);
    assert_eq!(nav.key(), (text.clone(), None));
    assert_eq!(source_link_origin(nav.source_view.as_ref().unwrap()), text);
    open(nav, &files.rust);
    assert_eq!(nav.key(), (files.rust.clone(), None));
    assert_eq!(
        source_link_origin(nav.source_view.as_ref().unwrap()),
        files.rust
    );
}

/// A kill while an open of the alias is still pending leaves that open a
/// fresh buffer, and a reload afterwards stays on it.
#[test]
fn a_kill_during_a_pending_alias_open_never_resurrects_the_buffer() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        primary,
        id,
        ..
    } = two_spellings("alias-pending-kill");
    assert!(session.select_window(primary.window));
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let Follow::Open(job) = nav.follow_document_link(&link_to(&alias, Some("more")), WIDTH, HEIGHT)
    else {
        panic!("the alias opens off the UI thread");
    };
    let mut opened = wait_for_opened(&job);
    let Opened::RetainedDocumentOpen(retained) = &mut opened else {
        panic!("retained document result expected")
    };
    // Give the rejected document a unique projection so its final owner is
    // observable independently of the other window's shared render cache.
    retained.opened.buffer.app.view =
        Arc::new(Retired::new(crate::render::RenderOutput::default()));
    let projection = Arc::downgrade(&retained.opened.buffer.app.view);
    assert_eq!(Arc::strong_count(&retained.opened.buffer.app.view), 1);
    nav.forget_killed_buffer(&(files.b.clone(), None));
    nav.forget_killed_buffer(&(alias.clone(), None));
    assert!(!nav.store.is_canonical(id));
    let (entered, entry) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    nav.disposal.gate = Some(Box::new(move || {
        entered
            .send((
                std::thread::current().id(),
                WorkerPermit::current().is_some(),
            ))
            .unwrap();
        held.recv_timeout(Duration::from_secs(10)).unwrap();
    }));
    let mut result = nav.finish_open(opened, WIDTH, HEIGHT).unwrap();
    assert!(
        projection.upgrade().is_some(),
        "rejected projection waits for retirement"
    );
    nav.after_entry_present(crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    let (thread, worker_owned) = entry.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(thread, std::thread::current().id());
    assert!(worker_owned);
    assert!(
        projection.upgrade().is_some(),
        "worker still owns projection"
    );
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while projection.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "worker releases the rejected projection"
        );
        std::thread::yield_now();
    }
    while let Finished::Next(job) = result {
        result = nav
            .finish_open(wait_for_opened(&job), WIDTH, HEIGHT)
            .unwrap();
    }
    let fresh = nav.selected_id.expect("the open admits a buffer");
    assert_ne!(fresh, id);
    assert_eq!(nav.key(), (alias.clone(), None));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
    let Some(Visit::Pending(pending)) = nav.reload(WIDTH, HEIGHT) else {
        panic!("reload starts")
    };
    let opened = pending.job.wait_result().unwrap();
    assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
    assert_eq!(nav.selected_id, Some(fresh));
    assert_eq!(nav.key(), (alias, None));
    assert!(!nav.store.is_canonical(id));
}

#[test]
fn rejected_document_open_uses_the_same_disposal_owner() {
    let TwoSpellings {
        files,
        alias,
        mut session,
        primary,
        ..
    } = two_spellings("alias-rejected-document");
    assert!(session.select_window(primary.window));
    let nav = &mut session.navigation;
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let Follow::Open(job) = nav.follow_document_link(&link_to(&alias, None), WIDTH, HEIGHT) else {
        panic!("the alias opens off the UI thread");
    };
    let Opened::RetainedDocumentOpen(mut retained) = wait_for_opened(&job) else {
        panic!("retained document result expected")
    };
    retained.opened.buffer.app.view =
        Arc::new(Retired::new(crate::render::RenderOutput::default()));
    let projection = Arc::downgrade(&retained.opened.buffer.app.view);
    nav.forget_killed_buffer(&(files.b.clone(), None));
    nav.forget_killed_buffer(&(alias, None));
    assert!(
        nav.finish_open(Opened::Document(retained.opened), WIDTH, HEIGHT)
            .is_err()
    );
    assert!(projection.upgrade().is_some());
    nav.after_entry_present(crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while projection.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "worker releases the rejected projection"
        );
        std::thread::yield_now();
    }
}

/// An explicit mode on the buffer stays its own interpretation: another
/// spelling joins that buffer rather than adding an Org buffer beside it.
/// The explicit view is a buried source view, which cannot show before its
/// highlighting resumes, so the automatic Org candidate becomes the buffer's
/// newest interpretation (a recorded limit) while the explicit one stays
/// separate and the buffer keeps one id.
#[test]
fn an_explicit_mode_stays_the_buffers_interpretation_across_spellings() {
    let files = Files::new("alias-explicit");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let id = nav.selected_id.unwrap();
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let explicit = nav.major_mode();
    assert!(!std::ptr::eq(explicit, &crate::document::mode::ORG_MODE));
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let explicit_runtime = nav
        .buffers
        .buried
        .iter()
        .find_map(|entry| {
            entry
                .buffer
                .runtime()
                .filter(|runtime| runtime.buffer == id)
        })
        .expect("the explicit interpretation is buried");
    nav.follow_now(&link_to(&alias, None)).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    let shown = nav
        .displayed_identity
        .as_ref()
        .and_then(ProviderIdentity::runtime);
    assert_ne!(
        shown,
        Some(explicit_runtime),
        "interpretations stay separate"
    );
    assert!(std::ptr::eq(
        nav.major_mode(),
        &crate::document::mode::ORG_MODE
    ));
    assert_eq!(
        nav.store
            .live_buffers()
            .filter(|buffer| buffer.id == id)
            .count(),
        1
    );
}

/// Store-level identity lifecycle: a retargeted refresh re-keys the index, a
/// second canonical holder never steals it, kills and slot reuse never
/// resurrect an entry, and resources without a proof (providers, revisions)
/// never alias.
#[test]
fn identity_index_follows_retargets_and_never_resurrects() {
    let files = Files::new("alias-index");
    let link = files.root.join("link.org");
    std::os::unix::fs::symlink(&files.a, &link).unwrap();
    let permit = crate::worker::WorkerPermit::for_test();
    let snapshot = |path: &Path| crate::loading::read_file_snapshot(path, &permit).unwrap();
    let register = |store: &mut BufferStore, path: &Path, resource| {
        let provider = store
            .register(
                Provisional {
                    key: ResourceKey(path.to_owned(), None),
                    payload: (),
                },
                &crate::document::mode::ORG_MODE,
            )
            .unwrap();
        let runtime = provider.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.set_canonical(runtime.buffer).unwrap();
        provider
    };
    let mut store = BufferStore::default();
    let first = snapshot(&link);
    let a = first.identity.clone().unwrap();
    let held = register(&mut store, &link, first);
    let id = held.lease.runtime().buffer;
    assert_eq!(store.aliased(&a), Some(id));
    // Another canonical buffer with the same proof does not take the entry.
    let other = register(&mut store, &files.a, snapshot(&files.a));
    assert_ne!(other.lease.runtime().buffer, id);
    assert_eq!(store.aliased(&a), Some(id));
    drop(other);
    // Retarget and refresh through the raw key: the index moves with it.
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&files.b, &link).unwrap();
    let retargeted = snapshot(&link);
    let b = retargeted.identity.clone().unwrap();
    store
        .admit_resource(held.lease.runtime(), retargeted)
        .unwrap();
    assert_eq!(store.aliased(&a), None);
    assert_eq!(store.aliased(&b), Some(id));
    // Kill, then reuse the slot for another file: nothing comes back.
    store.kill(id).unwrap();
    assert_eq!(store.aliased(&b), None);
    let reused = register(&mut store, &files.rust, snapshot(&files.rust));
    assert_ne!(reused.lease.runtime().buffer, id);
    assert_eq!(store.aliased(&a), None);
    assert_eq!(store.aliased(&b), None);
    // A provider-style resource carries no proof and is never indexed.
    let unproved = crate::resource::ResourceData::new(b"* Provider\n".to_vec(), None);
    let provider = register(&mut store, &files.b, unproved);
    assert_eq!(store.aliased(&b), None);
    drop(provider);
}
