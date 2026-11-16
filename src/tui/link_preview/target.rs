//! Immutable link facts resolved on the shared preview worker.

use crate::document::{OutlineDocument, origins::Snapshot};
use crate::mode::ModeCapabilities as _;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{
    FileLink, InternalLink,
    buffer::SelectedLink,
    navigation::{self, Buffer, BufferKey, LinkDestination},
    preview::{Landing, PreparationIdentity, Request, Target, TargetPreparation},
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
            options: link.prepared_offset.map_or_default(|offset| offset as u64),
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
        let destination = self.resolve(permit, &request.registry.modes)?;
        let snapshot = destination
            .snapshot
            .map(|resource| {
                let mode = if let Some(document) = self
                    .document
                    .as_ref()
                    .filter(|document| Arc::ptr_eq(&resource, document.resource()))
                {
                    document.mode()
                } else {
                    crate::mode::mode_for_resource_in(
                        &request.registry.modes,
                        &destination.link.path,
                        &resource,
                    )
                    .map_err(|error| error.to_string())?
                };
                Ok::<_, String>((resource, mode))
            })
            .transpose()?;
        if destination.directory {
            let mode = request.registry.modes.launcher();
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
            snapshot,
            destination.initial,
        )
    }
}

/// The same destination facts feed full previews and bounded hover metadata.
pub(in crate::tui) struct Destination {
    pub link: FileLink,
    directory: bool,
    snapshot: Option<Arc<crate::resource::ResourceData>>,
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

    /// `catalog` is the requesting session's catalog, for Org ID lookup.
    pub(in crate::tui) fn resolve(
        &self,
        permit: &WorkerPermit,
        catalog: &pere_core::mode::Catalog,
    ) -> Result<Destination, String> {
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
        // The displayed resource's own text resolves from the spelling the
        // previewing window visits, as following it does.
        let visit = &self.fallback.0;
        let visited = self.source.as_ref().filter(|source| {
            self.document
                .as_ref()
                .is_some_and(|document| source.visited_elsewhere(document.resource(), visit))
        });
        let rebased = visited.map(|source| {
            let mut link = self.link.clone();
            source.rebase_on_visit(&mut link, visit);
            link
        });
        let link = rebased.as_ref().unwrap_or(&self.link);
        if self.source.is_none()
            && crate::tui::link_needs_source_base(self.link.text())
            && !self.link.has_base()
        {
            return Err("This link has no source file position".to_owned());
        }
        let path = self
            .source
            .as_ref()
            .filter(|_| visited.is_none())
            .map_or(visit, |source| &source.path);
        let source = self.source.as_ref().map_or_else(
            || {
                self.document
                    .as_deref()
                    .ok_or_else(|| "This link has no source file position".to_owned())
            },
            |source| source.resource.text().map_err(|error| error.to_string()),
        )?;
        let identity = self
            .source
            .as_ref()
            .and_then(|source| source.resource.identity.as_ref());
        match super::super::link_resolution::local_target(permit, link, source, path, identity)? {
            Some(InternalLink::Here(initial)) => {
                let snapshot = self
                    .source
                    .as_ref()
                    .ok_or("This link has no source file position")?;
                Ok(Destination {
                    link: FileLink {
                        path: path.clone(),
                        revision: snapshot.resource.revision.clone(),
                        line: None,
                        search: None,
                        column: None,
                    },
                    directory: false,
                    snapshot: Some(snapshot.resource.clone()),
                    initial: Some(initial),
                })
            }
            Some(InternalLink::IdElsewhere(id)) => {
                let initial = InitialTarget::Jump(JumpTarget::Id(id));
                let root = crate::tui::link_resolution::search_root(permit, path)
                    .map_err(|error| error.to_string())?;
                let resolved = crate::paths::resolve_input_path(&root, Some(&initial), catalog)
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
                    .filter(|_| visited.is_none())
                    .and_then(|resource| resource.backing_path.as_deref())
                    .unwrap_or(path);
                let file = crate::tui::link_resolution::resolve_file(
                    permit,
                    base,
                    link,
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
mod tests;
