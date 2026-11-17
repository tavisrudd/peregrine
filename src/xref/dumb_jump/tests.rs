use super::*;
use crate::worker::WorkerJob;
use pere_lang::modes::*;
use std::{path::PathBuf, sync::Arc};

/// A Rust query for `name` from line 1 of `origin`, with no text at point.
fn rust_query(root: &Path, origin: &Path, name: &str) -> XrefQuery {
    XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        identifier: name.to_owned(),
        origin: origin.to_owned(),
        origin_line: 1,
        mode: &RUST_MODE,
        root: root.to_owned(),
        source: None,
        point: None,
    }
}

#[test]
fn rg_snippets_lose_terminal_controls() {
    let line = r#"{"type":"match","data":{"path":{"text":"evil.rs"},"lines":{"text":"fn x() {} // \u001b]2;PWNED\u0007\ttail\r\n"},"line_number":3}}"#;
    let candidate = hit_from_json(line, Path::new("/repo"), "x", &RUST_MODE)
        .unwrap()
        .location;
    assert_eq!(candidate.snippet, "fn x() {} // ?]2;PWNED? tail");
}

#[test]
fn byte_snippets_keep_candidates_and_use_shared_safe_display() {
    use std::os::unix::ffi::OsStrExt;
    for path in [
        serde_json::json!({"text": "ordinary.rs"}),
        serde_json::json!({"bytes": "Y2Fm6S5ycw=="}),
    ] {
        let event = serde_json::json!({
            "type": "match",
            "data": {
                "path": path,
                "lines": {"bytes": "Zm4gbmVlZGxlKCkge30gLy8g/wkbXTI7QkFEByDChSDigK4NCg=="},
                "line_number": 7,
            }
        });
        let candidate = hit_from_json(&event.to_string(), Path::new("/repo"), "needle", &RUST_MODE)
            .unwrap()
            .location;
        let expected = if path.get("text").is_some() {
            b"/repo/ordinary.rs".as_slice()
        } else {
            b"/repo/caf\xe9.rs".as_slice()
        };
        assert_eq!(candidate.path.as_os_str().as_bytes(), expected);
        assert_eq!(candidate.line, 7);
        assert_eq!(candidate.snippet, "fn needle() {} // ? ?]2;BAD? ? ?");
    }
}

