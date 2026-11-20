use super::*;
use pere_core::mode::Grammar;
use pere_lang::outline::declarations;
use pere_syntax::outline::{
    ELIDED, LabelRole, LabelSpan, QUALIFIED_MAX, TreeOutline, qualification, qualify,
};
use std::path::Path;

/// The outline of `source` in the mode the loader picks for `path`.
fn parse(path: &Path, source: &[u8]) -> Vec<Symbol> {
    super::parse(crate::mode::mode_for(path), source).unwrap()
}

#[test]
fn rust_declaration_roles_cover_nested_and_unicode_labels() {
    let symbols = super::parse(
        &pere_lang::modes::RUST_MODE,
        "struct Café;\nimpl<T> Display for Café { fn show(&self) {} }\nconst READY: bool = true;\n"
            .as_bytes(),
    )
    .unwrap();
    let roles = |symbol: &Symbol, qualified: bool| {
        let (label, spans) = if qualified {
            (&symbol.qualified, &symbol.qualified_spans)
        } else {
            (&symbol.label, &symbol.label_spans)
        };
        spans
            .iter()
            .filter(|span| span.role == LabelRole::Keyword)
            .map(|span| label[span.bytes.clone()].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(roles(&symbols[0], false), ["struct"]);
    assert_eq!(roles(&symbols[1], false), ["impl", "for"]);
    assert_eq!(roles(&symbols[2], true), ["impl", "for", "fn"]);
    assert_eq!(roles(&symbols[3], false), ["const"]);
    for symbol in &symbols {
        for (text, spans) in [
            (&symbol.label, &symbol.label_spans),
            (&symbol.qualified, &symbol.qualified_spans),
        ] {
            assert_eq!(spans.first().unwrap().bytes.start, 0);
            assert_eq!(spans.last().unwrap().bytes.end, text.len());
            assert!(
                spans
                    .iter()
                    .all(|span| text.get(span.bytes.clone()).is_some())
            );
            assert!(
                spans
                    .windows(2)
                    .all(|pair| pair[0].bytes.end <= pair[1].bytes.start)
            );
        }
    }
    let other = super::parse(&pere_lang::modes::PYTHON_MODE, b"def run():\n    pass\n").unwrap();
    assert!(other[0].label_spans.is_empty());
    assert!(other[0].qualified_spans.is_empty());
}

#[test]
fn declaration_start_bytes_distinguish_same_line_and_piece_offsets() {
    let source = b"// header\nmod a { mod b {\n fn inside() {}\n} }\nfn tail() {}\n";
    let (whole, pieces) = whole_and_by_piece(&declaration_grammar(&RUST), source, 18);
    assert_eq!(whole, pieces);
    let starts: Vec<_> = whole.iter().map(|symbol| symbol.start_byte).collect();
    assert_eq!(starts, [10, 18, 27, 46]);
    assert_eq!(&source[starts[1]..starts[1] + 5], b"mod b");
}

#[test]
fn tree_rows_use_stars_for_depth_and_no_glyphs() {
    let source = b"mod api {\n struct Item;\n impl Item {\n  fn go(&self) {}\n }\n}\n";
    let rows: Vec<String> = parse(Path::new("x.rs"), source)
        .iter()
        .map(Symbol::tree_row)
        .collect();
    assert!(rows[0].starts_with("    1 * "), "{rows:?}");
    assert!(rows[1].starts_with("    2 ** "), "{rows:?}");
    assert!(rows.iter().all(|row| row.is_ascii()), "{rows:?}");
}

#[test]
fn rust_outline_preserves_hierarchy_and_lines() {
    let source = b"mod api {\n struct Item;\n impl Item {\n  fn go(&self) {}\n }\n}\n";
    let symbols = parse(Path::new("x.rs"), source);
    assert!(
        symbols
            .iter()
            .any(|s| s.line == 1 && s.label.contains("api"))
    );
    assert!(
        symbols
            .iter()
            .any(|s| s.line == 2 && s.depth == 1 && s.label.contains("Item"))
    );
    assert!(
        symbols
            .iter()
            .any(|s| s.line == 4 && s.depth >= 2 && s.label.contains("go"))
    );
    assert!(
        symbols
            .iter()
            .any(|s| s.qualified.contains("api / impl Item / fn go")),
        "{symbols:?}"
    );
}

#[test]
fn python_and_typescript_have_nested_methods() {
    for (path, source, method) in [
        (
            "x.py",
            "class Thing:\n    def run(self):\n        pass\n",
            "run",
        ),
        ("x.ts", "class Thing {\n  run() {}\n}\n", "run"),
    ] {
        let symbols = parse(Path::new(path), source.as_bytes());
        assert!(
            symbols
                .iter()
                .any(|s| s.line == 2 && s.depth > 0 && s.label.contains(method)),
            "{symbols:?}"
        );
    }
}

#[test]
fn javascript_arrow_function_and_go_type_are_indexed() {
    let js = parse(Path::new("x.js"), b"const run = () => 1;\n");
    assert!(
        js.iter().any(|symbol| symbol.label.contains("fn run")),
        "{js:?}"
    );
    let go = parse(
        Path::new("x.go"),
        b"package main\ntype Item struct{}\nfunc (x Item) Run() {}\n",
    );
    assert!(
        go.iter().any(|symbol| symbol.label.contains("type Item")),
        "{go:?}"
    );
    assert!(
        go.iter().any(|symbol| symbol.label.contains("Run")),
        "{go:?}"
    );
}

#[test]
fn structural_targets_use_hierarchy_and_reject_ambiguous_names() {
    let source = b"mod a { fn run() {} }\nmod b { fn run() {} }\n";
    let symbols = parse(Path::new("x.rs"), source);
    assert_eq!(resolve_target(&symbols, "symbol:a/run"), Ok(Some(1)));
    assert_eq!(resolve_target(&symbols, "*b/run"), Ok(Some(2)));
    assert_eq!(resolve_target(&symbols, "#b/run"), Ok(Some(2)));
    assert!(
        resolve_target(&symbols, "symbol:run")
            .unwrap_err()
            .contains("ambiguous")
    );
    assert_eq!(resolve_target(&symbols, "run"), Ok(None));
}

#[test]
fn json_keys_with_escaped_controls_become_safe_labels() {
    let source = br#"{
  "\u001b]2;PWNED-TITLE\u0007k": {"inner": 1},
  "\u009b31mred": {"inner": 2},
  "tab\tcr\rbidi\u202e": {"inner": 3}
}
"#;
    let symbols = parse(Path::new("evil.json"), source);
    let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
    assert!(labels.contains(&"?]2;PWNED-TITLE?k"), "{labels:?}");
    assert!(labels.contains(&"?31mred"), "{labels:?}");
    assert!(labels.contains(&"tab cr?bidi?"), "{labels:?}");
    for symbol in &symbols {
        for text in [&symbol.label, &symbol.qualified] {
            assert!(
                !text.chars().any(|ch| ch.is_control() || ch == '\u{202E}'),
                "{text:?}"
            );
        }
    }
}

/// Runs `body` in a child process (this executable run again on `test`),
/// where a stack overflow aborts the child and fails the parent.
fn in_child_process(test: &str, body: impl FnOnce()) {
    const CHILD: &str = "PERE_OUTLINE_DEEP_CHILD";
    if std::env::var_os(CHILD).is_some() {
        body();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The JSON outline of `source`, built on a real worker thread.
fn json_outline_on_worker(source: String) -> Vec<Symbol> {
    crate::worker::WorkerJob::spawn("outline-test", move |_| {
        Ok(super::parse(
            crate::mode::mode_for(Path::new("deep.json")),
            source.as_bytes(),
        )
        .unwrap())
    })
    .wait_result()
    .unwrap()
}

#[test]
fn deeply_nested_json_arrays_survive_on_a_worker_stack() {
    in_child_process(
        "source_outline::tests::deeply_nested_json_arrays_survive_on_a_worker_stack",
        || {
            let depth = 4000;
            let symbols =
                json_outline_on_worker(format!("{}{{}}{}", "[".repeat(depth), "]".repeat(depth)));
            assert_eq!(symbols[0].label, "[0]");
            assert_eq!(symbols[0].depth, 0);
            let marker = symbols.last().unwrap();
            assert!(marker.label.contains("omitted"), "{}", marker.label);
            assert_eq!(marker.depth, 256);
            assert_eq!(symbols.len(), 257);
            assert_eq!(
                symbols
                    .iter()
                    .filter(|s| s.label.contains("omitted"))
                    .count(),
                1
            );
        },
    );
}

#[test]
fn deeply_nested_json_objects_survive_on_a_worker_stack() {
    in_child_process(
        "source_outline::tests::deeply_nested_json_objects_survive_on_a_worker_stack",
        || {
            let depth = 4000;
            let symbols = json_outline_on_worker(format!(
                "{}{{}}{}",
                "{\"k\":".repeat(depth),
                "}".repeat(depth)
            ));
            assert_eq!(symbols[0].label, "k");
            assert_eq!(symbols[255].depth, 255);
            assert!(symbols.last().unwrap().label.contains("omitted"));
            assert!(symbols.len() <= 257);
        },
    );
}

#[test]
fn json_nesting_at_the_depth_limit_has_no_marker() {
    let source = format!("{}{}", "[".repeat(255) + "[]", "]".repeat(255));
    let symbols = parse(Path::new("edge.json"), source.as_bytes());
    assert_eq!(symbols.len(), 255);
    assert!(
        symbols
            .iter()
            .all(|symbol| !symbol.label.contains("omitted"))
    );
}

#[test]
fn json_outline_uses_container_paths_and_named_array_entries() {
    let source = br#"{
  "modules": [
    {"name": "datalog", "fixtures": {"main": {"hex": "abc"}},
     "calls": [{"label": "prepare", "input": "long scalar"}]}
  ]
}"#;
    let symbols = parse(Path::new("vectors.json"), source);
    let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "modules",
            "[0] datalog",
            "fixtures",
            "main",
            "calls",
            "[0] prepare"
        ]
    );
    assert_eq!(
        resolve_target(&symbols, "symbol:modules/datalog/calls/prepare"),
        Ok(Some(4))
    );
    assert_eq!(symbols[1].end_line, 4);
}

