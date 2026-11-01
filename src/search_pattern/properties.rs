use super::{syntax::Query, Candidate, OccurrenceScratch, Orderless, QueryOptions};
use proptest::prelude::*;

#[test]
fn refinement_rejects_widening_and_recognizes_parsed_conditions() {
    let options = QueryOptions::default();
    let refines =
        |new: &str, old: &str| Query::parse(new).refines(&Query::parse(old), options, options);
    for (new, old) in [
        ("food", "foo"),
        ("other foo", "foo"),
        ("foo | bar", "foo | bar | baz"),
        ("~food", "~foo"),
        (",food", ",foo"),
        ("=food", "=foo"),
        ("&food", "&foo"),
        ("foo !bar", "foo"),
    ] {
        assert!(refines(new, old), "{new:?} should refine {old:?}");
    }
    for (new, old) in [
        ("!food", "!foo"),
        ("foo | bar", "foo"),
        ("a.*", "a."),
        ("a[bc]", "a[b"),
        ("foo$x", "foo$"),
        ("'ab'", "'ab"),
        ("/foo/i", "/foo/"),
        (r"a\b", r"a\"),
        ("&foo", "foo"),
    ] {
        assert!(!refines(new, old), "{new:?} must not refine {old:?}");
    }
    for (new, old, witness) in [
        ("!food", "!foo", "foo"),
        ("foo | bar", "foo", "bar"),
        ("a.*", "a.", "a"),
        ("a[bc]", "a[b", "ac"),
        ("foo$x", "foo$", "foo$x"),
        ("/foo/i", "/foo/", "FOO"),
        (r"a\b", r"a\", "ab"),
    ] {
        assert!(Orderless::new(new).matches(witness));
        assert!(!Orderless::new(old).matches(witness));
    }
    assert!(!Query::parse("food").refines(&Query::parse("foo"), QueryOptions::PATH, options,));
}

#[test]
fn smart_case_is_per_predicate_and_unicode_aware() {
    for (query, yes, no) in [
        ("Foo bar", "BAR Foo", "bar foo"),
        ("foo Bar", "FOO Bar", "foo BAR"),
        ("Élan café", "CAFÉ Élan", "café élan"),
        ("~Ff", "Find-file", "find-file"),
        (",Ff", "Find-file", "find-file"),
        ("!Foo", "foo", "Foo"),
    ] {
        assert!(Orderless::new(query).matches(yes), "{query} / {yes}");
        assert!(!Orderless::new(query).matches(no), "{query} / {no}");
    }
    assert!(!Orderless::new("&Foo").matches(Candidate {
        text: "x",
        annotation: Some("foo")
    }));
}

#[test]
fn literal_aliases_boundaries_and_anchors() {
    for literal in ["'foo.*", "=foo.*"] {
        assert!(Orderless::new(literal).matches("foo.*"));
        assert!(!Orderless::new(literal).matches("fooooo"));
    }
    assert!(Orderless::new("'foo'").matches("a foo!"));
    assert!(!Orderless::new("'foo'").matches("food"));
    assert!(Orderless::new("=foo'").matches("foo'"));
    assert!(!Orderless::new("=foo'").matches("foo"));
    assert!(Orderless::new("^foo$").matches("FOO"));
    assert!(!Orderless::new("^foo$").matches("xfoo"));
    assert!(Orderless::new("foo$").matches("xFOO"));
    assert!(!Orderless::new("foo$").matches("foox"));
}

#[test]
fn simple_regex_union_and_explicit_complex_regex() {
    for query in ["f.*o", "f.?o", "f.o", "[abc]", "[a-z]", "[^abc]"] {
        assert!(
            Orderless::new(query).matches(query),
            "literal alternative {query}"
        );
    }
    assert!(Orderless::new("f.*o").matches("fo"));
    assert!(Orderless::new("f.*o").matches("f你好o"));
    assert!(Orderless::new("f.?o").matches("fo"));
    assert!(Orderless::new("f.?o").matches("f你o"));
    assert!(!Orderless::new("f.?o").matches("f你好o"));
    assert!(Orderless::new("[^abc]").matches("你"));
    assert!(!Orderless::new("[^abc]").matches("ABC"));
    assert!(Orderless::new("[A-C]").matches("B"));
    assert!(!Orderless::new("[A-C]").matches("b"));
    assert!(!Orderless::new("f(o)o").matches("foo"));
    assert!(Orderless::new("/f(o)o/").matches("foo"));
    assert!(Orderless::new("[abc").matches("[abc"));
    assert!(Orderless::new(r"f\.o").matches("f.o"));
    assert!(!Orderless::new(r"f\.o").matches("foo"));
    assert!(Orderless::new("/FOO/i").matches("foo"));
    assert!(!Orderless::new("/foo/").matches("FOO"));
    assert!(Orderless::new("/^foo$/m").matches("bar\nfoo\nbaz"));
    assert!(Orderless::new("/foo.bar/s").matches("foo\nbar"));
    assert!(Orderless::new("/foo bar/x").matches("foobar"));
    assert!(Orderless::new(r"/foo\/bar/").matches("foo/bar"));
    assert!(Orderless::new("//").matches("http://host"));
    assert!(Orderless::new("/foo").matches("/foo"));
    assert!(Orderless::new("/foo bar").matches("bar /foo"));
    assert!(!Orderless::new("/foo bar").matches("/foo"));
    assert!(Orderless::new("/ foo /").matches("/ foo /"));
    assert!(Orderless::new("/ foo /").errors().is_empty());
    assert!(Orderless::new("//foo").matches("//foo"));
    assert!(Orderless::new("//foo").errors().is_empty());
    for bad in ["/foo/g", "/(/", "!/foo/g"] {
        let query = Orderless::new(bad);
        assert!(!query.errors().is_empty());
        assert!(!query.matches("anything"));
    }
}

#[test]
fn or_groups_and_escaped_operator_literals() {
    let query = Orderless::new("foo | bar baz");
    assert!(query.matches("bar baz"));
    assert!(query.matches("baz foo"));
    assert!(!query.matches("bar"));
    assert!(!query.matches("foo"));
    assert!(Orderless::new("foo|bar").matches("bar"));
    assert!(Orderless::new(r"foo\ bar").matches("foo bar"));
    assert!(Orderless::new(r"foo\|bar").matches("foo|bar"));
    assert!(!Orderless::new(r"foo\|bar").matches("bar"));
    assert!(Orderless::new(r"\!foo").matches("!foo"));
    assert!(Orderless::new("foo~").matches("foo~"));
    assert!(!Orderless::new("foo~").matches("foo"));
    assert!(Orderless::new("%foo").matches("%foo"));
    assert!(!Orderless::new("%foo").matches("foo"));
}

#[test]
fn contextual_options_only_broaden_bare_terms() {
    let options = QueryOptions {
        word_prefixes: true,
        fuzzy: true,
    };
    assert!(Orderless::with_options("fo-ba", options).matches("foo-bar"));
    assert!(Orderless::with_options("ffl", options).matches("find-file"));
    for explicit in ["=ffl", "'ffl", "/ffl/"] {
        assert!(!Orderless::with_options(explicit, options).matches("find-file"));
    }
}

#[test]
fn warm_matching_highlights_and_occurrences_do_not_allocate() {
    for query in [
        "Foo bar",
        "f.*o",
        "/f(o)o/",
        "~fl",
        ",ff",
        "foo | bar",
        "'foo'",
        "^foo",
        "foo$",
        "&foo !bad",
    ] {
        let matcher = Orderless::new(query);
        let text = "Foo bar foo find-file";
        let mut scratch = OccurrenceScratch::default();
        let mut ranges = Vec::with_capacity(128);
        for _ in 0..3 {
            matcher.matches(text);
            matcher.occurrences_into(text, &mut scratch);
            matcher.ranges_into(text, 0, &mut ranges);
            ranges.clear();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                std::hint::black_box(matcher.matches(text));
                matcher.occurrences_into(text, &mut scratch);
                matcher.ranges_into(text, 0, &mut ranges);
                ranges.clear();
            }
        });
        assert_eq!(allocations, 0, "{query}");
    }
}

