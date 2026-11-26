use super::*;
use crate::mode::mode_for;
use crate::resource::ResourceData;
use crate::test_fixtures::{FixtureDir, REGION_CARD};
use crate::tui::message_log::{EntryKind, LinkEvent};
use crate::tui::navigation::{HeldWorker, hold_next_worker};
use std::sync::Arc;

#[test]
fn source_click_preserves_editor_intent_and_resets_pointer() {
    let fixture = FixtureDir::new(&[
        ("origin.rs", b"// source link\n"),
        ("target.org", b"* Target\n"),
    ]);
    let path = fixture.path().join("origin.rs");
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let view = SourceView::open(
        &FileLink {
            path,
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        80,
        24,
    )
    .unwrap();
    nav.install_initial_source(view);
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    for external in [false, true] {
        let activation = || LinkActivation {
            link: "file:target.org".into(),
            prepared_offset: Some(3),
            external,
            pointer: Some((
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 2,
                    row: 3,
                    modifiers: if external {
                        KeyModifiers::ALT
                    } else {
                        KeyModifiers::NONE
                    },
                },
                None,
            )),
        };
        let facts = link_facts(&nav, &document, activation());
        assert!(facts.activation.pointer.is_none());
        assert!(facts.activation.prepared_offset.is_none());
        assert_eq!(facts.activation.external, external);
        let plan = prepare(facts);
        assert!(plan.pointer.is_none());
        assert!(if external {
            matches!(plan.action, PreparedAction::Editor { .. })
        } else {
            matches!(
                plan.action,
                PreparedAction::ResolveFile { prepared: None, .. }
            )
        });

        // Keep the worker held until cancellation, so no editor is launched.
        let release = hold_next_worker(HeldWorker::LinkResolution);
        let mut messages = MessageLog::default();
        let job = activate_selected_link(
            &mut nav,
            &document,
            activation(),
            &mut messages,
            &mut Overlay::None,
            screen,
        )
        .expect("click starts the shared link transaction");
        let expected = if external {
            LinkEvent::Editor
        } else {
            LinkEvent::Follow
        };
        assert!(messages.entries().any(|entry| matches!(
            &entry.kind, EntryKind::Link { event, .. } if *event == expected
        )));
        drop(job);
        drop(release);
    }
}

#[test]
fn document_link_uses_the_displayed_prepared_snapshot() {
    let path = Path::new("displayed.org");
    let source = "* Origin\n[[*Destination]]\n* Destination\nDisplayed body\n";
    let displayed = OutlineDocument::from_source(mode_for(path), source, path);
    let stale = OutlineDocument::from_source(mode_for(path), "* Stale\n", path);
    let mut nav = Navigation::new(
        App::from_document(&displayed, path, 80, 24),
        None,
        false,
        path.to_owned(),
    );
    nav.switched_source = Some(stale);
    let job = activate_selected_link(
        &mut nav,
        &displayed,
        LinkActivation {
            link: "*Destination".into(),
            prepared_offset: source.find("*Destination"),
            external: false,
            pointer: None,
        },
        &mut MessageLog::default(),
        &mut Overlay::None,
        ScreenSize {
            width: 80,
            height: 24,
        },
    );
    assert!(job.is_none());
    assert_eq!(
        nav.app.source_point().unwrap().byte(),
        source.find("* Destination").unwrap()
    );
    assert!(nav.app.source.contains("Displayed body"));
}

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
    let document = OutlineDocument::from_source(mode_for(&path), raw, &path);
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
        let job = activate_selected_link(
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
        let facts = link_facts(&nav, &document, activation);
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
    let document = OutlineDocument::from_source(mode_for(&path), &raw, &path);
    let mut nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let facts = link_facts(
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
    let document = OutlineDocument::from_source(mode_for(&path), raw, &path);
    let nav = Navigation::new(
        App::from_document(&document, &path, 80, 24),
        None,
        false,
        path.clone(),
    );
    let facts = link_facts(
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
    let job = activate_selected_link(
        nav,
        document,
        LinkActivation {
            link: link.into(),
            prepared_offset: Some(raw.find(link).unwrap()),
            external: false,
            pointer: None,
        },
        &mut MessageLog::default(),
        &mut Overlay::default(),
        ScreenSize {
            width: 80,
            height: 24,
        },
    )
    .expect("file resolution job");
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
        ("real/source.rs", b"// file:sib.org\n"),
    ]);
    let real = fixture.path().join("real");
    let alias = fixture.path().join("alias");
    std::os::unix::fs::symlink(real.join("notes.org"), alias.join("notes.org")).unwrap();
    let canonical = real.join("notes.org");
    let document = OutlineDocument::from_source(mode_for(&canonical), raw, &canonical);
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
    // A source view uses its loaded buffer path even if Navigation's visit
    // spelling differs; documents above use the visit spelling instead.
    let source_path = real.join("source.rs");
    let source = SourceView::open(
        &FileLink {
            path: source_path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        80,
        24,
    )
    .unwrap();
    let mut nav = Navigation::new(
        App::from_document(&document, &canonical, 80, 24),
        None,
        false,
        canonical,
    );
    nav.install_initial_source(source);
    nav.current_path = alias.join("source.rs");
    assert_eq!(
        followed_path(&mut nav, &document, "// file:sib.org", "file:sib.org"),
        real.join("sib.org")
    );
    // A controller-backed source still uses its own buffer path for links.
    let mut resource = ResourceData::from_backend(
        b"// file:sib.org\n".to_vec(),
        None,
        "controller-version".into(),
    );
    Arc::get_mut(&mut resource).unwrap().origin = Some(Arc::new(OriginDescriptor {
        path: alias.join("source.rs"),
        cwd: alias.clone(),
        repository: None,
        link_repository: None,
    }));
    let link = FileLink {
        path: source_path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let source =
        SourceView::from_resource(&link, mode_for(&source_path), 80, 24, None, resource).unwrap();
    let mut nav = Navigation::new(
        App::from_document(&document, &source_path, 80, 24),
        None,
        false,
        source_path,
    );
    nav.install_initial_source(source);
    assert_eq!(
        followed_path(&mut nav, &document, "// file:sib.org", "file:sib.org"),
        real.join("sib.org")
    );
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
    let document =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &path).unwrap();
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
    let job = activate_selected_link(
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

#[test]
fn c1438_local_card_link_reuses_the_whole_view() {
    let path = Path::new("notes/C9001/index.org");
    let source = REGION_CARD.replace("First paragraph.", "First paragraph. [[*Scope]]");
    let document = OutlineDocument::from_source(mode_for(path), &source, path);
    assert!(document.body_range().start > 0);
    let mut nav = Navigation::new(
        App::from_document(&document, path, 100, 30),
        None,
        false,
        path.to_owned(),
    );
    let rows = nav.app.view.clone();
    let byte = document.body_range().start + source.find("*Scope").unwrap();
    let job = activate_selected_link(
        &mut nav,
        &document,
        LinkActivation {
            link: "*Scope".into(),
            prepared_offset: Some(byte),
            external: false,
            pointer: None,
        },
        &mut MessageLog::default(),
        &mut Overlay::None,
        ScreenSize {
            width: 100,
            height: 30,
        },
    );
    assert!(job.is_none(), "local follow stays in the prepared card");
    assert!(
        Arc::ptr_eq(&nav.app.view, &rows),
        "whole-card follow must not rebuild its rows"
    );
    assert!(nav.app.view.plain_row(nav.app.cursor).contains("Scope"));
}
