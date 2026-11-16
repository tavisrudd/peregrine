mod common;

use common::Sandbox;

fn run_source_zoom(path: &std::path::Path, line: usize) -> std::process::Output {
    let sandbox = Sandbox::new();
    sandbox
        .viewer()
        .arg(path)
        .args(["--plain", "--jump", &format!("line:{line}"), "--zoom"])
        .env_remove("CLICOLOR_FORCE")
        .output()
        .unwrap()
}

#[test]
fn final_source_symbols_keep_their_last_physical_line() {
    let cases = [
        ("fn before() {}\nfn final_fn() {}", "fn final_fn() {}"),
        ("fn before() {}\nfn final_fn() {}\n", "fn final_fn() {}\n"),
        (
            "fn before() {}\nfn final_fn() {\n    let value = 1;\n    let _ = value;\n}",
            "fn final_fn() {\n    let value = 1;\n    let _ = value;\n}",
        ),
        (
            "fn before() {}\nfn final_fn() {\n    let value = 1;\n    let _ = value;\n}\n",
            "fn final_fn() {\n    let value = 1;\n    let _ = value;\n}\n",
        ),
    ];

    let dir = std::env::temp_dir().join(format!("peregrine-source-zoom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    for (index, (source, expected)) in cases.iter().copied().enumerate() {
        let path = dir.join(format!("case-{index}.rs"));
        std::fs::write(&path, source).unwrap();
        let output = run_source_zoom(&path, 2);
        assert!(
            output.status.success(),
            "case {index}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "case {index}"
        );
    }

    let path = dir.join("bounded.rs");
    std::fs::write(&path, cases[0].0).unwrap();
    let output = run_source_zoom(&path, 1);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "fn before() {}\n"
    );

    std::fs::remove_dir_all(dir).unwrap();
}