#[test]
fn toml_outline_nests_tables_and_exposes_keys() {
    let source = b"title = \"demo\"\n[package]\nname = \"pere\"\n[package.metadata]\nmode = \"fast\"\n[[package.items]]\nname = \"first\"\nvalue = 2\n";
    let symbols = parse(Path::new("Cargo.toml"), source);
    let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "title",
            "table package",
            "name",
            "table metadata",
            "mode",
            "array items · first",
            "name",
            "value"
        ],
        "{symbols:?}"
    );
    assert_eq!(symbols[1].end_line, 8);
    assert_eq!(
        resolve_target(&symbols, "symbol:package/metadata/mode"),
        Ok(Some(5))
    );
}

#[test]
fn toml_quoted_table_key_keeps_its_dot() {
    let symbols = parse(
        Path::new("settings.toml"),
        b"[\"host.name\"]\nvalue = 1\n[\"host.name\".child]\nactive = true\n",
    );
    assert_eq!(symbols[0].label, "table host.name");
    assert_eq!(symbols[2].label, "table child");
    assert_eq!(symbols[2].depth, 1);
}

#[test]
fn elisp_outline_indexes_top_level_and_grouped_definitions() {
    let source = b"(defcustom pere-theme 'dark \"Theme.\")\n(progn\n  (defun pere-open (file) file)\n  (defvar pere-cache nil))\n(use-package consult :ensure t)\n";
    let symbols = parse(Path::new("pere.el"), source);
    let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "defcustom pere-theme",
            "defun pere-open",
            "defvar pere-cache",
            "use-package consult"
        ],
        "{symbols:?}"
    );
    assert_eq!(resolve_target(&symbols, "symbol:pere-open"), Ok(Some(3)));
}

