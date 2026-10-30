use super::*;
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
            assert!(
                crate::render::visible_width(&text) <= width,
                "{width}: {text}"
            );
            assert!(row
                .highlights
                .iter()
                .all(|&(a, b)| a < b && b <= text.chars().count()));
        }
        assert_eq!(
            view.selected.as_deref(),
            Some(Path::new("/src/界/very-long/target"))
        );
    }
}
