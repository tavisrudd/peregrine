use super::*;
use proptest::prelude::*;
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pere-content-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join(".git")).unwrap();
        Self(path)
    }
    fn file(&self, path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn search(&self, query: &str) -> ContentFacts {
        self.search_scope(query, ContentScope::Line)
    }
    fn search_scope(&self, query: &str, scope: ContentScope) -> ContentFacts {
        search(
            &self.0,
            Policy::default(),
            &Query::parse(""),
            &Query::parse(query),
            scope,
            &WorkerPermit::for_test(),
        )
        .unwrap()
    }

    fn search_occurrences_scope(&self, query: &str, scope: ContentScope) -> ContentFacts {
        search_occurrences(
            &self.0,
            Policy::default(),
            &Query::parse(""),
            &Query::parse(query),
            scope,
            &WorkerPermit::for_test(),
        )
        .unwrap()
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn whole_file_and_negation_case_and_first_positive_location() {
    let tree = Tree::new();
    tree.file("good.rs", "alpha\nBeta\n");
    tree.file("case.rs", "alpha\nbeta\n");
    tree.file("excluded.rs", "alpha\nBeta\nforbidden\n");
    let facts = tree.search_scope("alpha Beta !forbidden", ContentScope::File);
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), 1);
    assert_eq!(facts.matches[0].path, tree.0.join("good.rs"));
    assert_eq!(facts.matches[0].byte, 0);
    assert_eq!(facts.matches[0].extract, "alpha");
    let beta = tree.search_scope("Beta !forbidden", ContentScope::File);
    assert_eq!((beta.matches[0].line, beta.matches[0].byte), (2, 6));
    assert_eq!(beta.matches[0].extract, "Beta");
}

#[test]
fn negative_only_keeps_empty_files_and_multiline_regex_keeps_file_scope() {
    let tree = Tree::new();
    tree.file("empty.rs", "");
    tree.file("good.rs", "alpha\nBeta\n");
    tree.file("bad.rs", "forbidden");
    let negative = tree.search_scope("!forbidden", ContentScope::File);
    assert_eq!(negative.matches.len(), 2);
    assert!(
        negative
            .matches
            .iter()
            .all(|hit| hit.byte == 0 && hit.line == 1)
    );
    let multiline = tree.search_scope("/alpha\\nBeta/", ContentScope::File);
    assert_eq!(multiline.matches.len(), 1);
    assert_eq!(multiline.matches[0].path, tree.0.join("good.rs"));
    let mixed = tree.search_scope("!forbidden | Beta", ContentScope::File);
    assert_eq!(mixed.matches.len(), 2);
}

#[test]
fn default_line_scope_keeps_all_conditions_on_one_line() {
    let tree = Tree::new();
    tree.file("same.rs", "foo Bar\nforbidden\n");
    tree.file("split.rs", "foo\nBar\n");
    tree.file("excluded.rs", "foo Bar forbidden\n");
    let facts = tree.search("foo Bar !forbidden");
    assert_eq!(facts.matches.len(), 1);
    assert_eq!(facts.matches[0].path, tree.0.join("same.rs"));
    assert_eq!((facts.matches[0].line, facts.matches[0].byte), (1, 0));
    assert!(tree.search("/foo\\nBar/").matches.is_empty());
    assert_eq!(
        tree.search_scope("/foo\\nBar/", ContentScope::File)
            .matches
            .len(),
        1
    );
}

#[test]
fn empty_files_have_no_line_candidates_but_newlines_have_empty_lines() {
    let tree = Tree::new();
    tree.file("empty.rs", "");
    tree.file("blank.rs", "\n");
    tree.file("crlf.rs", "foo\r\nBar\r\n");
    let facts = tree.search("!foo");
    assert_eq!(facts.matches.len(), 2);
    assert!(
        !facts
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("empty.rs"))
    );
    let crlf = tree.search("^Bar$");
    assert_eq!(crlf.matches.len(), 1);
    assert_eq!((crlf.matches[0].line, crlf.matches[0].byte), (2, 5));
    assert_eq!(crlf.matches[0].extract, "Bar");
    assert_eq!(crlf.matches[0].extract_highlights, vec![(0, 3)]);
    let mut binary = vec![b'x'; 9000];
    binary.extend_from_slice(b"\0tail");
    tree.file("late-nul.rs", binary);
    assert!(
        !tree
            .search("!absent")
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("late-nul.rs"))
    );
}