#[test]
fn rust_trait_impls_keep_the_trait_and_strip_generics_for_lookup() {
    let source = b"struct Foo<T>(T);\nimpl<T> Foo<T> {\n fn new() {}\n}\nimpl<T> Display for Foo<T> {\n fn fmt() {}\n}\nimpl<T> fmt::Debug for Foo<T> {\n fn fmt() {}\n}\n";
    let symbols = parse(Path::new("x.rs"), source);
    let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "struct Foo",
            "impl<T> Foo<T>",
            "fn new",
            "impl<T> Display for Foo<T>",
            "fn fmt",
            "impl<T> fmt::Debug for Foo<T>",
            "fn fmt"
        ]
    );
    assert_eq!(resolve_target(&symbols, "symbol:Foo/new"), Ok(Some(3)));
    assert_eq!(
        resolve_target(&symbols, "symbol:Display for Foo/fmt"),
        Ok(Some(6))
    );
    assert_eq!(
        resolve_target(&symbols, "symbol:Debug for Foo/fmt"),
        Ok(Some(9))
    );
    assert!(
        resolve_target(&symbols, "symbol:Foo/fmt")
            .unwrap_err()
            .contains("ambiguous")
    );
}

#[test]
fn go_methods_are_addressed_through_their_receiver() {
    let source = b"package main\ntype A struct{}\ntype B struct{}\nfunc (a A) String() string { return \"a\" }\nfunc (b *B) String() string { return \"b\" }\n";
    let symbols = parse(Path::new("x.go"), source);
    assert!(
        symbols
            .iter()
            .any(|symbol| symbol.label == "method (B) String"),
        "{symbols:?}"
    );
    assert_eq!(resolve_target(&symbols, "symbol:A/String"), Ok(Some(4)));
    assert_eq!(resolve_target(&symbols, "symbol:B/String"), Ok(Some(5)));
    assert!(
        resolve_target(&symbols, "symbol:String")
            .unwrap_err()
            .contains("ambiguous")
    );
}

