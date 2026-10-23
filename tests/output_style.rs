//! Without a terminal on standard output `org-view` writes to it, plain
//! unless `--pretty`; `--print`, `--plain` and `--pretty` are explicit.

mod common;

use common::Sandbox;
use std::io::Write;
use std::process::Stdio;

const DOC: &str = "* Heading\n\n| a | b |\n|---+---|\n| 1 | 2 |\n";

struct Output {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(input: Option<&str>, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let sandbox = Sandbox::new();
    let mut command = sandbox.viewer();
    command
        .args(args)
        .env_remove("CLICOLOR_FORCE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    if let Some(input) = input {
        stdin.write_all(input.as_bytes()).unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    Output {
        status: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

fn file() -> tempfile_path::Doc {
    tempfile_path::Doc::new()
}

mod tempfile_path {
    use std::path::PathBuf;

    /// A document in a private temporary directory, removed on drop.
    pub struct Doc {
        dir: PathBuf,
        path: PathBuf,
    }

    impl Doc {
        pub fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "org-view-output-style-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("doc.org");
            std::fs::write(&path, super::DOC).unwrap();
            Doc { dir, path }
        }

        pub fn path(&self) -> &str {
            self.path.to_str().unwrap()
        }
    }

    impl Drop for Doc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn is_plain(text: &str) -> bool {
    let text = ov_text::strip_ansi(text);
    text.contains("* Heading") && text.contains("|---+---|") && !text.contains('┌')
}

fn is_decorated(text: &str) -> bool {
    let text = ov_text::strip_ansi(text);
    text.contains("Heading") && !text.contains("|---+---|") && !text.contains("* Heading")
}

#[test]
fn a_pipe_gets_the_plain_render_without_flags() {
    let doc = file();
    let out = run(None, &[doc.path()], &[]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(is_plain(&out.stdout), "{}", out.stdout);
    assert!(!out.stdout.contains('\x1b'));
}

#[test]
fn print_on_a_pipe_is_plain_too() {
    let doc = file();
    let out = run(None, &[doc.path(), "--print"], &[]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(is_plain(&out.stdout), "{}", out.stdout);
}

#[test]
fn explicit_pretty_on_a_pipe_is_decorated_and_coloured() {
    let doc = file();
    let out = run(None, &[doc.path(), "--pretty"], &[]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(is_decorated(&out.stdout), "{}", out.stdout);
    assert!(out.stdout.contains('\x1b'), "{}", out.stdout);
    let forced = run(None, &[doc.path(), "--pretty"], &[("CLICOLOR_FORCE", "1")]);
    assert!(is_decorated(&forced.stdout));
    assert!(forced.stdout.contains('\x1b'), "{}", forced.stdout);
}

#[test]
fn plain_and_no_pretty_are_the_same_and_ignore_forced_colour() {
    let doc = file();
    let plain = run(None, &[doc.path(), "--plain"], &[("CLICOLOR_FORCE", "1")]);
    let alias = run(
        None,
        &[doc.path(), "--no-pretty"],
        &[("CLICOLOR_FORCE", "1")],
    );
    assert_eq!(plain.status, Some(0), "{}", plain.stderr);
    assert!(is_plain(&plain.stdout) && !plain.stdout.contains('\x1b'));
    assert_eq!(plain.stdout, alias.stdout);
}

#[test]
fn plain_and_pretty_conflict() {
    let doc = file();
    for flags in [["--plain", "--pretty"], ["--no-pretty", "--pretty"]] {
        let out = run(None, &[doc.path(), flags[0], flags[1]], &[]);
        assert_eq!(out.status, Some(2), "{flags:?}");
        assert!(out.stderr.contains("cannot be used with"), "{}", out.stderr);
    }
}

#[test]
fn standard_input_follows_the_same_rules() {
    let plain = run(Some(DOC), &["-"], &[]);
    assert_eq!(plain.status, Some(0), "{}", plain.stderr);
    assert!(is_plain(&plain.stdout), "{}", plain.stdout);
    let pretty = run(Some(DOC), &["-", "--pretty"], &[]);
    assert_eq!(pretty.status, Some(0), "{}", pretty.stderr);
    assert!(pretty.stdout.contains("*stdin*"), "{}", pretty.stdout);
    assert!(is_decorated(&pretty.stdout), "{}", pretty.stdout);
}

#[test]
fn the_tree_is_plain_and_pretty_makes_it_decorated() {
    let doc = file();
    let plain = run(None, &[doc.path(), "--tree"], &[]);
    assert_eq!(plain.status, Some(0), "{}", plain.stderr);
    assert!(plain.stdout.starts_with("* Heading"), "{}", plain.stdout);
    let pretty = run(None, &[doc.path(), "--tree", "--pretty"], &[]);
    assert_eq!(pretty.status, Some(0), "{}", pretty.stderr);
    assert!(pretty.stdout.contains("Heading"), "{}", pretty.stdout);
    assert!(!pretty.stdout.contains("* Heading"), "{}", pretty.stdout);
    let coloured = run(
        None,
        &[doc.path(), "--tree", "--pretty"],
        &[("CLICOLOR_FORCE", "1")],
    );
    assert!(coloured.stdout.contains('\x1b'), "{}", coloured.stdout);
}

#[test]
fn a_directory_is_an_error_without_a_terminal_or_with_an_output_flag() {
    let dir = std::env::temp_dir();
    let dir = dir.to_str().unwrap();
    for args in [vec![dir], vec![dir, "--print"], vec![dir, "--plain"]] {
        let output = run(None, &args, &[]);
        assert_eq!(output.status, Some(2), "{args:?}: {}", output.stderr);
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            output.stderr.contains("a directory opens directory search"),
            "{args:?}: {}",
            output.stderr
        );
    }
}
