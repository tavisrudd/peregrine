//! Shared link action classification and execution for document and source buffers.

use super::*;
use crate::file_link::LinkTarget;
use crate::frontend::{active, link_resolution_uri};
use crate::position::Affinity;
use crate::position::Origin;
use crate::resource::OriginDescriptor;
use crate::target_selection::{InternalLink, internal_link, lexical_file_selector};

/// One link activation, whether selected by point or by the pointer.
pub(super) struct LinkActivation {
    pub(super) link: String,
    pub(super) prepared_offset: Option<usize>,
    pub(super) external: bool,
    pub(super) pointer: Option<(MouseEvent, Option<window::InputRegion>)>,
}

/// Document-specific facts needed to preserve prepared-member and parked-peer landing.
struct DocumentOrigin {
    member: Option<Origin>,
    path: PathBuf,
    key: navigation::BufferKey,
    window: window::WindowRef,
    full_source: OutlineDocument,
}

/// Immutable same-document follow context retained until worker proof completes.
pub(super) struct PreparedContext {
    document: DocumentOrigin,
    pointer: Option<(MouseEvent, Option<window::InputRegion>)>,
}
impl PreparedContext {
    pub(super) fn local_target(
        &self,
        permit: &WorkerPermit,
        target: &LinkTarget,
    ) -> Result<Option<InitialTarget>, String> {
        let source =
            self.document
                .member
                .as_ref()
                .map_or(Ok(&*self.document.full_source), |member| {
                    member
                        .source
                        .resource
                        .text()
                        .map_err(|error| error.to_string())
                })?;
        let resource = self.document.member.as_ref().map_or_else(
            || self.document.full_source.resource(),
            |member| &member.source.resource,
        );
        match super::link_resolution::local_target(
            permit,
            target,
            source,
            &self.document.path,
            resource.identity.as_ref(),
        )? {
            Some(InternalLink::Here(target)) => Ok(Some(target)),
            _ => Ok(None),
        }
    }
}

pub(super) struct PreparedHere {
    context: PreparedContext,
    target: InitialTarget,
    link: String,
}
impl PreparedHere {
    pub(super) fn new(context: PreparedContext, target: InitialTarget, link: String) -> Self {
        Self {
            context,
            target,
            link,
        }
    }
}
pub(super) fn finish_prepared(
    nav: &mut Navigation,
    prepared: PreparedHere,
    other: bool,
    screen: ScreenSize,
) -> Option<OpenJob> {
    execute_prepared_here(
        nav,
        prepared.context.document,
        PreparedLanding {
            target: prepared.target,
            point: None,
        },
        prepared.link,
        if other {
            None
        } else {
            prepared.context.pointer
        },
        other,
        screen,
    )
}

/// Optional prepared point extends the existing local-target landing behavior.
struct PreparedLanding {
    target: InitialTarget,
    point: Option<crate::document::PreparedPosition>,
}

/// Source-local search is a capability supplied lazily; explicit link forms
/// never need a synthetic FileLink merely to be classified.
struct SearchOrigin {
    path: PathBuf,
    revision: Option<String>,
}

pub(super) struct LinkOrigin {
    activation: LinkActivation,
    uri: Option<String>,
    local: Option<io::Result<Option<InternalLink>>>,
    document: Option<DocumentOrigin>,
    search: Option<SearchOrigin>,
    pub(super) physical_origin: PathBuf,
    editor_origin: PathBuf,
    descriptor: Option<Arc<OriginDescriptor>>,
    missing_source_base: bool,
    authored_target: Result<LinkTarget, String>,
}

enum PreparedAction {
    ResourceUri {
        uri: String,
        target: LinkTarget,
    },
    Web,
    Editor {
        origin: PathBuf,
        target: LinkTarget,
    },
    IdElsewhere {
        origin: PathBuf,
        id: String,
    },
    ResolveFile {
        target: LinkTarget,
        prepared: Option<PreparedContext>,
        physical_origin: PathBuf,
        descriptor: Option<Arc<OriginDescriptor>>,
    },
    DirectFile {
        origin: SearchOrigin,
    },
    PreparedHere {
        document: DocumentOrigin,
        target: InitialTarget,
    },
    Failure(String),
    Unsupported(String),
    ExternalHint,
}

struct PreparedLink {
    target: String,
    pointer: Option<(MouseEvent, Option<window::InputRegion>)>,
    action: PreparedAction,
    other: bool,
}

