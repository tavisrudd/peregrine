//! Without a terminal on standard output the viewer prints, plain unless
//! `--pretty`; `--print`, `--plain` and `--pretty` are explicit.

mod common;

use common::Sandbox;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
                "peregrine-output-style-{}-{:?}",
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
    let text = pere_text::strip_ansi(text);
    text.contains("* Heading") && text.contains("|---+---|") && !text.contains('┌')
}

fn is_decorated(text: &str) -> bool {
    let text = pere_text::strip_ansi(text);
    text.contains("Heading") && !text.contains("|---+---|") && !text.contains("* Heading")
}

#[cfg(target_os = "linux")]
struct KillOnDrop(Child);

#[cfg(target_os = "linux")]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(target_os = "linux")]
fn read_until(master: &mut std::fs::File, needle: &[u8]) -> Vec<u8> {
    use std::os::fd::AsRawFd;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    while !output.windows(needle.len()).any(|window| window == needle) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for terminal output"
        );
        let mut descriptor = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = remaining.as_millis().min(i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("polling the terminal failed: {error}");
        }
        assert_ne!(
            ready,
            0,
            "timed out waiting for terminal output: {:?}",
            String::from_utf8_lossy(&output)
        );
        let mut bytes = [0; 4096];
        match master.read(&mut bytes) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&bytes[..count]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("reading the terminal failed: {error}"),
        }
    }
    output
}

#[cfg(target_os = "linux")]
fn open_terminal_pair() -> (std::fs::File, std::fs::File) {
    use std::os::fd::FromRawFd;

    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        )
    };
    assert_eq!(result, 0, "opening a pseudo-terminal failed");
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    }
}

#[cfg(target_os = "linux")]
fn renamed_executable() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("renamed-preview");
    pere_test_support::executable::copy_executable(&path, env!("CARGO_BIN_EXE_pere").as_ref());
    (directory, path)
}

#[test]
fn a_pipe_gets_the_plain_render_without_flags() {
    let doc = file();
    let out = run(None, &[doc.path()], &[]);
    assert_eq!(out.status, Some(0), "{}", out.stderr);
    assert!(is_plain(&out.stdout), "{}", out.stdout);
    assert!(!out.stdout.contains('\x1b'));
}

#[cfg(target_os = "linux")]
#[test]
fn renamed_binary_uses_a_terminal_for_the_viewer_and_a_pipe_for_printing() {
    let (_binary_directory, renamed) = renamed_executable();
    let doc = file();
    let sandbox = Sandbox::new();
    let piped = sandbox
        .isolate(&mut Command::new(&renamed))
        .arg(doc.path())
        .env_remove("CLICOLOR_FORCE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(
        piped.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&piped.stderr)
    );
    let piped_stdout = String::from_utf8(piped.stdout).unwrap();
    assert!(is_plain(&piped_stdout), "{piped_stdout}");
    assert!(!piped_stdout.contains('\x1b'));

    let (mut master, slave) = open_terminal_pair();
    let mut command = Command::new(&renamed);
    sandbox
        .isolate(&mut command)
        .arg(doc.path())
        .env("TERM", "xterm-256color")
        .env_remove("CLICOLOR_FORCE")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()));
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = KillOnDrop(command.spawn().unwrap());
    drop(slave);
    let screen = read_until(&mut master, b"Heading");
    assert!(
        String::from_utf8_lossy(&screen).contains("Heading"),
        "renamed binary did not present the document"
    );
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "renamed binary printed and exited instead of opening the viewer"
    );
    child.0.kill().unwrap();
    let _ = child.0.wait().unwrap();
}

