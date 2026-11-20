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
        (
            "src/guest.rs",
            "#[cfg(test)]\npub(in crate::tui) mod tests;\n",
        ),
        ("src/guest/tests.rs", ""),
    ];
    let mut owners = test_module_owners(sources);
    owners.sort();
    assert_eq!(
        owners,
        [
            ("src/a/b/tests.rs", "src/a/b.rs"),
            ("src/a/b/tests/nested.rs", "src/a/b.rs"),
            ("src/a_suite.rs", "src/a.rs"),
            ("src/guest/tests.rs", "src/guest.rs"),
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

/// The child of `git_fixtures_ignore_an_inherited_git_dir`: it runs the fixture
/// helpers in a fresh directory while `GIT_DIR` names the scratch repository.
#[test]
fn inherited_git_dir_child() {
    let Some(work) = std::env::var_os("PERE_C1299_WORK") else {
        return;
    };
    let work = std::path::Path::new(&work);
    super::git(work, &["init", "-q"]);
    super::git_commit(work, "fixture commit");
}

/// Git hooks and `rebase --exec` export `GIT_DIR`; fixture git commands must
/// not follow it into another repository (C1299). The variable is set on a
/// child process only, so parallel tests keep their own environment.
#[test]
fn git_fixtures_ignore_an_inherited_git_dir() {
    let scratch = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    super::git(scratch.path(), &["init", "-q"]);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "test_fixtures::tests::inherited_git_dir_child"])
        .env("GIT_DIR", scratch.path().join(".git"))
        .env("PERE_C1299_WORK", work.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        work.path().join(".git").exists(),
        "the fixture initialised the repository in its own directory"
    );
    let bare = crate::worker::git_command()
        .arg("-C")
        .arg(scratch.path())
        .args(["config", "--get", "core.bare"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bare.stdout).trim(), "false");
    let head = crate::worker::git_command()
        .arg("-C")
        .arg(scratch.path())
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .unwrap();
    assert!(
        !head.status.success(),
        "the scratch repository gained a commit"
    );
}

/// Every program and test `git` start goes through `worker::git_command`, which
/// removes the inherited repository variables. The build script is the one
/// exception: it reads the identity of the checkout it is built in, runs
/// before any library exists, and its input is the build's own repository.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn only_the_git_builder_starts_git() {
    let needle = ["Command::new(", "\"git\")"].concat();
    let allowed = [
        "crates/pere-runtime/src/worker.rs",
        "crates/pere-bin/build.rs",
        "src/test_fixtures/tests.rs",
    ];
    let mut offenders: Vec<&str> = super::sources()
        .iter()
        .filter(|(path, text)| text.contains(&needle) && !allowed.contains(path))
        .map(|(path, _)| *path)
        .collect();
    let integration = super::checkout_fixture("crates/pere-bin/tests/fix_org_links.rs");
    if String::from_utf8(integration.1).unwrap().contains(&needle) {
        offenders.push(integration.0);
    }
    assert!(
        offenders.is_empty(),
        "start git with crate::worker::git_command(): {offenders:?}"
    );
}