#[test]
fn listing_policy_raw_names_and_binary_inputs_share_discovery_rules() {
    let tree = Tree::new();
    tree.file(".gitignore", "ignored.rs\n");
    tree.file("visible.rs", "needle");
    tree.file("ignored.rs", "needle");
    tree.file(".hidden.rs", "needle");
    tree.file("target/generated.rs", "needle");
    tree.file("binary.rs", b"needle\0binary");
    let raw = PathBuf::from(std::ffi::OsString::from_vec(b"raw-\xff.rs".to_vec()));
    let raw_supported = match fs::write(tree.0.join(&raw), "needle") {
        Ok(()) => true,
        // Mounted filesystems can refuse undecodable names. Raw identity
        // decoding is covered independently by the NUL-listing test.
        Err(error) if error.raw_os_error() == Some(84) => false,
        Err(error) => panic!("raw filename fixture: {error}"),
    };
    let facts = tree.search("needle");
    let permit = WorkerPermit::for_test();
    let retained = listing(&tree.0, Policy::default(), &permit).unwrap();
    let retained = search_retained(
        &tree.0,
        Retained {
            listing: &retained,
            narrowed: None,
        },
        &Query::parse(""),
        &Query::parse("needle"),
        ContentScope::Line,
        false,
        &permit,
    )
    .unwrap();
    assert_eq!(
        retained
            .matches
            .iter()
            .map(|hit| &hit.path)
            .collect::<Vec<_>>(),
        facts
            .matches
            .iter()
            .map(|hit| &hit.path)
            .collect::<Vec<_>>(),
    );
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), 1 + usize::from(raw_supported));
    if raw_supported {
        assert!(
            facts
                .matches
                .iter()
                .any(|hit| hit.path == tree.0.join(&raw))
        );
    }
    let visible = search(
        &tree.0,
        Policy {
            hidden: true,
            no_ignore: true,
        },
        &Query::parse(""),
        &Query::parse("needle"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(visible.matches.len(), 3 + usize::from(raw_supported));
    assert!(
        !visible
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("generated.rs"))
    );
}

