use super::*;

fn binary(records: &[(&str, f64, u64)]) -> Vec<u8> {
    let mut bytes = 3u32.to_le_bytes().to_vec();
    bytes.extend_from_slice(&(records.len() as u64).to_le_bytes());
    for (path, rank, epoch) in records {
        bytes.extend_from_slice(&(path.len() as u64).to_le_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(&rank.to_le_bytes());
        bytes.extend_from_slice(&epoch.to_le_bytes());
    }
    bytes
}

fn names(decoded: &Decoded, now: u64) -> Vec<Vec<u8>> {
    decoded
        .rank(now, &WorkerPermit::for_test())
        .unwrap()
        .iter()
        .map(|index| {
            decoded
                .path(decoded.records[*index as usize])
                .as_bytes()
                .to_vec()
        })
        .collect()
}

#[test]
fn pinned_formats_share_frecency_and_reverse_stored_ties() {
    let permit = WorkerPermit::for_test();
    let now = 1_000_000;
    let facts = [
        ("/hour", 1.0, now - 3599),
        ("/day", 2.0, now - 3600),
        ("/week", 8.0, now - 86_400),
        ("/old", 16.0, now - 604_800),
        ("/future", 2.0, now + 1),
    ];
    let text: String = facts
        .iter()
        .map(|(path, rank, epoch)| format!("{epoch:010}\t{rank:010.2}\t{path}\n"))
        .collect();
    let binary_decoded = decode(binary(&facts), Format::Binary, &permit).unwrap();
    let text = decode(text.into_bytes(), Format::Text, &permit).unwrap();
    let expected = ["/future", "/old", "/week", "/day", "/hour"].map(|s| s.as_bytes().to_vec());
    assert_eq!(names(&binary_decoded, now), expected);
    assert_eq!(names(&binary_decoded, now), names(&text, now));
    let equal: Vec<_> = (0..512).map(|index| format!("/tie-{index}")).collect();
    let facts: Vec<_> = equal.iter().map(|path| (path.as_str(), 1.0, now)).collect();
    let decoded = decode(binary(&facts), Format::Binary, &permit).unwrap();
    let text: String = facts
        .iter()
        .map(|(path, rank, epoch)| format!("{epoch:010}\t{rank:010.2}\t{path}\n"))
        .collect();
    let textual = decode(text.into_bytes(), Format::Text, &permit).unwrap();
    assert_eq!(names(&decoded, now), names(&textual, now));
    assert_eq!(
        names(&decoded, now),
        equal
            .iter()
            .rev()
            .map(|s| s.as_bytes().to_vec())
            .collect::<Vec<_>>()
    );
    // Both pinned upstreams use total_cmp: positive zero ranks ahead of
    // negative zero. Equal signed zeros still reverse the stored order.
    let zeros = decode(
        binary(&[
            ("/negative-first", -0.0, now),
            ("/positive", 0.0, now),
            ("/negative-last", -0.0, now),
        ]),
        Format::Binary,
        &permit,
    )
    .unwrap();
    assert_eq!(
        names(&zeros, now),
        [
            b"/positive".to_vec(),
            b"/negative-last".to_vec(),
            b"/negative-first".to_vec()
        ]
    );
}

#[test]
fn text_rank_quantization_ties_use_reverse_stored_order() {
    let permit = WorkerPermit::for_test();
    // These ranks differ before the text writer's two-decimal rounding.
    // A persisted text snapshot ranks the parsed values, not lost digits.
    let stored = [0.101_f64, 0.102, 0.103];
    let text: String = stored
        .iter()
        .enumerate()
        .map(|(index, rank)| format!("0000000000\t{rank:010.2}\t/tie-{index}\n"))
        .collect();
    let decoded = decode(text.into_bytes(), Format::Text, &permit).unwrap();
    assert_eq!(
        names(&decoded, 0),
        [b"/tie-2".to_vec(), b"/tie-1".to_vec(), b"/tie-0".to_vec()]
    );
}

#[test]
fn text_parser_preserves_path_whitespace_and_normalizes_rank() {
    let permit = WorkerPermit::for_test();
    let decoded = decode(
        " \t\r\n\u{2003}10\t-inf\t /a b\tc  \r\n11 inf /last"
            .as_bytes()
            .to_vec(),
        Format::Text,
        &permit,
    )
    .unwrap();
    assert_eq!(decoded.path(decoded.records[0]), "/a b\tc  ");
    assert_eq!(decoded.records[0].rank, 0.01);
    assert_eq!(decoded.records[1].rank, 9_999_999.99);
    assert_eq!(decoded.path(decoded.records[1]), "/last");
    for text in ["bad", "1 NaN /x", "1 2", "1 2 ", "-1 2 /x", "1 x /x"] {
        assert!(matches!(
            decode(text.as_bytes().to_vec(), Format::Text, &permit),
            Err(Error::Retry(Reason::DecodeIncompatible))
        ));
    }
}

#[test]
fn content_zoxide_may_read_retries_and_only_the_byte_cap_fails() {
    let permit = WorkerPermit::for_test();
    let retried = |bytes: Vec<u8>| {
        matches!(
            decode(bytes, Format::Binary, &permit),
            Err(Error::Retry(Reason::DecodeIncompatible))
        )
    };
    let valid = binary(&[("/path", 1.0, 0)]);
    for end in 0..valid.len() {
        assert!(retried(valid[..end].to_vec()), "{end}");
    }
    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(retried(trailing));
    for rank in [-1.0, f64::NAN, f64::INFINITY] {
        assert!(retried(binary(&[("/path", rank, 0)])));
    }
    for path in ["relative", "", "/bad\0path"] {
        assert!(retried(binary(&[(path, 1.0, 0)])));
    }
    let mut non_utf8 = binary(&[("/pa", 1.0, 0)]);
    non_utf8[21] = 0xff;
    assert!(retried(non_utf8));
    assert!(matches!(
        decode(4u32.to_le_bytes().to_vec(), Format::Binary, &permit),
        Err(Error::Retry(Reason::UnsupportedFormat))
    ));
    let mut excessive = 3u32.to_le_bytes().to_vec();
    excessive.extend_from_slice(&((RECORD_LIMIT + 1) as u64).to_le_bytes());
    assert!(matches!(
        decode(excessive, Format::Binary, &permit),
        Err(Error::Retry(Reason::RecordLimit))
    ));
    let lines: String = (0..=RECORD_LIMIT)
        .map(|index| format!("0 1 /{index}\n"))
        .collect();
    assert!(matches!(
        decode(lines.into_bytes(), Format::Text, &permit),
        Err(Error::Retry(Reason::RecordLimit))
    ));
    assert!(matches!(
        decode(vec![0; DATABASE_BYTES + 1], Format::Binary, &permit),
        Err(Error::Failure(_))
    ));
}

#[test]
fn existence_and_dedup_preserve_raw_dot_spelling() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("directory");
    fs::create_dir(&path).unwrap();
    let raw = format!("{}/./directory", fixture.path().display());
    let plain = path.to_str().unwrap();
    let decoded = decode(
        binary(&[
            (plain, 1.0, 0),
            (&raw, 1.0, 0),
            (plain, 2.0, 0),
            ("/certainly-missing-c723", 100.0, 0),
        ]),
        Format::Binary,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let permit = WorkerPermit::for_test();
    let paths = decoded
        .eligible(&decoded.rank(0, &permit).unwrap(), false, &permit)
        .unwrap();
    assert_eq!(
        paths.iter().map(|p| p.as_os_str()).collect::<Vec<_>>(),
        [path.as_os_str(), std::ffi::OsStr::new(&raw)]
    );
}

#[cfg(unix)]
#[test]
fn symlink_policy_matches_upstream_and_dangling_links_are_absent() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("real");
    let link = fixture.path().join("link");
    let dangling = fixture.path().join("dangling");
    fs::create_dir(&path).unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();
    std::os::unix::fs::symlink(fixture.path().join("missing"), &dangling).unwrap();
    let permit = WorkerPermit::for_test();
    let decoded = decode(
        binary(&[
            (path.to_str().unwrap(), 1.0, 0),
            (link.to_str().unwrap(), 1.0, 0),
            (dangling.to_str().unwrap(), 1.0, 0),
        ]),
        Format::Binary,
        &permit,
    )
    .unwrap();
    let ranks = decoded.rank(0, &permit).unwrap();
    assert_eq!(
        decoded.eligible(&ranks, false, &permit).unwrap(),
        [link, path.clone()]
    );
    assert_eq!(decoded.eligible(&ranks, true, &permit).unwrap(), [path]);
}