/// Run `pere ARGS` and return its exit success, stdout and stderr.
fn pere(args: &[&str]) -> (bool, String, String) {
    let sandbox = Sandbox::new();
    let output = sandbox
        .viewer()
        .args(args)
        .env_remove("CLICOLOR_FORCE")
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// A fixture directory holding `files`, removed by the caller.
fn fixtures(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("peregrine-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
    dir
}

#[test]
fn explicit_pretty_colours_only_the_selected_source_extent_through_a_pipe() {
    let rust = "fn first() {\n    let value = 1;\n}\nfn after() {}\n";
    let python = "def first():\n    value = 1\n\ndef after():\n    pass\n";
    let dir = fixtures(
        "pretty-source-zoom",
        &[("view.rs", rust), ("view.py", python)],
    );
    for name in ["view.rs", "view.py"] {
        let path = dir.join(name);
        let path = path.to_str().unwrap();
        let (ok, plain, error) = pere(&["peek", "first", path, "--plain"]);
        assert!(ok, "{name}: {error}");
        assert!(!plain.contains("after"));
        for arguments in [
            vec!["peek", "first", path, "--pretty"],
            vec![path, "--jump", "first", "--zoom", "--pretty"],
        ] {
            let (ok, pretty, error) = pere(&arguments);
            assert!(ok, "{name}: {error}");
            assert!(
                pretty.contains('\x1b'),
                "{name}: explicit pretty lost colour"
            );
            assert_eq!(pere_text::strip_ansi(&pretty), plain, "{name}");
        }
        let (ok, pretty, error) = pere(&[path, "--pretty"]);
        assert!(ok, "{name}: {error}");
        assert!(
            pretty.contains('\x1b'),
            "{name}: whole-file pretty lost colour"
        );
        assert!(pere_text::strip_ansi(&pretty).contains("after"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

const GAP: &str = "fn first() {\n    let a = 1;\n}\n\n// OUTSIDE FIRST FUNCTION\nfn second() {}\n";
const NESTED: &str = "fn outer() {\n    fn inner() {\n        let x = 1;\n    }\n    let after_inner = 2;\n}\n\nfn tail() {}";

#[test]
fn source_zoom_prints_the_containing_symbol_extent_only() {
    let dir = fixtures(
        "source-zoom-extent",
        &[("gap.rs", GAP), ("nested.rs", NESTED)],
    );
    let gap = dir.join("gap.rs");
    let gap = gap.to_str().unwrap();
    let nested = dir.join("nested.rs");
    let nested = nested.to_str().unwrap();
    let first = "fn first() {\n    let a = 1;\n}\n";
    for line in ["1", "2", "3"] {
        assert_eq!(
            pere(&[gap, "--plain", "--zoom", "--jump", line]),
            (true, first.to_owned(), String::new())
        );
    }
    // The blank line and the comment lie outside every symbol.
    for line in [4, 5] {
        let (ok, out, err) = pere(&[gap, "--plain", "--zoom", "--jump", &line.to_string()]);
        assert!(!ok && out.is_empty(), "{line}: {out}");
        assert!(
            err.contains(&format!("line {line} is inside no source symbol")),
            "{err}"
        );
    }
    let (ok, _, err) = pere(&[gap, "--plain", "--zoom", "--jump", "99"]);
    assert!(
        !ok && err.contains("raw line 99 is outside the file"),
        "{err}"
    );
    // A name and peek select the same extent.
    assert_eq!(
        pere(&[gap, "--plain", "--zoom", "--jump", "first"]).1,
        first
    );
    assert_eq!(pere(&["peek", "first", gap, "--plain"]).1, first);
    // Nested: the inner function alone, or for a line in the outer body
    // after it, the whole outer function and nothing after it.
    let inner = "    fn inner() {\n        let x = 1;\n    }\n";
    assert_eq!(
        pere(&[nested, "--plain", "--zoom", "--jump", "inner"]).1,
        inner
    );
    assert_eq!(pere(&[nested, "--plain", "--zoom", "--jump", "3"]).1, inner);
    assert_eq!(pere(&["peek", "outer/inner", nested, "--plain"]).1, inner);
    assert_eq!(
        pere(&[nested, "--plain", "--zoom", "--jump", "5"]).1,
        &NESTED[..NESTED.find("\n\n").unwrap() + 1]
    );
    // The last symbol at EOF without a final newline.
    assert_eq!(
        pere(&[nested, "--plain", "--zoom", "--jump", "tail"]).1,
        "fn tail() {}"
    );
    let (ok, _, err) = pere(&[nested, "--plain", "--zoom", "--jump", "missing"]);
    assert!(
        !ok && err.contains("source symbol \"missing\" not found"),
        "{err}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_tree_zoom_prints_only_the_selected_subtree() {
    let dir = fixtures(
        "source-zoom-tree",
        &[("gap.rs", GAP), ("nested.rs", NESTED)],
    );
    let gap = dir.join("gap.rs");
    let gap = gap.to_str().unwrap();
    let nested = dir.join("nested.rs");
    let nested = nested.to_str().unwrap();
    assert_eq!(
        pere(&[gap, "--tree", "--zoom", "--jump", "1"]).1,
        "    1 * fn first\n"
    );
    assert_eq!(
        pere(&[gap, "--tree", "--plain", "--zoom", "--jump", "second"]).1,
        "    6 * fn second\n"
    );
    assert_eq!(
        pere(&["peek", "second", gap, "--tree"]).1,
        "    6 * fn second\n"
    );
    assert_eq!(
        pere(&[nested, "--tree", "--zoom", "--jump", "5"]).1,
        "    1 * fn outer\n    2 ** fn inner\n"
    );
    assert_eq!(
        pere(&[nested, "--tree", "--zoom", "--jump", "inner"]).1,
        "    2 ** fn inner\n"
    );
    // Without --zoom the tree stays whole.
    assert_eq!(
        pere(&[gap, "--tree", "--jump", "1"]).1,
        "    1 * fn first\n    6 * fn second\n"
    );
    let (ok, out, err) = pere(&[gap, "--tree", "--zoom", "--jump", "5"]);
    assert!(
        !ok && out.is_empty() && err.contains("line 5 is inside no source symbol"),
        "{err}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_zoom_uses_each_mode_outline_and_reports_modes_without_one() {
    let python = "class A:\n    def m(self):\n        return 1\n\n    x = 2\n\n# outside\ndef f():\n    pass\n";
    let dir = fixtures(
        "source-zoom-modes",
        &[
            ("mod.py", python),
            (
                "conf.toml",
                "top = 1\n\n[server]\nport = 80\n\n[client]\nname = \"x\"\n",
            ),
            ("notes.txt", "just text\n"),
        ],
    );
    let py = dir.join("mod.py");
    let py = py.to_str().unwrap();
    assert_eq!(
        pere(&[py, "--plain", "--zoom", "--jump", "5"]).1,
        &python[..python.find("\n\n#").unwrap() + 1]
    );
    assert_eq!(
        pere(&[py, "--plain", "--zoom", "--jump", "m"]).1,
        "    def m(self):\n        return 1\n"
    );
    let (ok, _, err) = pere(&[py, "--plain", "--zoom", "--jump", "7"]);
    assert!(
        !ok && err.contains("line 7 is inside no source symbol"),
        "{err}"
    );
    let toml = dir.join("conf.toml");
    assert_eq!(
        pere(&["peek", "server", toml.to_str().unwrap(), "--plain"]).1,
        "[server]\nport = 80\n\n"
    );
    let text = dir.join("notes.txt");
    let (ok, out, err) = pere(&["peek", "1", text.to_str().unwrap(), "--plain"]);
    assert!(!ok && out.is_empty(), "{out}");
    assert!(err.contains("source narrowing is unavailable"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_zoom_colours_the_selected_excerpt_without_hidden_context() {
    let dir = fixtures(
        "source-zoom-context",
        &[(
            "host.rs",
            "/* hidden opening\n*/ fn target() {\n    let value = 1;\n}\n",
        )],
    );
    let host = dir.join("host.rs");
    let (ok, excerpt, error) = pere(&[
        host.to_str().unwrap(),
        "--plain",
        "--zoom",
        "--jump",
        "target",
    ]);
    assert!(ok, "{error}");
    assert!(excerpt.contains("*/ fn target"), "{excerpt:?}");
    let standalone = dir.join("excerpt.rs");
    std::fs::write(&standalone, &excerpt).unwrap();
    let (ok, zoom, error) = pere(&[
        host.to_str().unwrap(),
        "--pretty",
        "--zoom",
        "--jump",
        "target",
    ]);
    assert!(ok, "{error}");
    let (ok, direct, error) = pere(&[standalone.to_str().unwrap(), "--print", "--pretty"]);
    assert!(ok, "{error}");
    assert_eq!(zoom, direct);
    std::fs::remove_dir_all(dir).unwrap();
}
