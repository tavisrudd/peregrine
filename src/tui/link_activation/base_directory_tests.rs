use super::*;

#[test]
fn authored_same_file_follow_uses_captured_text_after_disk_change() {
    let raw = "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: .\n:END:\n[[file:origin.org::*Destination]]\n* Destination\nCaptured body\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", raw.as_bytes())]);
    let path = fixture.path().join("origin.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let facts = document_facts(
        &nav,
        &document,
        LinkActivation {
            link: "file:origin.org::*Destination".into(),
            prepared_offset: Some(raw.find("file:").unwrap()),
            external: false,
            pointer: None,
        },
    );
    let PreparedAction::ResolveFile {
        target,
        physical_origin,
        descriptor,
        prepared,
    } = prepare(facts).action
    else {
        panic!("deferred typed file action")
    };
    std::fs::write(&path, "* Changed\nDifferent disk content\n").unwrap();
    let job = link_transaction::start(
        &nav,
        link_transaction::Request {
            physical_origin,
            target,
            descriptor,
            editor: false,
            other: false,
            prepared,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        if let Some(result) = job.poll() {
            let Opened::LinkResolved(completion) = result.unwrap() else {
                panic!("link completion")
            };
            break completion;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    let Some(navigation::LinkDestination::PreparedHere {
        prepared, other, ..
    }) = link_transaction::admit(&mut nav, &mut MessageLog::default(), *completion)
    else {
        panic!("captured same-file destination")
    };
    assert!(finish_prepared(
        &mut nav,
        *prepared,
        other,
        ScreenSize {
            width: 80,
            height: 24
        }
    )
    .is_none());
    assert!(nav.app.source.contains("Captured body"));
    assert!(!nav.app.source.contains("Different disk"));
    assert_eq!(
        nav.app.source_point().unwrap().byte(),
        raw.find("* Destination").unwrap()
    );
}

#[test]
fn base_directory_delimiter_path_uses_the_shared_follow_transaction() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "base::named/item.org",
        b"* Destination\n:PROPERTIES:\n:ID: chosen\n:END:\nExact body\n",
    )]);
    let path = fixture.path().join("origin.org");
    let raw = format!(
        "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: {}\n:END:\n[[file:item.org::id:chosen]]\n",
        fixture.path().join("base::named").display()
    );
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), &raw, &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let facts = document_facts(
        &nav,
        &document,
        LinkActivation {
            link: "file:item.org::id:chosen".into(),
            prepared_offset: Some(raw.find("file:").unwrap()),
            external: false,
            pointer: None,
        },
    );
    let PreparedAction::ResolveFile {
        target,
        physical_origin,
        descriptor,
        prepared,
    } = prepare(facts).action
    else {
        panic!("file action")
    };
    let job = link_transaction::start(
        &nav,
        link_transaction::Request {
            physical_origin,
            target,
            descriptor,
            editor: false,
            other: false,
            prepared,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        if let Some(result) = job.poll() {
            let Opened::LinkResolved(completion) = result.unwrap() else {
                panic!("link completion")
            };
            break completion;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    let Some(navigation::LinkDestination::File { link, .. }) =
        link_transaction::admit(&mut nav, &mut MessageLog::default(), *completion)
    else {
        panic!("file destination")
    };
    assert_eq!(link.path, fixture.path().join("base::named/item.org"));
    assert_eq!(link.search.as_deref(), Some("id:chosen"));
}

#[test]
fn base_directory_follow_preserves_origin_and_changes_same_file_target() {
    let path = PathBuf::from("/project/index.org");
    let raw = "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: other\n:END:\n[[file:index.org::*Destination]]\n* Destination\n";
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
    let nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let facts = document_facts(
        &nav,
        &document,
        LinkActivation {
            link: "file:index.org::*Destination".into(),
            prepared_offset: Some(raw.find("file:index.org").unwrap()),
            external: false,
            pointer: None,
        },
    );
    assert_eq!(facts.editor_origin, path);
    assert_eq!(facts.physical_origin, path);
    assert!(matches!(facts.local, Some(Ok(None))));
    let plan = prepare(facts);
    let PreparedAction::ResolveFile { target, .. } = plan.action else {
        panic!("file action")
    };
    assert_eq!(
        target.wire_text(&WorkerPermit::for_test()).unwrap(),
        "file:/project/other/index.org::*Destination"
    );
}

#[cfg(unix)]
#[test]
fn physical_alias_activation_resolves_off_ui_and_retains_snapshot() {
    let raw = "* Origin\n[[file:alias.org::*Destination][alias]]\n* Destination\nCaptured body\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", raw.as_bytes())]);
    let path = fixture.path().join("origin.org");
    std::os::unix::fs::symlink(&path, fixture.path().join("alias.org")).unwrap();
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let before = crate::target_selection::tests::canonicalizations();
    let job = activate_document_link(
        &mut nav,
        &document,
        LinkActivation {
            link: "file:alias.org::*Destination".into(),
            prepared_offset: Some(raw.find("file:").unwrap()),
            external: false,
            pointer: None,
        },
        &mut MessageLog::default(),
        &mut Overlay::default(),
        ScreenSize {
            width: 80,
            height: 24,
        },
    );
    assert_eq!(
        crate::target_selection::tests::canonicalizations(),
        before,
        "activation must not canonicalize on the UI thread"
    );
    let job = job.expect("alias resolution must run on the worker");
    std::fs::write(&path, "* Changed\nDifferent disk content\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        if let Some(result) = job.poll() {
            let Opened::LinkResolved(completion) = result.unwrap() else {
                panic!("link completion")
            };
            break completion;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    let Some(navigation::LinkDestination::PreparedHere {
        prepared, other, ..
    }) = link_transaction::admit(&mut nav, &mut MessageLog::default(), *completion)
    else {
        panic!("captured same-file destination")
    };
    assert!(finish_prepared(
        &mut nav,
        *prepared,
        other,
        ScreenSize {
            width: 80,
            height: 24
        }
    )
    .is_none());
    assert!(nav.app.source.contains("Captured body"));
    assert_eq!(
        nav.app.source_point().unwrap().byte(),
        raw.find("* Destination").unwrap()
    );
}
