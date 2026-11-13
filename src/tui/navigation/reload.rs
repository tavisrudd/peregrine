//! Explicit disk refresh through the existing pending-visit transaction.
use super::super::buffer_store::RuntimeId;
use super::*;
use std::{sync::Arc, time::Instant};

pub(in crate::tui) struct ReloadGuard {
    runtime: RuntimeId,
    resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    path: PathBuf,
    state: WindowReloadState,
    peers: Vec<CapturedWindow>,
    update: Option<crate::mode::runtime::Update>,
}

impl ReloadGuard {
    fn buffer_name(&self) -> String {
        self.mode.buffer_name(&self.path).unwrap_or_else(|| {
            self.path.file_name().map_or_else(
                || crate::paths::display_home_path(&self.path),
                |name| pere_text::sanitize_label_owned(name.to_string_lossy().into_owned()),
            )
        })
    }

    fn qualified_mode(&self) -> String {
        self.mode
            .name
            .render(crate::command_name::NameDisplay::Qualified)
    }

    fn display_path(&self) -> String {
        crate::paths::display_home_path(&self.path)
    }

    pub(super) fn success_message(&self) -> String {
        let buffer = self.buffer_name();
        let mode = self.qualified_mode();
        let path = self.display_path();
        if self.update.is_some() {
            format!(
                "Background mode update succeeded for buffer {buffer} ({mode}); updated path {path}"
            )
        } else {
            format!("File reloaded for buffer {buffer} ({mode}); reloaded path {path}")
        }
    }

    pub(super) fn failure_message(&self, error: &str) -> String {
        let buffer = self.buffer_name();
        let mode = self.qualified_mode();
        let path = self.display_path();
        if self.update.is_some() {
            format!(
                "Background mode update failed for buffer {buffer} ({mode}); updating path {path}: {error}"
            )
        } else {
            format!(
                "Explicit reload failed for buffer {buffer} ({mode}); reloading path {path}: {error}"
            )
        }
    }
}

pub(in crate::tui) struct Reloaded {
    pub(in crate::tui) primary: Opened,
    pub(super) peers: Vec<PreparedWindow>,
}
pub(super) struct PreparedWindow {
    pub(super) reference: super::super::window::WindowRef,
    pub(super) runtime: RuntimeId,
    pub(super) incarnation: u64,
    pub(super) view: Buffer,
}
#[derive(Clone)]
enum WindowReloadState {
    Document(Box<super::super::document_view::reload::State>),
    Source(Box<super::super::source_view::reload::State>),
}
#[derive(Clone)]
struct CapturedWindow {
    reference: super::super::window::WindowRef,
    runtime: RuntimeId,
    incarnation: u64,
    width: usize,
    height: usize,
    state: WindowReloadState,
}
impl WindowReloadState {
    fn still_current(&self, view: &mut Buffer) -> bool {
        match (self, view) {
            (Self::Document(state), Buffer::Document(doc)) => {
                state.still_current(&mut doc.app, doc.partial_zoom, true)
            }
            (Self::Source(state), Buffer::Source(source)) => state.still_current(source, true),
            _ => false,
        }
    }
}
#[derive(Clone, Copy)]
enum Mapping<'a> {
    Document(&'a super::super::document_view::reload::Map<'a>),
    Source(&'a super::super::source_view::reload::Map<'a>),
}
impl CapturedWindow {
    fn prepare(
        self,
        primary: &Opened,
        mapping: Mapping<'_>,
        permit: &WorkerPermit,
    ) -> Result<PreparedWindow, String> {
        let mut view = match (primary, self.state, mapping) {
            (
                Opened::Document(primary),
                WindowReloadState::Document(state),
                Mapping::Document(map),
            ) => {
                let primary = primary.buffer.payload();
                let mut app = primary.app.attached_view(self.width, self.height, None);
                state.restore_with_map(&mut app, map, permit, false)?;
                Buffer::Document(Box::new(DocumentBuffer::new(
                    app,
                    primary.app.buffer.prepared_document().clone(),
                )))
            }
            (Opened::Source(primary), WindowReloadState::Source(state), Mapping::Source(map)) => {
                let mut view = primary.payload().attached_view(self.width, self.height);
                view.prepare_worker_view();
                state.restore_with_map(&mut view, map, permit, false)?;
                view.wait_for_first_viewport(permit)?;
                Buffer::Source(Box::new(view))
            }
            _ => return Err("Reload peer has a different interpretation".to_owned()),
        };
        match &mut view {
            Buffer::Document(document) => {
                document.app.frame_id = self.reference.frame;
                document.app.window_id = self.reference.window;
            }
            Buffer::Source(source) => {
                source.frame_id = self.reference.frame;
                source.window_id = self.reference.window;
            }
        }
        permit.check()?;
        Ok(PreparedWindow {
            reference: self.reference,
            runtime: self.runtime,
            incarnation: self.incarnation,
            view,
        })
    }
}

