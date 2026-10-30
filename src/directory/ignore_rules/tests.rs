use super::*;

/// Matching the rest of a path after `relative_start` with rules rooted
/// at `.` gives what the crate's own root stripping gave for rules rooted
/// at the directory, also for spellings no scan produces.
#[test]
fn relative_start_matches_the_crate_root_stripping() {
    let lines = "*.log\n/anchored.org\nsub/deep/*.org\n!keep.log\nonly-dir/\n";
    let compile = |root: &str| {
        let mut builder = GitignoreBuilder::new(root);
        for line in lines.lines() {
            builder.add_line(None, line).unwrap();
        }
        builder.build().unwrap()
    };
    let relative = compile(".");
    let mut checked = 0;
    for directory in ["/", "/repo", "/repo/", "./repo", ".", "repo", "/re"] {
        let rooted = compile(directory);
        for path in [
            "/repo/anchored.org",
            "/repo/sub/deep/x.org",
            "/repo/sub/x.log",
            "/repo/keep.log",
            "/repo/only-dir",
            "/repository/anchored.org",
            "./repo/anchored.org",
            "./repo/sub/deep/x.org",
            "repo/anchored.org",
            "repo/sub/deep/x.org",
        ] {
            let start = relative_start(path.as_bytes(), directory.as_bytes()) as usize;
            for is_dir in [false, true] {
                let expected = rooted.matched(path, is_dir);
                let actual = relative.matched(&path[start..], is_dir);
                assert_eq!(
                    (expected.is_ignore(), expected.is_whitelist()),
                    (actual.is_ignore(), actual.is_whitelist()),
                    "{directory} {path} {is_dir}"
                );
                checked += usize::from(!expected.is_none());
            }
        }
    }
    assert!(
        checked > 20,
        "the cases must exercise matching rules: {checked}"
    );
}

#[test]
fn bounded_rule_lines_match_builder_for_bom_invalid_utf8_and_trailing_cr() {
    let tree = super::super::tests::Tree::new();
    let path = tree.0.join("rules");
    for bytes in [
        &b"\xef\xbb\xbf*.log\n[bad\n!keep.log\n"[..],
        &b"*.log\n\xff\n!keep.log\n"[..],
        &b"name\\ \r"[..],
        &b"name\\ \r\n"[..],
    ] {
        std::fs::write(&path, bytes).unwrap();
        let mut expected = GitignoreBuilder::new(".");
        let _ = expected.add(&path);
        let expected = expected.build().unwrap();
        let actual = load_file(&path, Path::new("."), &mut false, &WorkerPermit::for_test());
        for name in ["test.log", "keep.log", "name", "name "] {
            let left = expected.matched(name, false);
            let right = actual.matched(name, false);
            assert_eq!(
                (left.is_ignore(), left.is_whitelist()),
                (right.is_ignore(), right.is_whitelist())
            );
        }
    }
}
