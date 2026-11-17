use crate::mode::ModeCapabilities as _;
use pere_core::mode::Grammar;
use pere_runtime::worker::WorkerPermit;
use pere_syntax::definition_rules::DefinitionKind;
use pere_syntax::outline::Symbol;
use pere_syntax::outline::tags::*;
use pere_syntax::tags::{self, TagsGrammar};

static C: Grammar = Grammar::new("c", || tree_sitter_c::LANGUAGE.into());
static RUST: Grammar = Grammar::new("rust", || tree_sitter_rust::LANGUAGE.into());
static C_TAGS: TagsGrammar =
    TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/c.scm"));
static SQL_TAGS: TagsGrammar = TagsGrammar::with_name_delimiters(
    include_str!("../../../crates/pere-lang/src/tags/sql.scm"),
    &[("\"", "\""), ("`", "`"), ("[", "]")],
);

#[test]
fn comma_declarators_with_equal_ranges_are_outline_siblings() {
    let source = b"int first, second;\n";
    let outline = TagsOutline::new(&C, &C_TAGS)
        .try_symbols(source, &WorkerPermit::for_test())
        .expect("C tags query should produce a valid outline");

    let names = outline
        .iter()
        .map(|symbol| {
            (
                symbol.name.as_str(),
                symbol.depth,
                symbol.line,
                symbol.end_line,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(names, [("first", 0, 1, 1), ("second", 0, 1, 1)]);
}

#[test]
fn crossing_declaration_ranges_fail_instead_of_dropping_outline_entries() {
    let source = b"abcdefghij";
    let definitions = vec![
        tags::Definition {
            bytes: 0..5,
            name: 0..1,
            kind: DefinitionKind::Type,
        },
        tags::Definition {
            bytes: 3..8,
            name: 5..6,
            kind: DefinitionKind::Function,
        },
    ];

    let error = build_symbols_for_tests(source, definitions, &WorkerPermit::for_test())
        .expect_err("crossing extents signal an invalid tags hierarchy");
    assert!(error.contains("crossing tags declaration extent"));
}

#[test]
fn nested_ranges_build_qualified_labels_and_line_extents() {
    static RUST_TAGS: TagsGrammar =
        TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/rust.scm"));
    let source = b"mod outer {\n    fn inner() {\n        work();\n    }\n}\n";
    let outline = TagsOutline::new(&RUST, &RUST_TAGS)
        .try_symbols(source, &WorkerPermit::for_test())
        .expect("Rust tags query should produce a valid outline");

    let inner = outline
        .iter()
        .find(|symbol| symbol.name == "inner")
        .expect("nested function should be present");
    assert_eq!(inner.depth, 1);
    assert_eq!(inner.qualified, "module outer / function inner");
    assert_eq!((inner.line, inner.end_line), (2, 4));
    assert_eq!(inner.qualified_spans.len(), 4);
}

#[test]
fn haskell_outline_nests_constructors_fields_and_methods() {
    let source = b"module Example where\ndata Thing = Rec { field :: Int }\nclass C a where\n  method :: a -> Int\ndata Pair a = a `MkPair` a\nleft `combine` right = left\nuse x y = x `notDefinition` y\n";
    let symbols = crate::source_outline::parse(&pere_lang::modes::HASKELL_MODE, source).unwrap();
    let facts: Vec<_> = symbols
        .iter()
        .map(|s| (s.name.as_str(), s.depth, s.line, s.end_line))
        .collect();
    assert_eq!(
        facts,
        [
            ("Example", 0, 1, 1),
            ("Thing", 0, 2, 2),
            ("Rec", 1, 2, 2),
            ("field", 2, 2, 2),
            ("C", 0, 3, 4),
            ("method", 1, 4, 4),
            ("Pair", 0, 5, 5),
            ("MkPair", 1, 5, 5),
            ("combine", 0, 6, 6),
            ("use", 0, 7, 7)
        ]
    );
}

#[test]
fn sibling_fact_allocation_growth_is_linear() {
    fn measured(count: usize) -> (Vec<Symbol>, u64) {
        let source = b"item_name\n".repeat(count);
        let definitions = (0..count)
            .map(|index| {
                let start = index * 10;
                tags::Definition {
                    bytes: start..start + 9,
                    name: start..start + 9,
                    kind: DefinitionKind::Function,
                }
            })
            .collect();
        let permit = WorkerPermit::for_test();
        let (symbols, allocations) = crate::alloc_count::count_allocations(|| {
            build_symbols_for_tests(&source, definitions, &permit).unwrap()
        });
        (symbols, allocations)
    }

    let (small, small_allocations) = measured(100);
    let (large, large_allocations) = measured(200);
    assert_eq!(small.len(), 100);
    assert_eq!(large.len(), 200);
    assert!(large.iter().all(|symbol| symbol.depth == 0));
    assert!(
        large_allocations <= small_allocations * 2 + 32,
        "sibling outline allocated superlinearly: {small_allocations} -> {large_allocations}"
    );
}

#[test]
fn registered_tag_modes_build_outlines_through_the_shared_parse_path() {
    let cases: &[(&'static pere_core::mode::MajorMode, &[u8], &str, &str)] = &[
        (
            &pere_lang::modes::C_MODE,
            b"// int phantom;\nint actual;\n",
            "actual",
            "phantom",
        ),
        (
            &pere_lang::modes::BASH_MODE,
            b"# function phantom() {}\nfunction actual { :; }\n",
            "actual",
            "phantom",
        ),
        (
            &pere_lang::modes::SQL_MODE,
            b"-- CREATE TABLE phantom (id INT);\nCREATE TABLE actual (id INT);\n",
            "actual",
            "phantom",
        ),
        (
            &pere_lang::modes::HASKELL_MODE,
            b"-- phantom x = x\nactual x = x\n",
            "actual",
            "phantom",
        ),
        (
            &pere_lang::modes::LEAN_MODE,
            b"-- def phantom : Nat := 0\ndef actual : Nat := 1\n",
            "actual",
            "phantom",
        ),
        (
            &pere_lang::modes::NUSHELL_MODE,
            b"# def phantom [] { 0 }\ndef actual [] { 1 }\n",
            "actual",
            "phantom",
        ),
    ];

    for (major_mode, source, expected, excluded) in cases {
        let symbols = crate::source_outline::parse(major_mode, source).unwrap();
        assert!(
            symbols.iter().any(|symbol| symbol.name == *expected),
            "{} should outline {expected:?}: {symbols:?}",
            major_mode.label
        );
        assert!(
            symbols.iter().all(|symbol| symbol.name != *excluded),
            "{} should ignore comment text {excluded:?}: {symbols:?}",
            major_mode.label
        );
    }
}

#[test]
fn lean_theorems_keep_their_kind_and_exact_qualified_name() {
    let source = b"def ordinary : Nat := 0\nabbrev alias : Nat := 1\nprivate theorem Foo.proof : True := by trivial\n";
    let mode = &pere_lang::modes::LEAN_MODE;
    let (grammar, language) = mode.tags().unwrap();
    let facts =
        tags::all_definitions(grammar, &language, source, &WorkerPermit::for_test()).unwrap();
    let proof = facts
        .iter()
        .find(|fact| &source[fact.name.clone()] == b"proof")
        .unwrap();
    assert_eq!(proof.kind, DefinitionKind::Theorem);
    assert_eq!(
        proof.name.start,
        source
            .windows(5)
            .position(|bytes| bytes == b"proof")
            .unwrap()
    );
    assert_eq!(facts.len(), 3);
    let symbols = crate::source_outline::parse(mode, source).unwrap();
    let labels = symbols
        .iter()
        .map(|symbol| symbol.qualified.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        ["function ordinary", "function alias", "theorem proof"]
    );
}

#[test]
fn sql_tags_query_reports_definition_facts_before_shared_outline_conversion() {
    let source = b"-- CREATE TABLE phantom (id INT);\nCREATE TABLE actual (id INT);\n";
    let definitions = tags::all_definitions(
        &SQL_TAGS,
        &tree_sitter_sequel::LANGUAGE.into(),
        source,
        &WorkerPermit::for_test(),
    )
    .expect("SQL tags query should parse and collect definitions");
    assert!(
        definitions.iter().any(|definition| {
            source.get(definition.name.clone()) == Some(b"actual".as_slice())
        }),
        "SQL tags facts did not include the actual table: {definitions:?}"
    );
}

#[test]
fn latex_outline_preserves_nested_sections_and_ignores_comment_and_verbatim_text() {
    let source = br#"% \section{comment-only}
\newcommand{\realmacro}{ok}
\section{Outer}
Outer text.
\subsection{Inner}
Inner text.
\begin{verbatim}
\section{verbatim-only}
\end{verbatim}
\label{sec:inner}
"#;
    let symbols = crate::source_outline::parse(&pere_lang::modes::LATEX_MODE, source).unwrap();
    let by_name = |name: &str| {
        symbols
            .iter()
            .find(|symbol| symbol.name == name)
            .unwrap_or_else(|| panic!("missing LaTeX outline entry {name:?}: {symbols:?}"))
    };
    let outer = by_name("Outer");
    let inner = by_name("Inner");
    assert_eq!(outer.depth, 0);
    assert_eq!(inner.depth, 1);
    assert!(inner.qualified.ends_with("section Outer / section Inner"));
    assert!(symbols.iter().any(|symbol| symbol.name == r"\realmacro"));
    assert!(symbols.iter().any(|symbol| symbol.name == "sec:inner"));
    assert!(
        symbols
            .iter()
            .all(|symbol| { symbol.name != "comment-only" && symbol.name != "verbatim-only" })
    );
}
