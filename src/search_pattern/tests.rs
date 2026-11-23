use super::{
    Candidate, MatchPrecedence, OccurrenceScratch, Orderless, PrecedenceScratch, QueryOptions,
};
use crate::alloc_count::count_allocations;

#[test]
fn positive_span_visitor_streams_utf8_multiline_and_zero_width_matches() {
    let mut spans = Vec::new();
    assert!(Orderless::new("'é").visit_positive_spans("é x é", |span| {
        spans.push(span);
        false
    }));
    assert_eq!(spans, [0..2, 5..7]);
    spans.clear();
    assert!(
        Orderless::new("/foo\\nbar/").visit_positive_spans("foo\nbar\n", |span| {
            spans.push(span);
            false
        })
    );
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0], 0..7);
    spans.clear();
    assert!(Orderless::new("/a*/").visit_positive_spans("x", |span| {
        spans.push(span);
        false
    }));
    assert_eq!(spans, [0..0, 1..1]);
    spans.clear();
    assert!(Orderless::new("!bad").visit_positive_spans("good", |span| {
        spans.push(span);
        false
    }));
    assert!(spans.is_empty());
    assert!(
        Orderless::new("foo !bad").visit_positive_spans("foo bad", |span| {
            spans.push(span);
            false
        })
    );
    assert!(spans.is_empty());
}

#[test]
fn positive_span_visitor_stops_without_allocating_a_dense_result_arena() {
    let text = "a".repeat(100_000);
    let query = Orderless::new("/a/ | 'z");
    query.visit_positive_spans(&text, |_| true);
    let (_, allocations) = count_allocations(|| {
        let mut hits = 0;
        assert!(!query.visit_positive_spans(&text, |_| {
            hits += 1;
            hits == 8
        }));
        assert_eq!(hits, 8);
    });
    assert_eq!(allocations, 0);
}

fn text(query: &str, text: &str) -> bool {
    Orderless::new(query).matches(text)
}

fn annotated(query: &str, text: &str, annotation: &str) -> bool {
    Orderless::new(query).matches(Candidate {
        text,
        annotation: Some(annotation),
    })
}

#[test]
fn components_match_in_any_order_by_literal_regexp_or_word_prefixes() {
    assert!(text("bar foo", "foo bar"));
    assert!(!text("zz xx", "xx yy TODO"));
    assert!(text("fo..b", "foo bar"));
    assert!(
        Orderless::with_options(
            "fo-ba",
            super::QueryOptions {
                word_prefixes: true,
                fuzzy: false
            }
        )
        .matches("foo-bar")
    );
    assert!(!text("fo-ba", "foo qux bar"));
    assert!(text("", "anything"));
    assert!(!text("FOO", "a foo"));
}

#[test]
fn invalid_regexp_still_matches_as_literal() {
    assert!(text("a(b", "xa(b"));
    assert!(!text("a(b", "xab"));
}

#[test]
fn a_lone_affix_is_ignored() {
    for affix in ["&", "!", "=", "^", ",", "~"] {
        assert!(text(affix, "anything"), "{affix}");
        assert!(text(&format!("foo {affix}"), "foo"), "{affix}");
        assert!(!text(&format!("bar {affix}"), "foo"), "{affix}");
    }
}

#[test]
fn not_excludes_candidates_matching_the_rest_at_either_end() {
    assert!(text("!tree", "find file"));
    assert!(!text("!tree", "tree find"));
    assert!(text("tree!", "a tree!"));
    assert!(text("f !tree", "find file"));
    assert!(!text("f !tree", "find tree"));
    // The rest is matched by the default styles.
    assert!(text("!fo..b", "foo bar"));
    assert!(!text("!/fo..b/", "foo bar"));
}

#[test]
fn equals_matches_literally_only() {
    assert!(text("=fo.b", "a fo.b"));
    assert!(!text("=fo.b", "foo bar"));
    assert!(text("fo.b=", "a fo.b="));
    // No word-prefix style either.
    assert!(!text("=fo-ba", "foo-bar"));
}

#[test]
fn caret_matches_a_prefix_of_the_candidate() {
    assert!(text("^src", "src/main.rs"));
    assert!(!text("^main", "src/main.rs"));
    assert!(text("src^", "src^/main.rs"));
    // Rows of a document carry a margin.
    assert!(!text("^src", "  src/main.rs"));
    assert!(!text("^main", "  src/main.rs"));
    assert!(text("^src ^src", "src/a"));
}

