use super::{
    Orderless, QueryOptions,
    syntax::{ContentQuery, DirectoryQuery, Query},
};
use crate::alloc_count::count_allocations;
use proptest::prelude::*;
use regex::Regex;

#[test]
fn file_implication_alone_does_not_identify_directory_content_scope() {
    let old = DirectoryQuery::parse("src");
    for source in ["src #", "src #needle"] {
        let new = DirectoryQuery::parse(source);
        assert!(
            new.files
                .refines(&old.files, QueryOptions::PATH, QueryOptions::PATH)
        );
        assert_ne!(new.content, old.content);
    }
    let escaped = DirectoryQuery::parse(r"src\#needle");
    assert_eq!(escaped.content, ContentQuery::Absent);
    assert!(
        !escaped
            .files
            .refines(&old.files, QueryOptions::PATH, QueryOptions::PATH)
    );
}

#[test]
fn file_content_states_preserve_lexical_syntax() {
    let absent = DirectoryQuery::parse("src rs");
    assert_eq!(absent.files, Query::parse("src rs"));
    assert_eq!(absent.content, ContentQuery::Absent);
    for source in ["src #", "src #  "] {
        assert_eq!(DirectoryQuery::parse(source).content, ContentQuery::Pending);
    }
    let query = DirectoryQuery::parse("src # Foo !bar");
    assert_eq!(query.file_source, "src ");
    assert_eq!(query.files, Query::parse("src "));
    assert_eq!(
        query.content,
        ContentQuery::Active(Query::parse(" Foo !bar"))
    );
    assert_eq!(DirectoryQuery::parse("# foo").files, Query::default());
    assert_eq!(
        DirectoryQuery::parse("foo # bar # baz").content,
        ContentQuery::Active(Query::parse(" bar # baz"))
    );
    for source in [
        r"src\#name # hit",
        "/[#]/ # hit",
        "[a#b] # hit",
        "[^#] # hit",
        "[[:punct:]#] # hit",
        "/foo#bar/i # hit",
        "!&/foo#bar/ # hit",
    ] {
        let query = DirectoryQuery::parse(source);
        let at = source.rfind(" #").unwrap();
        assert_eq!(query.file_source, source[..at + 1]);
        assert_eq!(query.content, ContentQuery::Active(Query::parse(" hit")));
    }
    assert_eq!(DirectoryQuery::parse("/foo#bar").file_source, "/foo");
    assert_eq!(DirectoryQuery::parse("[a#b").file_source, "[a");
    for source in [
        "=foo[bar # baz",
        "'foo[bar # baz",
        "^foo[bar # baz",
        "=[#] # baz",
    ] {
        let query = DirectoryQuery::parse(source);
        std::assert_matches!(query.content, ContentQuery::Active(_));
        assert_eq!(query.file_source, source.split('#').next().unwrap());
    }
    let escaped = DirectoryQuery::parse(r"foo\#bar");
    assert_eq!(escaped.content, ContentQuery::Absent);
    assert!(Orderless::from_query(&escaped.files, QueryOptions::default()).matches("foo#bar"));
}

#[test]
fn semicolon_separates_content_exactly_as_hash() {
    for (hash, semicolon) in [
        ("rs # impl Path", "rs ; impl Path"),
        ("src #", "src ;"),
        ("# foo", "; foo"),
        ("foo # bar # baz", "foo ; bar # baz"),
        ("/[#]/ # hit", "/[;]/ ; hit"),
        ("[a#b] # hit", "[a;b] ; hit"),
        ("/foo#bar/i # hit", "/foo;bar/i ; hit"),
        ("=foo[bar # baz", "=foo[bar ; baz"),
    ] {
        let hash = DirectoryQuery::parse(hash);
        let semicolon = DirectoryQuery::parse(semicolon);
        assert_eq!(semicolon.content, hash.content);
        assert_eq!(semicolon.file_source.replace(';', "#"), hash.file_source);
    }
    assert_eq!(
        DirectoryQuery::parse("rs ; a # b").content,
        ContentQuery::Active(Query::parse(" a # b"))
    );
    assert_eq!(
        DirectoryQuery::parse("rs # a ; b").content,
        ContentQuery::Active(Query::parse(" a ; b"))
    );
    let escaped = DirectoryQuery::parse(r"foo\;bar");
    assert_eq!(escaped.content, ContentQuery::Absent);
    assert!(Orderless::from_query(&escaped.files, QueryOptions::default()).matches("foo;bar"));
}

