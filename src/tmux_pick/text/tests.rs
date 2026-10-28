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
#[test]
fn complete_words_quote_shell_text_and_preserve_coordinates() {
    let results = [
        PickResult::File {
            path: "/cwd/a'b $(bad)".into(),
        },
        PickResult::Location {
            path: "/cwd/-x.rs".into(),
            line: 12,
            column: 3,
            byte: 0,
        },
    ];
    assert_eq!(
        paste_words(&results, "/cwd", false).unwrap(),
        "'a'\"'\"'b $(bad)' ./-x.rs:12:3 "
    );
    assert_eq!(
        paste_words(&results[1..], "/cwd", true).unwrap(),
        "@./-x.rs:12:3 "
    );
    for path in [
        "/cwd/a\nb".to_owned(),
        format!("/cwd/{}", "a".repeat(32768)),
    ] {
        assert!(paste_words(&[PickResult::File { path: path.into() }], "/cwd", false).is_err());
    }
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
