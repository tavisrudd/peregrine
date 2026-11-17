//! Session-managed window references; each window owns its history and projection.
use super::*;
use crate::tui::buffer::{Fit, LandOnMark};
use crate::tui::buffer_store::{IdentityError, RuntimeId, WindowAttachment};
use crate::tui::window::WindowRef;

#[derive(Default)]
pub(in crate::tui) struct WindowState {
    pub(in crate::tui) pick_invocation: Option<super::super::pick_invocation::Invocation>,
    /// `picker-mode` was switched off in this window: its listing's
    /// selection keys are off. On by default.
    pub(in crate::tui) picker_mode_off: bool,
    pub(in crate::tui) selected_id: Option<BufferId>,
    /// The raw spelling this window visits its buffer by: the file on
    /// screen, and the source file when a source view is shown. Spellings of
    /// one file share the buffer, while each window keeps its own visit for
    /// display, history and relative links (window plan,
    /// =decision-resource-alias-identity=).
    pub(in crate::tui) current_path: PathBuf,
    pub(in crate::tui) current_revision: Option<String>,
    pub(in crate::tui) runtime: Option<RuntimeId>,
    pub(in crate::tui) file_history: Vec<FileMark>,
    /// The buffers this window showed, for `[` and `]`.
    pub(in crate::tui) window_buffers: WindowBuffers,
    pub(in crate::tui) pace: super::super::input_pace::InputPace,
}
impl WindowState {
    /// The session's selections as this window's listing shows and changes
    /// them: none in a pick that returns a single result.
    pub(in crate::tui) fn selections<'a>(
        &self,
        session: &'a mut super::super::selection::SelectionSession,
    ) -> Option<&'a mut super::super::selection::SelectionSession> {
        (!self
            .pick_invocation
            .as_ref()
            .is_some_and(super::super::pick_invocation::Invocation::single))
        .then_some(session)
    }
}
pub(in crate::tui) struct AttachedWindow {
    pub(in crate::tui) state: WindowState,
    pub(super) attachment: WindowAttachment,
    pub(in crate::tui) view: Buffer,
    parked: Option<ParkedView>,
    /// The provider of the window's buffer when the selected window does not
    /// show it: one displayed buffer has one provider, held by a window that
    /// shows it (window plan, the C380 design route).
    pub(super) owner: Option<ProviderIdentity>,
}
struct ParkedView {
    attachment: WindowAttachment,
    view: Buffer,
}
impl AttachedWindow {
    /// The runtime of this already validated frame-scoped attachment.
    pub(in crate::tui) fn runtime(&self) -> RuntimeId {
        self.attachment.runtime()
    }
    fn location(&self) -> FileMark {
        let mut saved = Self::view_location(&self.view);
        // The window's own spelling of its buffer, as the selected window's
        // location keeps its visit.
        if self.state.selected_id.is_some() {
            saved.path.clone_from(&self.state.current_path);
        }
        if self.view.is_memory_only()
            && self.view.major_mode().generator().is_none()
            && let Some(runtime) = self.state.runtime
        {
            saved.target = super::super::mark_ring::ReturnTarget::Retained(runtime.buffer);
        }
        saved
    }
    fn clone_view(&self, reference: WindowRef, width: usize, height: usize) -> Buffer {
        match &self.view {
            Buffer::Document(doc) => {
                let mut app = doc.app.attached_view(width, height, None);
                app.frame_id = reference.frame;
                app.window_id = reference.window;
                Buffer::Document(Box::new(DocumentBuffer::new(
                    app,
                    doc.app.buffer.prepared_document().clone(),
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
    /// The view retained for the window's previous interpretation.
    #[cfg(test)]
    pub(in crate::tui) fn alternate_view(&self) -> Option<&Buffer> {
        self.parked.as_ref().map(|parked| &parked.view)
    }

    /// This window's views show its own spelling of its buffer.
    pub(super) fn bind_visit(&mut self) {
        if self.state.selected_id.is_none() || self.state.current_revision.is_some() {
            return;
        }
        self.view.visit_as(&self.state.current_path);
        if let Some(parked) = &mut self.parked {
            parked.view.visit_as(&self.state.current_path);
        }
    }
    pub(super) fn take_parked_view(&mut self) -> Option<Buffer> {
        self.parked.take().map(|parked| parked.view)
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
                self.app.buffer.prepared_document().clone(),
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
        if reference == self.selected {
            self.primary.runtime = Some(runtime);
            return Ok(());
        }
        let attachment = self.store.attach_window(runtime)?;
        self.optional_dirty |= super::super::frame_state::FILE_SUBSCRIPTION_DIRTY;
        let view = self.build_window_view(reference, width, height);
        self.attached_windows.insert(
            reference,
            AttachedWindow {
                state: WindowState {
                    selected_id: Some(runtime.buffer),
                    runtime: Some(runtime),
                    current_path: self.current_path.clone(),
                    current_revision: self.current_revision.clone(),
                    ..WindowState::default()
                },
                attachment,
                view,
                parked: None,
                owner: None,
            },
        );
        Ok(())
    }
    pub(super) fn reuse_attached_buffer(&mut self, key: &BufferKey) -> Option<OwnedBuffer> {
        let id = self.visited_buffer(key)?;
        let store = &self.store;
        let reference = *self
            .attached_windows
            .iter()
            .find(|(_, window)| {
                window.state.selected_id == Some(id) && store.window_applicable(&window.attachment)
            })?
            .0;
        self.reuse_attached_view(reference, id, None)
    }

    /// Find a live displayed resource in this frame without cloning its key.
    /// The selected window wins when several windows show the same resource.
    pub(in crate::tui) fn window_showing_resource(
        &self,
        path: &std::path::Path,
        revision: Option<&str>,
    ) -> Option<WindowRef> {
        let id = self.visit_owner(path, revision)?;
        if self.selected_id == Some(id) {
            return Some(self.selected);
        }
        self.attached_windows
            .iter()
            .filter(|(reference, window)| {
                reference.frame == self.selected.frame
                    && self.store.window_applicable(&window.attachment)
                    && window.state.selected_id == Some(id)
            })
            .map(|(reference, _)| *reference)
            .min_by_key(|reference| reference.window.slot())
    }

    /// Reuse the exact origin window's prepared interpretation, even if
    /// another buffer with the same path and revision has become canonical.
    pub(in crate::tui) fn reuse_parked_document(
        &mut self,
        reference: WindowRef,
        key: &BufferKey,
        prepared: &OutlineDocument,
    ) -> Option<OwnedBuffer> {
        let window = self.attached_windows.get(&reference)?;
        let id = window.state.selected_id?;
        let resource = self.store.resource_snapshot(id)?;
        (resource.0 == key.0
            && resource.1 == key.1
            && self.store.window_applicable(&window.attachment))
        .then_some(())?;
        self.reuse_attached_view(reference, id, Some(prepared))
    }

    pub(super) fn reuse_attached_view(
        &mut self,
        reference: WindowRef,
        id: BufferId,
        prepared: Option<&OutlineDocument>,
    ) -> Option<OwnedBuffer> {
        let (width, height, selected) = (self.app.width, self.app.height, self.selected);
        let window = self.attached_windows.get_mut(&reference)?;
        if window.state.selected_id != Some(id)
            || !self.store.window_applicable(&window.attachment)
            || prepared.is_some_and(|prepared| match &window.view {
                Buffer::Document(document) => !document
                    .app
                    .buffer
                    .prepared_document()
                    .shares_prepared(prepared),
                Buffer::Source(_) => true,
            })
        {
            return None;
        }
        let payload = window.clone_view(selected, width, height);
        if let Some(owner) = window.owner.take() {
            // The provider moves to the selected window; the parked window
            // keeps its own view as an attachment.
            return Some(Provider::join(owner, payload));
        }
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
        self.adopt_orphaned_windows(runtime);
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
                owner: None,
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
        self.attached_window_with_selections(reference)
            .map(|(window, _)| window)
    }

    /// The attached window `reference` and the session's selections as its
    /// listing shows them ([`WindowState::selections`]).
    pub(in crate::tui) fn attached_window_with_selections(
        &mut self,
        reference: WindowRef,
    ) -> Result<
        (
            &mut AttachedWindow,
            Option<&mut super::super::selection::SelectionSession>,
        ),
        IdentityError,
    > {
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
        let selections = window.state.selections(&mut self.selections);
        Ok((window, selections))
    }
}

impl Navigation {
    pub(super) fn take_reload_windows(
        &mut self,
        peers: &[reload::PreparedWindow],
    ) -> rustc_hash::FxHashMap<WindowRef, AttachedWindow> {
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
        old: rustc_hash::FxHashMap<WindowRef, AttachedWindow>,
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
            let mut previous_view = previous.view;
            view.keep_link_preview_from(&mut previous_view);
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
                    owner: None,
                },
            );
        }
    }
}

/// Live content windows: the selected window's state is in the live fields;
/// every other window is parked here and exchanged on selection.
impl Navigation {
    /// Borrow one applicable peer for the current frame pass.
    pub(in crate::tui) fn parked_window(&self, reference: WindowRef) -> Option<&AttachedWindow> {
        self.attached_windows
            .get(&reference)
            .filter(|window| self.store.window_applicable(&window.attachment))
    }

    /// The applicable interpretation attached to a parked window.
    pub(in crate::tui) fn parked_runtime(
        &self,
        reference: WindowRef,
    ) -> Option<super::super::buffer_store::RuntimeId> {
        self.parked_window(reference).map(AttachedWindow::runtime)
    }

    /// A parked window's view, read without refreshing its buffer state.
    pub(in crate::tui) fn parked_view(&self, reference: WindowRef) -> Option<&Buffer> {
        self.parked_window(reference).map(|window| &window.view)
    }

    /// A parked window's view, reconciled with its buffer's shared state.
    pub(in crate::tui) fn parked_view_mut(&mut self, reference: WindowRef) -> Option<&mut Buffer> {
        self.attached_window_mut(reference)
            .ok()
            .map(|window| &mut window.view)
    }

    /// Entry capability and provider identity belong to the attached window.
    pub(in crate::tui) fn parked_entry_window(
        &mut self,
        reference: WindowRef,
    ) -> Option<(
        super::super::buffer_store::RuntimeId,
        &'static pere_core::mode::MajorMode,
        &mut super::super::entry_view::EntryWindow,
    )> {
        let window = self.attached_window_mut(reference).ok()?;
        let runtime = window.attachment.runtime();
        let mode = window.view.major_mode();
        let entries = window.view.entry_window()?;
        Some((runtime, mode, entries))
    }

    /// Temporarily leases a parked entry host while its preview admits a provider.
    /// The attached window retains its identity, viewport and focus throughout.
    pub(in crate::tui) fn with_parked_entry_window<T>(
        &mut self,
        reference: WindowRef,
        action: impl FnOnce(&mut Self, &mut super::super::entry_view::EntryWindow) -> T,
    ) -> Option<T> {
        self.attached_window_mut(reference).ok()?;
        let mut window = self.attached_windows.remove(&reference)?;
        let result = window
            .view
            .entry_window()
            .map(|entries| action(self, entries));
        self.attached_windows.insert(reference, window);
        result
    }

    /// Prove a companion click before changing focus. This leases the parked
    /// host only for the shared preview engine's painted-cell lookup; the
    /// press is replayed after that host becomes selected.
    pub(in crate::tui) fn parked_link_preview_point(
        &mut self,
        reference: WindowRef,
        owner: super::super::buffer_store::BufferId,
        command: super::super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> std::io::Result<bool> {
        if self.attached_window_mut(reference).is_err() {
            return Ok(false);
        }
        let Some(mut window) = self.attached_windows.remove(&reference) else {
            return Ok(false);
        };
        let result =
            match &mut window.view {
                Buffer::Document(document) => document.app.link_preview.as_mut().map(|companion| {
                    companion.proves_point(self, owner, command, row, column, serial)
                }),
                Buffer::Source(_) => None,
            };
        self.attached_windows.insert(reference, window);
        result.unwrap_or(Ok(false))
    }

    /// The buffer a parked window shows.
    pub(super) fn parked_key(&self, window: &AttachedWindow) -> Option<BufferKey> {
        self.store.resource_snapshot(window.state.selected_id?)?;
        Some((
            window.state.current_path.clone(),
            window.state.current_revision.clone(),
        ))
    }

    /// Open `reference` as a new window showing the selected buffer at the
    /// selected window's point and viewport, with a copy of its history. The
    /// buffer's source, parse and syntax data are shared, not copied.
    pub(in crate::tui) fn split_window(
        &mut self,
        reference: WindowRef,
        width: usize,
        height: usize,
    ) -> bool {
        if !self.permits_split() || self.attach_window(reference, width, height).is_err() {
            return false;
        }
        let mark = self.location();
        let (file_history, window_buffers) =
            (self.file_history.clone(), self.window_buffers.clone());
        let window = self
            .attached_windows
            .get_mut(&reference)
            .expect("attached above");
        window.restore(&mark);
        window.state.file_history = file_history;
        window.state.window_buffers = window_buffers;
        true
    }

    /// The selected window's view, leaving a placeholder.
    fn take_facade(&mut self) -> Buffer {
        if let Some(view) = self.source_view.take() {
            return Buffer::Source(Box::new(view));
        }
        let placeholder = App::placeholder(
            &self.current_path,
            self.app.width,
            self.app.height,
            &self.registry.modes,
        );
        Buffer::Document(Box::new(DocumentBuffer {
            theme_stage_generation: (self.stage_rx.is_some()
                && self.app.theme_generation != crate::faces::generation())
            .then_some(crate::faces::generation()),
            app: std::mem::replace(&mut self.app, placeholder),
            source: self.switched_source.take(),
            stage_rx: self.stage_rx.take(),
            partial_zoom: std::mem::take(&mut self.partial_zoom),
            fold_return: self.fold_return.take(),
        }))
    }

    /// Put a view of the displayed interpretation in the selected window.
    fn put_facade(&mut self, view: Buffer) {
        match view {
            Buffer::Document(document) => {
                self.app = document.app;
                self.switched_source = document.source;
                self.stage_rx = document.stage_rx;
                self.partial_zoom = document.partial_zoom;
                self.fold_return = document.fold_return;
                self.source_view = None;
            }
            Buffer::Source(view) => {
                self.app = App::placeholder(
                    &self.current_path,
                    self.app.width,
                    self.app.height,
                    &self.registry.modes,
                );
                self.switched_source = None;
                self.stage_rx = None;
                self.partial_zoom = false;
                self.fold_return = None;
                self.source_view = Some(*view);
            }
        }
        self.refresh_buffer_state();
    }

    /// Make parked window `target` the selected window, parking the selected
    /// one with its own view. Each window keeps its view: only the buffer's
    /// provider moves. Refused while the selected view waits for a stage.
    pub(in crate::tui) fn select_parked(&mut self, target: WindowRef) -> bool {
        let Some(window) = self.attached_windows.get(&target) else {
            return false;
        };
        if self.stage_rx.is_some() || self.shows_transient() {
            return false;
        }
        let left = self.selected;
        if window.state.selected_id.is_some() && window.state.selected_id == self.selected_id {
            let mut window = self.attached_windows.remove(&target).unwrap();
            let facade = self.take_facade();
            let view = std::mem::replace(&mut window.view, facade);
            self.put_facade(view);
            std::mem::swap(&mut self.primary, &mut window.state);
            self.attached_windows.insert(left, window);
            self.selected = target;
            return true;
        }
        let Some(target_key) = self.parked_key(window) else {
            return false;
        };
        let Some(runtime) = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
        else {
            return false;
        };
        let Ok(attachment) = self.store.attach_window(runtime) else {
            return false;
        };
        // A parked attachment's provider is buried or held by no window:
        // take it the way any switch to that buffer would.
        let reused = if self.attached_windows[&target].owner.is_none() {
            match self.reuse(&target_key) {
                Some(provider) => Some(provider),
                None => return false,
            }
        } else {
            None
        };
        let Some((_, owned)) = self.take_shown_with_runtime(true) else {
            return false;
        };
        let (identity, payload) = owned.split();
        let mut window = self.attached_windows.remove(&target).unwrap();
        let state = std::mem::replace(&mut self.primary, window.state);
        // The target's view is installed as the selected window's.
        self.selected = target;
        match (window.owner.take(), reused) {
            (Some(owner), _) => self.show(target_key, Provider::join(owner, window.view)),
            (None, Some(provider)) => {
                self.show(target_key, provider);
                if self.shares_displayed_authorities(&window.view) {
                    drop(self.take_facade());
                    self.put_facade(window.view);
                } else {
                    let mark = AttachedWindow::view_location(&window.view);
                    self.window_mut().restore_on_mark(&mark);
                }
            }
            (None, None) => unreachable!("reused above"),
        }
        self.attached_windows.insert(
            left,
            AttachedWindow {
                state,
                attachment,
                view: payload,
                parked: None,
                owner: Some(identity),
            },
        );
        self.selected = target;
        true
    }

    /// Release a temporary departing view. Its unique provider moves to a live
    /// peer when one exists; the peer retains its independent query and viewport.
    pub(super) fn close_departed(&mut self, key: BufferKey, provider: OwnedBuffer) {
        let runtime = provider.runtime();
        let (identity, payload) = provider.split();
        if let Some(peer) = self
            .attached_windows
            .values_mut()
            .find(|window| runtime.is_some() && window.state.runtime == runtime)
        {
            debug_assert!(peer.owner.is_none());
            peer.owner = Some(identity);
        } else {
            drop(identity);
        }
        drop(payload);
        // Reconcile disposed leases now so the last owner releases the registry's
        // resource snapshot too. A live attached peer keeps its lease applicable.
        if let Some(runtime) = runtime {
            let _ = self.store.validate(runtime);
        }
        self.file_history.retain(|entry| !marks_key(entry, &key));
        self.window_buffers.forget(&key);
    }

    /// Delete parked window `reference`. A buffer whose provider it held is
    /// buried, so it stays loaded, or killed when `kill` and no other window
    /// shows it.
    pub(in crate::tui) fn delete_parked(&mut self, reference: WindowRef, kill: bool) -> bool {
        let Some(mut window) = self.attached_windows.remove(&reference) else {
            return false;
        };
        self.optional_dirty |= super::super::frame_state::FILE_SUBSCRIPTION_DIRTY;
        let key = self.parked_key(&window);
        let id = window.state.selected_id;
        let shown = id.is_some()
            && (self.selected_id == id
                || self
                    .attached_windows
                    .values()
                    .any(|other| other.state.selected_id == id));
        if let (Some(key), Some(owner)) = (key.clone(), window.owner.take()) {
            if window.view.major_mode().closes_on_departure() {
                // Reconcile only after this window releases its attachment;
                // otherwise its dispose witness keeps the dead resource alive.
                drop(window.attachment);
                drop(window.parked);
                self.close_departed(key, Provider::join(owner, window.view));
                return true;
            }
            if !(kill && !shown) {
                self.buffers.bury(key, Provider::join(owner, window.view));
                self.release_unloaded_marks();
                return true;
            }
        }
        if kill
            && !shown
            && let Some(key) = key
        {
            self.forget_killed_buffer(&key);
        }
        if kill {
            let mut view = window.view;
            view.cancel_for_retirement();
            self.disposal.pending().views.push(view);
            if let Some(parked) = window.parked.take() {
                let mut view = parked.view;
                view.cancel_for_retirement();
                self.disposal.pending().views.push(view);
            }
        }
        self.release_unloaded_marks();
        true
    }

    /// Windows whose buffer was killed show the buffer now displayed, at
    /// their own remembered place in it when they have one.
    fn adopt_orphaned_windows(&mut self, runtime: RuntimeId) {
        let orphans: Vec<_> = self
            .attached_windows
            .iter()
            .filter(|(_, window)| {
                window
                    .state
                    .selected_id
                    .is_none_or(|id| self.store.resource_snapshot(id).is_none())
            })
            .map(|(reference, _)| *reference)
            .collect();
        if orphans.is_empty() {
            return;
        }
        let key = self.key();
        for reference in orphans {
            let Ok(attachment) = self.store.attach_window(runtime) else {
                continue;
            };
            let mut window = self.attached_windows.remove(&reference).unwrap();
            let (width, height) = window.fitted();
            let replacement = self.build_window_view(reference, width, height);
            let mut old = std::mem::replace(&mut window.view, replacement);
            old.cancel_for_retirement();
            self.disposal.pending().views.push(old);
            if let Some(parked) = window.parked.take() {
                let mut view = parked.view;
                view.cancel_for_retirement();
                self.disposal.pending().views.push(view);
            }
            window.attachment = attachment;
            window.owner = None;
            window.state.selected_id = Some(runtime.buffer);
            window.state.runtime = Some(runtime);
            (window.state.current_path, window.state.current_revision) = key.clone();
            let remembered = window
                .state
                .file_history
                .iter()
                .rev()
                .find(|entry| marks_key(entry, &key))
                .cloned()
                .unwrap_or_else(|| self.location());
            window.restore(&remembered);
            self.attached_windows.insert(reference, window);
        }
    }

    /// Whether `q` has a buffer to show in place of the one it kills.
    pub(in crate::tui) fn has_kill_replacement(&self) -> bool {
        let here = self.key();
        self.window_buffers
            .iter()
            .any(|entry| !marks_key(entry, &here) && self.return_target_live(entry))
    }
}

impl AttachedWindow {
    pub(super) fn view_location(view: &Buffer) -> FileMark {
        match view {
            Buffer::Document(doc) => file_location(
                &doc.app,
                None,
                doc.app.buffer.path(),
                doc.app.buffer.resource().revision.as_deref(),
            ),
            Buffer::Source(view) => {
                let (path, revision) = view.mark_key();
                FileMark::source(&path, revision.as_deref(), view.mark())
            }
        }
    }
}
