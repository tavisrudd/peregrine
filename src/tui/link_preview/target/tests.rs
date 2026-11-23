use super::request;
use crate::document::{
    OutlineDocument,
    origins::{Mapping, Origins, Run},
    prepared_text::Projection,
};
use crate::position::Snapshot;
use crate::resource::ResourceData;
use crate::tui::{
    buffer::{PickerRows, SelectedLink},
    navigation::{Buffer, BufferKey},
    preview::{Request, Target},
};
use crate::worker::WorkerJob;
use std::{borrow::Cow, path::Path, sync::Arc};

fn load(target: Target) -> Result<(Buffer, BufferKey), String> {
    load_in(
        target,
        Arc::new(crate::tui::keymap::registry::Registry::default()),
    )
}

fn load_in(
    target: Target,
    registry: Arc<crate::tui::keymap::registry::Registry>,
) -> Result<(Buffer, BufferKey), String> {
    WorkerJob::spawn("link-preview-test", move |permit| {
        let request = Request {
            registry,
            target,
            width: 80,
            height: 12,
            picker: PickerRows {
                rows: 0,
                contents_only: true,
                current_line: false,
            },
        };
        let preparation = request.target.preparation.as_ref().unwrap();
        let buffer = preparation.prepare(permit, &request)?;
        let key = preparation.loaded_key(&request, &buffer);
        Ok((buffer, key))
    })
    .wait_result()
}

fn target(document: OutlineDocument, path: &Path, link: &str) -> Target {
    let offset = document.find(link).unwrap();
    request(
        document,
        SelectedLink {
            anchor: false,
            target: link.into(),
            prepared_offset: Some(offset),
        },
        (path.to_owned(), None),
        1,
    )
}

#[test]
fn base_directory_delimiter_path_previews_the_exact_file_and_selector() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "base::named/item.org",
        b"* Before\nOther body\n* Destination\n:PROPERTIES:\n:ID: chosen\n:END:\nExact body\n",
    )]);
    let path = fixture.path().join("origin.org");
    let raw = format!(
        "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: {}\n:END:\n[[file:item.org::id:chosen]]\n",
        fixture.path().join("base::named").display()
    );
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), &raw, &path);
    let (buffer, key) = load(target(document, &path, "file:item.org::id:chosen")).unwrap();
    assert_eq!(key.0, fixture.path().join("base::named/item.org"));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview")
    };
    assert_eq!(
        preview.app.source_point().unwrap().byte(),
        preview.app.source.find("* Destination").unwrap()
    );
    assert!(preview.app.source.contains("Exact body"));
}

#[test]
fn provider_delimiter_path_fails_before_issuing_a_corrupt_wire_request() {
    use std::io::Read;
    let source = "* Generated\n:PROPERTIES:\n:BASE-DIRECTORY: /base::named\n:END:\n[[file:item.org::id:chosen]]\n";
    let path = crate::frontend::virtual_path("vfs://cards/list.org").unwrap();
    let document = OutlineDocument::from_projection(
        crate::mode::mode_for(std::path::Path::new("list.org")),
        Projection::plain(Cow::Borrowed(source)),
    )
    .unwrap();
    let (connection, mut controller) = crate::frontend::test_connection(None);
    let client = connection.client.clone();
    let worker = WorkerJob::spawn("Unrepresentable provider target", move |permit| {
        let target = super::request_with_client(
            document,
            SelectedLink {
                anchor: false,
                target: "file:item.org::id:chosen".into(),
                prepared_offset: Some(source.find("file:").unwrap()),
            },
            (path, None),
            1,
            Some(client),
        );
        let request = Request {
            registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
            target,
            width: 80,
            height: 12,
            picker: PickerRows {
                rows: 0,
                contents_only: true,
                current_line: false,
            },
        };
        request
            .target
            .preparation
            .as_ref()
            .unwrap()
            .prepare(permit, &request)
            .map(|_| ())
    });
    assert!(
        worker
            .wait_result()
            .unwrap_err()
            .contains("cannot represent")
    );
    controller.set_nonblocking(true).unwrap();
    let mut byte = [0];
    assert_eq!(
        controller.read(&mut byte).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn base_directory_generated_preview_needs_no_physical_source() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "target.org",
        b"* Destination\nGenerated target body\n",
    )]);
    let source = format!(
        "* Generated\n:PROPERTIES:\n:BASE-DIRECTORY: {}\n:END:\n[[file:target.org]]\n",
        fixture.path().display()
    );
    let document = OutlineDocument::from_projection(
        crate::mode::mode_for(Path::new("packet.org")),
        Projection::plain(Cow::Borrowed(&source)),
    )
    .unwrap();
    assert!(
        document
            .origins()
            .resolve(source.find("file:target.org").unwrap())
            .is_none()
    );
    let (buffer, key) = load(target(
        document,
        Path::new("/stdin/packet.org"),
        "file:target.org",
    ))
    .unwrap();
    assert_eq!(key, (fixture.path().join("target.org"), None));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview");
    };
    assert!(preview.app.source.contains("Generated target body"));
}

