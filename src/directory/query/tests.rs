use super::*;
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

fn flat_facts(entries: usize) -> Facts {
    use super::super::{Children, Node, Policy};
    let mut facts = Facts::seed(Path::new("/flat-query-fixture"), Policy::default());
    for index in 0..entries {
        let name = format!("entry-{index:04}.rs");
        let raw_start = facts.names.len();
        let label_start = facts.labels.len();
        facts.names.extend_from_slice(name.as_bytes());
        facts.labels.push_str(&name);
        facts.nodes.push(Node::new(
            Some(0),
            raw_start..facts.names.len(),
            label_start..facts.labels.len(),
            EntryKind::File,
            Children::Complete,
            1,
        ));
    }
    let children = 1..facts.nodes.len();
    facts.nodes[0].set_children(children);
    facts.nodes[0].state = Children::Complete;
    facts.discovery_complete = true;
    facts
}

/// The nodes that carry at least one path highlight span.
fn painted(prepared: &QueryFacts, facts: &Facts) -> usize {
    (0..facts.len())
        .filter(|node| !prepared.highlights(*node).is_empty())
        .count()
}

#[test]
fn empty_file_query_has_constant_cold_allocation_count() {
    let permit = WorkerPermit::for_test();
    for entries in [1, 2400] {
        let facts = flat_facts(entries);
        for text in ["", " \t ", "#"] {
            let query = DirectoryQuery::parse(text);
            let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                facts
                    .prepare_query_view(&query, ContentScope::Line, false, &permit)
                    .unwrap()
            });
            assert!(allocations <= 2,
                "empty predicates allocate only the two fact arrays, not per-entry labels or spans: {entries} entries allocated {allocations}");
            assert_eq!(
                prepared.matches.iter().filter(|matched| **matched).count(),
                entries
            );
            assert!(prepared.spans.is_empty() && prepared.offsets.is_empty());
        }
    }
}

/// `files` matching files below a matching directory and two plain ones.
fn nested_tree(files: usize) -> (super::super::tests::Tree, Facts) {
    let tree = super::super::tests::Tree::new();
    for index in 0..files {
        tree.file(&format!("entry-dir/plain/inner/entry-{index:04}.rs"));
    }
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    (tree, facts)
}

/// Warm path queries allocate the same whatever the number of matches,
/// flat or nested: their retained facts are a fixed set of arrays, and
/// the worker's scratch keeps its capacity between keystrokes. Each
/// fixture runs at one entry, N and 2N matching entries.
#[test]
fn nonempty_path_queries_allocate_only_retained_match_output_per_entry() {
    let permit = WorkerPermit::for_test();
    let flat = |entries| (None, flat_facts(entries));
    let nested = |files| {
        let (tree, facts) = nested_tree(files);
        (Some(tree), facts)
    };
    type Fixture<'a> = &'a dyn Fn(usize) -> (Option<super::super::tests::Tree>, Facts);
    for (fixture, sizes, nested_paint) in [
        (&flat as Fixture, [1, 1200, 2400], 0),
        (&nested as Fixture, [1, 300, 600], 1),
    ] {
        for (text, matches, paints) in [
            ("never-present", false, false),
            ("!absent", true, false),
            ("entry", true, true),
        ] {
            let query = DirectoryQuery::parse(text);
            let measure = |entries| {
                let (_tree, facts) = fixture(entries);
                let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                    facts
                        .prepare_query_view(&query, ContentScope::Line, false, &permit)
                        .unwrap()
                });
                let matched = prepared.matches.iter().filter(|matched| **matched).count();
                if matches && nested_paint == 0 {
                    assert_eq!(matched, entries);
                } else if !matches {
                    assert_eq!(matched, 0);
                }
                assert_eq!(
                    painted(&prepared, &facts),
                    if paints { entries + nested_paint } else { 0 },
                    "{text}"
                );
                allocations
            };
            // Warm the thread's matcher state and scratch at the largest size.
            measure(sizes[2]);
            let counts = sizes.map(measure);
            assert!(
                counts.iter().all(|count| *count == counts[0]),
                "{text}: allocations at {sizes:?} entries are {counts:?}, not constant"
            );
        }
    }
}

