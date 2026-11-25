use super::*;
use crate::entry_source::{EntrySearchOptions, EntrySnapshot};
use crate::glyph_width::visible_width;
use crate::tui::highlight_excerpt;
use pere_test_support::FixtureDir;
use std::{
    fs,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::symlink,
    },
};

#[test]
fn fresh_discovery_equality_uses_raw_facts_instead_of_arena_offsets() {
    let tree = Tree::new();
    tree.file("a.org");
    tree.file("B.rs");
    let original = tree.facts();
    let mut repacked = original.clone();
    repacked.names.clear();
    repacked.labels.clear();
    for index in (0..original.nodes.len()).rev() {
        let node = &original.nodes[index];
        let start = repacked.names.len();
        repacked
            .names
            .extend_from_slice(&original.names[node.name()]);
        repacked.nodes[index].name = narrow_range(start..repacked.names.len());
        let start = repacked.labels.len();
        repacked.labels.push_str(&original.labels[node.label()]);
        repacked.nodes[index].label = narrow_range(start..repacked.labels.len());
    }
    let permit = WorkerPermit::for_test();
    assert!(original.same_discovery(&repacked, &permit).unwrap());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            assert!(original.same_discovery(&repacked, &permit).unwrap());
        }
    });
    assert_eq!(allocations, 0);
    repacked.names[repacked.nodes[1].name().start] ^= 1;
    assert!(!original.same_discovery(&repacked, &permit).unwrap());
    let mut changed = original.clone();
    changed.policy.hidden.toggle();
    assert!(!original.same_discovery(&changed, &permit).unwrap());
    let mut changed = original.clone();
    changed.discovery_complete.toggle();
    assert!(!original.same_discovery(&changed, &permit).unwrap());
    assert!(original.retained_bytes() >= original.names.len() + original.labels.len());
}

/// A scanned directory; `.1` removes a temporary one on drop (also when the
/// test panics) and is `None` for a directory the caller owns.
#[allow(dead_code)] // the guard is never read, only dropped
pub(super) struct Tree(pub(super) PathBuf, Option<FixtureDir>);
impl Tree {
    pub(super) fn new() -> Self {
        let dir = FixtureDir::existing();
        Self(dir.path().to_owned(), Some(dir))
    }
    pub(super) fn file(&self, path: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "text").unwrap();
    }
    pub(super) fn facts(&self) -> Facts {
        self.facts_with(&WorkerPermit::for_test())
    }
    pub(super) fn facts_with(&self, permit: &WorkerPermit) -> Facts {
        Facts::scan(
            &self.0,
            Policy::default(),
            Limits::default(),
            permit,
            highlight_excerpt,
        )
        .unwrap()
    }
}

/// Every kind of symbolic link the listing shows: to a directory, to a file,
/// dangling, a two-link loop, absolute out of the tree, a `../` link with a
/// trailing slash, a target with a control character, a non-UTF-8 target and
/// one past the stored cap. Returns the tree and the expected records by
/// relative label.
pub(super) fn link_fixture() -> (Tree, Vec<(String, String, LinkTarget)>) {
    let tree = Tree::new();
    tree.file("docs/guide.md");
    tree.file("README.md");
    tree.file("nested/keep.rs");
    let link = |target: &[u8], name: &str| {
        symlink(std::ffi::OsStr::from_bytes(target), tree.0.join(name)).unwrap()
    };
    link(b"docs", "doclink");
    link(b"README.md", "readme-link.md");
    link(b"missing-target", "dangling");
    link(b"loopb", "loopa");
    link(b"loopa", "loopb");
    let outside = tree.0.parent().unwrap().to_owned();
    link(outside.as_os_str().as_bytes(), "outside");
    link(b"../docs/", "nested/uplink");
    link(b"a\x1bb", "ctl");
    link(b"caf\xe9", "raw");
    let long = long_target();
    link(long.as_bytes(), "long");
    let expected = [
        ("doclink", "docs".to_owned(), LinkTarget::Directory),
        ("readme-link.md", "README.md".to_owned(), LinkTarget::File),
        ("dangling", "missing-target".to_owned(), LinkTarget::Broken),
        ("loopa", "loopb".to_owned(), LinkTarget::Broken),
        ("loopb", "loopa".to_owned(), LinkTarget::Broken),
        (
            "outside",
            outside.to_str().unwrap().to_owned(),
            LinkTarget::Directory,
        ),
        (
            "nested/uplink",
            "../docs/".to_owned(),
            LinkTarget::Directory,
        ),
        ("ctl", "a?b".to_owned(), LinkTarget::Broken),
        ("raw", "caf\u{fffd}".to_owned(), LinkTarget::Broken),
        // A target past the cap keeps its last bytes.
        (
            "long",
            long[long.len() - links::LINK_TARGET_BYTES..].to_owned(),
            LinkTarget::Broken,
        ),
    ]
    .into_iter()
    .map(|(name, text, resolved)| (name.to_owned(), text, resolved))
    .collect();
    (tree, expected)
}

/// A dangling target past the stored cap, whose head and tail differ.
pub(super) fn long_target() -> String {
    format!("{}{}", "head-".repeat(40), "tail".repeat(100))
}

/// Each link of `facts` resolved so far, by relative label, with its
/// stored target and kind.
pub(super) fn link_records(facts: &Facts) -> Vec<(String, String, LinkTarget)> {
    let mut records: Vec<_> = (1..facts.len())
        .filter_map(|entry| {
            let link = facts.link(entry)?;
            Some((facts.relative_label(entry), link.text, link.resolved))
        })
        .collect();
    records.sort();
    records
}

/// A changing directory enumeration can report a directory and file with the
/// same raw name; only the real file supplies content on disk.
pub(super) fn duplicate_name_fixture() -> (Tree, Facts, usize, usize) {
    let tree = Tree::new();
    tree.file("a-directory/child.txt");
    tree.file("same.rs");
    fs::write(tree.0.join("same.rs"), "needle\n").unwrap();
    let mut facts = tree.facts();
    let directory = facts.nodes[0]
        .children()
        .find(|&node| facts.is_dir(node))
        .unwrap();
    let file = facts.nodes[0]
        .children()
        .find(|&node| facts.kind(node) == EntryKind::File)
        .unwrap();
    facts.nodes[directory].name = facts.nodes[file].name.clone();
    facts.nodes[directory].label = facts.nodes[file].label.clone();
    (tree, facts, directory, file)
}

fn assert_cancelled(operation: impl FnOnce(&WorkerPermit) -> bool + Send + 'static) {
    assert_cancelled_when(move |permit, cancel| {
        cancel();
        operation(permit)
    });
}

pub(super) fn assert_cancelled_when(
    operation: impl FnOnce(&WorkerPermit, Box<dyn FnOnce()>) -> bool + Send + 'static,
) {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("directory cancellation test", move |permit| {
        let cancel = Box::new(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        result_tx.send(operation(permit, cancel)).unwrap();
        Ok(())
    });
    started_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    drop(job);
    release_tx.send(()).unwrap();
    assert!(
        result_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
    );
}

#[test]
fn scanner_clean_name_packing_has_no_per_entry_allocations() {
    use std::ffi::OsStr;
    let fixtures: Vec<_> = (0..2400)
        .map(|entry| format!("file-{entry:04}-λ.rs"))
        .collect();
    let bytes = fixtures.iter().map(String::len).sum();
    let mut names = Vec::with_capacity(bytes);
    let mut labels = String::with_capacity(bytes);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for fixture in &fixtures {
            let (name, label) =
                scan::pack_name(&mut names, &mut labels, OsStr::new(fixture), usize::MAX).unwrap();
            assert_eq!(&names[name], fixture.as_bytes());
            assert_eq!(&labels[label], fixture);
        }
    });
    assert_eq!(
        allocations, 0,
        "clean filenames only copy into packed arenas"
    );
    assert_eq!(names.len(), bytes);
    assert_eq!(labels.len(), bytes);
}

#[test]
fn scanner_name_packing_preserves_legacy_sanitation_and_byte_limits() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    for raw in [
        b"plain.rs".as_slice(),
        "Unicode-λ.rs".as_bytes(),
        b"tab\tline\n\x1b.rs",
        "bidi-\u{202e}.rs".as_bytes(),
        b"invalid-\xff.rs",
        b"invalid-control-\xfe\n.rs",
    ] {
        let expected = pere_text::sanitize_label_owned(String::from_utf8_lossy(raw).into_owned());
        let mut names = b"prefix".to_vec();
        let mut labels = "prefix".to_owned();
        let bytes = raw.len() + expected.len();
        assert!(
            scan::pack_name(&mut names, &mut labels, OsStr::from_bytes(raw), bytes - 1).is_none()
        );
        assert_eq!(names, b"prefix");
        assert_eq!(labels, "prefix");
        let (name, label) =
            scan::pack_name(&mut names, &mut labels, OsStr::from_bytes(raw), bytes).unwrap();
        assert_eq!(&names[name], raw);
        assert_eq!(&labels[label], expected);
    }
}

#[test]
fn scanner_unstable_sort_matches_stable_order_including_repeated_raw_names() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let mut names = Vec::new();
    let mut labels = String::new();
    let mut nodes = Vec::new();
    // Include ASCII-fold ties, display-label collisions and repeated raw names.
    // Repeating enough rows also exercises the sort's non-small-array path.
    for index in 0..2400 {
        let raw = [
            b"z.rs".as_slice(),
            b"Alpha.rs",
            b"alpha.rs",
            b"ALPHA.rs",
            b"raw-\xff.rs",
            b"raw-\xfe.rs",
            b"ctrl-\n.rs",
            b"ctrl-\x1b.rs",
            "unicode-λ.rs".as_bytes(),
            b"Alpha.rs",
        ][index % 10];
        let (name, label) =
            scan::pack_name(&mut names, &mut labels, OsStr::from_bytes(raw), usize::MAX).unwrap();
        nodes.push(Node::new(
            Some(0),
            name,
            label,
            EntryKind::File,
            Children::Complete,
            1,
        ));
    }
    let mut expected: Vec<_> = nodes.iter().map(|node| node.name()).collect();
    expected.sort_by(|a, b| {
        let left = &names[a.clone()];
        let right = &names[b.clone()];
        left.iter()
            .map(u8::to_ascii_lowercase)
            .cmp(right.iter().map(u8::to_ascii_lowercase))
            .then_with(|| left.cmp(right))
    });
    let (_, allocations) =
        crate::alloc_count::count_allocations(|| scan::sort_children(&mut nodes, &names));
    assert_eq!(allocations, 0, "sorting uses no sibling scratch allocation");
    assert_eq!(
        nodes.iter().map(|node| node.name()).collect::<Vec<_>>(),
        expected
    );
    for node in nodes {
        let expected = pere_text::sanitize_label_owned(
            String::from_utf8_lossy(&names[node.name()]).into_owned(),
        );
        assert_eq!(&labels[node.label()], expected);
    }
}

#[test]
fn scanner_full_order_preserves_raw_paths_and_safe_labels() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let tree = Tree::new();
    let mut raw_names = vec![
        b"z.rs".to_vec(),
        b"Alpha.rs".to_vec(),
        b"alpha.rs".to_vec(),
        b"ALPHA.rs".to_vec(),
        b"ctrl-\n.rs".to_vec(),
        b"ctrl-\x1b.rs".to_vec(),
        "unicode-λ.rs".as_bytes().to_vec(),
    ];
    for raw in &raw_names {
        fs::write(tree.0.join(OsStr::from_bytes(raw)), "text").unwrap();
    }
    raw_names.sort_by(|left, right| {
        left.iter()
            .map(u8::to_ascii_lowercase)
            .cmp(right.iter().map(u8::to_ascii_lowercase))
            .then_with(|| left.cmp(right))
    });
    let facts = tree.facts();
    assert_eq!(facts.len(), raw_names.len() + 1);
    for (entry, expected) in facts.nodes[0].children().zip(&raw_names) {
        assert_eq!(&facts.names[facts.nodes[entry].name()], expected);
        assert_eq!(facts.path(entry), tree.0.join(OsStr::from_bytes(expected)));
        assert_eq!(
            facts.label(entry),
            pere_text::sanitize_label_owned(String::from_utf8_lossy(expected).into_owned())
        );
    }
}