#[cfg(unix)]
fn fixture_settings(dir: &Path) -> (Settings, PathBuf) {
    let executable = dir.join("zoxide-stub");
    let calls = dir.join("calls");
    // All controlled shell arguments are quoted; this fixture never uses env mutation.
    crate::test_fixtures::publish_executable(&executable, b"#!/bin/sh\nprintf 'call\\n' >> \"$_ZO_DATA_DIR/calls\"\nprintf '/from-process\\n/from-process\\n/from-process/./raw\\n'\n");
    let mut settings = Settings::empty();
    settings.policy_mut().data_dir = Some(dir.to_owned());
    settings.startup_root = Some(dir.to_owned());
    settings.executable = executable.into_os_string();
    (settings, calls)
}

#[cfg(unix)]
#[test]
fn native_supported_files_never_spawn_and_temp_files_are_ignored() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, calls) = fixture_settings(fixture.path());
    let permit = WorkerPermit::for_test();
    fs::write(fixture.path().join("tmp_crashed"), []).unwrap();
    assert_eq!(
        settings.load(&permit).unwrap_err(),
        "No zoxide history found"
    );
    fs::write(
        fixture.path().join("db.zo"),
        binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
    )
    .unwrap();
    assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
    fs::remove_file(fixture.path().join("db.zo")).unwrap();
    fs::write(
        fixture.path().join("db.txt"),
        format!("0 1 {}", fixture.path().display()),
    )
    .unwrap();
    assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
    assert!(!calls.exists());
}

