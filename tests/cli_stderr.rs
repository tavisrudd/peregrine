//! Terminal controls in nested CLI errors must never reach stderr.

mod common;

use common::Sandbox;
use std::path::Path;
use std::process::{Command, Output};

fn command(root: &Path, sandbox: &Sandbox) -> Command {
    let mut command = sandbox.viewer();
    command
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE");
    command
}

fn assert_safe_error(output: &Output, code: i32, message: &str) {
    assert_eq!(output.status.code(), Some(code));
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert!(
        pere_text::strip_ansi(&stderr).contains(message),
        "{stderr:?}"
    );
    assert!(!output.stderr.contains(&0x1b), "raw ESC in {stderr:?}");
    assert!(!output.stderr.contains(&0x07), "raw BEL in {stderr:?}");
    for index in 0..output.stderr.len() {
        assert_eq!(
            pere_text::unsafe_control(&output.stderr, index),
            0,
            "{stderr:?}"
        );
    }
}

#[test]
fn binary_file_nested_error_neutralizes_controlled_filename() {
    let root = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::new();
    let file = root
        .path()
        .join("binary-\x1b]0;C825\x07-\u{009b}2J-\rfile.rs");
    std::fs::write(&file, b"\0binary").unwrap();
    let output = command(root.path(), &sandbox)
        .arg("--plain")
        .arg(&file)
        .output()
        .unwrap();
    assert_safe_error(&output, 1, "binary file");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("C825"));
}

#[test]
fn argument_errors_use_the_same_writer_for_every_entry_point() {
    let root = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::new();
    for prefix in [
        &[][..],
        &["peek", "1"][..],
        &["pick"][..],
        &["tmux-pick"][..],
        &["fix-org-links"][..],
    ] {
        let output = command(root.path(), &sandbox)
            .args(prefix)
            .arg("--unknown-\x1b]0;C825\x07")
            .output()
            .unwrap();
        assert_safe_error(&output, 2, "unexpected argument");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("Usage:"), "{stderr:?}");
        assert!(stderr.lines().count() > 1, "{stderr:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn help_keeps_stdout_and_success_status_for_every_entry_point() {
    let root = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::new();
    for prefix in [
        &[][..],
        &["peek"][..],
        &["pick"][..],
        &["tmux-pick"][..],
        &["fix-org-links"][..],
    ] {
        let output = command(root.path(), &sandbox)
            .args(prefix)
            .arg("--help")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert!(String::from_utf8(output.stdout).unwrap().contains("Usage:"));
    }
}
