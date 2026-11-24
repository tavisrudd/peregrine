use super::*;
use crate::paths::excluded_listing_path;
use crate::tui::highlight_excerpt;
use ignore::WalkBuilder;

#[test]
fn limits_past_the_packed_node_record_are_refused() {
    assert!(check_limits(Limits::default()).is_ok());
    let largest = Limits {
        nodes: u32::MAX as usize - 1,
        bytes: u32::MAX as usize,
        depth: usize::from(u16::MAX),
    };
    assert!(check_limits(largest).is_ok());
    let tree = super::super::tests::Tree::new();
    tree.file("a.rs");
    for limits in [
        Limits {
            bytes: u32::MAX as usize + 1,
            ..largest
        },
        Limits {
            nodes: u32::MAX as usize,
            ..largest
        },
        Limits {
            depth: usize::from(u16::MAX) + 1,
            ..largest
        },
    ] {
        let error = scan(
            &tree.0,
            Policy::default(),
            limits,
            &WorkerPermit::for_test(),
            highlight_excerpt,
        )
        .err()
        .unwrap();
        assert_eq!(error, "Directory limits exceed the packed node record");
    }
}

/// The scan this module used to run, one `ignore` walker per directory,
/// kept as the reference for ignore-rule parity.
fn walker_scan(root: &Path, policy: Policy, limits: Limits) -> Facts {
    let mut facts = Facts::seed(root, policy, highlight_excerpt);
    let mut links = LinkReader::default();
    if let Some(resolved) = links.read_root(root) {
        attach_root_link(&mut facts, links.text(), resolved);
    }
    let mut queue = VecDeque::from([0]);
    while let Some(parent) = queue.pop_front() {
        if facts.nodes[parent].depth() >= limits.depth {
            facts.nodes[parent].state = Children::DepthLimited;
            for entry in queue.drain(..) {
                facts.nodes[entry].state = Children::DepthLimited;
            }
            facts.limit = Some(Limit::Depth);
            break;
        }
        let path = facts.path(parent);
        let mut builder = WalkBuilder::new(&path);
        builder
            .max_depth(Some(1))
            .follow_links(false)
            .hidden(!policy.hidden)
            .ignore(!policy.no_ignore)
            .git_ignore(!policy.no_ignore)
            .git_global(!policy.no_ignore)
            .git_exclude(!policy.no_ignore);
        let start = facts.nodes.len();
        let mut unreadable = false;
        for entry in builder.build() {
            let Ok(entry) = entry else {
                unreadable = true;
                continue;
            };
            if entry.depth() == 0 {
                continue;
            }
            let file_type = entry.file_type().unwrap();
            let name = entry.file_name();
            let kind = if file_type.is_symlink() {
                EntryKind::Symlink
            } else if file_type.is_dir() {
                EntryKind::Directory
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            if kind == EntryKind::Directory
                && crate::paths::JUNK_DIRECTORIES
                    .iter()
                    .any(|excluded| name == OsStr::new(excluded))
            {
                continue;
            }
            if kind != EntryKind::Directory && excluded_listing_path(entry.path()) {
                continue;
            }
            // Links are read as discovery reads them; this reference checks
            // ignore-rule parity, not link reading.
            let link = (kind == EntryKind::Symlink).then(|| {
                let resolved = links.read(&path, name);
                (links.text(), resolved)
            });
            if !push_accepted(&mut facts, limits, parent, name, kind, link) {
                break;
            }
        }
        let end = facts.nodes.len();
        sort_children(&mut facts.nodes[start..end], &facts.names);
        facts.nodes[parent].set_children(start..end);
        if unreadable {
            facts.unreadable_directories += 1;
        }
        facts.nodes[parent].state = if facts.limit.is_some() {
            Children::Pending
        } else if unreadable {
            Children::Unreadable
        } else {
            Children::Complete
        };
        if facts.limit.is_some() {
            break;
        }
        queue.extend((start..end).filter(|entry| facts.is_dir(*entry)));
    }
    facts.discovery_complete = true;
    facts
}

fn paths(facts: &Facts) -> Vec<String> {
    (1..facts.len())
        .map(|entry| facts.relative_label(entry))
        .collect()
}

#[test]
fn compiled_ignore_rules_match_the_per_directory_walker() {
    let tree = super::super::tests::Tree::new();
    let write = |path: &str, text: &str| {
        let path = tree.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    // Rules above the scan root: an ignore file outside the repository,
    // the repository's own ignore files and its exclude file.
    write("outer/.ignore", "outer-ignored.org\n!kept-by-ignore.log\n");
    write("outer/repo/.git/info/exclude", "excluded-*.org\n");
    write(
        "outer/repo/.gitignore",
        "*.log\n/build/\nsub/anchored/*.org\n!important.log\n",
    );
    for file in [
        "a.org",
        "b.log",
        "important.log",
        "kept-by-ignore.log",
        "outer-ignored.org",
        "excluded-1.org",
        ".hidden.org",
        ".shown",
        "local-x.org",
        "picture.png",
        "build/x.org",
        "anchored/gone.org",
        "anchored/kept.md",
        "child/local-y.org",
        "child/b2.log",
        "child/b3.log",
        "child/grand/local-z.org",
        "inner/c.log",
        "inner/local-w.org",
        "__pycache__/x.org",
        ".dot-dir/y.org",
    ] {
        write(&format!("outer/repo/sub/{file}"), "text");
    }
    write("outer/repo/sub/.gitignore", "local-*\n!.shown\n");
    write("outer/repo/sub/child/.ignore", "!local-y.org\n");
    write("outer/repo/sub/child/.gitignore", "!b2.log\n");
    // A nested repository ends the parent repository's Git rules.
    std::fs::create_dir_all(tree.0.join("outer/repo/sub/inner/.git")).unwrap();
    std::os::unix::fs::symlink(tree.0.join("outer/repo/sub"), tree.0.join("sub-link")).unwrap();
    let permit = WorkerPermit::for_test();
    for root in [tree.0.join("outer/repo/sub"), tree.0.join("sub-link")] {
        for (hidden, no_ignore) in [(false, false), (true, false), (false, true), (true, true)] {
            let policy = Policy { hidden, no_ignore };
            let expected = walker_scan(&root, policy, Limits::default());
            let actual =
                scan(&root, policy, Limits::default(), &permit, highlight_excerpt).unwrap();
            assert_eq!(paths(&actual), paths(&expected), "{root:?} {policy:?}");
            assert_eq!(
                actual.unreadable_directories, expected.unreadable_directories,
                "{root:?} {policy:?}"
            );
            assert!(
                actual.same_discovery(&expected, &permit).unwrap(),
                "{root:?} {policy:?}"
            );
        }
        let facts = scan(
            &root,
            Policy::default(),
            Limits::default(),
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        let listed = paths(&facts);
        for shown in [
            "a.org",
            "important.log",
            "kept-by-ignore.log",
            ".shown",
            "build/x.org",
            "anchored/kept.md",
            "child/local-y.org",
            "child/b2.log",
            "inner/c.log",
            "inner/local-w.org",
        ] {
            assert!(
                listed.iter().any(|path| path == shown),
                "{shown}: {listed:?}"
            );
        }
        for hidden in [
            "b.log",
            "outer-ignored.org",
            "excluded-1.org",
            ".hidden.org",
            "local-x.org",
            "picture.png",
            "anchored/gone.org",
            "child/b3.log",
            "child/grand/local-z.org",
            "__pycache__",
        ] {
            assert!(
                !listed.iter().any(|path| path == hidden),
                "{hidden}: {listed:?}"
            );
        }
        assert_eq!(facts.unreadable_directories, 0, "{listed:?}");
    }
}

/// Ignore files and repository markers found through the directory's own
/// listing give the walker's results: `.jj` roots, a dangling `.git` link
/// that is no repository, a differently cased name that is no ignore file,
/// nested `.ignore` over `.gitignore`, and a directory larger than the
/// listing window, also when a capped first frame suspends it.
#[test]
fn listed_ignore_files_match_the_per_directory_walker() {
    let tree = super::super::tests::Tree::new();
    let write = |path: &str, text: &str| {
        let path = tree.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    std::fs::create_dir_all(tree.0.join("jj/.jj")).unwrap();
    write("jj/.gitignore", "*.log\n");
    write("jj/sub/.ignore", "!keep.log\n");
    write("jj/sub/.GITIGNORE", "*.org\n");
    for file in ["jj/a.org", "jj/a.log", "jj/sub/keep.log", "jj/sub/drop.log"] {
        write(file, "text");
    }
    write("jj/sub/x.org", "text");
    write("plain/.gitignore", "*.org\n");
    write("plain/p.org", "text");
    std::os::unix::fs::symlink(tree.0.join("missing"), tree.0.join("plain/.git")).unwrap();
    std::fs::create_dir_all(tree.0.join("git/.git")).unwrap();
    for index in 0..LISTING_WINDOW + 40 {
        write(&format!("git/wide/w-{index:04}.org"), "text");
    }
    write("git/wide/.gitignore", "w-1*.org\n");
    write("git/wide/deeper/.ignore", "*.md\n");
    write("git/wide/deeper/d.md", "text");
    write("git/wide/deeper/d.org", "text");
    let permit = WorkerPermit::for_test();
    for (hidden, no_ignore) in [(false, false), (true, false), (false, true)] {
        let policy = Policy { hidden, no_ignore };
        let expected = walker_scan(&tree.0, policy, Limits::default());
        let actual = scan(
            &tree.0,
            policy,
            Limits::default(),
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        assert_eq!(paths(&actual), paths(&expected), "{policy:?}");
        assert!(
            actual.same_discovery(&expected, &permit).unwrap(),
            "{policy:?}"
        );
    }
    let listed = paths(
        &scan(
            &tree.0,
            Policy::default(),
            Limits::default(),
            &permit,
            highlight_excerpt,
        )
        .unwrap(),
    );
    for shown in ["jj/a.org", "jj/sub/keep.log", "jj/sub/x.org", "plain/p.org"] {
        assert!(listed.iter().any(|path| path == shown), "{shown}");
    }
    for hidden in ["jj/a.log", "jj/sub/drop.log", "git/wide/w-1000.org"] {
        assert!(!listed.iter().any(|path| path == hidden), "{hidden}");
    }
    assert!(listed.iter().any(|path| path == "git/wide/w-0999.org"));
    assert!(listed.iter().any(|path| path == "git/wide/deeper/d.org"));
    assert!(!listed.iter().any(|path| path == "git/wide/deeper/d.md"));
    // A cap below the wide directory's size suspends its enumeration
    // before the listing shows whether `.gitignore` is in it.
    let root = tree.0.join("git");
    let full = walker_scan(&root, Policy::default(), Limits::default());
    for cap in [1, 5, LISTING_WINDOW, LISTING_WINDOW + 40] {
        let load = start_navigation_capped(
            &root,
            Policy::default(),
            Limits::default(),
            cap,
            &permit,
            highlight_excerpt,
        )
        .unwrap()
        .finish(30, &permit)
        .unwrap();
        assert!(wait(load).same_entries(&full, &permit).unwrap(), "{cap}");
        let mut scanner = Scanner::new(
            &root.join("wide"),
            Policy::default(),
            Limits::default(),
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        let entries = std::fs::read_dir(root.join("wide")).unwrap().count();
        assert_eq!(
            scanner.visit_next_capped(Some(cap), &permit).unwrap(),
            if cap < entries {
                Step::Suspended
            } else {
                Step::Visited
            },
            "{cap}"
        );
        let expected = walker_scan(&root.join("wide"), Policy::default(), Limits::default());
        assert!(
            scanner
                .finish(&permit)
                .unwrap()
                .same_discovery(&expected, &permit)
                .unwrap()
        );
    }
}

/// Git skips a malformed glob and applies the file's other lines, so the
/// directories below it stay readable. The `ignore` walker this scanner
/// replaced marked them unreadable.
#[test]
fn malformed_ignore_line_is_skipped_and_other_rules_still_apply() {
    let tree = super::super::tests::Tree::new();
    let write = |path: &str, text: &str| {
        let path = tree.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    std::fs::create_dir_all(tree.0.join(".git")).unwrap();
    // A rule before the bad line, the bad lines, a rule after them and a
    // negation that follows.
    write(".gitignore", "*.log\n[abc\nx{y\nlocal-*\n!important.log\n");
    for file in [
        "a.log",
        "important.log",
        "local-x.org",
        "keep.org",
        "sub/kid/f.org",
        "sub/kid/g.log",
        "sub/kid/local-y.org",
    ] {
        write(file, "text");
    }
    write("sub/.gitignore", "{broken\n*.tmp\n");
    write("sub/kid/z.tmp", "text");
    let permit = WorkerPermit::for_test();
    let facts = scan(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let listed = paths(&facts);
    for shown in ["keep.org", "important.log", "sub/kid/f.org"] {
        assert!(
            listed.iter().any(|path| path == shown),
            "{shown}: {listed:?}"
        );
    }
    for hidden in [
        "a.log",
        "local-x.org",
        "sub/kid/g.log",
        "sub/kid/local-y.org",
        "sub/kid/z.tmp",
    ] {
        assert!(
            !listed.iter().any(|path| path == hidden),
            "{hidden}: {listed:?}"
        );
    }
    assert_eq!(facts.unreadable_directories, 0, "{listed:?}");
    assert!(facts.discovery_complete);
    assert!(!facts.partial(), "{listed:?}");
}

/// Parity on a real checkout: `PERE_DIRECTORY_PARITY_ROOT=DIR cargo test
/// --release walker_parity_on_a_real_tree -- --ignored`.
#[test]
#[ignore]
fn walker_parity_on_a_real_tree() {
    let root = std::path::PathBuf::from(std::env::var_os("PERE_DIRECTORY_PARITY_ROOT").unwrap());
    let permit = WorkerPermit::for_test();
    for hidden in [false, true] {
        let policy = Policy {
            hidden,
            no_ignore: false,
        };
        let expected = walker_scan(&root, policy, Limits::default());
        let actual = scan(&root, policy, Limits::default(), &permit, highlight_excerpt).unwrap();
        assert!(actual.same_discovery(&expected, &permit).unwrap());
        println!("{root:?} hidden={hidden}: {} nodes", actual.len());
    }
}

#[test]
fn resumed_scanner_does_not_enumerate_finished_parents_again() {
    let tree = super::super::tests::Tree::new();
    tree.file("branch/old.org");
    let permit = WorkerPermit::for_test();
    let mut scanner = Scanner::new(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    assert!(scanner.visit_next(&permit).unwrap());
    tree.file("new-root.org");
    tree.file("branch/new-child.org");
    let facts = scanner.finish(&permit).unwrap();
    let paths: Vec<_> = (0..facts.len()).map(|entry| facts.path(entry)).collect();
    assert!(!paths.contains(&tree.0.join("new-root.org")));
    assert!(paths.contains(&tree.0.join("branch/new-child.org")));
}

#[test]
fn directory_visits_allocate_per_entry_only_in_the_directory_reader() {
    let tree = super::super::tests::Tree::new();
    std::fs::create_dir_all(tree.0.join("empty")).unwrap();
    for index in 0..256 {
        tree.file(&format!("narrow/entry-{index:04}.org"));
    }
    for index in 0..512 {
        tree.file(&format!("wide/entry-{index:04}.org"));
    }
    // Links read their text and resolve through reused buffers.
    for (directory, count) in [("links", 256), ("links-wide", 512)] {
        std::fs::create_dir_all(tree.0.join(directory)).unwrap();
        for index in 0..count {
            std::os::unix::fs::symlink(
                format!("../wide/entry-{index:04}.org"),
                tree.0.join(format!("{directory}/entry-{index:04}.org")),
            )
            .unwrap();
        }
    }
    let permit = WorkerPermit::for_test();
    let mut scanner = Scanner::new(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    // The root visit warms the reused path buffers and queues the five
    // directories in name order.
    assert!(scanner.visit_next(&permit).unwrap());
    let mut visit =
        || crate::alloc_count::count_allocations(|| scanner.visit_next(&permit).unwrap()).1;
    let empty = visit();
    let links = visit();
    let links_wide = visit();
    let narrow = visit();
    let wide = visit();
    // A link costs no allocation per entry beyond a file's: its target text
    // packs into the labels arena and its record into the link table, whose
    // growth adds a few doublings.
    assert!(
        links_wide - links <= wide - narrow + 8,
        "links {links}, links-wide {links_wide}, narrow {narrow}, wide {wide}"
    );
    // An empty directory costs only the directory reader's handle and path.
    assert!(empty <= 3, "empty directory visit: {empty}");
    // Each entry costs the standard reader's two name allocations; arena
    // growth adds a few doublings. This ceiling is recorded as debt.
    assert!(wide - narrow <= 2 * 256 + 8, "narrow {narrow}, wide {wide}");
}

#[test]
fn links_record_their_target_text_and_resolved_kind() {
    let (tree, mut expected) = super::super::tests::link_fixture();
    expected.sort();
    let facts = tree.facts();
    assert_eq!(super::super::tests::link_records(&facts), expected);
    assert!(!facts.labels.contains('\x1b'));
    // A plain root is not a link; the target text is charged to the labels.
    assert_eq!(facts.link(0), None);
    let labels: usize = facts.nodes.iter().map(|node| node.label().len()).sum();
    let targets: usize = expected.iter().map(|(_, text, _)| text.len()).sum();
    assert_eq!(facts.labels.len(), labels + targets);
}

#[test]
fn a_link_the_scanner_may_not_resolve_is_denied_not_broken() {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let tree = super::super::tests::Tree::new();
    let locked = tree.0.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::os::unix::fs::symlink("locked/inner", tree.0.join("denied")).unwrap();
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
    let denied = (1..facts.len())
        .find(|&entry| facts.label(entry) == "denied")
        .unwrap();
    assert_eq!(
        facts.link(denied),
        Some(("locked/inner", LinkTarget::Denied))
    );
}

#[test]
fn a_root_that_is_a_link_records_its_own_target() {
    let tree = super::super::tests::Tree::new();
    tree.file("real/a.rs");
    std::os::unix::fs::symlink("real", tree.0.join("result")).unwrap();
    let permit = WorkerPermit::for_test();
    let facts = scan(
        &tree.0.join("result"),
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(facts.link(0), Some(("real", LinkTarget::Directory)));
    assert_eq!(facts.label(0), "result");
    assert_eq!(facts.relative_label(1), "a.rs");
    // Retargeting the root is a different discovery.
    std::fs::remove_file(tree.0.join("result")).unwrap();
    std::fs::create_dir(tree.0.join("other")).unwrap();
    std::fs::rename(tree.0.join("real/a.rs"), tree.0.join("other/a.rs")).unwrap();
    std::os::unix::fs::symlink("other", tree.0.join("result")).unwrap();
    let moved = scan(
        &tree.0.join("result"),
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(moved.link(0), Some(("other", LinkTarget::Directory)));
    assert!(!facts.same_discovery(&moved, &permit).unwrap());
}

#[test]
fn staged_scans_and_retained_previews_carry_the_same_link_records() {
    let (tree, _) = super::super::tests::link_fixture();
    let permit = WorkerPermit::for_test();
    let full = tree.facts();
    let records = super::super::tests::link_records(&full);
    // Every cap suspends the root visit somewhere among its links; the
    // resumed scan must restore each held link with its own target.
    for cap in 1..=full.nodes[0].children().len() + 1 {
        let load = start_navigation_capped(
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
        {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            let prefix = any.downcast_ref::<Facts>().unwrap();
            // The published prefix holds only the links it lists.
            for (label, text, resolved) in super::super::tests::link_records(prefix) {
                assert!(
                    records.contains(&(label.clone(), text, resolved)),
                    "cap {cap}: {label}"
                );
            }
        }
        let complete = if load.discovery.is_some() {
            let complete = wait(load);
            let any: &dyn std::any::Any = complete.as_ref();
            super::super::tests::link_records(any.downcast_ref::<Facts>().unwrap())
        } else {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            super::super::tests::link_records(any.downcast_ref::<Facts>().unwrap())
        };
        assert_eq!(complete, records, "cap {cap}");
    }
    // A retained preview copies each link's record from its source, at the
    // root and in a subdirectory, as a fresh preview scan reads it.
    for root in [tree.0.clone(), tree.0.join("nested")] {
        let retained = full.retained_preview(&root, 30, &permit).unwrap().unwrap();
        let fresh = scan_preview(
            &root,
            Policy::default(),
            super::super::PREVIEW_LIMITS,
            30,
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        assert_eq!(
            super::super::tests::link_records(&retained),
            super::super::tests::link_records(&fresh),
            "{root:?}"
        );
        assert!(!super::super::tests::link_records(&fresh).is_empty());
        assert!(
            retained.same_discovery(&fresh, &permit).unwrap(),
            "{root:?}"
        );
    }
}

#[test]
fn a_tight_byte_budget_rejects_a_link_whose_target_does_not_fit() {
    let tree = super::super::tests::Tree::new();
    std::os::unix::fs::symlink("t".repeat(100), tree.0.join("b")).unwrap();
    let permit = WorkerPermit::for_test();
    let root = Facts::seed(&tree.0, Policy::default(), highlight_excerpt)
        .labels
        .len()
        + std::mem::size_of::<Node>();
    let link = std::mem::size_of::<Node>() + 2 + 100 + std::mem::size_of::<Link>();
    let scan_with = |bytes| {
        scan(
            &tree.0,
            Policy::default(),
            Limits {
                bytes,
                ..Limits::default()
            },
            &permit,
            highlight_excerpt,
        )
        .unwrap()
    };
    // One byte short of the link's name, target and record.
    let short = scan_with(root + link - 1);
    assert_eq!(short.limit, Some(Limit::Bytes));
    assert_eq!(short.len(), 1);
    assert!(short.links.is_empty());
    assert_eq!(short.labels.len(), short.label(0).len());
    let fits = scan_with(root + link);
    assert_eq!(fits.limit, None);
    assert_eq!(fits.links.len(), 1);
    // The retained preview charges the copied record the same way.
    for (bytes, links) in [(root + link - 1, 0), (root + link, 1)] {
        let limits = Limits {
            bytes,
            ..super::super::PREVIEW_LIMITS
        };
        let mut retained = RetainedPreview {
            source: &fits,
            facts: Facts::seed(&tree.0, Policy::default(), highlight_excerpt),
            queue: VecDeque::from([(0, 0)]),
            limits,
        };
        assert!(plan_preview(&mut retained, limits, 20, &permit).unwrap());
        assert_eq!(retained.facts.links.len(), links, "{bytes}");
    }
}

#[test]
fn a_retargeted_link_is_a_different_discovery() {
    let tree = super::super::tests::Tree::new();
    tree.file("one/a.rs");
    tree.file("two/b.rs");
    std::os::unix::fs::symlink("one", tree.0.join("current")).unwrap();
    let permit = WorkerPermit::for_test();
    let before = tree.facts();
    assert!(before.same_discovery(&tree.facts(), &permit).unwrap());
    std::fs::remove_file(tree.0.join("current")).unwrap();
    std::os::unix::fs::symlink("two", tree.0.join("current")).unwrap();
    assert!(!before.same_discovery(&tree.facts(), &permit).unwrap());
    // The same text resolving differently is a change too.
    std::fs::remove_file(tree.0.join("current")).unwrap();
    std::os::unix::fs::symlink("one", tree.0.join("current")).unwrap();
    std::fs::remove_dir_all(tree.0.join("one")).unwrap();
    let broken = tree.facts();
    assert_eq!(
        broken.link(
            (1..broken.len())
                .find(|&entry| broken.label(entry) == "current")
                .unwrap()
        ),
        Some(("one", LinkTarget::Broken))
    );
    assert!(!before.same_discovery(&broken, &permit).unwrap());
}

proptest::proptest! {
    #[test]
    fn folded_comparison_matches_lowercased_bytes(
        left in proptest::collection::vec(
            proptest::sample::select(b"@AZ[`az{.-0\x7f\x80\xc3\xe9\xff".to_vec()), 0..24),
        right in proptest::collection::vec(
            proptest::sample::select(b"@AZ[`az{.-0\x7f\x80\xc3\xe9\xff".to_vec()), 0..24),
    ) {
        let expected = left
            .iter()
            .map(u8::to_ascii_lowercase)
            .cmp(right.iter().map(u8::to_ascii_lowercase));
        proptest::prop_assert_eq!(cmp_folded(&left, &right), expected);
        let all: Vec<u8> = (0..=255).collect();
        let folded: Vec<u8> = all.chunks(8).flat_map(|chunk| {
            fold8(u64::from_be_bytes(chunk.try_into().unwrap())).to_be_bytes()
        }).collect();
        let lowered: Vec<u8> = all.iter().map(u8::to_ascii_lowercase).collect();
        proptest::prop_assert_eq!(folded, lowered);
    }
}

fn wait(load: crate::entry_source::EntryLoad) -> crate::entry_source::OwnedSnapshot {
    let discovery = load.discovery.expect("a capped prefix has a continuation");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(result) = discovery.poll() {
            break result.unwrap();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "discovery did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Shown directories whose children the summary lists, by entry.
fn listed_parents(facts: &Facts, budget: usize) -> Vec<bool> {
    let summary = facts
        .summary("", budget, None, &WorkerPermit::for_test())
        .unwrap();
    let mut listed = vec![false; facts.len()];
    for row in &summary.rows {
        if let Some(parent) = row.entry.and_then(|entry| facts.nodes[entry].parent()) {
            listed[parent] = true;
        }
    }
    listed
}

#[test]
fn partial_scan_reads_only_directories_the_first_frame_lists() {
    let tree = super::super::tests::Tree::new();
    for index in 0..6 {
        tree.file(&format!("root-{index}.org"));
    }
    for (branch, files) in [("a", 3), ("b", 1), ("c", 4), ("d", 2), ("e", 5)] {
        for index in 0..files {
            tree.file(&format!("{branch}/f{index}.org"));
            tree.file(&format!("{branch}/sub{index}/g.org"));
            tree.file(&format!("{branch}/sub{index}/deeper/h.org"));
        }
    }
    std::fs::create_dir_all(tree.0.join("empty")).unwrap();
    let permit = WorkerPermit::for_test();
    let full = scan(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let rows = |facts: &Facts, budget: usize| -> Vec<String> {
        facts
            .summary("", budget, None, &permit)
            .unwrap()
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect()
    };
    for budget in 1..60 {
        let load = scan_navigation(
            &tree.0,
            Policy::default(),
            Limits::default(),
            budget,
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            let prefix = any.downcast_ref::<Facts>().unwrap();
            // Every directory read before the first frame has a child on
            // it, except the last one read when its first child did not
            // fit; nothing is read for a directory the frame folds.
            let listed = listed_parents(prefix, budget);
            let read: Vec<_> = (0..prefix.len())
                .filter(|&entry| prefix.is_dir(entry) && !prefix.nodes[entry].children().is_empty())
                .collect();
            let folded: Vec<_> = read.iter().filter(|&&entry| !listed[entry]).collect();
            assert!(folded.len() <= 1, "budget {budget}: {folded:?}");
            if let Some(&&entry) = folded.first() {
                assert_eq!(Some(&entry), read.last(), "budget {budget}");
            }
            // The first frame lists what the completed tree lists at this
            // height, except that stopping at the first directory whose
            // first child does not fit can leave its one remaining row
            // unused. An unread directory is folded even when it turns
            // out empty or its parent of that lost row, so the first
            // frame may add markers but never drops one.
            let (early, mut late) = (rows(prefix, budget), rows(&full, budget));
            let bare = |rows: &[String]| -> Vec<String> {
                rows.iter()
                    .map(|row| row.trim_end_matches(" …").to_owned())
                    .collect()
            };
            if late.len() == early.len() + 1 {
                let extra = (0..early.len())
                    .find(|&row| bare(&early[row..=row]) != bare(&late[row..=row]))
                    .unwrap_or(early.len());
                late.remove(extra);
                // Only a stop on a directory read but folded loses a row.
                assert_eq!(folded.len(), 1, "budget {budget}");
            }
            assert_eq!(bare(&early), bare(&late), "budget {budget}");
            for (early, late) in early.iter().zip(&late) {
                assert!(
                    early == late || *early == format!("{late} …"),
                    "budget {budget}: {early} {late}"
                );
            }
        }
        if load.discovery.is_some() {
            let complete = wait(load);
            assert!(
                complete.same_entries(&full, &permit).unwrap(),
                "budget {budget}"
            );
        }
    }
}

#[test]
fn capped_partial_scan_leaves_large_directories_unlisted_and_completes_identically() {
    let tree = super::super::tests::Tree::new();
    for index in 0..20 {
        tree.file(&format!("r-{index:02}.org"));
    }
    for index in 0..50 {
        tree.file(&format!("big/b-{index:02}.org"));
    }
    tree.file("big/.hidden.org");
    tree.file("after/x.org");
    tree.file("small/y.org");
    tree.file("small/deeper/z.org");
    let permit = WorkerPermit::for_test();
    let full = scan(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let label = |facts: &Facts, entry: usize| facts.relative_label(entry);
    // A cap that fits the root but not "big": the first frame lists the
    // root and "after", and "big" shows as unscanned contents.
    let started = start_navigation_capped(
        &tree.0,
        Policy::default(),
        Limits::default(),
        30,
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let load = started.finish(30, &permit).unwrap();
    {
        let any: &dyn std::any::Any = load.snapshot.as_ref();
        let prefix = any.downcast_ref::<Facts>().unwrap();
        let big = (1..prefix.len())
            .find(|&entry| label(prefix, entry) == "big")
            .unwrap();
        assert_eq!(prefix.nodes[big].state, Children::Pending);
        assert_eq!(prefix.nodes[big].children(), 0..0);
        assert!((1..prefix.len()).all(|entry| prefix.nodes[entry].parent() != Some(big)));
        assert!((1..prefix.len()).any(|entry| label(prefix, entry) == "after/x.org"));
        // Nothing past "big" in the queue was visited.
        assert!(!(1..prefix.len()).any(|entry| label(prefix, entry) == "small/y.org"));
        assert_eq!(
            prefix.names.len(),
            prefix.nodes[1..]
                .iter()
                .map(|n| n.name().len())
                .sum::<usize>()
        );
        let rows = load
            .snapshot
            .prepare("", 40, None, Some(&crate::test_fixtures::CATALOG), &permit)
            .unwrap();
        let text: Vec<_> = rows
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect();
        assert!(text.iter().any(|row| row.ends_with("big/ …")), "{text:?}");
        assert!(!text.iter().any(|row| row.contains("unlisted")), "{text:?}");
        assert!(!load.snapshot.discovery_complete());
    }
    let complete = wait(load);
    assert!(complete.same_entries(&full, &permit).unwrap());
    // A cap below the root's own size leaves even the root unlisted.
    let load = start_navigation_capped(
        &tree.0,
        Policy::default(),
        Limits::default(),
        5,
        &permit,
        highlight_excerpt,
    )
    .unwrap()
    .finish(30, &permit)
    .unwrap();
    {
        let any: &dyn std::any::Any = load.snapshot.as_ref();
        let prefix = any.downcast_ref::<Facts>().unwrap();
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix.nodes[0].state, Children::Pending);
        assert!(prefix.names.is_empty());
    }
    let complete = wait(load);
    assert!(complete.same_entries(&full, &permit).unwrap());
    // The suspended enumeration holds at most the capped entries.
    let mut scanner = Scanner::new(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(
        scanner.visit_next_capped(Some(5), &permit).unwrap(),
        Step::Suspended
    );
    let (_, tail) = scanner.suspended.as_ref().unwrap();
    assert!(tail.nodes.len() <= 5);
    assert_eq!(scanner.facts.len(), 1);
    assert!(
        scanner
            .finish(&permit)
            .unwrap()
            .same_discovery(&full, &permit)
            .unwrap()
    );
}

#[test]
fn retained_preview_preserves_the_existing_node_and_byte_limits() {
    let tree = super::super::tests::Tree::new();
    for name in [
        "z-first-long.org",
        "a-second-long.org",
        "b-third-long.org",
        "x-fourth-long.org",
        "c-fifth-long.org",
    ] {
        tree.file(name);
    }
    let permit = WorkerPermit::for_test();
    let source = scan(
        &tree.0,
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let root_bytes = Facts::seed(&tree.0, Policy::default(), highlight_excerpt)
        .labels
        .len()
        + std::mem::size_of::<Node>();
    for limits in [
        Limits {
            nodes: 4,
            ..super::super::PREVIEW_LIMITS
        },
        Limits {
            bytes: root_bytes + 3 * (std::mem::size_of::<Node>() + 28),
            ..super::super::PREVIEW_LIMITS
        },
    ] {
        let mut retained = RetainedPreview {
            source: &source,
            facts: Facts::seed(&tree.0, Policy::default(), highlight_excerpt),
            queue: VecDeque::from([(0, 0)]),
            limits,
        };
        assert!(plan_preview(&mut retained, limits, 20, &permit).unwrap());
        let fresh = scan_preview(
            &tree.0,
            Policy::default(),
            limits,
            20,
            &permit,
            highlight_excerpt,
        )
        .unwrap();
        assert_eq!(retained.facts.limit, fresh.limit);
        let paths = |facts: &Facts| {
            (1..facts.len())
                .map(|entry| facts.path(entry))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&retained.facts), paths(&fresh));
        assert_eq!(retained.facts.partial(), fresh.partial());
    }
}