/// The stub stays executable while a sibling test's child holds a writer
/// inherited from an earlier publication: an in-place rewrite of the stub
/// (the former `fs::write` fixture) fails here with ETXTBSY.
#[cfg(target_os = "linux")]
#[test]
fn fallback_stub_survives_a_writer_inherited_by_a_sibling_child() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, _) = fixture_settings(fixture.path());
    let holder = crate::test_fixtures::InheritedWriter::hold(Path::new(&settings.executable));
    let (settings, calls) = fixture_settings(fixture.path());
    fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
    assert_eq!(
        settings.load(&WorkerPermit::for_test()).unwrap(),
        [
            PathBuf::from("/from-process"),
            PathBuf::from("/from-process/./raw")
        ]
    );
    assert_eq!(fs::read_to_string(&calls).unwrap(), "call\n");
    holder.release();
}

#[cfg(unix)]
#[test]
fn ambiguity_unknown_version_and_incompatible_text_each_fallback_once() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, calls) = fixture_settings(fixture.path());
    let permit = WorkerPermit::for_test();
    let bin = fixture.path().join("db.zo");
    let txt = fixture.path().join("db.txt");
    let expected = [
        PathBuf::from("/from-process"),
        PathBuf::from("/from-process/./raw"),
    ];
    fs::write(&bin, 4u32.to_le_bytes()).unwrap();
    assert_eq!(settings.load(&permit).unwrap(), expected);
    fs::remove_file(&bin).unwrap();
    fs::write(&txt, "0 1 /native\nnew incompatible schema").unwrap();
    assert_eq!(settings.load(&permit).unwrap(), expected);
    fs::write(&bin, binary(&[("/binary", 1.0, 0)])).unwrap();
    fs::write(&txt, "0 1 /text").unwrap();
    assert_eq!(settings.load(&permit).unwrap(), expected);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "call\ncall\ncall\n");
    fs::remove_file(&txt).unwrap();
    // Content the native reader rejects is zoxide's to read or reject.
    fs::write(&bin, [3, 0, 0, 0]).unwrap();
    assert_eq!(settings.load(&permit).unwrap(), expected);
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "call\ncall\ncall\ncall\n"
    );
}

#[test]
fn process_output_keeps_order_and_raw_spelling_and_rejects_unsafe_paths() {
    let permit = WorkerPermit::for_test();
    assert_eq!(
        ordered_output(b"/a\n/a/./b\n/a/b\n/a\n", &permit)
            .unwrap()
            .iter()
            .map(|p| p.as_os_str())
            .collect::<Vec<_>>(),
        [
            std::ffi::OsStr::new("/a"),
            std::ffi::OsStr::new("/a/./b"),
            std::ffi::OsStr::new("/a/b")
        ]
    );
    assert!(ordered_output(b"/a\nrelative\n", &permit).is_err());
    assert!(ordered_output(b"/a\0b", &permit).is_err());
    assert!(ordered_output(&vec![b'/'; OUTPUT_BYTES + 1], &permit).is_err());
    let excessive: String = (0..=CHOICE_LIMIT)
        .map(|index| format!("/choice-{index}\n"))
        .collect();
    assert_eq!(
        ordered_output(excessive.as_bytes(), &permit).unwrap().len(),
        CHOICE_LOOKAHEAD
    );
}

