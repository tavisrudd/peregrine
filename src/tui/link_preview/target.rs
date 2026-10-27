//! Immutable link facts resolved on the shared preview worker.

use crate::document::{origins::Snapshot, OutlineDocument};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{
    buffer::SelectedLink,
    navigation::{self, Buffer, BufferKey, LinkDestination},
    preview::{Landing, PreparationIdentity, Request, Target, TargetPreparation},
    FileLink, InternalLink,
};
use crate::worker::WorkerPermit;
use std::sync::Arc;

/// The owner caches this target and advances `generation` whenever its
/// document/resource identity, prepared link offset or target changes.
#[cfg(test)]
pub(super) fn request(
    document: OutlineDocument,
    link: SelectedLink,
    fallback: BufferKey,
    generation: u64,
) -> Target {
    request_with_client(
        document,
        link,
        fallback,
        generation,
        crate::frontend::active(),
    )
}

#[cfg(test)]
fn request_with_client(
    document: OutlineDocument,
    link: SelectedLink,
    fallback: BufferKey,
    generation: u64,
    client: Option<Arc<crate::frontend::Client>>,
) -> Target {
    let resolved = document.link_target(link.prepared_offset, &link.target);
    request_resolved_with_client(document, link, fallback, generation, resolved, client)
}

pub(super) fn request_resolved(
    document: OutlineDocument,
    link: SelectedLink,
    fallback: BufferKey,
    generation: u64,
    resolved: Result<crate::file_link::LinkTarget, String>,
) -> Target {
    request_resolved_with_client(
        document,
        link,
        fallback,
        generation,
        resolved,
        crate::frontend::active(),
    )
}

fn request_resolved_with_client(
    document: OutlineDocument,
    link: SelectedLink,
    fallback: BufferKey,
    generation: u64,
    resolved: Result<crate::file_link::LinkTarget, String>,
    client: Option<Arc<crate::frontend::Client>>,
) -> Target {
    let source = link
        .prepared_offset
        .and_then(|offset| document.origins().resolve(offset))
        .map(|origin| origin.source);
    let (target, target_error) = match resolved {
        Ok(target) => (target, None),
        Err(error) => (
            crate::file_link::LinkTarget::new(&link.target, None),
            Some(error),
        ),
    };
    let preparation = LinkPreparation {
        document: Some(document),
        source,
        link: target,
        target_error,
        fallback: fallback.clone(),
        identity: PreparationIdentity {
            producer: crate::command_name::Name::core("org-link-preview"),
            revision: generation,
            options: link.prepared_offset.map_or(0, |offset| offset as u64),
        },
        client,
    };
    Target {
        key: fallback,
        landing: Landing::Start,
        text: None,
        preparation: Some(Arc::new(preparation)),
        search: None,
    }
}

pub(in crate::tui) struct LinkPreparation {
    document: Option<OutlineDocument>,
    source: Option<Arc<Snapshot>>,
    link: crate::file_link::LinkTarget,
    target_error: Option<String>,
    fallback: BufferKey,
    identity: PreparationIdentity,
    client: Option<Arc<crate::frontend::Client>>,
}

impl TargetPreparation for LinkPreparation {
    fn identity(&self) -> PreparationIdentity {
        self.identity
    }

    fn loaded_key(&self, _request: &Request, buffer: &Buffer) -> BufferKey {
        loaded_key(buffer)
    }

    fn prepare(&self, permit: &WorkerPermit, request: &Request) -> Result<Buffer, String> {
        let destination = self.resolve(permit)?;
        if destination.directory {
            let mode = crate::mode::launcher_mode();
            let source = mode.entries().ok_or("Directory preview is unavailable")?;
            return crate::tui::entry_view::prepare_entry_preview(
                source,
                mode,
                &destination.link.path,
                crate::tui::entry_view::EntryPolicy::default(),
                request,
                permit,
            );
        }
        navigation::load_link_preview(
            permit,
            request,
            destination.link,
            destination.snapshot,
            destination.initial,
        )
    }
}

/// The same destination facts feed full previews and bounded hover metadata.
pub(in crate::tui) struct Destination {
    pub link: FileLink,
    directory: bool,
    snapshot: Option<(
        Arc<crate::resource::ResourceData>,
        &'static crate::mode::MajorMode,
    )>,
    initial: Option<InitialTarget>,
}

