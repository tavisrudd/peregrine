use super::*;
use crate::alloc_count::count_allocations;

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
    let facts = tree.facts();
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
                        &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
                        &permit,
                    )
                    .unwrap();
                    let dense = format(
                        &facts,
                        &query,
                        budget,
                        columns,
                        &dense,
                        &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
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
    let mut facts = tree.facts_with(&permit);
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
        let facts = tree.facts_with(&permit);
        let path = tree.0.join("z-target/selected.txt");
        let mut retained = vec![true; facts.len()];
        super::super::PATH_LOOKUP_VISITS.with(|visits| visits.set(0));
        let (selected, allocations) = count_allocations(|| {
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

/// The plain ` -> target` a link gets in `room` cells.
fn link_text(target: &str, resolved: LinkTarget, room: usize, bare: bool) -> String {
    let mut text = String::new();
    let link = super::super::links::LinkView {
        text: target,
        resolved,
        cut: false,
    };
    write_link_target(
        &mut text,
        link,
        room,
        bare,
        &crate::test_fixtures::CATALOG,
        None,
        (&mut Vec::new(), 0, 0),
    );
    pere_text::strip_ansi(&text)
}

#[test]
fn a_narrow_target_keeps_its_rightmost_cells_from_a_component_boundary() {
    let bat = "/nix/store/8k2v3p0jwlcdk1xq0kmz7c3b4h0p4ffr-bat-0.24.0/bin/bat";
    let hello = "/nix/store/8k2v3p0jwlcdk1xq0kmz7c3b4h0p4ffr-hello-2.12";
    let vendor = "../../shared/configuration/vendor/base.toml";
    // Unbounded and wide rows show the whole target.
    assert_eq!(
        link_text(bat, LinkTarget::File, usize::MAX, false),
        format!(" -> {bat}")
    );
    assert_eq!(
        link_text(hello, LinkTarget::Directory, 4 + hello.len() + 1, false),
        format!(" -> {hello}/")
    );
    // One cell short cuts from the left. The Nix hash drops first; a `-`
    // within a few cells moves the cut past it, a `/` to it.
    assert_eq!(
        link_text(bat, LinkTarget::File, 4 + 20, false),
        " -> …bat-0.24.0/bin/bat"
    );
    assert_eq!(
        link_text(hello, LinkTarget::Directory, 4 + 13, false),
        " -> …hello-2.12/"
    );
    assert_eq!(
        link_text(vendor, LinkTarget::File, 4 + 18, false),
        " -> …/vendor/base.toml"
    );
    // Too few cells for a useful tail: the row still says "link".
    for room in [5, 4 + LINK_TARGET_MIN_CELLS - 1] {
        assert_eq!(link_text(bat, LinkTarget::File, room, false), " -> …");
    }
    // No room for the arrow: the colour-free `@` mark.
    for room in [0, 4] {
        assert_eq!(link_text(bat, LinkTarget::File, room, false), "@");
    }
    // A row with a content excerpt shows the bare arrow at most.
    assert_eq!(
        link_text("a.rs", LinkTarget::File, usize::MAX, true),
        " -> …"
    );
    // Every cut fits its room.
    for room in 0..80 {
        for (target, resolved) in [(bat, LinkTarget::File), (hello, LinkTarget::Directory)] {
            let text = link_text(target, resolved, room, false);
            assert!(
                crate::glyph_width::visible_width(&text) <= room.max(1),
                "{room}: {text:?}"
            );
        }
    }
}

#[test]
fn a_cut_through_a_wide_character_drops_it_and_faces_follow_the_cut() {
    let target = "共有/設定ファイル";
    for room in 4 + LINK_TARGET_MIN_CELLS..4 + 20 {
        let text = link_text(target, LinkTarget::Directory, room, false);
        assert!(
            crate::glyph_width::visible_width(&text) <= room,
            "{room}: {text:?}"
        );
        assert!(text.ends_with("ル/"), "{text:?}");
    }
    // A cut inside the last component leaves no leading part to style.
    let mut styled = String::new();
    write_link_target(
        &mut styled,
        super::super::links::LinkView {
            text: "parent/a-very-long-last-component",
            resolved: LinkTarget::Other,
            cut: false,
        },
        4 + 12,
        false,
        &crate::test_fixtures::CATALOG,
        None,
        (&mut Vec::new(), 0, 0),
    );
    assert!(
        !styled.contains(DIRECTORY_ENTRY_SYMLINK_TARGET.ansi),
        "{styled:?}"
    );
    assert_eq!(pere_text::strip_ansi(&styled), " -> …component");
}

#[test]
fn a_phone_width_link_row_at_depth_two_fits_the_row() {
    let tree = super::super::tests::Tree::new();
    tree.file("deep/er/keep.rs");
    std::os::unix::fs::symlink(
        "/nix/store/8k2v3p0jwlcdk1xq0kmz7c3b4h0p4ffr-bat-0.24.0/bin/bat",
        tree.0.join("deep/er/bat"),
    )
    .unwrap();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = facts
        .prepare_query(&DirectoryQuery::parse(""), ContentScope::Line, &permit)
        .unwrap();
    for columns in [30, 40, 54] {
        let summary = facts.project(&query, 20, columns, None, &permit).unwrap();
        let row = summary
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .find(|row| row.contains(" bat"))
            .unwrap();
        assert!(
            crate::glyph_width::visible_width(&row) <= columns,
            "{columns}: {row:?}"
        );
        assert!(
            row.contains(" bat -> …") || row.ends_with(" bat@"),
            "{row:?}"
        );
    }
}

#[test]
fn an_elided_link_name_keeps_its_at_cue() {
    let tree = super::super::tests::Tree::new();
    tree.file("README.md");
    for directory in ["docs", "notes"] {
        tree.file(&format!("{directory}/other.md"));
        std::os::unix::fs::symlink(
            "../README.md",
            tree.0
                .join(format!("{directory}/a-very-long-link-name-for-narrow.md")),
        )
        .unwrap();
    }
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let query = facts
        .prepare_query(&DirectoryQuery::parse("very"), ContentScope::Line, &permit)
        .unwrap();
    let mut elided = 0;
    for columns in 30..60 {
        for row in facts
            .project(&query, 3, columns, None, &permit)
            .unwrap()
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .filter(|row| row.contains("narrow") && row.contains('…'))
        {
            // Every elided link row still says it is a link.
            elided += 1;
            assert!(
                row.ends_with("narrow.md@") || row.contains(" -> "),
                "{columns}: {row:?}"
            );
            assert!(
                crate::glyph_width::visible_width(&row) <= columns,
                "{columns}: {row:?}"
            );
        }
    }
    assert!(elided > 0);
}

#[test]
fn a_denied_target_is_plain_and_a_stored_cut_starts_with_an_ellipsis() {
    let mut text = String::new();
    write_link_target(
        &mut text,
        super::super::links::LinkView {
            text: "locked/inner",
            resolved: LinkTarget::Denied,
            cut: false,
        },
        usize::MAX,
        false,
        &crate::test_fixtures::CATALOG,
        None,
        (&mut Vec::new(), 0, 0),
    );
    assert!(
        !text.contains(DIRECTORY_ENTRY_SYMLINK_TARGET.ansi),
        "{text:?}"
    );
    assert_eq!(pere_text::strip_ansi(&text), " -> locked/inner");
    let cut = |room| {
        let mut text = String::new();
        write_link_target(
            &mut text,
            super::super::links::LinkView {
                text: "tail/of/a/long/target",
                resolved: LinkTarget::Directory,
                cut: true,
            },
            room,
            false,
            &crate::test_fixtures::CATALOG,
            None,
            (&mut Vec::new(), 0, 0),
        );
        pere_text::strip_ansi(&text)
    };
    assert_eq!(cut(usize::MAX), " -> …tail/of/a/long/target/");
    // The `…` takes a cell of its own when the whole stored text shows.
    assert_eq!(cut(4 + 23), " -> …tail/of/a/long/target/");
    assert_eq!(cut(4 + 22), " -> …/of/a/long/target/");
}

#[test]
fn target_segment_cells_survive_cuts_without_admitting_the_ellipsis() {
    for (target, cut, room, plain, expected) in [
        (
            "../dotfiles/docs",
            false,
            usize::MAX,
            " -> ../dotfiles/docs/",
            vec![(4..7, 2), (7..16, 1), (16..21, 0)],
        ),
        (
            "/docs",
            false,
            usize::MAX,
            " -> /docs/",
            vec![(4..5, 1), (5..10, 0)],
        ),
        (
            "tail/docs",
            true,
            usize::MAX,
            " -> …tail/docs/",
            vec![(5..10, 1), (10..15, 0)],
        ),
        (
            "configuration/docs",
            false,
            18,
            " -> …uration/docs/",
            vec![(5..13, 1), (13..18, 0)],
        ),
        (
            "/dotfiles/docs",
            false,
            14,
            " -> …/docs/",
            vec![(5..6, 1), (6..11, 0)],
        ),
    ] {
        let mut text = String::with_capacity(256);
        let mut cells = Vec::with_capacity(8);
        let link = super::super::links::LinkView {
            text: target,
            resolved: LinkTarget::Directory,
            cut,
        };
        write_link_target(
            &mut text,
            link,
            room,
            false,
            &crate::test_fixtures::CATALOG,
            None,
            (&mut cells, 0, 0),
        );
        assert_eq!(pere_text::strip_ansi(&text), plain, "{target}");
        assert_eq!(
            cells
                .iter()
                .map(|segment| (segment.cells.clone(), segment.from_end))
                .collect::<Vec<_>>(),
            expected,
            "{target}"
        );
        let (_, allocations) = count_allocations(|| {
            text.clear();
            cells.clear();
            write_link_target(
                &mut text,
                link,
                room,
                false,
                &crate::test_fixtures::CATALOG,
                None,
                (&mut cells, 0, 0),
            );
        });
        assert_eq!(allocations, 0);
    }
}
