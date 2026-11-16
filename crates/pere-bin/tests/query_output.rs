//! Native query print output uses the same mode preparation as file loading.
mod common;

use common::Sandbox;
use std::path::PathBuf;
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".cache/peregrine/scratch")
            .join(format!(
                "query-output-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
#[test]
fn file_backed_query_print_replaces_stored_rows_without_mutating_inputs() {
    let fixture = Fixture::new();
    let host = "* Members\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format table :columns \"@title,CARD_ID\"\nstale stored row\n#+END:\n* Tail\nStill present\n";
    let member = "#+title: Current member\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:GROUPS: C14\n:END:\n* Content\n";
    let host_path = fixture.0.join("host.org");
    let member_path = fixture.0.join("member.org");
    std::fs::write(&host_path, host).unwrap();
    std::fs::write(&member_path, member).unwrap();
    let sandbox = Sandbox::new();
    let output = sandbox
        .viewer()
        .args(["--print", "--plain"])
        .arg(&host_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Current member") && text.contains("C22"),
        "{text}"
    );
    assert!(text.contains("Still present"));
    assert!(!text.contains("stale stored row"));
    assert_eq!(std::fs::read_to_string(&host_path).unwrap(), host);
    assert_eq!(std::fs::read_to_string(&member_path).unwrap(), member);
}

#[test]
fn query_literal_stdin_examples_remain_ordinary_org_input() {
    use std::io::Write;
    use std::process::Stdio;
    let input = "#+begin_example\n#+BEGIN: pere-query :scope file :query \"(exists CARD_ID)\"\nexample rows\n#+END:\n#+end_example\n* Outside\n";
    let sandbox = Sandbox::new();
    let mut child = sandbox
        .viewer()
        .args(["--print", "--plain", "--stdin", "--as", "example.org"])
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
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("pere-query") && text.contains("example rows"),
        "{text}"
    );
}

fn stdin_output(input: &str, context: Option<&std::path::Path>) -> std::process::Output {
    use std::{io::Write, process::Stdio};
    let sandbox = Sandbox::new();
    let mut command = sandbox.viewer();
    command.args([
        "--print",
        "--plain",
        "--stdin",
        "--as",
        "misleading-C99.org",
    ]);
    if let Some(context) = context {
        command.arg("--source-context").arg(context);
    }
    let mut child = command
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
    child.wait_with_output().unwrap()
}
#[test]
fn stdin_context_uses_original_metadata_and_rejects_invalid_protocols() {
    let fixture = Fixture::new();
    let original = fixture.0.join("original.org");
    std::fs::write(&original, "#+title: Original document\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Original\n").unwrap();
    let context = fixture.0.join("context.json");
    let packet = "* Packet\n#+BEGIN: pere-query :scope file :entries files :query \"(= CARD_ID $CARD_ID)\" :format table :columns \"@title,CARD_ID\"\nold rows\n#+END:\n";
    std::fs::write(
        &context,
        serde_json::json!({"version":1,"document":original}).to_string(),
    )
    .unwrap();
    let output = stdin_output(packet, Some(&context));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Original document") && text.contains("C14"),
        "{text}"
    );
    assert!(!text.contains("old rows"));
    for value in [
        "not json".to_owned(),
        "{}".to_owned(),
        serde_json::json!({"version":2,"document":original}).to_string(),
        serde_json::json!({"version":1,"document":"relative.org"}).to_string(),
        serde_json::json!({"version":1,"document":fixture.0.join("missing.org")}).to_string(),
        serde_json::json!({"version":1,"document":original,"documents":[original]}).to_string(),
        format!(
            "{{\"version\":1,\"document\":{},\"document\":{}}}",
            serde_json::to_string(&original).unwrap(),
            serde_json::to_string(&original).unwrap()
        ),
        " ".repeat(16385),
    ] {
        std::fs::write(&context, value).unwrap();
        let output = stdin_output(packet, Some(&context));
        assert!(!output.status.success());
        assert!(!output.stderr.is_empty());
    }
    assert!(!stdin_output(packet, None).status.success());
}
#[test]
fn initial_query_errors_have_nonzero_status_but_empty_results_succeed() {
    let fixture = Fixture::new();
    let path = fixture.0.join("host.org");
    for (expression, success) in [
        ("(unknown CARD_ID)", false),
        ("(= CARD_ID \"missing\")", true),
    ] {
        let input = format!(
            "* Host\n#+BEGIN: pere-query :scope file :entries files :query \"{}\" :format table :columns \"@title\"\n#+END:\n",
            expression.replace('"', "\\\"")
        );
        std::fs::write(&path, input).unwrap();
        for flag in ["--print", "--tree"] {
            let sandbox = Sandbox::new();
            let output = sandbox
                .viewer()
                .arg(flag)
                .arg("--plain")
                .arg(&path)
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                success,
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stderr.is_empty(), success);
        }
    }
}