#[test]
fn comma_matches_initials_of_words_in_order() {
    assert!(text(",ff", "find-file"));
    assert!(text(",ff", "Find File"));
    assert!(!text(",fx", "find-file"));
    assert!(!text(",ii", "find-file"));
    // Only word starts count: "ile" is inside a word.
    assert!(!text(",fi", "food"));
    assert!(text(",fi", "food item"));
    // In order.
    assert!(!text(",fo", "objective foo"));
}

#[test]
fn tilde_matches_characters_in_order_with_gaps() {
    assert!(text("~ffl", "find-file"));
    assert!(text("~ffl", "FIND-FILE"));
    assert!(!text("~lff", "find-file"));
    assert!(!text("~fz", "find-file"));
    // Not a substring style: the default ones would refuse it.
    assert!(!text("ffl", "find-file"));
}

#[test]
fn ampersand_matches_only_the_annotation() {
    assert!(annotated(
        "file &project",
        "find-file",
        "Open a project file"
    ));
    assert!(!annotated("file &project", "find-file", "Open a file"));
    assert!(annotated("&project", "x", "a project"));
    assert!(annotated("&project", "x", "a project"));
    // Text components never look at the annotation.
    assert!(!annotated("project", "find-file", "Open a project file"));
    assert!(!annotated("&find", "find-file", "Open a file"));
    // Annotation components use the same styles and affixes.
    assert!(annotated("&,opf", "x", "Open project file"));
    assert!(annotated("&!zzz", "x", "Open a file"));
    assert!(!annotated("&!open", "x", "Open a file"));
    assert!(!annotated("!&project", "x", "a project"));
    assert!(annotated("!&project", "x", "a file"));
}

#[test]
fn a_candidate_without_an_annotation_ignores_annotation_components() {
    assert!(Orderless::new("foo &zzz").matches("foo"));
}

#[test]
fn highlights_cover_each_matching_component() {
    let matcher = Orderless::new("TODO x. yy");
    assert_eq!(matcher.ranges("xx yy TODO").len(), 3);
    assert_eq!(Orderless::new("o").ranges("foo"), vec![(1, 3)]);
    assert_eq!(Orderless::new("o").ranges("fo o"), vec![(1, 2), (3, 4)]);
    assert_eq!(Orderless::new("^fo").ranges("foo fo"), vec![(0, 2)]);
    assert_eq!(
        Orderless::new(",ff").ranges("find-file"),
        vec![(0, 1), (5, 6)]
    );
    assert_eq!(
        Orderless::new("~ffe").ranges("find-file"),
        vec![(0, 1), (5, 6), (8, 9)]
    );

    assert_eq!(
        Orderless::with_options(
            "fo-ba",
            super::QueryOptions {
                word_prefixes: true,
                fuzzy: false
            }
        )
        .ranges("foo-bar"),
        vec![(0, 2), (3, 6)]
    );
    // Exclusions and annotations highlight nothing.
    assert!(Orderless::new("!zz &yy").ranges("foo").is_empty());
    // A component that matches elsewhere does not hide the others.
    assert_eq!(Orderless::new("foo zzz").ranges("foo"), vec![(0, 3)]);
}

#[test]
fn the_ascii_path_agrees_with_the_character_path() {
    use super::{Fold, Literal};
    let texts = [
        "",
        "a",
        "Find-File and find file",
        "  src/main.rs",
        "aaaa",
        "handler_123 Handler_456",
        "x",
    ];
    for needle in ["a", "aa", "find", "FILE", "src", "handler_", "zz", "x"] {
        for anchored in [false, true] {
            let literal = Literal::new(needle, Fold::Case, anchored);
            assert!(literal.ascii.is_some());
            for text in texts {
                let (mut fast, mut slow) = (Vec::new(), Vec::new());
                let found_fast = literal.search(text, Some(&mut fast), true);
                let found_slow = literal.search_chars(text, Some(&mut slow), true);
                assert_eq!(found_fast, found_slow, "{needle} in {text:?}");
                assert_eq!(fast, slow, "{needle} in {text:?}");
                assert_eq!(literal.search(text, None, true), found_fast);
            }
        }
    }
}

