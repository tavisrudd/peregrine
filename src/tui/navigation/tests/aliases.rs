//! Symlinked and canonical spellings of one file share one live buffer
//! (window plan, =decision-resource-alias-identity=).
use super::*;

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

/// One buffer for `b.org` with two spellings: the primary window visits it
/// canonically and a split peer, selected, visits `alias/b.org`.
struct TwoSpellings {
    files: Files,
    alias: PathBuf,
    nav: Navigation,
    primary: crate::tui::window::WindowRef,
    peer: crate::tui::window::WindowRef,
    id: BufferId,
}

fn two_spellings(name: &str) -> TwoSpellings {
    let files = Files::new(name);
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let id = nav.selected_id.unwrap();
    let primary = nav.selected_window_ref();
    let peer = Files::split_peer(&mut nav, WIDTH, HEIGHT);
    assert!(nav.select_parked(peer));
    nav.follow_now(&files.link(&alias, Some("more"))).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    TwoSpellings {
        files,
        alias,
        nav,
        primary,
        peer,
        id,
    }
}

fn view_path(view: &Buffer) -> &Path {
    match view {
        Buffer::Document(document) => document.app.buffer.path(),
        Buffer::Source(view) => view.link_path(),
    }
}

/// The frame's bind step leaves every window's view on its own spelling.
fn assert_views_follow_visits(nav: &mut Navigation) {
    nav.bind_window_visits();
    let selected = nav
        .source_view
        .as_ref()
        .map_or_else(|| nav.app.buffer.path(), |view| view.link_path());
    assert_eq!(selected, nav.current_path);
    for window in nav.attached_windows.values() {
        if window.state.selected_id.is_some() {
            assert_eq!(view_path(&window.view), window.state.current_path);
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
    pere_text::strip_ansi(nav.app.modeline_text(WIDTH))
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
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let canonical = nav.selected_id.expect("b is registered");
    fold_first_heading(&mut nav);

    // Displayed: the alias names the buffer on screen, so only the visit
    // changes, and `q` history keeps the canonical spelling it left.
    nav.follow_now(&files.link(&alias, Some("more"))).unwrap();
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
    nav.follow_now(&files.link(&files.a, None)).unwrap();
    assert!(nav.buffers.contains(&(alias.clone(), None)));
    nav.follow_now(&files.link(&files.b, Some("more"))).unwrap();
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
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    fold_first_heading(&mut nav);
    nav.follow_now(&files.link(&files.a, None)).unwrap();
    // The `.txt` spelling opens a source view on its own; the live Org
    // buffer's interpretation wins.
    let Follow::Open(job) = nav
        .follow_source_link(
            FileLink {
                line: Some(5),
                ..files.link(&text, None)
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
    assert!(std::ptr::eq(nav.major_mode(), &crate::mode::ORG_MODE));
    assert!(nav.source_view.is_none());
    assert!(nav.app.folded.contains(&0));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
}

#[test]
fn killing_an_alias_visit_kills_the_shared_buffer() {
    let files = Files::new("alias-kill");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    nav.follow_now(&files.link(&alias, None)).unwrap();
    nav.follow_now(&files.link(&files.a, None)).unwrap();
    nav.forget_killed_buffer(&(alias.clone(), None));
    assert!(!nav.store.is_canonical(canonical));
    assert!(!nav.buffers.contains(&(alias.clone(), None)));
    // A later open admits a new buffer rather than resurrecting the old one.
    nav.follow_now(&files.link(&alias, None)).unwrap();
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
            &crate::mode::ORG_MODE,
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
    nav.follow_now(&files.link(&link, None)).unwrap();
    let row = nav.app.view.row_for_line(69).unwrap();
    nav.app.set_point_row(row);
    let saved = nav.location();
    assert_eq!(saved.path, link);
    assert_eq!(saved.mark.source_line, 69);
    nav.follow_now(&files.link(&files.b, None)).unwrap();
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
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let canonical = nav.selected_id.unwrap();
    nav.follow_now(&files.link(&alias, Some("more"))).unwrap();
    nav.follow_now(&files.link(&files.a, None)).unwrap();
    let list = nav.buffer_list(std::iter::empty());
    let shared: Vec<_> = list
        .entries
        .iter()
        .filter(|entry| entry.id == Some(canonical))
        .collect();
    assert_eq!(shared.len(), 1, "one entry for both spellings");
    assert!(!list
        .entries
        .iter()
        .any(|entry| entry.id.is_none() && (entry.key.0 == alias || entry.key.0 == files.b)));
}

#[test]
fn warm_visit_lookups_allocate_nothing() {
    let files = Files::new("alias-alloc");
    let (alias, _) = aliases(&files);
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    nav.follow_now(&files.link(&alias, Some("more"))).unwrap();
    let key = (files.b.clone(), None);
    let (shown, allocations) = crate::alloc_count::count_allocations(|| {
        nav.shows_resource(&key) && nav.visit_owner(&alias, None) == nav.selected_id
    });
    assert!(shown);
    assert_eq!(allocations, 0);
}

/// Two windows on one buffer under two spellings each follow, preview and
/// name their own spelling, also after a reload in the other window, after
/// `q` and after `b`; each keeps its own point.
#[test]
fn two_windows_keep_their_spelling_through_reload_return_and_marks() {
    let TwoSpellings {
        files,
        alias,
        mut nav,
        primary,
        peer,
        id,
    } = two_spellings("alias-two-windows");
    let alias_a = alias.parent().unwrap().join("a.org");
    let peer_line = nav.app.current_mark().unwrap().source_line;
    assert_views_follow_visits(&mut nav);
    // Reload in the peer rebuilds the primary's attached view from it.
    let Some(Visit::Pending(pending)) = nav.reload(WIDTH, HEIGHT) else {
        panic!("reload starts")
    };
    let opened = pending.job.wait_result().unwrap();
    assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
    assert_views_follow_visits(&mut nav);
    assert_eq!(followed_from_b(&mut nav), alias_a);
    assert!(modeline(&mut nav).contains("alias/b.org"));
    assert!(nav.select_parked(primary));
    assert_views_follow_visits(&mut nav);
    assert_eq!(nav.selected_id, Some(id));
    assert_eq!(nav.key(), (files.b.clone(), None));
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(!modeline(&mut nav).contains("alias/b.org"));
    assert_eq!(followed_from_b(&mut nav), files.a);
    let primary_line = nav.app.current_mark().unwrap().source_line;
    assert_ne!(primary_line, peer_line, "each window keeps its own point");
    // The peer follows into its own sibling, returns with `q`, and still
    // resolves from its spelling; `b` brings the mark back the same way.
    assert!(nav.select_parked(peer));
    assert_eq!(nav.app.current_mark().unwrap().source_line, peer_line);
    let mark = nav.location();
    nav.follow_now(&files.link(&alias_a, None)).unwrap();
    assert!(nav.app.source.contains("alias sentinel"));
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.key(), (alias.clone(), None));
    assert_views_follow_visits(&mut nav);
    assert_eq!(followed_from_b(&mut nav), alias_a);
    nav.follow_now(&files.link(&alias_a, None)).unwrap();
    let visit = nav.visit(mark, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.key(), (alias, None));
    assert_eq!(nav.selected_id, Some(id));
    assert_views_follow_visits(&mut nav);
    assert_eq!(followed_from_b(&mut nav), alias_a);
}

/// Navigation operations that install, rebuild or move views never leave a
/// view on another window's spelling once the frame binds it.
#[test]
fn every_view_shows_its_windows_spelling_through_navigation() {
    let TwoSpellings {
        files,
        alias,
        mut nav,
        primary,
        peer,
        ..
    } = two_spellings("alias-walk");
    assert_views_follow_visits(&mut nav);
    // A source open in place: the Rust file, then back.
    nav.follow_now(&files.link(&files.a, None)).unwrap();
    assert_views_follow_visits(&mut nav);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_views_follow_visits(&mut nav);
    // A second split from the alias window copies its spelling.
    let third = crate::tui::window::WindowRef {
        frame: crate::tui::window::FrameId(0),
        window: crate::tui::window::WindowId::at(98),
    };
    assert!(nav.split_window(third, WIDTH, HEIGHT));
    assert_views_follow_visits(&mut nav);
    assert_eq!(nav.attached_windows[&third].state.current_path, alias);
    // The primary reaches the alias spelling in place, then the canonical
    // one again; the other windows keep theirs.
    assert!(nav.select_parked(primary));
    nav.follow_now(&files.link(&alias, Some("B2"))).unwrap();
    assert_views_follow_visits(&mut nav);
    nav.follow_now(&files.link(&files.b, Some("B1"))).unwrap();
    assert_views_follow_visits(&mut nav);
    assert_eq!(nav.attached_windows[&peer].state.current_path, alias);
    // Killing the shared buffer from one spelling moves every window on.
    nav.forget_killed_buffer(&(alias.clone(), None));
    assert_views_follow_visits(&mut nav);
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
    nav.follow_now(&files.link(&files.b, None)).unwrap();
    let id = nav.selected_id.unwrap();
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let explicit = nav.major_mode();
    assert!(!std::ptr::eq(explicit, &crate::mode::ORG_MODE));
    nav.follow_now(&files.link(&files.a, None)).unwrap();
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
    nav.follow_now(&files.link(&alias, None)).unwrap();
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
    assert!(std::ptr::eq(nav.major_mode(), &crate::mode::ORG_MODE));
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
                &crate::mode::ORG_MODE,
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