#[test]
fn base_directory_preview_uses_override_before_same_file_detection() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("index.org", b"* Destination\nWrong body\n"),
        ("other/index.org", b"* Destination\nCorrect body\n"),
    ]);
    let path = fixture.path().join("index.org");
    let raw = "* Origin\n:PROPERTIES:\n:BASE-DIRECTORY: other\n:END:\n[[file:index.org::*Destination]]\n* Destination\nWrong captured body\n";
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
    let (buffer, key) = load(target(document, &path, "file:index.org::*Destination")).unwrap();
    assert_eq!(key, (fixture.path().join("other/index.org"), None));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview");
    };
    assert!(preview.app.source.contains("Correct body"));
    assert!(!preview.app.source.contains("Wrong"));
}

#[test]
fn local_landing_uses_captured_historical_snapshot_after_disk_changes() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", b"* Changed\n")]);
    let path = fixture.path().join("origin.org");
    let raw = "* Origin\n[[*Destination]]\n* Destination\nCaptured body\n";
    let resource = ResourceData::from_file(
        raw.as_bytes().to_vec(),
        Some("captured-revision".into()),
        &path,
    );
    let document =
        OutlineDocument::from_resource(crate::mode::mode_for(&path), resource, &path).unwrap();
    let revision = document.revision();
    let selected = target(document.clone(), &path, "*Destination");
    let (buffer, key) = load(selected).unwrap();
    let Buffer::Document(preview) = buffer else {
        panic!("document preview")
    };
    assert_eq!(key, (path, Some("captured-revision".into())));
    assert!(preview.app.source.contains("Captured body"));
    assert!(preview.app.source.contains("Destination"));
    assert_eq!(
        preview.app.source_point().unwrap().byte(),
        raw.find("* Destination").unwrap()
    );
    assert_eq!(document.revision(), revision);
    assert!(document.contains("Captured body"));
}

#[test]
fn local_snapshot_retains_explicit_org_interpretation_on_source_path() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.rs", b"")]);
    let path = fixture.path().join("origin.rs");
    let raw = "* Origin\n[[*Destination]]\n* Destination\nOrg body\n";
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, &path);
    let (buffer, key) = load(target(document, &path, "*Destination")).unwrap();
    assert_eq!(key, (path, None));
    let Buffer::Document(preview) = buffer else {
        panic!("explicit document interpretation")
    };
    assert_eq!(
        preview.app.buffer.prepared_document().mode().name,
        crate::document::mode::ORG_MODE.name
    );
    assert_eq!(
        preview.app.source_point().unwrap().byte(),
        raw.find("* Destination").unwrap()
    );
}

#[test]
fn included_member_relative_file_uses_member_origin_and_actual_provider_key() {
    let (keymap, _, mode) = crate::tui::keymap::registry::registered_mode_keymap();
    for local in [false, true] {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("host.org", b"* Host\n"),
            (
                "members/member.derived",
                if local {
                    b"[[*Destination]]\n* Destination\nMember target\n"
                } else {
                    b"[[file:target.org::*Destination]]\n"
                },
            ),
            (
                "members/target.org",
                b"* Other\nOther body\n* Destination\nMember target\n",
            ),
        ]);
        let host = fixture.path().join("host.org");
        let member = fixture.path().join("members/member.derived");
        let raw = std::fs::read_to_string(&member).unwrap();
        let snapshot = Arc::new(Snapshot {
            path: member.clone(),
            resource: ResourceData::from_file(raw.as_bytes().to_vec(), None, &member),
        });
        let origins = Origins::new(
            &raw,
            vec![Run {
                prepared: 0..raw.len(),
                source: snapshot,
                mapping: Mapping::Copied { start: 0 },
            }],
        )
        .unwrap();
        let document = OutlineDocument::from_projection(
            crate::mode::mode_for(&host),
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: Cow::Owned(raw),
                literals: Default::default(),
                source_spans: Vec::new(),
                origins: Some(origins),
            },
        )
        .unwrap();
        let link = if local {
            "*Destination"
        } else {
            "file:target.org::*Destination"
        };
        let (buffer, key) =
            load_in(target(document, &host, link), keymap.registry().clone()).unwrap();
        assert_eq!(
            key,
            (
                if local {
                    member
                } else {
                    fixture.path().join("members/target.org")
                },
                None
            )
        );
        let Buffer::Document(preview) = buffer else {
            panic!("document preview")
        };
        assert!(preview.app.source.contains("Member target"));
        if local {
            assert!(std::ptr::eq(preview.app.buffer.major_mode(), mode));
        }
        assert_eq!(
            preview.app.source_point().unwrap().byte(),
            preview.app.source.find("* Destination").unwrap()
        );
    }
}

