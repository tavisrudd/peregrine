use super::super::tests::{Tree, link_fixture, link_records};
use super::super::{Limits, PREVIEW_LIMITS, Policy};
use super::*;
use crate::tui::highlight_excerpt;
use std::os::unix::fs::symlink;

fn reads() -> usize {
    LINK_READS.with(std::cell::Cell::get)
}

/// Draw every row of `facts`, which resolves every link.
fn draw_all(facts: &Facts) {
    facts
        .summary("", 10_000, None, &WorkerPermit::for_test())
        .unwrap();
}

#[test]
fn links_resolve_when_their_rows_are_first_drawn() {
    let (tree, mut expected) = link_fixture();
    expected.sort();
    let facts = tree.facts();
    assert!(link_records(&facts).is_empty());
    draw_all(&facts);
    assert_eq!(link_records(&facts), expected);
    assert!(expected.iter().all(|(_, text, _)| !text.contains('\x1b')));
    let long = expected.iter().find(|(name, ..)| name == "long").unwrap();
    let entry = (1..facts.len())
        .find(|&entry| facts.relative_label(entry) == long.0)
        .unwrap();
    assert!(facts.link(entry).unwrap().cut);
}

#[test]
fn a_link_that_may_not_be_resolved_is_denied_not_broken() {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let tree = Tree::new();
    let locked = tree.0.join("locked");
    std::fs::create_dir(&locked).unwrap();
    symlink("locked/inner", tree.0.join("denied")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = Restore(locked.clone());
    if std::fs::metadata(locked.join("inner"))
        .err()
        .map(|error| error.kind())
        != Some(std::io::ErrorKind::PermissionDenied)
    {
        // Running as root, or a file system without permission checks.
        return;
    }
    let facts = tree.facts();
    draw_all(&facts);
    assert_eq!(
        link_records(&facts),
        [(
            "denied".to_owned(),
            "locked/inner".to_owned(),
            LinkTarget::Denied
        )]
    );
}

#[test]
fn links_beyond_the_drawn_rows_are_never_read() {
    let tree = Tree::new();
    tree.file("a.rs");
    symlink("a.rs", tree.0.join("shown-link.rs")).unwrap();
    std::fs::create_dir(tree.0.join("folded")).unwrap();
    for index in 0..40 {
        symlink("../a.rs", tree.0.join(format!("folded/link-{index:02}.rs"))).unwrap();
    }
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    // The root and its three entries fill the rows; `folded/` stays folded.
    let before = reads();
    let summary = facts.summary("", 4, None, &permit).unwrap();
    assert!(
        summary
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(&row.text).ends_with("folded/ …"))
    );
    assert_eq!(reads() - before, 1, "only the root-level link is read");
    assert_eq!(link_records(&facts).len(), 1);
    // A second projection of the same rows reads nothing again.
    let before = reads();
    facts.summary("", 4, None, &permit).unwrap();
    assert_eq!(reads(), before);
    // Rows that grow to list `folded/` read its links, once.
    let before = reads();
    draw_all(&facts);
    assert_eq!(reads() - before, 40);
    let before = reads();
    draw_all(&facts);
    assert_eq!(reads(), before);
}