impl PreparedAction {
    fn selects_other_immediately(&self, target: &str) -> bool {
        match self {
            Self::ResourceUri { .. } | Self::IdElsewhere { .. } | Self::PreparedHere { .. } => true,
            Self::DirectFile { .. } => unsupported_link_scheme(target).is_none(),
            Self::Web
            | Self::Editor { .. }
            | Self::ResolveFile { .. }
            | Self::Failure(_)
            | Self::Unsupported(_)
            | Self::ExternalHint => false,
        }
    }

    fn defers_other_until_file(&self) -> bool {
        matches!(self, Self::ResolveFile { .. })
    }
}

pub(super) fn document_facts(
    app: &App,
    visited: &Path,
    key: navigation::BufferKey,
    window: window::WindowRef,
    activation: LinkActivation,
) -> LinkOrigin {
    let document = app.buffer.prepared_document();
    let full_source = document.whole();
    let member = activation
        .prepared_offset
        .and_then(|offset| document.origins().resolve(offset));
    let visited_here = member.as_ref().is_some_and(|member| {
        member
            .source
            .visited_elsewhere(app.buffer.resource(), visited)
    });
    let mut authored_target = document.link_target(activation.prepared_offset, &activation.link);
    if let (true, Some(member), Ok(target)) = (visited_here, &member, authored_target.as_mut()) {
        member.source.rebase_on_visit(target, visited);
    }
    let uri = (!activation.external)
        .then(|| {
            let client = active();
            link_resolution_uri(
                client.as_deref(),
                &activation.link,
                member
                    .as_ref()
                    .map(|origin| origin.source.resource.as_ref()),
                visited,
            )
        })
        .flatten();
    let path = member
        .as_ref()
        .filter(|_| !visited_here)
        .map_or_else(|| visited.to_owned(), |member| member.source.path.clone());
    let member_source = member
        .as_ref()
        .filter(|member| member.source.path != visited)
        .and_then(|member| member.source.resource.text().ok());
    let link = &activation.link;
    let needs_file_identity =
        lexical_file_selector(&path, link).is_some_and(|(_, _, same_file)| !same_file);
    let local = if needs_file_identity
        || authored_target
            .as_ref()
            .is_ok_and(|target| target.has_base())
        || uri.is_some()
        || activation.external
        || member.is_none()
            && (link.starts_with("file:") || link.starts_with("file-rev:"))
            && !empty_file_link_path(link)
    {
        Ok(None)
    } else {
        internal_link(member_source.unwrap_or(&full_source), &path, link)
    };
    let missing_source_base = member.is_none()
        && link_needs_source_base(link)
        && !authored_target
            .as_ref()
            .is_ok_and(|target| target.has_base());
    let physical_origin = member
        .as_ref()
        .filter(|_| !visited_here)
        .and_then(|member| member.source.resource.backing_path.clone())
        .unwrap_or_else(|| path.clone());
    let descriptor = member
        .as_ref()
        .and_then(|member| member.source.resource.origin.clone());
    LinkOrigin {
        activation,
        uri,
        local: Some(local),
        document: Some(DocumentOrigin {
            member,
            path: path.clone(),
            key,
            window,
            full_source,
        }),
        search: None,
        physical_origin,
        editor_origin: path,
        descriptor,
        missing_source_base,
        authored_target,
    }
}

impl LinkOrigin {
    pub(super) fn source(
        path: &Path,
        revision: Option<&str>,
        mut activation: LinkActivation,
    ) -> Self {
        activation.pointer = None;
        activation.prepared_offset = None;
        Self {
            authored_target: Ok(LinkTarget::new(&activation.link, None)),
            activation,
            uri: None,
            local: None,
            document: None,
            search: Some(SearchOrigin {
                path: path.to_owned(),
                revision: revision.map(str::to_owned),
            }),
            physical_origin: path.to_owned(),
            editor_origin: path.to_owned(),
            descriptor: None,
            missing_source_base: false,
        }
    }
}

fn link_facts(
    nav: &Navigation,
    _startup: &OutlineDocument,
    activation: LinkActivation,
) -> LinkOrigin {
    nav.selected_view().link_origin(
        &nav.current_path,
        nav.key(),
        nav.selected_window_ref(),
        activation,
    )
}