#[test]
fn fallback_ignores_unpublished_paths_after_the_overflow_witness() {
    let mut output: Vec<u8> = (0..CHOICE_LOOKAHEAD)
        .flat_map(|index| format!("/choice-{index}\n").into_bytes())
        .collect();
    // A duplicate before the witness does not consume a slot.
    let witness = format!("/choice-{}\n", CHOICE_LIMIT);
    output.truncate(output.len() - witness.len());
    output.extend_from_slice(b"/choice-0\n");
    let mut invalid_witness = output.clone();
    invalid_witness.extend_from_slice(b"relative\n");
    assert!(ordered_output(&invalid_witness, &WorkerPermit::for_test()).is_err());
    invalid_witness.truncate(output.len());
    invalid_witness.extend_from_slice(b"/bad\0name\n");
    assert!(ordered_output(&invalid_witness, &WorkerPermit::for_test()).is_err());
    output.extend_from_slice(witness.as_bytes());
    output.extend_from_slice(b"relative\n/bad\0name\n\xff\n");
    let paths = ordered_output(&output, &WorkerPermit::for_test()).unwrap();
    assert_eq!(paths.len(), CHOICE_LOOKAHEAD);
    assert_eq!(
        paths.last().unwrap(),
        &PathBuf::from(format!("/choice-{}", CHOICE_LIMIT))
    );
}

#[cfg(unix)]
#[test]
fn absolute_source_and_fallback_do_not_require_a_startup_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let (mut settings, calls) = fixture_settings(fixture.path());
    let permit = WorkerPermit::for_test();
    for startup in [None, Some(fixture.path().join("removed-startup"))] {
        settings.startup_root = startup;
        fs::write(
            fixture.path().join("db.zo"),
            binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
        )
        .unwrap();
        assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
        fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
        assert_eq!(settings.load(&permit).unwrap().len(), 2);
    }
    assert_eq!(fs::read_to_string(calls).unwrap(), "call\ncall\n");
    settings.policy_mut().data_dir = Some("relative".into());
    settings.startup_root = None;
    assert!(
        settings
            .load(&permit)
            .unwrap_err()
            .contains("relative _ZO_DATA_DIR")
    );
}

fn environment(pairs: &[(&str, &str)]) -> [Option<OsString>; ENVIRONMENT.len()] {
    ENVIRONMENT.map(|key| {
        pairs
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| OsString::from(value))
    })
}

#[test]
fn startup_source_policy_is_explicit_and_uses_platform_data_defaults() {
    let captured = environment(&[
        ("HOME", "/home/fixture"),
        ("USERPROFILE", "C:\\Users\\fixture"),
        ("XDG_DATA_HOME", "/data/local"),
        ("LOCALAPPDATA", "C:\\Data"),
        ("_ZO_RESOLVE_SYMLINKS", "1"),
        ("PATH", "/captured/path"),
    ]);
    let unused = || panic!("HOME is set; the account home is not consulted");
    assert_eq!(
        home(&captured, unused),
        Some(PathBuf::from("/home/fixture"))
    );
    let policy = Policy::derive(&captured, unused);
    #[cfg(all(unix, not(target_os = "macos")))]
    assert_eq!(policy.data_dir, Some(PathBuf::from("/data/local/zoxide")));
    #[cfg(target_os = "macos")]
    assert_eq!(
        policy.data_dir,
        Some(PathBuf::from(
            "/home/fixture/Library/Application Support/zoxide"
        ))
    );
    let mut settings = Settings::empty();
    settings.environment = captured;
    assert!(settings.resolve_symlinks());
    let captured = environment(&[
        ("HOME", "/home/fixture"),
        ("XDG_DATA_HOME", "relative-ignored"),
        ("_ZO_DATA_DIR", "relative-explicit"),
    ]);
    assert_eq!(
        Policy::derive(&captured, unused).data_dir,
        Some(PathBuf::from("relative-explicit"))
    );
    settings.environment = captured.clone();
    assert!(!settings.resolve_symlinks());
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut captured = captured;
        captured[0] = None;
        assert_eq!(
            Policy::derive(&captured, unused).data_dir,
            Some(PathBuf::from("/home/fixture/.local/share/zoxide"))
        );
    }
}

#[test]
fn startup_capture_defers_policy_to_the_loading_worker() {
    let settings = Settings::capture();
    assert!(settings.policy.get().is_none());
    assert_eq!(
        settings.environment[9],
        std::env::var_os("PATH"),
        "raw values are captured as they were at startup"
    );
}

#[cfg(unix)]
#[test]
fn account_home_reads_the_password_database() {
    let home = crate::paths::passwd_current_home().expect("the test account has a home directory");
    assert!(home.is_absolute(), "{}", home.display());
}

#[test]
fn account_home_fallback_applies_when_home_is_unset_or_empty() {
    for captured in [environment(&[]), environment(&[("HOME", "")])] {
        let account = || Some(PathBuf::from("/account/home"));
        assert_eq!(
            home(&captured, account),
            Some(PathBuf::from("/account/home"))
        );
        let policy = Policy::derive(&captured, account);
        assert!(policy.exclude.unwrap()[0].matches("/account/home"));
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(
            policy.data_dir,
            Some(PathBuf::from("/account/home/.local/share/zoxide"))
        );
    }
}