#[test]
fn offsets_shift_the_ranges() {
    assert_eq!(Orderless::new("fo").ranges_from("foo", 4), vec![(4, 6)]);
}

#[test]
fn occurrences_keep_adjacent_matches_and_deduplicate_components() {
    let matcher = Orderless::new("aa");
    let mut scratch = OccurrenceScratch::default();
    matcher.occurrences_into("aaaa", &mut scratch);
    let spans = |scratch: &OccurrenceScratch| {
        scratch
            .occurrences
            .iter()
            .map(|item| (item.start, item.end))
            .collect::<Vec<_>>()
    };
    assert_eq!(spans(&scratch), [(0, 2), (2, 4)]);
    assert_eq!(matcher.ranges("aaaa"), [(0, 4)]);

    Orderless::new("aa aa").occurrences_into("aaaa", &mut scratch);
    assert_eq!(spans(&scratch), [(0, 2), (2, 4)]);

    Orderless::new("~ffe").occurrences_into("find-file", &mut scratch);
    assert_eq!(spans(&scratch), [(0, 9)]);
    Orderless::new(",ff").occurrences_into("find-file", &mut scratch);
    assert_eq!(spans(&scratch), [(0, 6)]);
    Orderless::new("/f(o)o/").occurrences_into("foo foo", &mut scratch);
    assert_eq!(spans(&scratch), [(0, 3), (4, 7)]);
    let first = scratch.occurrences[0];
    assert_eq!(
        &scratch.paints[first.paint_start..first.paint_end],
        &[(1, 2)]
    );
}

#[test]
fn disjoint_occurrence_paints_keep_the_selected_component_identity() {
    let mut scratch = OccurrenceScratch::default();
    Orderless::new("~fl xyz").occurrences_into("f xyz l", &mut scratch);
    assert_eq!(scratch.occurrences.len(), 2);
    let flex = scratch.occurrences[0];
    assert_eq!((flex.start, flex.end), (0, 7));
    assert_eq!(
        &scratch.paints[flex.paint_start..flex.paint_end],
        &[(0, 1), (6, 7)]
    );
    let word = scratch.occurrences[1];
    assert_eq!((word.start, word.end), (2, 5));
    assert_eq!(&scratch.paints[word.paint_start..word.paint_end], &[(2, 5)]);
}

#[test]
fn regex_occurrences_fallback_for_unmatched_groups_and_keep_empty_capture_stops() {
    let mut scratch = OccurrenceScratch::default();
    let optional = Orderless::new("/foo(bar)?/");
    assert!(optional.occurrences_into("foo foo", &mut scratch));
    assert_eq!(
        scratch
            .occurrences
            .iter()
            .map(|item| (item.start, item.end))
            .collect::<Vec<_>>(),
        [(0, 3), (4, 7)]
    );
    assert_eq!(
        scratch.paints,
        [(0, 3), (4, 7)],
        "no participating capture falls back to the whole regexp match"
    );

    assert!(Orderless::new("/a()/").occurrences_into("a a", &mut scratch));
    assert_eq!(scratch.occurrences.len(), 2);
    assert!(scratch.paints.is_empty());
}

#[test]
fn literals_fold_unicode_case() {
    assert!(Orderless::new("i").ranges("İstanbul").is_empty());
    assert_eq!(Orderless::new("σ").ranges("ςΣσ"), vec![(0, 3)]);
}

#[test]
fn evaluation_classifies_each_reached_text_once() {
    use super::TextFacts;

    let matcher = Orderless::new("foo bar &baz &qux");
    let text = TextFacts::new("foo bar");
    let annotation = TextFacts::new("baz qux");
    assert!(matcher.matches_facts(&text, Some(&annotation)));
    assert_eq!(text.classifications.get(), 1);
    assert_eq!(annotation.classifications.get(), 1);

    let text = TextFacts::new("foo bar");
    let annotation = TextFacts::new("báz qux");
    assert!(!matcher.matches_facts(&text, Some(&annotation)));
    assert_eq!(text.classifications.get(), 1);
    assert_eq!(annotation.classifications.get(), 1);

    let range_facts = TextFacts::new("foo bar");
    let mut ranges = Vec::new();
    for component in &matcher.components {
        component.ranges(&range_facts, &mut ranges, true);
    }
    assert_eq!(ranges, vec![(0, 3), (4, 7)]);
    assert_eq!(range_facts.classifications.get(), 1);

    let text = TextFacts::new("foo");
    let annotation = TextFacts::new("baz");
    assert!(!Orderless::new("/missing/ &baz").matches_facts(&text, Some(&annotation)));
    assert_eq!(text.classifications.get(), 0);
    assert_eq!(annotation.classifications.get(), 0);
}

