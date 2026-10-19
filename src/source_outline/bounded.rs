//! A structural target resolved from the items around its name, not from a
//! parse of the whole source.
//!
//! A symbol a target names carries that name in its own declaration, so a
//! search for the name's bytes finds a superset of the places to parse. For
//! each, the mode's lexical [`Nesting`] gives the run of whole items holding
//! it inside its innermost block, and the headers and closing braces of the
//! enclosing blocks. One parse over just those ranges (tree-sitter's included
//! ranges keep the file's own rows and columns) yields every symbol of those
//! items with the depth, extent and enclosing path it has in the whole file.
//! Resolution then runs the ordinary rules over them. A parse with an error
//! retries with whole top-level items, and then gives up so the caller parses
//! the whole source.

use super::nesting::Nesting;
use super::Symbol;
use tree_sitter::{Point, Range};

/// Whether a target word can only name symbols that hold it verbatim: letters,
/// digits and `_`, optionally `/`-separated (a path, or a name tried whole).
pub(super) fn plain_word(word: &str) -> bool {
    !word.is_empty()
        && word.split('/').all(|part| {
            !part.is_empty() && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        })
}

/// Start bytes of `word` in `source`, ignoring ASCII case as target matching
/// does.
fn occurrences(source: &[u8], word: &[u8]) -> Vec<usize> {
    let Some((&first, rest)) = word.split_first() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = source[at..]
        .iter()
        .position(|byte| byte.eq_ignore_ascii_case(&first))
    {
        let start = at + offset;
        let tail = &source[start + 1..];
        if tail.len() >= rest.len() && tail[..rest.len()].eq_ignore_ascii_case(rest) {
            found.push(start);
        }
        at = start + 1;
    }
    found
}