#[test]
fn unicode_folding_and_punctuation_boundaries_agree() {
    for (needle, candidate, expected) in [
        ("σ", "ς", true),
        ("s", "ſ", true),
        ("k", "K", true),
        ("i", "İ", false),
    ] {
        for query in [
            format!("={needle}"),
            format!("~{needle}"),
            format!(",{needle}"),
            format!("^{needle}$"),
            format!("/{needle}/i"),
        ] {
            assert_eq!(
                Orderless::new(&query).matches(candidate),
                expected,
                "{query} / {candidate}"
            );
        }
    }
    for query in ["'C++'", "'[x]'"] {
        let needle = &query[1..query.len() - 1];
        assert!(Orderless::new(query).matches(needle));
        assert!(!Orderless::new(query).matches(format!("a{needle}").as_str()));
        assert!(!Orderless::new(query).matches(format!("{needle}你").as_str()));
    }
    assert!(!Orderless::new("'foo'").matches("foo\u{301}"));
    assert_eq!(
        Orderless::new("'foo'").ranges(".foo.foo."),
        vec![(1, 4), (5, 8)]
    );
}

#[test]
fn wrapper_nesting_is_bounded_before_compilation_or_drop() {
    let accepted = Orderless::new(&format!("{}foo", "!".repeat(64)));
    assert!(accepted.errors().is_empty());
    assert!(accepted.matches("foo"));
    for count in [65, 100_000] {
        let rejected = Orderless::new(&format!("{}foo", "!".repeat(count)));
        assert_eq!(rejected.errors().len(), 1);
        assert!(!rejected.matches("foo"));
    }
}