#[test]
fn external_id_uses_existing_lookup_without_switching_origin() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        (".git/config", b"[core]\n"),
        ("origin.org", b"* Origin\n[[id:org:preview-target]]\n"),
        (
            "target.org",
            b"* Destination\n:PROPERTIES:\n:ID: org:preview-target\n:END:\nTarget body\n",
        ),
    ]);
    let path = fixture.path().join("origin.org");
    let document = OutlineDocument::from_source(
        crate::mode::mode_for(&path),
        &std::fs::read_to_string(&path).unwrap(),
        &path,
    );
    let (buffer, key) = load(target(document.clone(), &path, "id:org:preview-target")).unwrap();
    assert_eq!(key, (fixture.path().join("target.org"), None));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview")
    };
    assert!(preview.app.source.contains("Target body"));
    assert!(document.contains("Origin"));
}

#[test]
fn base_directory_provider_preview_receives_absolute_target_with_revision_and_selector() {
    use std::io::{BufRead, Write};
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "target.org",
        b"* Before\nOther body\n* Destination\n:PROPERTIES:\n:ID: provider-destination\n:END:\nResolved body\n",
    )]);
    let path = crate::frontend::virtual_path("vfs://cards/list.org").unwrap();
    let source = "* Generated list\n:PROPERTIES:\n:BASE-DIRECTORY: /authored\n:END:\n[[file-rev:AbCd1234:target.org::id:provider-destination][Migration plan]]\n";
    let document = OutlineDocument::from_projection(
        crate::mode::mode_for(Path::new("list.org")),
        Projection::plain(Cow::Borrowed(source)),
    )
    .unwrap();
    assert!(
        document
            .origins()
            .resolve(source.find("file-rev:").unwrap())
            .is_none()
    );
    let (connection, mut controller) = crate::frontend::test_connection(None);
    let client = connection.client.clone();
    let worker = WorkerJob::spawn("Generated preview resolve", move |permit| {
        let target = super::request_with_client(
            document,
            SelectedLink {
                anchor: false,
                target: "file-rev:AbCd1234:target.org::id:provider-destination".to_owned(),
                prepared_offset: Some(source.find("file-rev:").unwrap()),
            },
            (path, None),
            1,
            Some(client),
        );
        let request = Request {
            registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
            target,
            width: 80,
            height: 12,
            picker: PickerRows {
                rows: 0,
                contents_only: true,
                current_line: false,
            },
        };
        let preparation = request.target.preparation.as_ref().unwrap();
        let buffer = preparation.prepare(permit, &request)?;
        Ok((preparation.loaded_key(&request, &buffer), buffer))
    });
    let mut reader = std::io::BufReader::new(controller.try_clone().unwrap());
    let mut record = String::new();
    reader.read_line(&mut record).unwrap();
    let operation: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(operation["method"], "fs.resolve");
    assert_eq!(operation["params"]["uri"], "vfs://cards/list.org");
    assert_eq!(
        operation["params"]["target"],
        "file-rev:AbCd1234:/authored/target.org::id:provider-destination"
    );
    let destination = fixture.path().join("target.org");
    writeln!(
        controller,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": operation["id"],
            "result": {"uri": format!("file:{}", destination.display()),
                "target": {"id": "provider-destination"}}
        })
    )
    .unwrap();
    let (key, buffer) = worker.wait_result().unwrap();
    assert_eq!(key, (destination, None));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview");
    };
    assert_eq!(
        preview.app.source_point().unwrap().byte(),
        preview.app.source.find("* Destination").unwrap()
    );
    assert!(preview.app.source.contains("Resolved body"));
}