#[test]
fn prefilters_are_positive_mandatory_supersets() {
    for (query, text) in [
        ("Foo bar", "Foo BAR"),
        ("foo | bar", "BAR"),
        ("foo !bar", "FOO"),
        ("'C++'", "C++"),
        ("^foo$", "foo"),
        ("~foo", "f\n--O你o"),
        (",ff", "Find-file"),
        ("σ", "ς"),
        ("s", "ſ"),
        ("/foo/i", "FOO"),
        ("/foo bar/x", "foobar"),
        ("/(?x)foo # comment/", "foo"),
        ("/(?P<x>foo)/ | /(?P<x>bar)/", "bar"),
        ("/^foo$/", "foo"),
    ] {
        let matcher = Orderless::new(query);
        assert!(matcher.matches(text), "{query} / {text}");
        let pattern = matcher
            .rg_prefilter()
            .unwrap_or_else(|| panic!("missing prefilter: {query}"));
        let prefilter = Regex::new(&pattern).unwrap();
        assert!(prefilter.is_match(text), "{query} / {text} / {pattern}");
        assert!(
            prefilter.is_match(&format!("unrelated\n{text}\nelsewhere")),
            "line unit embedded in file: {query} / {pattern}"
        );
    }
    for query in [
        "",
        "!foo",
        "&foo",
        "foo | !bar",
        "foo | &bar",
        "/.*/s",
        ".?",
        "foo | ~",
        "/(/",
        "/foo/g",
    ] {
        assert!(Orderless::new(query).rg_prefilter().is_none(), "{query}");
    }
    assert!(Orderless::new("foo | !bar baz").rg_prefilter().is_some());
}

#[test]
fn first_positive_offsets_follow_actual_highlights_and_need_no_arena() {
    for (query, text, expected) in [
        ("foo", "你 foo foo", Some(4)),
        ("/f(o)o/", "你 foo foo", Some(5)),
        ("/(?:foo)(bar)?/", "你 foo foo", Some(4)),
        ("/a()/", "a a", Some(0)),
        ("/bar()/", "preamble\nbar", Some(9)),
        ("/$/", "preamble\nbar", Some(12)),
        ("~fl", "你 f---l", Some(4)),
        (",ff", "你 find-file", Some(4)),
        ("'foo'", "food foo", Some(5)),
        ("foo | bar", "bar foo", Some(0)),
        ("foo !bad", "bad foo", None),
        ("!bad", "foo", None),
        ("&foo", "anything", None),
        ("/[a-z]*/", "你 xyz", Some(0)),
    ] {
        assert_eq!(
            Orderless::new(query).first_positive_byte(text),
            expected,
            "{query} / {text}"
        );
    }
    let text = "foo ".repeat(1_000_000);
    for query in ["foo", "/f(o)o/", "~fo", ",f"] {
        let matcher = Orderless::new(query);
        matcher.first_positive_byte(&text);
        let (_, count) = count_allocations(|| {
            for _ in 0..10 {
                std::hint::black_box(matcher.first_positive_byte(&text));
            }
        });
        assert_eq!(count, 0, "{query}");
    }
}

#[test]
fn bounded_extract_ranges_retain_original_context() {
    let matcher = Orderless::new("foo bar$");
    let text = "foo bar\nbar";
    let mut out = Vec::with_capacity(64);
    matcher.ranges_clipped_into(text, 0..7, &mut out);
    assert_eq!(out, [(0, 3)]);
    matcher.ranges_clipped_into(text, 8..11, &mut out);
    assert_eq!(out, [(0, 3)]);
    let text = "你 food foo finder---file";
    let matcher = Orderless::new("'foo' ~ff");
    matcher.ranges_clipped_into(text, 2..14, &mut out);
    assert!(out.contains(&(5, 8)));
    let large = "你 foo ".repeat(600_000);
    let matcher = Orderless::new("/f(o)o/");
    let start = large.chars().count() - 120;
    matcher.ranges_clipped_into(&large, start..start + 120, &mut out);
    let (_, count) =
        count_allocations(|| matcher.ranges_clipped_into(&large, start..start + 120, &mut out));
    assert_eq!(count, 0);
    assert!(out.len() <= 120);
}