#[test]
fn names_containing_a_slash_resolve_as_one_segment() {
    let elisp = parse(
        Path::new("x.el"),
        b"(defun my/open (file) file)\n(defun other () nil)\n",
    );
    assert_eq!(resolve_target(&elisp, "symbol:my/open"), Ok(Some(1)));
    let json = parse(
        Path::new("x.json"),
        b"{\n \"src/lib\": {\"a\": {}},\n \"src\": {\"lib\": {}}\n}\n",
    );
    assert_eq!(resolve_target(&json, "symbol:src/lib"), Ok(Some(2)));
}

#[test]
fn data_keys_match_whole_names_and_array_table_entries() {
    let json = parse(
        Path::new("x.json"),
        b"{\n \"user name\": {},\n \"other\": {}\n}\n",
    );
    assert!(
        resolve_target(&json, "symbol:name")
            .unwrap_err()
            .contains("not found")
    );
    assert_eq!(resolve_target(&json, "symbol:user name"), Ok(Some(2)));
    let toml = parse(
        Path::new("x.toml"),
        b"[package]\n[[package.items]]\nname = \"first\"\n[[package.items]]\nname = \"second\"\nvalue = 1\n",
    );
    assert_eq!(
        resolve_target(&toml, "symbol:package/second/value"),
        Ok(Some(6))
    );
    assert_eq!(resolve_target(&toml, "symbol:package/first"), Ok(Some(2)));
    assert!(
        resolve_target(&toml, "symbol:package/items")
            .unwrap_err()
            .contains("ambiguous")
    );
}

#[test]
fn toml_subtable_extends_only_its_own_array_element() {
    let source =
        b"[[items]]\nname = \"first\"\n[[items]]\nname = \"second\"\n[items.sub]\nkey = 1\n";
    let symbols = parse(Path::new("x.toml"), source);
    let ranges: Vec<_> = symbols
        .iter()
        .map(|symbol| (symbol.label.as_str(), symbol.line, symbol.end_line))
        .collect();
    assert_eq!(
        ranges,
        [
            ("array items · first", 1, 2),
            ("name", 2, 2),
            ("array items · second", 3, 6),
            ("name", 4, 4),
            ("table sub", 5, 6),
            ("key", 6, 6)
        ]
    );
}

#[test]
fn outlines_cover_enums_namespaces_signatures_macros_aliases_and_elisp_forms() {
    let labels = |path: &str, source: &str| -> Vec<String> {
        parse(Path::new(path), source.as_bytes())
            .into_iter()
            .map(|symbol| symbol.label)
            .collect()
    };
    assert_eq!(
        labels(
            "x.ts",
            "enum Color { Red }\nabstract class Shape {\n  abstract area(): number;\n}\nnamespace Geo {\n  export function scale() {}\n}\nexport default function () {}\n"
        ),
        [
            "enum Color",
            "class Shape",
            "method area",
            "namespace Geo",
            "fn scale",
            "export default"
        ]
    );
    assert_eq!(
        labels(
            "x.rs",
            "trait Speak {\n    fn speak(&self);\n}\nmacro_rules! square {\n    ($x:expr) => { $x * $x };\n}\nunion Bits { a: u32 }\n"
        ),
        ["trait Speak", "fn speak", "macro square", "union Bits"]
    );
    assert_eq!(
        labels("x.go", "package main\ntype Alias = string\n"),
        ["type Alias"]
    );
    assert_eq!(
        labels(
            "x.el",
            "(defalias 'my-open #'find-file)\n(cl-defstruct (person (:constructor make-person)) name)\n"
        ),
        ["defalias my-open", "cl-defstruct person"]
    );
}

#[test]
fn structural_names_are_the_last_path_segment() {
    assert_eq!(structural_name("symbol:a/b/run"), "run");
    assert_eq!(structural_name("#heading:Foo"), "Foo");
    assert_eq!(structural_name("*run"), "run");
}

#[test]
fn a_type_name_means_the_definition_not_its_impls() {
    let generic = parse(
        Path::new("x.rs"),
        b"struct Foo<T>(T);\nimpl<T> Foo<T> {\n fn new() {}\n}\nimpl<T> Clone for Foo<T> {\n fn clone(&self) -> Self { todo!() }\n}\n",
    );
    assert_eq!(resolve_target(&generic, "symbol:Foo"), Ok(Some(1)));
    assert_eq!(resolve_target(&generic, "symbol:Foo/new"), Ok(Some(3)));
    assert_eq!(
        resolve_target(&generic, "symbol:Clone for Foo"),
        Ok(Some(5))
    );
    let plain = parse(
        Path::new("x.rs"),
        b"struct Bar;\nimpl Bar {\n fn go() {}\n}\n",
    );
    assert_eq!(resolve_target(&plain, "symbol:Bar"), Ok(Some(1)));
    assert_eq!(resolve_target(&plain, "*Bar/go"), Ok(Some(3)));
    let only_impl = parse(Path::new("x.rs"), b"impl Remote {\n fn go() {}\n}\n");
    assert_eq!(resolve_target(&only_impl, "symbol:Remote"), Ok(Some(1)));
}

