//! `org-view -` renders standard input as a buffer with no file.

use std::io::Write;
use std::process::{Command, Stdio};

struct Output {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(input: &str, args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_org-view"))
        .args(args)
        .env_remove("CLICOLOR_FORCE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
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
        // Only `--plain` (the no-terminal default) leaves out the buffer's name: it has no file to show.
        assert_eq!(
            out.stdout.contains("*stdin*"),
            flag == "--pretty",
            "{flag}: {}",
            out.stdout
        );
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
    let dir = std::env::temp_dir().join(format!("ov-stdin-cwd-{}", std::process::id()));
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
fn cwd_and_mime_need_standard_input() {
    let out = run("", &["README.md", "--mime", "text/markdown", "--plain"]);
    assert_eq!(out.status, Some(2));
    assert!(out.stderr.contains("--cwd and --mime"), "{}", out.stderr);
    let out = run("x", &["-", "--cwd", "/nonexistent-ov-dir", "--plain"]);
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
    let out = run("#+title: Notes\n* Heading\n", &["-", "--plain"]);
    assert_eq!(out.stdout, "Notes\n\n* Heading\n", "{}", out.stdout);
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
