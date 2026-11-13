#[test]
fn line_starts_skip_a_final_newline_and_keep_empty_lines() {
    assert!(super::line_starts(b"").is_empty());
    assert_eq!(super::line_starts(b"a"), [0]);
    assert_eq!(super::line_starts(b"a\n"), [0]);
    assert_eq!(super::line_starts(b"a\nb"), [0, 2]);
    assert_eq!(super::line_starts(b"\n\nc\n"), [0, 1, 2]);
}

#[cfg(unix)]
#[test]
fn retained_alias_requires_the_same_identity_and_generation() {
    use std::os::unix::fs::symlink;
    let fixture =
        crate::test_fixtures::FixtureDir::new(&[("a.org", b"* First\n"), ("b.org", b"* Other\n")]);
    let first = fixture.path().join("a.org");
    let second = fixture.path().join("b.org");
    let alias = fixture.path().join("alias.org");
    let hard_link = fixture.path().join("hard.org");
    symlink(&first, &alias).unwrap();
    std::fs::hard_link(&first, &hard_link).unwrap();
    let permit = crate::worker::WorkerPermit::for_test();
    let resource = crate::loading::read_file_snapshot(&first, &permit).unwrap();
    assert!(resource.retained_file_is_usable(&alias, None, false, &permit));
    assert!(!resource.retained_file_is_usable(&hard_link, None, false, &permit));
    std::fs::remove_file(&alias).unwrap();
    symlink(&second, &alias).unwrap();
    assert!(!resource.retained_file_is_usable(&alias, None, false, &permit));
    std::fs::remove_file(&alias).unwrap();
    symlink(&first, &alias).unwrap();
    assert!(resource.retained_file_is_usable(&alias, None, false, &permit));
    std::fs::write(&first, "* Changed generation\n").unwrap();
    assert!(!resource.retained_file_is_usable(&alias, None, false, &permit));
}
