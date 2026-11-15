use super::*;

#[test]
fn sparse_projection_matches_dense_oracle() {
    let tree = super::super::tests::Tree::new();
    for path in [
        "a/needle-one.org",
        "a/deep/needle-two.rs",
        "a/deep/other.rs",
        "b/needle-three.md",
        "b/other.txt",
        "root-needle.txt",
    ] {
        tree.file(path);
    }
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let permit = WorkerPermit::for_test();
    for text in ["", "needle", "a", "!other", "needle | other", "missing"] {
        let query = facts
            .prepare_query(&DirectoryQuery::parse(text), ContentScope::Line, &permit)
            .unwrap();
        for budget in [1, 3, 12, 40] {
            for selected in [None, Some(tree.0.join("a/deep/needle-two.rs"))] {
                let selected = selected.as_deref();
                let sparse =
                    plan_with_topology(&facts, &query, budget, selected, false, &permit).unwrap();
                let dense =
                    plan_with_topology(&facts, &query, budget, selected, true, &permit).unwrap();
                for columns in [54, 100] {
                    let sparse = format(
                        &facts,
                        &query,
                        budget,
                        columns,
                        &sparse,
                        &crate::test_fixtures::CATALOG,
                        &permit,
                    )
                    .unwrap();
                    let dense = format(
                        &facts,
                        &query,
                        budget,
                        columns,
                        &dense,
                        &crate::test_fixtures::CATALOG,
                        &permit,
                    )
                    .unwrap();
                    assert_eq!(
                        (
                            sparse.matched,
                            sparse.selected,
                            sparse.partial,
                            sparse.overflow
                        ),
                        (dense.matched, dense.selected, dense.partial, dense.overflow),
                        "{text:?}"
                    );
                    let rows = |summary: &Summary| {
                        summary
                            .rows
                            .iter()
                            .map(|row| {
                                (
                                    row.entry,
                                    row.depth,
                                    row.kind,
                                    pere_text::strip_ansi(&row.text),
                                    row.highlights.clone(),
                                )
                            })
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(
                        rows(&sparse),
                        rows(&dense),
                        "{text:?}, budget {budget}, width {columns}"
                    );
                }
            }
        }
    }
}

#[test]
fn selection_skips_duplicate_unretained_identity() {
    let (tree, facts, directory, file) = super::super::tests::duplicate_name_fixture();
    let mut retained = vec![false; facts.len()];
    retained[file] = true;
    assert!(!retained[directory]);
    assert_eq!(
        selected_entry(
            &Tree {
                facts: &facts,
                indices: None
            },
            &tree.0.join("same.rs"),
            |entry| retained[entry],
            &WorkerPermit::for_test()
        )
        .unwrap(),
        Some(file)
    );
}

#[test]
fn selection_tries_duplicate_directory_branches() {
    let tree = super::super::tests::Tree::new();
    tree.file("a-dir/other.txt");
    tree.file("b-dir/target.txt");
    let permit = WorkerPermit::for_test();
    let mut facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    let directories: Vec<_> = facts.nodes[0].children().collect();
    let first = directories[0];
    let second = directories[1];
    facts.nodes[second].name = facts.nodes[first].name.clone();
    facts.nodes[second].label = facts.nodes[first].label.clone();
    let target = facts.nodes[second].children().next().unwrap();
    let retained = vec![true; facts.len()];
    assert_eq!(
        selected_entry(
            &Tree {
                facts: &facts,
                indices: None
            },
            &tree.0.join("a-dir/target.txt"),
            |entry| retained[entry],
            &permit
        )
        .unwrap(),
        Some(target)
    );
    // A sparse topology omits the first, identically named branch but keeps
    // the same raw-path descent and the surviving branch's identity.
    let indices = [0, second as u32, target as u32];
    assert_eq!(
        selected_entry(
            &Tree {
                facts: &facts,
                indices: Some(&indices),
            },
            &tree.0.join("a-dir/target.txt"),
            |entry| retained[entry],
            &permit,
        )
        .unwrap(),
        Some(target)
    );

    // Both branches now resolve the same path, but the second branch's leaf
    // precedes the first branch's leaf in node order, as staged discovery can.
    let earlier = facts.nodes[first].children().next().unwrap();
    facts.nodes[earlier].name = facts.nodes[target].name.clone();
    facts.nodes[earlier].label = facts.nodes[target].label.clone();
    facts.nodes[first].set_children(target..target + 1);
    facts.nodes[second].set_children(earlier..earlier + 1);
    facts.nodes[earlier].parent = second as u32;
    facts.nodes[target].parent = first as u32;
    assert_eq!(
        selected_entry(
            &Tree {
                facts: &facts,
                indices: None
            },
            &tree.0.join("a-dir/target.txt"),
            |entry| retained[entry],
            &permit
        )
        .unwrap(),
        Some(earlier.min(target))
    );
    let mut indices = [
        0,
        first as u32,
        second as u32,
        earlier as u32,
        target as u32,
    ];
    indices.sort_unstable();
    assert_eq!(
        selected_entry(
            &Tree {
                facts: &facts,
                indices: Some(&indices),
            },
            &tree.0.join("a-dir/target.txt"),
            |entry| retained[entry],
            &permit,
        )
        .unwrap(),
        Some(earlier.min(target))
    );
}

#[test]
fn selection_lookup_descends_without_allocating_for_other_entries() {
    for count in [200, 400] {
        let tree = super::super::tests::Tree::new();
        for index in 0..count {
            tree.file(&format!("a-unrelated/item-{index:03}.txt"));
        }
        tree.file("z-target/selected.txt");
        let permit = WorkerPermit::for_test();
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &permit,
        )
        .unwrap();
        let path = tree.0.join("z-target/selected.txt");
        let mut retained = vec![true; facts.len()];
        super::super::PATH_LOOKUP_VISITS.with(|visits| visits.set(0));
        let (selected, allocations) = crate::alloc_count::count_allocations(|| {
            selected_entry(
                &Tree {
                    facts: &facts,
                    indices: None,
                },
                &path,
                |entry| retained[entry],
                &permit,
            )
            .unwrap()
        });
        let visits = super::super::PATH_LOOKUP_VISITS.with(|visits| visits.get());
        assert!(visits <= 3, "lookup inspected {visits} entries");
        let entry = selected.unwrap();
        assert_eq!(facts.path(entry), path);
        assert_eq!(allocations, 0);
        retained[entry] = false;
        assert_eq!(
            selected_entry(
                &Tree {
                    facts: &facts,
                    indices: None
                },
                &path,
                |entry| retained[entry],
                &permit
            )
            .unwrap(),
            None
        );
        assert_eq!(
            selected_entry(
                &Tree {
                    facts: &facts,
                    indices: None
                },
                &tree.0,
                |entry| retained[entry],
                &permit
            )
            .unwrap(),
            Some(0)
        );
        assert_eq!(
            selected_entry(
                &Tree {
                    facts: &facts,
                    indices: None
                },
                &tree.0.join("missing"),
                |entry| retained[entry],
                &permit
            )
            .unwrap(),
            None
        );
        assert_eq!(
            selected_entry(
                &Tree {
                    facts: &facts,
                    indices: None
                },
                &tree.0.join("../outside"),
                |entry| retained[entry],
                &permit
            )
            .unwrap(),
            None
        );
    }
}
