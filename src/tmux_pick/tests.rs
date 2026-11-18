use super::*;
use crate::session_result::{Format, Intent, Selection, encode};

fn context(token: &str) -> Context {
    Context {
        pane: "%7".to_owned(),
        state: State {
            mode: String::new(),
            x: 6,
            y: 3,
            line: format!("cmd {token}"),
            tty: "/dev/pts/9".to_owned(),
        },
        cwd: "/cwd".to_owned(),
        token: token.to_owned(),
        at: false,
    }
}

fn write_result(directory: &Path, bytes: &[u8]) -> PathBuf {
    let path = directory.join("result");
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn the_result_file_decodes_into_inserted_words() {
    let scratch = tempfile::tempdir().unwrap();
    let result = SessionResult {
        intent: Intent::Cd,
        cwd: Some("/cwd/src".into()),
        selections: vec![
            Selection::File("/cwd/a b.org".into()),
            Selection::Location {
                path: "/cwd/src/x.rs".into(),
                line: 4,
                column: 2,
                byte: 30,
                stale: false,
            },
        ],
        dropped: 1,
    };
    let path = write_result(scratch.path(), &encode(&result, Format::Nul));
    let decoded = read_result(&path).unwrap();
    assert_eq!(decoded, result);
    assert_eq!(
        text::result_words(&decoded, "/cwd", false)
            .unwrap()
            .unwrap(),
        "'a b.org' src/x.rs:4:2 "
    );
}

#[test]
fn invalid_or_truncated_results_are_refused() {
    let scratch = tempfile::tempdir().unwrap();
    let whole = encode(
        &SessionResult {
            intent: Intent::Quit,
            cwd: Some("/cwd".into()),
            selections: vec![Selection::File("/cwd/a".into())],
            dropped: 0,
        },
        Format::Nul,
    );
    for bytes in [
        &b""[..],
        &whole[..whole.len() - 3],
        b"peregrine-result\t2\0intent\tquit\0",
        b"peregrine-result\t1\0intent\tquit\0range\t1\t/cwd/a\0",
    ] {
        let path = write_result(scratch.path(), bytes);
        assert!(read_result(&path).is_err(), "{bytes:?}");
    }
    let path = write_result(scratch.path(), &vec![0; RESULT_BYTES + 1]);
    assert!(read_result(&path).unwrap_err().contains("byte limit"));
    assert!(read_result(&scratch.path().join("absent")).is_err());
}

#[test]
fn the_popup_runs_a_session_seeded_with_the_listing_query_or_location() {
    let listing = |root: &str, query: &str| text::Seed::Listing {
        root: root.into(),
        query: query.to_owned(),
    };
    assert_eq!(
        session_command("/bin/pere", "/tmp/d/result", &listing("/cwd/src", "-x y")).unwrap(),
        "/bin/pere --result-file /tmp/d/result '--search=-x y' -- /cwd/src"
    );
    assert_eq!(
        session_command("/bin/pere", "/tmp/d/result", &listing("/c w d", "")).unwrap(),
        "/bin/pere --result-file /tmp/d/result -- '/c w d'"
    );
    assert!(session_command("/bin/pere", "/tmp/d/result", &listing("/cwd", "a\nb")).is_err());
    let location = text::Seed::Location(crate::navigation_target::PathLocation {
        path: "/cwd/src/a b.rs".into(),
        line: 12,
        column: 1,
    });
    assert_eq!(
        session_command("/bin/pere", "/tmp/d/result", &location).unwrap(),
        "/bin/pere --result-file /tmp/d/result -- '/cwd/src/a b.rs:12:1'"
    );
}

#[test]
fn insertion_replaces_the_seed_word_or_leaves_copy_mode_without_enter() {
    let commands = insertion_commands(&context("sr"), "", "'a b' ").unwrap();
    assert_eq!(
        commands[..6],
        ["send-keys", "-t", "%7", "BSpace", "BSpace", ";"]
    );
    let paste = commands.iter().position(|word| word == "--").unwrap();
    assert_eq!(commands[paste + 1], "'a b' ");
    assert!(!commands.iter().any(|word| word == "Enter"));
    // Bracketed paste around the words.
    assert!(commands.windows(2).any(|pair| pair == ["5b", "32"]));

    let copy = insertion_commands(&context("sr"), "copy-mode", "a ").unwrap();
    assert_eq!(copy[..6], ["send-keys", "-t", "%7", "-X", "cancel", ";"]);
    assert!(!copy.iter().any(|word| word == "BSpace"));

    let empty = insertion_commands(&context(""), "", "a ").unwrap();
    assert!(!empty.iter().any(|word| word == "BSpace"));
    assert!(insertion_commands(&context(""), "view-mode", "a ").is_err());
}