#[test]
fn exclude_globs_preserve_pinned_literal_wildcard_and_class_semantics() {
    let raw = std::env::join_paths(["/literal", "/wild/*", "/class/[ab]"]).unwrap();
    let patterns = compile_excludes(Some(&raw), None).unwrap();
    let matches = |path: &str| patterns.iter().any(|pattern| pattern.matches(path));
    assert!(matches("/literal"));
    assert!(!matches("/literal/child"));
    assert!(matches("/wild/child"));
    // Pattern::matches uses its default options, so '*' also matches
    // separators. Filesystem glob traversal has different defaults.
    assert!(matches("/wild/child/grandchild"));
    assert!(matches("/class/a"));
    assert!(matches("/class/b"));
    assert!(!matches("/class/c"));
    let explicit_empty =
        compile_excludes(Some(std::ffi::OsStr::new("")), Some(Path::new("/home"))).unwrap();
    assert!(
        !explicit_empty
            .iter()
            .any(|pattern| pattern.matches("/home"))
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_home_excludes_its_lossy_spelling() {
    use std::os::unix::ffi::OsStrExt;
    let home = Path::new(std::ffi::OsStr::from_bytes(b"/home/a\xffb"));
    let patterns = compile_excludes(None, Some(home)).unwrap();
    assert_eq!(patterns.len(), 1);
    assert!(patterns[0].matches("/home/a\u{fffd}b"));
    assert!(!patterns[0].matches("/home/ab"));
}

#[test]
fn default_home_exclude_is_a_literal_glob_and_filtering_allocates_nothing() {
    let home = Path::new("/home/a[b]*?");
    let patterns = compile_excludes(None, Some(home)).unwrap();
    assert!(patterns[0].matches("/home/a[b]*?"));
    assert!(!patterns[0].matches("/home/ab-other"));
    assert!(!patterns[0].matches("/home/a[b]*?/child"));
    let permit = WorkerPermit::for_test();
    let decoded = decode(
        binary(&[
            ("/home/a[b]*?", 3.0, 0),
            ("/home/a[b]*?/child", 2.0, 0),
            ("/home/ab-other", 1.0, 0),
        ]),
        Format::Binary,
        &permit,
    )
    .unwrap();
    let mut ranked = decoded.rank(0, &permit).unwrap();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        decoded.exclude(&mut ranked, &patterns, &permit).unwrap()
    });
    assert_eq!(allocations, 0);
    assert_eq!(ranked, [1, 2]);
}

#[cfg(unix)]
#[test]
fn native_formats_apply_home_and_explicit_glob_exclusions() {
    let fixture = tempfile::tempdir().unwrap();
    let (mut settings, calls) = fixture_settings(fixture.path());
    let home = fixture.path().join("home[a]*?");
    let child = home.join("child");
    let outside = fixture.path().join("outside");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir(&outside).unwrap();
    settings.policy_mut().exclude = compile_excludes(None, Some(&home));
    let records = [
        (home.to_str().unwrap(), 1.0, 0),
        (child.to_str().unwrap(), 1.0, 0),
        (outside.to_str().unwrap(), 1.0, 0),
    ];
    let text: String = records
        .iter()
        .map(|(path, rank, epoch)| format!("{epoch}\t{rank}\t{path}\n"))
        .collect();
    let text_file = fixture.path().join("db.txt");
    let binary_file = fixture.path().join("db.zo");
    fs::write(&text_file, &text).unwrap();
    let permit = WorkerPermit::for_test();
    assert_eq!(
        settings.load(&permit).unwrap(),
        [outside.clone(), child.clone()]
    );
    let raw = std::env::join_paths([
        Pattern::escape(child.to_str().unwrap()),
        Pattern::escape(outside.to_str().unwrap()),
    ])
    .unwrap();
    settings.policy_mut().exclude = compile_excludes(Some(&raw), Some(&home));
    // An explicit list replaces the default home exclusion.
    assert_eq!(
        settings.load(&permit).unwrap().as_slice(),
        std::slice::from_ref(&home)
    );
    fs::remove_file(&text_file).unwrap();
    fs::write(&binary_file, binary(&records)).unwrap();
    assert_eq!(
        settings.load(&permit).unwrap().as_slice(),
        std::slice::from_ref(&home)
    );
    settings.policy_mut().exclude = compile_excludes(None, Some(&home));
    assert_eq!(settings.load(&permit).unwrap(), [outside, child]);
    assert!(!calls.exists());
}