#[test]
fn prefilter_patterns_never_contain_nul_command_arguments() {
    for (query, candidate) in [("[^ab]", "x"), ("/[^ab]/", "x"), ("=\0", "\0")] {
        let pattern = Orderless::new(query).rg_prefilter().unwrap();
        assert!(!pattern.contains('\0'));
        assert!(Regex::new(&pattern).unwrap().is_match(candidate));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn generated_style_prefilters_accept_every_matching_unit(
        word in "[a-z]{1,7}", kind in 0u8..9, upper in any::<bool>()
    ) {
        let word = if upper { word.to_uppercase() } else { word };
        let (query, candidate) = match kind {
            0 => (format!("={word}"), format!("你 {word} ς")),
            1 => (format!("'{word}'"), format!("你 {word} ς")),
            2 => (format!("^{word}"), format!("{word} trailing")),
            3 => (format!("{word}$"), format!("leading {word}")),
            4 => (format!("^{word}$"), word.clone()),
            5 => (format!("~{word}"), word.chars().map(|c| c.to_string()).collect::<Vec<_>>().join("---")),
            6 => (format!(",{word}"), word.chars().map(|c| c.to_string()).collect::<Vec<_>>().join("---")),
            7 => (format!("/^{word}$/i"), word.to_lowercase()),
            _ => (format!("/{word}.*\\/x/is"), format!("{word}\n你好/x")),
        };
        let matcher = Orderless::new(&query);
        prop_assert!(matcher.matches(candidate.as_str()));
        let pattern = matcher.rg_prefilter();
        prop_assert!(pattern.is_some());
        let prefilter = Regex::new(&pattern.unwrap()).unwrap();
        prop_assert!(prefilter.is_match(&candidate));
        let file = format!("before\n{candidate}\nafter");
        prop_assert!(prefilter.is_match(&file));
    }

    #[test]
    fn first_positive_agrees_with_reused_highlight_collection(
        query in prop_oneof![Just("foo"),Just("fo.?"),Just("/[a-z]+/"),Just("/f(o)o/"),Just("'foo'"),Just("~fo"),Just(",ff"),Just("foo | bar"),Just("!bad"),Just("σ")],
        candidate in "[a-zA-Z ςσ你.-]{0,80}",
    ) {
        let matcher = Orderless::new(query);
        let expected = if matcher.matches(candidate.as_str()) {
            matcher.ranges(&candidate).iter().map(|&(start,_)| super::char_byte(&candidate,start)).min()
        } else { None };
        prop_assert_eq!(matcher.first_positive_byte(&candidate), expected);
    }

    #[test]
    fn escaped_separator_roundtrips_literal_paths(word in "[a-z]{1,10}", tail in "[a-z]{1,10}") {
        let source = format!("{word}\\#{tail} # =content");
        let query = DirectoryQuery::parse(&source);
        let path = format!("{word}#{tail}");
        prop_assert!(Orderless::from_query(&query.files, QueryOptions::PATH).matches(path.as_str()));
        prop_assert_eq!(query.content, ContentQuery::Active(Query::parse(" =content")));
    }

    #[test]
    fn generated_clips_preserve_original_paint_coverage(
        query in prop_oneof![Just("foo"),Just("fo.?"),Just("/[a-z]*/"),Just("/f(o)o/"),Just("'foo'"),Just("~fo"),Just(",ff"),Just("foo | bar"),Just("!bad"),Just("σ")],
        candidate in "[a-zA-Z ςσ你.-]{0,80}", start in 0usize..85, length in 0usize..40,
    ) {
        let matcher = Orderless::new(query);
        let end = start + length;
        let expected = matcher.ranges(&candidate);
        let mut out = Vec::new();
        matcher.ranges_clipped_into(&candidate, start..end, &mut out);
        for at in start..end {
            prop_assert_eq!(out.iter().any(|&(from,to)| from <= at-start && at-start < to), expected.iter().any(|&(from,to)| from <= at && at < to));
        }
    }

    #[test]
    fn directory_typing_prefixes_are_total_and_preserve_unseparated_queries(
        chars in proptest::collection::vec(prop_oneof![Just('a'),Just('你'),Just(' '),Just('#'),Just(';'),Just('!'),Just('&'),Just('/'),Just('\\'),Just('['),Just(']'),Just('|'),Just('.'),Just('*'),Just('\''),Just('=')],0..32)
    ) {
        let source: String = chars.into_iter().collect();
        for end in source.char_indices().map(|(at,_)|at).chain(std::iter::once(source.len())) {
            let prefix = &source[..end];
            let parsed = DirectoryQuery::parse(prefix);
            prop_assert_eq!(&parsed, &DirectoryQuery::parse(prefix));
            if matches!(parsed.content, ContentQuery::Absent) {
                prop_assert_eq!(parsed.files, Query::parse(prefix));
                prop_assert_eq!(parsed.file_source, prefix);
            }
        }
    }


    #[test]
    fn translated_character_classes_are_command_safe_and_semantic_supersets(first in any::<char>(), second in any::<char>(), candidate in any::<char>()) {
        let body = format!("[^{}{}]", regex::escape(&first.to_string()), regex::escape(&second.to_string()));
        let matcher = Orderless::new(&format!("/{body}/i"));
        if let Some(pattern) = matcher.rg_prefilter() {
            prop_assert!(!pattern.contains('\0'));
            let prefilter = Regex::new(&pattern).unwrap();
            let candidate = candidate.to_string();
            prop_assert!(!matcher.matches(candidate.as_str()) || prefilter.is_match(&candidate));
        }
    }

}

#[test]
fn directory_ordered_queries_keep_file_and_content_halves_separate() {
    for separator in ['#', ';'] {
        let query = DirectoryQuery::parse(&format!("src > rs {separator} foo > bar"));
        assert!(Orderless::from_query(&query.files, QueryOptions::PATH).matches("src/lib.rs"));
        assert!(!Orderless::from_query(&query.files, QueryOptions::PATH).matches("rs/src"));
        let ContentQuery::Active(content) = query.content else {
            panic!("content query")
        };
        let matcher = Orderless::from_query(&content, QueryOptions::default());
        assert!(matcher.matches("foo bar"));
        assert!(!matcher.matches("bar foo"));
        let pattern = matcher.rg_prefilter();
        if let Some(pattern) = pattern {
            assert!(Regex::new(&pattern).unwrap().is_match("foo bar"));
        }
    }
}