/// The byte ranges to parse for occurrences at `places`: at each, the run of
/// items holding it in its innermost block (`deep`) or at the top level, and
/// each enclosing block's item header and closing tail. Sorted and merged.
fn plan(
    nesting: &Nesting,
    len: usize,
    places: &[usize],
    deep: bool,
) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for &at in places {
        let chain = if deep {
            nesting.enclosing(at)
        } else {
            Vec::new()
        };
        let mut parent = None;
        for &block in &chain {
            // The item holding this block, minus the part of its body
            // that is not on the way to `at`.
            let open = nesting.blocks[block].open;
            let close = nesting.blocks[block].close;
            let head = nesting.items_around(parent, open, len);
            let tail = nesting.items_around(parent, close, len);
            ranges.push(head.start..open + 1);
            ranges.push(close..tail.end);
            parent = Some(block);
        }
        ranges.push(nesting.items_around(parent, at, len));
    }
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.into_iter().filter(|range| !range.is_empty()) {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// The tree-sitter ranges of `bytes`, with the rows and columns they have
/// in `source`.
fn included(source: &[u8], bytes: &[std::ops::Range<usize>]) -> Vec<Range> {
    let mut row = 0usize;
    let mut line_start = 0usize;
    let mut counted = 0usize;
    let mut point = |at: usize| {
        for (offset, byte) in source[counted..at].iter().enumerate() {
            if *byte == b'\n' {
                row += 1;
                line_start = counted + offset + 1;
            }
        }
        counted = at;
        Point::new(row, at - line_start)
    };
    bytes
        .iter()
        .map(|range| Range {
            start_byte: range.start,
            end_byte: range.end,
            start_point: point(range.start),
            end_point: point(range.end),
        })
        .collect()
}

/// The symbols of the parts of `source` that hold any of `words` (see
/// [`super::Symbols::bounded_symbols`]); None when no parse of those parts is
/// free of errors, or they are most of the source.
pub(super) fn symbols(
    grammar: &super::Grammar,
    nesting: super::NestingScan,
    source: &[u8],
    words: &[&str],
) -> Option<Vec<Symbol>> {
    let mut places: Vec<usize> = words
        .iter()
        .flat_map(|word| occurrences(source, word.as_bytes()))
        .collect();
    if places.is_empty() {
        return Some(Vec::new());
    }
    places.sort_unstable();
    places.dedup();
    let nesting = nesting(source)?;
    let mut parser = grammar.parser()?;
    for deep in [true, false] {
        let bytes = plan(&nesting, source.len(), &places, deep);
        let size: usize = bytes.iter().map(|range| range.len()).sum();
        if size > (source.len() / 2).max(16 << 10) {
            return None;
        }
        parser.set_included_ranges(&included(source, &bytes)).ok()?;
        let tree = parser.parse(source, None)?;
        if !tree.root_node().has_error() {
            return Some((grammar.outline)(tree.root_node(), source));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::{parse, resolve_bounded, resolve_symbol, BoundedTarget};
    use super::*;
    use crate::mode::RUST_MODE;
    use crate::target_selection::OutlineLevels;

    /// Whether `query` resolves from the bounded parse of `source`, after
    /// checking that it resolves exactly as over the whole outline: the same
    /// error, or the same symbol with the same subtree.
    fn same_as_whole(path: &str, source: &[u8], whole: &Vec<Symbol>, query: &str) -> bool {
        let expected = resolve_symbol(whole, query);
        let Some(BoundedTarget {
            symbols,
            resolved: got,
        }) = resolve_bounded(&RUST_MODE, source, query)
        else {
            return false;
        };
        match (&expected, &got) {
            (Ok(Some(want)), Ok(Some(have))) => assert_eq!(
                whole[*want..whole.subtree_end(*want)],
                symbols[*have..symbols.subtree_end(*have)],
                "{path}: {query}"
            ),
            _ => assert_eq!(expected, got, "{path}: {query}"),
        }
        true
    }

    /// The queries that address `whole`'s symbols: each name and alias, in
    /// another ASCII case too, and each nested symbol's path of plain names.
    fn queries(whole: &[Symbol]) -> Vec<String> {
        let mut queries = Vec::new();
        let mut stack: Vec<Option<String>> = Vec::new();
        for symbol in whole {
            stack.truncate(symbol.depth);
            let plain = std::iter::once(&symbol.name)
                .chain(&symbol.aliases)
                .find(|name| plain_word(name))
                .cloned();
            for name in std::iter::once(&symbol.name).chain(&symbol.aliases) {
                queries.push(format!("heading:{name}"));
                queries.push(format!("symbol:{}", name.to_ascii_uppercase()));
            }
            if symbol.depth > 0 && stack.iter().all(Option::is_some) {
                if let Some(name) = &plain {
                    let parents: Vec<&str> = stack.iter().flatten().map(String::as_str).collect();
                    queries.push(format!("heading:{}/{name}", parents.join("/")));
                    queries.push(format!("*{}/{name}", parents[parents.len() - 1]));
                }
            }
            stack.push(plain);
        }
        queries.sort();
        queries.dedup();
        queries
    }

    /// Every symbol name, alias and nested path of a set of repository
    /// sources resolves from the bounded parse exactly as from the whole
    /// outline: unique names, duplicates (ambiguous), impl methods, `mod
    /// tests` functions, and names that also appear in comments and strings.
    #[test]
    fn bounded_resolution_matches_the_whole_outline() {
        let wanted = [
            "src/mode.rs",
            "src/source_outline.rs",
            "src/source_outline/nesting.rs",
            "src/source_outline/bounded.rs",
            "src/target_selection.rs",
            "src/headless.rs",
            "src/tui/source_view/visibility.rs",
            "src/tui/source_view/highlight.rs",
            "src/resource.rs",
            "src/folds.rs",
        ];
        let (mut bounded, mut total) = (0, 0);
        for (path, text) in crate::test_fixtures::SOURCES {
            if !wanted.contains(path) {
                continue;
            }
            let whole = parse(&RUST_MODE, text.as_bytes());
            for query in queries(&whole) {
                total += 1;
                bounded += usize::from(same_as_whole(path, text.as_bytes(), &whole, &query));
            }
        }
        assert!(total > 2000, "{total} queries");
        // Most targets resolve without the whole parse; the rest fall back.
        assert!(bounded * 10 > total * 9, "{bounded} of {total} bounded");
    }

    #[test]
    fn names_in_strings_comments_and_nested_items_resolve_as_whole() {
        let source = "//! fn target() is described here.\n\
            #[cfg(test)]\nmod tests {\n    /// target in a doc comment\n    fn target() {}\n\n    const FIXTURE: &str = r#\"\nfn target() {}\nmod other { fn target() {} }\n\"#;\n\n    struct Outer;\n    impl Outer {\n        fn inner(&self) {\n            fn nested() { let _ = '{'; }\n        }\n    }\n}\nfn other() -> &'static str {\n    \"fn target() {}\"\n}\nfn twice() {}\nmod again {\n    pub fn twice() {}\n}\nfn r#match() {}\nfn chained() -> String {\n    let v = {\n        fn helper() {}\n        helper()\n    }\n    .to_string();\n    v\n}\nfn after_where<T>()\nwhere\n    T: Copy,\n{\n    let _target = 1;\n}\n";
        let whole = parse(&RUST_MODE, source.as_bytes());
        for query in queries(&whole)
            .into_iter()
            .filter(|query| !query.to_ascii_lowercase().contains("r#"))
            .chain([
                "heading:missing".to_owned(),
                "heading:tests/Outer".to_owned(),
            ])
        {
            assert!(
                same_as_whole("fixture", source.as_bytes(), &whole, &query),
                "{query} fell back"
            );
        }
        let target = resolve_bounded(&RUST_MODE, source.as_bytes(), "heading:target").unwrap();
        let found = &target.symbols[target.resolved.unwrap().unwrap()];
        assert_eq!(
            (found.line, found.qualified.as_str()),
            (5, "mod tests / fn target")
        );
        assert_eq!(
            resolve_bounded(&RUST_MODE, source.as_bytes(), "heading:twice")
                .unwrap()
                .resolved,
            Err("source symbol \"twice\" is ambiguous; include its parent path".to_owned())
        );
    }

    #[test]
    fn unbalanced_sources_and_spaced_names_fall_back_to_the_whole_parse() {
        assert!(resolve_bounded(&RUST_MODE, b"fn f() {\n", "heading:f").is_none());
        assert!(resolve_bounded(&RUST_MODE, b"fn f() {}\n", "heading:fn f").is_none());
        assert!(resolve_bounded(&RUST_MODE, b"fn f() {}\n", "heading:Display for X").is_none());
        assert!(resolve_bounded(
            &crate::mode::PYTHON_MODE,
            b"def f():\n  pass\n",
            "heading:f"
        )
        .is_none());
    }
}