#[test]
fn match_precedence_prefers_disjoint_positive_terms_across_styles() {
    use super::{PrecedenceScratch, QueryOptions};

    let mut scratch = PrecedenceScratch::default();

    // Single positive component (including with negation) takes the fast path.
    assert!(!Orderless::new("").has_multiple_positive_components());
    assert!(!Orderless::new("config").has_multiple_positive_components());
    assert!(!Orderless::new("!bar").has_multiple_positive_components());
    assert!(!Orderless::new("config !bar").has_multiple_positive_components());
    assert!(!Orderless::new("conf|cfg").has_multiple_positive_components());

    // Overlapping `conf` + `config` vs distinct occurrences.
    let matcher = Orderless::with_options("conf sway config", QueryOptions::PATH);
    assert!(matcher.has_multiple_positive_components());
    let collapsed = matcher.match_precedence_into("dot_config/sway/", &mut scratch);
    let distinct = matcher.match_precedence_into("dot_config/sway/config", &mut scratch);
    assert_eq!(collapsed.disjoint_terms, 2);
    assert_eq!(distinct.disjoint_terms, 3);
    assert!(distinct > collapsed);

    // Duplicate terms and adjacent non-merged occurrences.
    let dup = Orderless::with_options("config config", QueryOptions::PATH);
    assert_eq!(
        dup.match_precedence_into("dot_config/sway/", &mut scratch)
            .disjoint_terms,
        1
    );
    assert_eq!(
        dup.match_precedence_into("dot_config/sway/config", &mut scratch)
            .disjoint_terms,
        2
    );
    assert_eq!(
        dup.match_precedence_into("configconfig", &mut scratch)
            .disjoint_terms,
        2
    );

    // Negation does not inflate positive component count.
    let negated = Orderless::with_options("conf sway !bar", QueryOptions::PATH);
    assert!(negated.has_multiple_positive_components());
    assert_eq!(
        negated
            .match_precedence_into("dot_config/sway/config", &mut scratch)
            .disjoint_terms,
        2
    );

    // OR group counts as one positive component using matching alternatives.
    let or_group = Orderless::with_options("conf|cfg sway config", QueryOptions::PATH);
    assert!(or_group.has_multiple_positive_components());
    assert_eq!(
        or_group
            .match_precedence_into("dot_config/sway/", &mut scratch)
            .disjoint_terms,
        2
    );
    assert_eq!(
        or_group
            .match_precedence_into("dot_config/sway/config", &mut scratch)
            .disjoint_terms,
        3
    );

    // Regex (including capture groups), flex, and zero-width regexes.
    let regex_q = Orderless::with_options("/(conf)/ config", QueryOptions::PATH);
    assert_eq!(
        regex_q
            .match_precedence_into("dot_config/", &mut scratch)
            .disjoint_terms,
        1
    );
    assert_eq!(
        regex_q
            .match_precedence_into("dot_config/config", &mut scratch)
            .disjoint_terms,
        2
    );
    let flex_q = Orderless::with_options("~cfg config", QueryOptions::PATH);
    assert_eq!(
        flex_q
            .match_precedence_into("config", &mut scratch)
            .disjoint_terms,
        1
    );
    assert_eq!(
        flex_q
            .match_precedence_into("c_f_g/config", &mut scratch)
            .disjoint_terms,
        2
    );
    let zero_width = Orderless::with_options("/^/ config", QueryOptions::PATH);
    assert_eq!(
        zero_width
            .match_precedence_into("config", &mut scratch)
            .disjoint_terms,
        2
    );

    // Non-ASCII paths compute character spans consistently across literal & regex.
    let unicode = Orderless::with_options("/café/ café", QueryOptions::PATH);
    assert_eq!(
        unicode
            .match_precedence_into("über/café", &mut scratch)
            .disjoint_terms,
        1
    );
    assert_eq!(
        unicode
            .match_precedence_into("café/café", &mut scratch)
            .disjoint_terms,
        2
    );
}