#[test]
fn default_export_of_a_name_adds_no_entry() {
    for path in ["x.ts", "x.js"] {
        let symbols = parse(
            Path::new(path),
            b"function run() {}\nconst api = { run };\nexport default run;\nexport default api.run;\n",
        );
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(labels, ["fn run"], "{path}");
    }
    let anonymous = parse(Path::new("x.js"), b"export default () => 1;\n");
    assert_eq!(anonymous[0].label, "export default");
}

/// A declaration outline over `grammar`, as a mode descriptor carries it.
fn declaration_grammar(grammar: &'static Grammar) -> TreeOutline {
    TreeOutline {
        grammar,
        outline: declarations,
        by_piece: true,
        nesting: None,
    }
}

static RUST: Grammar = Grammar::new("rust", || tree_sitter_rust::LANGUAGE.into());
static PYTHON: Grammar = Grammar::new("python", || tree_sitter_python::LANGUAGE.into());
static TYPESCRIPT: Grammar = Grammar::new("typescript", || {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
});
static GO: Grammar = Grammar::new("go", || tree_sitter_go::LANGUAGE.into());

/// The outline of `source` parsed whole and `piece` bytes at a time.
fn whole_and_by_piece(
    grammar: &TreeOutline,
    source: &[u8],
    piece: usize,
) -> (Vec<Symbol>, Vec<Symbol>) {
    let mut parser = grammar.parser().unwrap();
    let tree = parser.parse(source, None).unwrap();
    let whole = (grammar.outline)(tree.root_node(), source);
    (
        whole,
        grammar
            .symbols_by_piece_for_tests(&mut parser, source, piece)
            .unwrap(),
    )
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn a_source_parsed_in_pieces_has_the_same_outline_as_parsed_whole() {
    let rust = declaration_grammar(&RUST);
    let mut checked = 0;
    for (path, text) in crate::test_fixtures::sources() {
        if !path.ends_with(".rs") {
            continue;
        }
        for piece in [97, 1500, 20_000] {
            let (whole, pieces) = whole_and_by_piece(&rust, text.as_bytes(), piece);
            assert_eq!(whole, pieces, "{path} in pieces of {piece} bytes");
            checked += whole.len();
        }
    }
    assert!(checked > 1000, "the sources hold many symbols");
}

#[test]
fn pieces_keep_python_typescript_and_go_outlines() {
    let python = declaration_grammar(&PYTHON);
    let typescript = declaration_grammar(&TYPESCRIPT);
    let go = declaration_grammar(&GO);
    let cases: [(&TreeOutline, String); 3] = [
        (
            &python,
            "class A:\n    def f(self):\n        return 1\n\n\ndef g():\n    x = 1; y = 2\n    return x\n".repeat(40),
        ),
        (
            &typescript,
            "export class A {\n  run() {}\n}\nfunction g() { return 1 }; const h = () => 2;\ninterface I { a: number }\n".repeat(40),
        ),
        (
            &go,
            "package main\ntype T struct{}\nfunc (t T) Run() {}\nfunc g() {}\n".replace("package main\n", "").repeat(40).replacen("type", "package main\ntype", 1),
        ),
    ];
    for (grammar, text) in &cases {
        for piece in [1, 7, 61, 300] {
            let (whole, pieces) = whole_and_by_piece(grammar, text.as_bytes(), piece);
            assert!(!whole.is_empty());
            assert_eq!(whole, pieces, "pieces of {piece} bytes");
        }
    }
}

/// This process's peak resident size. Linux reads `VmHWM`, which `exec`
/// resets; its `ru_maxrss` keeps the forked parent's peak.
#[cfg(target_os = "linux")]
fn peak_resident_kib() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap()
}

/// This process's peak resident size; `ru_maxrss` is in bytes on macOS.
#[cfg(not(target_os = "linux"))]
fn peak_resident_kib() -> usize {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the rusage it is given.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: the call succeeded and filled the zeroed struct.
    let peak = unsafe { usage.assume_init() }.ru_maxrss as usize;
    if cfg!(target_os = "macos") {
        peak / 1024
    } else {
        peak
    }
}

