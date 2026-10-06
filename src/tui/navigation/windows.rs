//! Session-managed window references; each window owns its history and projection.
use super::*;
use crate::tui::buffer::{Fit, LandOnMark};
use crate::tui::buffer_store::{IdentityError, RuntimeId, WindowAttachment};
use crate::tui::window::WindowRef;

#[derive(Default)]
pub(in crate::tui) struct WindowState {
    pub(in crate::tui) selected_id: Option<BufferId>,
    pub(in crate::tui) runtime: Option<RuntimeId>,
    pub(in crate::tui) file_history: Vec<FileMark>,
    /// The buffers this window showed, for `[` and `]`.
    pub(in crate::tui) window_buffers: WindowBuffers,
    pub(in crate::tui) pace: super::super::input_pace::InputPace,
}
pub(in crate::tui) struct AttachedWindow {
    pub(in crate::tui) state: WindowState,
    pub(super) attachment: WindowAttachment,
    pub(in crate::tui) view: Buffer,
    parked: Option<ParkedView>,
}
struct ParkedView {
    attachment: WindowAttachment,
    view: Buffer,
}
impl AttachedWindow {
    fn location(&self) -> FileMark {
        match &self.view {
            Buffer::Document(doc) => file_location(
                &doc.app,
                None,
                &doc.app.buffer.path,
                doc.app.buffer.resource.revision.as_deref(),
            ),
            Buffer::Source(view) => {
                let (path, revision) = view.mark_key();
                FileMark::source(&path, revision.as_deref(), view.mark())
            }
        }
    }
    fn clone_view(&self, reference: WindowRef, width: usize, height: usize) -> Buffer {
        match &self.view {
            Buffer::Document(doc) => {
                let mut app = doc.app.attached_view(width, height, None);
                app.frame_id = reference.frame;
                app.window_id = reference.window;
                Buffer::Document(Box::new(DocumentBuffer::new(
                    app,
                    doc.app.buffer.document.clone(),
                )))
            }
            Buffer::Source(source) => {
                let mut view = source.attached_view(width, height);
                view.frame_id = reference.frame;
                view.window_id = reference.window;
                Buffer::Source(Box::new(view))
            }
        }
    }
    pub(super) fn fitted(&self) -> (usize, usize) {
        match &self.view {
            Buffer::Document(doc) => doc.app.fitted(),
            Buffer::Source(view) => view.fitted(),
        }
    }
    fn restore(&mut self, mark: &FileMark) {
        match &mut self.view {
            Buffer::Document(doc) => {
                doc.app.restore_on_mark(mark);
            }
            Buffer::Source(view) => {
                view.restore_on_mark(mark);
            }
        }
    }
}
impl Navigation {
    fn build_window_view(&self, reference: WindowRef, width: usize, height: usize) -> Buffer {
        if let Some(source) = &self.source_view {
            let mut view = source.attached_view(width, height);
            view.window_id = reference.window;
            view.frame_id = reference.frame;
            Buffer::Source(Box::new(view))
        } else {
            let mut app = self.app.attached_view(width, height, None);
            app.window_id = reference.window;
            app.frame_id = reference.frame;
            Buffer::Document(Box::new(DocumentBuffer::new(
                app,
                self.app.buffer.document.clone(),
            )))
        }
    }
    /// Attach a real view to the selected active interpretation. The primary
    /// window already holds its unique provider, so it needs only a witness.
    pub(in crate::tui) fn attach_window(
        &mut self,
        reference: WindowRef,
        width: usize,
        height: usize,
    ) -> Result<(), IdentityError> {
        let runtime = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            .ok_or(IdentityError::Unavailable)?;
        if self.selected_id != Some(runtime.buffer) || !self.store.is_active(runtime) {
            return Err(IdentityError::Unavailable);
        }
        if reference == WindowRef::PRIMARY {
            self.primary.runtime = Some(runtime);
            return Ok(());
        }
        let attachment = self.store.attach_window(runtime)?;
        let view = self.build_window_view(reference, width, height);
        self.attached_windows.insert(
            reference,
            AttachedWindow {
                state: WindowState {
                    selected_id: Some(runtime.buffer),
                    runtime: Some(runtime),
                    ..WindowState::default()
                },
                attachment,
                view,
                parked: None,
            },
        );
        Ok(())
    }
    pub(super) fn reuse_attached_buffer(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        let id = self.store.canonical(&key.clone().into())?;
        let window = self.attached_windows.values().find(|window| {
            window.state.selected_id == Some(id) && self.store.window_applicable(&window.attachment)
        })?;
        let payload = window.clone_view(WindowRef::PRIMARY, self.app.width, self.app.height);
        let mode = payload.major_mode();
        let provider = self.store.add_interpretation(id, payload, mode).ok()?;
        self.store
            .admit_resource(provider.lease.runtime(), provider.payload.resource_data())
            .ok()?;
        Some(Provider::Registered(provider))
    }

    fn shares_displayed_authorities(&self, view: &Buffer) -> bool {
        match (self.source_view.as_ref(), view) {
            (None, Buffer::Document(document)) => {
                self.app.buffer.shares_authorities(&document.app.buffer)
            }
            (Some(source), Buffer::Source(view)) => source.buffer.shares_authorities(&view.buffer),
            _ => false,
        }
    }