#[cfg(unix)]
#[test]
fn invalid_exclusion_settings_fail_both_native_formats() {
    let fixture = tempfile::tempdir().unwrap();
    let (mut settings, calls) = fixture_settings(fixture.path());
    let captured = Policy::derive(&environment(&[("_ZO_EXCLUDE_DIRS", "[invalid")]), || None);
    assert!(captured.exclude.is_err());
    settings.policy_mut().exclude = captured.exclude;
    let text_file = fixture.path().join("db.txt");
    fs::write(&text_file, format!("0 1 {}", fixture.path().display())).unwrap();
    let permit = WorkerPermit::for_test();
    assert!(
        settings
            .load(&permit)
            .unwrap_err()
            .contains("_ZO_EXCLUDE_DIRS")
    );
    fs::remove_file(&text_file).unwrap();
    fs::write(
        fixture.path().join("db.zo"),
        binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
    )
    .unwrap();
    assert!(
        settings
            .load(&permit)
            .unwrap_err()
            .contains("_ZO_EXCLUDE_DIRS")
    );
    assert!(!calls.exists());
    // Unsupported-format authority still belongs to the installed process,
    // even when native exclusion compilation rejected the captured setting.
    fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
    assert_eq!(settings.load(&permit).unwrap().len(), 2);
    assert_eq!(fs::read_to_string(calls).unwrap(), "call\n");
}

#[cfg(unix)]
#[test]
fn relative_text_directory_falls_back_in_startup_while_binary_reads_natively() {
    let fixture = tempfile::tempdir().unwrap();
    let (mut settings, _) = fixture_settings(fixture.path());
    settings.policy_mut().data_dir = Some("data".into());
    settings.startup_root = Some(fixture.path().to_owned());
    let data = fixture.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::write(
        data.join("db.txt"),
        format!("0 1 {}", fixture.path().display()),
    )
    .unwrap();
    let permit = WorkerPermit::for_test();
    // The stub logs to "$_ZO_DATA_DIR/calls", relative to its working directory.
    assert_eq!(settings.load(&permit).unwrap().len(), 2);
    assert_eq!(fs::read_to_string(data.join("calls")).unwrap(), "call\n");
    fs::remove_file(data.join("db.txt")).unwrap();
    fs::write(
        data.join("db.zo"),
        binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
    )
    .unwrap();
    assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
    assert_eq!(fs::read_to_string(data.join("calls")).unwrap(), "call\n");
}

#[test]
fn maximum_record_decode_and_sort_use_four_bulk_allocations() {
    let permit = WorkerPermit::for_test();
    let records: Vec<_> = (0..RECORD_LIMIT)
        .map(|index| ("/fixture", (index % 257) as f64, index as u64))
        .collect();
    let bytes = binary(&records);
    let ((decoded, ranked), allocations) = crate::alloc_count::count_allocations(|| {
        let decoded = decode(bytes, Format::Binary, &permit).unwrap();
        let ranked = decoded.rank(1_000_000, &permit).unwrap();
        (decoded, ranked)
    });
    // One path arena, one record array, one score array and one rank-ID
    // array. Sorting does no allocation, including at the record bound.
    assert_eq!(allocations, 4);
    assert_eq!(ranked.len(), RECORD_LIMIT);
    for pair in ranked.windows(2) {
        let left = decoded.records[pair[0] as usize];
        let right = decoded.records[pair[1] as usize];
        assert!(left.rank >= right.rank);
        if left.rank == right.rank {
            assert!(pair[0] > pair[1]);
        }
    }
}