impl LinkPreparation {
    pub(in crate::tui) fn for_hover(
        document: Option<OutlineDocument>,
        source: Option<Arc<Snapshot>>,
        resolved: Result<crate::file_link::LinkTarget, String>,
        fallback: BufferKey,
    ) -> Self {
        let (link, target_error) = match resolved {
            Ok(link) => (link, None),
            Err(error) => (crate::file_link::LinkTarget::new("", None), Some(error)),
        };
        Self {
            document,
            source,
            link,
            target_error,
            fallback,
            identity: PreparationIdentity {
                producer: crate::command_name::Name::core("link-hover-title"),
                revision: 0,
                options: 0,
            },
            client: crate::frontend::active(),
        }
    }

    pub(in crate::tui) fn resolve(&self, permit: &WorkerPermit) -> Result<Destination, String> {
        permit.check()?;
        if let Some(error) = &self.target_error {
            return Err(error.clone());
        }
        if let Some(uri) = crate::frontend::link_resolution_uri(
            self.client.as_deref(),
            self.link.text(),
            self.source.as_ref().map(|source| source.resource.as_ref()),
            &self.fallback.0,
        ) {
            let client = self.client.as_deref().ok_or("controller disconnected")?;
            let wire_target = self.link.wire_text(permit)?;
            let link = navigation::resolve_resource_link(
                permit,
                client,
                &uri,
                &wire_target,
                None,
                None,
                None,
            )?;
            return Ok(Destination {
                directory: link.path.is_dir(),
                link,
                snapshot: None,
                initial: None,
            });
        }
        if crate::tui::is_web_link(self.link.text()) {
            return Err("External links have no passive preview".to_owned());
        }
        if self.source.is_none()
            && crate::tui::link_needs_source_base(self.link.text())
            && !self.link.has_base()
        {
            return Err("This link has no source file position".to_owned());
        }
        let path = self
            .source
            .as_ref()
            .map_or(&self.fallback.0, |source| &source.path);
        let source = self.source.as_ref().map_or_else(
            || {
                self.document
                    .as_deref()
                    .ok_or_else(|| "This link has no source file position".to_owned())
            },
            |source| source.resource.text().map_err(|error| error.to_string()),
        )?;
        match super::super::link_resolution::local_target(permit, &self.link, source, path)? {
            Some(InternalLink::Here(initial)) => {
                let snapshot = self
                    .source
                    .as_ref()
                    .ok_or("This link has no source file position")?;
                let mode = if let Some(document) = self
                    .document
                    .as_ref()
                    .filter(|document| Arc::ptr_eq(&snapshot.resource, document.resource()))
                {
                    document.mode()
                } else {
                    crate::mode::mode_for_resource(&snapshot.path, &snapshot.resource)
                        .map_err(|error| error.to_string())?
                };
                Ok(Destination {
                    link: FileLink {
                        path: snapshot.path.clone(),
                        revision: snapshot.resource.revision.clone(),
                        line: None,
                        search: None,
                        column: None,
                    },
                    directory: false,
                    snapshot: Some((snapshot.resource.clone(), mode)),
                    initial: Some(initial),
                })
            }
            Some(InternalLink::IdElsewhere(id)) => {
                let initial = InitialTarget::Jump(JumpTarget::Id(id));
                let root = crate::tui::link_resolution::search_root(permit, path)
                    .map_err(|error| error.to_string())?;
                let resolved = crate::paths::resolve_input_path(&root, Some(&initial))
                    .map_err(|error| error.to_string())?;
                permit.check()?;
                if resolved.duplicate.is_some() {
                    return Err(
                        "Org ID is ambiguous; follow the link to choose its preferred copy"
                            .to_owned(),
                    );
                }
                Ok(Destination {
                    link: FileLink {
                        path: resolved.path,
                        revision: None,
                        line: None,
                        search: None,
                        column: None,
                    },
                    directory: false,
                    snapshot: None,
                    initial: Some(initial),
                })
            }
            None => {
                if crate::tui::empty_file_link_path(self.link.text()) {
                    return Err("File path is empty".to_owned());
                }
                let resource = self.source.as_ref().map(|source| &source.resource);
                let base = resource
                    .and_then(|resource| resource.backing_path.as_deref())
                    .unwrap_or(path);
                let file = crate::tui::link_resolution::resolve_file(
                    permit,
                    base,
                    &self.link,
                    resource.and_then(|resource| resource.origin.as_deref()),
                )
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    if crate::tui::unsupported_link_scheme(self.link.text()).is_some() {
                        "Unsupported link target has no passive preview".to_owned()
                    } else {
                        "Link target was not found".to_owned()
                    }
                })?;
                // The legacy classifier's navigation metadata is inert here:
                // only its destination facts are consumed, never published.
                let classified = crate::tui::classify_file_link(
                    permit,
                    file,
                    self.fallback.clone(),
                    crate::tui::window::WindowRef::PRIMARY,
                    false,
                )?;
                match classified {
                    LinkDestination::File { link, .. } => Ok(Destination {
                        link,
                        directory: false,
                        snapshot: None,
                        initial: None,
                    }),
                    LinkDestination::PreparedHere { .. } => {
                        unreachable!("file classifier returns only filesystem destinations")
                    }
                    LinkDestination::Directory { path, .. } => Ok(Destination {
                        link: FileLink {
                            path,
                            revision: None,
                            line: None,
                            search: None,
                            column: None,
                        },
                        directory: true,
                        snapshot: None,
                        initial: None,
                    }),
                    LinkDestination::HistoricalDirectory { .. } => {
                        Err("Historical directory links have no passive preview".to_owned())
                    }
                }
            }
        }
    }
}