#[test]
fn worker_scratch_is_bounded_after_a_large_query_and_reused_on_ordinary_trees() {
    let permit = WorkerPermit::for_test();
    let query = DirectoryQuery::parse("entry");
    let run = |facts: &Facts| {
        crate::alloc_count::count_allocations(|| {
            facts
                .prepare_query_view(&query, ContentScope::Line, false, &permit)
                .unwrap()
        })
    };
    let retained = || {
        SCRATCH.with(|cell| {
            let scratch = cell.borrow();
            [
                scratch.text.capacity(),
                scratch.chain.capacity(),
                scratch.ranges.capacity(),
                scratch.label_chars.capacity(),
                scratch.triples.capacity(),
                scratch.previous.capacity(),
                scratch.current.capacity(),
                scratch.placed.capacity(),
            ]
        })
    };
    let large = flat_facts(3 * SCRATCH_RETAINED / 2);
    let (prepared, _) = run(&large);
    assert_eq!(painted(&prepared, &large), large.len() - 1);
    let capacities = retained();
    assert!(
        capacities
            .iter()
            .all(|&capacity| capacity <= SCRATCH_RETAINED),
        "scratch kept {capacities:?} after a query over {} entries",
        large.len()
    );
    // An ordinary tree's broad keystrokes keep reusing the same scratch.
    let ordinary = flat_facts(10_000);
    run(&ordinary);
    let (first, before) = run(&ordinary);
    let (_, after) = run(&ordinary);
    assert_eq!(painted(&first, &ordinary), 10_000);
    assert_eq!(before, after);
    assert!(
        retained()[4] >= 10_000,
        "the ordinary tree's spans stay in retained capacity"
    );
    let (_, flat) = run(&flat_facts(5_000));
    assert_eq!(
        flat, after,
        "allocations do not follow the number of matches"
    );
}

