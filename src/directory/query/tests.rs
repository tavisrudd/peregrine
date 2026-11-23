use super::super::tests::Tree;
use super::*;
use crate::{alloc_count::count_allocations, tui::highlight_excerpt};
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

fn flat_facts(entries: usize) -> Facts {
    use super::super::{Children, Node, Policy};
    let mut facts = Facts::seed(
        Path::new("/flat-query-fixture"),
        Policy::default(),
        highlight_excerpt,
    );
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
fn candidate_matching_visits_only_the_completed_survivors() {
    let facts = flat_facts(2400);
    let permit = WorkerPermit::for_test();
    let old = facts
        .prepare_query_view(
            &DirectoryQuery::parse("entry-00"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    let candidates = old.candidate_indices().unwrap();
    assert!(candidates.len() < facts.len() / 4);
    let query = DirectoryQuery::parse("entry-000");
    let full = facts
        .prepare_query_from(&query, ContentScope::Line, false, None, &permit)
        .unwrap();
    let narrowed = facts
        .prepare_query_from(&query, ContentScope::Line, false, Some(candidates), &permit)
        .unwrap();
    assert_eq!(narrowed.match_visits, candidates.len());
    assert_eq!(full.match_visits, facts.len() - 1);
    assert_eq!(narrowed.matches, full.matches);
    for entry in 0..facts.len() {
        assert_eq!(narrowed.highlights(entry), full.highlights(entry));
    }
}

#[test]
fn entry_provider_narrows_only_proved_file_queries() {
    use crate::entry_source::{EntrySearchOptions, EntrySnapshot};
    let facts = Arc::new(flat_facts(2400));
    let options = EntrySearchOptions::default();
    let permit = WorkerPermit::for_test();
    for (old, new, narrows) in [
        ("00", "000", true),
        ("00 #", "000 #", true),
        ("00", "entry 000", true),
        ("00", "00 | other", false),
        ("!00", "!000", false),
        ("entry.", "entry.*", false),
        ("00$", "00$x", false),
        ("00", "000#", false),
    ] {
        let base = facts
            .clone()
            .prepare_query(old, options, &permit)
            .unwrap()
            .unwrap();
        let expected_visits = if narrows {
            base.candidate_indices().unwrap().len()
        } else {
            facts.len() - 1
        };
        let actual = facts
            .clone()
            .prepare_scoped_from(
                new,
                options,
                None,
                &[Some((old, base.as_ref()))],
                None,
                &permit,
            )
            .unwrap()
            .unwrap();
        let full = facts
            .clone()
            .prepare_query(new, options, &permit)
            .unwrap()
            .unwrap();
        assert_eq!(
            actual.candidate_visits(),
            Some(expected_visits),
            "{old:?} -> {new:?}"
        );
        assert_eq!(actual.candidate_indices(), full.candidate_indices());
        for width in [54, 100] {
            for selected in [None, Some(facts.root.join("entry-0000.rs"))] {
                let actual = actual
                    .project(
                        12,
                        width,
                        selected.as_deref(),
                        Some(&crate::test_fixtures::CATALOG),
                        &permit,
                    )
                    .unwrap();
                let full = full
                    .project(
                        12,
                        width,
                        selected.as_deref(),
                        Some(&crate::test_fixtures::CATALOG),
                        &permit,
                    )
                    .unwrap();
                assert_eq!(
                    (
                        actual.matched,
                        &actual.selected,
                        actual.partial,
                        actual.overflow
                    ),
                    (full.matched, &full.selected, full.partial, full.overflow)
                );
                let rows = |rows: &[crate::entry_source::EntryRow]| {
                    rows.iter()
                        .map(|row| {
                            (
                                row.target.clone(),
                                row.matched,
                                row.level,
                                pere_text::strip_ansi(&row.text),
                                row.highlights.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(rows(&actual.rows), rows(&full.rows), "{old:?} -> {new:?}");
            }
        }
    }
    let older = facts
        .clone()
        .prepare_query("00", options, &permit)
        .unwrap()
        .unwrap();
    let newer = facts
        .clone()
        .prepare_query("other", options, &permit)
        .unwrap()
        .unwrap();
    let result = facts
        .clone()
        .prepare_scoped_from(
            "000",
            options,
            None,
            &[
                Some(("other", newer.as_ref())),
                Some(("00", older.as_ref())),
            ],
            None,
            &permit,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        result.candidate_visits(),
        Some(older.candidate_indices().unwrap().len())
    );
}

#[test]
fn sparse_work_and_allocations_follow_candidates_and_ancestors() {
    let facts = flat_facts(2400);
    let permit = WorkerPermit::for_test();
    let query = DirectoryQuery::parse("entry");
    let measure = |count: usize| {
        let candidates: Vec<u32> = (1..=count as u32).collect();
        let (prepared, matching_allocations) = crate::alloc_count::count_allocations(|| {
            facts
                .prepare_query_from(
                    &query,
                    ContentScope::Line,
                    false,
                    Some(&candidates),
                    &permit,
                )
                .unwrap()
        });
        assert_eq!(prepared.match_visits, count);
        let (plan, layout_allocations) = crate::alloc_count::count_allocations(|| {
            super::super::summary::plan(&facts, &prepared, 20, None, &permit).unwrap()
        });
        assert_eq!(plan.retained_nodes(&facts), count + 1);
        assert!(plan.parent_visits <= count);
        (matching_allocations, layout_allocations)
    };
    measure(400);
    let smaller = measure(200);
    let larger = measure(400);
    assert_eq!(
        smaller, larger,
        "matching and layout must not allocate per candidate"
    );
}

#[test]
fn selected_late_entry_only_visits_surviving_children() {
    let permit = WorkerPermit::for_test();
    for (entries, old, new, selected) in [
        (2400, "=entry-23", "=entry-239", "entry-2399.rs"),
        (4800, "=entry-47", "=entry-479", "entry-4799.rs"),
    ] {
        let facts = flat_facts(entries);
        let base = facts
            .prepare_query_view(
                &DirectoryQuery::parse(old),
                ContentScope::Line,
                false,
                &permit,
            )
            .unwrap();
        let query = facts
            .prepare_query_from(
                &DirectoryQuery::parse(new),
                ContentScope::Line,
                false,
                base.candidate_indices(),
                &permit,
            )
            .unwrap();
        let selected = facts.root.join(selected);
        super::super::PATH_LOOKUP_VISITS.with(|visits| visits.set(0));
        let result = query
            .project_reusing(
                &facts,
                20,
                54,
                Some(&selected),
                &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
                &permit,
            )
            .unwrap();
        let visits = super::super::PATH_LOOKUP_VISITS.with(|visits| visits.get());
        assert_eq!(query.matches.len(), 10);
        assert_eq!(
            result.selected.map(|entry| facts.path(entry)),
            Some(selected)
        );
        assert!(
            visits <= query.matches.len(),
            "{entries} entries needed {visits} visits"
        );
    }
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
            assert!(
                allocations <= 2,
                "empty predicates allocate only the two fact arrays, not per-entry labels or spans: {entries} entries allocated {allocations}"
            );
            assert_eq!(prepared.matches.iter().count(), entries);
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
    let facts = tree.facts();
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
                let matched = prepared.matches.iter().count();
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
                scratch.survivors.capacity(),
                scratch.triples.capacity(),
                scratch.previous.capacity(),
                scratch.current.capacity(),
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
        retained()[5] >= 10_000,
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
    let facts = tree.facts();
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
            let facts = tree.facts();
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
    let facts = tree.facts_with(&permit);
    let query = DirectoryQuery::parse("s # needle");
    let prepared = facts
        .prepare_query_view(&query, ContentScope::Line, false, &permit)
        .unwrap();
    for path in ["first/a", "first/b", "first/c", "second/a", "second/b"] {
        let entry = (1..facts.len())
            .find(|&entry| facts.path(entry) == tree.0.join(path))
            .unwrap();
        assert_eq!(
            prepared.matches.contains(entry),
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
    assert!(narrowed.matches.contains(second));
    assert_eq!(narrowed.relative_highlights(&facts, second), [(0, 6)]);
}

#[test]
fn reused_label_ancestry_preserves_nested_unicode_and_sanitized_highlights() {
    let tree = super::super::tests::Tree::new();
    tree.file("α_dir/βeta/界.rs");
    tree.file("α_dir/βeta/é\n.rs");
    let permit = WorkerPermit::for_test();
    let facts = tree.facts_with(&permit);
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
        assert!(prepared.matches.contains(leaf));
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
    let facts = tree.facts_with(&permit);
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
            assert_eq!(plain.matches.iter().count(), 1);
            assert_eq!(
                plain.content.len(),
                1,
                "same-line matches retain one excerpt"
            );
            assert_eq!(plain.content[0].extract_highlights, [(0, 6), (7, 13)]);
            assert!(
                plain
                    .content
                    .iter()
                    .all(|hit| !hit.extract_highlights.is_empty())
            );
        } else {
            assert_eq!(plain.matches.iter().count(), facts.len() - 1);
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
    let facts = tree.facts_with(&permit);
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
    let entry = prepared.matches.iter().next().unwrap();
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
    assert!(prepared.matches.contains(file));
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
    let facts = tree.facts_with(&permit);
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
    assert_eq!(prepared.matches.iter().count(), 1);
    assert_eq!(prepared.content.len(), 1);
    let listing =
        Arc::new(content::listing(&tree.0, super::super::Policy::default(), &permit).unwrap());
    let retained = facts
        .prepare_query_using(
            &DirectoryQuery::parse("# needle"),
            ContentScope::Line,
            false,
            crate::directory::Narrowing {
                candidates: None,
                kinds: crate::entry_source::EntryKinds::Mixed,
            },
            Some(crate::directory::RetainedContent {
                listing: &listing,
                base: None,
            }),
            &permit,
        )
        .unwrap();
    assert!(retained.partial);
    assert_eq!(retained.matches, prepared.matches);
    assert_eq!(retained.content.len(), prepared.content.len());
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
        assert_eq!(prepared.matches.iter().count(), 1);
        assert!(!prepared.partial);
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        let mut scratch = Scratch::default();
        facts
            .match_entries(&matcher, true, None, &mut prepared, &mut scratch, &permit)
            .unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            facts
                .match_entries(&matcher, true, None, &mut prepared, &mut scratch, &permit)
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
    assert!(
        candidate
            .id
            .key
            .starts_with(path.as_os_str().as_encoded_bytes())
    );
    let collapsed = candidate_for(PathBuf::from("/base/file.rs"), None, "file.rs".to_owned());
    assert_ne!(candidate.id, collapsed.id);
    let alias = candidate_for(PathBuf::from("/base/alias.rs"), None, "file.rs".to_owned());
    assert_ne!(candidate.id, alias.id);
}

#[test]
fn retained_flat_preview_allocations_do_not_follow_entry_count() {
    let permit = WorkerPermit::for_test();
    let small = flat_facts(200);
    let large = flat_facts(400);
    let measure = |facts: &Facts| {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            facts
                .retained_preview(&facts.root, 20, &permit)
                .unwrap()
                .unwrap()
        });
        allocations
    };
    assert_eq!(measure(&small), measure(&large));
}

#[test]
fn selection_before_layout_agrees_with_the_plan() {
    let facts = flat_facts(240);
    let permit = WorkerPermit::for_test();
    let root = facts.root.clone();
    let preferences = [
        None,
        Some(root.clone()),
        Some(root.join("entry-0005.rs")),
        Some(root.join("entry-0150.rs")),
        Some(root.join("missing.rs")),
    ];
    for query in ["", "entry-00", "entry-015", "nothing"] {
        let prepared = facts
            .prepare_query_view(
                &DirectoryQuery::parse(query),
                ContentScope::Line,
                false,
                &permit,
            )
            .unwrap();
        for selected in &preferences {
            let selected = selected.as_deref();
            let planned = facts
                .project(&prepared, 10, 40, selected, &permit)
                .unwrap()
                .selected
                .map(|entry| facts.path(entry));
            assert_eq!(
                prepared.selection(&facts, selected, &permit).unwrap(),
                planned,
                "{query:?} {selected:?}"
            );
        }
    }
}

#[test]
fn non_overlapping_terms_outrank_collapsed_matches_in_directory_selection() {
    let permit = WorkerPermit::for_test();
    let tree = super::super::tests::Tree::new();
    for path in [
        "dot_config/nushell/sway.nu",
        "dot_config/sway/bar-select",
        "dot_config/sway/config",
        "dot_config/sway/config.d/00-base.conf",
    ] {
        tree.file(path);
    }
    let facts = tree.facts();
    let sway_dir = tree.0.join("dot_config/sway");
    let sway_config = tree.0.join("dot_config/sway/config");
    let sway_nu = tree.0.join("dot_config/nushell/sway.nu");
    let bar_select = tree.0.join("dot_config/sway/bar-select");

    // Two-term query `conf sway` has disjoint matches on `dot_config/sway/`,
    // which stays selected by BFS tree order.
    let two_term = facts
        .prepare_query_view(
            &DirectoryQuery::parse("conf sway"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    assert_eq!(
        two_term.selection(&facts, None, &permit).unwrap(),
        Some(sway_dir.clone())
    );

    // Three-term query `conf sway config`: `conf` and `config` collapse onto
    // `dot_config` in `dot_config/sway/`, `bar-select`, and `nushell/sway.nu`,
    // whereas `dot_config/sway/config` matches all three terms distinctly.
    let three_term = facts
        .prepare_query_view(
            &DirectoryQuery::parse("conf sway config"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    // Fresh selection picks `dot_config/sway/config`.
    assert_eq!(
        three_term.selection(&facts, None, &permit).unwrap(),
        Some(sway_config.clone())
    );
    // Refining from `conf sway` (previous selection `dot_config/sway/`) upgrades
    // to `dot_config/sway/config`.
    assert_eq!(
        three_term
            .selection(&facts, Some(&sway_dir), &permit)
            .unwrap(),
        Some(sway_config.clone())
    );
    // All matching entries remain listed in the projected tree.
    let summary = facts
        .project(&three_term, 30, 100, Some(&sway_dir), &permit)
        .unwrap();
    assert_eq!(
        summary.selected.map(|entry| facts.path(entry)),
        Some(sway_config.clone())
    );
    let listed: Vec<PathBuf> = summary
        .rows
        .iter()
        .filter_map(|row| row.entry.map(|entry| facts.path(entry)))
        .collect();
    assert!(listed.contains(&sway_dir));
    assert!(listed.contains(&sway_nu));
    assert!(listed.contains(&bar_select));
    assert!(listed.contains(&sway_config));

    // Equal-tier sticky selection is preserved (e.g. `config.d` also has 3
    // disjoint terms and a matching leaf).
    let config_d = tree.0.join("dot_config/sway/config.d");
    assert_eq!(
        three_term
            .selection(&facts, Some(&config_d), &permit)
            .unwrap(),
        Some(config_d)
    );
}

#[test]
fn multi_term_precedence_adds_no_per_entry_allocations() {
    let permit = WorkerPermit::for_test();
    for query_text in [
        "ent entry",
        "entry plain entry",
        "entry-dir/ entry",
        "entry-dir/ !foo plain|entry",
    ] {
        let query = DirectoryQuery::parse(query_text);
        let measure = |files| {
            let (_tree, facts) = nested_tree(files);
            let (_, allocations) = count_allocations(|| {
                facts
                    .prepare_query_view(&query, ContentScope::Line, false, &permit)
                    .unwrap()
            });
            allocations
        };
        // Warm thread-local scratch at the largest size.
        measure(600);
        let counts = [1, 300, 600].map(measure);
        assert!(
            counts.iter().all(|count| *count == counts[0]),
            "{query_text}: allocations at [1, 300, 600] entries are {counts:?}, not constant"
        );
    }
}

#[test]
fn slash_term_orders_directory_selection_without_filtering_matches() {
    let permit = WorkerPermit::for_test();
    let tree = Tree::new();
    tree.file("dot_config/sway/config");
    tree.file("dot_config/sway/other");
    let facts = tree.facts();
    let parent = tree.0.join("dot_config/sway");
    let child = tree.0.join("dot_config/sway/config");
    let old = facts
        .prepare_query_view(
            &DirectoryQuery::parse("sway/"),
            ContentScope::Line,
            false,
            &permit,
        )
        .unwrap();
    assert_eq!(
        old.selection(&facts, None, &permit).unwrap(),
        Some(parent.clone())
    );
    for text in [
        "sway/ config",
        "sway/ !foo config",
        "sway/ foo|config",
        "conf sway/ config",
    ] {
        let query = DirectoryQuery::parse(text);
        let prepared = facts
            .prepare_query_view(&query, ContentScope::Line, false, &permit)
            .unwrap();
        let narrowed = facts
            .prepare_query_from(
                &query,
                ContentScope::Line,
                false,
                old.candidate_indices(),
                &permit,
            )
            .unwrap();
        // Explicit regex spelling has identical predicates without the heuristic.
        let ordinary = facts
            .prepare_query_view(
                &DirectoryQuery::parse(&text.replace("sway/", r"/sway\//")),
                ContentScope::Line,
                false,
                &permit,
            )
            .unwrap();
        assert_eq!(prepared.matches, ordinary.matches);
        for entry in 0..facts.len() {
            assert_eq!(prepared.highlights(entry), ordinary.highlights(entry));
        }
        assert_eq!(prepared.matches, narrowed.matches);
        assert_eq!(prepared.preferred_matches, narrowed.preferred_matches);
        assert_eq!(
            prepared.selection(&facts, Some(&parent), &permit).unwrap(),
            Some(child.clone()),
            "{text}"
        );
        let mut listed = None;
        for columns in [100, 54] {
            let summary = facts
                .project(&prepared, 30, columns, Some(&parent), &permit)
                .unwrap();
            assert_eq!(
                summary.selected.map(|entry| facts.path(entry)),
                Some(child.clone())
            );
            let paths: Vec<_> = summary
                .rows
                .iter()
                .filter_map(|row| row.entry.map(|entry| facts.path(entry)))
                .collect();
            assert!(paths.contains(&parent));
            assert!(paths.contains(&child));
            if let Some(previous) = &listed {
                assert_eq!(&paths, previous);
            }
            listed = Some(paths);
        }
    }
}
