use super::{BoundedTarget, parse, resolve_bounded, resolve_symbol};
use crate::target_selection::OutlineLevels;
use pere_lang::modes::RUST_MODE;
use pere_syntax::outline::Symbol;
use pere_syntax::outline::bounded::*;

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
        if symbol.depth > 0
            && stack.iter().all(Option::is_some)
            && let Some(name) = &plain
        {
            let parents: Vec<&str> = stack.iter().flatten().map(String::as_str).collect();
            queries.push(format!("heading:{}/{name}", parents.join("/")));
            queries.push(format!("*{}/{name}", parents[parents.len() - 1]));
        }
        stack.push(plain);
    }
    queries.sort();
    queries.dedup();
    queries
}

/// Every symbol name, alias and nested path of a set of repository
/// sources resolves from the bounded parse exactly as from the whole
/// outline: unique names, duplicates (ambiguous), impl methods, test
/// functions, and names that also appear in comments and strings.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn bounded_resolution_matches_the_whole_outline() {
    let wanted = [
        "src/mode.rs",
        "src/source_outline.rs",
        "crates/pere-lang/src/outline/nesting.rs",
        "crates/pere-syntax/src/outline/bounded.rs",
        "src/target_selection.rs",
        "src/headless.rs",
        "src/tui/source_view/visibility.rs",
        "src/tui/source_view/highlight.rs",
        "src/resource.rs",
        "src/folds.rs",
        "crates/pere-runtime/src/worker.rs",
    ];
    let (mut bounded, mut total) = (0, 0);
    for (path, text) in crate::test_fixtures::sources() {
        // A wanted module's tests moved to their own files count with it.
        let owner = crate::test_fixtures::test_module_owner(path).unwrap_or(path);
        if !wanted.contains(&owner) {
            continue;
        }
        let whole = parse(&RUST_MODE, text.as_bytes()).unwrap();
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
    let whole = parse(&RUST_MODE, source.as_bytes()).unwrap();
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
    assert!(
        resolve_bounded(
            &pere_lang::modes::PYTHON_MODE,
            b"def f():\n  pass\n",
            "heading:f"
        )
        .is_none()
    );
}
