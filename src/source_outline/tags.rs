//! Generic symbol outlines built from the mode's shared tags query facts.
//!
//! Queries identify declaration and name byte ranges; this module owns their
//! common hierarchy, labels, and line extents.

use super::{LabelRole, LabelSpan, Symbol};
use crate::{
    mode::Symbols,
    worker::WorkerPermit,
    xref::{
        dumb_jump::rules::DefinitionKind,
        tags::{self, TagsGrammar},
        SourceIndex,
    },
};
use std::ops::Range;
use tree_sitter::Language;

/// A mode's tags query paired with its tree-sitter language.
pub(crate) struct TagsOutline {
    language: fn() -> Language,
    tags: &'static TagsGrammar,
}

impl TagsOutline {
    pub(crate) const fn new(language: fn() -> Language, tags: &'static TagsGrammar) -> Self {
        Self { language, tags }
    }

    /// Prepare tags facts while the caller holds the worker capability.
    pub(crate) fn try_symbols(
        &self,
        source: &[u8],
        permit: &WorkerPermit,
    ) -> Result<Vec<Symbol>, String> {
        let definitions = tags::all_definitions(self.tags, &(self.language)(), source, permit)?;
        build_symbols(source, definitions, permit)
    }
}

impl Symbols for TagsOutline {
    fn requires_worker(&self) -> bool {
        true
    }
    fn language(&self) -> Option<Language> {
        Some((self.language)())
    }

    fn symbols(&self, source: &[u8]) -> Vec<Symbol> {
        WorkerPermit::current()
            .and_then(|permit| self.try_symbols(source, &permit).ok())
            .unwrap_or_default()
    }
}

fn kind_label(kind: DefinitionKind) -> &'static str {
    match kind {
        DefinitionKind::Function => "function",
        DefinitionKind::Theorem => "theorem",
        DefinitionKind::Macro => "macro",
        DefinitionKind::Type => "type",
        DefinitionKind::Variant => "variant",
        DefinitionKind::Field => "field",
        DefinitionKind::Variable => "variable",
        DefinitionKind::Module => "module",
        DefinitionKind::Section => "section",
        DefinitionKind::Label => "label",
        DefinitionKind::Environment => "environment",
    }
}

fn valid_range(range: &Range<usize>, len: usize) -> bool {
    range.start < range.end && range.end <= len
}