#[test]
fn generated_id_uses_provider_resolution_and_lands_on_resolved_selector() {
    use std::io::{BufRead, Write};
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "target.org",
        b"* Before\nOther body\n* Destination\n:PROPERTIES:\n:ID: provider-destination\n:END:\nResolved body\n",
    )]);
    let path = crate::frontend::virtual_path("vfs://cards/list.org").unwrap();
    let source = "* Generated list\n[[id:provider-destination][Migration plan]]\n";
    let document = OutlineDocument::from_projection(
        crate::mode::mode_for(Path::new("list.org")),
        Projection::plain(Cow::Borrowed(source)),
    )
    .unwrap();
    assert!(
        document
            .origins()
            .resolve(source.find("id:").unwrap())
            .is_none()
    );
    let (connection, mut controller) = crate::frontend::test_connection(None);
    let client = connection.client.clone();
    let worker = WorkerJob::spawn("Generated preview resolve", move |permit| {
        let target = super::request_with_client(
            document,
            SelectedLink {
                anchor: false,
                target: "id:provider-destination".to_owned(),
                prepared_offset: Some(source.find("id:").unwrap()),
            },
            (path, None),
            1,
            Some(client),
        );
        let request = Request {
            registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
            target,
            width: 80,
            height: 12,
            picker: PickerRows {
                rows: 0,
                contents_only: true,
                current_line: false,
            },
        };
        let preparation = request.target.preparation.as_ref().unwrap();
        let buffer = preparation.prepare(permit, &request)?;
        Ok((preparation.loaded_key(&request, &buffer), buffer))
    });
    let mut reader = std::io::BufReader::new(controller.try_clone().unwrap());
    let mut record = String::new();
    reader.read_line(&mut record).unwrap();
    let operation: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(operation["method"], "fs.resolve");
    assert_eq!(operation["params"]["uri"], "vfs://cards/list.org");
    assert_eq!(operation["params"]["target"], "id:provider-destination");
    let destination = fixture.path().join("target.org");
    writeln!(
        controller,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": operation["id"],
            "result": {"uri": format!("file:{}", destination.display()),
                "target": {"id": "provider-destination"}}
        })
    )
    .unwrap();
    let (key, buffer) = worker.wait_result().unwrap();
    assert_eq!(key, (destination, None));
    let Buffer::Document(preview) = buffer else {
        panic!("document preview");
    };
    assert_eq!(
        preview.app.source_point().unwrap().byte(),
        preview.app.source.find("* Destination").unwrap()
    );
    assert!(preview.app.source.contains("Resolved body"));
}

#[test]
fn external_and_unmapped_relative_targets_fail_without_rows() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", b"* Origin\n")]);
    let path = fixture.path().join("origin.org");
    let link = "https://example.com";
    let document = OutlineDocument::from_source(
        crate::mode::mode_for(&path),
        &format!("[[{link}]]\n"),
        &path,
    );
    assert!(
        load(target(document, &path, link))
            .err()
            .unwrap()
            .contains("External")
    );
    let document = OutlineDocument::from_projection(
        crate::mode::mode_for(&path),
        Projection::plain(Cow::Owned("[[file:relative.org]]\n".into())),
    )
    .unwrap();
    assert!(
        load(target(document, &path, "file:relative.org"))
            .err()
            .unwrap()
            .contains("no source file position")
    );
}

/// Preview resolves the displayed file's own links from the spelling the
/// previewing window visits, as following them does (window plan,
/// =decision-resource-alias-identity=).
#[cfg(unix)]
#[test]
fn preview_resolves_relative_links_from_the_visited_spelling() {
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
    for (visit, directory, sibling, item) in [
        (canonical.clone(), &real, "Real sibling", "Real item"),
        (
            alias.join("notes.org"),
            &alias,
            "Alias sibling",
            "Alias item",
        ),
    ] {
        for (link, path, body) in [
            ("file:sib.org", directory.join("sib.org"), sibling),
            ("file:item.org", directory.join("sub/item.org"), item),
        ] {
            let (buffer, key) = load(target(document.clone(), &visit, link)).unwrap();
            assert_eq!(key.0, path);
            let Buffer::Document(preview) = buffer else {
                panic!("document preview")
            };
            assert!(preview.app.source.contains(body));
        }
    }
}
