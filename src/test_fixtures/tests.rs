use super::{load_checkout_sources, load_org_files, test_module_owners};

#[test]
fn source_reader_rejects_missing_or_retained_checkouts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("checkout");
    assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, false)).is_err());
    assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, true)).is_err());
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("crates")).unwrap();
    std::fs::write(root.join("src/reused.rs"), "other revision").unwrap();
    assert!(std::panic::catch_unwind(|| load_checkout_sources(&root, true)).is_err());
    assert_eq!(load_checkout_sources(&root, false)[0].1, "other revision");
}

#[test]
fn source_guard_reports_retained_skip() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mode::tests::only_packages_and_the_catalog_name_modes_or_file_types",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    if cfg!(pere_embed_test_corpus) {
        assert!(
            stdout.contains("ignored, source scans require the build checkout"),
            "{stdout}"
        );
    } else {
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
    }
}

#[test]
fn test_modules_are_owned_by_the_file_that_declares_them() {
    let sources: &[(&str, &str)] = &[
        ("src/main.rs", "mod a;\n#[cfg(test)]\nmod tests;\n"),
        ("src/tests.rs", ""),
        (
            "src/a.rs",
            "/// Doc.\n#[cfg(test)]\n#[path = \"a_suite.rs\"]\npub(crate) mod suite;\nmod b;\n",
        ),
        ("src/a_suite.rs", ""),
        ("src/a/b.rs", "#[cfg(all(test, unix))]\nmod tests;\n"),
        ("src/a/b/tests.rs", "mod nested;\n"),
        ("src/a/b/tests/nested.rs", ""),
        (
            "src/a/c.rs",
            "#[cfg(not(test))]\nmod tests;\n    #[cfg(test)]\n    mod inner;\n",
        ),
        ("src/a/c/tests.rs", ""),
        ("src/a/c/inner.rs", ""),
    ];
    let mut owners = test_module_owners(sources);
    owners.sort();
    assert_eq!(
        owners,
        [
            ("src/a/b/tests.rs", "src/a/b.rs"),
            ("src/a/b/tests/nested.rs", "src/a/b.rs"),
            ("src/a_suite.rs", "src/a.rs"),
            ("src/tests.rs", "src/main.rs"),
        ]
    );
}

#[test]
fn live_corpus_observes_additions_edits_and_removals() {
    let root = tempfile::tempdir().unwrap();
    let note = root.path().join("notes/nested/first.org");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, "before").unwrap();
    for excluded in [".hidden/hidden.org", "target/bulk.org"] {
        let path = root.path().join(excluded);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "excluded").unwrap();
    }
    assert_eq!(
        load_org_files(root.path(), None),
        [("notes/nested/first.org".to_owned(), b"before".to_vec())]
    );
    std::fs::write(&note, "after").unwrap();
    let second = root.path().join("second.org");
    std::fs::write(&second, "new").unwrap();
    assert_eq!(
        load_org_files(root.path(), None),
        [
            ("notes/nested/first.org".to_owned(), b"after".to_vec()),
            ("second.org".to_owned(), b"new".to_vec())
        ]
    );
    std::fs::remove_file(note).unwrap();
    assert_eq!(
        load_org_files(root.path(), None),
        [("second.org".to_owned(), b"new".to_vec())]
    );
}

#[test]
fn embedded_corpus_needs_no_checkout() {
    let root = tempfile::tempdir().unwrap();
    let absent = root.path().join("absent");
    let embedded = [("notes/frozen.org", b"frozen".as_slice())];
    assert_eq!(
        load_org_files(&absent, Some(&embedded)),
        [("notes/frozen.org".to_owned(), b"frozen".to_vec())]
    );
    assert!(load_org_files(&absent, Some(&[])).is_empty());
}
