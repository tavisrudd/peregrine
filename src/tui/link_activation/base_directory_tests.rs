use super::*;

#[test]
fn authored_same_file_follow_uses_captured_text_after_disk_change() {
    same_file_snapshot_follow(false);
}

#[cfg(unix)]
#[test]
fn physical_alias_activation_resolves_off_ui_and_retains_snapshot() {
    same_file_snapshot_follow(true);
}

fn same_file_snapshot_follow(alias: bool) {
    let (raw, link) = if alias {
        (
            "* Origin\n[[file:alias.org::*Destination][alias]]\n* Destination\nCaptured body\n",
            "file:alias.org::*Destination",
        )
    } else {
        (
            "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: .\n:END:\n[[file:origin.org::*Destination]]\n* Destination\nCaptured body\n",
            "file:origin.org::*Destination",
        )
    };
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", raw.as_bytes())]);
    let path = fixture.path().join("origin.org");
    #[cfg(unix)]
    if alias {
        std::os::unix::fs::symlink(&path, fixture.path().join("alias.org")).unwrap();
    }
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let activation = LinkActivation {
        link: link.into(),
        prepared_offset: Some(raw.find("file:").unwrap()),
        external: false,
        pointer: None,
    };
    let job = if alias {
        let before = crate::target_selection::tests::canonicalizations();
        let job = activate_document_link(
            &mut nav,
            &document,
            activation,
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
        job
    } else {
        let facts = document_facts(&nav, &document, activation);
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
        link_transaction::start(
            &nav,
            link_transaction::Request {
                physical_origin,
                target,
                descriptor,
                editor: false,
                other: false,
                prepared,
            },
        )
    };
    let Opened::LinkResolved(completion) =
        crate::test_fixtures::poll_until(|| job.poll(), "link completion").unwrap()
    else {
        panic!("link completion")
    };
    let Some(navigation::LinkDestination::PreparedHere {
        prepared, other, ..
    }) = link_transaction::admit(&mut nav, &mut MessageLog::default(), *completion)
    else {
        panic!("captured same-file destination")
    };
    assert!(
        finish_prepared(
            &mut nav,
            *prepared,
            other,
            ScreenSize {
                width: 80,
                height: 24
            }
        )
        .is_none()
    );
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
    let Opened::LinkResolved(completion) =
        crate::test_fixtures::poll_until(|| job.poll(), "link completion").unwrap()
    else {
        panic!("link completion")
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

/// The file a followed link reaches from the document on screen.
pub(in crate::tui) fn followed_path(
    nav: &mut Navigation,
    document: &OutlineDocument,
    raw: &str,
    link: &str,
) -> PathBuf {
    let facts = document_facts(
        nav,
        document,
        LinkActivation {
            link: link.into(),
            prepared_offset: Some(raw.find(link).unwrap()),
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
        nav,
        link_transaction::Request {
            physical_origin,
            target,
            descriptor,
            editor: false,
            other: false,
            prepared,
        },
    );
    let Opened::LinkResolved(completion) =
        crate::test_fixtures::poll_until(|| job.poll(), "link completion").unwrap()
    else {
        panic!("link completion")
    };
    let Some(navigation::LinkDestination::File { link, .. }) =
        link_transaction::admit(nav, &mut MessageLog::default(), *completion)
    else {
        panic!("file destination")
    };
    link.path
}

/// One file prepared from its canonical spelling and shown through a
/// symlinked one resolves relative links, and a relative `BASE-DIRECTORY`,
/// from the spelling the window visits (window plan,
/// =decision-resource-alias-identity=).
#[cfg(unix)]
#[test]
fn relative_links_resolve_from_the_visited_spelling() {
    let raw = "* Notes\n[[file:sib.org][sibling]]\n* Based\n:PROPERTIES:\n:BASE-DIRECTORY: sub\n:END:\n[[file:item.org][item]]\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("real/notes.org", raw.as_bytes()),
        ("real/sib.org", b"* Real sibling\n"),
        ("real/sub/item.org", b"* Real item\n"),
        ("alias/sib.org", b"* Alias sibling\n"),
        ("alias/sub/item.org", b"* Alias item\n"),
    ]);
    let real = fixture.path().join("real");
    let alias = fixture.path().join("alias");
    std::os::unix::fs::symlink(real.join("notes.org"), alias.join("notes.org")).unwrap();
    let canonical = real.join("notes.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(&canonical), raw, &canonical);
    for (visit, directory) in [
        (canonical.clone(), &real),
        (alias.join("notes.org"), &alias),
    ] {
        let mut nav = Navigation::new(
            App::from_document(&document, &canonical, 80, 24),
            None,
            false,
            visit,
        );
        assert_eq!(
            followed_path(&mut nav, &document, raw, "file:sib.org"),
            directory.join("sib.org")
        );
        assert_eq!(
            followed_path(&mut nav, &document, raw, "file:item.org"),
            directory.join("sub/item.org")
        );
    }
}

/// A same-file selector inside an included member resolves its alias on the
/// link worker, never on the UI thread, and lands in the member's text.
#[cfg(unix)]
#[test]
fn included_member_alias_follow_resolves_off_ui() {
    let host = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Members\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS $CARD_ID)\" :format include :columns \"@title,CARD_ID\" :sort \"@title\"\nold rows\n#+END:\n";
    let member = "#+title: Member\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:GROUPS: C14\n:END:\n* Content\n[[file:alias.org::*Content][alias]]\nMember body\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("host.org", host.as_bytes()),
        ("member.org", member.as_bytes()),
    ]);
    let root = std::fs::canonicalize(fixture.path()).unwrap();
    std::os::unix::fs::symlink(root.join("member.org"), root.join("alias.org")).unwrap();
    let path = root.join("host.org");
    let resource = crate::resource::ResourceData::from_file(host.as_bytes().to_vec(), None, &path);
    let document = OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
    let offset = document
        .find("alias")
        .unwrap_or_else(|| panic!("included link in {:?}", &*document));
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
            link: "file:alias.org::*Content".into(),
            prepared_offset: Some(offset),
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
        "included-member activation must not canonicalize on the UI thread"
    );
    let job = job.expect("alias resolution runs on the worker");
    let Opened::LinkResolved(completion) =
        crate::test_fixtures::poll_until(|| job.poll(), "link completion").unwrap()
    else {
        panic!("link completion")
    };
    let Some(navigation::LinkDestination::PreparedHere { prepared, .. }) =
        link_transaction::admit(&mut nav, &mut MessageLog::default(), *completion)
    else {
        panic!("prepared destination")
    };
    // The continuation the terminal runs: the member's text is shown in the
    // host, so point lands there and no member view opens (window plan,
    // =decision-included-link-landing=).
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    assert!(finish_prepared(&mut nav, *prepared, false, screen).is_none());
    assert_eq!(nav.key().0, path, "the host stays the visited document");
    let rows = nav.app.plain_rows();
    assert!(
        rows[nav.app.cursor].contains("Content"),
        "point is on the member's heading in the host: {rows:?}"
    );
    assert_eq!(rows.iter().filter(|row| row.contains("Content")).count(), 1);
}
