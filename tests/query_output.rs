//! Native query print output uses the same mode preparation as file loading.
use std::{path::PathBuf, process::Command};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".cache/org-view/scratch")
            .join(format!("query-output-{}", std::process::id()));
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
    let host = "* Members\n#+BEGIN: ov-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format table :columns \"@title,CARD_ID\"\nstale stored row\n#+END:\n* Tail\nStill present\n";
    let member = "#+title: Current member\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:GROUPS: C14\n:END:\n* Content\n";
    let host_path = fixture.0.join("host.org");
    let member_path = fixture.0.join("member.org");
    std::fs::write(&host_path, host).unwrap();
    std::fs::write(&member_path, member).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_org-view"))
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
    let input = "#+begin_example\n#+BEGIN: ov-query :scope file :query \"(exists CARD_ID)\"\nexample rows\n#+END:\n#+end_example\n* Outside\n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_org-view"))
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
        text.contains("ov-query") && text.contains("example rows"),
        "{text}"
    );
}
