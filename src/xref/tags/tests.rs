use crate::mode::ModeCapabilities as _;
use pere_runtime::worker::WorkerPermit;
use pere_syntax::definition_rules::DefinitionKind;
use pere_syntax::tags::*;
use tree_sitter::{Language, Parser};

static RUST_TAGS: TagsGrammar =
    TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/rust.scm"));
static LEAN_TAGS: TagsGrammar = TagsGrammar::with_name_delimiters(
    include_str!("../../../crates/pere-lang/src/tags/lean.scm"),
    &[("«", "»")],
);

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
            include_str!("../../../crates/pere-lang/src/tags/rust.scm"),
            tree_sitter_rust::LANGUAGE.into(),
            "// fn alpha() {}\nfn alpha() {}\nfn use_it() { alpha(); let s = \"alpha\"; }",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/python.scm"),
            tree_sitter_python::LANGUAGE.into(),
            "# def alpha(): pass\ndef alpha(): pass\nalpha()\ns = 'alpha'",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/javascript.scm"),
            tree_sitter_javascript::LANGUAGE.into(),
            "// function alpha() {}\nfunction alpha() {}\nalpha(); const s = 'alpha';",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/typescript.scm"),
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            "interface Alpha {}\nconst alpha = (x: number) => x;\nalpha(1);",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/typescript.scm"),
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            "interface Alpha {}\nconst alpha = (x: number) => <b>{x}</b>;\nalpha(1);",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/go.scm"),
            tree_sitter_go::LANGUAGE.into(),
            "package main\n// func alpha() {}\nfunc alpha() {}\nfunc use() { alpha() }",
            "alpha",
            Function,
        ),
        (
            include_str!("../../../crates/pere-lang/src/tags/elisp.scm"),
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
    let grammar = TagsGrammar::new(include_str!("../../../crates/pere-lang/src/tags/rust.scm"));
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
    assert!(
        all_definitions(
            &grammar,
            &tree_sitter_rust::LANGUAGE.into(),
            b"fn a() {}",
            &WorkerPermit::for_test(),
        )
        .unwrap_err()
        .contains("unsupported")
    );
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
    let grammar = TagsGrammar::new(include_str!(
        "../../../crates/pere-lang/src/tags/haskell.scm"
    ));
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
    let grammar = TagsGrammar::new(include_str!(
        "../../../crates/pere-lang/src/tags/haskell.scm"
    ));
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
    assert!(
        !names
            .iter()
            .any(|(name, _)| ["Data.List", "x", "y", "r", "hidden", "phantom"].contains(name))
    );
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
    let grammar = TagsGrammar::new(include_str!(
        "../../../crates/pere-lang/src/tags/haskell.scm"
    ));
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
    assert!(
        defs.iter()
            .all(|d| d.bytes.start <= d.name.start && d.name.end <= d.bytes.end)
    );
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
    let (grammar, language) = pere_lang::modes::HASKELL_MODE.tags().unwrap();
    assert_eq!(
        all_definitions(grammar, &language, &source, &WorkerPermit::for_test()).unwrap_err(),
        "tags source exceeds 2 MiB"
    );
    assert!(
        all_definitions(
            grammar,
            &language,
            b"broken = (\n",
            &WorkerPermit::for_test()
        )
        .is_ok()
    );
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
        let (grammar, language) = pere_lang::modes::HASKELL_MODE.tags().unwrap();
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
    let cases: &[(
        &'static pere_core::mode::MajorMode,
        &str,
        &str,
        DefinitionKind,
    )] = &[
        (
            &pere_lang::modes::RUST_MODE,
            "struct Actual { field: u8 }",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::PYTHON_MODE,
            "class Actual: pass",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::JS_MODE,
            "class Actual {}",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::TYPESCRIPT_MODE,
            "interface Actual {}",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::TSX_MODE,
            "interface Actual {}",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::GO_MODE,
            "package main\ntype Actual struct {}",
            "Actual",
            Type,
        ),
        (
            &pere_lang::modes::EMACS_LISP_MODE,
            "(defvar actual nil)",
            "actual",
            Variable,
        ),
        (&pere_lang::modes::C_MODE, "int actual;", "actual", Variable),
        (
            &pere_lang::modes::BASH_MODE,
            "function actual { :; }",
            "actual",
            Function,
        ),
        (
            &pere_lang::modes::SQL_MODE,
            "CREATE TABLE actual (id INT);",
            "actual",
            Type,
        ),
        (
            &pere_lang::modes::LEAN_MODE,
            "def actual : Nat := 1",
            "actual",
            Function,
        ),
        (
            &pere_lang::modes::NUSHELL_MODE,
            "def actual [] { 1 }",
            "actual",
            Function,
        ),
        (
            &pere_lang::modes::LATEX_MODE,
            "\\section{Actual}",
            "Actual",
            Section,
        ),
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
