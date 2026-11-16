//! `pere -` renders standard input as a buffer with no file.

mod common;

use common::Sandbox;
use std::io::{ErrorKind, Write};
use std::process::Stdio;

struct Output {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(input: &str, args: &[&str]) -> Output {
    let sandbox = Sandbox::new();
    let mut child = sandbox
        .viewer()
        .args(args)
        .env_remove("CLICOLOR_FORCE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let write_result = child.stdin.take().unwrap().write_all(input.as_bytes());
    if let Err(error) = write_result {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "writing viewer stdin");
    }
    let output = child.wait_with_output().unwrap();
    Output {
        status: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

#[test]
fn org_is_the_default_type() {
    for flag in ["--pretty", "--plain"] {
        let out = run("* Heading\nbody text\n", &["-", flag]);
        assert_eq!(out.status, Some(0), "{flag}: {}", out.stderr);
        assert!(out.stdout.contains("Heading"), "{flag}: {}", out.stdout);
        // Printed output is the rendered body: no buffer name line in either style.
        assert!(!out.stdout.contains("*stdin*"), "{flag}: {}", out.stdout);
        assert!(out.stdout.contains("body text"), "{flag}");
    }
}

#[test]
fn markdown_is_rendered_as_markdown() {
    for flag in ["--pretty", "--plain"] {
        let out = run(
            "# Title\n\nSome *emphasis* here.\n",
            &["-", "--mime", "text/markdown", flag],
        );
        assert_eq!(out.status, Some(0), "{flag}: {}", out.stderr);
        assert!(out.stdout.contains("Title"), "{flag}: {}", out.stdout);
        assert!(!out.stdout.contains("# Title"), "{flag}: {}", out.stdout);
    }
}

#[test]
fn source_types_print_the_text() {
    let code = "fn main() {\n    println!(\"hi\");\n}\n";
    let out = run(code, &["-", "--mime", "text/x-rust", "--plain"]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, code);
    let out = run(code, &["-", "--mime", "text/x-rust", "--print"]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(out.stdout.contains("println"), "{}", out.stdout);
}

#[test]
fn a_relative_link_resolves_against_cwd() {
    let dir = std::env::temp_dir().join(format!("pere-stdin-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("other.org"), "* Other\nArrived.\n").unwrap();
    let directory = dir.to_str().unwrap();
    let out = run(
        "* Start\n[[file:other.org::*Other][to other]]\n",
        &[
            "-",
            "--cwd",
            directory,
            "--plain",
            "--jump",
            "heading:Start",
            "--zoom",
        ],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(out.stdout.contains("to other"), "{}", out.stdout);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unknown_type_is_an_error_naming_the_known_ones() {
    let out = run("x", &["-", "--mime", "image/png", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("image/png"), "{}", out.stderr);
    assert!(
        out.stderr.contains("text/markdown") && out.stderr.contains("text/x-org"),
        "{}",
        out.stderr
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn early_viewer_exit_does_not_fail_a_large_stdin_write() {
    let input = "x".repeat(8 * 1024 * 1024);
    let out = run(&input, &["-", "--mime", "image/png", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("image/png"), "{}", out.stderr);
    assert!(out.stdout.is_empty());
}

#[test]
fn cwd_and_mime_need_standard_input() {
    let out = run("", &["README.md", "--mime", "text/markdown", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("--mime needs -"), "{}", out.stderr);
    let out = run("x", &["-", "--cwd", "/nonexistent-pere-dir", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("not a directory"), "{}", out.stderr);
}

#[test]
fn plain_output_starts_with_the_text_and_keeps_its_links() {
    let out = run(
        "* Heading\nSee [[file:a.org][a file]] and <<here>>.\n",
        &["-", "--plain"],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "* Heading\nSee [[file:a.org][a file]] and <<here>>.\n"
    );
    // The body's `Title:` row presents the title in place of a header line.
    let out = run("#+title: Notes\n* Heading\n", &["-", "--plain"]);
    assert_eq!(out.stdout, "Title: Notes\n* Heading\n", "{}", out.stdout);
    // A title the first heading holds shows no row and prints no header line.
    let out = run("#+title: Heading\n* Heading\n", &["-", "--plain"]);
    assert_eq!(out.stdout, "* Heading\n", "{}", out.stdout);
}

#[test]
fn plain_markdown_keeps_its_backslash_escapes_and_pretty_drops_them() {
    let input = "a \\*lit\\* b\n";
    let plain = run(input, &["-", "--plain", "--mime", "text/markdown"]);
    assert_eq!(plain.status, Some(0), "{}", plain.stderr);
    assert!(plain.stdout.contains("a \\*lit\\* b"), "{}", plain.stdout);
    let pretty = run(input, &["-", "--pretty", "--mime", "text/markdown"]);
    assert!(pretty.stdout.contains("a *lit* b"), "{}", pretty.stdout);
}

#[test]
fn stdin_is_the_same_as_a_dash() {
    for args in [
        &["--stdin", "--plain"][..],
        &["-", "--stdin", "--plain"][..],
    ] {
        let out = run("* Heading\nbody\n", args);
        assert_eq!(out.status, Some(0), "{args:?}: {}", out.stderr);
        assert_eq!(out.stdout, "* Heading\nbody\n");
    }
    let out = run("x", &["--stdin", "README.md", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(
        out.stderr.contains("--stdin cannot be combined"),
        "{}",
        out.stderr
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn name_adds_no_line_to_printed_output() {
    let out = run(
        "* Heading\n",
        &["--stdin", "--pretty", "--name", "git show a.org"],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(!out.stdout.contains("git show a.org"), "{}", out.stdout);
    assert!(!out.stdout.contains("*stdin*"), "{}", out.stdout);
    let out = run(
        "* Heading\n",
        &["--stdin", "--plain", "--name", "git show a.org"],
    );
    assert_eq!(out.stdout, "* Heading\n");
}

#[test]
fn as_picks_the_mode_and_the_name_from_the_path() {
    // `--as` needs the directory of its path to exist.
    let dir = std::env::temp_dir().join(format!("pere-stdin-as-name-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    let as_path = dir.join("notes/a.md");
    let out = run(
        "# Title\n\nSome *emphasis*.\n",
        &["--stdin", "--as", as_path.to_str().unwrap(), "--pretty"],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(!out.stdout.contains("a.md"), "{}", out.stdout);
    assert!(out.stdout.contains("Title"), "{}", out.stdout);
    assert!(!out.stdout.contains("# Title"), "{}", out.stdout);
    assert!(!out.stdout.contains("*stdin*"), "{}", out.stdout);
    // --name and --mime win over what --as gives.
    let out = run(
        "# Title\n",
        &[
            "--stdin", "--as", "a.rs", "--mime", "md", "--name", "other", "--pretty",
        ],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(
        !out.stdout.contains("other") && !out.stdout.contains("a.rs"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("# Title"), "{}", out.stdout);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn as_links_resolve_in_the_directory_of_the_path_and_read_the_real_file() {
    let dir = std::env::temp_dir().join(format!("pere-stdin-as-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/other.org"), "* Other\nArrived.\n").unwrap();
    // The real file of the same name on disk holds different text.
    std::fs::write(dir.join("a.org"), "* Disk heading\n").unwrap();
    let as_path = dir.join("a.org");
    let out = run(
        "* Start\n[[file:sub/other.org::*Other][to other]]\n[[file:a.org::*Disk heading][to self]]\n",
        &[
            "--stdin",
            "--as",
            as_path.to_str().unwrap(),
            "--plain",
            "--jump",
            "heading:Start",
            "--zoom",
        ],
    );
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(out.stdout.contains("to other"), "{}", out.stdout);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn short_mime_names_come_from_the_mode_table() {
    let code = "fn main() {\n    println!(\"hi\");\n}\n";
    for name in ["rust", "rs", "RUST"] {
        let out = run(code, &["-", "--mime", name, "--plain"]);
        assert_eq!(out.status, Some(0), "{name}: {}", out.stderr);
        assert_eq!(out.stdout, code, "{name}");
    }
    let out = run("# Title\n", &["-", "--mime", "md", "--plain"]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(
        out.stdout.contains("Title") && !out.stdout.contains("# Title"),
        "{}",
        out.stdout
    );
    let out = run("x", &["-", "--mime", "nonsense", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(
        out.stderr.contains("text/markdown") && out.stderr.contains("short names: org"),
        "{}",
        out.stderr
    );
}

#[test]
fn each_stdin_option_needs_standard_input() {
    for args in [
        &["README.md", "--name", "x", "--plain"][..],
        &["README.md", "--as", "a.org", "--plain"][..],
        &["README.md", "--cwd", ".", "--plain"][..],
        &["--name", "x"][..],
        &["--as", "a.org"][..],
    ] {
        let out = run("", args);
        assert_eq!(out.status, Some(2), "{args:?}");
        assert!(out.stderr.contains("needs -"), "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    let out = run(
        "x",
        &["-", "--as", "/nonexistent-pere-dir/a.org", "--plain"],
    );
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("not a directory"), "{}", out.stderr);
    let out = run("x", &["-", "--as", "/", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("no file name"), "{}", out.stderr);
}

#[test]
fn help_is_plain_when_not_a_terminal() {
    let out = run("", &["--help"]);
    assert_eq!(out.status, Some(0));
    assert!(out.stdout.contains("--name"), "{}", out.stdout);
    assert!(!out.stdout.contains('\x1b'), "{:?}", out.stdout);
}