#[test]
fn printed_output_has_no_path_line_in_any_style() {
    let doc = file();
    for style in [None, Some("--plain"), Some("--pretty")] {
        let mut args = vec![doc.path()];
        args.extend(style);
        let out = run(None, &args, &[]);
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        let first = out.stdout.lines().next().unwrap_or_default();
        assert!(
            !first.contains("doc.org") && !first.trim().is_empty(),
            "{style:?}: {}",
            out.stdout
        );
    }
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

/// A card's `Groups:` and `Depends on:` rows lead the body in every output
/// style, relabelled under `--plain` too, with only card IDs coloured as
/// links under `--pretty`.
#[test]
fn card_rows_lead_plain_and_pretty_output() {
    let card = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: C2 C3\n:DEPENDS_ON: C4, other\n:END:\n* Body\ntext\n";
    for args in [&["-"][..], &["-", "--plain"], &["-", "--pretty"]] {
        let out = run(Some(card), args, &[]);
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        let text = pere_text::strip_ansi(&out.stdout);
        let rows: Vec<_> = text.lines().collect();
        let groups = rows
            .iter()
            .position(|row| *row == "Groups: C2, C3")
            .unwrap_or_else(|| panic!("{args:?}: {text}"));
        assert_eq!(rows[groups + 1], "Depends on: C4, other", "{args:?}");
        assert!(!text.contains(":GROUPS:"), "{args:?}: {text}");
    }
    let pretty = run(Some(card), &["-", "--pretty"], &[]).stdout;
    let link = |id: &str| {
        pretty
            .split(id)
            .next()
            .is_some_and(|before| before.ends_with('m'))
    };
    assert!(link("C2") && link("C4"), "{pretty:?}");
    assert!(!link("other"), "{pretty:?}");
}

#[test]
fn standard_input_follows_the_same_rules() {
    let plain = run(Some(DOC), &["-"], &[]);
    assert_eq!(plain.status, Some(0), "{}", plain.stderr);
    assert!(is_plain(&plain.stdout), "{}", plain.stdout);
    let pretty = run(Some(DOC), &["-", "--pretty"], &[]);
    assert_eq!(pretty.status, Some(0), "{}", pretty.stderr);
    assert!(!pretty.stdout.contains("*stdin*"), "{}", pretty.stdout);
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

#[test]
fn source_print_keeps_framing_and_sanitizes_input() {
    let sandbox = Sandbox::new();
    let dir = tempfile::tempdir().unwrap();
    let rust: &[&[u8]] = &[
        b"",
        b"fn main() {}",
        b"fn main() {}\n",
        b"\xef\xbb\xbffn main() {}\r\n\tlet x = 1;\n",
        b"fn main() {\n\xff\x1b[31m}\n",
    ];
    let python: &[&[u8]] = &[
        b"",
        b"def main(): pass",
        b"def main(): pass\n",
        b"\xef\xbb\xbfdef main():\r\n\treturn 1\n",
        b"def main():\n\xff\x1b[31m pass\n",
    ];
    for (name, sources) in [("fixture.rs", rust), ("fixture.py", python)] {
        let path = dir.path().join(name);
        for &source in sources {
            std::fs::write(&path, source).unwrap();
            let invoke = |args: &[&str]| {
                sandbox
                    .viewer()
                    .arg(&path)
                    .args(args)
                    .env_remove("CLICOLOR_FORCE")
                    .env_remove("PERE_FACES")
                    .output()
                    .unwrap()
            };
            let plain = invoke(&["--print", "--plain"]);
            let default = invoke(&["--print"]);
            let pretty = invoke(&["--print", "--pretty"]);
            assert!(
                plain.status.success(),
                "{}",
                String::from_utf8_lossy(&plain.stderr)
            );
            assert!(
                default.status.success(),
                "{}",
                String::from_utf8_lossy(&default.stderr)
            );
            assert!(
                pretty.status.success(),
                "{}",
                String::from_utf8_lossy(&pretty.stderr)
            );
            let mut sanitized = source.to_vec();
            pere_text::sanitize_bytes(&mut sanitized);
            assert_eq!(plain.stdout, sanitized);
            assert_eq!(default.stdout, sanitized);
            let expected = sanitized
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&sanitized);
            assert_eq!(
                pere_text::strip_ansi(&String::from_utf8(pretty.stdout).unwrap()),
                String::from_utf8_lossy(expected)
            );
        }
    }
}

#[test]
fn syntect_source_print_is_byte_identical_to_bat() {
    let sandbox = Sandbox::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.el");
    let source = b"(defun example ()\n  'text)\n";
    std::fs::write(&path, source).unwrap();
    let output = sandbox
        .viewer()
        .arg(&path)
        .args(["--print", "--pretty"])
        .env_remove("CLICOLOR_FORCE")
        .env_remove("PERE_FACES")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut bat = bat::PrettyPrinter::new();
    bat.input(bat::Input::from_bytes(source).name(&path))
        .line_numbers(false)
        .header(false)
        .colored_output(true)
        .language("Lisp");
    let mut expected = String::new();
    bat.print_with_writer(Some(&mut expected)).unwrap();
    assert_eq!(output.stdout, expected.as_bytes());
}