/// Peak resident size of parsing a large source, read in a child process
/// that holds nothing else (the test executable run again on this test).
#[test]
fn a_large_source_is_parsed_in_pieces_so_its_tree_stays_small() {
    const CHILD: &str = "PERE_OUTLINE_PEAK_CHILD";
    let source_len = 8 << 20;
    if std::env::var_os(CHILD).is_some() {
        let item = "pub struct S<T> { pub v: T }\nimpl<T> S<T> {\n    pub fn get(&self) -> &T { &self.v }\n}\npub fn run(x: usize) -> usize { let y = x * 2; y + 1 }\n";
        let source = item.repeat(source_len / item.len() + 1);
        let symbols = parse(Path::new("big.rs"), source.as_bytes());
        assert!(symbols.len() > 1000);
        let peak_kib = peak_resident_kib();
        println!("PEAK_KIB={peak_kib}");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "source_outline::tests::a_large_source_is_parsed_in_pieces_so_its_tree_stays_small",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let peak_kib: usize = stdout
        .lines()
        .find_map(|line| line.split("PEAK_KIB=").nth(1))
        .unwrap_or_else(|| {
            panic!(
                "child printed no peak: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
        .parse()
        .unwrap();
    // One tree of the whole source is about thirty-five times its size
    // (nearly 500 MiB here; about 85 MiB with pieces); the pieces and the symbols stay under.
    // mimalloc peaks higher than glibc did (about 180 to 195 MiB against
    // 140): large vectors grow by copying where glibc remapped them, and
    // freed pages return only when their heap collects.
    assert!(
        peak_kib < 210 * 1024,
        "parsing {source_len} bytes peaked at {peak_kib} KiB"
    );
}

#[test]
fn typescript_declare_module_lists_its_signatures_under_the_bare_name() {
    let source = b"declare module \"foo\" {\n  export function bar(): void;\n  export interface Baz { a: number }\n}\ndeclare namespace Legacy {\n  function old(): void;\n}\nfunction over(a: string): void;\nfunction over(a: number): void;\nfunction over(a: any) {}\n";
    let symbols = parse(Path::new("x.d.ts"), source);
    let shown: Vec<_> = symbols
        .iter()
        .map(|symbol| (symbol.depth, symbol.label.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            (0, "namespace foo"),
            (1, "fn bar"),
            (1, "interface Baz"),
            (0, "namespace Legacy"),
            (1, "fn old"),
            (0, "fn over"),
        ]
    );
    assert_eq!(resolve_target(&symbols, "symbol:foo/bar"), Ok(Some(2)));
    assert_eq!(resolve_target(&symbols, "symbol:Legacy/old"), Ok(Some(6)));
    assert_eq!(resolve_target(&symbols, "symbol:over"), Ok(Some(10)));
}

/// Tree-sitter's trees come from mimalloc, the heap pool workers collect
/// after each job, not from libc `malloc`, whose per-thread arenas kept a
/// freed whole-source tree resident (C1075).
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn tree_sitter_allocates_from_the_process_heap() {
    unsafe extern "C" {
        // mimalloc's own entry point, linked through the `mimalloc` crate.
        fn mi_is_in_heap_region(ptr: *const std::ffi::c_void) -> bool;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let source = "fn shown() { let pair = (1, \"two\"); }\n".repeat(64);
    let tree = parser.parse(&source, None).unwrap();
    let root = tree.root_node().into_raw().id;
    let tree = tree.into_raw();
    let parser = parser.into_raw();
    // SAFETY: mi_is_in_heap_region only compares an address with mimalloc's
    // reserved regions; it does not dereference it.
    let owned = |ptr: *const std::ffi::c_void| unsafe { mi_is_in_heap_region(ptr) };
    let found = [
        ("tree", owned(tree.cast())),
        ("root subtree", owned(root)),
        ("parser", owned(parser.cast())),
    ];
    // SAFETY: both pointers came from into_raw above and are released once.
    drop(unsafe { tree_sitter::Tree::from_raw(tree) });
    drop(unsafe { tree_sitter::Parser::from_raw(parser) });
    assert_eq!(
        found,
        [("tree", true), ("root subtree", true), ("parser", true)]
    );
}

fn span(bytes: std::ops::Range<usize>, role: LabelRole) -> LabelSpan {
    LabelSpan { bytes, role }
}

#[test]
fn qualify_joins_short_names_and_moves_label_spans_after_the_parent() {
    let (root, root_spans) = qualify(None, "mod a", &[span(0..3, LabelRole::Keyword)]);
    assert_eq!(root, "mod a");
    assert_eq!(root_spans, [span(0..3, LabelRole::Keyword)]);
    let (child, child_spans) = qualify(
        Some((&root, &root_spans)),
        "fn b",
        &[span(0..2, LabelRole::Keyword), span(3..4, LabelRole::Name)],
    );
    assert_eq!(child, "mod a / fn b");
    assert_eq!(
        child_spans,
        [
            span(0..3, LabelRole::Keyword),
            span(8..10, LabelRole::Keyword),
            span(11..12, LabelRole::Name),
        ]
    );
}

#[test]
fn qualify_keeps_the_nearest_ancestors_that_fit() {
    let key = |n: usize| format!("{n:02}{}", "k".repeat(28));
    let mut parent: Option<(String, Vec<LabelSpan>)> = None;
    let mut full = String::new();
    for n in 0..12 {
        let label = key(n);
        let spans = [span(0..2, LabelRole::Name)];
        let (qualified, qualified_spans) = qualify(
            parent
                .as_ref()
                .map(|(name, spans)| (name.as_str(), spans.as_slice())),
            &label,
            &spans,
        );
        full = if full.is_empty() {
            label.clone()
        } else {
            format!("{full} / {label}")
        };
        assert!(qualified.len() <= QUALIFIED_MAX, "{qualified}");
        if full.len() <= QUALIFIED_MAX {
            assert_eq!(qualified, full);
        } else {
            // The nearest ancestors after the elision: the full name's tail,
            // cut at a separator, as long as it fits.
            let tail = qualified.strip_prefix(ELIDED).expect("elided");
            assert!(full.ends_with(&format!(" / {tail}")), "{qualified}");
            assert!(ELIDED.len() + tail.len() + " / ".len() + key(0).len() > QUALIFIED_MAX);
        }
        // Every span still covers a two-digit number, its own label's included.
        assert!(
            qualified_spans
                .iter()
                .all(|span| qualified[span.bytes.clone()].parse::<usize>().is_ok())
        );
        assert_eq!(
            &qualified[qualified_spans.last().unwrap().bytes.clone()],
            &label[..2]
        );
        parent = Some((qualified, qualified_spans));
    }
    // A label too long for any ancestor keeps only the elision.
    let long = "x".repeat(QUALIFIED_MAX);
    let (qualified, spans) = qualify(
        parent
            .as_ref()
            .map(|(name, spans)| (name.as_str(), spans.as_slice())),
        &long,
        &[span(0..1, LabelRole::Name)],
    );
    assert_eq!(qualified, format!("{ELIDED}{long}"));
    assert_eq!(
        spans,
        [span(ELIDED.len()..ELIDED.len() + 1, LabelRole::Name)]
    );
}

/// The heap an outline holds: its entries and every string and list they own.
fn outline_bytes(symbols: &Vec<Symbol>) -> usize {
    let spans = |spans: &Vec<LabelSpan>| spans.capacity() * std::mem::size_of::<LabelSpan>();
    symbols.capacity() * std::mem::size_of::<Symbol>()
        + symbols
            .iter()
            .map(|symbol| {
                symbol.label.capacity()
                    + symbol.qualified.capacity()
                    + symbol.name.capacity()
                    + spans(&symbol.label_spans)
                    + spans(&symbol.qualified_spans)
                    + symbol.aliases.capacity() * std::mem::size_of::<String>()
                    + symbol.aliases.iter().map(String::capacity).sum::<usize>()
                    + symbol.scope.as_ref().map_or_default(String::capacity)
            })
            .sum::<usize>()
}

/// The decoder fuzzing spike's input: 255 nested objects with 72-character
/// keys above 8,000 empty arrays. Every array's qualified name used to repeat
/// all 255 keys, about 20 KB an entry, so the outline of this 44 KB file
/// took 180 MB.
const DEEP_KEYS_JSON: &str = include_str!("../../tests/fixtures/outline/json-deep-keys.json");

#[test]
fn deep_json_keys_cost_a_bounded_multiple_of_the_text() {
    let symbols = parse(Path::new("deep-keys.json"), DEEP_KEYS_JSON.as_bytes());
    assert_eq!(symbols.len(), 255 + 8000);
    assert!(
        symbols
            .iter()
            .all(|symbol| symbol.qualified.len() <= QUALIFIED_MAX)
    );
    let leaf = symbols.last().unwrap();
    assert_eq!(leaf.depth, 255);
    assert!(leaf.qualified.starts_with(ELIDED), "{}", leaf.qualified);
    assert!(leaf.qualified.ends_with(" / [7999]"), "{}", leaf.qualified);
    // Each three-byte `[],` is one entry, so the entries alone (with the
    // list's spare capacity) cost about seventy-five bytes a byte of text,
    // and each qualified name adds at most QUALIFIED_MAX, about eighty more:
    // 122 a byte here, where the whole ancestry in every name was about
    // 3,500 and grew with the nesting.
    let bytes = outline_bytes(&symbols);
    let per_byte = bytes / DEEP_KEYS_JSON.len();
    assert!(
        per_byte <= 160,
        "{bytes} outline bytes for {} bytes of JSON ({per_byte} a byte)",
        DEEP_KEYS_JSON.len()
    );
}

/// A JSON document like the guest-boundary measurements' corpus: modules
/// with nested objects, named array entries, escapes and non-ASCII keys.
pub(super) fn synthetic_json(bytes: usize) -> String {
    let mut out = String::from("{\n  \"modules\": [\n");
    let mut item = 0usize;
    while out.len() < bytes {
        if item > 0 {
            out.push_str(",\n");
        }
        let n = item;
        out.push_str(&format!(
            "    {{\"name\": \"module_{n}\", \"id\": {n}, \"note\": \"tab\\tquote\\\" é {n}\",\n     \
             \"fixtures\": {{\"main\": {{\"hex\": \"{n:x}\", \"list\": [1, 2, {{\"k\": [ ]}}]}}, \"ключ_{n}\": {{}}}},\n     \
             \"calls\": [{{\"label\": \"prepare_{n}\", \"input\": \"long scalar {n}\"}}, [[{{\"title\": \"deep\\u0041\"}}]], {{}}]}}"
        ));
        item += 1;
    }
    out.push_str("\n  ],\n  \"trailer\": {\"done\": true}\n}\n");
    out
}

/// Whole-file parity on the JSON corpus (every JSON file in the repository
/// and a synthetic document): each qualified name is still its ancestors'
/// labels and its own joined by ` / `, as it was before names were bounded,
/// and only a name longer than QUALIFIED_MAX is shortened, to that full
/// name's tail.
#[test]
fn json_corpus_qualified_names_join_their_ancestry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut documents: Vec<(String, Vec<u8>)> = ignore::Walk::new(root)
        .map(|entry| entry.unwrap().into_path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| (path.display().to_string(), std::fs::read(&path).unwrap()))
        .collect();
    assert!(
        documents
            .iter()
            .any(|(path, _)| path.ends_with("node-types.json"))
    );
    documents.push((
        "synthetic.json".to_owned(),
        synthetic_json(100_000).into_bytes(),
    ));
    let mut shortened = 0;
    for (path, source) in &documents {
        let symbols = parse(Path::new("corpus.json"), source);
        let mut ancestry: Vec<&str> = Vec::new();
        for symbol in &symbols {
            ancestry.truncate(symbol.depth);
            assert_eq!(ancestry.len(), symbol.depth, "{path}: {}", symbol.label);
            ancestry.push(&symbol.label);
            let full = ancestry.join(" / ");
            if full.len() <= QUALIFIED_MAX {
                assert_eq!(symbol.qualified, full, "{path}");
            } else {
                shortened += 1;
                let tail = symbol.qualified.strip_prefix(ELIDED).expect("elided");
                assert!(full.ends_with(tail), "{path}: {}", symbol.qualified);
            }
        }
    }
    // Only the crafted fixture nests deep enough to shorten a name.
    assert_eq!(shortened, symbols_shortened_in_fixture());
}

fn symbols_shortened_in_fixture() -> usize {
    parse(Path::new("deep-keys.json"), DEEP_KEYS_JSON.as_bytes())
        .iter()
        .filter(|symbol| symbol.qualified.starts_with(ELIDED))
        .count()
}

#[test]
fn qualification_reserves_complete_outputs_without_temporary_prefixes() {
    let long = "p".repeat(QUALIFIED_MAX);
    let label_spans = [span(0..1, LabelRole::Name)];
    for separator in [" / ", "::", ""] {
        for parent in [None, Some("p"), Some(long.as_str())] {
            let parent_spans = [span(0..1, LabelRole::Name)];
            let mut requested = None;
            let ((text, spans), allocations) = crate::alloc_count::count_allocations(|| {
                qualification::try_qualify_with_separator(
                    separator,
                    parent.map(|text| (text, parent_spans.as_slice())),
                    "c",
                    &label_spans,
                    |bytes, slots| {
                        requested = Some((bytes, slots));
                        qualification::reserve(bytes, slots)
                    },
                )
                .unwrap()
            });
            let expected = match parent {
                None => "c".to_owned(),
                Some("p") => format!("p{separator}c"),
                Some(_) => format!("…{separator}c"),
            };
            assert_eq!(text, expected);
            assert_eq!(requested, Some((text.len(), spans.len())));
            assert_eq!(allocations, 2, "one string and one span reservation");
            assert_eq!(&text[spans.last().unwrap().bytes.clone()], "c");
        }
    }
}

#[test]
fn qualification_rejects_refused_or_undersized_storage() {
    for slots in [false, true] {
        let result = qualification::try_qualify_with_separator(
            "::",
            None,
            "x",
            &[span(0..1, LabelRole::Name)],
            |bytes, count| {
                qualification::reserve(
                    if slots { bytes } else { usize::MAX },
                    if slots { usize::MAX } else { count },
                )
            },
        );
        assert_eq!(result.unwrap_err(), "Outline allocation refused");
    }
    assert!(
        qualification::try_qualify_with_separator("::", None, "x", &[], |_, _| Ok((
            String::new(),
            Vec::new()
        )))
        .is_err()
    );
}