/// Resolve shared link syntax after each provider supplies only its local facts.
fn prepare(facts: LinkOrigin) -> PreparedLink {
    let LinkOrigin {
        activation,
        uri,
        local,
        document,
        search,
        physical_origin,
        editor_origin,
        descriptor,
        missing_source_base,
        authored_target,
    } = facts;
    let LinkActivation {
        link: target,
        external,
        pointer,
        ..
    } = activation;

    let authored_target = match authored_target {
        Ok(target) => target,
        Err(error) => {
            return PreparedLink {
                target,
                pointer,
                action: PreparedAction::Failure(format!("Link failed: {error}")),
                other: false,
            };
        }
    };

    if let Some(uri) = uri {
        return PreparedLink {
            target,
            pointer,
            action: PreparedAction::ResourceUri {
                uri,
                target: authored_target,
            },
            other: false,
        };
    }

    let resolved_here = matches!(&local, Some(Ok(Some(InternalLink::Here(_)))));
    if !external && !resolved_here {
        let failure = if target.strip_prefix("id:") == Some("") {
            Some("Link failed: ID is empty")
        } else if empty_file_link_path(&target) {
            Some("Link failed: file path is empty")
        } else {
            None
        };
        if let Some(message) = failure {
            return PreparedLink {
                target,
                pointer,
                action: PreparedAction::Failure(message.to_owned()),
                other: false,
            };
        }
    }

    if missing_source_base && !resolved_here {
        return PreparedLink {
            target,
            pointer,
            action: PreparedAction::Failure("This link has no source file position".to_owned()),
            other: false,
        };
    }

    if external {
        return PreparedLink {
            target,
            pointer,
            action: PreparedAction::Editor {
                origin: editor_origin,
                target: authored_target,
            },
            other: false,
        };
    }

    let local_action = match local {
        Some(Ok(Some(InternalLink::Here(jump)))) => {
            let document = document.expect("only document links have prepared local targets");
            return PreparedLink {
                target,
                pointer,
                action: PreparedAction::PreparedHere {
                    document,
                    target: jump,
                },
                other: false,
            };
        }
        Some(Ok(Some(InternalLink::IdElsewhere(id)))) => {
            let origin = document
                .as_ref()
                .map_or_else(|| physical_origin.clone(), |document| document.path.clone());
            Some(PreparedAction::IdElsewhere { origin, id })
        }
        Some(Err(error)) => Some(PreparedAction::Failure(format!("Link failed: {error}"))),
        Some(Ok(None)) | None => None,
    };
    if let Some(action) = local_action {
        return PreparedLink {
            target,
            pointer,
            action,
            other: false,
        };
    }

    let action = if is_web_link(&target) {
        PreparedAction::Web
    } else if let Some(id) = target.strip_prefix("id:") {
        PreparedAction::IdElsewhere {
            origin: document
                .as_ref()
                .map_or_else(|| physical_origin.clone(), |document| document.path.clone()),
            id: id.to_owned(),
        }
    } else if target.starts_with("file:") || target.starts_with("file-rev:") {
        PreparedAction::ResolveFile {
            target: authored_target,
            prepared: document.map(|document| PreparedContext { document, pointer }),
            physical_origin,
            descriptor,
        }
    } else if let Some(origin) = search {
        PreparedAction::DirectFile { origin }
    } else if let Some(scheme) = unsupported_link_scheme(&target) {
        PreparedAction::Unsupported(format!("Link failed: unsupported link type {scheme:?}"))
    } else {
        PreparedAction::ExternalHint
    };
    PreparedLink {
        target,
        pointer,
        action,
        other: false,
    }
}

/// The first context-sensitive action of `core/org-enter`.
pub(super) fn org_enter_link(view: &dyn buffer::LineLinks) -> Option<LinkActivation> {
    view.enter_link().map(|link| LinkActivation {
        link: link.target,
        prepared_offset: link.prepared_offset,
        external: false,
        pointer: None,
    })
}

fn selected_enter_link(nav: &Navigation) -> Option<LinkActivation> {
    org_enter_link(nav.selected_view())
}

pub(super) fn run_org_enter(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let activation = selected_enter_link(nav)?;
    activate_selected_link(nav, startup, activation, messages, overlay, screen)
}

/// Follow a link of the selected view, document or source, in its window.
pub(super) fn activate_selected_link(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    activation: LinkActivation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let plan = prepare(link_facts(nav, startup, activation));
    execute(nav, messages, overlay, screen, plan)
}

pub(super) fn run_org_enter_other(
    runtime: &mut frame_state::SessionRuntime,
    startup: &OutlineDocument,
) -> Option<OpenJob> {
    let activation = selected_enter_link(&runtime.navigation)?;
    activate_selected_link_other(runtime, startup, activation)
}

