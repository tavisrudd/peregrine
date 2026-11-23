use super::resolve_input_path;
use crate::document::OrgCapabilities as _;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::paths::tests::rg_available;
use std::fs;
use std::path::Path;

#[test]
fn tracked_path_overflow_reaches_lookup_error() {
    if !crate::test_fixtures::run_isolated(
        "org_scan::id_lookup::tests::tracked_path_overflow_reaches_lookup_error",
        |_| {},
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    fixture.executable("git", b"#!/bin/sh\nhead -c 67108865 /dev/zero\n");
    fixture.prepend_to_path();
    let error =
        super::git_tracked(fixture.path(), &[fixture.path().join("source.org")]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "stdout exceeded capture limit of 67108864 bytes"
    );
}

#[test]
fn relative_input_paths_become_absolute() {
    use crate::test_fixtures::{FixtureDir, fixture};
    let cwd = std::env::current_dir().unwrap();
    let bare = resolve_input_path(Path::new("x.org"), None, &crate::test_fixtures::CATALOG)
        .unwrap()
        .path;
    assert_eq!(bare, cwd.join("x.org"));
    assert_eq!(bare.parent(), Some(cwd.as_path()));
    if !rg_available() {
        return;
    }
    let dir = FixtureDir::new(&[fixture!("tests/fixtures/lookup/nested/match.org")]);
    // A relative path from the working directory to the fixtures, so the
    // test runs from any directory, not only the checkout.
    let mut relative = std::path::PathBuf::new();
    for _ in cwd.components().skip(1) {
        relative.push("..");
    }
    let relative = relative.join(dir.path().strip_prefix("/").unwrap());
    let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
    let found = resolve_input_path(
        &relative.join("tests/fixtures/lookup"),
        Some(&target),
        &crate::test_fixtures::CATALOG,
    )
    .unwrap()
    .path;
    assert!(found.is_absolute());
    assert!(found.ends_with("lookup/nested/match.org"));
}

#[test]
fn directory_lookup_verifies_exact_id_and_warns_on_duplicates() {
    if !rg_available() {
        return;
    }
    use crate::test_fixtures::{FixtureDir, fixture};
    let dir = FixtureDir::new(&[
        fixture!("tests/fixtures/lookup/other.org"),
        fixture!("tests/fixtures/lookup/nested/match.org"),
        fixture!("tests/fixtures/lookup/nested/archive.org_archive"),
        fixture!("tests/fixtures/duplicates/one.org"),
        fixture!("tests/fixtures/duplicates/two.org"),
    ]);
    let fixtures = dir.path().join("tests/fixtures");
    let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
    let found = resolve_input_path(
        &fixtures.join("lookup"),
        Some(&target),
        &crate::test_fixtures::CATALOG,
    )
    .unwrap();
    assert!(found.path.ends_with("lookup/nested/match.org"));
    assert!(found.duplicate.is_none());
    let archived = InitialTarget::Jump(JumpTarget::Id("org:archive-target".into()));
    let found = resolve_input_path(
        &fixtures.join("lookup"),
        Some(&archived),
        &crate::test_fixtures::CATALOG,
    )
    .unwrap()
    .path;
    assert!(found.ends_with("lookup/nested/archive.org_archive"));
    assert!(crate::mode::mode_for(&found).org_source());
    assert!(
        resolve_input_path(
            &fixtures.join("lookup"),
            None,
            &crate::test_fixtures::CATALOG
        )
        .is_err()
    );
    let duplicate = InitialTarget::Jump(JumpTarget::Id("org:duplicate-target".into()));
    let found = resolve_input_path(
        &fixtures.join("duplicates"),
        Some(&duplicate),
        &crate::test_fixtures::CATALOG,
    )
    .unwrap();
    assert!(found.path.ends_with("duplicates/one.org"));
    let warning = found.duplicate.expect("a duplicate warning");
    assert_eq!(warning.summary, "Duplicate ID in 2 files; opened one.org");
    assert!(
        warning
            .details
            .starts_with("Org ID \"org:duplicate-target\" is in 2 files below ")
            && warning.details.ends_with(": one.org (opened), two.org"),
        "{}",
        warning.details
    );
    let missing = InitialTarget::Jump(JumpTarget::Id("org:missing".into()));
    let error = resolve_input_path(
        &fixtures.join("lookup"),
        Some(&missing),
        &crate::test_fixtures::CATALOG,
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn directory_lookup_searches_hidden_ignored_and_uppercase_files() {
    if !rg_available() {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    let root = fixture.path().join("lookup");
    fs::create_dir_all(root.join(".hidden")).unwrap();
    fs::write(root.join(".ignore"), "ignored.org\n").unwrap();
    let entry = |id: &str| format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n");
    fs::write(root.join("ignored.org"), entry("org:ignored")).unwrap();
    fs::write(root.join(".hidden/note.org"), entry("org:hidden")).unwrap();
    let mut latin1 = entry("org:upper").into_bytes();
    latin1.extend_from_slice(b"caf\xe9\n");
    fs::write(root.join("NOTE.ORG"), latin1).unwrap();
    fs::write(root.join("a.org"), entry("org:twice")).unwrap();
    fs::write(root.join(".hidden/b.org"), entry("org:twice")).unwrap();
    let lookup = |id: &str| {
        resolve_input_path(
            &root,
            Some(&InitialTarget::Jump(JumpTarget::Id(id.into()))),
            &crate::test_fixtures::CATALOG,
        )
        .map(|found| found.path)
    };
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(root.join("locked")).unwrap();
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    assert!(lookup("org:ignored").unwrap().ends_with("ignored.org"));
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(lookup("org:hidden").unwrap().ends_with(".hidden/note.org"));
    assert!(lookup("org:upper").unwrap().ends_with("NOTE.ORG"));
    assert!(lookup("org:twice").unwrap().ends_with("a.org"));
}

fn entry(id: &str) -> Vec<u8> {
    format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n").into_bytes()
}

/// The file a duplicate ID opens below `root`, relative to it, and the
/// echo-area summary when it warns.
fn open_duplicate(root: &Path, id: &str) -> (String, Option<String>) {
    let target = InitialTarget::Jump(JumpTarget::Id(id.into()));
    let found = resolve_input_path(root, Some(&target), &crate::test_fixtures::CATALOG).unwrap();
    let path = found.path.strip_prefix(root).unwrap().display().to_string();
    (path, found.duplicate.map(|warning| warning.summary))
}

#[test]
fn duplicate_ids_prefer_visible_then_shallow_then_path_order() {
    use crate::test_fixtures::FixtureDir;
    let hidden = entry("org:hidden-vs-deep");
    let shallow = entry("org:shallow");
    let order = entry("org:order");
    let dir = FixtureDir::new(&[
        (".hidden/x.org", &hidden),
        ("a/b/c/x.org", &hidden),
        ("a/x.org", &shallow),
        ("z.org", &shallow),
        ("b.org", &order),
        ("a.org", &order),
        ("c.org", &order),
    ]);
    let root = dir.path();
    assert_eq!(
        open_duplicate(root, "org:hidden-vs-deep"),
        (
            "a/b/c/x.org".into(),
            Some("Duplicate ID in 2 files; opened a/b/c/x.org".into())
        )
    );
    assert_eq!(open_duplicate(root, "org:shallow").0, "z.org");
    assert_eq!(
        open_duplicate(root, "org:order"),
        (
            "a.org".into(),
            Some("Duplicate ID in 3 files; opened a.org".into())
        )
    );
}

#[test]
fn duplicate_ids_prefer_the_one_git_tracked_copy_silently() {
    use crate::test_fixtures::FixtureDir;
    let one = entry("org:one-tracked");
    let two = entry("org:two-tracked");
    let none = entry("org:none-tracked");
    let dir = FixtureDir::new(&[
        ("notes/deep/tracked.org", &one),
        ("copy.org", &one),
        (".worktrees/w/notes/deep/tracked.org", &one),
        ("notes/deep/second.org", &two),
        ("notes/first.org", &two),
        ("untracked.org", &two),
        ("x.org", &none),
        ("y.org", &none),
    ]);
    let root = dir.path();
    let git = |args: &[&str]| {
        let status = crate::worker::git_command()
            .arg("-C")
            .arg(root)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "add",
        "notes/deep/tracked.org",
        "notes/deep/second.org",
        "notes/first.org",
    ]);
    // One tracked copy: it wins over shallower untracked ones, silently.
    assert_eq!(
        open_duplicate(root, "org:one-tracked"),
        ("notes/deep/tracked.org".into(), None)
    );
    // Two tracked: the preferred tracked one, with a warning that
    // counts only the tracked copies.
    assert_eq!(
        open_duplicate(root, "org:two-tracked"),
        (
            "notes/first.org".into(),
            Some("Duplicate ID in 2 files; opened notes/first.org".into())
        )
    );
    // None tracked: the preferred of all, with a warning.
    assert_eq!(
        open_duplicate(root, "org:none-tracked"),
        (
            "x.org".into(),
            Some("Duplicate ID in 2 files; opened x.org".into())
        )
    );
    // A search root below the repository's top works the same.
    assert_eq!(
        open_duplicate(&root.join("notes"), "org:two-tracked"),
        (
            "first.org".into(),
            Some("Duplicate ID in 2 files; opened first.org".into())
        )
    );
}

#[test]
fn org_ids_count_only_where_the_session_catalog_selects_org_source() {
    use crate::navigation_target::{InitialTarget, JumpTarget};
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    use pere_core::rules::Pattern;
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (
            "note.derived",
            b":PROPERTIES:\n:ID: registered-id\n:END:\n* Note\n",
        ),
        (
            "plain.org",
            b":PROPERTIES:\n:ID: replaced-id\n:END:\n* Plain\n",
        ),
    ]);
    let find = |id: &str, catalog: &pere_core::mode::Catalog| {
        let target = InitialTarget::Jump(JumpTarget::Id(id.into()));
        super::resolve_input_path(fixture.path(), Some(&target), catalog).map(|found| found.path)
    };
    let builtin = crate::test_fixtures::CATALOG.clone();
    // A registered Org-derived suffix is searched and accepted.
    let (derived, _) = registered_catalog(DerivedMode::of(&crate::document::mode::ORG_MODE));
    assert!(
        find("registered-id", &derived)
            .unwrap()
            .ends_with("note.derived")
    );
    assert!(find("registered-id", &builtin).is_err());
    // A registered non-Org mode replacing `.org` hides that file's literal ID,
    // although the built-in `*.org` glob still finds it.
    assert!(
        find("replaced-id", &builtin)
            .unwrap()
            .ends_with("plain.org")
    );
    let (replaced, _) = registered_catalog(DerivedMode {
        rules: &[Pattern::Extension("org")],
        ..DerivedMode::of(&pere_syntax::prog::TEXT_MODE)
    });
    assert!(find("replaced-id", &replaced).is_err());
}

#[test]
fn org_id_discovery_matches_registered_file_names_literally() {
    use crate::navigation_target::{InitialTarget, JumpTarget};
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    use pere_core::rules::Pattern;
    // Rule text is literal; each of these names is also glob syntax.
    const NAMES: [&str; 8] = [
        "note[1]",
        "a*b",
        "q?",
        "{x,y}",
        "!bang",
        "back\\slash",
        "c]d",
        "e[f",
    ];
    static RULES: [Pattern<'static>; 8] = [
        Pattern::Name(NAMES[0]),
        Pattern::Name(NAMES[1]),
        Pattern::Name(NAMES[2]),
        Pattern::Name(NAMES[3]),
        Pattern::Name(NAMES[4]),
        Pattern::Name(NAMES[5]),
        Pattern::Name(NAMES[6]),
        Pattern::Name(NAMES[7]),
    ];
    let texts: Vec<_> = NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            (
                *name,
                format!(":PROPERTIES:\n:ID: literal-{index}\n:END:\n* Note\n"),
            )
        })
        .collect();
    let mut files: Vec<(&str, &[u8])> = texts
        .iter()
        .map(|(name, text)| (*name, text.as_bytes()))
        .collect();
    // Files a glob reading of those names would match instead.
    files.push(("note1", b":PROPERTIES:\n:ID: decoy\n:END:\n"));
    let fixture = crate::test_fixtures::FixtureDir::new(&files);
    let (catalog, _) = registered_catalog(DerivedMode {
        rules: &RULES,
        ..DerivedMode::of(&crate::document::mode::ORG_MODE)
    });
    for (index, name) in NAMES.iter().enumerate() {
        let target = InitialTarget::Jump(JumpTarget::Id(format!("literal-{index}")));
        let found = super::resolve_input_path(fixture.path(), Some(&target), &catalog)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(found.path, fixture.path().join(name));
    }
    let decoy = InitialTarget::Jump(JumpTarget::Id("decoy".into()));
    assert!(super::resolve_input_path(fixture.path(), Some(&decoy), &catalog).is_err());
}