#[test]
fn ordered_chains_match_and_paint_selected_occurrences() {
    for (query, yes, no) in [
        ("a > b", "ab", "ba"),
        ("aa > aa", "aaaa", "aaa"),
        ("x a > b", "abx", "bax"),
        ("a | b > c", "bc", "cb"),
        ("a > b | c", "ac", "ca"),
        ("x > /a.*b|x/ > b", "x a x b", "x b"),
        ("a > ,ff", "a find-file", "find-file a"),
        ("a > ~fb", "a f--b", "f--b a"),
        ("x > 'foo'", "x foo!", "x food"),
    ] {
        assert!(text(query, yes), "{query:?} / {yes:?}");
        assert!(!text(query, no), "{query:?} / {no:?}");
    }
    for literal in [r"\>", "=>", "/a>b/", "a->b", "Vec<T>", "x>0"] {
        assert!(text(
            literal,
            if literal == r"\>" || literal == "=>" {
                ">"
            } else if literal == "/a>b/" {
                "a>b"
            } else {
                literal
            }
        ));
    }
    assert!(text("conf > ", "conf"));
    assert!(Orderless::new(" > a").errors().len() == 1);
    assert!(text("> a", "> a"));
    assert!(text("a >", "a >"));
    assert!(text("a > b !bad", "a b"));
    assert!(!text("a > b !bad", "a b bad"));
    assert!(Orderless::new("a > !b").errors().len() == 1);
    assert!(Orderless::new("a > &b").errors().len() == 1);
    assert!(!Orderless::new("a > > b").errors().is_empty());
    let query = Orderless::new("é > /f(o)o/");
    let candidate = "foo é foo foo";
    assert_eq!(query.first_positive_byte(candidate), Some(4));
    let mut spans = Vec::new();
    query.visit_positive_spans(candidate, |span| {
        spans.push(span);
        false
    });
    assert_eq!(spans, [4..6, 7..10]);
    spans.clear();
    query.visit_positive_paints(candidate, |span| {
        spans.push(span);
        false
    });
    assert_eq!(spans, [4..6, 8..9]);
    assert_eq!(query.ranges(candidate), [(4, 5), (7, 8)]);
}

#[test]
fn ordered_matches_allocate_nothing_when_warm() {
    let query = Orderless::new("alpha > beta");
    assert!(query.matches("alpha beta"));
    let (_, count) = count_allocations(|| {
        for _ in 0..100 {
            assert!(query.matches("alpha beta"));
        }
    });
    assert_eq!(count, 0);
}

#[test]
fn ordered_spans_drive_occurrences_clips_and_precedence() {
    let query = Orderless::new("a > b");
    let text = "b a b b";
    let mut scratch = OccurrenceScratch::default();
    assert!(query.occurrences_into(text, &mut scratch));
    assert_eq!(
        scratch
            .occurrences
            .iter()
            .map(|hit| (hit.start, hit.end))
            .collect::<Vec<_>>(),
        [(2, 3), (4, 5)]
    );
    let mut clipped = Vec::new();
    query.ranges_clipped_into(text, 3..6, &mut clipped);
    assert_eq!(clipped, [(1, 2)]);
    let mut precedence = PrecedenceScratch::default();
    assert_eq!(
        query
            .match_precedence_into(text, &mut precedence)
            .disjoint_terms,
        2
    );
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(
                query
                    .match_precedence_into(text, &mut precedence)
                    .disjoint_terms,
                2
            );
        }
    });
    assert_eq!(allocations, 0);
    assert!(!Orderless::new("x > /^foo/").matches("xfoo"));
    assert!(!Orderless::new("x > /\\bfoo/").matches("xfoo"));
    assert!(Orderless::new("a > aa").matches("aaa"));
}

#[test]
fn ordinary_query_matching_stays_allocation_free() {
    let query = Orderless::new("alpha beta");
    assert!(query.matches("alpha beta"));
    let (_, count) = count_allocations(|| {
        for _ in 0..100 {
            assert!(query.matches("alpha beta"));
        }
    });
    assert_eq!(count, 0);
}

