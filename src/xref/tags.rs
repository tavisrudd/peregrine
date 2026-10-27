//! Shared tree-sitter declaration facts for project xref and source outlines.
//!
//! Modes supply query text and a language. The query owns only syntax facts;
//! this worker-side traversal owns parsing, cancellation, capture validation and
//! exact byte ranges. Queries use one `@name` and one `@definition.<kind>` per
//! pattern. `method` and `class`/`interface` normalize to existing xref kinds.

use super::dumb_jump::rules::DefinitionKind;
use crate::worker::WorkerPermit;
use std::{
    ops::{ControlFlow, Range},
    sync::OnceLock,
};
use tree_sitter::{
    Language, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, StreamingIterator,
};

const SOURCE_LIMIT: usize = 2 << 20;
const MATCHES_PER_CHECK: usize = 256;

/// One mode's declaration query, compiled once for its supplied language.
pub(crate) struct TagsGrammar {
    source: &'static str,
    name_delimiters: &'static [(&'static str, &'static str)],
    compiled: OnceLock<Result<Query, String>>,
}

impl TagsGrammar {
    pub(crate) const fn new(source: &'static str) -> Self {
        Self::with_name_delimiters(source, &[])
    }

    /// Strip one pair of literal delimiters from a captured name. The
    /// returned range still points into the original source bytes.
    pub(crate) const fn with_name_delimiters(
        source: &'static str,
        name_delimiters: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            source,
            name_delimiters,
            compiled: OnceLock::new(),
        }
    }

    fn name_inside(&self, bytes: &[u8], captured: Range<usize>) -> Range<usize> {
        let Some(text) = bytes.get(captured.clone()) else {
            return captured;
        };
        for &(open, close) in self.name_delimiters {
            if text.len() >= open.len() + close.len()
                && text.starts_with(open.as_bytes())
                && text.ends_with(close.as_bytes())
            {
                return captured.start + open.len()..captured.end - close.len();
            }
        }
        captured
    }

    fn query(&self, language: &Language) -> Result<&Query, String> {
        self.compiled
            .get_or_init(|| {
                let query = Query::new(language, self.source).map_err(|error| error.to_string())?;
                for pattern in 0..query.pattern_count() {
                    if !query.general_predicates(pattern).is_empty()
                        || !query.property_predicates(pattern).is_empty()
                        || !query.property_settings(pattern).is_empty()
                    {
                        return Err(format!(
                            "unsupported tags query predicate in pattern {pattern}"
                        ));
                    }
                }
                for capture in query.capture_names() {
                    if *capture != "name"
                        && *capture != "name.dotted"
                        && *capture != "guard"
                        && kind(capture).is_none()
                    {
                        return Err(format!("unsupported tags query capture @{capture}"));
                    }
                }
                if !query.capture_names().contains(&"name")
                    && !query.capture_names().contains(&"name.dotted")
                {
                    return Err("tags query needs @name or @name.dotted".to_owned());
                }
                if !query
                    .capture_names()
                    .iter()
                    .any(|capture| kind(capture).is_some())
                {
                    return Err("tags query needs @definition.<kind>".to_owned());
                }
                Ok(query)
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// One declaration, with its complete syntax node and exact name in source bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Definition {
    pub(crate) bytes: Range<usize>,
    pub(crate) name: Range<usize>,
    pub(crate) kind: DefinitionKind,
}

fn kind(capture: &str) -> Option<DefinitionKind> {
    use DefinitionKind::*;
    Some(match capture.strip_prefix("definition.")? {
        "function" | "method" => Function,
        "theorem" => Theorem,
        "macro" => Macro,
        "class" | "interface" | "type" => Type,
        "variant" => Variant,
        "field" => Field,
        "variable" | "constant" => Variable,
        "module" => Module,
        "section" => Section,
        "label" => Label,
        "environment" => Environment,
        _ => return None,
    })
}

/// Skip comments and other extras without bypassing worker cancellation.
fn next_name_sibling<'tree>(
    mut node: tree_sitter::Node<'tree>,
    steps: &mut usize,
    permit: &WorkerPermit,
) -> Result<Option<tree_sitter::Node<'tree>>, String> {
    loop {
        let Some(next) = node.next_sibling() else {
            return Ok(None);
        };
        *steps += 1;
        if (*steps).is_multiple_of(MATCHES_PER_CHECK) {
            permit.check()?;
        }
        if !next.is_extra() {
            return Ok(Some(next));
        }
        node = next;
    }
}