/// Convert shared declarations into the outline model used by source views.
/// Equal declaration extents are siblings: C and similar grammars can expose
/// several declarators in one declaration. Crossing facts indicate a broken
/// tags query and fail the outline rather than hiding malformed hierarchy.
fn build_symbols(
    source: &[u8],
    mut definitions: Vec<tags::Definition>,
    permit: &WorkerPermit,
) -> Result<Vec<Symbol>, String> {
    permit.check()?;
    let source_index = SourceIndex::new(source);
    permit.check()?;
    definitions.retain(|definition| {
        valid_range(&definition.bytes, source.len())
            && valid_range(&definition.name, source.len())
            && definition.name.start >= definition.bytes.start
            && definition.name.end <= definition.bytes.end
            && std::str::from_utf8(&source[definition.name.clone()]).is_ok()
    });
    definitions.sort_by(|left, right| {
        left.bytes
            .start
            .cmp(&right.bytes.start)
            .then(right.bytes.end.cmp(&left.bytes.end))
            .then(left.name.start.cmp(&right.name.start))
            .then(left.name.end.cmp(&right.name.end))
    });

    let mut symbols = Vec::<Symbol>::with_capacity(definitions.len());
    let mut extents = Vec::<Range<usize>>::with_capacity(definitions.len());
    let mut parents = Vec::<usize>::with_capacity(definitions.len());

    for (index, definition) in definitions.into_iter().enumerate() {
        if index % 256 == 0 {
            permit.check()?;
        }
        while parents
            .last()
            .is_some_and(|parent| extents[*parent].end <= definition.bytes.start)
        {
            parents.pop();
        }

        let same_extent = parents
            .last()
            .is_some_and(|parent| extents[*parent] == definition.bytes);
        let parent = if same_extent {
            parents.get(parents.len().saturating_sub(2)).copied()
        } else {
            parents.last().copied()
        };
        let depth = parents.len().saturating_sub(usize::from(same_extent));

        if let Some(parent) = parents.last().filter(|_| !same_extent) {
            if definition.bytes.end > extents[*parent].end {
                return Err(format!(
                    "crossing tags declaration extent {:?} inside {:?}",
                    definition.bytes, extents[*parent]
                ));
            }
        }

        let name = std::str::from_utf8(&source[definition.name.clone()])
            .expect("valid name ranges were retained")
            .to_owned();
        let kind = kind_label(definition.kind);
        let label = format!("{kind} {name}");
        let label_spans = vec![
            LabelSpan {
                bytes: 0..kind.len(),
                role: LabelRole::Keyword,
            },
            LabelSpan {
                bytes: kind.len() + 1..label.len(),
                role: LabelRole::Name,
            },
        ];
        let (qualified, qualified_spans) = if let Some(parent) = parent {
            let ancestor = &symbols[parent];
            let shift = ancestor.qualified.len() + 3;
            let mut spans = ancestor
                .qualified_spans
                .iter()
                .map(|span| LabelSpan {
                    bytes: span.bytes.start..span.bytes.end,
                    role: span.role,
                })
                .collect::<Vec<_>>();
            spans.extend(label_spans.iter().map(|span| LabelSpan {
                bytes: span.bytes.start + shift..span.bytes.end + shift,
                role: span.role,
            }));
            (format!("{} / {label}", ancestor.qualified), spans)
        } else {
            (label.clone(), label_spans.clone())
        };
        symbols.push(Symbol {
            preamble: false,
            line: source_index.line(definition.bytes.start),
            end_line: source_index.end_line(definition.bytes.end),
            depth,
            label,
            qualified,
            label_spans,
            qualified_spans,
            name,
            aliases: Vec::new(),
            scope: None,
        });
        extents.push(definition.bytes.clone());
        if !same_extent {
            parents.push(extents.len() - 1);
        }
    }
    Ok(symbols)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode;

    static C_TAGS: TagsGrammar = TagsGrammar::new(include_str!("../xref/tags/c.scm"));
    static SQL_TAGS: TagsGrammar = TagsGrammar::with_name_delimiters(
        include_str!("../xref/tags/sql.scm"),
        &[("\"", "\""), ("`", "`"), ("[", "]")],
    );

    #[test]
    fn comma_declarators_with_equal_ranges_are_outline_siblings() {
        let source = b"int first, second;\n";
        let outline = TagsOutline::new(|| tree_sitter_c::LANGUAGE.into(), &C_TAGS)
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

        let error = build_symbols(source, definitions, &WorkerPermit::for_test())
            .expect_err("crossing extents signal an invalid tags hierarchy");
        assert!(error.contains("crossing tags declaration extent"));
    }

    #[test]
    fn nested_ranges_build_qualified_labels_and_line_extents() {
        static RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("../xref/tags/rust.scm"));
        let source = b"mod outer {\n    fn inner() {\n        work();\n    }\n}\n";
        let outline = TagsOutline::new(|| tree_sitter_rust::LANGUAGE.into(), &RUST_TAGS)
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
        let symbols = crate::source_outline::parse(&mode::HASKELL_MODE, source);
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
                build_symbols(&source, definitions, &permit).unwrap()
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
        let cases: &[(&'static mode::MajorMode, &[u8], &str, &str)] = &[
            (
                &mode::C_MODE,
                b"// int phantom;\nint actual;\n",
                "actual",
                "phantom",
            ),
            (
                &mode::BASH_MODE,
                b"# function phantom() {}\nfunction actual { :; }\n",
                "actual",
                "phantom",
            ),
            (
                &mode::SQL_MODE,
                b"-- CREATE TABLE phantom (id INT);\nCREATE TABLE actual (id INT);\n",
                "actual",
                "phantom",
            ),
            (
                &mode::HASKELL_MODE,
                b"-- phantom x = x\nactual x = x\n",
                "actual",
                "phantom",
            ),
            (
                &mode::LEAN_MODE,
                b"-- def phantom : Nat := 0\ndef actual : Nat := 1\n",
                "actual",
                "phantom",
            ),
            (
                &mode::NUSHELL_MODE,
                b"# def phantom [] { 0 }\ndef actual [] { 1 }\n",
                "actual",
                "phantom",
            ),
        ];

        for (major_mode, source, expected, excluded) in cases {
            let symbols = crate::source_outline::parse(major_mode, source);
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
        let mode = &mode::LEAN_MODE;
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
        let symbols = crate::source_outline::parse(mode, source);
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
        let symbols = crate::source_outline::parse(&mode::LATEX_MODE, source);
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
        assert!(symbols
            .iter()
            .all(|symbol| { symbol.name != "comment-only" && symbol.name != "verbatim-only" }));
    }
}