/// A read is accepted only while its opened file and path retain one stamp.
/// This also rejects atomic replacement during the read instead of attaching
/// the replacement's timestamp to bytes from the old file.
fn read_resource(
    path: &Path,
    permit: &WorkerPermit,
) -> Result<Arc<crate::resource::ResourceData>, String> {
    crate::loading::read_file_snapshot(path, permit).map_err(|error| error.to_string())
}

impl Navigation {
    pub(super) fn mode_runtime_owner(&self) -> &dyn crate::tui::buffer::ModeRuntimeOwner {
        if let Some(view) = &self.source_view {
            &view.buffer
        } else {
            &self.app.buffer
        }
    }

    pub(super) fn mode_runtime(&self) -> &crate::mode::runtime::Runtime {
        self.mode_runtime_owner().mode_runtime()
    }
    pub(in crate::tui) fn request_mode_update(&mut self) -> crate::mode::runtime::RequestUpdate {
        let displayed = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime);
        let Some(displayed) = displayed else {
            return crate::mode::runtime::RequestUpdate::Inactive;
        };
        if self.selected_id != Some(displayed.buffer) || !self.store.is_active(displayed) {
            return crate::mode::runtime::RequestUpdate::Inactive;
        }
        self.optional_dirty |= super::super::frame_state::MODE_UPDATE_DIRTY;
        self.mode_runtime().request_update()
    }
    pub(in crate::tui) fn mode_update_due(&self) -> Option<Instant> {
        let displayed = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)?;
        if self.selected_id != Some(displayed.buffer) || !self.store.is_active(displayed) {
            return None;
        }
        self.mode_runtime().due()
    }
    pub(in crate::tui) fn poll_mode_update(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<Visit> {
        let displayed = self.displayed_identity.as_ref()?.runtime()?;
        if self.selected_id != Some(displayed.buffer) || !self.store.is_active(displayed) {
            return None;
        }
        let update = self.mode_runtime().poll()?;
        self.prepare_replacement(width, height, Some(update))
    }
    pub(in crate::tui) fn reload_opening(
        &mut self,
        request: super::super::file_monitor::OpeningReload,
        width: usize,
        height: usize,
    ) -> Option<Visit> {
        let opening = request.0;
        if self.selected_window_ref() != opening.window
            || self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                != Some(opening.runtime)
            || self.selected_id != Some(opening.runtime.buffer)
            || !self.store.is_active(opening.runtime)
            || !self
                .resource_snapshot()
                .is_some_and(|(resource, _)| Arc::ptr_eq(&resource, &opening.resource))
        {
            return None;
        }
        self.reload(width, height)
    }

    pub(in crate::tui) fn reload(&mut self, width: usize, height: usize) -> Option<Visit> {
        self.prepare_replacement(width, height, None)
    }
    fn prepare_replacement(
        &mut self,
        width: usize,
        height: usize,
        update: Option<crate::mode::runtime::Update>,
    ) -> Option<Visit> {
        let runtime = self.displayed_identity.as_ref()?.runtime()?;
        let resource = self.resource_snapshot()?.0;
        let path = if update.is_some() {
            self.current_path.clone()
        } else {
            resource
                .authority
                .as_ref()
                .map(|authority| authority.path().to_owned())
                .or_else(|| resource.backing_path.clone())?
        };
        if update.is_none() && (!resource.can_reload() || self.major_mode().is_special()) {
            return None;
        }
        let mode = self.major_mode();
        let saved = self.location();
        let document_state = self.source_view.is_none().then(|| {
            super::super::document_view::reload::State::capture(&mut self.app, self.partial_zoom)
        });
        let source_state = self
            .source_view
            .as_mut()
            .map(super::super::source_view::reload::State::capture);
        let peers: Vec<_> = self
            .attached_windows
            .iter_mut()
            .filter_map(|(reference, window)| {
                if window.state.selected_id != Some(runtime.buffer) {
                    return None;
                }
                let (width, height) = window.fitted();
                let state = match &mut window.view {
                    Buffer::Document(document) => WindowReloadState::Document(Box::new(
                        super::super::document_view::reload::State::capture_window(
                            &mut document.app,
                            document.partial_zoom,
                            document_state.as_ref().expect("document primary"),
                        ),
                    )),
                    Buffer::Source(view) => WindowReloadState::Source(Box::new(
                        super::super::source_view::reload::State::capture_window(
                            view,
                            source_state.as_ref().expect("source primary"),
                        ),
                    )),
                };
                Some(CapturedWindow {
                    reference: *reference,
                    runtime: window.attachment.runtime(),
                    incarnation: window.attachment.incarnation(),
                    width,
                    height,
                    state,
                })
            })
            .collect();
        let guard = ReloadGuard {
            runtime,
            resource,
            mode,
            path: path.clone(),
            state: document_state.as_ref().map_or_else(
                || {
                    WindowReloadState::Source(Box::new(
                        source_state.as_ref().expect("source reload state").clone(),
                    ))
                },
                |state| WindowReloadState::Document(Box::new(state.clone())),
            ),
            peers: peers.clone(),
            update: update.clone(),
        };
        let key = self.key();
        let mode_runtime = self.mode_runtime().clone();
        let authority = guard.resource.authority.clone();
        let pin = guard.resource.revision.clone();
        let job = WorkerJob::spawn("Replace buffer content", move |permit| {
            permit.check()?;
            let link = FileLink {
                path,
                revision: pin,
                line: None,
                search: None,
                column: None,
            };
            let resource = if let Some(update) = &update {
                update
                    .content
                    .as_ref()
                    .map_err(|error| error.to_string())?
                    .resource
                    .clone()
            } else if let Some(authority) = &authority {
                authority
                    .read(permit, true)
                    .map_err(|error| error.to_string())?
            } else {
                read_resource(&link.path, permit)?
            };
            // Explicit disk reload prepares a new interpretation authority.
            // Rejected work cannot mutate the installed host/provider. Derived
            // updates retain the existing authority and its admission ticket.
            let mode_runtime = if let Some(update) = &update {
                update.replacement_runtime().unwrap_or(mode_runtime)
            } else {
                // A fresh interpretation keeps the session catalog of the
                // runtime it replaces.
                mode.create_runtime(&link.path, mode_runtime.catalog())
            };
            let (primary, peers) = if mode.document().is_some() {
                let contents = if let Some(update) = &update {
                    update.prepare(mode, &link.path, permit)?
                } else {
                    OutlineDocument::from_runtime(
                        mode,
                        resource,
                        &link.path,
                        mode_runtime.clone(),
                        crate::document::Escapes::Dropped,
                    )
                    .map_err(|error| error.to_string())?
                };
                permit.check()?;
                let mut app = App::from_document_with_runtime(
                    &contents,
                    &link.path,
                    width,
                    height,
                    mode_runtime.clone(),
                );
                let state = document_state.expect("document state");
                let windows = peers
                    .iter()
                    .filter_map(|peer| match &peer.state {
                        WindowReloadState::Document(state) => Some(state.as_ref()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let mapping = super::super::document_view::reload::Map::new(
                    &state, &contents, &windows, permit,
                )?;
                state.restore_with_map(&mut app, &mapping, permit, true)?;
                permit.check()?;
                let primary = Opened::Document(Box::new(OpenedDocument {
                    key: key.clone(),
                    buffer: Provider::provisional(
                        key.into(),
                        DocumentBuffer::new(app, contents.clone()),
                    ),
                    duplicate: None,
                }));
                let peers = peers
                    .into_iter()
                    .map(|peer| peer.prepare(&primary, Mapping::Document(&mapping), permit))
                    .collect::<Result<Vec<_>, _>>()?;
                (primary, peers)
            } else {
                if let Some(update) = &update {
                    let content = update.content.as_ref().map_err(|error| error.to_string())?;
                    if content.projection.text
                        != content.resource.text().map_err(|error| error.to_string())?
                    {
                        return Err("Literal mode update changed its source projection".into());
                    }
                    if let Some(origins) = &content.projection.origins {
                        origins.validate(&content.projection.text)?;
                    }
                }
                let diagnostics = if let Some(update) = &update {
                    update
                        .content
                        .as_ref()
                        .map_err(|error| error.to_string())?
                        .diagnostics
                        .clone()
                } else {
                    mode_runtime.prepare_literal(&resource, crate::document::Escapes::Dropped)?
                };
                let mut view = SourceView::from_prepared_resource(
                    &link,
                    mode,
                    (width, height),
                    resource,
                    mode_runtime.clone(),
                    diagnostics,
                )
                .map_err(|error| error.to_string())?;
                let state = source_state.expect("source state");
                super::super::source_view::reload::ready_outline(&mut view, permit)?;
                let new_resource = view.resource().clone();
                let old = String::from_utf8_lossy(&state.resource.bytes);
                let new = String::from_utf8_lossy(&new_resource.bytes);
                let mapping =
                    super::super::source_view::reload::Map::new(&state, &view, &old, &new, permit)?;
                state.restore_with_map(&mut view, &mapping, permit, true)?;
                view.wait_for_first_viewport(permit)?;
                let primary = Opened::source(view);
                let peers = peers
                    .into_iter()
                    .map(|peer| peer.prepare(&primary, Mapping::Source(&mapping), permit))
                    .collect::<Result<Vec<_>, _>>()?;
                (primary, peers)
            };
            Ok(Opened::Reload(Box::new(Reloaded { primary, peers })))
        });
        Some(Visit::Pending(PendingVisit {
            origin: None,
            saved,
            route: Return::Reload,
            job: job.into(),
            reload: Some(Box::new(guard)),
        }))
    }

    pub(in crate::tui) fn finish_reload(&mut self, guard: ReloadGuard, opened: Opened) -> bool {
        // Registry/resource/request supersession invalidates the content itself.
        // Merely showing a different buffer only postpones this owner's delivery.
        let current = self.store.is_active(guard.runtime)
            && self
                .store
                .resource_data(guard.runtime.buffer)
                .is_some_and(|resource| Arc::ptr_eq(&resource, &guard.resource))
            && guard.update.as_ref().is_none_or(|update| update.current());
        if !current {
            if let Some(update) = &guard.update {
                update.acknowledge();
            }
            return false;
        }
        let eligible = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            == Some(guard.runtime)
            && self.selected_id == Some(guard.runtime.buffer)
            && self.major_mode() == guard.mode;
        if !eligible {
            return false;
        }
        let primary_current = match (&guard.state, self.source_view.as_mut()) {
            (WindowReloadState::Source(state), Some(view)) => state.still_current(view, false),
            (WindowReloadState::Document(state), None) => {
                state.still_current(&mut self.app, self.partial_zoom, false)
            }
            _ => false,
        };
        let peers_current = self
            .attached_windows
            .values()
            .filter(|window| window.state.selected_id == Some(guard.runtime.buffer))
            .count()
            == guard.peers.len()
            && guard.peers.iter().all(|capture| {
                self.attached_windows
                    .get_mut(&capture.reference)
                    .is_some_and(|window| {
                        window.attachment.runtime() == capture.runtime
                            && window.attachment.incarnation() == capture.incarnation
                            && capture.state.still_current(&mut window.view)
                    })
            });
        if !primary_current || !peers_current {
            if guard.update.is_none() {
                self.echo(
                    guard.failure_message(
                        "Buffer or window state changed; press C-l again to reload",
                    ),
                );
            } else {
                crate::wake::result_ready();
            }
            return false;
        }
        let (opened, peers) = match opened {
            Opened::Reload(reloaded) => (reloaded.primary, reloaded.peers),
            other => (other, Vec::new()),
        };
        let next = match opened {
            Opened::Document(document) => document
                .buffer
                .map(|document| Buffer::Document(Box::new(document))),
            Opened::Source(view) => view.map(Buffer::Source),
            _ => return false,
        };
        // Attach before dropping the final old lease. This is a refresh, so
        // unlike replace_shown it does not export marks or change history.
        let next = self.mode_provider(next);
        let key = self.key();
        let old = self.take_reload_windows(&peers);
        if guard
            .update
            .as_ref()
            .is_none_or(|update| update.replaces_host())
        {
            self.mode_runtime_owner().retire_runtime();
        }
        let mut previous = self.take_shown_with_runtime(true);
        self.show(key, next);
        if let Some((_, previous)) = previous.as_mut() {
            if let Buffer::Document(previous) = previous.payload_mut() {
                if self.source_view.is_none() {
                    self.app.adopt_link_preview_from(&mut previous.app);
                }
            }
        }
        drop(previous);
        self.install_reload_windows(old, peers);
        if let Some(update) = &guard.update {
            update.acknowledge();
        }
        self.echo(guard.success_message());
        true
    }

    /// A current producer error is delivered once. Cancelled projection jobs are
    /// dropped by the caller without this acknowledgement, retaining their input.
    pub(in crate::tui) fn fail_reload(&mut self, guard: ReloadGuard, message: String) {
        if let Some(update) = guard.update {
            if !update.applicable(self.mode_runtime()) {
                return;
            }
            if self
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                != Some(guard.runtime)
            {
                return;
            }
            update.acknowledge();
        }
        self.echo(message);
    }

    /// `C-l`: reload when this window's buffer shows the stale notice,
    /// otherwise the recenter cycle. The two never both run on one press.
    pub(in crate::tui) fn recenter_or_reload(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<Visit> {
        let stale = self
            .resource_snapshot()
            .is_some_and(|(resource, _)| resource.stale());
        if stale {
            if let Some(visit) = self.reload(width, height) {
                return Some(visit);
            }
        }
        self.recenter_current();
        None
    }

    pub(in crate::tui) fn recenter_current(&mut self) {
        if let Some(view) = self.source_view.as_mut() {
            view.recenter_focused_window();
        } else if self.app.tree_visible {
            if let Some(mut tree) = self.app.tree_window() {
                tree.recenter();
            }
        } else {
            self.app.recenter();
        }
    }
}

#[cfg(test)]
mod tests;
