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
    // A cd exit inserts what a quit does, never the session's directory
    // nor a cd command: with nothing else it inserts nothing.
    let cd = result(Intent::Cd, Some("/cwd/sub dir"), selections[..1].to_vec());
    assert_eq!(
        result_words(&cd, "/cwd", false).unwrap().unwrap(),
        "'a b.org' "
    );
    let cd_alone = result(Intent::Cd, Some("/other"), Vec::new());
    assert_eq!(result_words(&cd_alone, "/cwd", true).unwrap(), None);
}

#[test]
fn cancels_and_empty_results_insert_nothing() {
    let cancel = result(Intent::Cancel, None, Vec::new());
    assert_eq!(result_words(&cancel, "/cwd", false).unwrap(), None);
    let empty_quit = result(Intent::Quit, Some("/cwd"), Vec::new());
    assert_eq!(result_words(&empty_quit, "/cwd", false).unwrap(), None);
    let cd_without_directory = result(Intent::Cd, None, Vec::new());
    assert_eq!(
        result_words(&cd_without_directory, "/cwd", false).unwrap(),
        None
    );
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

#[test]
fn location_words_of_existing_files_seed_the_file_and_others_the_listing() {
    use crate::navigation_target::PathLocation;
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    std::fs::create_dir(base.join("src")).unwrap();
    std::fs::write(base.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(base.join("notes:3"), "x\n").unwrap();
    let at = |line, column| {
        Seed::Location(PathLocation {
            path: base.join("src/a.rs"),
            line,
            column,
        })
    };
    let listing = |root: &Path, query: &str| Seed::Listing {
        root: root.to_owned(),
        query: query.to_owned(),
    };
    assert_eq!(seed(base, "src/a.rs:12"), at(12, 1));
    assert_eq!(seed(base, "@src/a.rs:12:4"), at(12, 4));
    assert_eq!(seed(base, "src/a.rs"), listing(&base.join("src"), "a.rs"));
    assert_eq!(seed(base, "src/"), listing(&base.join("src"), ""));
    // A directory is not a location, nor is a missing file.
    assert_eq!(seed(base, "src:3"), listing(base, "src:3"));
    assert_eq!(
        seed(base, "src/b.rs:3"),
        listing(&base.join("src"), "b.rs:3")
    );
    // An existing filename that ends in `:3` is that file, not a location.
    assert_eq!(seed(base, "notes:3"), listing(base, "notes:3"));
    assert_eq!(seed(base, "a.rs"), listing(base, "a.rs"));
}
