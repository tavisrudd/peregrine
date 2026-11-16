use super::*;

fn config_paths(root: &Path, global: Option<&Path>) -> crate::paths::StartupPaths {
    crate::paths::StartupPaths::new(None, None, Ok(root.to_owned()), |name| match name {
        "GIT_CONFIG_GLOBAL" => global.map(|path| path.as_os_str().to_owned()),
        "GIT_CONFIG_SYSTEM" => Some(root.join("system").into_os_string()),
        _ => None,
    })
}

#[cfg(unix)]
#[test]
fn stale_excludes_lookup_is_not_cached_after_symlink_replacement() {
    use std::os::unix::fs::symlink;

    let tree = super::super::tests::Tree::new();
    let a = tree.0.join("a");
    let b = tree.0.join("b");
    let config = tree.0.join("config");
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    symlink(&a, &config).unwrap();
    let paths = config_paths(&tree.0, Some(&config));
    let permit = WorkerPermit::for_test();
    assert_eq!(
        paths
            .global_excludes_path(&permit, || {
                std::fs::remove_file(&config).unwrap();
                symlink(&b, &config).unwrap();
                Some(b.clone())
            })
            .unwrap(),
        Some(b.clone())
    );
    std::fs::remove_file(&config).unwrap();
    symlink(&a, &config).unwrap();
    assert_eq!(
        paths
            .global_excludes_path(&permit, || Some(a.clone()))
            .unwrap(),
        Some(a)
    );
}

#[cfg(unix)]
#[test]
fn stale_excludes_lookup_cannot_overwrite_newer_publications_after_aba() {
    use std::os::unix::fs::symlink;

    let tree = super::super::tests::Tree::new();
    let a = tree.0.join("a");
    let b = tree.0.join("b");
    let c = tree.0.join("c");
    let config = tree.0.join("config");
    for path in [&a, &b, &c] {
        std::fs::write(path, "config").unwrap();
    }
    symlink(&a, &config).unwrap();
    let paths = config_paths(&tree.0, Some(&config));
    let permit = WorkerPermit::for_test();
    paths
        .global_excludes_path(&permit, || Some(a.clone()))
        .unwrap();
    std::fs::remove_file(&config).unwrap();
    symlink(&b, &config).unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let paths = &paths;
        let b = &b;
        let old = scope.spawn(move || {
            paths
                .global_excludes_path(&WorkerPermit::for_test(), || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Some(b.clone())
                })
                .unwrap()
        });
        started_rx.recv().unwrap();
        for target in [&c, &a, b] {
            std::fs::remove_file(&config).unwrap();
            symlink(target, &config).unwrap();
            if target != b {
                assert_eq!(
                    paths
                        .global_excludes_path(&permit, || Some(target.clone()))
                        .unwrap(),
                    Some(target.clone())
                );
            }
        }
        release_tx.send(()).unwrap();
        assert_eq!(old.join().unwrap(), Some(b.clone()));
    });
    let fresh = tree.0.join("fresh");
    assert_eq!(
        paths
            .global_excludes_path(&permit, || Some(fresh.clone()))
            .unwrap(),
        Some(fresh)
    );
}

#[test]
fn excludes_lookup_reuses_admitted_configs_and_invalidates_changes() {
    let tree = super::super::tests::Tree::new();
    let config = tree.0.join("config");
    let paths = config_paths(&tree.0, Some(&config));
    let permit = WorkerPermit::for_test();
    let calls = std::cell::Cell::new(0);
    let scan = || {
        paths
            .global_excludes_path(&permit, || {
                calls.set(calls.get() + 1);
                Some(config.clone())
            })
            .unwrap()
    };
    assert_eq!(scan(), Some(config.clone()));
    assert_eq!(scan(), Some(config.clone()));
    assert_eq!(calls.get(), 1);
    std::fs::write(&config, "one").unwrap();
    assert_eq!(scan(), Some(config.clone()));
    assert_eq!(calls.get(), 2);
    std::fs::write(&config, "a larger config").unwrap();
    assert_eq!(scan(), Some(config.clone()));
    assert_eq!(calls.get(), 3);
    std::fs::remove_file(&config).unwrap();
    assert_eq!(scan(), Some(config));
    assert_eq!(calls.get(), 4);
}

#[test]
fn concurrent_excludes_lookups_do_not_hold_the_cache_lock_while_parsing() {
    let tree = super::super::tests::Tree::new();
    let paths = config_paths(&tree.0, None);
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let paths = &paths;
            let barrier = &barrier;
            scope.spawn(move || {
                paths
                    .global_excludes_path(&WorkerPermit::for_test(), || {
                        barrier.wait();
                        None
                    })
                    .unwrap();
            });
        }
    });
}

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