#[test]
fn seed_and_scan_share_root_facts_without_discovery_in_seed() {
    let tree = Tree::new();
    tree.file("child.org");
    let seed = Facts::seed(&tree.0, Policy::default(), highlight_excerpt);
    assert_eq!(seed.len(), 1);
    assert!(!seed.discovery_complete);
    assert_eq!(seed.root, tree.0);
    assert_eq!(seed.nodes[0].state, Children::Pending);
    assert_eq!(seed.path(0), tree.0);

    let full = tree.facts();
    assert!(full.discovery_complete);
    assert_eq!(full.root, seed.root);
    assert_eq!(full.label(0), seed.label(0));
    assert!(full.len() > seed.len());
}

#[test]
fn constructed_snapshots_keep_their_excerpt_highlighter() {
    let tree = Tree::new();
    tree.file("nested/match.rs");
    fs::write(tree.0.join("nested/match.rs"), "needle\n").unwrap();
    let highlighter: ExcerptHighlighter = |text, _, _, _, _, _| Some(format!("<{text}>"));
    let source = DirectorySource { highlighter };
    let permit = WorkerPermit::for_test();
    let policy = EntryPolicy::default();
    let catalog = &crate::test_fixtures::CATALOG;
    source
        .seed(&tree.0, policy)
        .unwrap()
        .prepare("", 40, None, Some(catalog), &permit)
        .unwrap();
    let snapshot = source.load(&tree.0, policy, &permit).unwrap();
    let preview = snapshot
        .clone()
        .retained_preview(&tree.0, 40, &permit)
        .unwrap()
        .unwrap();
    for facts in [
        snapshot,
        preview,
        source.load_preview(&tree.0, policy, 40, &permit).unwrap(),
        source
            .load_navigation(&tree.0, policy, 40, &permit)
            .unwrap()
            .snapshot,
    ] {
        let query = facts
            .prepare_query("#needle", EntrySearchOptions::default(), &permit)
            .unwrap()
            .unwrap();
        let rows = query
            .project(40, 100, None, Some(catalog), &permit)
            .unwrap();
        assert!(
            rows.rows
                .iter()
                .any(|row| pere_text::strip_ansi(&row.text).contains("<needle>"))
        );
    }
}

