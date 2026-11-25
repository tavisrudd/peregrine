//! Passive link selection over the shared preview engine and frame policy.
use super::{
    App, Navigation,
    buffer::{CommandEffects, LineLinks, PreviewLink, SelectedLink},
    canvas::{Canvas, Rect},
    motion::PointMotion,
    preview::{AuxiliaryPreview, PreviewOptions, PreviewReadiness, Target},
    window::{FrameLayout, LinkPreviewSpace},
};
use crate::document::OutlineDocument;
use crate::{
    document::prepared_text::{PreparedPosition, PreparedRevision},
    position::Snapshot,
};
use std::{collections::VecDeque, io, time::Duration};

pub(super) mod target;

/// Window-local intent. The preview engine owns its provisional interpretation,
/// requests and publication; this owner supplies only selection and placement.
pub(super) struct Companion {
    preview: AuxiliaryPreview,
    /// Last host overlay observed by the paint revision. Retain its identity
    /// across replacement so an allocator cannot recycle it before comparison.
    host_selection: Option<std::sync::Arc<super::prepared_action::Selection>>,
    explicit: bool,
    revision: Option<PreparedRevision>,
    offset: Option<LinkKey>,
    selected: Option<Target>,
    /// The selected passive link, for asking again by label when a new
    /// revision arrives while point is on no link.
    selected_link: Option<SelectedLabel>,
    generation: u64,
    visible: bool,
    above: bool,
    requests: VecDeque<CachedTarget>,
    anchor: Option<PreparedPosition>,
    surface: (usize, usize),
    layout_epoch: Option<LayoutEpoch>,
    hover: Option<(usize, usize, usize)>,
    hover_pending: bool,
    retained_hover: Option<RetainedLink>,
    hover_owner: Option<(
        PreparedRevision,
        (usize, usize, usize),
        crate::event_trace::DeferredOwner,
    )>,
    cursor_selected: bool,
    hover_retention_armed: bool,
    point_row: usize,
    motion_epochs: (u64, u64),
    /// The event that released the next load: the last point movement before
    /// it, or the command that opened the companion. One load can follow many
    /// coalesced moves; the latest owns it, as its frame does.
    owner: Option<crate::event_trace::DeferredOwner>,
}
/// What identifies the displayed link a selection came from: its prepared
/// offset and kind, plus the target text when the link owns it (a tree or
/// header link, whose text no range names). A card ID is identified by its
/// own bytes like any source link. Comparing a key with a fact allocates
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LinkKey {
    offset: usize,
    anchor: bool,
    card: bool,
    owned: Option<std::sync::Arc<str>>,
}
impl LinkKey {
    fn of(fact: &PreviewLink<'_>) -> Self {
        Self {
            offset: fact.prepared_offset,
            anchor: fact.anchor,
            card: fact.card,
            owned: fact.owned.then(|| fact.target.into()),
        }
    }
    fn matches(&self, fact: &PreviewLink<'_>) -> bool {
        self.offset == fact.prepared_offset
            && self.anchor == fact.anchor
            && self.card == fact.card
            && match &self.owned {
                Some(target) => fact.owned && **target == *fact.target,
                None => !fact.owned,
            }
    }
}
/// A link fact backed by the companion's prepared revision. It carries no
/// viewport coordinates, so rewrapping cannot turn it into another link.
/// A source link is re-read from its range; an owned link keeps its text.
#[derive(Clone)]
struct RetainedLink {
    offset: usize,
    len: usize,
    anchor: bool,
    card: bool,
    owned: Option<std::sync::Arc<str>>,
    minimum_columns: usize,
}
impl RetainedLink {
    fn from_fact(fact: PreviewLink<'_>) -> Self {
        Self {
            offset: fact.prepared_offset,
            len: fact.target.len(),
            anchor: fact.anchor,
            card: fact.card,
            owned: fact.owned.then(|| fact.target.into()),
            minimum_columns: fact.minimum_columns,
        }
    }
    /// Whether `fact` is the link this retains; allocates nothing.
    fn is(&self, fact: &PreviewLink<'_>) -> bool {
        self.offset == fact.prepared_offset
            && self.anchor == fact.anchor
            && self.card == fact.card
            && match &self.owned {
                Some(target) => fact.owned && **target == *fact.target,
                None => !fact.owned && self.len == fact.target.len(),
            }
    }
    /// Refreshes the placement facts of the same link, keeping its target.
    fn refresh(&mut self, fact: &PreviewLink<'_>) {
        self.minimum_columns = fact.minimum_columns;
    }
    fn fact<'a>(&'a self, app: &'a App) -> Option<PreviewLink<'a>> {
        let target = match &self.owned {
            Some(target) => &**target,
            // The prepared text, so a card ID in the buffer's generated
            // text (past the window's section) reads as one in the file's.
            None => app
                .buffer
                .prepared_document()
                .prepared_text()
                .get(self.offset..self.offset.checked_add(self.len)?)?,
        };
        Some(PreviewLink {
            target,
            anchor: self.anchor,
            card: self.card,
            owned: self.owned.is_some(),
            minimum_columns: self.minimum_columns,
            prepared_offset: self.offset,
        })
    }
}
/// A selected link by its label, with where it was drawn. A new revision
/// finds the same link again by its full target text among the drawn links,
/// so it resolves in its own context (base directory, included member).
#[derive(Clone)]
struct SelectedLabel {
    anchor: bool,
    card: bool,
    /// The target text the link is followed by: `#name` for an anchor, the
    /// card file for a card ID ([`crate::render::card_link_target`]).
    label: String,
    /// The drawn target text: the label without an anchor's `#`, or the
    /// card ID itself.
    drawn: String,
    offset: usize,
}
impl SelectedLabel {
    fn of(fact: &PreviewLink<'_>) -> Self {
        Self {
            anchor: fact.anchor,
            card: fact.card,
            label: if fact.anchor {
                format!("#{}", fact.target)
            } else if fact.card {
                crate::render::card_link_target(fact.target)
            } else {
                fact.target.to_owned()
            },
            drawn: fact.target.to_owned(),
            offset: fact.prepared_offset,
        }
    }
    /// The prepared offset of the drawn link in `app` with this link's kind
    /// and whole target text, the occurrence nearest its old offset. None
    /// when the new revision no longer draws it.
    fn locate(&self, app: &App) -> Option<usize> {
        app.view
            .links()
            .iter()
            .filter(|hit| {
                hit.drawn.anchor == self.anchor
                    && hit.drawn.card == self.card
                    && app.view.drawn_target_str(hit.drawn, &app.source) == Some(&self.drawn)
            })
            .filter_map(|hit| app.source_byte_base.checked_add(hit.drawn.target.0))
            .min_by_key(|offset| offset.abs_diff(self.offset))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutEpoch {
    folds: u64,
    scope: Option<usize>,
    source_start: usize,
    source_len: usize,
    tree_shown: bool,
    tree_focused: bool,
    tree_share: Option<super::window::TreeShare>,
}
struct CachedTarget {
    resolved_target: Result<crate::file_link::LinkTarget, String>,
    origin: Option<std::sync::Arc<Snapshot>>,
    target_text: String,
    target: Target,
}
impl Companion {
    #[cfg(test)]
    pub(super) fn preview_for_test(&mut self) -> &mut AuxiliaryPreview {
        &mut self.preview
    }
    pub(super) fn action_selection(
        &self,
    ) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        (self.explicit && self.visible)
            .then(|| self.preview.action_selection())
            .flatten()
    }
    fn host_selection_changed(&mut self) -> bool {
        let current = self.action_selection();
        let same = match (&self.host_selection, current) {
            (None, None) => true,
            (Some(previous), Some(current)) => std::sync::Arc::ptr_eq(previous, current),
            _ => false,
        };
        if same {
            return false;
        }
        self.host_selection = current.cloned();
        true
    }

    pub(super) fn set_registry(
        &mut self,
        registry: std::sync::Arc<super::keymap::registry::Registry>,
    ) {
        self.preview.set_registry(registry);
    }

    pub(super) fn set_source_layout(&mut self, defaults: super::line_wrap::Defaults) {
        self.preview.set_source_layout(defaults);
    }

    pub(super) fn record_hover(
        &mut self,
        span: Option<(usize, usize, usize)>,
        revision: PreparedRevision,
    ) {
        self.hover_owner =
            span.map(|span| (revision, span, crate::event_trace::DeferredOwner::current()));
    }

    fn new() -> Self {
        let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
        preview.set_readiness(PreviewReadiness::Asynchronous);
        Self {
            preview,
            host_selection: None,
            explicit: false,
            revision: None,
            offset: None,
            selected: None,
            selected_link: None,
            generation: 0,
            visible: false,
            above: false,
            requests: VecDeque::new(),
            anchor: None,
            surface: (0, 0),
            layout_epoch: None,
            hover: None,
            hover_pending: false,
            retained_hover: None,
            hover_owner: None,
            cursor_selected: false,
            hover_retention_armed: false,
            point_row: 0,
            motion_epochs: (0, 0),
            owner: None,
        }
    }
    fn update(
        &mut self,
        document: &OutlineDocument,
        fact: Option<PreviewLink<'_>>,
        locate: impl FnOnce(&SelectedLabel) -> Option<usize>,
        (path, resource_revision): (&std::path::Path, &Option<String>),
        rect: Option<Rect>,
        interval: Duration,
    ) -> bool {
        let same_link = match (&self.offset, &fact) {
            (None, None) => true,
            (Some(key), Some(fact)) => key.matches(fact),
            _ => false,
        };
        let revision = document.revision();
        // A request is resolved from the window's spelling, so a window that
        // now visits the file by another one asks again.
        let visit_changed = self
            .selected
            .as_ref()
            .is_some_and(|target| target.key.0.as_os_str() != path.as_os_str());
        let revision_changed = self.revision.as_ref() != Some(&revision);
        let changed = !same_link || visit_changed || revision_changed;
        if changed {
            self.offset = fact.as_ref().map(LinkKey::of);
            // Cached requests resolve against the old preparation.
            if revision_changed {
                self.requests.clear();
            }
            self.revision = Some(revision);
            let link = match fact {
                Some(fact) => Some((SelectedLabel::of(&fact), Some(fact.prepared_offset))),
                // Without a link at point the last selection stays shown, as
                // on an unlinked row. A new revision or visit asks for it
                // again where the new revision draws it; the shown preview
                // stays until the replacement is ready (no loading state),
                // and stays as it is when the link is no longer drawn.
                None if revision_changed || visit_changed => {
                    self.selected_link.clone().and_then(|selected| {
                        let offset = locate(&selected)?;
                        Some((selected, Some(offset)))
                    })
                }
                None => None,
            };
            if let Some((selected, prepared_offset)) = link {
                let target =
                    self.request_link(document, selected, prepared_offset, path, resource_revision);
                self.selected = Some(target);
            }
        }
        self.update_placement(rect, interval, changed)
    }
    /// The target for `label`, from the cached requests of this revision or
    /// a new request; it becomes the selected link.
    fn request_link(
        &mut self,
        document: &OutlineDocument,
        selected: SelectedLabel,
        prepared_offset: Option<usize>,
        path: &std::path::Path,
        resource_revision: &Option<String>,
    ) -> Target {
        let label = &selected.label;
        let origin = prepared_offset
            .and_then(|offset| document.origins().resolve(offset))
            .map(|origin| origin.source);
        let resolved_target = document.link_target(prepared_offset, label);
        let cached = self
            .requests
            .iter()
            .find(|cached| {
                cached.resolved_target == resolved_target
                    && cached.target_text == *label
                    && cached.target.key.0.as_os_str() == path.as_os_str()
                    && match (&cached.origin, &origin) {
                        (Some(a), Some(b)) => {
                            a.path == b.path && std::sync::Arc::ptr_eq(&a.resource, &b.resource)
                        }
                        (None, None) => true,
                        _ => false,
                    }
            })
            .map(|cached| cached.target.clone());
        let target = match cached {
            Some(target) => target,
            None => {
                self.generation = self.generation.wrapping_add(1);
                let target = target::request_resolved(
                    document.clone(),
                    SelectedLink {
                        anchor: selected.anchor,
                        target: label.clone(),
                        prepared_offset,
                    },
                    (path.to_owned(), resource_revision.clone()),
                    self.generation,
                    resolved_target.clone(),
                );
                if self.requests.len() == 4 {
                    self.requests.pop_front();
                }
                self.requests.push_back(CachedTarget {
                    resolved_target,
                    origin,
                    target_text: label.clone(),
                    target: target.clone(),
                });
                target
            }
        };
        self.selected_link = Some(selected);
        target
    }
    fn allocation(rect: Rect, above: bool, below: bool) -> super::window::AuxiliaryAllocation {
        if below {
            return super::window::AuxiliaryAllocation::boxed(rect, false, false);
        }
        if above {
            super::window::AuxiliaryAllocation::content_only(rect, true)
        } else {
            super::window::AuxiliaryAllocation::beside(rect, true)
        }
    }
    fn update_placement(&mut self, rect: Option<Rect>, interval: Duration, changed: bool) -> bool {
        let visible = rect.is_some();
        let visibility_changed = self.visible != visible;
        if !visible && self.visible {
            self.preview.suspend();
        }
        self.visible = visible;
        if let (Some(rect), Some(target)) = (rect, self.selected.as_ref()) {
            let allocation = Self::allocation(rect, self.above, self.explicit);
            self.preview.set_frame_interval(interval);
            if changed || visibility_changed {
                // The poll turn has no event of its own; the load and its
                // worker task belong to the event that released it.
                let _owner = self.owner.take().unwrap_or_default().enter();
                self.preview.select_in(target.clone(), allocation);
            } else {
                self.preview.resize_in(allocation);
            }
        }
        changed | visibility_changed | (visible && self.preview.poll())
    }
    pub(super) fn waiting(&self) -> bool {
        self.visible && self.preview.interaction_waiting()
    }
    pub(super) fn holding_frame(&self) -> bool {
        self.visible && self.preview.holding_frame()
    }
    fn suspend(&mut self) {
        self.preview.suspend();
        self.visible = false;
    }
    pub(super) fn draw(
        &mut self,
        canvas: &mut Canvas,
        owner: FrameLayout,
        rect: Rect,
    ) -> io::Result<()> {
        self.preview.draw_allocated(
            canvas,
            owner,
            Self::allocation(rect, rect.y < owner.rects.body.y, owner.preview_below()),
        )
    }
    fn provider_layout(owner: FrameLayout, rect: Rect) -> FrameLayout {
        Self::allocation(rect, rect.y < owner.rects.body.y, owner.preview_below()).layout(owner)
    }
    pub(super) fn contains_body(owner: FrameLayout, row: usize, column: usize) -> bool {
        let Some(rect) = owner.link_preview else {
            return false;
        };
        let body = Self::provider_layout(owner, rect).rects.body;
        column.checked_sub(body.x).is_some_and(|x| x < body.width)
            && row.checked_sub(body.y).is_some_and(|y| y < body.height)
    }
    pub(super) fn stage_paint(
        &mut self,
        owner: super::buffer_store::BufferId,
        layout: FrameLayout,
    ) {
        self.preview.discard_staged_paint();
        if let Some(rect) = layout
            .link_preview
            .filter(|_| self.visible && self.preview.error().is_none())
        {
            self.preview.stage_allocated(
                owner,
                layout,
                Self::allocation(rect, rect.y < layout.rects.body.y, layout.preview_below()),
            );
        }
    }
    pub(super) fn commit_paint_at(&mut self, serial: Option<u64>, at: Option<std::time::Instant>) {
        self.preview.commit_paint_at(serial, at);
    }
    #[cfg(test)]
    pub(super) fn commit_paint(&mut self, serial: Option<u64>) {
        self.commit_paint_at(serial, None);
    }
    pub(super) fn hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        (self.visible && self.preview.error().is_none())
            .then(|| self.preview.hover_title())
            .flatten()
    }
    pub(super) fn hover(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        serial: Option<u64>,
    ) -> bool {
        self.visible && self.preview.hover(mouse, serial)
    }
    pub(super) fn scroll(
        &mut self,
        owner: super::buffer_store::BufferId,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<()> {
        self.preview.scroll(owner, command, row, column, serial)
    }
    pub(super) fn proves_point(
        &mut self,
        nav: &mut Navigation,
        owner: super::buffer_store::BufferId,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<bool> {
        if self.preview.painted_owner() != Some(owner) {
            return Ok(false);
        }
        Ok(self
            .preview
            .pointer_mark(nav, command, row, column, serial)?
            .is_some())
    }
}
impl Navigation {
    pub(super) fn inspect_link_preview_action(
        &mut self,
        owner: super::buffer_store::BufferId,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<bool> {
        let Some(mut companion) = self.app.link_preview.take() else {
            return Ok(false);
        };
        let action = if companion.preview.painted_owner() == Some(owner) {
            companion
                .preview
                .prepared_action_at(self, row, column, serial)?
        } else {
            None
        };
        self.app.link_preview = Some(companion);
        if let Some(action) = action {
            self.app.show_prepared_action(action);
            return Ok(true);
        }
        Ok(false)
    }
    /// The companion owns intent; the shared preview engine proves the click,
    /// lands its provider at that source cell and hands it to normal history.
    pub(super) fn open_link_preview_point(
        &mut self,
        owner: super::buffer_store::BufferId,
        command: super::keymap::Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
        size: (usize, usize),
    ) -> io::Result<bool> {
        let Some(mut companion) = self.app.link_preview.take() else {
            return Ok(false);
        };
        let picked = if companion.preview.painted_owner() == Some(owner) {
            companion
                .preview
                .pointer(self, command, row, column, serial, size)
        } else {
            Ok(None)
        };
        if picked.as_ref().is_ok_and(Option::is_some) {
            // The provider left the pane. Force selection again if history
            // returns to this window with the same link still at point.
            companion.offset = None;
            // Explicit intents do not derive selection from an offset. Their
            // transferred provider must also be selected again after return.
            companion.visible = false;
        }
        self.app.link_preview = Some(companion);
        let Some((_, buffer)) = picked? else {
            return Ok(false);
        };
        // Link preparation starts with the host as its provisional request
        // key; use the provider's resolved physical identity for handoff.
        let key = target::loaded_key(buffer.payload());
        if key == self.key() {
            // A same-file preview is a separate interpretation of this
            // buffer. Land the proved mark in the current window so its folds
            // and companion survive, and record an ordinary link jump for b.
            let mark = buffer.view().preview_location(&key);
            let before = self.app.current_mark();
            if !self.window_mut().land_on_mark(&mark) {
                return Ok(false);
            }
            self.app.push_mark_if_point_changed(before);
            return Ok(true);
        }
        Ok(self.accept_picked(key, buffer))
    }
}
impl App {
    pub(super) fn arm_hover_preview(&mut self) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.hover_pending = true;
            companion.owner = Some(crate::event_trace::DeferredOwner::current());
        }
    }

    pub(super) fn take_hover_preview_pending(&mut self) -> bool {
        if !self
            .link_preview
            .as_ref()
            .is_some_and(|companion| companion.hover_pending)
        {
            return false;
        }
        if self.reflow_pending() || self.viewport_preview.is_some() {
            return false;
        }
        self.link_preview
            .as_mut()
            .is_some_and(|companion| std::mem::take(&mut companion.hover_pending))
    }

    pub(super) fn toggle_link_preview(&mut self) {
        if !self.supports_link_preview() {
            return;
        }
        if self.link_preview.is_some() {
            self.link_preview = None;
            self.link_preview_space = LinkPreviewSpace::Disabled;
        } else {
            let mut companion = Companion::new();
            if let Some(context) = &self.load_context {
                companion.set_registry(context.clone());
            }
            companion.set_source_layout(self.source_layout);
            // The enabling command owns the first load; earlier movement does not.
            companion.motion_epochs = self.cursor_visibility.motion_epochs();
            companion.owner = Some(crate::event_trace::DeferredOwner::current());
            self.link_preview = Some(Box::new(companion));
        }
    }
    /// Turn the link preview on for a buffer just made, when its major mode
    /// asks for it ([`crate::mode::LinkPreviewOnOpen`]).
    pub(super) fn open_mode_link_preview(&mut self) {
        if self.link_preview.is_none()
            && self
                .buffer
                .prepared_document()
                .mode()
                .get::<crate::mode::LinkPreviewOnOpen>()
                .is_some()
        {
            self.toggle_link_preview();
        }
    }
    /// A content reload hands the window's passive link preview from the
    /// view it replaces, when this replacement keeps the mode. On its next
    /// poll the companion sees the new revision, keeps its shown preview and
    /// requests the replacement (`decision-no-loading-states`). Inspection
    /// companions describe one prepared document and stay with it.
    pub(super) fn adopt_link_preview_from(&mut self, previous: &mut App) {
        if let Some(context) = &previous.load_context {
            self.configure_registry(context.clone());
        }
        let Some(mut companion) = previous
            .link_preview
            .take_if(|companion| !companion.explicit)
        else {
            return;
        };
        if self
            .link_preview
            .as_ref()
            .is_some_and(|companion| !companion.explicit)
        {
            if let Some(context) = &self.load_context {
                companion.set_registry(context.clone());
            }
            companion.set_source_layout(self.source_layout);
            self.link_preview = Some(companion);
        }
    }
    pub(super) fn explicit_preview(&self) -> bool {
        self.link_preview
            .as_ref()
            .is_some_and(|companion| companion.explicit)
    }
    pub(super) fn close_explicit_preview(&mut self) -> bool {
        if !self.explicit_preview() {
            return false;
        }
        self.link_preview = None;
        self.link_preview_space = LinkPreviewSpace::Disabled;
        true
    }
    pub(super) fn inspect_action_at(&mut self, byte: usize) -> bool {
        let Some(action) = self.prepared_action(byte) else {
            return false;
        };
        self.show_prepared_action(action);
        true
    }
    pub(super) fn inspect_action_at_point(&mut self) -> bool {
        let Some(byte) = self.exact_point().map(|point| point.byte()) else {
            return false;
        };
        self.inspect_action_at(byte)
    }
    pub(super) fn show_prepared_action(&mut self, action: super::prepared_action::Action) {
        self.action_preview_point = self.exact_point().cloned();
        let mut companion = self
            .link_preview
            .take()
            .unwrap_or_else(|| Box::new(Companion::new()));
        // Action inspection follows the host's point frame. Reuse the shared
        // async policy, preserving first-fill state across target changes.
        if companion.preview.readiness() != PreviewReadiness::Asynchronous {
            companion
                .preview
                .set_readiness(PreviewReadiness::Asynchronous);
        }
        if let Some(context) = &self.load_context {
            companion.set_registry(context.clone());
        }
        companion.explicit = true;
        companion.revision = Some(self.buffer.prepared_document().revision());
        companion.selected = Some(action.target());
        companion.selected_link = None;
        companion.visible = false;
        companion.owner = Some(crate::event_trace::DeferredOwner::current());
        self.link_preview_space = LinkPreviewSpace::Below;
        self.link_preview_covered = false;
        companion.set_source_layout(self.source_layout);
        if companion.host_selection_changed() {
            self.paint_revision = self.paint_revision.wrapping_add(1);
        }
        self.link_preview = Some(companion);
        self.keep_point_visible();
    }
    /// One selection observer for producer actions. It never prepares details
    /// or searches chart membership on the UI; the existing preview worker does.
    pub(super) fn follow_action_point(&mut self, covered: bool, desktop: bool) -> bool {
        if covered || !desktop || self.viewport_preview.is_some() || self.reflow_pending() {
            return false;
        }
        // Ordinary documents have no action producer and pay no point lookup.
        if self.buffer.prepared_document().actions().provider.is_none() {
            return false;
        }
        let point = self.exact_point();
        if point == self.action_preview_point.as_ref() {
            return false;
        }
        let byte = point.map(|point| point.byte());
        self.action_preview_point = point.cloned();
        let Some(action) = byte.and_then(|byte| self.prepared_action(byte)) else {
            // Keep the last details while crossing the gaps between chart cells.
            return false;
        };
        if !action.provider.preview_on_point(action.id) {
            return false;
        }
        let selected = self.link_preview.as_ref().and_then(|companion| {
            companion
                .selected
                .as_ref()?
                .preparation
                .as_ref()
                .map(|preparation| preparation.identity())
        });
        if selected == Some(action.identity()) {
            return false;
        }
        self.show_prepared_action(action);
        // Frame preparation has no event; the movement that reached this
        // action owns its details load.
        let owner = self.cursor_visibility.motion_owner();
        if let Some(companion) = self.link_preview.as_mut() {
            companion.owner = Some(owner);
        }
        true
    }

    #[cfg(test)]
    pub(super) fn inspection_waiting(&self) -> bool {
        self.link_preview.as_ref().is_some_and(|companion| {
            companion.explicit && companion.visible && companion.preview.waiting()
        })
    }

    #[cfg(test)]
    pub(super) fn settle_inspection_for_test(&mut self) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.preview.settle_for_test();
        }
    }

    /// Reallocate from the host's resolved header and shared frame rows, as
    /// composition does. Its natural layout can retain the pre-header pane.
    fn link_preview_layout(&self) -> FrameLayout {
        let layout = self.frame_layout();
        layout.sharing_rows(layout)
    }

    /// The spelling the selected link preview request resolves from.
    #[cfg(test)]
    pub(in crate::tui) fn link_preview_request_path(&self) -> Option<&std::path::Path> {
        let target = self.link_preview.as_ref()?.selected.as_ref()?;
        Some(&target.key.0)
    }

    pub(super) fn poll_link_preview(&mut self, covered: bool, interval: Duration) -> bool {
        let Some(mut companion) = self.link_preview.take() else {
            return false;
        };
        companion
            .preview
            .set_timing_owner(super::window::WindowRef {
                frame: self.frame_id,
                window: self.window_id,
            });
        if companion.explicit {
            if companion.revision.as_ref() != Some(&self.buffer.prepared_document().revision()) {
                self.link_preview_space = LinkPreviewSpace::Disabled;
                return true;
            }
            self.link_preview_covered = covered;
            self.link_preview_space = LinkPreviewSpace::Below;
            let layout = self.link_preview_layout();
            let changed = companion.update_placement(layout.link_preview, interval, false);
            let selection_changed = companion.host_selection_changed();
            if selection_changed {
                self.paint_revision = self.paint_revision.wrapping_add(1);
            }
            self.link_preview = Some(companion);
            return changed | selection_changed;
        }
        // Incomplete host projections do not establish absence of a link. Keep
        // the last settled intent while still updating cover and placement.
        if self.viewport_preview.is_some() || self.reflow_pending() {
            companion.hover_owner = None;
            let covered_changed = self.link_preview_covered != covered;
            self.link_preview_covered = covered;
            if companion.revision.as_ref() != Some(&self.buffer.prepared_document().revision()) {
                let was_visible = companion.visible;
                companion.retained_hover = None;
                companion.cursor_selected = false;
                companion.hover_retention_armed = false;
                companion.suspend();
                self.link_preview = Some(companion);
                return covered_changed | was_visible;
            }
            let layout = self.link_preview_layout();
            companion.above = layout
                .link_preview
                .is_some_and(|rect| rect.y < layout.rects.body.y);
            let changed = companion.update_placement(layout.link_preview, interval, false);
            self.link_preview = Some(companion);
            return covered_changed | changed;
        }
        companion.hover_pending = false;
        let previous_minimum = self.link_preview_min_columns;
        let layout_epoch = LayoutEpoch {
            folds: self.buffer.shared_state().layout_generation(),
            scope: self.narrowed_to,
            source_start: self.source_byte_base,
            source_len: self.source.len(),
            tree_shown: self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.state.shown),
            tree_focused: self.tree_only(),
            tree_share: self.tree_share,
        };
        let point = self.source_point().cloned();
        let revision = self.buffer.prepared_document().revision();
        let stable = point == companion.anchor
            && (self.width, self.height) == companion.surface
            && companion.revision.as_ref() == Some(&revision)
            && companion.layout_epoch == Some(layout_epoch);
        let new_hover = self.hovered_link.is_some()
            && self.hovered_link != companion.hover
            && self.preview_link(true).is_some();
        if !stable || new_hover {
            self.link_preview_min_columns = 40;
        }
        let cursor_fact = self.preview_link(false);
        let hovered_fact = self.hovered_preview_link();
        let same_revision = companion.revision.as_ref() == Some(&revision);
        if !same_revision {
            companion.retained_hover = None;
            companion.cursor_selected = false;
            companion.hover_retention_armed = false;
        } else if (self.cursor_visibility.motion_epochs().1 != companion.motion_epochs.1
            || (self.cursor_visibility.motion_epochs().0 != companion.motion_epochs.0
                && point != companion.anchor))
            && (self.cursor == companion.point_row || cursor_fact.is_some())
        {
            // Deliberate source movement and dispatcher-proved cell movement
            // are distinct from proxy installation, reflow and preview scrolling.
            companion.retained_hover = None;
            companion.hover_retention_armed = false;
        }
        if hovered_fact.is_some() && companion.hover.is_none() {
            companion.hover_retention_armed =
                companion.cursor_selected || companion.retained_hover.is_some();
        }
        if let Some(fact) = hovered_fact.filter(|_| companion.hover_retention_armed) {
            match companion.retained_hover.as_mut() {
                Some(link) if link.is(&fact) => link.refresh(&fact),
                _ => companion.retained_hover = Some(RetainedLink::from_fact(fact)),
            }
        }
        let retained = companion.retained_hover.clone();
        let retained_fact = retained.as_ref().and_then(|link| link.fact(self));
        let fact = hovered_fact.or(retained_fact).or(cursor_fact);
        if hovered_fact.is_some() || retained_fact.is_some() {
            companion.cursor_selected = false;
        } else if cursor_fact.is_some() {
            companion.cursor_selected = true;
        }
        if self.cursor_visibility.motion_epochs() != companion.motion_epochs {
            companion.owner = Some(self.cursor_visibility.motion_owner());
        }
        if let Some((hover_revision, span, owner)) = companion.hover_owner.take()
            && hovered_fact.is_some()
            && self.hovered_link == Some(span)
            && hover_revision == revision
        {
            companion.owner = Some(owner);
        }
        companion.point_row = self.cursor;
        companion.motion_epochs = self.cursor_visibility.motion_epochs();
        companion.hover = self.hovered_link;
        companion.layout_epoch = Some(layout_epoch);
        companion.anchor = point;
        companion.surface = (self.width, self.height);
        let active_hover = hovered_fact.is_some();
        let minimum = fact.map_or(40, |fact| fact.minimum_columns.max(40));
        self.link_preview_min_columns = self.link_preview_min_columns.max(minimum);
        let changed_intent = self.link_preview_covered != covered
            || previous_minimum != self.link_preview_min_columns
            || self.link_preview_space == LinkPreviewSpace::Disabled;
        self.link_preview_space = LinkPreviewSpace::RightOrAbove;
        self.link_preview_covered = covered;
        if changed_intent {
            self.keep_point_visible();
        }
        let layout = self.link_preview_layout();
        let fact = active_hover
            .then(|| self.hovered_preview_link())
            .flatten()
            .or_else(|| retained.as_ref().and_then(|link| link.fact(self)))
            .or_else(|| self.preview_link(false));
        companion.above = layout
            .link_preview
            .is_some_and(|rect| rect.y < layout.rects.body.y);
        let changed = companion.update(
            self.buffer.prepared_document(),
            fact,
            |selected| selected.locate(self),
            (self.buffer.path(), &self.buffer.resource().revision),
            layout.link_preview,
            interval,
        );
        // An owner whose movement selected nothing new must not claim a later
        // load released by reflow or a revision change.
        companion.owner = None;
        self.link_preview = Some(companion);
        changed_intent | changed
    }
    pub(super) fn link_preview_waiting(&self) -> bool {
        self.link_preview
            .as_ref()
            .is_some_and(|preview| preview.waiting())
    }
    /// How many preview requests the companion has made.
    #[cfg(test)]
    pub(super) fn link_preview_generation(&self) -> Option<u64> {
        self.link_preview
            .as_ref()
            .map(|companion| companion.generation)
    }
    /// The prepared offset of the link the companion last selected.
    #[cfg(test)]
    pub(super) fn link_preview_selected_offset(&self) -> Option<usize> {
        self.link_preview
            .as_ref()
            .and_then(|companion| companion.offset.as_ref())
            .map(|key| key.offset)
    }
    pub(super) fn suspend_link_preview(&mut self) {
        if let Some(companion) = self.link_preview.as_mut() {
            companion.suspend();
        }
    }
}

impl super::navigation::Buffer {
    /// Hand a reloaded window's link preview to its replacement view; see
    /// [`App::adopt_link_preview_from`].
    pub(super) fn keep_link_preview_from(&mut self, previous: &mut Self) {
        if let (Self::Document(next), Self::Document(previous)) = (self, previous) {
            next.app.adopt_link_preview_from(&mut previous.app);
        }
    }
}

#[cfg(test)]
mod tests;
