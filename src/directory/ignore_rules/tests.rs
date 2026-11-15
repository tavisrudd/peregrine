use super::*;

#[test]
fn config_admission_checks_cancellation_between_probes() {
    super::super::tests::assert_cancelled_when(|permit, cancel| {
        let tree = super::super::tests::Tree::new();
        tree.file("config");
        let path = tree.0.join("config");
        let mut cancel = Some(cancel);
        let mut probes = 0;
        let result = admit_git_config([path.as_path(); 4], permit, |path| {
            probes += 1;
            cancel.take().unwrap()();
            std::fs::metadata(path)
        });
        assert_eq!(probes, 1);
        result.unwrap_err().to_string() == "cancelled"
    });
}

#[test]
fn config_admission_preserves_typed_limits_and_missing_file_policy() {
    let tree = super::super::tests::Tree::new();
    let path = tree.0.join("config");
    let permit = WorkerPermit::for_test();
    let check = |path: &Path| admit_git_config([path], &permit, |path| std::fs::metadata(path));
    assert!(check(&path).is_ok());
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(SIDECAR_BYTES as u64).unwrap();
    assert!(check(&path).is_ok());
    file.set_len(SIDECAR_BYTES as u64 + 1).unwrap();
    let error = check(&path).unwrap_err();
    std::assert_matches!(
        crate::loading::snapshot_error(&error),
        Some(crate::loading::SnapshotError::TooLarge)
    );
    let error = check(&tree.0).unwrap_err();
    std::assert_matches!(
        crate::loading::snapshot_error(&error),
        Some(crate::loading::SnapshotError::NotRegular(_))
    );
    let error = admit_git_config([path.as_path()], &permit, |_| {
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    })
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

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
    for (bytes, expected_error) in [
        (&b"\xef\xbb\xbf*.log\n[bad\n!keep.log\n"[..], false),
        (&b"*.log\n\xff\n!keep.log\n"[..], false),
        (&b"*.log\nx{y\n!keep.log\n"[..], false),
        (&b"*.log\nx{y\n\xff\n!keep.log\n"[..], true),
        (&b"name\\ \r"[..], false),
        (&b"name\\ \r\n"[..], false),
    ] {
        std::fs::write(&path, bytes).unwrap();
        let mut expected = GitignoreBuilder::new(".");
        let failure = expected.add(&path);
        // These fixtures have at most one malformed glob, so a partial error
        // denotes the old builder's combined glob and decoding failure.
        assert_eq!(
            failure.as_ref().is_some_and(ignore::Error::is_partial),
            expected_error
        );
        let expected = expected.build().unwrap();
        let mut actual_error = false;
        let actual = load_file(
            &path,
            Path::new("."),
            &mut actual_error,
            &WorkerPermit::for_test(),
        );
        assert_eq!(actual_error, expected_error, "{bytes:?}");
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