#[test]
fn eligibility_keeps_ranked_limit_and_one_overflow_witness() {
    let fixture = tempfile::tempdir().unwrap();
    // Distinct raw aliases resolve to one real directory, avoiding thousands
    // of filesystem fixture entries while exercising the real metadata loop.
    let paths: Vec<_> = (0..CHOICE_LOOKAHEAD + 1)
        .map(|index| {
            let mut path = format!("{}/", fixture.path().display());
            for bit in 0..13 {
                path.push_str(if index & (1 << bit) == 0 { "./" } else { ".//" });
            }
            path
        })
        .collect();
    let records: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| (path.as_str(), index as f64 + 1.0, 0))
        .collect();
    let permit = WorkerPermit::for_test();
    let mut malformed = binary(&records);
    malformed.push(0);
    assert!(matches!(
        decode(malformed, Format::Binary, &permit),
        Err(Error::Retry(Reason::DecodeIncompatible))
    ));
    let decoded = decode(binary(&records), Format::Binary, &permit).unwrap();
    let ranked = decoded.rank(0, &permit).unwrap();
    let choices = decoded.eligible(&ranked, false, &permit).unwrap();
    assert_eq!(choices.len(), CHOICE_LOOKAHEAD);
    assert!(
        choices
            .iter()
            .zip(paths.iter().rev())
            .all(|(actual, expected)| actual.as_os_str() == std::ffi::OsStr::new(expected))
    );
    let exact = decoded
        .eligible(&ranked[..CHOICE_LIMIT], false, &permit)
        .unwrap();
    assert_eq!(exact.len(), CHOICE_LIMIT);
    use crate::tui::entry_view::EntrySnapshot;
    let exact_snapshot =
        super::super::Snapshot::from_paths(fixture.path(), exact, &permit).unwrap();
    assert_eq!(exact_snapshot.source_notice(), None);
    let limited = super::super::Snapshot::from_paths(fixture.path(), choices, &permit).unwrap();
    assert!(limited.source_notice().is_some());
    assert_eq!(
        limited
            .prepare(
                "",
                CHOICE_LIMIT + 10,
                None,
                Some(&crate::mode::Catalog::default()),
                &permit
            )
            .unwrap()
            .matched,
        CHOICE_LIMIT
    );
}

#[test]
fn eligibility_allocates_only_bulk_storage_and_final_choices() {
    let fixture = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (0..32)
        .map(|index| fixture.path().join(index.to_string()))
        .collect();
    for path in &paths {
        fs::create_dir(path).unwrap();
    }
    let records: Vec<_> = paths
        .iter()
        .map(|path| (path.to_str().unwrap(), 1.0, 0))
        .collect();
    let permit = WorkerPermit::for_test();
    let decoded = decode(binary(&records), Format::Binary, &permit).unwrap();
    let ranked = decoded.rank(0, &permit).unwrap();
    // Initialize trace TLS outside the measured worker preparation.
    let _ = decoded.eligible(&ranked, false, &permit).unwrap();
    let (eligible, allocations) = crate::alloc_count::count_allocations(|| {
        decoded.eligible(&ranked, false, &permit).unwrap()
    });
    assert_eq!(eligible.len(), paths.len());
    assert_eq!(allocations, paths.len() as u64 + 2);
}

#[cfg(unix)]
#[test]
fn relative_source_stays_at_startup_for_native_and_fallback() {
    let fixture = tempfile::tempdir().unwrap();
    let data = fixture.path().join("data");
    fs::create_dir(&data).unwrap();
    let (mut settings, calls) = fixture_settings(&data);
    settings.policy_mut().data_dir = Some("data".into());
    settings.startup_root = Some(fixture.path().to_owned());
    let root = fixture.path().join("browsed/subdirectory");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        data.join("db.zo"),
        binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
    )
    .unwrap();
    assert_eq!(
        settings.load(&WorkerPermit::for_test()).unwrap(),
        [fixture.path()]
    );
    assert!(!calls.exists());
    fs::write(data.join("db.zo"), 4u32.to_le_bytes()).unwrap();
    assert_eq!(settings.load(&WorkerPermit::for_test()).unwrap().len(), 2);
    assert_eq!(fs::read_to_string(calls).unwrap(), "call\n");
}

#[cfg(unix)]
#[test]
fn resource_and_access_failures_do_not_launch_fallback() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, calls) = fixture_settings(fixture.path());
    let database = fixture.path().join("db.zo");
    let permit = WorkerPermit::for_test();
    fs::create_dir(&database).unwrap();
    assert!(settings.load(&permit).unwrap_err().contains("regular file"));
    fs::remove_dir(&database).unwrap();
    let file = fs::File::create(&database).unwrap();
    file.set_len(DATABASE_BYTES as u64 + 1).unwrap();
    assert!(settings.load(&permit).unwrap_err().contains("byte limit"));
    assert!(!calls.exists());
}

#[cfg(unix)]
#[test]
fn dangling_database_links_are_absent() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, calls) = fixture_settings(fixture.path());
    let permit = WorkerPermit::for_test();
    let missing = fixture.path().join("missing");
    std::os::unix::fs::symlink(&missing, fixture.path().join("db.zo")).unwrap();
    assert_eq!(
        settings.load(&permit).unwrap_err(),
        "No zoxide history found"
    );
    // A dangling binary link beside a real text database is not ambiguous.
    fs::write(
        fixture.path().join("db.txt"),
        format!("0 1 {}", fixture.path().display()),
    )
    .unwrap();
    assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
    assert!(!calls.exists());
}

