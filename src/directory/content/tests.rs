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
            "ov-content-{}-{}",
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
    assert_eq!(
        (
            beta.matches[0].line,
            beta.matches[0].column,
            beta.matches[0].byte
        ),
        (2, 1, 6)
    );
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
    assert!(negative
        .matches
        .iter()
        .all(|hit| hit.byte == 0 && hit.line == 1));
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
    assert_eq!((facts.matches[0].line, facts.matches[0].column), (1, 1));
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
    assert!(!facts
        .matches
        .iter()
        .any(|hit| hit.path.ends_with("empty.rs")));
    let crlf = tree.search("^Bar$");
    assert_eq!(crlf.matches.len(), 1);
    assert_eq!((crlf.matches[0].line, crlf.matches[0].byte), (2, 5));
    assert_eq!(crlf.matches[0].extract, "Bar");
    assert_eq!(crlf.matches[0].extract_highlights, vec![(0, 3)]);
    let mut binary = vec![b'x'; 9000];
    binary.extend_from_slice(b"\0tail");
    tree.file("late-nul.rs", binary);
    assert!(!tree
        .search("!absent")
        .matches
        .iter()
        .any(|hit| hit.path.ends_with("late-nul.rs")));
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
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), 1 + usize::from(raw_supported));
    if raw_supported {
        assert!(facts
            .matches
            .iter()
            .any(|hit| hit.path == tree.0.join(&raw)));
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
    assert!(!visible
        .matches
        .iter()
        .any(|hit| hit.path.ends_with("generated.rs")));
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
                assert!(first_match(text, &matcher, ContentScope::Line, &permit)
                    .unwrap()
                    .is_some());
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
fn unicode_locations_have_byte_and_character_coordinates() {
    let tree = Tree::new();
    tree.file("unicode.rs", "preamble\né界 Needle\n");
    let facts = tree.search("Needle");
    let hit = &facts.matches[0];
    assert_eq!((hit.line, hit.column, hit.byte), (2, 4, 15));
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
    assert_eq!(
        (
            facts.matches[0].byte,
            facts.matches[0].line,
            facts.matches[0].column
        ),
        (4, 2, 1)
    );
    assert!(facts.matches[0].extract.is_empty());
}

#[test]
fn bounded_batches_preserve_option_like_and_newline_filenames() {
    let tree = Tree::new();
    for index in 0..(BATCH_FILES + 1) {
        tree.file(format!("part/file-{index}.rs"), "needle");
    }
    tree.file("-option.rs", "needle");
    tree.file("new\nline.rs", "needle");
    let facts = tree.search("needle");
    assert!(!facts.partial);
    assert_eq!(facts.matches.len(), BATCH_FILES + 3);
    assert!(facts
        .matches
        .iter()
        .any(|hit| hit.path.ends_with("-option.rs")));
    assert!(facts
        .matches
        .iter()
        .any(|hit| hit.path.ends_with("new\nline.rs")));
}

#[test]
fn cancellation_is_checked_before_listing_or_loading() {
    let (send, receive) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("content-cancel-test", move |permit| {
        send.send(WorkerPermit::current().unwrap()).unwrap();
        while !permit.cancelled() {
            std::thread::yield_now();
        }
        Ok(())
    });
    let permit = receive.recv().unwrap();
    drop(job);
    let result = search(
        Path::new("/no-such-directory"),
        Policy::default(),
        &Query::parse(""),
        &Query::parse("needle"),
        ContentScope::Line,
        &permit,
    );
    assert!(result.is_err());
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