#[test]
fn definition_search_retains_real_byte_snippets() {
    if Command::new("rg").arg("--version").output().is_err() {
        return;
    }
    let root = std::env::temp_dir().join(format!("pere-xref-bytes-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let byte_path = root.join("byte_comment.rs");
    std::fs::write(
        &byte_path,
        b"// header\nfn needle() { /* \xff \xce\xbb */ }\n",
    )
    .unwrap();
    let ordinary = root.join("ordinary.rs");
    std::fs::write(&ordinary, "fn needle() {} // Unicode λ\n").unwrap();
    let search_root = root.clone();
    let origin = ordinary.clone();
    let found = WorkerJob::spawn_with_deadline(
        "Byte definition regression",
        SEARCH_DEADLINE,
        move |permit| search(permit, &rust_query(&search_root, &origin, "needle")),
    )
    .wait_result()
    .unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    let bytes = found
        .iter()
        .find(|candidate| candidate.path == byte_path)
        .unwrap();
    assert_eq!(bytes.line, 2);
    assert_eq!(bytes.snippet, "fn needle() { /* ? λ */ }");
    let text = found
        .iter()
        .find(|candidate| candidate.path == ordinary)
        .unwrap();
    assert_eq!(text.line, 1);
    assert_eq!(text.snippet, "fn needle() {} // Unicode λ");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn language_families_confirm_project_declarations_and_exact_columns() {
    use crate::mode::*;
    let cases: &[(&str, &MajorMode, &str, &str)] = &[
        (
            "mjs",
            &JS_MODULE_MODE,
            "export function needle() {}\nneedle(); // needle\n",
            "needle",
        ),
        (
            "js",
            &JS_MODE,
            "function needle() {}\nneedle();\n",
            "needle",
        ),
        (
            "tsx",
            &TSX_MODE,
            "const needle = () => <b/>;\nneedle();\n",
            "needle",
        ),
        (
            "py",
            &PYTHON_MODE,
            "def needle(): pass\nneedle()\n",
            "needle",
        ),
        ("go", &GO_MODE, "package main\nfunc needle() {}\n", "needle"),
        (
            "el",
            &EMACS_LISP_MODE,
            "(defun needle () nil)\n(needle)\n",
            "needle",
        ),
        ("c", &C_MODE, "int needle(void) { return 1; }\n", "needle"),
        (
            "sh",
            &BASH_MODE,
            "needle() { echo ok; }\nneedle\n",
            "needle",
        ),
        (
            "sql",
            &SQL_MODE,
            "CREATE TABLE needle (id INTEGER);\nSELECT * FROM needle;\n",
            "needle",
        ),
        ("hs", &HASKELL_MODE, "needle x = x\n", "needle"),
        ("hs-boot", &HASKELL_MODE, "needle :: Int -> Int\n", "needle"),
        (
            "lean",
            &LEAN_MODE,
            "def needle : Nat := 1\n#check needle\n",
            "needle",
        ),
        (
            "nu",
            &NUSHELL_MODE,
            "def needle [] { 1 }\nneedle\n",
            "needle",
        ),
        (
            "tex",
            &LATEX_MODE,
            "\\section{Résumé}\\label{sec:needle}\n\\ref{sec:needle}\n",
            "sec:needle",
        ),
        (
            "tex",
            &LATEX_MODE,
            "\\newcommand{\\needle}{value}\n\\needle{}\n",
            "\\needle",
        ),
    ];
    let root =
        std::env::temp_dir().join(format!("pere-xref-language-facts-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for (index, (extension, mode, text, name)) in cases.iter().enumerate() {
        let directory = root.join(index.to_string());
        std::fs::create_dir_all(&directory).unwrap();
        let definition = directory.join(format!("definition.{extension}"));
        std::fs::write(&definition, text).unwrap();
        let query = XrefQuery {
            catalog: crate::test_fixtures::catalog(),
            mode,
            ..rust_query(&directory, &definition, name)
        };
        let found = search(&WorkerPermit::for_test(), &query).unwrap();
        assert_eq!(found.len(), 1, "{}: {found:?}", mode.label);
        let byte = text.find(name).unwrap();
        let start = text[..byte].rfind('\n').map_or_default(|at| at + 1);
        assert_eq!(found[0].column, Some(text[start..byte].chars().count() + 1));
        assert_eq!(found[0].line, text[..byte].matches('\n').count() + 1);
    }
    // A module origin must find a declaration in a plain JavaScript file.
    let directory = root.join("family");
    std::fs::create_dir_all(&directory).unwrap();
    let origin = directory.join("caller.mjs");
    let target = directory.join("definition.js");
    std::fs::write(&origin, "needle();\n").unwrap();
    std::fs::write(&target, "export function needle() {}\n").unwrap();
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        mode: &JS_MODULE_MODE,
        ..rust_query(&directory, &origin, "needle")
    };
    assert_eq!(
        search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
        target
    );
    let origin = directory.join("caller.hs");
    let target = directory.join("definition.hs-boot");
    std::fs::write(&origin, "caller = needle 1\n").unwrap();
    std::fs::write(&target, "needle :: Int -> Int\n").unwrap();
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        mode: mode_for(&origin),
        ..rust_query(&directory, &origin, "needle")
    };
    assert_eq!(
        search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
        target
    );
    std::fs::write(
        &target,
        "needle :: Int -> Int\nneedle 0 = 0\nneedle x = x\n",
    )
    .unwrap();
    let locations = search(&WorkerPermit::for_test(), &query).unwrap();
    assert_eq!(
        locations
            .iter()
            .map(|location| (location.line, location.column))
            .collect::<Vec<_>>(),
        [(1, Some(1)), (2, Some(1)), (3, Some(1))]
    );
    std::fs::write(
        &target,
        "data Pair a = a `MkPair` a\nleft `combine` right = left + right\n",
    )
    .unwrap();
    std::fs::write(
        &origin,
        "caller x y = x `combine` y\nother x y = x `MkPair` y\n",
    )
    .unwrap();
    for (name, line, column) in [("MkPair", 1, 18), ("combine", 2, 7)] {
        let query = XrefQuery {
            catalog: crate::test_fixtures::catalog(),
            mode: mode_for(&origin),
            ..rust_query(&directory, &origin, name)
        };
        let locations = search(&WorkerPermit::for_test(), &query).unwrap();
        assert_eq!(locations.len(), 1, "{name}: {locations:?}");
        assert_eq!(
            (&locations[0].path, locations[0].line, locations[0].column),
            (&target, line, Some(column))
        );
    }
    let origin = directory.join("caller.ts");
    let target = directory.join("jsx.tsx");
    std::fs::write(&origin, "jsx_needle();\n").unwrap();
    std::fs::write(&target, "export const jsx_needle = () => <b/>;\n").unwrap();
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        mode: &TYPESCRIPT_MODE,
        ..rust_query(&directory, &origin, "jsx_needle")
    };
    assert_eq!(
        search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
        target
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn multiline_comments_and_string_contents_are_not_definitions() {
    let root = std::env::temp_dir().join(format!("pere-xref-syntax-proof-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("proof.rs");
    std::fs::write(
        &path,
        "/*\nfn needle() {}\n*/\nconst TEXT: &str = r#\"\nfn needle() {}\n\"#;\nfn needle() {}\n",
    )
    .unwrap();
    let found = search(
        &WorkerPermit::for_test(),
        &rust_query(&root, &path, "needle"),
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].line, 7);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn comments_and_strings_on_the_line_are_not_code() {
    let rust = &pere_lang::definition_rules::RUST.syntax;
    let at = |line: &str| line.find("x").unwrap();
    for line in ["x()", "f(\"a\\\"\", x)", "/* c */ x", "'a' x"] {
        assert!(in_code(rust, line, at(line)), "{line:?}");
    }
    for line in ["// x", "f(); // x", "\"a x\"", "/* x */", "\"\\\" x\""] {
        assert!(!in_code(rust, line, at(line)), "{line:?}");
    }
    // A quote in a character literal opens no string.
    for line in ["f('\"', x)", "f('\\'', x)", "fn f<'a>(x: &'a str)"] {
        assert!(in_code(rust, line, at(line)), "{line:?}");
    }
    let lisp = &pere_lang::definition_rules::EMACS_LISP.syntax;
    assert!(!in_code(lisp, "(f) ; x", 6));
    assert!(in_code(lisp, "(f ?\" x)", 6));
    assert!(in_code(lisp, "(f ?\\\" x)", 7));
    let python = &pere_lang::definition_rules::PYTHON.syntax;
    assert!(!in_code(python, "'x'", 1));
    assert!(!in_code(python, "# x", 2));
}

/// A temporary project of `files`, removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(tag: &str, files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!("pere-xref-{tag}-{}", std::process::id()));
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Self(root.canonicalize().unwrap())
    }

    /// A query for the name at the first occurrence of `at` in `file`,
    /// point on its first character.
    fn query(&self, mode: &'static MajorMode, file: &str, at: &str, name: &str) -> XrefQuery {
        let origin = self.0.join(file);
        let text = std::fs::read_to_string(&origin).unwrap();
        let point = text.find(at).unwrap() + at.find(name).unwrap();
        XrefQuery {
            catalog: crate::test_fixtures::catalog(),
            identifier: name.to_owned(),
            origin_line: text[..point].matches('\n').count() + 1,
            origin,
            mode,
            root: self.0.clone(),
            source: Some(Arc::new(crate::resource::ResourceBytes::new(
                text.into_bytes(),
            ))),
            point: Some(point),
        }
    }

    /// What dumb-jump answers for `query`, as file names and lines.
    fn answer(&self, query: &XrefQuery) -> (&'static str, Vec<(String, usize)>) {
        let places = |found: Vec<Location>| {
            found
                .iter()
                .map(|at| {
                    let file = at.path.strip_prefix(&self.0).unwrap();
                    (file.to_string_lossy().into_owned(), at.line)
                })
                .collect()
        };
        match DumbJump
            .definitions(query, &WorkerPermit::for_test())
            .unwrap()
        {
            Answer::Found(found) => ("found", places(found)),
            Answer::Mentions(found) => ("mentions", places(found)),
            Answer::Pass => ("pass", Vec::new()),
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rg_available() -> bool {
    Command::new("rg").arg("--version").output().is_ok()
}

#[test]
fn the_use_context_narrows_rust_definitions() {
    if !rg_available() {
        return;
    }
    let project = Project::new(
        "rust-context",
        &[
            (
                "lib.rs",
                "pub struct Items {\n    len: usize,\n}\n\nimpl Items {\n    pub const fn len(&self) -> usize {\n        3\n    }\n}\n\npub mod core {}\n\npub(crate) const fn core() {}\n\npub enum Answer {\n    Found(u8),\n    Pass,\n}\n",
            ),
            (
                "uses.rs",
                "fn f(items: Items) -> Answer {\n    items.len();\n    items.len;\n    core::x();\n    core();\n    Found(1)\n}\n",
            ),
        ],
    );
    let ask =
        |at: &str, name: &str| project.answer(&project.query(&RUST_MODE, "uses.rs", at, name));
    let lib = |line: usize| ("found", vec![("lib.rs".to_owned(), line)]);
    assert_eq!(ask("items.len()", "len"), lib(6));
    assert_eq!(ask("items.len;", "len"), lib(2));
    assert_eq!(ask("core::x", "core"), lib(11));
    assert_eq!(ask("core()", "core"), lib(13));
    assert_eq!(ask("Found(1)", "Found"), lib(16));
    // A type position keeps only the type.
    assert_eq!(ask("-> Answer", "Answer"), lib(15));
}

#[test]
fn lines_matching_only_a_rule_head_do_not_crowd_out_definitions() {
    if !rg_available() {
        return;
    }
    // Each call line matches the field and variable rules' heads (the
    // name at the start of a line), so `rg` reports it; only the whole
    // rules can tell it is no definition.
    let calls = "    search(1);\n".repeat(120);
    let defs = format!("fn caller() {{\n{calls}}}\n\npub fn search() {{}}\n");
    let project = Project::new(
        "crowded",
        &[
            ("defs.rs", &defs),
            ("use.rs", "fn u() {\n    search();\n}\n"),
        ],
    );
    let query = project.query(&RUST_MODE, "use.rs", "search()", "search");
    assert_eq!(
        project.answer(&query),
        ("found", vec![("defs.rs".to_owned(), 124)])
    );
}

#[test]
fn lisp_names_keep_their_hyphens_and_calls_find_functions() {
    if !rg_available() {
        return;
    }
    let project = Project::new(
        "elisp",
        &[
            (
                "pere.el",
                "(defvar pere-open nil)\n(defun pere-open (file) file)\n(defun pere-open-file (file) file)\n(defun pere-open* (file) file)\n",
            ),
            (
                "use.el",
                "(pere-open \"a\")\n(setq x pere-open)\n(pere-open* 1)\n",
            ),
        ],
    );
    let ask =
        |at: &str, name: &str| project.answer(&project.query(&EMACS_LISP_MODE, "use.el", at, name));
    let pere = |line: usize| ("found", vec![("pere.el".to_owned(), line)]);
    assert_eq!(ask("(pere-open \"a\")", "pere-open"), pere(2));
    assert_eq!(ask("pere-open)", "pere-open"), pere(1));
    // A name ending in punctuation, which has no word boundary.
    assert_eq!(ask("(pere-open* 1)", "pere-open*"), pere(4));
}

#[test]
fn a_name_no_rule_finds_answers_with_its_mentions_outside_comments() {
    if !rg_available() {
        return;
    }
    let project = Project::new(
        "mentions",
        &[
            (
                "a.rs",
                "fn f() {\n    helper!(x);\n    // helper here\n    let s = \"helper\";\n}\n",
            ),
            ("b.rs", "fn g() {\n    helper!(y);\n    helper!(z);\n}\n"),
        ],
    );
    let b = |line: usize| ("b.rs".to_owned(), line);
    // Other files read by path and line, not by distance from point.
    let query = project.query(&RUST_MODE, "a.rs", "helper!(x)", "helper");
    assert_eq!(project.answer(&query), ("mentions", vec![b(2), b(3)]));
    // The origin's own file comes first.
    let from_b = project.query(&RUST_MODE, "b.rs", "helper!(z)", "helper");
    assert_eq!(
        project.answer(&from_b),
        ("mentions", vec![b(2), ("a.rs".to_owned(), 2)])
    );
    let references = search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
    assert_eq!(references.len(), 3, "{references:?}");
}

#[test]
fn lexical_references_list_whole_symbols() {
    if Command::new("rg").arg("--version").output().is_err() {
        return;
    }
    let root = std::env::temp_dir().join(format!("pere-xref-refs-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("b.rs");
    std::fs::write(
        root.join("a.rs"),
        "fn x() { make_item(); }\nfn y() { make_item_too(); }\n",
    )
    .unwrap();
    std::fs::write(
        &origin,
        "fn z() {}\npub fn make_item() {}\nfn w() { make_item() }\n",
    )
    .unwrap();
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        origin_line: 3,
        ..rust_query(&root, &origin, "make_item")
    };
    let found = search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
    let mut places: Vec<_> = found
        .iter()
        .map(|at| {
            (
                at.path.file_name().unwrap().to_string_lossy().into_owned(),
                at.line,
                at.column,
            )
        })
        .collect();
    places.sort();
    assert_eq!(
        places,
        [
            ("a.rs".to_owned(), 1, Some(10)),
            ("b.rs".to_owned(), 2, Some(8)),
            ("b.rs".to_owned(), 3, Some(10)),
        ]
    );
    let origin = root.join("caller.hs");
    std::fs::write(
        &origin,
        "caller = needle' 1\n-- needle'\ntext = \"needle'\"\n",
    )
    .unwrap();
    std::fs::write(root.join("decl.hs-boot"), "needle' :: Int -> Int\n").unwrap();
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        mode: crate::mode::mode_for(&origin),
        ..rust_query(&root, &origin, "needle'")
    };
    let found = search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
    let places: Vec<_> = found
        .iter()
        .map(|at| {
            (
                at.path.file_name().unwrap().to_string_lossy().into_owned(),
                at.line,
                at.column,
            )
        })
        .collect();
    assert_eq!(
        places,
        [
            ("caller.hs".to_owned(), 1, Some(10)),
            ("decl.hs-boot".to_owned(), 1, Some(1))
        ]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rg_finds_project_definition_without_matching_uses() {
    if Command::new("rg").arg("--version").output().is_err() {
        return;
    }
    let root = std::env::temp_dir().join(format!("pere-xref-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("caller.rs");
    let definition = root.join("definition.rs");
    std::fs::write(&origin, "fn caller() { make_item(); }\n").unwrap();
    std::fs::write(&definition, "pub(crate) fn make_item() {}\n").unwrap();
    std::fs::write(root.join("other.rs"), "struct Make_item;\n").unwrap();
    let found = search(
        &WorkerPermit::for_test(),
        &rust_query(&root, &origin, "make_item"),
    )
    .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, definition);
    assert_eq!(found[0].line, 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn definition_search_excludes_generated_directories_after_mode_globs() {
    if Command::new("rg").arg("--version").output().is_err() {
        return;
    }
    let base = std::env::temp_dir().join(format!("pere-xref-exclusions-{}", std::process::id()));
    // A second copy of the relative root must not accidentally resolve to the
    // same files, even when TMPDIR itself is short.
    let depth = std::env::current_dir().unwrap().components().count() + 2;
    let root = base.join(vec!["nested"; depth].join("/"));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(
        root.join(".gitignore"),
        "target/\nnode_modules/\nresult/\nignored.rs\n",
    )
    .unwrap();
    let paths = [
        "ordinary.rs",
        "ignored.rs",
        "nested/ordinary_nested.rs",
        "target/generated.rs",
        "node_modules/dependency.rs",
        "result/result.rs",
        "nested/target/generated.rs",
        "nested/node_modules/dependency.rs",
        "nested/result/result.rs",
        "nested/deeper/target/generated.rs",
    ];
    for path in paths {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fn needle() {}\n").unwrap();
    }
    std::fs::write(root.join("not_rust.txt"), "fn needle() {}\n").unwrap();
    let cwd = std::env::current_dir().unwrap();
    let mut relative = PathBuf::new();
    for component in cwd.components() {
        if matches!(component, std::path::Component::Normal(_)) {
            relative.push("..");
        }
    }
    relative.push(root.strip_prefix("/").unwrap());
    // Repeat without ignores: explicit exclusions must stand on their own.
    for ignored in [true, false] {
        if !ignored {
            std::fs::remove_file(root.join(".gitignore")).unwrap();
        }
        for search_root in [&root, &relative] {
            let search_root = search_root.clone();
            let absolute_root = search_root.is_absolute();
            let origin = root.join("ordinary.rs");
            let found = WorkerJob::spawn_with_deadline(
                "Definition exclusion regression",
                SEARCH_DEADLINE,
                move |permit| search(permit, &rust_query(&search_root, &origin, "needle")),
            )
            .wait_result()
            .unwrap();
            if absolute_root {
                let mut paths: Vec<_> = found
                    .iter()
                    .map(|candidate| candidate.path.clone())
                    .collect();
                paths.sort();
                let mut expected = vec![
                    root.join("ordinary.rs"),
                    root.join("ignored.rs"),
                    root.join("nested/ordinary_nested.rs"),
                ];
                expected.sort();
                assert_eq!(paths, expected);
            }
            let mut names: Vec<_> = found
                .iter()
                .map(|candidate| {
                    candidate
                        .path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            names.sort();
            assert_eq!(names, ["ignored.rs", "ordinary.rs", "ordinary_nested.rs"]);
        }
    }
    std::fs::remove_dir_all(base).unwrap();
}

/// Times definition searches over this repository from `src/tui.rs`,
/// with point on each name's first whole occurrence there. Comparisons
/// use the frozen-repository recipe in `docs/context/measurement.org`;
/// the live checkout is for exploratory runs. Run with
/// `scripts/guarded-cargo test --release dumb_jump_cost -- --ignored --nocapture`.
/// `PERE_DUMB_JUMP_NAMES` (comma-separated) and `PERE_DUMB_JUMP_ROUNDS`
/// override the defaults.
#[test]
#[ignore]
fn dumb_jump_cost() {
    let var = |name: &str| std::env::var(name).ok();
    let names = var("PERE_DUMB_JUMP_NAMES")
        .unwrap_or_else(|| "poll,Location,search,run_core,MajorMode,core,len".into());
    let rounds: usize = var("PERE_DUMB_JUMP_ROUNDS").map_or(9, |rounds| rounds.parse().unwrap());
    let origin = std::fs::canonicalize("src/tui.rs").unwrap();
    let root = std::fs::canonicalize(".").unwrap();
    let text = std::fs::read_to_string(&origin).unwrap();
    let source = Arc::new(crate::resource::ResourceBytes::new(
        text.as_bytes().to_vec(),
    ));
    for name in names.split(',') {
        let point = text
            .match_indices(name)
            .map(|(at, _)| at)
            .find(|at| {
                let line_start = text[..*at].rfind('\n').map_or_default(|end| end + 1);
                let line_end = text[*at..].find('\n').map_or(text.len(), |end| at + end);
                super::super::name_offsets(&text[line_start..line_end], name, &RUST_MODE)
                    .any(|offset| line_start + offset == *at)
            })
            .unwrap_or(0);
        let query = XrefQuery {
            catalog: crate::test_fixtures::catalog(),
            identifier: name.to_owned(),
            origin: origin.clone(),
            origin_line: text[..point].matches('\n').count() + 1,
            mode: &RUST_MODE,
            root: root.clone(),
            source: Some(Arc::clone(&source)),
            point: Some(point),
        };
        let mut times = Vec::new();
        let mut found = 0;
        for _ in 0..rounds {
            let started = std::time::Instant::now();
            let answer = DumbJump
                .definitions(&query, &WorkerPermit::for_test())
                .unwrap();
            times.push(started.elapsed());
            found = match answer {
                Answer::Found(locations) => locations.len(),
                _ => 0,
            };
        }
        times.sort();
        println!(
            "{name}: median {:?}, max {:?}, {found} found",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}

#[test]
fn a_non_utf8_file_name_is_kept_as_bytes() {
    // "caf\xe9.rs" in base64.
    let line = r#"{"type":"match","data":{"path":{"bytes":"Y2Fm6S5ycw=="},"lines":{"text":"fn x() {}\n"},"line_number":1}}"#;
    let candidate = hit_from_json(line, Path::new("/repo"), "x", &RUST_MODE)
        .unwrap()
        .location;
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(candidate.path.as_os_str().as_bytes(), b"/repo/caf\xe9.rs");
    assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
}

#[test]
fn candidates_and_hits_take_their_mode_from_the_session_catalog() {
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    if !rg_available() {
        return;
    }
    let project = Project::new(
        "registered",
        &[
            ("caller.rs", "fn caller() { make_item(); }\n"),
            ("lib.derived", "pub fn make_item() {}\n"),
        ],
    );
    fn rust_family(mode: &mut MajorMode) {
        mode.xref_family = Some(&RUST_MODE);
    }
    let (derived, _) = registered_catalog(DerivedMode {
        adjust: rust_family,
        ..DerivedMode::of(&RUST_MODE)
    });
    let mut query = project.query(&RUST_MODE, "caller.rs", "make_item", "make_item");
    assert_ne!(project.answer(&query).0, "found");
    // A registered Rust-derived suffix is searched and parsed as Rust.
    query.catalog = derived;
    assert_eq!(
        project.answer(&query),
        ("found", vec![("lib.derived".to_owned(), 1)])
    );
    // A registered non-Rust mode replacing `.rs` keeps its files out of a
    // Rust query, although the built-in `*.rs` glob still lists them.
    std::fs::write(project.0.join("other.rs"), "pub fn make_item() {}\n").unwrap();
    query.catalog = crate::test_fixtures::catalog();
    assert_eq!(
        project.answer(&query),
        ("found", vec![("other.rs".to_owned(), 1)])
    );
    let (replaced, _) = registered_catalog(DerivedMode {
        rules: &[pere_core::rules::Pattern::Extension("rs")],
        ..DerivedMode::of(&pere_lang::modes::PYTHON_MODE)
    });
    query.catalog = replaced;
    assert_ne!(project.answer(&query).0, "found");
}

#[test]
fn registered_file_names_are_discovered_literally() {
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    if !rg_available() {
        return;
    }
    static RULES: [pere_core::rules::Pattern<'static>; 2] = [
        pere_core::rules::Pattern::Name("lib[1]"),
        pere_core::rules::Pattern::Name("!defs"),
    ];
    fn rust_family(mode: &mut MajorMode) {
        mode.xref_family = Some(&RUST_MODE);
    }
    let project = Project::new(
        "literal-names",
        &[
            ("caller.rs", "fn caller() { make_item(); other_item(); }\n"),
            ("lib[1]", "pub fn make_item() {}\n"),
            ("!defs", "pub fn other_item() {}\n"),
            // What a glob reading of `lib[1]` would match instead.
            ("lib1", "pub fn make_item() {}\n"),
        ],
    );
    let (catalog, _) = registered_catalog(DerivedMode {
        rules: &RULES,
        adjust: rust_family,
        ..DerivedMode::of(&RUST_MODE)
    });
    let mut query = project.query(&RUST_MODE, "caller.rs", "make_item", "make_item");
    query.catalog = catalog.clone();
    assert_eq!(
        project.answer(&query),
        ("found", vec![("lib[1]".to_owned(), 1)])
    );
    let mut query = project.query(&RUST_MODE, "caller.rs", "other_item", "other_item");
    query.catalog = catalog;
    assert_eq!(
        project.answer(&query),
        ("found", vec![("!defs".to_owned(), 1)])
    );
}