    /// Admit all affected windows through the new active interpretation before
    /// they can handle commands; parked-but-live runtimes are not active views.
    pub(super) fn rebind_attached_windows(&mut self) {
        let Some(runtime) = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
        else {
            return;
        };
        self.primary.runtime = Some(runtime);
        let resource = self.store.resource_data(runtime.buffer);
        let references: Vec<_> = self
            .attached_windows
            .iter()
            .filter_map(|(reference, window)| {
                let same_resource = resource
                    .as_ref()
                    .is_some_and(|resource| Arc::ptr_eq(resource, &window.view.resource_data()));
                (window.state.selected_id == Some(runtime.buffer)
                    && (window.attachment.runtime() != runtime || !same_resource))
                    .then_some(*reference)
            })
            .collect();
        for reference in references {
            let Some(mut old) = self.attached_windows.remove(&reference) else {
                continue;
            };
            let mark = old.location();
            let (width, height) = old.fitted();
            let Ok(attachment) = self.store.attach_window(runtime) else {
                continue;
            };
            if self.shares_displayed_authorities(&old.view) {
                // Provider eviction changes the physical lease, not the
                // surviving interpretation or this window's live facade.
                old.attachment = attachment;
                old.state.runtime = Some(runtime);
                self.attached_windows.insert(reference, old);
                self.attached_window_mut(reference)
                    .expect("surviving interpretation remains applicable");
                continue;
            }
            let restored = old.parked.take().filter(|parked| {
                parked.attachment.runtime() == runtime
                    && resource
                        .as_ref()
                        .is_some_and(|resource| Arc::ptr_eq(resource, &parked.view.resource_data()))
            });
            let restored_view = restored.is_some();
            let view = restored.map_or_else(
                || self.build_window_view(reference, width, height),
                |parked| parked.view,
            );
            let keep = self.store.availability(old.attachment.runtime())
                == Ok(super::super::buffer_store::Availability::Ui)
                && self.store.resource_applicable(old.attachment.runtime());
            let parked = if keep {
                old.view.view_mut().pause_highlighting();
                Some(ParkedView {
                    attachment: old.attachment,
                    view: old.view,
                })
            } else {
                None
            };
            old.state.runtime = Some(runtime);
            let mut next = AttachedWindow {
                state: old.state,
                attachment,
                view,
                parked,
            };
            // Existing parked facades already contain their own source point,
            // zoom/search and companion state. New mode facades land on the old
            // point without changing the independent parked state.
            if !restored_view {
                next.restore(&mark);
            }
            next.view.view_mut().restart_highlighting();
            self.attached_windows.insert(reference, next);
            self.attached_window_mut(reference)
                .expect("admitted window remains applicable");
        }
    }
    pub(in crate::tui) fn attached_window_mut(
        &mut self,
        reference: WindowRef,
    ) -> Result<&mut AttachedWindow, IdentityError> {
        let window = self
            .attached_windows
            .get_mut(&reference)
            .ok_or(IdentityError::Unavailable)?;
        if !self.store.window_applicable(&window.attachment) {
            return Err(IdentityError::Unavailable);
        }
        match &mut window.view {
            Buffer::Document(doc) => doc.app.refresh_buffer_state(),
            Buffer::Source(view) => view.refresh_buffer_state(),
        }
        Ok(window)
    }
}

impl Navigation {
    pub(super) fn take_reload_windows(
        &mut self,
        peers: &[reload::PreparedWindow],
    ) -> HashMap<WindowRef, AttachedWindow> {
        peers
            .iter()
            .filter_map(|peer| {
                let current = self.attached_windows.get(&peer.reference)?;
                if current.attachment.runtime() != peer.runtime
                    || current.attachment.incarnation() != peer.incarnation
                {
                    return None;
                }
                self.attached_windows
                    .remove(&peer.reference)
                    .map(|window| (peer.reference, window))
            })
            .collect()
    }
    pub(super) fn install_reload_windows(
        &mut self,
        old: HashMap<WindowRef, AttachedWindow>,
        prepared: Vec<reload::PreparedWindow>,
    ) {
        let runtime = self.primary.runtime.expect("reload primary is admitted");
        let mut old = old;
        for prepared in prepared {
            let Some(previous) = old.remove(&prepared.reference) else {
                continue;
            };
            if previous.attachment.runtime() != prepared.runtime
                || previous.attachment.incarnation() != prepared.incarnation
            {
                continue;
            }
            let attachment = self
                .store
                .attach_window(runtime)
                .expect("reload interpretation is active");
            let mut state = previous.state;
            state.runtime = Some(runtime);
            let mut view = prepared.view;
            if let Buffer::Source(source) = &mut view {
                source.commit_worker_view();
            }
            view.view_mut().restart_highlighting();
            self.attached_windows.insert(
                prepared.reference,
                AttachedWindow {
                    state,
                    attachment,
                    view,
                    parked: None,
                },
            );
        }
    }
}