#[test]
fn plain_ascii_compile_allocations_depend_on_terms_not_characters() {
    Orderless::new("warm"); // Initialize the shared ASCII Unicode equivalence cache.
    for forced in [false, true] {
        let short = if forced {
            "=abcdef".to_owned()
        } else {
            "abcdef".to_owned()
        };
        let long = if forced {
            format!("={}", "abcdef".repeat(1024))
        } else {
            "abcdef".repeat(1024)
        };
        let (_, short_count) =
            crate::alloc_count::count_allocations(|| std::hint::black_box(Orderless::new(&short)));
        let (_, long_count) =
            crate::alloc_count::count_allocations(|| std::hint::black_box(Orderless::new(&long)));
        assert_eq!(
            long_count, short_count,
            "forced={forced}: query length must not add per-character allocations"
        );
        assert!(long_count <= 16, "forced={forced}: {long_count}");
    }
    for text in ["plain", "abcdef", "long\\escaped"] {
        let (_, count) =
            crate::alloc_count::count_allocations(|| super::syntax::simple_regex(text));
        assert_eq!(count, 0, "{text}");
    }
}

#[derive(Clone, Debug)]
enum Edit {
    Type(char),
    Backspace,
    Clear,
}

fn edits() -> impl Strategy<Value = Vec<Edit>> {
    proptest::collection::vec(
        prop_oneof![
            7 => prop_oneof![Just('a'),Just('A'),Just('你'),Just('σ'),Just(' '),Just('!'),Just('&'),Just('/'),Just('\\'),Just('['),Just(']'),Just('|'),Just('.'),Just('*'),Just('\'')].prop_map(Edit::Type),
            2 => Just(Edit::Backspace),
            1 => Just(Edit::Clear),
        ],
        0..40,
    )
}