/// Project a dotted declaration name from its query-proved first child. The
/// grammar exposes each subsequent component as a direct `.` and named-child
/// sibling pair. No text search or mode-specific name parser is involved.
fn dotted_terminal_name(
    mut node: tree_sitter::Node<'_>,
    permit: &WorkerPermit,
) -> Result<Range<usize>, String> {
    let mut steps = 0;
    while let Some(dot) = next_name_sibling(node, &mut steps, permit)? {
        if dot.kind() != "." || dot.is_named() {
            break;
        }
        let Some(next) = next_name_sibling(dot, &mut steps, permit)? else {
            break;
        };
        if !next.is_named() {
            break;
        }
        node = next;
    }
    Ok(node.byte_range())
}

/// Every declaration in a bounded source snapshot, for generic outline facts.
/// File I/O and mode selection remain with the caller's worker.
pub(crate) fn all_definitions(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    collect(grammar, language, source, None, permit)
}

/// Declarations whose captured name is exactly `identifier`.
#[cfg(test)]
pub(crate) fn definitions(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    identifier: &str,
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    if identifier.is_empty() {
        return Ok(Vec::new());
    }
    collect(
        grammar,
        language,
        source,
        Some(identifier.as_bytes()),
        permit,
    )
}

fn collect(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    wanted: Option<&[u8]>,
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    permit.check()?;
    if source.len() > SOURCE_LIMIT {
        return Err("tags source exceeds 2 MiB".to_owned());
    }
    let query = grammar.query(language)?;
    let mut parser = Parser::new();
    parser
        .set_language(language)
        .map_err(|error| error.to_string())?;
    let mut stop_parse = |_: &tree_sitter::ParseState| {
        if permit.cancelled()
            || permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser.parse_with_options(
        &mut |at, _| source.get(at..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut stop_parse)),
    );
    permit.check()?;
    let Some(tree) = tree else {
        return Err("tags parse stopped without a tree".to_owned());
    };

    let names = query.capture_names();
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(4096);
    let mut stop_query = |_: &tree_sitter::QueryCursorState| {
        if permit.cancelled()
            || permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut matches = cursor.matches_with_options(
        query,
        tree.root_node(),
        source,
        QueryCursorOptions::new().progress_callback(&mut stop_query),
    );
    let mut found = Vec::new();
    let mut count = 0;
    while let Some(hit) = matches.next() {
        count += 1;
        if count % MATCHES_PER_CHECK == 0 {
            permit.check()?;
        }
        let mut name = None;
        let mut declaration = None;
        for capture in hit.captures {
            let label = names[capture.index as usize];
            if label == "name" || label == "name.dotted" {
                let range = if label == "name.dotted" {
                    dotted_terminal_name(capture.node, permit)?
                } else {
                    capture.node.byte_range()
                };
                if name.replace(range).is_some() {
                    return Err("tags query matched multiple @name captures".to_owned());
                }
            } else if let Some(kind) = kind(label) {
                let range = capture.node.byte_range();
                if declaration.replace((range, kind)).is_some() {
                    return Err("tags query matched multiple definitions".to_owned());
                }
            }
        }
        let (Some(name), Some((bytes, kind))) = (name, declaration) else {
            return Err("tags query match lacks name or definition".to_owned());
        };
        let name = grammar.name_inside(source, name);
        if name.start < bytes.start || name.end > bytes.end {
            return Err("tags query name lies outside definition".to_owned());
        }
        // An empty quoted/title capture is not a usable symbol, but it must
        // not suppress other declarations in the same source snapshot.
        if name.is_empty() {
            continue;
        }
        if wanted.is_none_or(|identifier| source.get(name.clone()) == Some(identifier)) {
            found.push(Definition { bytes, name, kind });
        }
    }
    drop(matches);
    permit.check()?;
    if cursor.did_exceed_match_limit() {
        return Err("tags query exceeded match limit".to_owned());
    }
    // A callable variable may match both the specific callable pattern and
    // the general variable pattern. Keep the more informative kind once.
    found.sort_by_key(|definition| {
        (
            definition.name.start,
            definition.name.end,
            definition.kind == DefinitionKind::Variable,
        )
    });
    found.dedup_by_key(|definition| definition.name.clone());
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode;

    static RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/rust.scm"));
    static LEAN_TAGS: TagsGrammar =
        TagsGrammar::with_name_delimiters(include_str!("tags/lean.scm"), &[("«", "»")]);

    fn names(
        query: &'static str,
        language: Language,
        source: &str,
        sought: &str,
    ) -> Vec<(String, DefinitionKind)> {
        let grammar = TagsGrammar::new(query);
        definitions(
            &grammar,
            &language,
            source.as_bytes(),
            sought,
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .into_iter()
        .map(|definition| (source[definition.name].to_owned(), definition.kind))
        .collect()
    }

    #[test]
    fn mode_queries_capture_declarations_and_reject_uses() {
        use DefinitionKind::*;
        let cases: &[(&str, Language, &str, &str, DefinitionKind)] = &[
            (
                include_str!("tags/rust.scm"),
                tree_sitter_rust::LANGUAGE.into(),
                "// fn alpha() {}\nfn alpha() {}\nfn use_it() { alpha(); let s = \"alpha\"; }",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/python.scm"),
                tree_sitter_python::LANGUAGE.into(),
                "# def alpha(): pass\ndef alpha(): pass\nalpha()\ns = 'alpha'",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/javascript.scm"),
                tree_sitter_javascript::LANGUAGE.into(),
                "// function alpha() {}\nfunction alpha() {}\nalpha(); const s = 'alpha';",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/typescript.scm"),
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                "interface Alpha {}\nconst alpha = (x: number) => x;\nalpha(1);",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/typescript.scm"),
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                "interface Alpha {}\nconst alpha = (x: number) => <b>{x}</b>;\nalpha(1);",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/go.scm"),
                tree_sitter_go::LANGUAGE.into(),
                "package main\n// func alpha() {}\nfunc alpha() {}\nfunc use() { alpha() }",
                "alpha",
                Function,
            ),
            (
                include_str!("tags/elisp.scm"),
                tree_sitter_elisp::LANGUAGE.into(),
                ";; (defun alpha ())\n(defun alpha () (message \"alpha\"))\n(alpha)",
                "alpha",
                Function,
            ),
        ];
        for (query, language, source, sought, kind) in cases {
            assert_eq!(
                names(query, language.clone(), source, sought),
                vec![(sought.to_string(), *kind)],
                "query for {source}"
            );
        }
    }

    #[test]
    fn exact_name_and_full_definition_ranges_survive_broken_neighbor() {
        let source = "fn café() {}\nfn broken( {\nfn cafe() {}\n";
        let grammar = TagsGrammar::new(include_str!("tags/rust.scm"));
        let results = definitions(
            &grammar,
            &tree_sitter_rust::LANGUAGE.into(),
            source.as_bytes(),
            "café",
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(&source[results[0].name.clone()], "café");
        assert_eq!(&source[results[0].bytes.clone()], "fn café() {}");
    }

    #[test]
    fn unsupported_query_metadata_is_an_error() {
        let grammar = TagsGrammar::new(
            "((function_item name: (identifier) @name) @definition.function (#set! role \"x\"))",
        );
        assert!(all_definitions(
            &grammar,
            &tree_sitter_rust::LANGUAGE.into(),
            b"fn a() {}",
            &WorkerPermit::for_test(),
        )
        .unwrap_err()
        .contains("unsupported"));
    }

    #[test]
    fn paired_delimiters_preserve_exact_source_name_range() {
        static QUERY: &str = "(const_item value: (string_literal) @name) @definition.variable";
        let source = "const LABEL: &str = \"λambda\";";
        let grammar = TagsGrammar::with_name_delimiters(QUERY, &[("\"", "\"")]);
        let result = definitions(
            &grammar,
            &tree_sitter_rust::LANGUAGE.into(),
            source.as_bytes(),
            "λambda",
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(&source[result[0].name.clone()], "λambda");
        assert_eq!(&source[result[0].bytes.clone()], source);
    }

    #[test]
    fn empty_delimited_name_does_not_hide_other_declarations() {
        static QUERY: &str = "(const_item value: (string_literal) @name) @definition.variable";
        let source = "const A: &str = \"\";\nconst B: &str = \"ok\";";
        let grammar = TagsGrammar::with_name_delimiters(QUERY, &[("\"", "\"")]);
        let result = all_definitions(
            &grammar,
            &tree_sitter_rust::LANGUAGE.into(),
            source.as_bytes(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(&source[result[0].name.clone()], "ok");
    }

    #[test]
    fn haskell_grammar_loads_on_locked_runtime() {
        let language = tree_sitter_haskell::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser
            .parse("module Example where\nidentity x = x\n", None)
            .unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{}",
            tree.root_node().to_sexp()
        );
        let grammar = TagsGrammar::new(include_str!("tags/haskell.scm"));
        all_definitions(
            &grammar,
            &language,
            b"module Example where\nidentity x = x\n",
            &WorkerPermit::for_test(),
        )
        .unwrap();
    }

    #[test]
    fn haskell_declarations_are_scoped_and_named() {
        let source = "module Example.Core where\nimport Data.List\nfoo, bar :: Int -> Int\nfoo x = x\nfoo y = y\nvalue = foo 1\ndata Thing = One | Rec { left, right :: Int }\nnewtype Wrap = Wrap { unwrap :: Int }\ntype Alias = Int\nclass Showish a where\n  showish :: a -> String\n  a `classOp` b = a\ninstance Showish Thing where\n  showish x = \"foo\"\n  a `instanceOp` b = a\nuse r = r { left = 1 }\nlocal x = let hidden = x in hidden\ndata Pair a = a `MkPair` a\nleft `combine` right = left + right\nuseInfix a b = a `notDefinition` b\n-- phantom = 1\n";
        let language = tree_sitter_haskell::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{}",
            tree.root_node().to_sexp()
        );
        let grammar = TagsGrammar::new(include_str!("tags/haskell.scm"));
        let defs = all_definitions(
            &grammar,
            &language,
            source.as_bytes(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let names: Vec<_> = defs
            .iter()
            .map(|d| (&source[d.name.clone()], d.kind))
            .collect();
        for expected in [
            ("Example.Core", DefinitionKind::Module),
            ("foo", DefinitionKind::Function),
            ("bar", DefinitionKind::Function),
            ("value", DefinitionKind::Variable),
            ("Thing", DefinitionKind::Type),
            ("One", DefinitionKind::Variant),
            ("Rec", DefinitionKind::Variant),
            ("left", DefinitionKind::Field),
            ("right", DefinitionKind::Field),
            ("Wrap", DefinitionKind::Type),
            ("Wrap", DefinitionKind::Variant),
            ("unwrap", DefinitionKind::Field),
            ("Alias", DefinitionKind::Type),
            ("Showish", DefinitionKind::Type),
            ("showish", DefinitionKind::Function),
        ] {
            assert!(
                names.contains(&expected),
                "missing {expected:?}: {names:?}; {}",
                tree.root_node().to_sexp()
            );
        }
        assert!(!names
            .iter()
            .any(|(name, _)| ["Data.List", "x", "y", "r", "hidden", "phantom"].contains(name)));
        assert_eq!(names.iter().filter(|(name, _)| *name == "left").count(), 1);
        for (name, declaration, kind) in [
            ("MkPair", " a `MkPair` a", DefinitionKind::Variant),
            (
                "combine",
                "left `combine` right = left + right",
                DefinitionKind::Function,
            ),
            ("classOp", "a `classOp` b = a", DefinitionKind::Function),
            (
                "instanceOp",
                "a `instanceOp` b = a",
                DefinitionKind::Function,
            ),
        ] {
            let found: Vec<_> = defs
                .iter()
                .filter(|d| &source[d.name.clone()] == name)
                .collect();
            assert_eq!(
                found.len(),
                1,
                "{name}: {names:?}; {}",
                tree.root_node().to_sexp()
            );
            assert_eq!(found[0].kind, kind);
            assert_eq!(&source[found[0].bytes.clone()], declaration);
            assert_eq!(found[0].name.start, source.find(name).unwrap());
            assert_eq!(found[0].name.end, found[0].name.start + name.len());
        }
        assert!(!names.iter().any(|(name, _)| *name == "notDefinition"));
        let foo: Vec<_> = defs
            .iter()
            .filter(|d| &source[d.name.clone()] == "foo")
            .collect();
        assert_eq!(foo.len(), 3);
        assert_eq!(
            foo.iter()
                .map(|d| source[..d.bytes.start].matches('\n').count() + 1)
                .collect::<Vec<_>>(),
            [3, 4, 5]
        );
    }

    #[test]
    fn haskell_gadt_and_unicode_names_keep_exact_ranges() {
        let source = "{-# LANGUAGE GADTs #-}\nmodule G where\ndata Box a where\n  Box :: { unbox :: a } -> Box a\nλ', β :: Int\nλ' = 1\nβ = λ'\n";
        let language = tree_sitter_haskell::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{}",
            tree.root_node().to_sexp()
        );
        let grammar = TagsGrammar::new(include_str!("tags/haskell.scm"));
        let defs = all_definitions(
            &grammar,
            &language,
            source.as_bytes(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let names: Vec<_> = defs
            .iter()
            .map(|d| (&source[d.name.clone()], d.kind))
            .collect();
        for expected in [
            ("Box", DefinitionKind::Type),
            ("Box", DefinitionKind::Variant),
            ("unbox", DefinitionKind::Field),
            ("λ'", DefinitionKind::Function),
            ("β", DefinitionKind::Function),
        ] {
            assert!(
                names.contains(&expected),
                "missing {expected:?}: {names:?}; {}",
                tree.root_node().to_sexp()
            );
        }
        assert!(defs
            .iter()
            .all(|d| d.bytes.start <= d.name.start && d.name.end <= d.bytes.end));
    }

    #[test]
    fn repeated_lean_name_fields_select_only_the_terminal_component() {
        let source = "def Foo.bar : Nat := 1\nopaque Foo.hidden : Nat\naxiom Foo.proof : Nat\nnamespace A.B\nend A.B\ndef Foo.«λ» : Nat := 2\n";
        let language = tree_sitter_lean4::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let syntax = parser.parse(source, None).unwrap().root_node().to_sexp();
        let permit = WorkerPermit::for_test();
        let facts = all_definitions(&LEAN_TAGS, &language, source.as_bytes(), &permit)
            .expect("Lean tags query should compile and confirm declarations");
        let names = facts
            .iter()
            .map(|definition| (&source[definition.name.clone()], definition.kind))
            .collect::<Vec<_>>();
        assert!(
            names.contains(&("bar", DefinitionKind::Function)),
            "{names:?}; syntax: {syntax}"
        );
        assert!(
            names.contains(&("hidden", DefinitionKind::Function)),
            "{names:?}"
        );
        assert!(
            names.contains(&("proof", DefinitionKind::Variable)),
            "{names:?}"
        );
        assert!(names.contains(&("B", DefinitionKind::Module)), "{names:?}");
        assert!(
            names.contains(&("λ", DefinitionKind::Function)),
            "{names:?}"
        );
        assert!(!names.iter().any(|(name, _)| *name == "Foo" || *name == "A"));
        assert!(
            definitions(&LEAN_TAGS, &language, source.as_bytes(), "Foo", &permit)
                .unwrap()
                .is_empty()
        );
        assert!(
            definitions(&LEAN_TAGS, &language, source.as_bytes(), "A", &permit)
                .unwrap()
                .is_empty()
        );

        let commented = "def Foo./- between components -/bar : Nat := 3\n";
        let syntax = parser.parse(commented, None).unwrap();
        assert!(
            !syntax.root_node().has_error(),
            "{}",
            syntax.root_node().to_sexp()
        );
        let commented_facts = all_definitions(&LEAN_TAGS, &language, commented.as_bytes(), &permit)
            .expect("extra comment siblings should not end a dotted name");
        assert_eq!(commented_facts.len(), 1, "{commented_facts:?}");
        assert_eq!(&commented[commented_facts[0].name.clone()], "bar");
    }

    #[test]
    fn source_limit_rejects_oversized_snapshot_before_parsing() {
        let source = vec![b' '; SOURCE_LIMIT + 1];
        assert_eq!(
            all_definitions(
                &RUST_TAGS,
                &tree_sitter_rust::LANGUAGE.into(),
                &source,
                &WorkerPermit::for_test(),
            )
            .unwrap_err(),
            "tags source exceeds 2 MiB"
        );
        let (grammar, language) = mode::HASKELL_MODE.tags().unwrap();
        assert_eq!(
            all_definitions(grammar, &language, &source, &WorkerPermit::for_test()).unwrap_err(),
            "tags source exceeds 2 MiB"
        );
        assert!(all_definitions(
            grammar,
            &language,
            b"broken = (\n",
            &WorkerPermit::for_test()
        )
        .is_ok());
    }

    #[test]
    fn cancelled_and_expired_worker_permits_stop_before_parse() {
        use crate::worker::WorkerJob;
        use std::sync::mpsc;

        let (ready_tx, ready_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let job = WorkerJob::spawn_service("Cancelled tags fixture", move |permit| {
            ready_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
            let (grammar, language) = mode::HASKELL_MODE.tags().unwrap();
            assert_eq!(
                all_definitions(grammar, &language, b"actual = 1", permit).unwrap_err(),
                "cancelled"
            );
            let error = all_definitions(
                &RUST_TAGS,
                &tree_sitter_rust::LANGUAGE.into(),
                b"fn actual() {}",
                permit,
            )
            .unwrap_err();
            result_tx.send(error).unwrap();
            Ok(())
        });
        ready_rx.recv().unwrap();
        drop(job);
        resume_tx.send(()).unwrap();
        assert_eq!(result_rx.recv().unwrap(), "cancelled");

        let expired = WorkerJob::spawn_with_deadline(
            "Expired tags fixture",
            std::time::Duration::ZERO,
            |permit| {
                Ok(all_definitions(
                    &RUST_TAGS,
                    &tree_sitter_rust::LANGUAGE.into(),
                    b"fn actual() {}",
                    permit,
                )
                .unwrap_err())
            },
        );
        assert_eq!(expired.wait_result().unwrap(), "timed out");
    }

    #[test]
    fn registered_modes_confirm_exact_declaration_kinds() {
        use DefinitionKind::*;
        let cases: &[(&'static mode::MajorMode, &str, &str, DefinitionKind)] = &[
            (
                &mode::RUST_MODE,
                "struct Actual { field: u8 }",
                "Actual",
                Type,
            ),
            (&mode::PYTHON_MODE, "class Actual: pass", "Actual", Type),
            (&mode::JS_MODE, "class Actual {}", "Actual", Type),
            (
                &mode::TYPESCRIPT_MODE,
                "interface Actual {}",
                "Actual",
                Type,
            ),
            (&mode::TSX_MODE, "interface Actual {}", "Actual", Type),
            (
                &mode::GO_MODE,
                "package main\ntype Actual struct {}",
                "Actual",
                Type,
            ),
            (
                &mode::EMACS_LISP_MODE,
                "(defvar actual nil)",
                "actual",
                Variable,
            ),
            (&mode::C_MODE, "int actual;", "actual", Variable),
            (
                &mode::BASH_MODE,
                "function actual { :; }",
                "actual",
                Function,
            ),
            (
                &mode::SQL_MODE,
                "CREATE TABLE actual (id INT);",
                "actual",
                Type,
            ),
            (
                &mode::LEAN_MODE,
                "def actual : Nat := 1",
                "actual",
                Function,
            ),
            (
                &mode::NUSHELL_MODE,
                "def actual [] { 1 }",
                "actual",
                Function,
            ),
            (&mode::LATEX_MODE, "\\section{Actual}", "Actual", Section),
        ];
        for (major_mode, source, identifier, expected_kind) in cases {
            let (grammar, language) = major_mode.tags().expect("registered tags capability");
            let found = definitions(
                grammar,
                &language,
                source.as_bytes(),
                identifier,
                &WorkerPermit::for_test(),
            )
            .unwrap_or_else(|error| panic!("{} tags query: {error}", major_mode.label));
            assert_eq!(
                found.len(),
                1,
                "{} should confirm one exact declaration: {found:?}",
                major_mode.label
            );
            assert_eq!(found[0].kind, *expected_kind, "{} kind", major_mode.label);
            assert_eq!(&source[found[0].name.clone()], *identifier);
        }
    }
}