pub(super) fn activate_selected_link_other(
    runtime: &mut frame_state::SessionRuntime,
    startup: &OutlineDocument,
    activation: LinkActivation,
) -> Option<OpenJob> {
    let plan = prepare(link_facts(&runtime.navigation, startup, activation));
    execute_other(runtime, plan)
}

fn execute(
    nav: &mut Navigation,
    messages: &mut MessageLog,
    overlay: &mut Overlay,
    screen: ScreenSize,
    plan: PreparedLink,
) -> Option<OpenJob> {
    let PreparedLink {
        target,
        pointer,
        action,
        other,
    } = plan;
    let job = match action {
        PreparedAction::ResourceUri {
            uri,
            target: authored_target,
        } => {
            messages.push_link(&target, LinkEvent::Follow);
            Some(nav.resolve_resource(uri, Some(authored_target), None, None, None, screen.width))
        }
        PreparedAction::Web => {
            ask_to_open_url(nav, overlay, messages, target);
            None
        }
        PreparedAction::Editor {
            origin,
            target: authored_target,
        } => {
            messages.push_link(&target, LinkEvent::Editor);
            Some(link_transaction::start(
                nav,
                link_transaction::Request {
                    physical_origin: origin,
                    target: authored_target,
                    descriptor: None,
                    editor: true,
                    other: false,
                    prepared: None,
                },
            ))
        }
        PreparedAction::IdElsewhere { origin, id } => {
            messages.push_link(&target, LinkEvent::Follow);
            Some(follow_id_elsewhere(
                &origin,
                &id,
                nav.registry.modes.clone(),
            ))
        }
        PreparedAction::ResolveFile {
            target: authored_target,
            prepared,
            physical_origin,
            descriptor,
        } => {
            messages.push_link(&target, LinkEvent::Follow);
            Some(link_transaction::start(
                nav,
                link_transaction::Request {
                    physical_origin,
                    target: authored_target,
                    descriptor,
                    editor: false,
                    other,
                    prepared,
                },
            ))
        }
        PreparedAction::DirectFile { origin } => {
            messages.push_link(&target, LinkEvent::Follow);
            let file = FileLink {
                path: origin.path,
                revision: origin.revision,
                line: None,
                search: Some(target),
                column: None,
            };
            open_classified_file_link(nav, messages, file, screen, None)
        }
        PreparedAction::PreparedHere {
            document,
            target: jump,
        } => {
            messages.push_link(&target, LinkEvent::Follow);
            execute_prepared_here(
                nav,
                document,
                PreparedLanding {
                    target: jump,
                    point: None,
                },
                target,
                pointer,
                other,
                screen,
            )
        }
        PreparedAction::Failure(message) | PreparedAction::Unsupported(message) => {
            nav.echo(message);
            None
        }
        PreparedAction::ExternalHint => {
            nav.echo("Alt-click to open link externally".to_owned());
            None
        }
    };
    if let Some(job) = &job {
        job.record_opening(messages);
    }
    job
}

/// Follow a position proved by the current prepared document, without turning
/// generated or included content into a filesystem link.
pub(super) fn activate_prepared_position(
    nav: &mut Navigation,
    position: &crate::document::PreparedPosition,
    screen: ScreenSize,
) -> Result<(), String> {
    let full_source = nav.app.buffer.prepared_document().whole();
    if position.revision() != &full_source.revision() {
        return Err("Backlink belongs to an older document".to_owned());
    }
    let line = full_source
        .facts()
        .source_line_offsets
        .partition_point(|start| *start <= position.byte())
        .max(1);
    let key = nav.key();
    let document = DocumentOrigin {
        member: None,
        path: key.0.clone(),
        key,
        window: nav.selected_window_ref(),
        full_source,
    };
    execute_prepared_here(
        nav,
        document,
        PreparedLanding {
            target: InitialTarget::Jump(JumpTarget::Line(line)),
            point: Some(position.clone()),
        },
        format!("line:{line}"),
        None,
        false,
        screen,
    );
    Ok(())
}

