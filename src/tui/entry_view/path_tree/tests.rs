use super::*;
use crate::glyph_width::visible_width;
fn tree(paths: &[&str]) -> PathTree {
    PathTree::from_paths(paths.iter().map(PathBuf::from), &WorkerPermit::for_test()).unwrap()
}
fn paths(projection: &EntryProjection) -> Vec<&Path> {
    projection
        .rows
        .iter()
        .filter_map(|row| row.target.as_ref().map(|(path, _)| path.as_path()))
        .collect()
}
#[test]
fn shared_branches_keep_first_occurrence_order_and_common_focus() {
    let tree = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
    let view = tree
        .project("", None, false, (30, 54), None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(
        paths(&view),
        [
            "/src",
            "/src/b",
            "/src/b/one",
            "/src/b/three",
            "/src/a",
            "/src/a/two"
        ]
        .map(Path::new)
    );
    assert_eq!(view.selected.as_deref(), Some(Path::new("/src")));
    assert_eq!(view.matched, 3);
    let text: Vec<_> = view
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    assert_eq!(text[0], " /src/");
    assert_eq!(text[3], " │  └─ three/");
}
#[test]
fn typed_query_selects_first_displayed_match_under_nonmatching_parent() {
    let tree = tree(&["/src/first/rust", "/src/second/rust"]);
    let view = tree
        .project(
            "rust",
            None,
            false,
            (30, 54),
            None,
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert_eq!(view.selected.as_deref(), Some(Path::new("/src/first/rust")));
}
#[test]
fn typed_focus_uses_display_order_and_preserves_selected_match() {
    let tree = tree(&[
        "/src/first/rust/child",
        "/src/second/rust",
        "/src/first/rust",
    ]);
    let permit = WorkerPermit::for_test();
    for query in ["r", "ru", "rust", "first"] {
        let view = tree
            .project(query, None, false, (30, 54), None, &permit)
            .unwrap();
        assert_eq!(view.selected.as_deref(), Some(Path::new("/src/first/rust")));
    }
    let view = tree
        .project(
            "rust",
            None,
            false,
            (30, 54),
            Some(Path::new("/src/second/rust")),
            &permit,
        )
        .unwrap();
    assert_eq!(
        view.selected.as_deref(),
        Some(Path::new("/src/second/rust"))
    );
}
#[test]
fn scoped_queries_do_not_leak_siblings_and_keep_scope_context() {
    let tree = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
    let permit = WorkerPermit::for_test();
    let view = tree
        .project(
            "three",
            Some(Path::new("/src/b")),
            false,
            (30, 54),
            None,
            &permit,
        )
        .unwrap();
    assert_eq!(paths(&view), ["/src/b", "/src/b/three"].map(Path::new));
    assert_eq!(view.selected.as_deref(), Some(Path::new("/src/b/three")));
    let empty = tree
        .project(
            "two",
            Some(Path::new("/src/b")),
            false,
            (30, 54),
            None,
            &permit,
        )
        .unwrap();
    assert!(empty.rows.is_empty() && empty.selected.is_none());
}
#[test]
fn scoped_queries_keep_raw_path_branches_distinct() {
    let tree = tree(&["/src/./same/inside", "/src/same/outside"]);
    let permit = WorkerPermit::for_test();
    let view = tree
        .project(
            "outside",
            Some(Path::new("/src/./same")),
            false,
            (30, 54),
            None,
            &permit,
        )
        .unwrap();
    assert_eq!(view.matched, 0);
    assert!(view.rows.is_empty() && view.selected.is_none());
    let inside = tree
        .project(
            "",
            Some(Path::new("/src/./same")),
            false,
            (30, 54),
            None,
            &permit,
        )
        .unwrap();
    assert_eq!(inside.matched, 1);
    assert_eq!(
        paths(&inside),
        ["/src/./same", "/src/./same/inside"].map(Path::new)
    );
}
#[test]
fn projects_only_matches_project_roots_and_retains_context_without_targets() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("src/b/.git", b"gitdir: elsewhere"),
        ("src/a/.git/config", b""),
        ("src/plain/file", b""),
    ]);
    let root = fixture.path();
    let paths = [
        root.join("src/b/deep"),
        root.join("src/plain"),
        root.join("src/a/deep"),
    ];
    let permit = WorkerPermit::for_test();
    let tree = PathTree::from_paths(paths, &permit).unwrap();
    let view = tree
        .project("src", None, true, (30, 54), None, &permit)
        .unwrap();
    assert_eq!(
        self::paths(&view),
        [root.join("src/b"), root.join("src/a")]
            .iter()
            .map(PathBuf::as_path)
            .collect::<Vec<_>>()
    );
    assert_eq!(view.rows.len(), 3);
    assert!(view.rows[0].target.is_none());
    let empty = tree
        .project("deep", None, true, (30, 54), None, &permit)
        .unwrap();
    assert!(
        empty.rows.is_empty(),
        "project queries match roots rather than their children"
    );
    let base = tree
        .prepare_query("src", None, true, None, &permit)
        .unwrap();
    let narrowed = tree
        .prepare_query("src b", None, true, Some(base.candidates()), &permit)
        .unwrap();
    let full = tree
        .prepare_query("src b", None, true, None, &permit)
        .unwrap();
    assert_eq!(narrowed.candidates(), full.candidates());
    assert_eq!(narrowed.visits(), base.candidates().len());
    for width in [54, 100] {
        let a = tree
            .project_prepared(&narrowed, (30, width), None, &permit)
            .unwrap();
        let b = tree
            .project_prepared(&full, (30, width), None, &permit)
            .unwrap();
        assert_eq!(self::paths(&a), self::paths(&b));
        assert_eq!(a.selected, b.selected);
        assert_eq!(
            a.rows
                .iter()
                .map(|row| (&row.text, &row.highlights))
                .collect::<Vec<_>>(),
            b.rows
                .iter()
                .map(|row| (&row.text, &row.highlights))
                .collect::<Vec<_>>()
        );
    }
}
#[test]
fn prepared_selection_preserves_distinct_raw_path_spellings() {
    let facts = tree(&["/src/./same", "/src/same"]);
    let view = facts
        .project(
            "same",
            None,
            false,
            (30, 54),
            Some(Path::new("/src/same")),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    let prepared = super::super::Prepared::new(0, view);
    let row = &prepared.projection.rows[prepared.selectable[prepared.selected]];
    assert_eq!(
        row.target.as_ref().unwrap().0.as_os_str(),
        Path::new("/src/same").as_os_str()
    );
}

#[test]
fn prepared_path_tree_drawing_allocates_nothing() {
    use crate::tui::outline_tree::{OutlineTree, TreeDrawing, TreeSelection, TreeViewport};
    let facts = tree(&["/src/b/one", "/src/a/two", "/src/b/three"]);
    for width in [54, 100] {
        let projection = facts
            .project(
                "src",
                None,
                false,
                (30, width),
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let tree = OutlineTree::new(projection.rows.len());
        let mut canvas = crate::tui::canvas::Canvas::new(width, 30);
        let mut draw = || {
            tree.draw_with_selection(
                &projection,
                &mut canvas,
                TreeViewport {
                    body_start: 0,
                    height: 30,
                    width,
                },
                None,
                TreeDrawing {
                    focused: true,
                    active: true,
                    selection: TreeSelection::Marker,
                },
            )
        };
        draw();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                draw();
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn narrow_unicode_rows_preserve_destinations_and_visible_match_spans() {
    let tree = tree(&["/src/界/very-long/target", "/src/界/very-long/other"]);
    for width in [0, 1, 4, 12, 54] {
        let view = tree
            .project(
                "target",
                None,
                false,
                (30, width),
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        for row in &view.rows {
            let text = pere_text::strip_ansi(&row.text);
            assert!(visible_width(&text) <= width, "{width}: {text}");
            assert!(
                row.highlights
                    .iter()
                    .all(|&(a, b)| a < b && b <= text.chars().count())
            );
        }
        assert_eq!(
            view.selected.as_deref(),
            Some(Path::new("/src/界/very-long/target"))
        );
    }
}

#[test]
fn admission_bounds_nodes_depth_and_bytes_before_expansion() {
    let permit = WorkerPermit::for_test();
    let limits = TreeLimits {
        nodes: 4,
        depth: 4,
        bytes: 100_000,
    };
    let build = |paths: Vec<PathBuf>, limits| PathTree::build(paths, &permit, None, limits);
    assert!(build(vec!["/a/b/c".into()], limits).is_ok());
    assert!(build(vec!["/a/b/c/d".into()], limits).is_err());
    assert!(build(vec!["/a".into(), "/b".into(), "/c".into()], limits).is_ok());
    assert!(
        build(
            vec!["/a".into(), "/b".into(), "/c".into(), "/d".into()],
            limits
        )
        .is_err()
    );
    let depth = TreeLimits {
        nodes: 100,
        depth: 3,
        ..limits
    };
    assert!(build(vec!["/a/b".into()], depth).is_ok());
    assert!(build(vec!["/a/b/c".into()], depth).is_err());
    // Existing parents count toward depth as well as newly discovered ancestors.
    assert!(build(vec!["/a/b".into(), "/a/b/c".into()], depth).is_err());
    let bytes = TreeLimits {
        nodes: 100,
        depth: 100,
        bytes: 1_000,
    };
    assert!(build(vec!["/a".into()], bytes).is_ok());
    assert!(
        build(
            vec![PathBuf::from(format!("/{}", "a".repeat(1_000)))],
            bytes
        )
        .is_err()
    );
    let overflow = TreeLimits {
        bytes: usize::MAX,
        ..limits
    };
    assert!(build(vec!["/a".into()], overflow).is_ok());
}

#[test]
fn cancelled_tree_build_returns_no_tree() {
    use crate::worker::WorkerJob;
    use std::sync::mpsc;
    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let job = WorkerJob::spawn("tree cancellation test", move |permit| {
        let paths = std::iter::once_with(|| {
            started_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
            PathBuf::from("/a/b")
        });
        PathTree::from_paths(paths, permit).map(|_| ())
    });
    started_rx.recv().unwrap();
    job.cancel();
    resume_tx.send(()).unwrap();
    assert_eq!(job.wait_result().unwrap_err(), "cancelled");
}

#[test]
fn rejected_long_path_does_not_allocate_ancestor_copies() {
    let path = PathBuf::from(format!("/{}", "long/".repeat(2_000)));
    let limits = TreeLimits {
        nodes: NODE_LIMIT,
        depth: DEPTH_LIMIT,
        bytes: 512,
    };
    let permit = WorkerPermit::for_test();
    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        PathTree::build(std::iter::once(path), &permit, None, limits)
    });
    assert!(result.is_err());
    assert!(allocations <= 4, "rejection allocated {allocations} times");
}

/// Rows carry their node index, which `entry_at` finds by exact spelling;
/// a query shows its targets and their ancestors, and a listing's rows,
/// which index their own tree, carry none.
#[test]
fn rows_carry_node_indices_for_selection_marks() {
    let tree = tree(&["/src/b/one", "/src/a/two"]);
    let permit = WorkerPermit::for_test();
    let view = tree
        .project("", None, false, (30, 54), None, &permit)
        .unwrap();
    for row in &view.rows {
        let (path, _) = row.target.as_ref().unwrap();
        assert_eq!(row.entry, tree.entry_at(path), "{path:?}");
        assert!(row.entry.is_some());
    }
    assert_eq!(tree.entry_at(Path::new("/src/b/../a/two")), None);
    let prepared = tree
        .prepare_query("one", None, false, None, &permit)
        .unwrap();
    for (path, shown) in [
        ("/src/b/one", true),
        ("/src/b", true),
        ("/src/a/two", false),
    ] {
        let entry = tree.entry_at(Path::new(path)).unwrap();
        assert_eq!(prepared.shows(entry), shown, "{path}");
    }
    let listing = tree
        .prepare_listing(Path::new("/src/b"), "", false, &permit)
        .unwrap();
    let rows = tree
        .project_prepared(&listing, (30, 54), None, &permit)
        .unwrap();
    assert!(rows.rows.iter().all(|row| row.entry.is_none()));
}

#[test]
fn unscoped_forest_selects_first_target() {
    let permit = WorkerPermit::for_test();
    let home = crate::paths::home_dir().unwrap().into_owned();
    let cases = [
        [home.join("src/a"), home.join("docs/b")],
        [PathBuf::from("/home/other/x"), home.join("y/z/w")],
    ];
    let selections: Vec<_> = cases
        .iter()
        .map(|paths| {
            let tree = PathTree::from_paths_forest(paths.clone(), &permit).unwrap();
            let view = tree
                .project("", None, false, (30, 100), None, &permit)
                .unwrap();
            view.selected.clone()
        })
        .collect();
    assert_eq!(selections, cases.map(|paths| Some(paths[0].clone())));
    let stem = home.join("src");
    let tree = PathTree::from_paths_forest([stem.join("a"), stem.join("b")], &permit).unwrap();
    let view = tree
        .project("", None, false, (30, 100), None, &permit)
        .unwrap();
    assert!(paths(&view).contains(&stem.as_path()));
    assert_eq!(view.selected.as_deref(), Some(stem.as_path()));
}

#[test]
fn forest_roots_and_end_elision_keep_destinations() {
    let permit = WorkerPermit::for_test();
    let home = crate::paths::home_dir().unwrap().into_owned();
    let first = home.join("src/a-very-long-directory-name");
    let second = home.join("other/project");
    let sibling = home.join("src/another");
    let external = PathBuf::from("/cache/example");
    let tree = PathTree::from_paths_forest(
        [
            PathBuf::from("/"),
            first.clone(),
            second.clone(),
            sibling,
            external.clone(),
        ],
        &permit,
    )
    .unwrap();
    let prepared = tree.prepare_query("", None, false, None, &permit).unwrap();
    let wide = tree
        .project_prepared(&prepared, (100, 100), None, &permit)
        .unwrap();
    let roots: Vec<_> = wide
        .rows
        .iter()
        .filter(|row| row.level == 0)
        .filter_map(|row| row.target.as_ref().map(|target| target.0.clone()))
        .collect();
    assert_eq!(roots, [home.join("src"), second.clone(), external.clone()]);
    assert!(!paths(&wide).contains(&Path::new("/")));
    assert!(paths(&wide).contains(&first.as_path()));
    assert!(paths(&wide).contains(&external.as_path()));
    let (width, allocations) =
        crate::alloc_count::count_allocations(|| tree.forest_width(&permit).unwrap());
    let expected = wide
        .rows
        .iter()
        .map(|row| visible_width(&row.text))
        .max()
        .unwrap();
    assert_eq!(width, expected);
    assert!(allocations < 16, "{allocations}");
    let narrow = tree
        .project_prepared(&prepared, (100, 22), None, &permit)
        .unwrap();
    let long = narrow
        .rows
        .iter()
        .find(|row| row.target.as_ref().is_some_and(|t| t.0 == first))
        .unwrap();
    let text = pere_text::strip_ansi(&long.text);
    assert!(text.contains("a-very-long"));
    assert!(text.ends_with('…'));
    let scoped = tree
        .prepare_query("", Some(&home.join("src")), false, None, &permit)
        .unwrap();
    let view = tree
        .project_prepared(&scoped, (100, 100), None, &permit)
        .unwrap();
    assert!(!paths(&view).contains(&second.as_path()));
}

#[test]
fn ranked_home_scope_keeps_ranked_descendants() {
    let permit = WorkerPermit::for_test();
    let home = crate::paths::home_dir().unwrap().into_owned();
    let child = home.join("src/review-project");
    let tree = PathTree::from_paths_forest([home.clone(), child.clone()], &permit).unwrap();
    let query = tree
        .prepare_query("", Some(&home), false, None, &permit)
        .unwrap();
    let projection = tree
        .project_prepared(&query, (30, 100), None, &permit)
        .unwrap();
    assert_eq!(projection.matched, 2);
    assert!(paths(&projection).contains(&home.as_path()));
    assert!(paths(&projection).contains(&child.as_path()));
}

#[test]
fn forest_roots_preserve_project_identity_above_the_presentation_root() {
    let fixture = crate::test_fixtures::FixtureDir::existing();
    std::fs::create_dir(fixture.path().join(".git")).unwrap();
    let child = fixture.path().join("src/review-project");
    let tree = PathTree::build(
        [child.clone()],
        &WorkerPermit::for_test(),
        Some(Some(fixture.path().to_owned())),
        TreeLimits {
            nodes: NODE_LIMIT,
            depth: DEPTH_LIMIT,
            bytes: BYTE_LIMIT,
        },
    )
    .unwrap();
    let project = tree.entry_at(fixture.path()).unwrap();
    let descendant = tree.entry_at(&child).unwrap();
    assert_eq!(tree.nodes[descendant].project_ancestor, Some(project));
    let view = tree
        .project("", None, true, (30, 100), None, &WorkerPermit::for_test())
        .unwrap();
    assert_eq!(view.selected.as_deref(), Some(fixture.path()));
}

#[test]
fn filtered_full_path_root_keeps_its_basename() {
    let permit = WorkerPermit::for_test();
    let path = "/cache/tavis/peregrine/worktrees/long-project-name/crates/pere-render";
    let tree = PathTree::from_paths_forest(
        [PathBuf::from(path), PathBuf::from("/cache/other")],
        &permit,
    )
    .unwrap();
    let view = tree
        .project("pere-render", None, false, (20, 30), None, &permit)
        .unwrap();
    let row = view
        .rows
        .iter()
        .find(|row| {
            row.target
                .as_ref()
                .is_some_and(|target| target.0 == Path::new(path))
        })
        .unwrap();
    let text = pere_text::strip_ansi(&row.text);
    assert!(text.starts_with(" …"), "{text}");
    assert!(text.ends_with("pere-render/"), "{text}");
    assert!(visible_width(&text) <= 30);
}