#[test]
fn staged_scans_keep_what_the_first_frame_resolved() {
    let (tree, _) = link_fixture();
    let permit = WorkerPermit::for_test();
    let full = tree.facts();
    draw_all(&full);
    let records = link_records(&full);
    for cap in 1..=full.nodes[0].children().len() + 1 {
        let load = super::super::scan::start_navigation_capped(
            &tree.0,
            Policy::default(),
            Limits::default(),
            cap,
            &permit,
            highlight_excerpt,
        )
        .unwrap()
        .finish(4, &permit)
        .unwrap();
        let prefix = {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            let prefix = any.downcast_ref::<Facts>().unwrap();
            // The first frame's projection resolves the links it draws.
            prefix.summary("", 4, None, &permit).unwrap();
            for record in link_records(prefix) {
                assert!(records.contains(&record), "cap {cap}: {record:?}");
            }
            link_records(prefix).len()
        };
        let complete = match load.discovery {
            Some(discovery) => loop {
                if let Some(result) = discovery.poll() {
                    break result.unwrap();
                }
                std::thread::yield_now();
            },
            None => crate::entry_source::OwnedSnapshot::new(load.snapshot),
        };
        let snapshot: &dyn crate::entry_source::EntrySnapshot = &**complete;
        let any: &dyn std::any::Any = snapshot;
        let complete = any.downcast_ref::<Facts>().unwrap();
        // The continuation shares the first frame's cache.
        assert!(link_records(complete).len() >= prefix, "cap {cap}");
        let before = reads();
        draw_all(complete);
        assert_eq!(reads() - before, records.len() - prefix, "cap {cap}");
        assert_eq!(link_records(complete), records, "cap {cap}");
    }
}

#[test]
fn a_retained_preview_reuses_its_sources_records() {
    let (tree, _) = link_fixture();
    let permit = WorkerPermit::for_test();
    let full = tree.facts();
    draw_all(&full);
    for root in [tree.0.clone(), tree.0.join("nested")] {
        let retained = full.retained_preview(&root, 30, &permit).unwrap().unwrap();
        let fresh = super::super::scan::scan_preview(
            &root,
            Policy::default(),
            PREVIEW_LIMITS,
            30,
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        let rows = |facts: &Facts| {
            facts
                .summary("", 30, None, &permit)
                .unwrap()
                .rows
                .iter()
                .map(|row| pere_text::strip_ansi(&row.text))
                .collect::<Vec<_>>()
        };
        // The copied records draw without a read, as a fresh preview
        // draws after reading.
        let before = reads();
        let retained_rows = rows(&retained);
        assert_eq!(reads(), before, "{root:?}");
        assert_eq!(retained_rows, rows(&fresh), "{root:?}");
        assert!(!link_records(&fresh).is_empty());
        assert_eq!(link_records(&retained), link_records(&fresh), "{root:?}");
        assert!(
            retained.same_discovery(&fresh, &permit).unwrap(),
            "{root:?}"
        );
    }
}

#[test]
fn a_long_target_keeps_its_last_bytes() {
    let text = format!("{}{}", "é".repeat(300), "end/name");
    let (kept, cut) = link_text(text.as_bytes());
    assert!(cut);
    assert!(kept.len() <= LINK_TARGET_BYTES);
    assert!(kept.ends_with("end/name"));
    assert!(text.ends_with(&*kept));
    let (short, cut) = link_text(b"short/target");
    assert_eq!((&*short, cut), ("short/target", false));
}

#[test]
fn a_link_resolved_for_selection_is_read_once_and_cached() {
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let entry = (1..facts.len())
        .find(|&entry| facts.relative_label(entry) == "doclink")
        .unwrap();
    let permit = WorkerPermit::for_test();
    let before = reads();
    assert_eq!(
        facts.resolve_link(entry, &permit).unwrap(),
        Some(LinkTarget::Directory)
    );
    assert_eq!(
        facts.resolve_link(entry, &permit).unwrap(),
        Some(LinkTarget::Directory)
    );
    assert_eq!(reads() - before, 1);
    // Not a link: nothing to read.
    let docs = (1..facts.len())
        .find(|&entry| facts.relative_label(entry) == "docs")
        .unwrap();
    assert_eq!(facts.resolve_link(docs, &permit).unwrap(), None);
}

#[test]
fn only_a_passing_open_failure_leaves_links_unread() {
    use rustix::io::Errno;
    for error in [Errno::MFILE, Errno::NFILE, Errno::NOMEM, Errno::INTR] {
        assert!(transient(error), "{error:?}");
    }
    for error in [Errno::NOENT, Errno::ACCESS, Errno::NOTDIR, Errno::LOOP] {
        assert!(!transient(error), "{error:?}");
    }
}