#[test]
fn slash_precedence_breaks_disjoint_ties_without_changing_matches_or_paints() {
    let parent = "dot_config/sway/";
    let child = "dot_config/sway/config";
    for query in [
        "sway/ config",
        "=sway/ config",
        "'sway/ config",
        r"sway\/ config",
        "sway/ !foo config",
        "sway/ foo|config",
        "sway/ &note|config",
        "sway/ !absent|config",
        "sway/|unrelated config",
    ] {
        let matcher = Orderless::with_options(query, QueryOptions::PATH);
        let equivalent = Orderless::with_options(r"/sway\// config", QueryOptions::PATH);
        let mut scratch = PrecedenceScratch::default();
        assert!(matcher.matches(parent), "{query}");
        assert!(matcher.matches(child), "{query}");
        for text in [parent, child] {
            assert_eq!(
                matcher.ranges(text),
                equivalent.ranges(text),
                "{query}: {text}"
            );
        }
        let parent_rank = matcher.match_precedence_into(parent, &mut scratch);
        let child_rank = matcher.match_precedence_into(child, &mut scratch);
        assert_eq!(parent_rank.disjoint_terms, 2, "{query}");
        assert_eq!(child_rank.disjoint_terms, 2, "{query}");
        assert!(!parent_rank.ordered_match, "{query}");
        assert!(child_rank.ordered_match, "{query}");
        assert!(child_rank > parent_rank, "{query}");
        let (_, allocations) = count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(
                    matcher.match_precedence_into(child, &mut scratch),
                    child_rank
                );
            }
        });
        assert_eq!(allocations, 0, "{query}");
    }
}

#[test]
fn slash_preference_compiles_only_for_nonfinal_positive_directory_operands() {
    for (query, enabled) in [
        ("sway/", false),
        ("config sway/", false),
        ("sway/ config", true),
        (r"sway\/ config", true),
        ("=sway/ config", true),
        ("'sway/ config", true),
        ("'sway/' config", true),
        ("^sway/ config", true),
        ("sway/$ config", true),
        ("^sway/$ config", true),
        ("~sway/ config", true),
        (",sway/ config", true),
        ("/sway/ config", false),
        ("/sway\\// config", false),
        ("!sway/ config", false),
        ("&sway/ config", false),
        ("sway/ !bad &note", false),
        ("sway/|!bad", false),
        ("sway/|other config", true),
        ("!sway/|other config", false),
        ("sway/ !bad config", true),
        ("sway/ &note config", true),
        ("foo > sway/", false),
        ("foo > sway/ config", true),
        ("sway/ > config", true),
        ("conf sway/ > config", true),
        ("sway/ config > end", true),
        ("conf sway config", false),
    ] {
        let matcher = Orderless::new(query);
        assert!(
            matcher.errors().is_empty(),
            "{query}: {:?}",
            matcher.errors()
        );
        assert_eq!(matcher.precedence_order.is_some(), enabled, "{query}");
    }
}

#[test]
fn slash_preference_keeps_explicit_operands_in_source_order_and_spans_disjoint() {
    for (query, text, ordered) in [
        ("conf > sway/ config", "dot_config/sway/config", true),
        ("conf > sway/ config", "dot_config/sway/", false),
        ("conf sway/ > config", "sway/config/conf", false),
        ("sway/ config > end", "sway/config/end", true),
        ("sway/ config > end", "config/end/sway/", false),
        ("sway/ sway/", "sway/", false),
        ("sway/ sway/", "sway/sway/", true),
        ("sway/ /$/", "sway/", true),
        ("sway/ /config|on/", "sway/config", true),
        ("sway/ config", "config/sway/", false),
    ] {
        let matcher = Orderless::new(query);
        assert!(matcher.matches(text), "{query}: {text}");
        assert_eq!(
            matcher
                .match_precedence_into(text, &mut PrecedenceScratch::default())
                .ordered_match,
            ordered,
            "{query}: {text}"
        );
    }
    let matcher = Orderless::new("sway/ config");
    let mut scratch = PrecedenceScratch::default();
    let child = matcher.match_precedence_into("dot_config/sway/config", &mut scratch);
    assert!(
        MatchPrecedence {
            disjoint_terms: 3,
            ordered_match: false
        } > child
    );
}
