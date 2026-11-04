//! Symlinked and canonical spellings of one file share one live buffer
//! (window plan, =decision-resource-alias-identity=).
use super::*;

/// `b.org` reached through `alias/b.org`, a symlinked directory, and through
/// `b-alias.txt`, a symlink with another extension.
fn aliases(files: &Files) -> (PathBuf, PathBuf) {
    let directory = files.root.join("alias");
    std::os::unix::fs::symlink(&files.root, &directory).unwrap();
    let text = files.root.join("b-alias.txt");
    std::os::unix::fs::symlink(&files.b, &text).unwrap();
    (directory.join("b.org"), text)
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