#[cfg(unix)]
#[test]
fn fallback_obeys_the_initiating_request_deadline() {
    let fixture = tempfile::tempdir().unwrap();
    let (settings, _) = fixture_settings(fixture.path());
    fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
    crate::test_fixtures::publish_executable(
        Path::new(&settings.executable),
        b"#!/bin/sh\nwhile :; do :; done\n",
    );
    let job = crate::worker::WorkerJob::spawn_with_deadline(
        "Zoxide deadline fixture",
        Duration::from_millis(100),
        move |permit| settings.load(permit),
    );
    assert!(job.wait_result().unwrap_err().contains("timed out"));
}

/// One sample per fresh test process. Supply an absolute db.zo or db.txt
/// in PERE_ZOXIDE_PROFILE_FILE. Optional PERE_ZOXIDE_PROFILE_NOW fixes the
/// frecency clock; PERE_ZOXIDE_PROFILE_OUTPUT names a new file for raw ordered
/// paths. Source settings come from the ordinary captured zoxide inputs.
/// Descriptor reads and settings capture are outside the measured phases.
#[test]
#[ignore = "diagnostic native database profile; requires an explicit external fixture"]
fn native_database_profile() {
    use crate::directory::profile_harness::sample;
    use std::io::Write;

    let path = PathBuf::from(
        std::env::var_os("PERE_ZOXIDE_PROFILE_FILE")
            .expect("PERE_ZOXIDE_PROFILE_FILE must name an absolute database file"),
    );
    assert!(
        path.is_absolute(),
        "PERE_ZOXIDE_PROFILE_FILE must be absolute"
    );
    let format = match path.file_name().and_then(std::ffi::OsStr::to_str) {
        Some("db.zo") => Format::Binary,
        Some("db.txt") => Format::Text,
        _ => panic!("PERE_ZOXIDE_PROFILE_FILE must end in db.zo or db.txt"),
    };
    let now = std::env::var("PERE_ZOXIDE_PROFILE_NOW")
        .map(|value| {
            value
                .parse::<u64>()
                .expect("PERE_ZOXIDE_PROFILE_NOW must be an unsigned Unix epoch")
        })
        .unwrap_or_else(|_| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        });
    let output = std::env::var_os("PERE_ZOXIDE_PROFILE_OUTPUT").map(PathBuf::from);
    let settings = Settings::capture();
    let permit = WorkerPermit::for_test();
    let bytes = read(&path, &permit).expect("profile database must be a bounded regular file");
    let byte_count = bytes.len();
    let patterns = settings
        .policy()
        .exclude
        .as_ref()
        .expect("valid exclusion settings")
        .as_slice();
    // Set up shared per-thread counters before the single actual sample.
    let _ = sample(|| ());
    let (decoded, decode_phase) = sample(|| decode(bytes, format, &permit));
    let decoded = decoded.expect("profile database must use a supported intact format");
    let (ranked, rank_phase) = sample(|| decoded.rank(now, &permit));
    let mut ranked = ranked.expect("profile ranking must complete");
    let exclude_phase = if patterns.is_empty() {
        None
    } else {
        let (result, phase) = sample(|| decoded.exclude(&mut ranked, patterns, &permit));
        result.expect("profile exclusion must complete");
        Some(phase)
    };
    let (paths, eligible_phase) =
        sample(|| decoded.eligible(&ranked, settings.resolve_symlinks(), &permit));
    let paths = paths.expect("profile eligibility must complete within choice bounds");
    if let Some(output) = output {
        assert!(
            output.is_absolute(),
            "PERE_ZOXIDE_PROFILE_OUTPUT must be absolute"
        );
        // Never overwrite an input database, including through an alias.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .expect("PERE_ZOXIDE_PROFILE_OUTPUT must name a new writable file");
        for path in &paths {
            file.write_all(path.to_str().expect("native UTF-8 destination").as_bytes())
                .unwrap();
            file.write_all(b"\n").unwrap();
        }
    }
    let record = serde_json::json!({
        "profile": "zoxide-native-database",
        "scope": "current-thread user-mode counters; settings and file read excluded; no subprocess or fallback",
        "file": path,
        "format": format.name(),
        "now": now,
        "bytes": byte_count,
        "records": decoded.records.len(),
        "excluded_records": decoded.records.len() - ranked.len(),
        "choices": paths.len(),
        "decoded_capacity_bytes": decoded.text.capacity() + decoded.records.capacity() * std::mem::size_of::<Record>(),
        "rank_ids_capacity_bytes": ranked.capacity() * std::mem::size_of::<u32>(),
        "decode": decode_phase,
        "rank": rank_phase,
        "exclude": exclude_phase,
        "eligible": eligible_phase,
    });
    println!("PERE_ZOXIDE_PROFILE_JSON={record}");
}