/// The host row and position showing the member line a link names, when the
/// host's origin mapping proves exactly one occurrence of it (copied bytes
/// or a generated row anchored there).
fn host_occurrence(
    host: &OutlineDocument,
    member: &Origin,
    target: &InitialTarget,
) -> Option<(usize, crate::document::PreparedPosition)> {
    let InitialTarget::Jump(JumpTarget::Line(line)) = target else {
        return None;
    };
    let offset = *member
        .source
        .resource
        .line_starts
        .get(line.checked_sub(1)?)?;
    let byte = host.origins().locate(&Origin {
        source: member.source.clone(),
        offset,
    })?;
    let position = host.position(byte, Affinity::After)?;
    let host_line = host
        .facts()
        .source_line_offsets
        .partition_point(|start| *start <= byte)
        .max(1);
    Some((host_line, position))
}

fn execute_prepared_here(
    nav: &mut Navigation,
    document: DocumentOrigin,
    landing: PreparedLanding,
    link: String,
    pointer: Option<(MouseEvent, Option<window::InputRegion>)>,
    other: bool,
    screen: ScreenSize,
) -> Option<OpenJob> {
    let PreparedLanding {
        mut target,
        mut point,
    } = landing;
    if document.path != document.key.0 {
        let member = document
            .member
            .as_ref()
            .expect("member target has source origin");
        // A member's text the host shows is read in the host; the member's
        // own view opens only without a proved host occurrence (window plan,
        // =decision-included-link-landing=).
        if let Some((host_line, position)) = host_occurrence(&document.full_source, member, &target)
        {
            target = InitialTarget::Jump(JumpTarget::Line(host_line));
            point = Some(position);
        } else {
            return Some(nav.follow_snapshot_link(
                member.source.clone(),
                target,
                link,
                screen.width,
                screen.height,
            ));
        }
    }
    if other
        && !nav
            .app
            .buffer
            .prepared_document()
            .shares_prepared(&document.full_source)
    {
        let Some(provider) =
            nav.reuse_parked_document(document.window, &document.key, &document.full_source)
        else {
            nav.echo("Link origin is no longer live".to_owned());
            return None;
        };
        if !nav.switch_buffer(document.key, provider, navigation::Leave::FORWARD) {
            return None;
        }
    }
    let before = nav.app.current_mark();
    if nav.app.source_byte_base != 0 || nav.app.source.len() != document.full_source.len() {
        let mut full = App::from_document_with_runtime(
            &document.full_source,
            &nav.current_path,
            screen.width,
            screen.height,
            nav.app.buffer.runtime().clone(),
        );
        full.buffer.transfer_marks_from(&mut nav.app.buffer);
        nav.app.carry_window_state(&mut full);
        nav.app = full;
        nav.stage_rx = None;
        nav.partial_zoom = false;
    }
    nav.app.reveal_link_target(&target);
    match nav.app.apply_initial_target(&target) {
        Ok(()) => {
            if let Some(point) = point {
                let app = &mut nav.app;
                let document = app.buffer.prepared_document();
                // Hidden link targets land at the next producer-proved visible
                // boundary; bare targets retain their exact copied bytes.
                let visible = document
                    .position(point.byte(), Affinity::After)
                    .and_then(|point| {
                        app.view
                            .nearest_visible_position(document, app.source_byte_base, &point)
                    });
                if let Some(position) = visible
                    && let Some(row) =
                        app.view
                            .row_for_position(document, app.source_byte_base, &position)
                    && app
                        .view
                        .contains_position(document, app.source_byte_base, row, &position)
                {
                    app.cursor = row;
                    app.point = Some(position);
                    app.visual_point = None;
                    app.keep_point_visible();
                }
            }
            nav.app.widen_to_cursor();
            nav.app.record_link_jump(before);
            nav.app.pulse_link_target(&link);
            nav.app.echo_message = None;
            if let Some((mouse, body)) = pointer {
                nav.app.update_hover_in(mouse, body);
            }
        }
        Err(error) => nav.echo(format!("Link failed: {error}")),
    }
    None
}

/// Follow a link in a source buffer. The adapter supplies its physical origin
/// and local-search capability; shared classification owns explicit link forms.
fn execute_other(
    runtime: &mut frame_state::SessionRuntime,
    mut plan: PreparedLink,
) -> Option<OpenJob> {
    if plan.action.selects_other_immediately(&plan.target) {
        if !runtime.select_other_for_link() {
            return None;
        }
        plan.pointer = None;
        plan.other = true;
    } else if plan.action.defers_other_until_file() {
        plan.other = true;
    }
    execute(
        &mut runtime.navigation,
        &mut runtime.messages,
        &mut runtime.frame.input.overlay,
        runtime.frame.display.requested,
        plan,
    )
}

#[cfg(test)]
pub(super) mod base_directory_tests;