fn atom() -> impl Strategy<Value = String> {
    ("[a-zA-Z]{1,5}", 0u8..12, any::<bool>()).prop_map(|(word, kind, negated)| {
        let atom = match kind {
            0 => word,
            1 => format!("={word}"),
            2 => format!("'{word}'"),
            3 => format!("^{word}"),
            4 => format!("{word}$"),
            5 => format!("^{word}$"),
            6 => format!("~{word}"),
            7 => format!(",{word}"),
            8 => format!("&{word}"),
            9 => format!("/{word}.*\\/x/i"),
            10 => format!("{word}.?[a-z]"),
            _ => format!("&~{word}"),
        };
        if negated {
            format!("!{atom}")
        } else {
            atom
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]
    #[test]
    fn parsed_refinement_implies_actual_match_for_edits_at_each_cursor(
        old in proptest::collection::vec(prop_oneof![Just('a'), Just('B'), Just('é'), Just(' '), Just('|'), Just('!'), Just('&'), Just('='), Just('\''), Just('~'), Just(','), Just('^'), Just('$'), Just('.'), Just('*'), Just('['), Just(']'), Just('/'), Just('\\'), Just('#')], 0..14),
        inserted in prop_oneof![Just('a'), Just('B'), Just(' '), Just('|'), Just('!'), Just('&'), Just('='), Just('\''), Just('~'), Just(','), Just('^'), Just('$'), Just('.'), Just('*'), Just('['), Just(']'), Just('/'), Just('\\'), Just('#')],
        text in "[a-zA-Z #./]{0,24}",
        annotation in proptest::option::of("[a-zA-Z #./]{0,24}"),
    ) {
        let old: String = old.into_iter().collect();
        let parsed_old = Query::parse(&old);
        for at in old.char_indices().map(|(at, _)| at).chain(std::iter::once(old.len())) {
            let mut new = old.clone();
            new.insert(at, inserted);
            let parsed_new = Query::parse(&new);
            for word_prefixes in [false, true] {
                for fuzzy in [false, true] {
                    let options = QueryOptions { word_prefixes, fuzzy };
                    for (before_query, after_query, before_text, after_text) in [
                        (&parsed_old, &parsed_new, &old, &new),
                        (&parsed_new, &parsed_old, &new, &old),
                    ] {
                        if after_query.refines(before_query, options, options) {
                            let candidate = Candidate { text: &text, annotation: annotation.as_deref() };
                            let before = Orderless::from_query(before_query, options);
                            let after = Orderless::from_query(after_query, options);
                            prop_assert!(!after.matches(candidate) || before.matches(candidate),
                                "{after_text:?} implies {before_text:?}, but matches {text:?} with {annotation:?}, options {options:?}");
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn typing_prefixes_are_total_and_ranges_keep_unicode_coordinates(
        query in proptest::collection::vec(prop_oneof![Just('a'), Just('A'), Just('é'), Just('你'), Just(' '), Just('/'), Just('\\'), Just('['), Just(']'), Just('.'), Just('*'), Just('?'), Just('|'), Just('!'), Just('&'), Just('\''), Just('='), Just('^'), Just('$'), Just('~'), Just(',')], 0..28),
        candidate in proptest::collection::vec(any::<char>(), 0..36),
    ) {
        let candidate: String = candidate.into_iter().collect();
        let query: String = query.into_iter().collect();
        for end in query.char_indices().map(|(at, _)| at).chain(std::iter::once(query.len())) {
            let prefix = &query[..end];
            prop_assert_eq!(Query::parse(prefix), Query::parse(prefix));
            let matcher = Orderless::new(prefix);
            prop_assert_eq!(matcher.matches(candidate.as_str()), Orderless::new(prefix).matches(candidate.as_str()));
            for (start, end) in matcher.ranges(&candidate) {
                prop_assert!(start <= end && end <= candidate.chars().count());
            }
            let mut scratch = OccurrenceScratch::default();
            let matched = matcher.occurrences_into(&candidate, &mut scratch);
            prop_assert_eq!(matched, matcher.matches(candidate.as_str()));
            for occurrence in scratch.occurrences {
                prop_assert!(candidate.is_char_boundary(occurrence.start));
                prop_assert!(candidate.is_char_boundary(occurrence.end));
                prop_assert!(occurrence.start < occurrence.end && occurrence.end <= candidate.len());
            }
        }
    }

    #[test]
    fn adding_a_literal_condition_cannot_broaden_matches(
        first in "[a-z]{1,8}", second in "[a-z]{1,8}", candidate in "[a-z ]{0,40}"
    ) {
        let first = format!("={first}");
        let both = format!("{first} ={second}");
        prop_assert!(!Orderless::new(&both).matches(candidate.as_str()) || Orderless::new(&first).matches(candidate.as_str()));
    }

    #[test]
    fn generated_and_or_case_and_alias_contract(
        first in "[a-z]{1,8}", second in "[a-z]{1,8}", candidate in "[a-zA-Z ]{0,40}"
    ) {
        let a = Orderless::new(&format!("={first}"));
        let b = Orderless::new(&format!("={second}"));
        let and = Orderless::new(&format!("={first} ={second}"));
        let or = Orderless::new(&format!("={first} | ={second}"));
        prop_assert_eq!(and.matches(candidate.as_str()), a.matches(candidate.as_str()) && b.matches(candidate.as_str()));
        prop_assert_eq!(or.matches(candidate.as_str()), a.matches(candidate.as_str()) || b.matches(candidate.as_str()));
        prop_assert_eq!(a.matches(candidate.as_str()), Orderless::new(&format!("'{first}")).matches(candidate.as_str()));
        let capital = format!("{}{}", first[..1].to_uppercase(), &first[1..]);
        prop_assert_eq!(Orderless::new(&format!("={capital}")).matches(candidate.as_str()), candidate.contains(&capital));
        prop_assert_eq!(and.matches(candidate.as_str()), Orderless::new(&format!("={second} ={first}")).matches(candidate.as_str()));
    }

    #[test]
    fn escaped_literals_roundtrip_and_aliases_agree(
        needle in proptest::collection::vec(prop_oneof![Just('a'), Just('A'), Just('é'), Just('你'), Just(' '), Just('/'), Just('\\'), Just('|'), Just('\''), Just('$'), Just('!'), Just('[')], 1..14),
    ) {
        let needle: String = needle.into_iter().collect();
        let escaped: String = needle.chars().flat_map(|c| ['\\', c]).collect();
        let equals = Orderless::new(&format!("={escaped}"));
        let quote = Orderless::new(&format!("'{escaped}"));
        prop_assert!(equals.matches(needle.as_str()));
        prop_assert!(quote.matches(needle.as_str()));
        prop_assert_eq!(equals.ranges(&needle), quote.ranges(&needle));
    }


    #[test]
    fn unicode_literal_and_full_anchor_share_case_folding(needle in any::<char>(), candidate in any::<char>()) {
        let needle: String = ['\\', needle].into_iter().collect();
        let candidate = candidate.to_string();
        let literal = Orderless::new(&format!("={needle}"));
        let full = Orderless::new(&format!("^{needle}$"));
        prop_assert_eq!(literal.matches(candidate.as_str()), full.matches(candidate.as_str()));
    }

    #[test]
    fn structured_query_groups_follow_boolean_algebra(
        groups in proptest::collection::vec(proptest::collection::vec(atom(), 1..4), 1..4),
        candidate in "[a-zA-Z ]{0,40}",
    ) {
        let query = groups.iter().map(|group| group.join(" | ")).collect::<Vec<_>>().join(" ");
        let expected = groups.iter().all(|group| group.iter().any(|term| Orderless::new(term).matches(candidate.as_str())));
        prop_assert_eq!(Orderless::new(&query).matches(candidate.as_str()), expected);
    }

    #[test]
    fn generated_edit_trajectories_preserve_parser_matcher_and_range_invariants(steps in edits(), candidate in ".{0,32}") {
        let mut query = String::new();
        let mut scratch = OccurrenceScratch::default();
        for step in steps {
            match step { Edit::Type(c) => query.push(c), Edit::Backspace => { query.pop(); }, Edit::Clear => query.clear() }
            prop_assert_eq!(Query::parse(&query), Query::parse(&query));
            let matcher = Orderless::new(&query);
            let matched = matcher.matches(candidate.as_str());
            prop_assert_eq!(matched, Orderless::new(&query).matches(candidate.as_str()));
            prop_assert_eq!(matcher.occurrences_into(&candidate, &mut scratch), matched);
            for (from, to) in matcher.ranges(&candidate) {
                prop_assert!(from <= to && to <= candidate.chars().count());
            }
            for seed in &scratch.occurrences {
                prop_assert!(candidate.is_char_boundary(seed.start) && candidate.is_char_boundary(seed.end));
                prop_assert!(seed.start < seed.end && seed.end <= candidate.len());
            }
        }
    }

}