#[test]
fn file_predicate_precedes_reads_and_empty_targets_never_search_root() {
    let tree = Tree::new();
    tree.file("readme.md", "needle");
    tree.file("large.rs", vec![b'x'; 100]);
    let facts = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse("=readme"),
        &Query::parse("needle"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            file_bytes: 20,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), 1);
    let missing = search(
        &tree.0,
        Policy::default(),
        &Query::parse("=absent"),
        &Query::parse("needle"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(missing.matches.is_empty());
    assert!(!missing.partial);
    let (targets, partial) = prefilter(
        Path::new("/no-such-directory"),
        &[],
        "needle",
        20,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(targets.is_empty());
    assert!(!partial);
}

#[test]
fn nul_listing_decoding_preserves_colliding_invalid_utf8_identities() {
    let (paths, partial) = listing_paths(
        b"raw-\xff.rs\0raw-\xfe.rs\0",
        &Orderless::new(""),
        10,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(!partial);
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    assert_eq!(paths[0].to_string_lossy(), paths[1].to_string_lossy());
    let (truncated, partial) = listing_paths(
        b"first.rs\0unfinished.rs",
        &Orderless::new(""),
        10,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(partial);
    assert_eq!(truncated, vec![PathBuf::from("first.rs")]);
}

#[test]
fn verification_and_retained_fact_limits_are_visible() {
    let tree = Tree::new();
    tree.file("big.rs", vec![b'x'; 100]);
    let limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse(""),
        &Query::parse("x"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            file_bytes: 20,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(limited.partial);
    assert_eq!(limited.skipped_files, 1);
    assert!(limited.matches.is_empty());
    tree.file("small.rs", "needle");
    let retained = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse("=small"),
        &Query::parse("needle"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            result_bytes: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(retained.partial);
    assert!(retained.matches.is_empty());
}

#[test]
fn failed_reads_charge_the_total_budget_including_the_overflow_probe() {
    let tree = Tree::new();
    for index in 0..10 {
        tree.file(format!("large-{index}.rs"), vec![b'x'; 100]);
    }
    // Negative-only predicates take the no-prefilter path. Every failed read
    // must count towards the total even though it publishes no snapshot.
    let paths: Vec<_> = (0..10)
        .map(|index| PathBuf::from(format!("large-{index}.rs")))
        .collect();
    // This is the verification phase after preflight: files may grow between
    // the metadata check and their coherent bounded read.
    let facts = verify_paths(
        &tree.0,
        &paths,
        &Orderless::new("!absent"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            file_bytes: 20,
            verified_bytes: 41,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(facts.partial);
    assert!(facts.matches.is_empty());
    assert_eq!(facts.skipped_files, 2);
}

#[test]
fn warm_line_matching_does_not_allocate_per_line() {
    let text = "irrelevant\nfoo Bar\nmore lines\n";
    let permit = WorkerPermit::for_test();
    for query in ["foo Bar !blocked", "/f.o/ Bar", "~fb | Bar"] {
        let matcher = Orderless::new(query);
        first_match(text, &matcher, ContentScope::Line, &permit).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                assert!(
                    first_match(text, &matcher, ContentScope::Line, &permit)
                        .unwrap()
                        .is_some()
                );
            }
        });
        assert_eq!(allocations, 0, "query {query}");
    }
}

#[test]
fn extract_highlights_keep_whole_file_anchors_and_ellipsis_offsets() {
    let tree = Tree::new();
    tree.file("anchor.rs", "needle target\nother\n");
    let facts = tree.search_scope("needle | /target$/", ContentScope::File);
    assert_eq!(facts.matches.len(), 1);
    assert_eq!(facts.matches[0].extract, "needle target");
    assert_eq!(facts.matches[0].extract_highlights, vec![(0, 6)]);

    tree.file("cropped.rs", format!("{}hit", "a".repeat(350)));
    let cropped = tree.search("/a{350}(hit)/");
    assert_eq!(cropped.matches.len(), 1);
    assert_eq!(cropped.matches[0].byte, 350);
    assert!(cropped.matches[0].extract.starts_with('…'));
    assert_eq!(cropped.matches[0].extract_highlights, vec![(81, 84)]);

    tree.file("control.rs", "before\tneedle");
    let sanitized = tree.search("needle");
    let control = sanitized
        .matches
        .iter()
        .find(|hit| hit.path.ends_with("control.rs"))
        .unwrap();
    assert!(control.extract_highlights.is_empty());
}

#[test]
fn unicode_locations_keep_source_bytes_and_excerpt_character_offsets() {
    let tree = Tree::new();
    tree.file("unicode.rs", "preamble\né界 Needle\n");
    let facts = tree.search("Needle");
    let hit = &facts.matches[0];
    assert_eq!((hit.line, hit.byte), (2, 15));
    assert_eq!(hit.extract_highlights, vec![(3, 9)]);
    assert_eq!(hit.extract, "é界 Needle");
    assert_eq!(
        hit.stamp,
        FileStamp::from_metadata(&fs::metadata(&hit.path).unwrap())
    );
}

#[test]
fn whole_file_eof_match_after_newline_has_the_next_physical_line() {
    let tree = Tree::new();
    tree.file("eof.rs", "bar\n");
    let facts = tree.search_scope("/$/", ContentScope::File);
    assert_eq!(facts.matches.len(), 1);
    assert_eq!((facts.matches[0].byte, facts.matches[0].line), (4, 2));
    assert!(facts.matches[0].extract.is_empty());
}

#[test]
fn line_occurrences_deduplicate_matches_on_a_line_and_keep_line_scope() {
    let tree = Tree::new();
    tree.file("rows.rs", "foo foo\nfoo\nfoo blocked\nFOO\r\n");
    let hits = tree.search_occurrences_scope("foo !blocked", ContentScope::Line);
    assert!(!hits.partial);
    assert_eq!(hits.matches.len(), 3);
    assert_eq!(
        hits.matches
            .iter()
            .map(|hit| (hit.line, hit.byte))
            .collect::<Vec<_>>(),
        vec![(1, 0), (2, 8), (4, 24)]
    );
    assert_eq!(hits.matches[0].extract_highlights, vec![(0, 3), (4, 7)]);

    let negative = tree.search_occurrences_scope("!blocked", ContentScope::Line);
    assert_eq!(
        negative
            .matches
            .iter()
            .map(|hit| (hit.line, hit.byte))
            .collect::<Vec<_>>(),
        vec![(1, 0), (2, 8), (4, 24)]
    );
}

#[test]
fn occurrence_bytes_keep_utf8_coordinates_on_crlf_lines() {
    let tree = Tree::new();
    tree.file("unicode.rs", "é界 needle\r\né界 needle\r\n");
    let hits = tree.search_occurrences_scope("needle", ContentScope::Line);
    assert_eq!(
        hits.matches
            .iter()
            .map(|hit| (hit.line, hit.byte))
            .collect::<Vec<_>>(),
        vec![(1, 6), (2, 20)]
    );
}

#[test]
fn file_occurrences_map_multiline_and_zero_width_spans_to_unique_physical_lines() {
    let tree = Tree::new();
    tree.file("multiline.rs", "foo foo\r\nbar foo\nend\n");
    let hits = tree.search_occurrences_scope("/foo\\r?\\nbar/", ContentScope::File);
    assert!(!hits.partial);
    assert_eq!(
        hits.matches
            .iter()
            .map(|hit| (hit.line, hit.byte))
            .collect::<Vec<_>>(),
        vec![(1, 4), (2, 9)]
    );

    let zero_width = tree.search_occurrences_scope("/^/m", ContentScope::File);
    assert_eq!(
        zero_width
            .matches
            .iter()
            .map(|hit| (hit.line, hit.byte))
            .collect::<Vec<_>>(),
        vec![(1, 0), (2, 9), (3, 17)]
    );

    tree.file("empty.rs", "");
    let empty_anchor = tree.search_occurrences_scope("/^/", ContentScope::File);
    let empty_hit = empty_anchor
        .matches
        .iter()
        .find(|hit| hit.path.ends_with("empty.rs"))
        .unwrap();
    assert!(empty_hit.file_level);
    assert_eq!(empty_hit.byte, 0);
    let negative_only = tree.search_occurrences_scope("!blocked", ContentScope::File);
    assert_eq!(negative_only.matches.len(), 2);
    assert!(negative_only.matches.iter().all(|hit| hit.file_level));
    assert!(negative_only.matches.iter().all(|hit| hit.byte == 0));
}

#[test]
fn occurrence_caps_are_separate_and_report_truncation() {
    let tree = Tree::new();
    tree.file("many.rs", "foo\nfoo\nfoo\n");
    let limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse(""),
        &Query::parse("foo"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            occurrence_limit: 2,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(limited.partial);
    assert_eq!(limited.matches.len(), 2);
    assert_eq!(limited.matches[1].line, 2);

    let file_limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse(""),
        &Query::parse("foo"),
        ContentScope::File,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            occurrence_limit: 2,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(file_limited.partial);
    assert_eq!(file_limited.matches.len(), 2);

    tree.file("empty.rs", "");
    let no_file_row = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse("=empty"),
        &Query::parse("!absent"),
        ContentScope::File,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            occurrence_limit: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(no_file_row.partial);
    assert!(no_file_row.matches.is_empty());

    tree.file("spans.rs", "foo\nfoo\n");
    let span_limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse("=spans"),
        &Query::parse("foo"),
        ContentScope::File,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            span_limit: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(span_limited.partial);
    assert_eq!(span_limited.matches.len(), 1);

    let byte_limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse("=spans"),
        &Query::parse("foo"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            result_bytes: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(byte_limited.partial);
    assert!(byte_limited.matches.is_empty());
}

#[test]
fn occurrence_mode_keeps_the_matching_file_cap_and_continues_after_skips() {
    let tree = Tree::new();
    tree.file("a.rs", "foo\nfoo\n");
    tree.file("b.rs", "foo\n");
    let limited = search_with_limits(
        &tree.0,
        Policy::default(),
        &Query::parse(""),
        &Query::parse("foo"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            matches: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(limited.partial);
    assert_eq!(limited.matches.len(), 2);
    assert!(limited.matches.iter().all(|hit| hit.path.ends_with("a.rs")));

    tree.file("large.rs", vec![b'x'; 100]);
    let paths = [PathBuf::from("large.rs"), PathBuf::from("b.rs")];
    let after_skip = verify_paths(
        &tree.0,
        &paths,
        &Orderless::new("!absent"),
        ContentScope::Line,
        &WorkerPermit::for_test(),
        Limits {
            occurrences: true,
            file_bytes: 20,
            verified_bytes: 1_000,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(after_skip.partial);
    assert_eq!(after_skip.skipped_files, 1);
    assert_eq!(after_skip.matches.len(), 1);
    assert!(after_skip.matches[0].path.ends_with("b.rs"));
}

#[test]
fn whole_file_occurrence_painting_matches_shared_capture_and_flex_semantics() {
    let text = "// foo capture bar\n// f gap l\n// é capture\n";
    for query in ["/foo (capture) bar/", "~fl", "'é | capture", "/foo\\nbar/"] {
        let matcher = Orderless::new(query);
        let mut partial = false;
        let paints = file_paints(
            text,
            &matcher,
            &WorkerPermit::for_test(),
            1000,
            &mut partial,
        )
        .unwrap();
        assert!(!partial);
        if !matcher.matches(text) {
            assert!(paints.is_empty());
            continue;
        }
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            let mut expected = Vec::new();
            let start = text[..offset].chars().count();
            matcher.ranges_clipped_into(text, start..start + line.chars().count(), &mut expected);
            let mut actual = Vec::new();
            for span in &paints {
                let from = span.start.max(offset);
                let to = span.end.min(offset + line.len());
                if from < to {
                    actual.push((
                        text[offset..from].chars().count(),
                        text[offset..to].chars().count(),
                    ));
                }
            }
            let coverage = |ranges: &[(usize, usize)]| {
                (0..line.chars().count())
                    .map(|index| {
                        ranges
                            .iter()
                            .any(|(from, to)| *from <= index && index < *to)
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(coverage(&actual), coverage(&expected), "{query}: {line}");
            offset += line.len();
        }
    }
}

#[test]
fn whole_file_dense_results_paint_near_eof_and_bound_zero_width_work() {
    let tree = Tree::new();
    tree.file("dense.rs", "// foo capture bar\n".repeat(2000));
    let result = tree.search_occurrences_scope("/foo (capture) bar/", ContentScope::File);
    assert_eq!(result.matches.len(), 2000);
    assert!(!result.partial);
    assert_eq!(result.matches.last().unwrap().line, 2000);
    assert_eq!(
        result.matches.first().unwrap().extract_highlights,
        result.matches.last().unwrap().extract_highlights
    );
    assert!(!result.matches.last().unwrap().extract_highlights.is_empty());
    let mut partial = false;
    let paints = file_paints(
        "abc",
        &Orderless::new("/a*/"),
        &WorkerPermit::for_test(),
        2,
        &mut partial,
    )
    .unwrap();
    assert!(partial);
    assert_eq!(paints.len(), 1);
    assert_eq!(paints[0], 0..1);
}

#[test]
fn dense_paint_collection_allocates_for_its_cap_instead_of_all_matches() {
    let text = "a".repeat(1_000_000);
    let matcher = Orderless::new("/a/");
    let permit = WorkerPermit::for_test();
    file_paints(&text, &matcher, &permit, 128, &mut false).unwrap();
    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        let mut partial = false;
        let result = file_paints(&text, &matcher, &permit, 128, &mut partial).unwrap();
        assert!(partial);
        result
    });
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], 0..128);
    assert!(
        allocations <= 8,
        "bounded paint arena allocated {allocations} times"
    );
}

#[test]
fn dense_whole_file_paint_collection_scales_with_the_input() {
    let matcher = Orderless::new("/foo (capture) bar/");
    let permit = WorkerPermit::for_test();
    crate::alloc_count::assert_linear_time("dense whole-file paints", 4000, |lines| {
        let text = "foo capture bar\n".repeat(lines);
        let mut partial = false;
        let paints = file_paints(&text, &matcher, &permit, lines + 1, &mut partial).unwrap();
        assert!(!partial);
        assert_eq!(paints.len(), lines);
    });
}

#[test]
fn file_occurrence_enumeration_stops_when_its_worker_is_cancelled() {
    let (started, wait_started) = std::sync::mpsc::channel();
    let (finished, wait_finished) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("content-occurrence-cancel-test", move |permit| {
        started.send(()).unwrap();
        while !permit.cancelled() {
            std::thread::yield_now();
        }
        let mut partial = false;
        let result = file_occurrence_bytes(
            "one\ntwo\n",
            &[0, 4],
            &Orderless::new("/./"),
            permit,
            10,
            100,
            &mut partial,
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        let excluded = Orderless::new("!absent");
        let no_spans = file_occurrence_bytes("", &[], &excluded, permit, 10, 100, &mut partial);
        let no_paints = file_paints("", &excluded, permit, 100, &mut partial);
        finished.send((no_spans, no_paints)).unwrap();
        Ok(())
    });
    wait_started.recv().unwrap();
    drop(job);
    let (spans, paints) = wait_finished.recv().unwrap();
    assert_eq!(spans.unwrap_err(), "cancelled");
    assert_eq!(paints.unwrap_err(), "cancelled");
}

#[test]
fn bounded_batches_preserve_option_like_and_newline_filenames() {
    #[cfg(unix)]
    let (_fixture, groups) = {
        if !crate::test_fixtures::run_isolated(
            "directory::content::tests::bounded_batches_preserve_option_like_and_newline_filenames",
            |_| {},
        ) {
            return;
        }
        let real_rg = Command::new("sh")
            .args(["-c", "command -v rg"])
            .output()
            .unwrap();
        assert!(real_rg.status.success());
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        let groups = fixture.path().join("groups");
        // SAFETY: this runs in the run_isolated child, which runs only this
        // test, before it starts any thread that reads the environment.
        unsafe {
            std::env::set_var(
                "PERE_TEST_REAL_RG",
                OsStr::from_bytes(real_rg.stdout.trim_ascii()),
            );
            std::env::set_var("PERE_TEST_RG_GROUPS", &groups);
        }
        // Each invocation must follow cleanup of every earlier child group, not
        // merely its output delivery. No pipe-thread retirement bound is implied.
        fixture.executable(
            "rg",
            br##"#!/bin/sh
if [ -f "$PERE_TEST_RG_GROUPS" ]; then
    while read -r group; do
        if kill -0 -- "-$group" 2>/dev/null; then
            echo "previous rg group is still live" >&2
            exit 97
        fi
    done < "$PERE_TEST_RG_GROUPS"
fi
printf '%s\n' "$$" >> "$PERE_TEST_RG_GROUPS"
exec "$PERE_TEST_REAL_RG" "$@"
"##,
        );
        fixture.prepend_to_path();
        (fixture, groups)
    };
    let tree = Tree::new();
    for index in 0..(BATCH_FILES + 1) {
        tree.file(format!("part/file-{index}.rs"), "needle");
    }
    tree.file("-option.rs", "needle");
    tree.file("new\nline.rs", "needle");
    let facts = tree.search("needle");
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), BATCH_FILES + 3);
    assert!(
        facts
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("-option.rs"))
    );
    assert!(
        facts
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("new\nline.rs"))
    );
    // One listing plus two prefilter batches: coverage cannot pass by skipping
    // the second batch or by never entering the wrapper.
    #[cfg(unix)]
    assert_eq!(fs::read_to_string(groups).unwrap().lines().count(), 3);
}

#[test]
fn cancellation_is_checked_before_listing_or_loading() {
    let (ready, started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (send, receive) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("content-cancel-test", move |permit| {
        ready.send(()).unwrap();
        released.recv().unwrap();
        let result = search(
            Path::new("/no-such-directory"),
            Policy::default(),
            &Query::parse(""),
            &Query::parse("needle"),
            ContentScope::Line,
            permit,
        );
        send.send(result.err()).unwrap();
        Ok(())
    });
    started.recv().unwrap();
    drop(job);
    release.send(()).unwrap();
    assert_eq!(receive.recv().unwrap().as_deref(), Some("cancelled"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    #[test]
    fn scoped_backend_matches_the_shared_predicate(
        whole_file in any::<bool>(),
        texts in proptest::collection::vec("[a-zA-Zé界 .\\n]{0,70}", 1..6),
        query in prop::sample::select(vec![
            "foo", "Bar", "foo bar", "!foo", "~fb", "=f.o", "/foo|Bar/",
            "/foo\\nBar/", "'foo'", "^foo", "bar$", "foo | Bar", "!foo | bar",
            ".?", "[ab]", "[^ab]", "/.*/s", "!foo !Bar",
        ]),
    ) {
        let tree = Tree::new();
        for (index, text) in texts.iter().enumerate() {
            tree.file(format!("file{index}.rs"), text);
        }
        let parsed = Query::parse(query);
        let compiled = Orderless::from_query(&parsed, QueryOptions::default());
        let scope = if whole_file { ContentScope::File } else { ContentScope::Line };
        let expected: Vec<_> = texts.iter().enumerate().filter(|(_, text)| {
            if whole_file { compiled.matches(*text) } else { text.lines().any(|line| compiled.matches(line)) }
        }).map(|(index, _)| tree.0.join(format!("file{index}.rs"))).collect();
        let facts = tree.search_scope(query, scope);
        prop_assert!(!facts.partial);
        prop_assert_eq!(facts.matches.into_iter().map(|hit| hit.path).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn retained_listing_reuses_the_broader_search_domain_across_edits() {
    let tree = Tree::new();
    tree.file(".gitignore", "ignored.rs\n");
    tree.file("nested/alpha.rs", "needle here\nneedle again\n");
    tree.file("beta.rs", "needle here\n");
    tree.file("ignored.rs", "needle here\n");
    let permit = WorkerPermit::for_test();
    let listing = listing(&tree.0, Policy::default(), &permit).unwrap();
    for (files, content, scope, occurrences) in [
        ("", "need", ContentScope::Line, false),
        ("alpha", "needle", ContentScope::Line, true),
        ("", "needle !missing", ContentScope::File, false),
    ] {
        let files = Query::parse(files);
        let content = Query::parse(content);
        let retained = search_retained(
            &tree.0,
            Retained {
                listing: &listing,
                narrowed: None,
            },
            &files,
            &content,
            scope,
            occurrences,
            &permit,
        )
        .unwrap();
        let fresh = search_with_limits(
            &tree.0,
            Policy::default(),
            &files,
            &content,
            scope,
            &permit,
            Limits {
                occurrences,
                ..Limits::default()
            },
        )
        .unwrap();
        let identities = |facts: &ContentFacts| {
            facts
                .matches
                .iter()
                .map(|hit| {
                    (
                        hit.path.clone(),
                        hit.byte,
                        hit.line,
                        hit.extract.clone(),
                        hit.extract_highlights.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(identities(&retained), identities(&fresh));
        assert_eq!(retained.partial, fresh.partial);
    }
    let truncated = listing_with_limit(&tree.0, Policy::default(), 8, &permit).unwrap();
    let partial = search_retained(
        &tree.0,
        Retained {
            listing: &truncated,
            narrowed: None,
        },
        &Query::parse(""),
        &Query::parse("!missing"),
        ContentScope::Line,
        false,
        &permit,
    )
    .unwrap();
    assert!(
        partial.partial,
        "a bounded listing stays partial across queries"
    );
    tree.file("new.rs", "needle here\n");
    let retained = search_retained(
        &tree.0,
        Retained {
            listing: &listing,
            narrowed: None,
        },
        &Query::parse(""),
        &Query::parse("needle"),
        ContentScope::Line,
        false,
        &permit,
    )
    .unwrap();
    assert!(
        !retained
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("new.rs"))
    );
    assert!(
        tree.search("needle")
            .matches
            .iter()
            .any(|hit| hit.path.ends_with("new.rs"))
    );
}

#[test]
fn refined_search_matches_a_fresh_one_only_from_a_result_within_every_bound() {
    let tree = Tree::new();
    tree.file("a.txt", "needle one\n");
    tree.file("b.txt", "needle two\n");
    tree.file("c.txt", "other text\n");
    // Skipped before reading: the base and every refined search report it.
    tree.file("d.txt", vec![b'n'; Limits::default().file_bytes + 1]);
    let permit = WorkerPermit::for_test();
    let files = Query::parse("");
    let with = |limits: Limits| {
        search_with_limits(
            &tree.0,
            Policy::default(),
            &files,
            &Query::parse("needle"),
            ContentScope::Line,
            &permit,
            limits,
        )
        .unwrap()
    };
    let base = with(Limits::default());
    assert!(base.refinable && base.partial);
    assert_eq!(base.matches.len(), 2);
    assert_eq!(base.skipped, [PathBuf::from("d.txt")]);
    // Complete results that a fresh refining scan could still cut short: the
    // listed domain reaches the verified byte bound although the prefiltered
    // files do not, or the matching files reach the match bound.
    let domain = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|name| fs::metadata(tree.0.join(name)).unwrap().len() as usize)
        .sum::<usize>();
    for limits in [
        Limits {
            verified_bytes: domain,
            ..Limits::default()
        },
        Limits {
            matches: 2,
            ..Limits::default()
        },
    ] {
        let bounded = with(limits);
        assert!(bounded.skipped_files == 1 && bounded.matches.len() == 2);
        assert!(!bounded.refinable);
    }

    let listing = listing(&tree.0, Policy::default(), &permit).unwrap();
    let query = Query::parse("needle on");
    let fresh = search_retained(
        &tree.0,
        Retained {
            listing: &listing,
            narrowed: None,
        },
        &files,
        &query,
        ContentScope::Line,
        false,
        &permit,
    )
    .unwrap();
    let narrowed = base
        .matches
        .iter()
        .map(|hit| hit.path.strip_prefix(&tree.0).unwrap().to_owned())
        .chain(base.skipped.iter().cloned())
        .collect();
    let refined = search_retained(
        &tree.0,
        Retained {
            listing: &listing,
            narrowed: Some(narrowed),
        },
        &files,
        &query,
        ContentScope::Line,
        false,
        &permit,
    )
    .unwrap();
    let hits = |facts: &ContentFacts| {
        facts
            .matches
            .iter()
            .map(|hit| (hit.path.clone(), hit.byte, hit.extract.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(hits(&refined), hits(&fresh));
    assert_eq!(hits(&fresh).len(), 1);
    for facts in [&fresh, &refined] {
        assert_eq!((facts.partial, facts.skipped_files), (true, 1));
        assert!(facts.refinable);
    }
    assert_eq!((fresh.domain_files, refined.domain_files), (3, 2));
}