/// Link targets start with the origin as a provisional request key. The
/// resolved provider supplies the physical key used when it is handed off.
pub(super) fn loaded_key(buffer: &Buffer) -> BufferKey {
    buffer.resource_key()
}

#[cfg(test)]
mod tests {
    use super::request;
    use crate::document::{
        origins::{Mapping, Origins, Run, Snapshot},
        OutlineDocument, Projection,
    };
    use crate::resource::ResourceData;
    use crate::tui::{
        buffer::{PickerRows, SelectedLink},
        navigation::{Buffer, BufferKey},
        preview::{Request, Target},
    };
    use crate::worker::WorkerJob;
    use std::{borrow::Cow, path::Path, sync::Arc};

    fn load(target: Target) -> Result<(Buffer, BufferKey), String> {
        WorkerJob::spawn("link-preview-test", move |permit| {
            let request = Request {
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
        assert!(worker
            .wait_result()
            .unwrap_err()
            .contains("cannot represent"));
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
        assert!(document
            .origins()
            .resolve(source.find("file:target.org").unwrap())
            .is_none());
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
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, &path);
        let (buffer, key) = load(target(document, &path, "*Destination")).unwrap();
        assert_eq!(key, (path, None));
        let Buffer::Document(preview) = buffer else {
            panic!("explicit document interpretation")
        };
        assert_eq!(
            preview.app.buffer.prepared_document().mode().name,
            crate::mode::ORG_MODE.name
        );
        assert_eq!(
            preview.app.source_point().unwrap().byte(),
            raw.find("* Destination").unwrap()
        );
    }

    #[test]
    fn included_member_relative_file_uses_member_origin_and_actual_provider_key() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("host.org", b"* Host\n"),
            ("members/member.org", b"[[file:target.org::*Destination]]\n"),
            (
                "members/target.org",
                b"* Other\nOther body\n* Destination\nMember target\n",
            ),
        ]);
        let host = fixture.path().join("host.org");
        let member = fixture.path().join("members/member.org");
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
                appearance: Vec::new(),
                actions: Default::default(),
                text: Cow::Owned(raw),
                literals: Default::default(),
                origins: Some(origins),
            },
        )
        .unwrap();
        let (buffer, key) = load(target(document, &host, "file:target.org::*Destination")).unwrap();
        assert_eq!(key, (fixture.path().join("members/target.org"), None));
        let Buffer::Document(preview) = buffer else {
            panic!("document preview")
        };
        assert!(preview.app.source.contains("Member target"));
        assert_eq!(
            preview.app.source_point().unwrap().byte(),
            preview.app.source.find("* Destination").unwrap()
        );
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
        assert!(document
            .origins()
            .resolve(source.find("file-rev:").unwrap())
            .is_none());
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
        assert!(document
            .origins()
            .resolve(source.find("id:").unwrap())
            .is_none());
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
        assert!(load(target(document, &path, link))
            .err()
            .unwrap()
            .contains("External"));
        let document = OutlineDocument::from_projection(
            crate::mode::mode_for(&path),
            Projection::plain(Cow::Owned("[[file:relative.org]]\n".into())),
        )
        .unwrap();
        assert!(load(target(document, &path, "file:relative.org"))
            .err()
            .unwrap()
            .contains("no source file position"));
    }
}