#[test]
fn staged_discovery_admits_sorted_root_children_before_descendants() {
    let tree = Tree::new();
    tree.file("zulu/deep/file.org");
    tree.file("alpha/leaf.org");
    tree.file("middle.org");
    tree.file(".hidden.org");
    tree.file("target/excluded.org");
    let load = DirectorySource {
        highlighter: highlight_excerpt,
    }
    .load_navigation(
        &tree.0,
        EntryPolicy::default(),
        1,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(!load.snapshot.discovery_complete());
    assert_eq!(load.snapshot.initial_selection(), Some(tree.0.as_path()));
    let prefix = load
        .snapshot
        .prepare(
            "",
            20,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let prefix_targets: Vec<_> = prefix
        .rows
        .iter()
        .filter_map(|row| row.target.as_ref().map(|target| target.0.clone()))
        .collect();
    assert_eq!(
        prefix_targets,
        vec![
            tree.0.clone(),
            tree.0.join("alpha"),
            tree.0.join("middle.org"),
            tree.0.join("zulu")
        ]
    );
    let discovery = load
        .discovery
        .expect("unvisited directory children have a continuation");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let complete = loop {
        if let Some(result) = discovery.poll() {
            break result.unwrap();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "discovery did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(complete.discovery_complete());
    let actual = complete
        .prepare(
            "",
            100,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let expected = tree
        .facts()
        .prepare(
            "",
            100,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let targets = |projection: &crate::entry_source::EntryProjection| {
        projection
            .rows
            .iter()
            .filter_map(|row| row.target.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(targets(&actual), targets(&expected));
    assert_eq!(actual.matched, expected.matched);
    // The published prefix remains immutable after its continuation completes.
    let retained = load
        .snapshot
        .prepare(
            "",
            20,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert_eq!(targets(&prefix), targets(&retained));
}

#[test]
fn completed_or_limited_initial_discovery_needs_no_continuation() {
    let tree = Tree::new();
    tree.file("leaf.org");
    for limits in [
        Limits::default(),
        Limits {
            nodes: 1,
            ..Limits::default()
        },
    ] {
        let load = scan::scan_navigation(
            &tree.0,
            Policy::default(),
            limits,
            0,
            &WorkerPermit::for_test(),
            highlight_excerpt,
        )
        .unwrap();
        assert!(load.snapshot.discovery_complete());
        assert!(load.discovery.is_none());
    }
    tree.file("branch/deep/leaf.org");
    let load = scan::scan_navigation(
        &tree.0,
        Policy::default(),
        Limits {
            depth: 1,
            ..Limits::default()
        },
        20,
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    assert!(load.snapshot.discovery_complete());
    assert!(load.discovery.is_none());
}

#[test]
fn branches_share_rows_and_immediate_omissions_fit_budget() {
    let tree = Tree::new();
    for branch in ["alpha", "beta", "gamma"] {
        for file in 0..10 {
            tree.file(&format!("{branch}/file{file}.rs"));
        }
    }
    let facts = tree.facts();
    let summary = facts
        .summary("", 13, None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(summary.rows.len(), 13);
    assert!(!summary.overflow);
    for branch in ["alpha", "beta", "gamma"] {
        let parent = (0..facts.len())
            .find(|entry| facts.label(*entry) == branch)
            .unwrap();
        let start = summary
            .rows
            .iter()
            .position(|row| row.entry == Some(parent))
            .unwrap()
            + 1;
        let children = &summary.rows[start..];
        let end = children
            .iter()
            .position(|row| row.depth <= 1)
            .unwrap_or(children.len());
        let children = &children[..end];
        let shown = children
            .iter()
            .filter(|row| row.entry.is_some() && row.depth == 2)
            .count();
        let omitted = children
            .iter()
            .find_map(|row| match row.kind {
                RowKind::Unlisted(count) if row.depth == 2 => Some(count),
                _ => None,
            })
            .unwrap();
        assert!(shown >= 1);
        assert_eq!(shown + omitted, 10);
    }
    assert!(
        summary
            .rows
            .iter()
            .filter(|row| matches!(row.kind, RowKind::Unlisted(_)))
            .all(|row| row.entry.is_none())
    );
}

#[test]
fn folded_directories_carry_an_inline_marker_instead_of_an_omission_row() {
    let tree = Tree::new();
    for file in ["a.rs", "b.rs", "c.rs"] {
        tree.file(&format!("alpha/{file}"));
    }
    tree.file("beta/only.rs");
    fs::create_dir_all(tree.0.join("gamma")).unwrap();
    tree.file("z.org");
    let facts = tree.facts();
    let text = |summary: &Summary| -> Vec<String> {
        summary
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect()
    };
    let permit = WorkerPermit::for_test();
    // The root's entries fill the budget: both branches fold on their own
    // rows, the empty directory has nothing to mark, and no row is spent.
    let summary = facts.summary("", 5, None, &permit).unwrap();
    let rows = text(&summary);
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(
        rows[1].ends_with("alpha/ …") && rows[1].contains("├─"),
        "{rows:?}"
    );
    assert!(rows[2].ends_with("beta/ …"), "{rows:?}");
    assert!(rows[3].ends_with("gamma/"), "{rows:?}");
    assert!(
        rows[4].ends_with("z.org") && rows[4].contains("└─"),
        "{rows:?}"
    );
    assert!(summary.rows.iter().all(|row| row.entry.is_some()));
    // A partly listed directory keeps its count row; a single child costs one row.
    let summary = facts.summary("", 8, None, &permit).unwrap();
    let rows = text(&summary);
    assert_eq!(rows.len(), 8, "{rows:?}");
    assert!(rows[1].ends_with("alpha/"), "{rows:?}");
    assert!(rows[2].ends_with("a.rs"), "{rows:?}");
    assert!(rows[3].ends_with("2 unlisted"), "{rows:?}");
    assert!(rows[4].ends_with("beta/"), "{rows:?}");
    assert!(rows[5].ends_with("only.rs"), "{rows:?}");
    assert_eq!(summary.rows[3].kind, RowKind::Unlisted(2));
    assert!(!rows.iter().any(|row| row.ends_with("…")), "{rows:?}");
    let query = facts
        .prepare_query(
            &crate::search_pattern::syntax::DirectoryQuery::parse(""),
            ContentScope::default(),
            &permit,
        )
        .unwrap();
    let wide = query
        .project_reusing(
            &facts,
            8,
            100,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    let narrow = query
        .project_reusing(
            &facts,
            8,
            54,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(query.layout_calls(), 1);
    for (columns, reused) in [(100, wide), (54, narrow)] {
        let full = facts.project(&query, 8, columns, None, &permit).unwrap();
        assert_eq!(text(&reused), text(&full));
        assert_eq!(
            reused
                .rows
                .iter()
                .map(|row| (row.entry, row.kind, row.depth))
                .collect::<Vec<_>>(),
            full.rows
                .iter()
                .map(|row| (row.entry, row.kind, row.depth))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            (
                reused.matched,
                reused.selected,
                reused.overflow,
                reused.partial
            ),
            (full.matched, full.selected, full.overflow, full.partial)
        );
    }
    // Match highlights on a folded name stay on the name.
    let summary = facts.summary("alp", 2, None, &permit).unwrap();
    let row = &summary.rows[1];
    let plain = pere_text::strip_ansi(&row.text);
    assert!(plain.ends_with("alpha/ …"), "{plain:?}");
    assert!(row.highlights.iter().any(|(start, end)| {
        plain
            .chars()
            .skip(*start)
            .take(end - start)
            .collect::<String>()
            == "alp"
    }));
}

/// The text a highlight span covers in a row's ANSI-stripped text.
fn highlighted(row: &super::summary::Row) -> Vec<String> {
    let plain = pere_text::strip_ansi(&row.text);
    row.highlights
        .iter()
        .map(|&(start, end)| plain.chars().skip(start).take(end - start).collect())
        .collect()
}

#[test]
fn single_match_directories_compact_onto_one_row_within_the_budget() {
    // Like notes/C*/index.org seen from a project root: more single-file
    // directories one level down than the budget has rows.
    let tree = Tree::new();
    tree.file("README.md");
    tree.file("src/main.rs");
    tree.file("top.org");
    for card in 1..=300 {
        tree.file(&format!("notes/C{card}/index.org"));
    }
    tree.file("notes/C1/scratch.txt");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let summary = facts.summary("org", 12, None, &permit).unwrap();
    let rows: Vec<_> = summary
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    assert_eq!(summary.matched, 301);
    assert_eq!(rows.len(), 12, "{rows:?}");
    assert!(rows[1].ends_with("notes/"), "{rows:?}");
    // Every listed card directory shows its file on the directory's row;
    // the directory's other, non-matching file does not stop that.
    let compacted: Vec<_> = summary
        .rows
        .iter()
        .filter(|row| pere_text::strip_ansi(&row.text).ends_with("/index.org"))
        .collect();
    // The root, notes/, top.org and the count row leave eight rows.
    assert_eq!(compacted.len(), 8, "{rows:?}");
    assert!(
        rows.iter().any(|row| row.ends_with(" C1/index.org")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.ends_with(" top.org")), "{rows:?}");
    assert!(!rows.iter().any(|row| row.contains('…')), "{rows:?}");
    for row in &compacted {
        let plain = pere_text::strip_ansi(&row.text);
        assert!(
            plain.contains(" ├─ ") || plain.contains(" └─ "),
            "{plain:?}"
        );
        assert_eq!(row.kind, RowKind::Match);
        assert_eq!(row.depth, 2);
        // The row is the file: its identity, and highlights on the match.
        let entry = row.entry.unwrap();
        let card = plain.trim_end_matches("/index.org");
        let card = &card[card.rfind(' ').unwrap() + 1..];
        assert_eq!(
            facts.path(entry),
            tree.0.join("notes").join(card).join("index.org")
        );
        assert_eq!(highlighted(row), ["org"], "{plain:?}");
    }
    assert!(
        summary
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Unlisted(292))
    );
    // A previously selected card file keeps its compacted row.
    assert!(summary.rows.iter().any(|row| row.entry == summary.selected));
    let last = tree.0.join("notes/C300/index.org");
    let summary = facts.summary("org", 12, Some(&last), &permit).unwrap();
    assert_eq!(summary.selected.map(|entry| facts.path(entry)), Some(last));
    let row = summary
        .rows
        .iter()
        .find(|row| row.entry == summary.selected)
        .unwrap();
    assert!(pere_text::strip_ansi(&row.text).ends_with("C300/index.org"));
    // The unfiltered overview, where every entry matches, keeps each
    // directory on its own row.
    let overview = facts.summary("", 12, None, &permit).unwrap();
    assert!(
        overview
            .rows
            .iter()
            .all(|row| !pere_text::strip_ansi(&row.text).contains("/index.org"))
    );
    assert!(
        overview
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(&row.text).ends_with("C1/ …"))
    );
}

/// The plain text of each row.
fn plain_rows(summary: &Summary) -> Vec<String> {
    summary
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect()
}

/// The SGR sequence in force where `needle` starts in a row's styled text.
fn face_before(text: &str, needle: &str) -> String {
    let at = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} in {text:?}"));
    let before = &text[..at];
    let start = before.rfind("\x1b[").unwrap();
    before[start..].to_owned()
}

#[test]
fn compacted_chains_end_at_the_deepest_entry_and_matching_directories_keep_rows() {
    let tree = Tree::new();
    tree.file("a/b/c.org");
    tree.file("a/b/skip.txt");
    for file in ["one", "two", "three", "four"] {
        tree.file(&format!("p/q/{file}.org"));
    }
    tree.file("m.org");
    tree.file("pair/x.org");
    tree.file("pair/y.org");
    tree.file("trio/sub/deep.org");
    tree.file("trio/x.org");
    tree.file("trio/y.org");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    // The full tree takes nineteen rows; eighteen overflow.
    let summary = facts.summary("org", 18, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    let at = |suffix: &str| {
        rows.iter()
            .position(|row| row.ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} in {rows:?}"))
    };
    // A chain of context directories ends at its file.
    let chain = &summary.rows[at(" a/b/c.org")];
    assert_eq!(facts.path(chain.entry.unwrap()), tree.0.join("a/b/c.org"));
    assert_eq!(chain.depth, 1);
    assert_eq!(highlighted(chain), ["org"]);
    // A chain ending at a directory with four entries lists them under the
    // compacted row, with connectors one column in.
    let head = at(" p/q/");
    assert!(rows[head].starts_with(" ├─ "), "{rows:?}");
    assert_eq!(summary.rows[head].kind, RowKind::Context);
    assert_eq!(
        facts.path(summary.rows[head].entry.unwrap()),
        tree.0.join("p/q")
    );
    assert!(rows[head + 1].starts_with(" │  ├─ ") && rows[head + 1].ends_with("four.org"));
    assert!(rows[head + 4].starts_with(" │  └─ ") && rows[head + 4].ends_with("two.org"));
    assert_eq!(summary.rows[head + 1].depth, 2);
    // Directories with two and three files spread: one row per file in the
    // directory's place, a chain ending at a file counting as one.
    for (path, connector) in [
        ("pair/x.org", " ├─ "),
        ("pair/y.org", " ├─ "),
        ("trio/sub/deep.org", " ├─ "),
        ("trio/x.org", " ├─ "),
        ("trio/y.org", " └─ "),
    ] {
        let index = at(&format!(" {path}"));
        assert!(rows[index].starts_with(connector), "{path} in {rows:?}");
        let row = &summary.rows[index];
        assert_eq!(facts.path(row.entry.unwrap()), tree.0.join(path));
        assert_eq!((row.kind, row.depth), (RowKind::Match, 1));
        assert_eq!(highlighted(row), ["org"], "{path}");
    }
    assert!(!rows.iter().any(|row| row.ends_with(" pair/")), "{rows:?}");
    assert!(!rows.iter().any(|row| row.ends_with(" trio/")), "{rows:?}");
    assert_eq!(rows.len(), 13, "{rows:?}");
    // Folded within a budget: the chain's tail carries the marker, and the
    // root's entries spread whatever the budget.
    let summary = facts.summary("org", 5, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert!(
        rows.iter().any(|row| row.ends_with(" a/b/c.org")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.ends_with(" p/q/ …")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.ends_with(" pair/y.org")),
        "{rows:?}"
    );
    // A matching directory is a result of its own: it is not compacted
    // away, so it stays selectable.
    let summary = facts.summary("a", 2, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert!(summary.overflow);
    assert!(rows.iter().any(|row| row.ends_with(" a/ …")), "{rows:?}");
}

#[test]
fn joined_rows_draw_leading_directories_in_the_directory_face() {
    crate::test_fixtures::activate_catalog_faces();
    let tree = Tree::new();
    tree.file("a/b/c.org");
    tree.file("pair/x.org");
    tree.file("pair/yo.md");
    tree.file("z.org");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let summary = facts.summary("o", 3, None, &permit).unwrap();
    let row = |suffix: &str| {
        summary
            .rows
            .iter()
            .find(|row| pere_text::strip_ansi(&row.text).ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} in {:?}", plain_rows(&summary)))
    };
    let directory = crate::mode::directory_faces::DIRECTORY_ENTRY_DIRECTORY.ansi;
    assert!(!directory.is_empty());
    for (suffix, lead, name, face) in [
        (
            " a/b/c.org",
            "a/b/",
            "c.org",
            crate::document::mode::org_faces::DIRECTORY_ENTRY_ORG.ansi,
        ),
        (
            " pair/x.org",
            "pair/",
            "x.org",
            crate::document::mode::org_faces::DIRECTORY_ENTRY_ORG.ansi,
        ),
        (
            " pair/yo.md",
            "pair/",
            "yo.md",
            crate::document::mode::org_faces::DIRECTORY_ENTRY_MARKDOWN.ansi,
        ),
    ] {
        let text = &row(suffix).text;
        assert_eq!(face_before(text, lead), directory, "{text:?}");
        assert_eq!(face_before(text, name), face, "{text:?}");
        // The directory's attributes, such as bold, end before the name.
        assert!(text.contains(&format!("/\x1b[0m{face}{name}")), "{text:?}");
    }
    // A row of its own keeps its single listing face.
    let text = &row(" z.org").text;
    assert!(
        face_before(text, "z.org")
            .starts_with(crate::document::mode::org_faces::DIRECTORY_ENTRY_ORG.ansi)
    );
    assert!(!text.contains(directory), "{text:?}");
}

#[test]
fn compacted_chain_elision_keeps_the_tail_and_remaps_surviving_matches() {
    use crate::search_pattern::syntax::DirectoryQuery;

    let tree = Tree::new();
    let path = "a-anchor/removed-anchor-very-long/界-e\u{301}-segment/needle-result.org";
    tree.file(path);
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = facts
        .prepare_query(
            &DirectoryQuery::parse("anchor needle"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let project = |columns| facts.project(&query, 1, columns, None, &permit).unwrap();
    let wide = project(100);
    let layouts_before = query.layout_calls();
    let reused_wide = query
        .project_reusing(
            &facts,
            1,
            100,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    let reused_narrow = query
        .project_reusing(
            &facts,
            1,
            54,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(query.layout_calls(), layouts_before + 1);
    let assert_same = |a: &Summary, b: &Summary| {
        assert_eq!(
            (a.matched, a.selected, a.overflow, a.partial),
            (b.matched, b.selected, b.overflow, b.partial)
        );
        assert_eq!(a.rows.len(), b.rows.len());
        for (a, b) in a.rows.iter().zip(&b.rows) {
            assert_eq!(
                (
                    a.entry,
                    a.depth,
                    a.kind,
                    pere_text::strip_ansi(&a.text),
                    &a.highlights
                ),
                (
                    b.entry,
                    b.depth,
                    b.kind,
                    pere_text::strip_ansi(&b.text),
                    &b.highlights
                )
            );
        }
    };
    assert_same(&wide, &reused_wide);
    assert_same(&project(54), &reused_narrow);
    let layouts_before = query.layout_calls();
    let taller = query
        .project_reusing(
            &facts,
            2,
            54,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(query.layout_calls(), layouts_before + 1);
    assert_same(
        &facts.project(&query, 2, 54, None, &permit).unwrap(),
        &taller,
    );
    let target = tree.0.join(path);
    let layouts_before = query.layout_calls();
    let selected = query
        .project_reusing(
            &facts,
            2,
            54,
            Some(&target),
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(query.layout_calls(), layouts_before + 1);
    assert_same(
        &facts
            .project(&query, 2, 54, Some(&target), &permit)
            .unwrap(),
        &selected,
    );
    fn find_target<'a>(
        summary: &'a Summary,
        facts: &Facts,
        target: &Path,
    ) -> &'a super::summary::Row {
        summary
            .rows
            .iter()
            .find(|row| row.entry.map(|entry| facts.path(entry)) == Some(target.to_path_buf()))
            .unwrap()
    }
    let wide_row = find_target(&wide, &facts, &target);
    let wide_text = pere_text::strip_ansi(&wide_row.text);
    assert!(wide_text.ends_with(path), "{wide_text:?}");
    let icon = crate::mode::listing_icon(Path::new("needle-result.org"), false);
    assert_eq!(wide_text, format!(" └─ {} {path}", icon.glyph));
    assert_eq!(highlighted(wide_row), ["anchor", "anchor", "needle"]);
    let narrow = project(54);
    let row = find_target(&narrow, &facts, &target);
    let plain = pere_text::strip_ansi(&row.text);
    assert!(plain.ends_with("needle-result.org"), "{plain:?}");
    assert!(plain.contains('…'), "{plain:?}");
    assert!(plain.contains("a-anchor"), "{plain:?}");
    assert!(!plain.contains("removed-anchor"), "{plain:?}");
    assert_eq!(
        row.entry.map(|entry| facts.path(entry)),
        Some(target.clone())
    );
    assert_eq!(row.depth, wide_row.depth);
    assert_eq!(row.kind, wide_row.kind);
    assert_eq!(highlighted(row), ["anchor", "needle"]);
    assert!(visible_width(&plain) <= 54, "{plain:?}");

    // The complete row is unchanged at its exact cell width; one fewer cell
    // triggers elision while preserving the entry identity and tail match.
    let exact = visible_width(&wide_text);
    let exact_fit = project(exact);
    assert_eq!(
        pere_text::strip_ansi(&find_target(&exact_fit, &facts, &target).text),
        wide_text
    );
    let one_short = project(exact - 1);
    let short_row = find_target(&one_short, &facts, &target);
    assert!(pere_text::strip_ansi(&short_row.text).contains('…'));
    assert_eq!(short_row.entry, row.entry);

    project(54);
    let (_, allocations) = crate::alloc_count::count_allocations(|| project(54));
    assert!(
        allocations <= 150,
        "narrow joined projection worker allocations {allocations}"
    );

    let content_query = facts
        .prepare_query(
            &DirectoryQuery::parse("anchor needle # text"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let content = facts.project(&content_query, 1, 54, None, &permit).unwrap();
    let content_row = find_target(&content, &facts, &target);
    let content_plain = pere_text::strip_ansi(&content_row.text);
    assert!(content_plain.contains("…"), "{content_plain:?}");
    assert!(
        content_plain.contains("needle-result.org"),
        "{content_plain:?}"
    );
    assert_eq!(content_row.entry, row.entry);
    assert_eq!(&highlighted(content_row)[..2], ["anchor", "needle"]);

    let spread_tree = Tree::new();
    for relative in [
        "spread/first-ancestor-is-very-long/needle-first.org",
        "spread/second-ancestor-is-very-long/needle-second.org",
    ] {
        spread_tree.file(relative);
    }
    let spread_facts = spread_tree.facts();
    let spread_query = spread_facts
        .prepare_query(
            &DirectoryQuery::parse("needle"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let spread = spread_facts
        .project(&spread_query, 2, 54, None, &permit)
        .unwrap();
    let spread_rows: Vec<_> = spread
        .rows
        .iter()
        .filter(|row| {
            row.entry
                .map(|entry| spread_facts.path(entry).ends_with("needle-first.org"))
                == Some(true)
        })
        .collect();
    assert_eq!(spread_rows.len(), 1, "{:?}", plain_rows(&spread));
    let spread_row = spread_rows[0];
    let spread_plain = pere_text::strip_ansi(&spread_row.text);
    assert!(
        spread_plain.contains("├─") || spread_plain.contains("└─"),
        "{spread_plain:?}"
    );
    assert!(spread_plain.contains('…'), "{spread_plain:?}");
    assert!(
        spread_plain.ends_with("needle-first.org"),
        "{spread_plain:?}"
    );
    assert_eq!(highlighted(spread_row), ["needle"]);

    // When the basename alone exceeds the available row, keep the established
    // clipping behavior instead of eliding ancestors into a misleading row.
    let long_tree = Tree::new();
    long_tree.file("ancestor/this-basename-is-far-too-wide-for-the-row.org");
    let long_facts = long_tree.facts();
    let long_query = long_facts
        .prepare_query(&DirectoryQuery::parse("row"), ContentScope::Line, &permit)
        .unwrap();
    let long = long_facts
        .project(&long_query, 1, 30, None, &permit)
        .unwrap();
    let long_plain = plain_rows(&long)[1].clone();
    assert!(!long_plain.contains('…'), "{long_plain:?}");
    assert!(long_plain.ends_with("this-basename-is-far-too-wide-for-the-row.org"));

    // A superseded worker must not replace the retained plan.
    let facts = std::sync::Arc::new(facts);
    let query = std::sync::Arc::new(query);
    let worker_facts = facts.clone();
    let worker_query = query.clone();
    let layouts_before = query.layout_calls();
    assert_cancelled(move |permit| {
        worker_query
            .project_reusing(
                &worker_facts,
                3,
                54,
                None,
                &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
                permit,
            )
            .is_err()
    });
    assert_eq!(query.layout_calls(), layouts_before);
    let fresh = query
        .project_reusing(
            &facts,
            3,
            54,
            None,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(query.layout_calls(), layouts_before + 1);
    assert_same(
        &facts.project(&query, 3, 54, None, &permit).unwrap(),
        &fresh,
    );
}

#[test]
fn joined_row_widths_are_not_measured_for_fitting_or_unjoined_rows() {
    use std::cell::Cell;

    let width_calls = Cell::new(0);
    let measure_width = |text: &str| {
        width_calls.set(width_calls.get() + 1);
        text.chars().count()
    };

    assert_eq!(
        super::summary::elision_label_budget(true, 12, " └─ ", (0, true), "📄", 100, measure_width,),
        None
    );
    assert_eq!(width_calls.get(), 0);

    assert_eq!(
        super::summary::elision_label_budget(
            false,
            500,
            " └─ ",
            (0, true),
            "📄",
            10,
            measure_width,
        ),
        None
    );
    assert_eq!(width_calls.get(), 0);
}

#[test]
fn compacted_directory_tail_has_one_shared_trailing_slash() {
    use crate::search_pattern::syntax::DirectoryQuery;

    let tree = Tree::new();
    tree.file("very-long-ancestor-directory/needle-dir/child.txt");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = facts
        .prepare_query(
            &DirectoryQuery::parse("needle-dir"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let summary = facts.project(&query, 1, 30, None, &permit).unwrap();
    let directory = tree.0.join("very-long-ancestor-directory/needle-dir");
    let row = summary
        .rows
        .iter()
        .find(|row| row.entry.map(|entry| facts.path(entry)) == Some(directory.clone()))
        .unwrap();
    let plain = pere_text::strip_ansi(&row.text);
    assert!(plain.contains('…'), "{plain:?}");
    assert!(plain.contains("needle-dir/ …"), "{plain:?}");
    assert!(!plain.contains("needle-dir//"), "{plain:?}");
}

#[test]
fn compacted_tail_fits_without_an_elision_marker_when_it_fills_the_row() {
    use crate::search_pattern::syntax::DirectoryQuery;

    let tree = Tree::new();
    let basename = format!("needle-{}.org", "x".repeat(37));
    tree.file(&format!("long-ancestor-name/{basename}"));
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = facts
        .prepare_query(
            &DirectoryQuery::parse("needle"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let summary = facts.project(&query, 1, 54, None, &permit).unwrap();
    let target = tree.0.join(format!("long-ancestor-name/{basename}"));
    let row = summary
        .rows
        .iter()
        .find(|row| row.entry.map(|entry| facts.path(entry)) == Some(target.clone()))
        .unwrap();
    let plain = pere_text::strip_ansi(&row.text);
    assert!(plain.ends_with(&basename), "{plain:?}");
    assert!(!plain.contains("long-ancestor-name"), "{plain:?}");
    assert!(!plain.contains('…'), "{plain:?}");
    assert_eq!(visible_width(&plain), 54, "{plain:?}");
}

#[test]
fn small_directories_spread_on_overflow_while_the_budget_allows() {
    // Card directories one level below the root, as notes/C*/ from a
    // project root: one, two, three and four matching files.
    let tree = Tree::new();
    tree.file("README.md");
    tree.file("top.org");
    for card in 1..=300 {
        tree.file(&format!("notes/C{card:03}/index.org"));
    }
    tree.file("notes/C002/report.org");
    for report in ["a", "b"] {
        tree.file(&format!("notes/C003/report-{report}.org"));
    }
    for report in ["a", "b", "c"] {
        tree.file(&format!("notes/C004/report-{report}.org"));
    }
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let summary = facts.summary("org", 12, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert_eq!(rows.len(), 12, "{rows:?}");
    let spread = [
        "C002/index.org",
        "C002/report.org",
        "C003/index.org",
        "C003/report-a.org",
        "C003/report-b.org",
    ];
    for path in spread {
        let row = summary
            .rows
            .iter()
            .find(|row| pere_text::strip_ansi(&row.text).ends_with(&format!(" {path}")))
            .unwrap_or_else(|| panic!("{path} in {rows:?}"));
        assert_eq!(
            facts.path(row.entry.unwrap()),
            tree.0.join("notes").join(path)
        );
        assert_eq!((row.kind, row.depth), (RowKind::Match, 2));
        assert_eq!(highlighted(row), ["org"], "{path}");
    }
    // Four matches keep the directory's own row, folded here.
    assert!(rows.iter().any(|row| row.ends_with(" C004/ …")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.ends_with(" C001/index.org")),
        "{rows:?}"
    );
    // Spreading costs rows: with fewer, the three-file directory folds
    // rather than pushing later directories out.
    let summary = facts.summary("org", 9, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert!(
        rows.iter().any(|row| row.ends_with(" C002/report.org")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.ends_with(" C003/ …")), "{rows:?}");
    assert!(rows.iter().any(|row| row.ends_with(" C004/ …")), "{rows:?}");
    // A selected file inside a spread directory keeps its row.
    let selected = tree.0.join("notes/C300/index.org");
    let summary = facts.summary("org", 9, Some(&selected), &permit).unwrap();
    let row = summary
        .rows
        .iter()
        .find(|row| row.entry == summary.selected)
        .unwrap();
    assert!(pere_text::strip_ansi(&row.text).ends_with(" C300/index.org"));
}

#[test]
fn results_that_fit_keep_every_directory_on_its_own_row() {
    let tree = Tree::new();
    tree.file("pair/x.org");
    tree.file("pair/y.org");
    tree.file("solo/deep/one.org");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    // Seven rows fit seven: the ordinary tree.
    let summary = facts.summary("org", 7, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert!(!summary.overflow);
    assert_eq!(rows.len(), 7, "{rows:?}");
    for name in [" pair/", " x.org", " y.org", " solo/", " deep/", " one.org"] {
        assert!(
            rows.iter().any(|row| row.ends_with(name)),
            "{name} {rows:?}"
        );
    }
    assert!(!rows.iter().any(|row| row.contains("/one.org")), "{rows:?}");
    // Six overflow: directories join their entries' rows.
    let summary = facts.summary("org", 6, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    assert_eq!(rows.len(), 4, "{rows:?}");
    for (row, (connector, path)) in rows[1..].iter().zip([
        (" ├─ ", " pair/x.org"),
        (" ├─ ", " pair/y.org"),
        (" └─ ", " solo/deep/one.org"),
    ]) {
        assert!(
            row.starts_with(connector) && row.ends_with(path),
            "{rows:?}"
        );
    }
}

#[test]
fn orderless_reveals_unlisted_descendant_and_projects_ancestor_highlights() {
    let tree = Tree::new();
    for file in 0..10 {
        tree.file(&format!("alpha/file{file}.rs"));
    }
    tree.file("alpha/deep/needle.rs");
    tree.file("beta/other.rs");
    let facts = tree.facts();
    let initial = facts
        .summary("", 6, None, &WorkerPermit::for_test())
        .unwrap();
    let needle = (0..facts.len())
        .find(|entry| facts.label(*entry) == "needle.rs")
        .unwrap();
    assert!(!initial.rows.iter().any(|row| row.entry == Some(needle)));
    let first = facts
        .summary("needle alpha", 3, None, &WorkerPermit::for_test())
        .unwrap();
    let second = facts
        .summary("alpha needle", 3, None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(first.matched, 1);
    assert_eq!(
        first.rows.iter().map(|row| row.entry).collect::<Vec<_>>(),
        second.rows.iter().map(|row| row.entry).collect::<Vec<_>>()
    );
    for expected in ["alpha", "needle"] {
        let row = first
            .rows
            .iter()
            .find(|row| row.text.contains(expected))
            .unwrap();
        assert!(row.highlights.iter().any(|(start, end)| {
            pere_text::strip_ansi(&row.text)
                .chars()
                .skip(*start)
                .take(end - start)
                .collect::<String>()
                == expected
        }));
    }
    // alpha and deep hold only the match: one compacted row, since the
    // four-row tree overflows three.
    assert!(first.rows.iter().any(|row| {
        pere_text::strip_ansi(&row.text).ends_with(" alpha/deep/needle.rs")
            && row.kind == RowKind::Match
            && row.entry == Some(needle)
    }));
}

#[test]
fn no_matches_keeps_root_without_counting_excluded_files() {
    let tree = Tree::new();
    tree.file("alpha/file.rs");
    let facts = tree.facts();
    let summary = facts
        .summary("absent", 10, None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(summary.matched, 0);
    assert_eq!(summary.rows.len(), 1);
    assert_eq!(summary.rows[0].kind, RowKind::Root);
}

#[test]
fn orderless_negation_and_affixes_keep_existing_matching_semantics() {
    let tree = Tree::new();
    tree.file("alpha/needle.rs");
    tree.file("alpha/test-needle.rs");
    tree.file("beta/needle.rs");
    let facts = tree.facts();
    let summary = facts
        .summary("=needle !test alpha", 30, None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(summary.matched, 1);
    assert_eq!(
        facts.path(summary.selected.unwrap()),
        tree.0.join("alpha/needle.rs")
    );
    assert!(
        !summary
            .rows
            .iter()
            .any(|row| row.text.contains("test-needle"))
    );
}

#[test]
fn depth_limit_and_worker_cancellation_are_observed() {
    let tree = Tree::new();
    tree.file("alpha/deep/needle.rs");
    let facts = Facts::scan(
        &tree.0,
        Policy::default(),
        Limits {
            depth: 1,
            ..Limits::default()
        },
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(facts.limit, Some(Limit::Depth));
    assert!(!(1..facts.len()).any(|entry| facts.label(entry) == "needle.rs"));
    let root = tree.0.clone();
    assert_cancelled(move |permit| {
        Facts::scan(
            &root,
            Policy::default(),
            Limits::default(),
            permit,
            highlight_excerpt,
        )
        .is_err()
    });
}

#[test]
fn empty_directories_and_symlinks_keep_raw_identity() {
    let tree = Tree::new();
    fs::create_dir(tree.0.join("empty")).unwrap();
    symlink(&tree.0, tree.0.join("cycle")).unwrap();
    fs::write(
        tree.0
            .join(std::ffi::OsString::from_vec(vec![b'c', 0x1b, b'x'])),
        "text",
    )
    .unwrap();
    let facts = tree.facts();
    assert_eq!(facts.len(), 4);
    let cycle = (0..facts.len())
        .find(|entry| facts.label(*entry) == "cycle")
        .unwrap();
    assert_eq!(facts.kind(cycle), EntryKind::Symlink);
    assert!(facts.nodes[cycle].children().is_empty());
    assert!(!facts.labels.contains('\x1b'));
    assert!((1..facts.len()).all(|entry| facts.path(entry).exists()));
}

#[test]
fn discovery_shares_ignore_hidden_and_generated_exclusions() {
    let tree = Tree::new();
    fs::create_dir(tree.0.join(".git")).unwrap();
    tree.file(".gitignore");
    fs::write(tree.0.join(".gitignore"), "ignored/\n*.tmp\n").unwrap();
    tree.file("ignored/file.rs");
    tree.file("ordinary/a.tmp");
    tree.file("ordinary/a.rs");
    tree.file(".secret/a.rs");
    tree.file("target/a.rs");
    tree.file("photo.PNG");
    let facts = tree.facts();
    assert!(!(1..facts.len()).any(|entry| matches!(
        facts.label(entry),
        "ignored" | ".secret" | "target" | "photo.PNG" | "a.tmp"
    )));
    let all = Facts::scan(
        &tree.0,
        Policy {
            hidden: true,
            no_ignore: true,
        },
        Limits::default(),
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    assert!((1..all.len()).any(|entry| all.label(entry) == "ignored"));
    assert!((1..all.len()).any(|entry| all.label(entry) == ".secret"));
    assert!(
        !(1..all.len()).any(|entry| matches!(all.label(entry), "target" | "photo.PNG" | ".git"))
    );
}

#[test]
fn limits_report_partial_and_protected_selection_can_overflow() {
    let tree = Tree::new();
    for file in 0..12 {
        tree.file(&format!("branch/file{file}.rs"));
    }
    let facts = Facts::scan(
        &tree.0,
        Policy::default(),
        Limits {
            nodes: 5,
            ..Limits::default()
        },
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(facts.len(), 5);
    assert_eq!(facts.limit, Some(Limit::Nodes));
    let summary = facts
        .summary("", 4, None, &WorkerPermit::for_test())
        .unwrap();
    assert!(summary.partial);
    // Too few rows to list a child: the stopped branch folds inline.
    assert_eq!(summary.rows.len(), 2);
    assert!(pere_text::strip_ansi(&summary.rows[1].text).ends_with("branch/ …"));
    // A listed child keeps both the known count and the unscanned remainder.
    let summary = facts
        .summary("", 5, None, &WorkerPermit::for_test())
        .unwrap();
    assert!(
        summary
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Unexplored)
    );
    assert!(
        summary
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Unlisted(2))
    );
    assert!(!pere_text::strip_ansi(&summary.rows[1].text).ends_with("…"));
    let full = tree.facts();
    let target = tree.0.join("branch/file9.rs");
    let summary = full
        .summary("", 2, Some(&target), &WorkerPermit::for_test())
        .unwrap();
    assert!(summary.overflow);
    assert_eq!(full.path(summary.selected.unwrap()), target);
    assert!(summary.rows.iter().any(|row| row.entry == summary.selected));
    let bytes = Facts::scan(
        &tree.0,
        Policy::default(),
        Limits {
            bytes: std::mem::size_of::<Node>() + 64,
            ..Limits::default()
        },
        &WorkerPermit::for_test(),
        highlight_excerpt,
    )
    .unwrap();
    assert_eq!(bytes.limit, Some(Limit::Bytes));
}

#[test]
fn direct_child_paths_allocate_once_and_preserve_raw_spelling() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let roots = ["/", "/base", "/base/", "/base//", "relative", ""]
        .into_iter()
        .map(std::ffi::OsString::from)
        .chain(std::iter::once(std::ffi::OsString::from_vec(
            b"/raw-root-\xff/".to_vec(),
        )));
    for root in roots {
        for name in [b"plain.rs".as_slice(), b"odd:\xff\n\x1b.rs".as_slice()] {
            let mut facts = Facts::seed(Path::new(&root), Policy::default(), highlight_excerpt);
            let label = pere_text::sanitize_label_owned(String::from_utf8_lossy(name).into_owned());
            let label_start = facts.labels.len();
            facts.labels.push_str(&label);
            facts.names.extend_from_slice(name);
            let mut directory = Node::new(
                Some(0),
                0..name.len(),
                label_start..facts.labels.len(),
                EntryKind::Directory,
                Children::Complete,
                1,
            );
            directory.set_children(2..3);
            facts.nodes.push(directory);
            let mut expected = facts.root.clone();
            expected.push(OsStr::from_bytes(name));
            let (direct, allocations) = crate::alloc_count::count_allocations(|| facts.path(1));
            assert_eq!(
                allocations, 1,
                "one owned path, without an ancestry allocation"
            );
            assert_eq!(
                direct.as_os_str().as_bytes(),
                expected.as_os_str().as_bytes()
            );
            let leaf = b"nested\xfe\n.rs";
            let leaf_start = facts.names.len();
            facts.names.extend_from_slice(leaf);
            facts.nodes.push(Node::new(
                Some(1),
                leaf_start..facts.names.len(),
                0..0,
                EntryKind::File,
                Children::Complete,
                2,
            ));
            expected.push(OsStr::from_bytes(leaf));
            assert_eq!(
                facts.path(2).as_os_str().as_bytes(),
                expected.as_os_str().as_bytes(),
                "nested identity retains the existing generic reconstruction"
            );
        }
    }
}

#[test]
fn packed_invalid_names_remain_distinct_when_display_labels_collide() {
    let mut facts = Facts {
        root: PathBuf::from("/raw-name-fixture"),
        highlighter: highlight_excerpt,
        discovery_complete: true,
        policy: Policy::default(),
        limit: None,
        unreadable_directories: 0,
        rows: None,
        names: vec![b'b', 0xff, b'b', 0xfe],
        labels: "rootb�b�".to_owned(),
        root_link: None,
        links: Default::default(),
        nodes: vec![Node::new(
            None,
            0..0,
            0..4,
            EntryKind::Directory,
            Children::Complete,
            0,
        )],
    };
    facts.nodes[0].set_children(1..3);
    for (name, label) in [(0..2, 4..8), (2..4, 8..12)] {
        facts.nodes.push(Node::new(
            Some(0),
            name,
            label,
            EntryKind::File,
            Children::Complete,
            1,
        ));
    }
    assert_eq!(facts.label(1), facts.label(2));
    assert_ne!(facts.path(1), facts.path(2));
    let selected = facts.path(2);
    let summary = facts
        .summary("", 20, Some(&selected), &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(summary.selected, Some(2));
}

#[test]
fn changed_query_selects_matching_file_instead_of_retained_context() {
    let tree = Tree::new();
    tree.file("alpha/deep/needle.rs");
    let facts = tree.facts();
    for previous in [&tree.0, &tree.0.join("alpha")] {
        let summary = facts
            .summary("needle", 20, Some(previous), &WorkerPermit::for_test())
            .unwrap();
        assert_eq!(
            facts.path(summary.selected.unwrap()),
            tree.0.join("alpha/deep/needle.rs")
        );
    }
}

#[test]
fn styled_tree_connectors_and_icons_preserve_unicode_match_offsets() {
    let tree = Tree::new();
    tree.file("alpha/βneedle.rs");
    tree.file("zeta/last.py");
    let facts = tree.facts();
    let full = facts
        .summary("", 30, None, &WorkerPermit::for_test())
        .unwrap();
    let plain: Vec<_> = full
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    assert!(
        plain
            .iter()
            .any(|row| row.starts_with(" ├─ ") && row.ends_with("alpha/"))
    );
    assert!(
        plain
            .iter()
            .any(|row| row.starts_with(" │  └─ ") && row.ends_with("βneedle.rs"))
    );
    assert!(
        plain
            .iter()
            .any(|row| row.starts_with(" └─ ") && row.ends_with("zeta/"))
    );
    let icon = crate::mode::listing_icon(Path::new("βneedle.rs"), false);
    assert!(
        plain
            .iter()
            .any(|row| row.contains(icon.glyph) && row.ends_with("βneedle.rs"))
    );
    let matched = facts
        .summary("βneedle", 30, None, &WorkerPermit::for_test())
        .unwrap();
    let row = matched
        .rows
        .iter()
        .find(|row| row.text.contains("βneedle.rs"))
        .unwrap();
    let label = pere_text::strip_ansi(&row.text);
    assert!(row.highlights.iter().any(|&(start, end)| {
        label
            .chars()
            .skip(start)
            .take(end - start)
            .collect::<String>()
            == "βneedle"
    }));
}

/// Each row's plain text, level and kind: everything a summary shows.
fn shown_rows(summary: &Summary) -> Vec<(String, usize, RowKind)> {
    summary
        .rows
        .iter()
        .map(|row| (pere_text::strip_ansi(&row.text), row.depth, row.kind))
        .collect()
}

#[test]
fn preview_scan_sized_to_its_rows_shows_the_complete_preview_rows() {
    let tree = Tree::new();
    // Shapes the layout weighs: branches with nested directories, single
    // children, empty directories (no folded marker), a directory whose own
    // ignore file hides everything, hidden-only contents, a wide directory
    // with an `N unlisted` row and depth past the preview limit.
    for top in ["alpha", "beta", "gamma", "delta"] {
        for sub in 0..4 {
            tree.file(&format!("{top}/sub{sub}/leaf{sub}.rs"));
            tree.file(&format!("{top}/sub{sub}/deeper/x/y.rs"));
        }
        tree.file(&format!("{top}/file.org"));
    }
    tree.file("single/only/one.rs");
    fs::create_dir_all(tree.0.join("empty")).unwrap();
    fs::create_dir_all(tree.0.join("alpha/empty-inner")).unwrap();
    tree.file("ignored-all/kept.rs");
    fs::write(tree.0.join("ignored-all/.ignore"), "*\n").unwrap();
    tree.file("hidden-only/.secret");
    for entry in 0..12 {
        tree.file(&format!("wide/w{entry:02}.rs"));
    }
    tree.file("root.md");
    let permit = WorkerPermit::for_test();
    let complete = Facts::scan(
        &tree.0,
        Policy::default(),
        PREVIEW_LIMITS,
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    for rows in 1..=70 {
        let sized =
            Facts::scan_preview(&tree.0, Policy::default(), rows, &permit, highlight_excerpt)
                .unwrap();
        assert!(sized.covers_rows(rows));
        assert_eq!(sized.rows.is_some(), !sized.covers_rows(rows + 1));
        // A window shows that height or a few rows fewer; which entries a
        // height shows does not grow monotonically with it.
        for shown in rows.saturating_sub(super::scan::PREVIEW_ROW_SLACK).max(1)..=rows {
            assert_eq!(
                shown_rows(&sized.summary("", shown, None, &permit).unwrap()),
                shown_rows(&complete.summary("", shown, None, &permit).unwrap()),
                "scanned for {rows} rows, showing {shown}"
            );
        }
    }
    // A subtree of the admitted discovery uses the identical row planner.
    let retained = tree.facts();
    for root in [&tree.0, &tree.0.join("alpha"), &tree.0.join("ignored-all")] {
        for rows in [1, 6, 15, 30, 70] {
            let reused = retained
                .retained_preview(root, rows, &permit)
                .unwrap()
                .unwrap();
            let fresh =
                Facts::scan_preview(root, Policy::default(), rows, &permit, highlight_excerpt)
                    .unwrap();
            assert_eq!(reused.limit, fresh.limit, "{} at {rows}", root.display());
            for shown in rows.saturating_sub(super::scan::PREVIEW_ROW_SLACK).max(1)..=rows {
                assert_eq!(
                    shown_rows(&reused.summary("", shown, None, &permit).unwrap()),
                    shown_rows(&fresh.summary("", shown, None, &permit).unwrap()),
                    "{} at {rows}, showing {shown}",
                    root.display(),
                );
            }
        }
    }
    // The root's entries fill a short preview: its directories are only
    // probed, so an empty one and one whose ignore file hides all it holds
    // are complete, and the others are folded without being listed.
    let short =
        Facts::scan_preview(&tree.0, Policy::default(), 6, &permit, highlight_excerpt).unwrap();
    assert!(
        short.len() * 2 < complete.len(),
        "{} of {}",
        short.len(),
        complete.len()
    );
    assert_eq!(short.limit, Some(Limit::Rows));
    let empty = (1..short.len())
        .find(|&entry| short.label(entry) == "empty")
        .unwrap();
    assert_eq!(short.nodes[empty].state, Children::Complete);
    let ignored = (1..short.len())
        .find(|&entry| short.label(entry) == "ignored-all")
        .unwrap();
    assert_eq!(short.nodes[ignored].state, Children::Complete);
    let alpha = (1..short.len())
        .find(|&entry| short.label(entry) == "alpha")
        .unwrap();
    assert_eq!(short.nodes[alpha].state, Children::Pending);
    assert!(short.nodes[alpha].children().is_empty());
}

#[test]
fn preview_source_respects_hidden_policy_and_marks_the_depth_boundary() {
    use crate::entry_source::{EntryPolicy, EntrySource};
    let tree = Tree::new();
    tree.file("one/two/three/four/too-deep.rs");
    tree.file(".hidden.org");
    let permit = WorkerPermit::for_test();
    let snapshot = DirectorySource {
        highlighter: highlight_excerpt,
    }
    .load_preview(&tree.0, EntryPolicy::default(), 30, &permit)
    .unwrap();
    let visible = snapshot
        .prepare("", 30, None, Some(&crate::test_fixtures::CATALOG), &permit)
        .unwrap();
    assert!(!visible.rows.iter().any(|row| row.text.contains("too-deep")));
    assert!(
        !visible
            .rows
            .iter()
            .any(|row| row.text.contains(".hidden.org"))
    );
    // The depth boundary folds the last scanned directory inline, on its own
    // selectable row, with no omission row.
    assert!(
        visible
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(&row.text).ends_with("three/ …")
                && row.target.is_some())
    );
    assert!(visible.rows.iter().all(|row| row.target.is_some()));
    let snapshot = DirectorySource {
        highlighter: highlight_excerpt,
    }
    .load_preview(
        &tree.0,
        EntryPolicy {
            hidden: true,
            no_ignore: false,
        },
        30,
        &permit,
    )
    .unwrap();
    assert!(
        snapshot
            .prepare("", 30, None, Some(&crate::test_fixtures::CATALOG), &permit)
            .unwrap()
            .rows
            .iter()
            .any(|row| row.text.contains(".hidden.org"))
    );
}

#[test]
fn trailing_slash_matches_directories_without_hiding_descendants() {
    let tree = Tree::new();
    tree.file("src/child.rs");
    tree.file("src.rs");
    tree.file("other/child.rs");
    fs::create_dir_all(tree.0.join("pkg/src")).unwrap();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let directory = tree.0.join("src");
    for query in ["src", "src/"] {
        let summary = facts.summary(query, 30, Some(&directory), &permit).unwrap();
        assert_eq!(
            summary.selected.map(|entry| facts.path(entry)),
            Some(directory.clone())
        );
        assert!(summary.rows.iter().any(|row| row.kind == RowKind::Match
            && row.entry.map(|entry| facts.path(entry)) == Some(directory.clone())));
    }
    let summary = facts.summary("src/", 30, None, &permit).unwrap();
    assert_eq!(
        summary.selected.map(|entry| facts.path(entry)),
        Some(directory.clone())
    );
    let matched: Vec<_> = summary
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Match)
        .map(|row| facts.path(row.entry.unwrap()))
        .collect();
    assert!(matched.contains(&directory));
    assert!(matched.contains(&tree.0.join("src/child.rs")));
    assert!(matched.contains(&tree.0.join("pkg/src")));
    assert!(!matched.contains(&tree.0.join("src.rs")));
    assert!(!matched.contains(&tree.0.join("other/child.rs")));
    for query in ["pkg/src/", "pkg/src/$"] {
        let summary = facts.summary(query, 2, None, &permit).unwrap();
        assert_eq!(summary.matched, 1);
        assert_eq!(
            summary.selected.map(|entry| facts.path(entry)),
            Some(tree.0.join("pkg/src"))
        );
    }
    assert_eq!(
        facts
            .summary("missing/", 30, None, &permit)
            .unwrap()
            .matched,
        0
    );
    let excluded = facts.summary("!src/", 30, None, &permit).unwrap();
    assert!(!excluded.rows.iter().any(|row| row.kind == RowKind::Match
        && row.entry.map(|entry| facts.path(entry)) == Some(directory.clone())));
}

#[test]
fn trailing_slash_preserves_content_eligibility_and_highlight_coordinates() {
    use crate::search_pattern::syntax::DirectoryQuery;
    let tree = Tree::new();
    tree.file("é/src/child.rs");
    fs::write(tree.0.join("é/src/child.rs"), "needle\n").unwrap();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    for (text, expected) in [("é/src/ #", 2), ("é/src/ # needle", 1)] {
        let query = facts
            .prepare_query(&DirectoryQuery::parse(text), ContentScope::Line, &permit)
            .unwrap();
        let summary = facts.project(&query, 30, 54, None, &permit).unwrap();
        assert_eq!(summary.matched, expected);
        for row in &summary.rows {
            let plain = pere_text::strip_ansi(&row.text);
            assert!(
                row.highlights
                    .iter()
                    .all(|&(start, end)| start <= end && end <= plain.chars().count())
            );
        }
        if text.ends_with("needle") {
            assert!(
                summary
                    .rows
                    .iter()
                    .filter(|row| row.kind == RowKind::Match)
                    .all(|row| !facts.is_dir(row.entry.unwrap()))
            );
        }
    }
}

#[test]
fn styled_summary_worker_allocations_remain_bounded() {
    let tree = Tree::new();
    for branch in ["alpha", "beta", "gamma"] {
        for file in 0..4 {
            tree.file(&format!("{branch}/file{file}.rs"));
        }
    }
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    facts.summary("", 20, None, &permit).unwrap();
    let (summary, count) =
        crate::alloc_count::count_allocations(|| facts.summary("", 20, None, &permit).unwrap());
    assert_eq!(summary.rows.len(), 16);
    assert!(count <= 150, "worker allocations {count}");
}

#[test]
fn content_eligibility_uses_one_line_and_retains_existing_tree_context() {
    use crate::search_pattern::syntax::DirectoryQuery;
    let tree = Tree::new();
    tree.file("src/good.rs");
    tree.file("src/cross-line.rs");
    fs::write(tree.0.join("src/good.rs"), "A foo\nfoo Bar\nblocked\n").unwrap();
    fs::write(tree.0.join("src/cross-line.rs"), "foo\nBar\n").unwrap();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = DirectoryQuery::parse("=rs # foo Bar !blocked");
    let prepared = facts
        .prepare_query(&query, ContentScope::Line, &permit)
        .unwrap();
    let summary = facts
        .project(&prepared, 20, usize::MAX, None, &permit)
        .unwrap();
    assert_eq!(summary.matched, 1);
    assert!(!summary.partial);
    let matched: Vec<_> = summary
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Match)
        .collect();
    assert_eq!(matched.len(), 1);
    assert!(matched[0].text.contains("good.rs"));
    assert!(pere_text::strip_ansi(&matched[0].text).contains("2 foo Bar"));
    // The result fits, so its directory keeps a row of its own.
    assert!(pere_text::strip_ansi(&matched[0].text).contains(" good.rs"));
    assert!(
        summary
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(&row.text).ends_with(" src/"))
    );
    let entry = matched[0].entry.unwrap();
    let hit = prepared.content(entry).unwrap();
    assert_eq!((hit.byte, hit.line, hit.column), (6, 2, 1));
    // A selection finds its hit, and the excerpt it keeps, by byte.
    let found = prepared.content_at(entry, 6).unwrap();
    assert!(found.extract.contains("foo Bar"), "{}", found.extract);
    assert!(prepared.content_at(entry, 7).is_none());
    assert_eq!(prepared.content_scope(), Some(ContentScope::Line));
    assert!(!prepared.pending_content());

    let whole = facts
        .prepare_query(&query, ContentScope::File, &permit)
        .unwrap();
    // The experimentation option preserves whole-file exclusion semantics.
    assert_eq!(
        facts
            .project(&whole, 20, usize::MAX, None, &permit)
            .unwrap()
            .matched,
        1
    );
    assert_eq!(whole.content_scope(), Some(ContentScope::File));
}

#[test]
fn pending_content_and_cached_reprojection_do_not_read_contents() {
    use crate::search_pattern::syntax::DirectoryQuery;
    let tree = Tree::new();
    tree.file("src/file.rs");
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let active = facts
        .prepare_query(
            &DirectoryQuery::parse("# text"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    fs::remove_file(tree.0.join("src/file.rs")).unwrap();
    for budget in [2, 20] {
        let projection = facts
            .project(&active, budget, usize::MAX, None, &permit)
            .unwrap();
        assert_eq!(projection.matched, 1);
    }
    let pending = facts
        .prepare_query(&DirectoryQuery::parse("=rs #"), ContentScope::Line, &permit)
        .unwrap();
    assert!(pending.pending_content());
    assert_eq!(pending.content_scope(), None);
    assert_eq!(
        facts
            .project(&pending, 20, usize::MAX, None, &permit)
            .unwrap()
            .matched,
        1
    );
}

#[test]
fn content_hits_outside_accepted_discovery_are_visibly_partial() {
    use crate::search_pattern::syntax::DirectoryQuery;
    let tree = Tree::new();
    tree.file("src/file.rs");
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        Policy::default(),
        Limits {
            depth: 0,
            ..Limits::default()
        },
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let prepared = facts
        .prepare_query(
            &DirectoryQuery::parse("# text"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let summary = facts
        .project(&prepared, 20, usize::MAX, None, &permit)
        .unwrap();
    assert_eq!(summary.matched, 0);
    assert!(summary.partial);
}

#[test]
fn content_excerpts_align_with_a_responsive_gap_and_unicode_match_offsets() {
    use crate::search_pattern::syntax::DirectoryQuery;
    use unicode_width::UnicodeWidthStr;
    let tree = Tree::new();
    for name in ["a.rs", "longer-name.rs", "界.rs"] {
        tree.file(name);
        fs::write(tree.0.join(name), "let needle = 123;\n").unwrap();
    }
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let prepared = facts
        .prepare_query(
            &DirectoryQuery::parse("# needle"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    for columns in [54, 100] {
        let summary = facts
            .project(&prepared, 20, columns, None, &permit)
            .unwrap();
        let rows: Vec<_> = summary
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Match)
            .collect();
        let mut starts = Vec::new();
        for row in rows {
            let plain = pere_text::strip_ansi(&row.text);
            let at = plain.find("1 ").unwrap();
            starts.push(UnicodeWidthStr::width(&plain[..at]));
            assert!(starts.last().unwrap() < &columns);
            assert!(row.highlights.iter().any(|&(start, end)| {
                plain
                    .chars()
                    .skip(start)
                    .take(end - start)
                    .collect::<String>()
                    == "needle"
            }));
        }
        assert!(starts.windows(2).all(|pair| pair[0] == pair[1]));
    }
}

#[test]
fn fifo_ignore_does_not_block_directory_scan() {
    let tree = Tree::new();
    tree.file("visible.rs");
    let fifo = tree.0.join(".gitignore");
    crate::test_fixtures::test_fifo(&fifo, 0o600);
    scan_with_fifo(&tree.0, &fifo);
    #[cfg(not(target_os = "wasi"))]
    with_global_configs(
        "directory::tests::fifo_ignore_does_not_block_directory_scan",
        |tree, candidates| {
            for path in candidates {
                fs::remove_file(path).unwrap();
                crate::test_fixtures::test_fifo(path, 0o600);
                let facts = scan_with_fifo(&tree.0, path);
                assert!(facts.unreadable_directories > 0);
                assert!((1..facts.len()).any(|entry| facts.label(entry) == "visible.rs"));
                fs::remove_file(path).unwrap();
                fs::write(path, "").unwrap();
            }
        },
    );
}

fn scan_with_fifo(root: &Path, fifo: &Path) -> Facts {
    use std::os::unix::fs::OpenOptionsExt;
    let root = root.to_owned();
    let (send, recv) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("fifo ignore scan", move |permit| {
        send.send(Facts::scan(
            &root,
            Policy::default(),
            Limits::default(),
            permit,
            highlight_excerpt,
        ))
        .unwrap();
        Ok(())
    });
    let result = recv.recv_timeout(std::time::Duration::from_secs(3));
    let drained = if result.is_err() {
        // Release a broken blocking open before asserting the timeout. The
        // nonblocking writer succeeds only when the reader has opened the FIFO.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Ok(writer) = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(fifo)
            {
                drop(writer);
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::yield_now();
        }
        recv.recv_timeout(std::time::Duration::from_secs(3)).is_ok()
    } else {
        true
    };
    if drained {
        job.wait_result().unwrap();
    } else {
        drop(job);
    }
    result.expect("FIFO blocked the directory scan").unwrap()
}

#[test]
fn oversized_ignore_file_is_not_applied() {
    let tree = Tree::new();
    fs::create_dir(tree.0.join(".git")).unwrap();
    tree.file("visible.rs");
    fs::write(
        tree.0.join(".gitignore"),
        format!("visible.rs\n{}", "#".repeat(1024 * 1024)),
    )
    .unwrap();
    let facts = tree.facts();
    assert!((1..facts.len()).any(|entry| facts.label(entry) == "visible.rs"));
    #[cfg(not(target_os = "wasi"))]
    with_global_configs(
        "directory::tests::oversized_ignore_file_is_not_applied",
        |tree, candidates| {
            let excludes = tree.0.join("rules");
            fs::write(&excludes, "visible.rs\n").unwrap();
            let config = format!("[core]\nexcludesFile = {}\n", excludes.display());
            let check = |hidden, rejected| {
                let rules = ignore_rules::Rules::load(&tree.0, false, &WorkerPermit::for_test());
                assert_eq!(rules.inherited_error(Default::default()), rejected);
                let facts = tree.facts();
                assert_eq!(facts.unreadable_directories > 0, rejected);
                assert_eq!(
                    !(1..facts.len()).any(|entry| facts.label(entry) == "visible.rs"),
                    hidden
                );
            };
            // Each captured candidate must be a real dependency input: only it has
            // a setting, so lookup must reach it through every earlier empty file.
            for path in candidates {
                fs::write(path, &config).unwrap();
                assert_eq!(
                    ignore::gitignore::gitconfig_excludes_path(),
                    Some(excludes.clone())
                );
                check(true, false);
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_len(1024 * 1024 + 1)
                    .unwrap();
                assert_eq!(
                    ignore::gitignore::gitconfig_excludes_path(),
                    Some(excludes.clone())
                );
                check(false, true);
                fs::write(path, "").unwrap();
            }
            fs::write(&candidates[1], &config).unwrap();
            fs::remove_file(&candidates[0]).unwrap();
            symlink(&candidates[1], &candidates[0]).unwrap();
            check(true, false);
            fs::remove_file(&candidates[0]).unwrap();
            for path in candidates {
                fs::write(path, "").unwrap();
            }
            let fallback = candidates[2].parent().unwrap().join("ignore");
            fs::write(&fallback, "visible.rs\n").unwrap();
            assert_eq!(ignore::gitignore::gitconfig_excludes_path(), Some(fallback));
            check(true, false);
        },
    );
}

/// Potential config locations inside the isolated fixture, independent of capture.
#[cfg(not(target_os = "wasi"))]
const CONFIG_LOCATIONS: &[&str] = &[
    "global",
    "home/.gitconfig",
    "home/.config/git/config",
    "xdg/git/config",
    "system",
];

/// All Git configuration belongs to this process fixture, never the user's.
#[cfg(not(target_os = "wasi"))]
fn with_global_configs(test: &str, body: impl FnOnce(&Tree, &[PathBuf])) {
    with_global_config_case(test, "set", body);
}

#[cfg(not(target_os = "wasi"))]
fn with_global_config_case(test: &str, case: &str, body: impl FnOnce(&Tree, &[PathBuf])) {
    let tree = Tree::new();
    for name in CONFIG_LOCATIONS {
        tree.file(name);
        fs::write(tree.0.join(name), "").unwrap();
    }
    tree.file("scan/.git/keep");
    tree.file("scan/visible.rs");
    if !crate::test_fixtures::run_isolated(test, |command| {
        command
            .env("PERE_CONFIG_FIXTURE", &tree.0)
            .env("PERE_CONFIG_CASE", case)
            .env("HOME", tree.0.join("home"))
            .env("GIT_CONFIG_SYSTEM", tree.0.join("system"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        match case {
            "set" => {
                command
                    .env("GIT_CONFIG_GLOBAL", tree.0.join("global"))
                    .env("XDG_CONFIG_HOME", tree.0.join("xdg"));
            }
            "empty" => {
                command
                    .env("GIT_CONFIG_GLOBAL", "")
                    .env("XDG_CONFIG_HOME", "");
            }
            "unset" => {
                command
                    .env_remove("GIT_CONFIG_GLOBAL")
                    .env_remove("XDG_CONFIG_HOME");
            }
            _ => unreachable!(),
        }
    }) {
        return;
    }
    let root = PathBuf::from(std::env::var_os("PERE_CONFIG_FIXTURE").unwrap());
    crate::test_fixtures::capture_startup_environment();
    let candidates: Vec<_> = crate::paths::startup_paths()
        .unwrap()
        .git_config
        .iter()
        .flatten()
        .cloned()
        .collect();
    body(&Tree(root.join("scan"), None), &candidates);
}

#[cfg(not(target_os = "wasi"))]
fn config_inputs_match(
    captured: &std::collections::BTreeSet<PathBuf>,
    consulted: &std::collections::BTreeSet<PathBuf>,
) -> bool {
    captured == consulted
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn captured_config_inputs_match_dependency_in_both_directions() {
    assert!(
        include_str!("../../Cargo.lock").contains("name = \"ignore\"\nversion = \"0.4.34\"\n"),
        "Recheck config-input parity when the ignore version changes"
    );
    let selected = std::env::var("PERE_CONFIG_CASE").ok();
    for case in ["set", "empty", "unset"] {
        if selected.as_deref().is_some_and(|selected| selected != case) {
            continue;
        }
        with_global_config_case(
            "directory::tests::captured_config_inputs_match_dependency_in_both_directions",
            case,
            |tree, candidates| {
                let root = tree.0.parent().unwrap();
                let locations: Vec<_> = CONFIG_LOCATIONS
                    .iter()
                    .map(|name| root.join(name))
                    .collect();
                for path in &locations {
                    fs::write(
                        path,
                        format!(
                            "[core]\nexcludesFile = {}\n",
                            path.with_extension("marker").display()
                        ),
                    )
                    .unwrap();
                }
                let mut consulted = std::collections::BTreeSet::new();
                while let Some(marker) = ignore::gitignore::gitconfig_excludes_path() {
                    let Some(path) = locations
                        .iter()
                        .find(|path| path.with_extension("marker") == marker)
                    else {
                        break;
                    };
                    assert!(
                        consulted.insert(path.clone()),
                        "dependency returned a cleared marker"
                    );
                    fs::write(path, "").unwrap();
                }
                let captured = candidates.iter().cloned().collect();
                assert!(
                    config_inputs_match(&captured, &consulted),
                    "{case}: captured {captured:?}, consulted {consulted:?}"
                );
                // A newly consulted input must invalidate a previous capture that
                // lacks it. A one-way subset check incorrectly accepts this control.
                let mut previous_capture = captured.clone();
                previous_capture.remove(consulted.first().unwrap());
                assert!(
                    !config_inputs_match(&previous_capture, &consulted),
                    "a consulted config input absent from capture was accepted"
                );
            },
        );
    }
}

#[test]
fn retained_ancestor_visits_scale_with_matches_and_unique_nodes() {
    for count in [32, 64] {
        let tree = Tree::new();
        for index in 0..count {
            tree.file(&format!("a/b/c/d/needle-{index:03}.org"));
        }
        let facts = tree.facts();
        let permit = WorkerPermit::for_test();
        let query = facts
            .prepare_query(
                &crate::search_pattern::syntax::DirectoryQuery::parse("needle"),
                ContentScope::default(),
                &permit,
            )
            .unwrap();
        let plan = summary::plan(&facts, &query, count + 10, None, &permit).unwrap();
        assert!(
            plan.parent_visits <= count * 2 + 4,
            "{count} matches visited {} ancestors",
            plan.parent_visits
        );
    }
}

#[test]
fn matching_ancestor_already_retained_still_counts_as_match() {
    let tree = Tree::new();
    tree.file("needle-dir/middle/needle-leaf.org");
    let mut facts = tree.facts();
    // Reorder this single-child chain so the descendant is visited first.
    // Rewrite both index links; each nonempty child range is a singleton.
    let last = facts.nodes.len() - 1;
    let remap = |index: usize| {
        if index == 1 {
            last
        } else if index == last {
            1
        } else {
            index
        }
    };
    facts.nodes.swap(1, last);
    for node in &mut facts.nodes {
        if let Some(parent) = node.parent() {
            node.parent = narrow(remap(parent));
        }
        let children = node.children();
        if !children.is_empty() {
            assert_eq!(children.len(), 1);
            let child = remap(children.start);
            node.children = narrow_range(child..child + 1);
        }
    }
    let permit = WorkerPermit::for_test();
    let mut query = facts
        .prepare_query(
            &crate::search_pattern::syntax::DirectoryQuery::parse("needle"),
            ContentScope::default(),
            &permit,
        )
        .unwrap();
    query.matches = query::Matches::Some(vec![narrow(1), narrow(last)]);
    let selected = tree.0.join("needle-dir/middle/needle-leaf.org");
    for columns in [54, 100] {
        let result = facts
            .project(&query, 10, columns, Some(&selected), &permit)
            .unwrap();
        assert_eq!(result.matched, 2);
        assert_eq!(result.selected, Some(1));
        assert!(result.rows.iter().any(|row| row.entry == Some(0)));
        assert!(result.rows.iter().any(|row| row.entry == Some(last)));
    }
}

#[test]
fn retained_preview_uses_completed_snapshot_and_pending_subtrees_fall_back() {
    let tree = Tree::new();
    tree.file("child/old.org");
    let permit = WorkerPermit::for_test();
    let retained = tree.facts();
    tree.file("child/new.org");
    let root = tree.0.join("child");
    let reused = retained
        .retained_preview(&root, 20, &permit)
        .unwrap()
        .unwrap();
    let fresh =
        Facts::scan_preview(&root, Policy::default(), 20, &permit, highlight_excerpt).unwrap();
    assert!(
        shown_rows(&reused.summary("", 20, None, &permit).unwrap())
            .iter()
            .any(|row| row.0.contains("old.org"))
    );
    assert!(
        !shown_rows(&reused.summary("", 20, None, &permit).unwrap())
            .iter()
            .any(|row| row.0.contains("new.org"))
    );
    assert!(
        shown_rows(&fresh.summary("", 20, None, &permit).unwrap())
            .iter()
            .any(|row| row.0.contains("new.org"))
    );
    let mut incomplete = retained;
    let child = incomplete
        .find_path(&root, |_| true, &permit)
        .unwrap()
        .unwrap();
    incomplete.nodes[child].state = Children::Pending;
    assert!(
        incomplete
            .retained_preview(&root, 20, &permit)
            .unwrap()
            .is_none()
    );
}

#[test]
fn listing_icons_and_excerpt_syntax_select_through_the_session_catalog() {
    use crate::search_pattern::syntax::DirectoryQuery;
    use crate::test_fixtures::{DerivedMode, registered_catalog};
    let tree = Tree::new();
    tree.file("a.derived");
    tree.file("named.txt");
    fs::write(tree.0.join("lib.derived"), "fn needle() {}\n").unwrap();
    let named: &'static str = Box::leak(
        tree.0
            .join("named.txt")
            .to_str()
            .unwrap()
            .to_owned()
            .into_boxed_str(),
    );
    fn marked(mode: &mut pere_core::mode::MajorMode) {
        mode.icon = Some(pere_core::mode::Icon {
            glyph: "Ж",
            ..pere_lang::modes::RUST_MODE.icon()
        });
    }
    let (registered, _) = registered_catalog(DerivedMode {
        rules: Box::leak(Box::new([
            pere_core::rules::Pattern::Extension("derived"),
            pere_core::rules::Pattern::Path(named),
        ])),
        adjust: marked,
        ..DerivedMode::of(&pere_lang::modes::RUST_MODE)
    });
    let builtin = crate::test_fixtures::CATALOG.clone();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let icon_rows = |catalog: &pere_core::mode::Catalog| {
        let summary = facts
            .summary_in(
                "",
                20,
                None,
                &crate::test_fixtures::excerpt_syntax(catalog),
                &permit,
            )
            .unwrap();
        summary
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .filter(|row| row.contains('Ж'))
            .count()
    };
    // The suffix rule and the full-path rule both reach the listing icon.
    assert_eq!(icon_rows(&registered), 3);
    assert_eq!(icon_rows(&builtin), 0);
    let query = facts
        .prepare_query(
            &DirectoryQuery::parse("lib # needle"),
            ContentScope::Line,
            &permit,
        )
        .unwrap();
    let excerpt = |catalog: &pere_core::mode::Catalog| {
        let summary = super::summary::project(
            &facts,
            &query,
            8,
            100,
            None,
            &crate::test_fixtures::excerpt_syntax(catalog),
            &permit,
        )
        .unwrap();
        summary
            .rows
            .into_iter()
            .find(|row| pere_text::strip_ansi(&row.text).contains("fn needle()"))
            .unwrap()
            .text
    };
    let (rust, plain) = (excerpt(&registered), excerpt(&builtin));
    let after_name = |row: &str| row.rsplit_once("lib.derived").unwrap().1.to_owned();
    let (rust, plain) = (after_name(&rust), after_name(&plain));
    // The same excerpt text, coloured by the registered Rust-derived mode's syntax.
    assert_eq!(pere_text::strip_ansi(&rust), pere_text::strip_ansi(&plain));
    assert_ne!(rust, plain);
}

#[test]
fn root_summary_does_not_duplicate_a_trailing_slash() {
    let tree = Tree::new();
    tree.file("child.txt");
    let mut facts = tree.facts();
    let start = facts.labels.len();
    facts.labels.push('/');
    facts.nodes[0].label = narrow_range(start..facts.labels.len());
    let summary = facts
        .summary("", 10, None, &WorkerPermit::for_test())
        .unwrap();
    let root = pere_text::strip_ansi(&summary.rows[0].text);
    assert!(root.ends_with(" /"), "{root}");
    assert!(!root.ends_with(" //"), "{root}");
}

#[test]
fn link_rows_show_the_name_an_arrow_and_the_target() {
    use crate::mode::directory_faces::{DIRECTORY_ENTRY_SYMLINK, DIRECTORY_ENTRY_SYMLINK_BROKEN};
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let summary = facts.summary("", 40, None, &permit).unwrap();
    let rows = plain_rows(&summary);
    let directory = crate::mode::listing_icon(Path::new(""), true).glyph;
    let markdown = crate::mode::listing_icon(Path::new("readme-link.md"), false).glyph;
    let broken = summary::LINK_BROKEN_GLYPH;
    let outside = tree.0.parent().unwrap().display().to_string();
    let long = long_target();
    let long = &long[long.len() - links::LINK_TARGET_BYTES..];
    for expected in [
        format!("├─ {broken} ctl -> a?b"),
        format!("├─ {broken} dangling -> missing-target"),
        format!("├─ {directory} doclink -> docs/"),
        // A target stored without its leading bytes starts with `…`.
        format!("├─ {broken} long -> …{long}"),
        format!("├─ {broken} loopa -> loopb"),
        format!("├─ {broken} loopb -> loopa"),
        format!("├─ {directory} outside -> {outside}/"),
        format!("├─ {broken} raw -> caf\u{fffd}"),
        format!("├─ {markdown} readme-link.md -> README.md"),
        // A target that already ends in `/` gets no second one.
        format!("{directory} uplink -> ../docs/"),
    ] {
        assert!(
            rows.iter().any(|row| row.ends_with(&expected)),
            "{expected:?} in {rows:#?}"
        );
    }
    // Links sort among the other entries by name and are never descended.
    let names: Vec<_> = rows
        .iter()
        .filter_map(|row| row.split(" -> ").next())
        .filter_map(|row| row.rsplit(' ').next())
        .collect();
    let doclink = names.iter().position(|name| *name == "doclink").unwrap();
    let docs = names.iter().position(|name| *name == "docs/").unwrap();
    assert!(doclink < docs, "{names:?}");
    assert!(!rows.iter().any(|row| row.contains("doclink/")));
    // The name and icon take the symlink face; a broken link's arrow and
    // target take the broken face.
    let row = |name: &str| {
        &summary
            .rows
            .iter()
            .find(|row| pere_text::strip_ansi(&row.text).contains(&format!(" {name} -> ")))
            .unwrap()
            .text
    };
    assert!(row("doclink").contains(&format!("{DIRECTORY_ENTRY_SYMLINK}{directory} doclink")));
    assert!(row("dangling").contains(&format!(
        " {DIRECTORY_ENTRY_SYMLINK_BROKEN}->\x1b[0m {DIRECTORY_ENTRY_SYMLINK_BROKEN}missing-target"
    )));
}

#[test]
fn a_root_that_is_a_link_reads_name_arrow_target() {
    let tree = Tree::new();
    tree.file("real/a.rs");
    symlink("real", tree.0.join("result")).unwrap();
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0.join("result"),
        Policy::default(),
        Limits::default(),
        &permit,
        highlight_excerpt,
    )
    .unwrap();
    let rows = plain_rows(&facts.summary("", 10, None, &permit).unwrap());
    let directory = crate::mode::listing_icon(Path::new(""), true).glyph;
    assert_eq!(rows[0], format!(" {directory} result -> real/"));
    let catalog = &crate::test_fixtures::CATALOG;
    assert_eq!(
        facts
            .root_link_text(catalog, usize::MAX, 0, &mut Vec::new())
            .map(|text| pere_text::strip_ansi(&text)),
        Some(" -> real/".to_owned())
    );
    assert_eq!(
        tree.facts()
            .root_link_text(catalog, usize::MAX, 0, &mut Vec::new()),
        None
    );
}

#[test]
fn a_matched_link_name_keeps_its_highlight_offsets() {
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let summary = facts.summary("doclink", 40, None, &permit).unwrap();
    let row = summary
        .rows
        .iter()
        .find(|row| row.kind == RowKind::Match)
        .unwrap();
    let plain = pere_text::strip_ansi(&row.text);
    assert!(plain.ends_with("doclink -> docs/"), "{plain:?}");
    let chars: Vec<char> = plain.chars().collect();
    let matched: String = row
        .highlights
        .iter()
        .flat_map(|&(start, end)| chars[start..end].iter())
        .collect();
    assert_eq!(matched, "doclink");
}

#[test]
fn a_link_row_selects_by_its_scanned_kind() {
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let projection = facts
        .prepare("", 40, None, Some(&crate::test_fixtures::CATALOG), &permit)
        .unwrap();
    let target = |name: &str| {
        projection
            .rows
            .iter()
            .find(|row| {
                row.entry
                    .is_some_and(|entry| facts.relative_label(entry) == name)
            })
            .unwrap()
            .target
            .clone()
    };
    assert_eq!(target("doclink"), Some((tree.0.join("doclink"), true)));
    assert_eq!(
        target("readme-link.md"),
        Some((tree.0.join("readme-link.md"), false))
    );
    assert_eq!(target("dangling"), Some((tree.0.join("dangling"), false)));
    // A link retargeted since the scan still selects as it was drawn.
    fs::remove_file(tree.0.join("dangling")).unwrap();
    symlink("docs", tree.0.join("dangling")).unwrap();
    let projection = facts
        .prepare("", 40, None, Some(&crate::test_fixtures::CATALOG), &permit)
        .unwrap();
    assert!(projection.rows.iter().any(|row| {
        row.entry
            .is_some_and(|entry| facts.relative_label(entry) == "dangling")
            && matches!(row.selects, crate::entry_source::RowSelects::Nothing)
    }));
}

#[test]
fn link_rows_share_one_segment_buffer() {
    let links = Tree::new();
    let files = Tree::new();
    let long = Tree::new();
    for index in 0..12 {
        files.file(&format!("entry-{index:02}.rs"));
        files.file(&format!("real/entry-{index:02}.rs"));
        links.file(&format!("real/entry-{index:02}.rs"));
        symlink(
            format!("real/entry-{index:02}.rs"),
            links.0.join(format!("entry-{index:02}.rs")),
        )
        .unwrap();
        // Nix-store-like targets, longer than the pre-pass presizes for.
        long.file(&format!("real/entry-{index:02}.rs"));
        symlink(
            format!("real/{}entry-{index:02}.rs", "x/../".repeat(30)),
            long.0.join(format!("entry-{index:02}.rs")),
        )
        .unwrap();
        fs::create_dir_all(long.0.join("real/x")).unwrap();
    }
    let permit = WorkerPermit::for_test();
    let count = |facts: &Facts| {
        facts.summary("", 40, None, &permit).unwrap();
        crate::alloc_count::count_allocations(|| facts.summary("", 40, None, &permit).unwrap()).1
    };
    // The first summary above warmed the link cache: no read repeats. The
    // drawn links' local copy costs its two buffers, presized from the
    // cache's mean target length. Segment cells share one growing side list.
    let (links, long, files) = (
        count(&links.facts()),
        count(&long.facts()),
        count(&files.facts()),
    );
    assert!(links <= files + 6, "links {links}, files {files}");
    // `real/x/` adds one row to the long tree.
    assert!(long <= links + 8, "long {long}, links {links}");
}

#[test]
fn link_segments_name_only_visible_target_components() {
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let summary = facts
        .summary("", 40, None, &WorkerPermit::for_test())
        .unwrap();
    assert!(
        summary
            .segments
            .windows(2)
            .all(|pair| (pair[0].row, pair[0].cells.start) < (pair[1].row, pair[1].cells.start))
    );
    for name in ["doclink", "raw", "ctl", "long", "outside", "nested/uplink"] {
        let entry = facts.entry_at(&tree.0.join(name)).unwrap();
        let targets: Vec<_> = summary
            .segments
            .iter()
            .filter(|target| summary.rows[target.row].entry == Some(entry))
            .collect();
        assert!(!targets.is_empty(), "{name}");
        for target in targets {
            let text = pere_text::strip_ansi(&summary.rows[target.row].text);
            assert!(target.cells.start >= visible_width(text.split(" -> ").next().unwrap()) + 4);
            assert!(target.cells.end <= visible_width(&text));
        }
    }
    assert!(
        Tree::new()
            .facts()
            .summary("", 10, None, &WorkerPermit::for_test())
            .unwrap()
            .segments
            .is_empty()
    );
}
