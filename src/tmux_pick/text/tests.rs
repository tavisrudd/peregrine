use super::*;
#[test]
fn unicode_columns_and_boundary_follow_painted_cells() {
    for line in ["界 ❯ src/cli", "👩‍💻 ❯ src/cli"] {
        assert_eq!(path_token(text_before(line, 12).unwrap()), "src/cli");
    }
    assert_eq!(text_before("prompt", 9).unwrap(), "");
    assert_eq!(path_token("cmd --flag"), "");
    assert_eq!(path_token("cmd $ROOT/src/cli"), "$ROOT/src/cli");
    assert_eq!(expanded_seed("file:///tmp/a.rs:12"), "/tmp/a.rs:12");
    assert_eq!(expanded_seed("$(touch bad)"), "$(touch bad)");
}
fn location(path: &str, stale: bool) -> Selection {
    Selection::Location {
        path: path.into(),
        line: 12,
        column: 3,
        byte: 40,
        stale,
    }
}

fn result(intent: Intent, cwd: Option<&str>, selections: Vec<Selection>) -> SessionResult {
    SessionResult {
        intent,
        cwd: cwd.map(Into::into),
        selections,
        dropped: 0,
        implicit: false,
    }
}

#[test]
fn complete_words_quote_shell_text_and_preserve_coordinates() {
    let file = Selection::File("/cwd/a'b $(bad)".into());
    let dash = location("/cwd/-x.rs", false);
    assert_eq!(
        paste_words(&[&file, &dash], "/cwd", false).unwrap(),
        "'a'\"'\"'b $(bad)' ./-x.rs:12:3 "
    );
    assert_eq!(
        paste_words(&[&dash], "/cwd", true).unwrap(),
        "@./-x.rs:12:3 "
    );
    for path in [
        "/cwd/a\nb".to_owned(),
        format!("/cwd/{}", "a".repeat(32768)),
        "relative".to_owned(),
    ] {
        assert!(paste_words(&[&Selection::File(path.into())], "/cwd", false).is_err());
    }
    use std::os::unix::ffi::OsStrExt;
    let invalid = Selection::File(std::ffi::OsStr::from_bytes(b"/cwd/\xff").into());
    assert!(paste_words(&[&invalid], "/cwd", false).is_err());
}

#[test]
fn each_record_kind_and_intent_becomes_words_in_order() {
    let selections = vec![
        Selection::File("/cwd/a b.org".into()),
        Selection::Directory("/elsewhere/dir".into()),
        location("/cwd/src/x.rs", false),
        // A stale location keeps the coordinates it was selected at.
        location("/cwd/it's here.rs", true),
    ];
    let quit = result(Intent::Quit, Some("/cwd"), selections.clone());
    assert_eq!(
        result_words(&quit, "/cwd", false).unwrap().unwrap(),
        "'a b.org' /elsewhere/dir src/x.rs:12:3 'it'\"'\"'s here.rs:12:3' "
    );
    // A cd exit inserts its directory first, never a cd command.
    let cd = result(Intent::Cd, Some("/cwd/sub dir"), selections[..1].to_vec());
    assert_eq!(
        result_words(&cd, "/cwd", false).unwrap().unwrap(),
        "'sub dir' 'a b.org' "
    );
    // A cd exit that returns its implicit target (the focused row or the
    // file being read, nothing selected) inserts only that target.
    let mut cd_implicit = result(Intent::Cd, Some("/cwd"), selections[2..3].to_vec());
    cd_implicit.implicit = true;
    assert_eq!(
        result_words(&cd_implicit, "/cwd", true).unwrap().unwrap(),
        "@src/x.rs:12:3 "
    );
    let cd_alone = result(Intent::Cd, Some("/other"), Vec::new());
    assert_eq!(
        result_words(&cd_alone, "/cwd", true).unwrap().unwrap(),
        "@/other "
    );
    let cd_here = result(Intent::Cd, Some("/cwd"), Vec::new());
    assert_eq!(
        result_words(&cd_here, "/cwd/", false).unwrap().unwrap(),
        ". "
    );
}

#[test]
fn cancels_and_empty_results_insert_nothing() {
    let cancel = result(Intent::Cancel, None, Vec::new());
    assert_eq!(result_words(&cancel, "/cwd", false).unwrap(), None);
    let empty_quit = result(Intent::Quit, Some("/cwd"), Vec::new());
    assert_eq!(result_words(&empty_quit, "/cwd", false).unwrap(), None);
    let cd_without_directory = result(Intent::Cd, None, Vec::new());
    assert!(result_words(&cd_without_directory, "/cwd", false).is_err());
    // One bad selection refuses the whole batch.
    let mixed = result(
        Intent::Quit,
        Some("/cwd"),
        vec![
            Selection::File("/cwd/ok".into()),
            Selection::File("/cwd/a\nb".into()),
        ],
    );
    assert!(result_words(&mixed, "/cwd", false).is_err());
}

#[test]
fn trailing_separator_and_location_seeds_keep_the_explicit_root() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    assert_eq!(
        picker_seed(root.path(), "src/"),
        (root.path().join("src"), String::new())
    );
    assert_eq!(
        picker_seed(root.path(), "src/a.rs:12"),
        (root.path().join("src"), "a.rs:12".to_owned())
    );
}