#[test]
fn ancestor_spans_are_kept_once_however_many_descendants_match() {
    let permit = WorkerPermit::for_test();
    let (_tree, facts) = nested_tree(300);
    let prepared = facts
        .prepare_query_view(
            &DirectoryQuery::parse("entry"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    let directory = (1..facts.len())
        .find(|entry| facts.label(*entry) == "entry-dir")
        .unwrap();
    assert_eq!(prepared.highlights(directory), [(0, 5)]);
    let leaf = (1..facts.len())
        .find(|entry| facts.label(*entry) == "entry-0000.rs")
        .unwrap();
    assert_eq!(
        prepared.relative_highlights(&facts, leaf),
        [(0, 5), (22, 27)]
    );
    assert_eq!(painted(&prepared, &facts), 301);
    assert_eq!(prepared.spans.len(), 301, "one span per painted node");
}

/// The highlights as the per-node vectors before the compressed rows held
/// them: every matching entry's ranges distributed over its ancestry,
/// then sorted and deduplicated per node.
fn reference_highlights(facts: &Facts, query: &DirectoryQuery) -> Vec<Vec<(u32, u32)>> {
    let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
    let mut highlights = vec![Vec::new(); facts.len()];
    if query.files.groups.is_empty() {
        return highlights;
    }
    let (mut text, mut chain, mut ranges) = (String::new(), Vec::new(), Vec::new());
    for entry in 1..facts.len() {
        facts.write_relative_label(entry, &mut text, &mut chain);
        if facts.is_dir(entry) {
            text.push('/');
        }
        if !matcher.matches(&text) {
            continue;
        }
        matcher.ranges_into(&text, 0, &mut ranges);
        let mut offset = 0;
        for &node in &chain {
            let end = offset + facts.label(node).chars().count();
            for &(start, stop) in &ranges {
                if start < end && stop > offset {
                    highlights[node].push((
                        (start.max(offset) - offset) as u32,
                        (stop.min(end) - offset) as u32,
                    ));
                }
            }
            offset = end + 1;
        }
    }
    for spans in &mut highlights {
        spans.sort_unstable();
        spans.dedup();
    }
    highlights
}

#[test]
fn compressed_rows_match_per_node_reference_highlights() {
    let tree = super::super::tests::Tree::new();
    for path in [
        "src/tui/entry.rs",
        "src/tui/entry_view.rs",
        "src/tui/tui.rs",
        "src/directory/query.rs",
        "src/directory/summary.rs",
        "srcs/rs/rs.rs",
        "α_dir/βeta/界.rs",
        "α_dir/βeta/é\n.rs",
        "docs/tui/notes.org",
        "docs/tui/deeper/tui-tui.org",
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
    for text in [
        "",
        "s",
        "rs",
        "tui",
        "tui entry",
        "r s",
        "!query",
        "'src/tui",
        "β",
        "é",
        "u",
        "#",
        "rs #",
    ] {
        let query = DirectoryQuery::parse(text);
        let prepared = facts
            .prepare_query_view(&query, ContentScope::Line, false, &permit)
            .unwrap();
        let reference = reference_highlights(&facts, &query);
        for (node, expected) in reference.iter().enumerate() {
            assert_eq!(prepared.highlights(node), expected, "{text:?} node {node}");
        }
        assert_eq!(
            prepared.spans.len(),
            reference.iter().map(Vec::len).sum::<usize>(),
            "{text:?}: rows hold no spare spans"
        );
        for entry in 1..facts.len() {
            let mut expected = Vec::new();
            let mut offset = 0;
            let mut chain = Vec::new();
            facts.write_relative_label(entry, &mut String::new(), &mut chain);
            for &node in &chain {
                expected.extend(
                    reference[node]
                        .iter()
                        .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
                );
                offset += facts.label(node).chars().count() + 1;
            }
            assert_eq!(
                prepared.relative_highlights(&facts, entry),
                expected,
                "{text:?} entry {entry}"
            );
        }
    }
}

#[test]
fn sibling_prefix_construction_tracks_parent_and_excludes_directory_slashes() {
    for depth in [1, 4] {
        for siblings in [32, 64] {
            let tree = super::super::tests::Tree::new();
            let parent = (0..depth)
                .map(|i| format!("α{i}"))
                .collect::<Vec<_>>()
                .join("/");
            for index in 0..siblings {
                tree.file(&format!("{parent}/item-{index:03}.rs"));
            }
            tree.file("other/é\n.rs");
            let facts = Facts::scan(
                &tree.0,
                super::super::Policy::default(),
                super::super::Limits::default(),
                &WorkerPermit::for_test(),
            )
            .unwrap();
            let query = DirectoryQuery::parse("α");
            let permit = WorkerPermit::for_test();
            let before = super::super::LABEL_ANCESTRY_VISITS.with(std::cell::Cell::get);
            let prepared = facts
                .prepare_query_view(&query, ContentScope::Line, false, &permit)
                .unwrap();
            let visits = super::super::LABEL_ANCESTRY_VISITS.with(std::cell::Cell::get) - before;
            // Only the first child of each parent should walk its ancestry.
            // The extra two visits are for the leaf in the other branch.
            assert_eq!(
                visits,
                2 + (depth + 1) * (depth + 2) / 2,
                "{siblings} siblings at depth {depth}"
            );

            // Reference construction runs outside the measured query scope.
            let reference = reference_highlights(&facts, &query);
            for (entry, expected) in reference.iter().enumerate() {
                assert_eq!(prepared.highlights(entry), expected, "entry {entry}");
            }
            let (mut text, mut chain, mut prefix) = (String::new(), Vec::new(), None);
            for entry in 1..facts.len() {
                Scratch::write_query_label(&facts, entry, &mut text, &mut chain, &mut prefix);
                let (mut expected, mut expected_chain) = (String::new(), Vec::new());
                facts.write_relative_label(entry, &mut expected, &mut expected_chain);
                assert_eq!((&text, &chain), (&expected, &expected_chain));
                if facts.is_dir(entry) {
                    text.push('/');
                }
            }
        }
    }
}

#[test]
fn skipped_content_entries_do_not_reuse_another_parents_prefix() {
    let tree = super::super::tests::Tree::new();
    for path in ["first/a", "first/b", "first/c", "second/a", "second/b"] {
        tree.file(path);
    }
    for path in ["first/a", "first/c", "second/b"] {
        std::fs::write(tree.0.join(path), "needle\n").unwrap();
    }
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    let query = DirectoryQuery::parse("s # needle");
    let prepared = facts
        .prepare_query_view(&query, ContentScope::Line, false, &permit)
        .unwrap();
    for path in ["first/a", "first/b", "first/c", "second/a", "second/b"] {
        let entry = (1..facts.len())
            .find(|&entry| facts.path(entry) == tree.0.join(path))
            .unwrap();
        assert_eq!(
            prepared.matches[entry],
            ["first/a", "first/c", "second/b"].contains(&path)
        );
    }
    assert_eq!(
        (0..facts.len())
            .map(|entry| prepared.highlights(entry).to_vec())
            .collect::<Vec<_>>(),
        reference_highlights(&facts, &query)
    );
    let narrowed = facts
        .prepare_query_view(
            &DirectoryQuery::parse("second # needle"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    let second = (1..facts.len())
        .find(|&entry| facts.path(entry) == tree.0.join("second/b"))
        .unwrap();
    assert!(narrowed.matches[second]);
    assert_eq!(narrowed.relative_highlights(&facts, second), [(0, 6)]);
}

#[test]
fn reused_label_ancestry_preserves_nested_unicode_and_sanitized_highlights() {
    let tree = super::super::tests::Tree::new();
    tree.file("α_dir/βeta/界.rs");
    tree.file("α_dir/βeta/é\n.rs");
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    let entry = |name: &str| {
        (1..facts.len())
            .find(|entry| facts.path(*entry) == tree.0.join(name))
            .unwrap()
    };
    let leaf = entry("α_dir/βeta/界.rs");
    let mut text = "obsolete contents".to_owned();
    let mut chain = vec![usize::MAX];
    facts.write_relative_label(leaf, &mut text, &mut chain);
    assert_eq!(text, "α_dir/βeta/界.rs");
    assert_eq!(text, facts.relative_label(leaf));
    assert_eq!(
        chain
            .iter()
            .map(|entry| facts.label(*entry))
            .collect::<Vec<_>>(),
        ["α_dir", "βeta", "界.rs"]
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            facts.write_relative_label(leaf, &mut text, &mut chain);
        }
    });
    assert_eq!(allocations, 0, "warm label and ancestry storage are reused");
    facts.write_relative_label(0, &mut text, &mut chain);
    assert!(text.is_empty() && chain.is_empty());

    for (query, leaf, expected) in [
        ("界", leaf, vec![(11, 12)]),
        ("'α_dir/β", leaf, vec![(0, 5), (6, 7)]),
        ("é", entry("α_dir/βeta/é\n.rs"), vec![(11, 12)]),
    ] {
        let prepared = facts
            .prepare_query_view(
                &DirectoryQuery::parse(query),
                ContentScope::Line,
                false,
                &permit,
            )
            .unwrap();
        assert!(prepared.matches[leaf]);
        assert_eq!(prepared.relative_highlights(&facts, leaf), expected);
        assert!(!facts.relative_label(leaf).contains('\n'));
    }
}

#[test]
fn empty_and_whitespace_file_queries_preserve_content_eligibility_and_ranges() {
    let tree = super::super::tests::Tree::new();
    tree.file("alpha.rs");
    tree.file("nested/beta.rs");
    std::fs::write(tree.0.join("alpha.rs"), "needle needle\n").unwrap();
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    for suffix in ["", "#", "# needle"] {
        let occurrences = suffix == "# needle";
        let plain = facts
            .prepare_query_view(
                &DirectoryQuery::parse(suffix),
                ContentScope::Line,
                occurrences,
                &permit,
            )
            .unwrap();
        let spaced = facts
            .prepare_query_view(
                &DirectoryQuery::parse(&format!(" \t {suffix}")),
                ContentScope::Line,
                occurrences,
                &permit,
            )
            .unwrap();
        assert_eq!(plain.matches, spaced.matches);
        assert_eq!(plain.root_selectable, suffix.is_empty());
        assert_eq!(plain.root_selectable, spaced.root_selectable);
        assert_eq!(plain.content_ranges, spaced.content_ranges);
        assert_eq!(plain.pending_content, spaced.pending_content);
        assert!(plain.spans.is_empty() && plain.offsets.is_empty());
        assert!(spaced.spans.is_empty() && spaced.offsets.is_empty());
        let records = |query: &QueryFacts| {
            query
                .content
                .iter()
                .map(|hit| {
                    (
                        hit.path.clone(),
                        hit.byte,
                        hit.line,
                        hit.extract.clone(),
                        hit.extract_highlights.clone(),
                        hit.file_level,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(records(&plain), records(&spaced));
        if occurrences {
            assert_eq!(plain.matches.iter().filter(|matched| **matched).count(), 1);
            assert_eq!(
                plain.content.len(),
                1,
                "same-line matches retain one excerpt"
            );
            assert_eq!(plain.content[0].extract_highlights, [(0, 6), (7, 13)]);
            assert!(plain
                .content
                .iter()
                .all(|hit| !hit.extract_highlights.is_empty()));
        } else {
            assert_eq!(
                plain.matches.iter().filter(|matched| **matched).count(),
                facts.len() - 1
            );
        }
    }
}

#[test]
fn content_hits_keep_nested_identity_and_byte_order() {
    let tree = super::super::tests::Tree::new();
    let dir = tree.0.join("nested-é");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("odd-é.rs");
    std::fs::write(&path, "needle first\nneedle second\n").unwrap();
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    let prepared = facts
        .prepare_query_view(
            &DirectoryQuery::parse("# needle"),
            ContentScope::Line,
            true,
            &permit,
        )
        .unwrap();
    assert!(!prepared.partial);
    assert_eq!(prepared.content.len(), 2);
    assert!(prepared.content.iter().all(|hit| hit.path == path));
    assert!(prepared.content[0].byte < prepared.content[1].byte);
    let entry = prepared
        .matches
        .iter()
        .position(|matched| *matched)
        .unwrap();
    assert_eq!(facts.path(entry), path);
    assert_eq!(prepared.content_ranges[entry], 0..2);
}

#[test]
fn content_hit_skips_duplicate_directory_identity() {
    let (_tree, facts, directory, file) = super::super::tests::duplicate_name_fixture();
    let prepared = facts
        .prepare_query_view(
            &DirectoryQuery::parse("# needle"),
            ContentScope::Line,
            false,
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert!(!prepared.partial);
    assert!(prepared.content_ranges[directory].is_empty());
    assert_eq!(prepared.content_ranges[file], 0..1);
    assert!(prepared.matches[file]);
}

#[test]
fn descent_compares_raw_filename_bytes() {
    let mut facts = flat_facts(1);
    let name = facts.nodes[1].name();
    facts.names[name.start] = 0xff;
    let path = facts.path(1);
    assert_eq!(
        facts
            .find_path(&path, |_| true, &WorkerPermit::for_test())
            .unwrap(),
        Some(1)
    );
}

#[test]
fn content_hit_without_snapshot_identity_marks_partial() {
    let tree = super::super::tests::Tree::new();
    tree.file("known.rs");
    std::fs::write(tree.0.join("known.rs"), "needle\n").unwrap();
    let permit = WorkerPermit::for_test();
    let facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    tree.file("later.rs");
    std::fs::write(tree.0.join("later.rs"), "needle\n").unwrap();
    let prepared = facts
        .prepare_query_view(
            &DirectoryQuery::parse("# needle"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    assert!(prepared.partial);
    assert_eq!(
        prepared.matches.iter().filter(|matched| **matched).count(),
        1
    );
    assert_eq!(prepared.content.len(), 1);
}

#[test]
fn content_query_non_hits_do_not_allocate_per_entry() {
    let tree = super::super::tests::Tree::new();
    tree.file("entry-0000.rs");
    std::fs::write(tree.0.join("entry-0000.rs"), "needle\n").unwrap();
    let permit = WorkerPermit::for_test();
    let query = DirectoryQuery::parse("# needle");
    let measure = |entries| {
        let mut facts = flat_facts(entries);
        facts.root = tree.0.clone();
        let mut prepared = facts
            .prepare_query_view(&query, ContentScope::Line, false, &permit)
            .unwrap();
        assert_eq!(
            prepared.matches.iter().filter(|matched| **matched).count(),
            1
        );
        assert!(!prepared.partial);
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        let mut scratch = Scratch::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            facts
                .match_entries(&matcher, true, true, &mut prepared, &mut scratch, &permit)
                .unwrap();
        });
        allocations
    };
    for entries in [200, 400] {
        assert_eq!(measure(entries), 0, "non-hit entries must not allocate");
    }
}

#[test]
fn raw_identity_survives_display_sanitization() {
    let path = PathBuf::from(OsString::from_vec(b"/base/odd:\xff\n\x1b.rs".to_vec()));
    let candidate = candidate_for(path.clone(), None, path.to_string_lossy().into_owned());
    assert_eq!(candidate.target, Target::File(path.clone()));
    let mut expected_key = path.as_os_str().as_encoded_bytes().to_vec();
    expected_key.extend_from_slice(b"\0F");
    assert_eq!(candidate.id.producer, "core/directory-mode");
    assert_eq!(candidate.id.key.as_ref(), expected_key.as_slice());
    assert!(!candidate.label.contains(['\n', '\x1b']));
    let other = candidate_for(
        PathBuf::from("/base/odd:\u{fffd}\n\x1b.rs"),
        None,
        candidate.label.clone(),
    );
    assert_ne!(candidate.id, other.id);
}

#[test]
fn lookup_spelling_preserves_aliases_and_parent_components() {
    let path = PathBuf::from("/base/link/../file.rs");
    let candidate = candidate_for(path.clone(), None, "file.rs".to_owned());
    assert_eq!(candidate.target, Target::File(path.clone()));
    assert!(candidate
        .id
        .key
        .starts_with(path.as_os_str().as_encoded_bytes()));
    let collapsed = candidate_for(PathBuf::from("/base/file.rs"), None, "file.rs".to_owned());
    assert_ne!(candidate.id, collapsed.id);
    let alias = candidate_for(PathBuf::from("/base/alias.rs"), None, "file.rs".to_owned());
    assert_ne!(candidate.id, alias.id);
}
