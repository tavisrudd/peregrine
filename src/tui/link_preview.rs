//! Passive link selection over the shared preview engine and frame policy.
use super::{
    buffer::{LineLinks, PreviewLink, SelectedLink},
    canvas::{Canvas, Rect},
    motion::PointMotion,
    preview::{AuxiliaryPreview, PreviewOptions, PreviewReadiness, Target},
    window::{FrameLayout, LinkPreviewSpace},
    App, Navigation,
};
use crate::document::{OutlineDocument, PreparedRevision};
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
    generation: u64,
    visible: bool,
    above: bool,
    requests: VecDeque<CachedTarget>,
    anchor: Option<crate::document::PreparedPosition>,
    surface: (usize, usize),
    layout_epoch: Option<LayoutEpoch>,
    hover: Option<(usize, usize, usize)>,
    retained_hover: Option<RetainedLink>,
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
/// offset and kind, plus the target text when the link owns it (many owned
/// links share one offset). Comparing a key with a fact allocates nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LinkKey {
    offset: usize,
    anchor: bool,
    owned: Option<std::sync::Arc<str>>,
}
impl LinkKey {
    fn of(fact: &PreviewLink<'_>) -> Self {
        Self {
            offset: fact.prepared_offset,
            anchor: fact.anchor,
            owned: fact.owned.then(|| fact.target.into()),
        }
    }
    fn matches(&self, fact: &PreviewLink<'_>) -> bool {
        self.offset == fact.prepared_offset
            && self.anchor == fact.anchor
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
    owned: Option<std::sync::Arc<str>>,
    minimum_columns: usize,
}
impl RetainedLink {
    fn from_fact(fact: PreviewLink<'_>) -> Self {
        Self {
            offset: fact.prepared_offset,
            len: fact.target.len(),
            anchor: fact.anchor,
            owned: fact.owned.then(|| fact.target.into()),
            minimum_columns: fact.minimum_columns,
        }
    }
    /// Whether `fact` is the link this retains; allocates nothing.
    fn is(&self, fact: &PreviewLink<'_>) -> bool {
        self.offset == fact.prepared_offset
            && self.anchor == fact.anchor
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
            None => {
                let start = self.offset.checked_sub(app.source_byte_base)?;
                app.source.get(start..start.checked_add(self.len)?)?
            }
        };
        Some(PreviewLink {
            target,
            anchor: self.anchor,
            owned: self.owned.is_some(),
            minimum_columns: self.minimum_columns,
            prepared_offset: self.offset,
        })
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
    origin: Option<std::sync::Arc<crate::document::origins::Snapshot>>,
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

    pub(super) fn set_source_layout(&mut self, defaults: super::line_wrap::Defaults) {
        self.preview.set_source_layout(defaults);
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
            generation: 0,
            visible: false,
            above: false,
            requests: VecDeque::new(),
            anchor: None,
            surface: (0, 0),
            layout_epoch: None,
            hover: None,
            retained_hover: None,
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
        path: &std::path::Path,
        resource_revision: &Option<String>,
        rect: Option<Rect>,
        interval: Duration,
    ) -> bool {
        let same_link = match (&self.offset, &fact) {
            (None, None) => true,
            (Some(key), Some(fact)) => key.matches(fact),
            _ => false,
        };
        let revision = document.revision();
        let changed = !same_link || self.revision.as_ref() != Some(&revision);
        if changed {
            self.offset = fact.as_ref().map(LinkKey::of);
            if self.revision.as_ref() != Some(&revision) {
                self.requests.clear();
            }
            if self.revision.as_ref() != Some(&revision) {
                self.selected = None;
                self.preview.clear();
            }
            self.revision = Some(revision);
            self.selected = fact
                .map(|fact| {
                    let label = if fact.anchor {
                        format!("#{}", fact.target)
                    } else {
                        fact.target.to_owned()
                    };
                    let origin = document
                        .origins()
                        .resolve(fact.prepared_offset)
                        .map(|origin| origin.source);
                    let resolved_target = document.link_target(Some(fact.prepared_offset), &label);
                    let cached = self
                        .requests
                        .iter()
                        .find(|cached| {
                            cached.resolved_target == resolved_target
                                && cached.target_text == label
                                && match (&cached.origin, &origin) {
                                    (Some(a), Some(b)) => {
                                        a.path == b.path
                                            && std::sync::Arc::ptr_eq(&a.resource, &b.resource)
                                    }
                                    (None, None) => true,
                                    _ => false,
                                }
                        })
                        .map(|cached| cached.target.clone());
                    match cached {
                        Some(target) => target,
                        None => {
                            self.generation = self.generation.wrapping_add(1);
                            let target = target::request_resolved(
                                document.clone(),
                                SelectedLink {
                                    anchor: fact.anchor,
                                    target: label.clone(),
                                    prepared_offset: Some(fact.prepared_offset),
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
                    }
                })
                .or_else(|| self.selected.take());
        }
        self.update_placement(rect, interval, changed)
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
            self.app.record_link_jump(before);
            return Ok(true);
        }
        Ok(self.accept_picked(key, buffer))
    }
}
impl App {
    pub(super) fn toggle_link_preview(&mut self) {
        if !self.supports_link_preview() {
            return;
        }
        if self.link_preview.is_some() {
            self.link_preview = None;
            self.link_preview_space = LinkPreviewSpace::Disabled;
        } else {
            let mut companion = Companion::new();
            companion.set_source_layout(self.source_layout);
            // The enabling command owns the first load; earlier movement does not.
            companion.motion_epochs = self.cursor_visibility.motion_epochs();
            companion.owner = Some(crate::event_trace::DeferredOwner::current());
            self.link_preview = Some(Box::new(companion));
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
        companion.explicit = true;
        companion.revision = Some(self.buffer.prepared_document().revision());
        companion.selected = Some(action.target());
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
            self.buffer.path(),
            &self.buffer.resource().revision,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::canvas::Canvas;

    fn linked() -> App {
        let source = "#+STARTUP: showall\n* Origin\n[[*Alpha][alpha]] then [[*Beta][beta]]\n\nplain row\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n";
        let path = std::path::Path::new("preview.org");
        let resource =
            crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
        let document =
            OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
        App::from_document(&document, path, 100, 30)
    }
    fn plain_row(app: &App) -> usize {
        app.view
            .plain_rows()
            .position(|row| row.contains("plain row"))
            .unwrap()
    }
    fn requested_context(app: &App) -> Option<crate::event_trace::Context> {
        app.link_preview
            .as_ref()
            .unwrap()
            .preview
            .requested_context()
    }
    /// Movement under `context`, as a dispatched key moves point.
    fn move_under(app: &mut App, context: crate::event_trace::Context, row: usize) {
        use crate::event_trace;
        let _context = event_trace::context_guard(context);
        let _command = event_trace::command_guard(Some(event_trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "previous-line",
        }));
        app.point_motion_started();
        app.set_point_row(row);
    }

    #[test]
    fn preview_load_records_under_the_last_movement_before_it() {
        use crate::event_trace::{self, Context};
        let mut app = linked();
        app.reflow(100, 30);
        let link_row = app.link_hits()[0].row;
        app.set_point_row(link_row);
        // The enabling command owns the first load, not earlier movement.
        move_under(
            &mut app,
            Context::root(event_trace::new_event_id()),
            link_row,
        );
        let toggle = Context::root(event_trace::new_event_id());
        {
            let _context = event_trace::context_guard(toggle);
            app.toggle_link_preview();
        }
        // The poll turn runs under no event or an unrelated one; neither
        // claims the load.
        let poll_turn = Context::root(event_trace::new_event_id());
        let _ambient = event_trace::context_guard(poll_turn);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(requested_context(&app), Some(toggle));
        assert!(app.link_preview.as_ref().unwrap().owner.is_none());

        // Coalesced movement: the latest key before the poll owns the load,
        // and an owner whose poll selected nothing does not linger.
        let mut app = linked();
        app.reflow(100, 30);
        let plain = plain_row(&app);
        app.set_point_row(plain);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        // The companion's pane narrows the host; lay it out again.
        app.reflow(100, 30);
        move_under(&mut app, Context::root(event_trace::new_event_id()), plain);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().owner.is_none());
        assert_eq!(requested_context(&app), None);
        let first = Context::root(event_trace::new_event_id());
        let last = Context::root(event_trace::new_event_id());
        move_under(&mut app, first, link_row);
        move_under(&mut app, last, link_row);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(requested_context(&app), Some(last));
        assert!(app.link_preview.as_ref().unwrap().owner.is_none());
    }

    #[test]
    fn movement_owner_capture_and_install_allocate_nothing() {
        use crate::event_trace::{self, Context};
        let mut app = linked();
        let key = Context::root(event_trace::new_event_id());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for context in [None, Some(key)] {
                {
                    let _context = context.map(event_trace::context_guard);
                    app.point_motion_started();
                }
                let _installed = app.cursor_visibility.motion_owner().enter();
                assert_eq!(event_trace::current(), context);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn closing_explicit_companion_preserves_the_host_snapshot_and_point() {
        let mut app = linked();
        let revision = app.buffer.prepared_document().revision();
        let point = app.source_point().cloned();
        let mut companion = Companion::new();
        companion.explicit = true;
        app.link_preview = Some(Box::new(companion));
        app.link_preview_space = LinkPreviewSpace::Below;
        assert!(app.close_explicit_preview());
        assert!(!app.close_explicit_preview());
        assert_eq!(app.buffer.prepared_document().revision(), revision);
        assert_eq!(app.source_point(), point.as_ref());
        assert_eq!(app.link_preview_space, LinkPreviewSpace::Disabled);
    }
    #[test]
    fn base_directory_preview_cache_separates_inherited_targets() {
        let source = "* First\n:PROPERTIES:\n:BASE-DIRECTORY: /first\n:END:\n[[file:item.org]]\n* Second\n:PROPERTIES:\n:BASE-DIRECTORY: /second\n:END:\n[[file:item.org]] then [[file:item.org]]\n* Third\n:PROPERTIES:\n:BASE-DIRECTORY: /second\n:END:\n[[file:item.org]]\n";
        let path = std::path::Path::new("/packet.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        let mut companion = Companion::new();
        let mut identities = Vec::new();
        for (offset, _) in source.match_indices("file:item.org") {
            companion.update(
                &document,
                Some(PreviewLink {
                    target: "file:item.org",
                    anchor: false,
                    owned: false,
                    minimum_columns: 0,
                    prepared_offset: offset,
                }),
                path,
                &None,
                None,
                Duration::ZERO,
            );
            identities.push(
                companion
                    .selected
                    .as_ref()
                    .unwrap()
                    .preparation
                    .as_ref()
                    .unwrap()
                    .identity(),
            );
        }
        assert_ne!(identities[0], identities[1]);
        assert_eq!(identities[1], identities[2]);
        assert_eq!(identities[1], identities[3]);
        assert_eq!(companion.requests.len(), 2);
    }

    #[test]
    fn below_inspection_reclaims_modeline_and_outside_gap_without_allocations() {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [20, 54, 100] {
                for height in [8, 12, 30, 80] {
                    let owner = FrameLayout::single(
                        super::super::ScreenSize { width, height },
                        super::super::window::PanelRequest::default(),
                        0,
                    );
                    let rect = Rect {
                        x: 3,
                        y: 4,
                        width,
                        height: height / 2,
                    };
                    let allocation = Companion::allocation(rect, false, true);
                    let layout = allocation.layout(owner);
                    assert_eq!(layout.rects.modeline.height, 0);
                    assert_eq!(layout.rects.header.height, 0);
                    assert_eq!(
                        layout.rects.body.y + layout.rects.body.height,
                        rect.y + rect.height - 1
                    );
                    assert!(allocation.contains_body(
                        owner,
                        layout.rects.body.y,
                        layout.rects.body.x
                    ));
                    assert!(!allocation.contains_body(
                        owner,
                        rect.y + rect.height - 1,
                        layout.rects.body.x
                    ));
                }
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn enabled_without_target_reserves_blank_pane() {
        for width in [100, 54] {
            let mut app = linked();
            assert!(app.preview_link(false).is_none());
            app.reflow(width, 30);
            app.toggle_link_preview();
            app.poll_link_preview(false, Duration::ZERO);
            app.reflow(width, 30);
            app.poll_link_preview(false, Duration::ZERO);
            let layout = app.frame_layout();
            let rect = layout.link_preview.unwrap();
            let companion = app.link_preview.as_mut().unwrap();
            assert!(companion.visible);
            assert!(companion.selected.is_none());
            let mut canvas = Canvas::new(width, 30);
            companion.draw(&mut canvas, layout, rect).unwrap();
            let provider = Companion::provider_layout(layout, rect);
            for row in provider.rects.body.y..provider.rects.body.y + provider.rects.body.height {
                let text = canvas.row_text(row);
                assert!(text
                    .chars()
                    .skip(provider.rects.body.x)
                    .take(provider.rects.body.width)
                    .all(char::is_whitespace));
            }
            if width >= 80 {
                assert!(canvas.row_text(rect.y).contains('┌'));
                assert!(canvas.row_text(rect.y + rect.height - 1).trim().is_empty());
            } else {
                assert_eq!(provider.rects.modeline.height, 0);
                assert_eq!(provider.rects.body.width, rect.width);
                assert_eq!(
                    provider.rects.body.y + provider.rects.body.height,
                    rect.y + rect.height - 1
                );
                assert!(canvas.row_text(rect.y + rect.height - 1).contains('─'));
            }
        }
    }

    #[test]
    fn error_uses_body_without_header() {
        let path = std::path::Path::new("preview.org");
        let document = OutlineDocument::from_source(
            crate::mode::mode_for(path),
            "#+STARTUP: showall\n* Origin\n[[https://example.com][external]]\n",
            path,
        );
        let mut app = App::from_document(&document, path, 100, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.settle_for_test();
        let error = companion.preview.error().unwrap().to_owned();
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let provider = Companion::provider_layout(layout, rect);
        assert_eq!(provider.rects.header.height, 0);
        assert_eq!(provider.rects.body.y, rect.y + 1);
        let body = canvas.row_text(provider.rects.body.y);
        let shown: String = body
            .chars()
            .skip(provider.rects.body.x)
            .take(provider.rects.body.width)
            .collect();
        assert_eq!(
            shown.trim_end(),
            &error[..provider.rects.body.width.min(error.len())]
        );
    }

    #[test]
    fn source_preview_last_visible_function_has_syntax_after_settlement() {
        let source = "// source preview\n".to_owned()
            + &(0..200)
                .map(|i| format!("fn item_{i:03}() {{ let number = {i}; }}\n"))
                .collect::<String>();
        let fixture = crate::test_fixtures::FixtureDir::new(&[("target.rs", source.as_bytes())]);
        let path = fixture.path().join("origin.org");
        let text = "#+STARTUP: showall\n* Origin\n[[file:target.rs][rust target]]\n";
        let document = OutlineDocument::from_source(crate::mode::mode_for(&path), text, &path);
        let mut app = App::from_document(&document, &path, 100, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let natural = app.frame_layout();
        // The frame resolves the host's reclaimed header before allocating
        // its companion. Exercise that real placement, not the natural layout.
        let layout = natural.sharing_rows(natural);
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.settle_styling_for_test();
        let body = Companion::provider_layout(layout, rect).rects.body;
        let fitted_body = companion.preview.frame_layout().unwrap().rects.body;
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let first = body.y + 1;
        let last = body.y + body.height - 1;
        assert!(canvas.row_text(last).contains("fn item_"));
        // Match keyword, declaration name, binding keyword and literal syntax
        // against the same semantic spans in the preceding complete functions.
        // No cursor, current-line or search overlay supplies these foregrounds.
        for column in [0, 3, 16, 29] {
            assert_eq!(
                canvas.row(last)[body.x + column].fg,
                canvas.row(first)[body.x + column].fg,
                "last function syntax at column {column}; fitted={fitted_body:?} painted={body:?}"
            );
        }
        companion
            .preview
            .assert_source_syntax_bounds_for_test(body.height, true);
        assert_ne!(
            canvas.row(first)[body.x].fg,
            canvas.row(first)[body.x + 14].fg
        );
    }

    #[test]
    fn source_preview_bounds_cover_wrapping_resizing_and_other_modes() {
        for (extension, source, marker) in [
            (
                "rs",
                "// wrapped source\n".to_owned()
                    + &(0..200)
                        .map(|i| {
                            format!(
                                "fn item_{i:03}() {{ let value = \"{}\"; }}\n",
                                "colored string ".repeat(8)
                            )
                        })
                        .collect::<String>(),
                "fn item_",
            ),
            (
                "py",
                "# python source\n".to_owned()
                    + &(0..200)
                        .map(|i| format!("def item_{i:03}(): return {i}\n"))
                        .collect::<String>(),
                "def item_",
            ),
        ] {
            for width in [100, 54] {
                let name = format!("target.{extension}");
                let fixture = crate::test_fixtures::FixtureDir::new(&[(&name, source.as_bytes())]);
                let path = fixture.path().join("origin.org");
                let text = format!("#+STARTUP: showall\n* Origin\n[[file:{name}][target]]\n");
                let document =
                    OutlineDocument::from_source(crate::mode::mode_for(&path), &text, &path);
                let mut app = App::from_document(&document, &path, width, 30);
                app.set_point_row(app.link_hits()[0].row);
                app.toggle_link_preview();
                for (step, (width, height)) in [(width, 30), (width, 36), (54, 30), (100, 30)]
                    .into_iter()
                    .enumerate()
                {
                    app.reflow(width, height);
                    app.poll_link_preview(false, Duration::ZERO);
                    let natural = app.frame_layout();
                    let layout = natural.sharing_rows(natural);
                    let rect = layout.link_preview.unwrap();
                    let companion = app.link_preview.as_mut().unwrap();
                    companion.preview.settle_styling_for_test();
                    let body = Companion::provider_layout(layout, rect).rects.body;
                    companion
                        .preview
                        .assert_source_syntax_bounds_for_test(body.height, step == 0);
                    let mut canvas = Canvas::new(width, height);
                    companion.draw(&mut canvas, layout, rect).unwrap();
                    assert!(canvas.text_rows().iter().any(|row| row.contains(marker)));
                    if extension == "py" {
                        let functions: Vec<_> = (body.y..body.y + body.height)
                            .filter(|row| canvas.row_text(*row).contains(marker))
                            .collect();
                        for column in [0, 4, 16] {
                            assert_eq!(
                                canvas.row(*functions.last().unwrap())[body.x + column].fg,
                                canvas.row(functions[0])[body.x + column].fg
                            );
                        }
                        assert_ne!(
                            canvas.row(functions[0])[body.x].fg,
                            canvas.row(functions[0])[body.x + 3].fg
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn directory_link_companion_shows_shared_listing_at_desktop_and_phone_sizes() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("folder/child.rs", b"fn child() {}\n"),
            ("folder/deep/nested.org", b"* Nested\n"),
        ]);
        let path = fixture.path().join("origin.org");
        let document = OutlineDocument::from_source(
            crate::mode::mode_for(&path),
            "#+STARTUP: showall\n* Origin\n[[file:folder][Directory]]\n",
            &path,
        );
        let mut app = App::from_document(&document, &path, 100, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        for (width, height) in [(100, 30), (54, 30), (100, 40)] {
            app.reflow(width, height);
            app.poll_link_preview(false, Duration::ZERO);
            let layout = app.link_preview_layout();
            let rect = layout.link_preview.unwrap();
            let companion = app.link_preview.as_mut().unwrap();
            companion.preview.settle_for_test();
            assert_eq!(companion.preview.error(), None);
            let mut canvas = Canvas::new(width, height);
            companion.draw(&mut canvas, layout, rect).unwrap();
            let text = canvas.text_rows().join("\n");
            assert!(text.contains("child.rs"), "{text}");
            assert!(text.contains("deep/"), "{text}");
            assert!(!text.contains("Search:"), "{text}");
        }
    }

    #[test]
    fn directory_link_companion_keeps_bounded_and_unreadable_notices() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = crate::test_fixtures::FixtureDir::new(&[("folder/child.rs", b"")]);
        let folder = fixture.path().join("folder");
        for index in 0..200 {
            let child = folder.join(format!("item-{index:03}"));
            std::fs::create_dir(&child).unwrap();
            std::fs::write(child.join("first.txt"), "").unwrap();
            std::fs::write(child.join("second.txt"), "").unwrap();
        }
        let path = fixture.path().join("origin.org");
        let document = OutlineDocument::from_source(
            crate::mode::mode_for(&path),
            "#+STARTUP: showall\n* Origin\n[[file:folder][Directory]]\n",
            &path,
        );
        for unreadable in [false, true] {
            if unreadable {
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
            let mut app = App::from_document(&document, &path, 100, 30);
            app.set_point_row(app.link_hits()[0].row);
            app.toggle_link_preview();
            app.poll_link_preview(false, Duration::ZERO);
            let layout = app.link_preview_layout();
            let rect = layout.link_preview.unwrap();
            let companion = app.link_preview.as_mut().unwrap();
            companion.preview.settle_for_test();
            // Restore access before assertions so fixture cleanup also works
            // if the rendered notice regresses.
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(companion.preview.error(), None);
            let mut canvas = Canvas::new(100, 30);
            companion.draw(&mut canvas, layout, rect).unwrap();
            let text = canvas.text_rows().join("\n");
            assert!(text.contains("folder/"), "{text}");
            assert!(text.contains('…'), "{text}");
            if unreadable {
                assert!(!text.contains("item-000"), "{text}");
            } else {
                assert!(text.contains("item-000"), "{text}");
                assert!(!text.contains("item-199"), "{text}");
            }
        }
    }

    #[test]
    fn ordinary_link_companions_do_not_hold_the_host_interaction() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        let companion = app.link_preview.as_ref().unwrap();
        assert_eq!(
            companion.preview.readiness(),
            PreviewReadiness::Asynchronous
        );
        assert!(!companion.waiting());
        assert!(!companion.holding_frame());
    }

    #[test]
    fn ready_companion_uses_full_pane_without_duplicate_target_label() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.link_preview_layout();
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.settle_for_test();
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        for row in rect.y..rect.y + rect.height - 1 {
            let cells = canvas.row(row);
            assert_eq!(cells[rect.x].fg, cells[rect.x + rect.width - 1].fg);
        }
        let text = (rect.y..rect.y + rect.height)
            .map(|row| {
                canvas
                    .row_text(row)
                    .chars()
                    .skip(rect.x)
                    .take(rect.width)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text.contains("#*Alpha"),
            "ready target label repeats provider information"
        );
        assert!(!text.contains("Loading:"));
        assert_eq!(
            text.matches("preview.org").count(),
            1,
            "filename is owned by modeline"
        );
        let provider = companion.preview.frame_layout().unwrap();
        assert_eq!(provider.echo.y + provider.echo.height, rect.height - 1);
        let placed = Companion::provider_layout(layout, rect);
        assert_eq!(provider.rects.header.height, 0);
        assert_eq!(provider.rects.body.height, placed.rects.body.height);
        assert_eq!(placed.rects.header.height, 0);
        assert_eq!(placed.echo.height, 0);
        assert_eq!(placed.rects.modeline.y + 1, rect.y + rect.height - 2);
    }

    #[test]
    fn companion_click_opens_the_proved_source_column_and_restores_intent_on_return() {
        let path = std::path::PathBuf::from("preview.org");
        let mut nav =
            super::super::navigation::Navigation::new(linked(), None, false, path.clone());
        let app = &mut nav.app;
        app.set_point_row(app.link_hits()[0].row);
        let origin = app.source_point().cloned();
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let body = Companion::provider_layout(layout, rect).rects.body;
        let mut canvas = Canvas::new(100, 30);
        app.link_preview
            .as_mut()
            .unwrap()
            .draw(&mut canvas, layout, rect)
            .unwrap();
        let row = (body.y..body.y + body.height)
            .find(|&row| canvas.row_text(row).contains("Alpha body"))
            .unwrap();
        let column = canvas
            .row_text(row)
            .split_once("Alpha body")
            .unwrap()
            .0
            .chars()
            .count()
            + 6;
        assert!(Companion::contains_body(layout, row, column));
        assert!(!Companion::contains_body(layout, rect.y, column));
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        nav.app
            .link_preview
            .as_mut()
            .unwrap()
            .stage_paint(owner, layout);
        nav.app.link_preview.as_mut().unwrap().commit_paint(Some(1));
        let foreign_owner = nav
            .store
            .register(
                super::super::buffer_store::Provisional {
                    key: super::super::buffer_store::ResourceKey(
                        path.with_file_name("foreign"),
                        None,
                    ),
                    payload: (),
                },
                crate::mode::mode_for(&path),
            )
            .unwrap()
            .lease
            .runtime()
            .buffer;
        assert_ne!(foreign_owner, owner);
        assert!(!nav
            .open_link_preview_point(
                foreign_owner,
                super::super::keymap::Command::PreviewOpenPoint,
                row,
                column,
                Some(1),
                (100, 30),
            )
            .unwrap());
        assert!(!nav
            .open_link_preview_point(
                owner,
                super::super::keymap::Command::PreviewOpenPoint,
                row,
                column,
                Some(0),
                (100, 30),
            )
            .unwrap());
        assert_eq!(nav.current_path, path);
        assert!(nav
            .open_link_preview_point(
                owner,
                super::super::keymap::Command::PreviewOpenPoint,
                row,
                column,
                Some(1),
                (100, 30),
            )
            .unwrap());
        assert_eq!(nav.current_path, path);
        assert_eq!(
            nav.location().source_mark().exact.unwrap().byte(),
            linked().source.find("Alpha body").unwrap() + 6
        );
        nav.app.discard_current_mark();
        assert!(nav.app.pop_mark());
        assert_eq!(
            nav.app.source_point().map(|point| point.byte()),
            origin.map(|point| point.byte())
        );
        assert!(nav.app.link_preview.is_some());
        assert!(nav.app.link_preview.as_ref().unwrap().offset.is_none());
        nav.app.poll_link_preview(false, Duration::ZERO);
        nav.app
            .link_preview
            .as_mut()
            .unwrap()
            .preview
            .settle_for_test();
        assert!(nav
            .app
            .link_preview
            .as_ref()
            .unwrap()
            .preview
            .displayed_target()
            .is_some());
    }

    #[test]
    fn companion_click_transfers_another_file_with_its_proved_column() {
        let root = std::env::temp_dir().join(format!("ov-link-click-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("origin.org");
        let target = root.join("target.org");
        let source = "#+STARTUP: showall\n* Origin\n[[file:target.org][go]]\n";
        let destination = "#+STARTUP: showall\n* Target\nTARGET BODY\n";
        std::fs::write(&origin, source).unwrap();
        std::fs::write(&target, destination).unwrap();
        let document =
            OutlineDocument::from_source(crate::mode::mode_for(&origin), source, &origin);
        let app = App::from_document(&document, &origin, 100, 30);
        let mut nav = super::super::navigation::Navigation::new(app, None, false, origin.clone());
        let app = &mut nav.app;
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let mut canvas = Canvas::new(100, 30);
        app.link_preview
            .as_mut()
            .unwrap()
            .draw(&mut canvas, layout, rect)
            .unwrap();
        let row = (rect.y..rect.y + rect.height)
            .find(|&row| canvas.row_text(row).contains("TARGET BODY"))
            .unwrap();
        let column = canvas
            .row_text(row)
            .split_once("TARGET BODY")
            .unwrap()
            .0
            .chars()
            .count()
            + 7;
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        nav.app
            .link_preview
            .as_mut()
            .unwrap()
            .stage_paint(owner, layout);
        nav.app.link_preview.as_mut().unwrap().commit_paint(Some(1));
        assert!(!nav
            .open_link_preview_point(
                owner,
                super::super::keymap::Command::PreviewOpenPoint,
                row,
                column,
                Some(0),
                (100, 30),
            )
            .unwrap());
        assert_eq!(nav.current_path, origin);
        assert!(nav
            .open_link_preview_point(
                owner,
                super::super::keymap::Command::PreviewOpenPoint,
                row,
                column,
                Some(1),
                (100, 30),
            )
            .unwrap());
        assert_eq!(nav.current_path, target);
        assert_eq!(
            nav.location().source_mark().exact.unwrap().byte(),
            destination.find("TARGET BODY").unwrap() + 7
        );
        let visit = nav.bury_buffer(100, 30).unwrap();
        nav.finish_visit_for_test(visit, 100, 30);
        assert_eq!(nav.current_path, origin);
        assert!(nav.app.link_preview.is_some());
        assert!(nav.app.link_preview.as_ref().unwrap().offset.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_prefix_keeps_visual_row_intent_through_reflow() {
        let path = std::path::Path::new("preview.org");
        let source = format!(
            "#+STARTUP: showall\n* Origin\n{} [[*Alpha][alpha]]\n\n* Alpha\nAlpha body\n",
            "prefix ".repeat(9)
        );
        let resource = crate::resource::ResourceData::from_file(source.into_bytes(), None, path);
        let document =
            OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
        let mut app = App::from_document(&document, path, 160, 30);
        app.set_point_row(app.link_hits()[0].row);
        assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
        let point = app.source_point().cloned();
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview_min_columns > 40);
        assert!(app.reflow_pending());
        let minimum = app.link_preview_min_columns;
        for _ in 0..3 {
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(app.link_preview_min_columns, minimum);
            assert!(app.frame_layout().link_preview.is_some());
        }
        for _ in 0..3 {
            app.reflow(160, 30);
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(app.source_point(), point.as_ref());
            assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
            assert!(app.frame_layout().link_preview.is_some());
            assert!(!app.reflow_pending());
        }
    }

    #[test]
    fn provisional_viewport_preserves_selection_and_cover_suspends_it() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let offset = app.link_preview.as_ref().unwrap().offset.clone();
        app.viewport_preview = Some(super::super::ViewportPreview {
            lines: Vec::new(),
            source_lines: Vec::new(),
            code_blocks: Vec::new(),
            code_work: Default::default(),
            highlighted_code: Vec::new(),
            source_start: 0,
            source_end: 0,
            render_width: 40,
            cursor: 0,
            top: 0,
            wheel_scrolled: false,
        });
        assert!(app.preview_link(false).is_none());
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, offset);
        assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrAbove);
        app.poll_link_preview(true, Duration::ZERO);
        assert!(!app.link_preview.as_ref().unwrap().visible);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, offset);
        app.viewport_preview = None;
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().visible);
    }

    #[test]
    fn replaced_origin_cancels_prepared_target_while_host_projection_is_pending() {
        use super::super::{
            navigation::{Buffer, BufferKey},
            preview::{PreparationIdentity, Request, TargetPreparation},
        };
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        };

        struct PreparedUntilCancelled {
            inner: Arc<dyn TargetPreparation>,
            prepared: mpsc::Sender<()>,
            cancelled: Arc<AtomicBool>,
        }
        impl TargetPreparation for PreparedUntilCancelled {
            fn identity(&self) -> PreparationIdentity {
                self.inner.identity()
            }
            fn loaded_key(&self, request: &Request, buffer: &Buffer) -> BufferKey {
                self.inner.loaded_key(request, buffer)
            }
            fn prepare(
                &self,
                permit: &crate::worker::WorkerPermit,
                request: &Request,
            ) -> Result<Buffer, String> {
                // The old snapshot is fully prepared, but publication waits
                // until the owner has had a chance to revoke its request.
                let buffer = self.inner.prepare(permit, request)?;
                self.prepared.send(()).map_err(|error| error.to_string())?;
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    if let Err(error) = permit.check() {
                        self.cancelled.store(true, Ordering::Release);
                        return Err(error);
                    }
                    if std::time::Instant::now() >= deadline {
                        return Ok(buffer);
                    }
                    std::thread::yield_now();
                }
            }
        }

        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        hover_first_link(&mut app);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (prepared, ready) = mpsc::channel();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.clear();
        let target = companion.selected.as_mut().unwrap();
        target.preparation = Some(Arc::new(PreparedUntilCancelled {
            inner: target.preparation.as_ref().unwrap().clone(),
            prepared,
            cancelled: cancelled.clone(),
        }));
        let inset = super::super::window::InsetWindow::new(rect);
        companion
            .preview
            .select(target.clone(), inset.fit.width, inset.fit.height);
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let provider = inset.layout(layout);
        for row in provider.rects.total.y..provider.rects.total.y + provider.rects.total.height {
            assert!(canvas
                .row_text(row)
                .chars()
                .skip(provider.rects.total.x)
                .take(provider.rects.total.width)
                .all(char::is_whitespace));
        }
        assert!(companion.preview.displayed_target().is_none());
        let old_revision = companion.revision.clone();
        app.buffer
            .replace_prepared_document_for_test(OutlineDocument::from_source(
                app.buffer.prepared_document().mode(),
                "* Replacement\nUnlinked body\n",
                app.buffer.path(),
            ));
        app.rendered_width = usize::MAX;
        assert!(app.reflow_pending());
        app.poll_link_preview(false, Duration::ZERO);
        let companion = app.link_preview.as_ref().unwrap();
        assert_eq!(companion.revision, old_revision);
        assert!(companion.retained_hover.is_none());
        assert!(!companion.hover_retention_armed);
        assert!(!companion.visible);
        assert!(!companion.preview.waiting());
        assert!(companion.preview.displayed_target().is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !cancelled.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "obsolete origin load was not cancelled"
            );
            std::thread::yield_now();
        }
        for _ in 0..3 {
            app.poll_link_preview(false, Duration::ZERO);
            assert!(app
                .link_preview
                .as_ref()
                .unwrap()
                .preview
                .displayed_target()
                .is_none());
        }
    }

    #[test]
    fn replacing_origin_without_links_clears_retained_provider() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        assert!(app
            .link_preview
            .as_ref()
            .unwrap()
            .preview
            .displayed_target()
            .is_some());
        let replacement = OutlineDocument::from_source(
            app.buffer.prepared_document().mode(),
            "* Replacement\nUnlinked body\n",
            app.buffer.path(),
        );
        let rect = app.frame_layout().link_preview;
        let path = app.buffer.path().to_path_buf();
        let companion = app.link_preview.as_mut().unwrap();
        companion.update(&replacement, None, &path, &None, rect, Duration::ZERO);
        assert!(companion.selected.is_none());
        assert!(companion.preview.displayed_target().is_none());
        assert!(app.frame_layout().link_preview.is_some());
    }

    #[test]
    fn explicit_layout_epoch_reports_minimum_shrink() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        app.link_preview_min_columns = 70;
        app.buffer.shared_state().set_fill_column(Some(60));
        app.reflow(100, 30);
        assert!(app.poll_link_preview(false, Duration::ZERO));
        assert_eq!(app.link_preview_min_columns, 40);
        assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrAbove);
    }

    #[test]
    fn phone_companion_yields_to_cover_and_search_then_restores() {
        let mut app = linked();
        app.reflow(54, 30);
        app.set_point_row(app.link_hits()[0].row);
        let point = app.source_point().cloned();
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
        let preview = layout.link_preview.unwrap();
        assert!(preview.y + preview.height <= layout.rects.header.y);
        assert_eq!(app.source_point(), point.as_ref());
        let target = app.link_preview.as_ref().unwrap().offset.clone();
        app.poll_link_preview(true, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_none());
        assert!(!app.link_preview.as_ref().unwrap().visible);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_some());
        assert_eq!(app.link_preview.as_ref().unwrap().offset, target);
        app.start_search(1);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_none());
        assert!(!app.link_preview.as_ref().unwrap().visible);
        app.cancel_search();
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_some());
        assert_eq!(app.source_point(), point.as_ref());
        app.reflow(54, 7);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_none());
        app.reflow(54, 30);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_some());
    }

    #[test]
    fn point_precedes_first_displayed_link_without_hover() {
        let mut app = linked();
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
        let byte = app.source.find("*Beta][beta]").unwrap();
        app.point = app
            .buffer
            .prepared_document()
            .position(byte, crate::document::Affinity::Before);
        assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
        let hit = app.view.links_on(row).first().unwrap();
        app.hovered_link = Some((row, hit.start, hit.end));
        assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
        assert_eq!(app.preview_link(true).unwrap().target, "*Alpha");
    }
    #[test]
    fn hover_retains_selection_until_same_row_point_movement() {
        let mut app = linked();
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        let byte = app.source.find("*Beta][beta]").unwrap();
        app.point = app
            .buffer
            .prepared_document()
            .position(byte, crate::document::Affinity::Before);
        app.poll_link_preview(false, Duration::ZERO);
        let point = app.source_point().cloned();
        let beta = app.link_preview.as_ref().unwrap().offset.clone();
        let hit = app.view.links_on(row).first().unwrap();
        app.hovered_link = Some((row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        assert_ne!(app.link_preview.as_ref().unwrap().offset, beta);
        assert_eq!(app.source_point(), point.as_ref());
        let alpha = app.link_preview.as_ref().unwrap().offset.clone();
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
        assert_eq!(app.source_point(), point.as_ref());
        app.jump_with_mark(|app| {
            app.point = app
                .buffer
                .prepared_document()
                .position(byte + 1, crate::document::Affinity::Before);
        });
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
    }

    fn hover_first_link(app: &mut App) {
        let hit = app.view.links_on(app.link_hits()[0].row).first().unwrap();
        app.hovered_link = Some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
    }
    #[test]
    fn successive_hovered_links_replace_retention_with_and_without_departure() {
        let mut app = linked();
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        hover_first_link(&mut app);
        let alpha = app.link_preview.as_ref().unwrap().offset.clone();
        let hit = app.view.links_on(app.link_hits()[0].row).get(1).unwrap();
        app.hovered_link = Some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        let beta = app.link_preview.as_ref().unwrap().offset.clone();
        assert_ne!(alpha, beta);
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
        hover_first_link(&mut app);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
        let hit = app.view.links_on(app.link_hits()[0].row).get(1).unwrap();
        app.hovered_link = Some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        let hit = app.view.links_on(app.link_hits()[0].row).first().unwrap();
        app.hovered_link = Some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
    }

    #[test]
    fn retained_hover_survives_unlinked_row_reflow_and_releases_on_linked_row() {
        for width in [100, 54] {
            let mut app = linked();
            app.reflow(width, 30);
            let row = app.link_hits()[0].row;
            app.set_point_row(row);
            app.toggle_link_preview();
            app.poll_link_preview(false, Duration::ZERO);
            app.reflow(width, 30);
            let beta = app.source.find("*Beta][beta]").unwrap();
            app.point = app
                .buffer
                .prepared_document()
                .position(beta, crate::document::Affinity::Before);
            app.poll_link_preview(false, Duration::ZERO);
            hover_first_link(&mut app);
            let alpha = app.link_preview.as_ref().unwrap().offset.clone();
            let plain = app
                .view
                .plain_rows()
                .position(|row| row.contains("plain row"))
                .unwrap();
            app.jump_with_mark(|app| app.set_point_row(plain));
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
            app.reflow(width + 1, 30);
            app.poll_link_preview(false, Duration::ZERO);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
            app.jump_with_mark(|app| app.set_point_row(app.link_hits()[0].row));
            app.poll_link_preview(false, Duration::ZERO);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
            assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
        }
    }
    #[test]
    fn wrapped_unlinked_row_retains_hover_until_movement_within_that_row() {
        for width in [100, 54] {
            let source = format!(
                "#+STARTUP: showall\n* Origin\n[[*Alpha][alpha]] then [[*Beta][beta]] {}\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n",
                "unlinked continuation ".repeat(12)
            );
            let path = std::path::Path::new("wrapped.org");
            let document = OutlineDocument::from_source(crate::mode::mode_for(path), &source, path);
            let mut app = App::from_document(&document, path, width, 30);
            app.set_point_row(app.link_hits()[0].row);
            app.toggle_link_preview();
            app.poll_link_preview(false, Duration::ZERO);
            app.reflow(width, 30);
            let hit = app.view.links_on(app.link_hits()[0].row).get(1).unwrap();
            app.hovered_link = Some((hit.row, hit.start, hit.end));
            app.poll_link_preview(false, Duration::ZERO);
            app.hovered_link = None;
            app.poll_link_preview(false, Duration::ZERO);
            let selected = app.link_preview.as_ref().unwrap().offset.clone();
            let continuation = app.link_hits()[0].row + 1;
            assert!(app.view.links_on(continuation).is_empty());
            app.jump_with_mark(|app| app.set_point_row(continuation));
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(app.link_preview.as_ref().unwrap().offset, selected);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
            let byte = app.source_point().unwrap().byte();
            app.jump_with_mark(|app| {
                app.point = app
                    .buffer
                    .prepared_document()
                    .position(byte + 1, crate::document::Affinity::Before);
            });
            app.poll_link_preview(false, Duration::ZERO);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
        }
    }

    #[test]
    fn paging_retains_hover_on_unlinked_rows_and_releases_on_linked_rows() {
        for width in [100, 54] {
            let mut prototype = linked();
            prototype.set_point_row(prototype.link_hits()[0].row);
            prototype.reflow(width, 30);
            prototype.toggle_link_preview();
            prototype.poll_link_preview(false, Duration::ZERO);
            prototype.reflow(width, 30);
            let half = crate::tui::motion::half_page(prototype.viewport_height());
            let mut source =
                "#+STARTUP: showall\n* Origin\n- [[*Alpha][alpha]] then [[*Beta][beta]]\n"
                    .to_owned();
            for index in 1..=half * 2 {
                if index == half * 2 {
                    source.push_str("- [[*Gamma][gamma]]\n");
                } else {
                    source.push_str(&format!("- plain row {index}\n"));
                }
            }
            source.push_str("\n* Alpha\nAlpha body\n* Beta\nBeta body\n* Gamma\nGamma body\n");
            let path = std::path::Path::new("paging.org");
            let mut app = App::new(&source, path, width, 30);
            app.set_point_row(app.link_hits()[0].row);
            app.toggle_link_preview();
            app.poll_link_preview(false, Duration::ZERO);
            app.reflow(width, 30);
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(crate::tui::motion::half_page(app.viewport_height()), half);
            let hit = app.view.links_on(app.cursor).get(1).unwrap();
            app.hovered_link = Some((hit.row, hit.start, hit.end));
            app.poll_link_preview(false, Duration::ZERO);
            app.hovered_link = None;
            app.poll_link_preview(false, Duration::ZERO);
            let beta = app.link_preview.as_ref().unwrap().offset.clone();
            app.apply_move(crate::tui::motion::Move::HalfPages(1));
            assert!(app.preview_link(false).is_none());
            app.poll_link_preview(false, Duration::ZERO);
            assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
            app.apply_scroll_burst(crate::tui::ScrollBurst::Page(1), half as isize);
            assert_eq!(app.preview_link(false).unwrap().target, "*Gamma");
            app.poll_link_preview(false, Duration::ZERO);
            assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
        }
    }

    #[test]
    fn same_source_byte_cell_movement_releases_retained_hover() {
        use crate::tui::{
            cursor_tests,
            motion::{CursorWindow, VisualPoint},
        };
        let source = "#+STARTUP: showall\n* Origin\na界\t [[*Alpha][alpha]] then [[*Beta][beta]]\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n";
        let path = std::path::Path::new("cells.org");
        let mut nav = Navigation::new(
            App::new(source, path, 100, 30),
            None,
            false,
            path.to_owned(),
        );
        nav.app.set_point_row(nav.app.link_hits()[0].row);
        nav.app.point = nav.app.buffer.prepared_document().position(
            source.find('界').unwrap(),
            crate::document::Affinity::Before,
        );
        nav.app.toggle_link_preview();
        nav.app.poll_link_preview(false, Duration::ZERO);
        nav.app.reflow(100, 30);
        nav.app.poll_link_preview(false, Duration::ZERO);
        let (canvas, witness) = cursor_tests::present(&mut nav, 100);
        let start = cursor_tests::at(&canvas, &witness, source.find('界').unwrap());
        let hit = nav.app.view.links_on(nav.app.cursor).get(1).unwrap();
        nav.app.hovered_link = Some((hit.row, hit.start, hit.end));
        nav.app.poll_link_preview(false, Duration::ZERO);
        nav.app.hovered_link = None;
        nav.app.poll_link_preview(false, Duration::ZERO);
        assert!(nav
            .app
            .link_preview
            .as_ref()
            .unwrap()
            .retained_hover
            .is_some());
        let moved = cursor_tests::step(
            &canvas,
            &witness,
            start,
            crate::tui::cursor_motion::CursorCommand::ForwardCell,
        );
        assert_eq!(moved.target.hit, start.target.hit);
        let point = VisualPoint {
            witness,
            target: moved.target,
            goal_column: None,
        };
        let changed =
            crate::tui::cursor_dispatch::point_changes_cell(&nav.app, &canvas.positions, &point);
        assert!(changed);
        crate::tui::cursor_dispatch::install_stop(&mut nav.app, point, changed);
        assert_eq!(nav.app.character_hit(), Some(start.target.hit));
        nav.app.poll_link_preview(false, Duration::ZERO);
        assert!(nav
            .app
            .link_preview
            .as_ref()
            .unwrap()
            .retained_hover
            .is_none());
        assert_eq!(nav.app.preview_link(false).unwrap().target, "*Alpha");
    }

    #[test]
    fn projection_point_changes_and_noop_intent_do_not_release_hover() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        hover_first_link(&mut app);
        let plain = app
            .view
            .plain_rows()
            .position(|row| row.contains("plain row"))
            .unwrap();
        // Visibility reconciliation installs a proved proxy without motion intent.
        app.set_point_row(plain);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        app.jump_with_mark(|app| app.set_point_row(app.cursor));
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
    }

    #[test]
    fn cold_hover_does_not_arm_retention_and_disable_discards_it() {
        let mut app = linked();
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        hover_first_link(&mut app);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
        app.set_point_row(app.link_hits()[0].row);
        app.poll_link_preview(false, Duration::ZERO);
        hover_first_link(&mut app);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        app.toggle_link_preview();
        app.toggle_link_preview();
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
    }

    #[test]
    fn unchanged_selection_and_companion_paint_allocate_nothing() {
        let mut navigation = super::super::navigation::Navigation::new(
            linked(),
            None,
            false,
            std::path::PathBuf::from("preview.org"),
        );
        let owner = navigation
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let app = &mut navigation.app;
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        hover_first_link(app);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        app.poll_link_preview(false, Duration::ZERO);
        let companion = app.link_preview.as_mut().unwrap();
        let selected = companion.selected.as_ref().unwrap().clone();
        assert!(companion.preview.ready_for(&selected));
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let mut canvas = Canvas::new(100, 30);
        assert!(!app.poll_link_preview(false, Duration::ZERO));
        app.link_preview
            .as_mut()
            .unwrap()
            .draw(&mut canvas, layout, rect)
            .unwrap();
        super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
        super::super::window::WindowPaint::commit_auxiliary_paint(
            app,
            Some(1),
            Some(std::time::Instant::now()),
        );
        let mut phase_allocations = [0; 4];
        for _ in 0..20 {
            let (changed, allocations) = crate::alloc_count::count_allocations(|| {
                app.poll_link_preview(false, Duration::ZERO)
            });
            phase_allocations[0] += allocations;
            assert!(!changed);
            let (drawn, allocations) = crate::alloc_count::count_allocations(|| {
                app.link_preview
                    .as_mut()
                    .unwrap()
                    .draw(&mut canvas, layout, rect)
            });
            phase_allocations[1] += allocations;
            assert!(drawn.is_ok());
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
            });
            phase_allocations[2] += allocations;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::commit_auxiliary_paint(
                    app,
                    Some(1),
                    Some(std::time::Instant::now()),
                );
            });
            phase_allocations[3] += allocations;
        }
        assert_eq!(
            phase_allocations, [0; 4],
            "poll/draw/stage/commit allocations"
        );
        let plain = app
            .view
            .plain_rows()
            .position(|row| row.contains("plain row"))
            .unwrap();
        app.set_point_row(plain);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        let mut retained_phase_allocations = [0; 4];
        for _ in 0..20 {
            let (changed, allocations) = crate::alloc_count::count_allocations(|| {
                app.poll_link_preview(false, Duration::ZERO)
            });
            retained_phase_allocations[0] += allocations;
            assert!(!changed);
            let (drawn, allocations) = crate::alloc_count::count_allocations(|| {
                app.link_preview
                    .as_mut()
                    .unwrap()
                    .draw(&mut canvas, layout, rect)
            });
            retained_phase_allocations[1] += allocations;
            assert!(drawn.is_ok());
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
            });
            retained_phase_allocations[2] += allocations;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::commit_auxiliary_paint(
                    app,
                    Some(1),
                    Some(std::time::Instant::now()),
                );
            });
            retained_phase_allocations[3] += allocations;
        }
        assert_eq!(
            retained_phase_allocations, [0; 4],
            "retained-hover poll/draw/stage/commit allocations"
        );
    }
    #[test]
    fn same_origin_links_reuse_preparation_identity_and_cached_provider() {
        let mut app = linked();
        let raw = app.source.replace("[[*Beta][beta]]", "[[*Alpha][beta]]");
        let resource = crate::resource::ResourceData::from_file(
            raw.as_bytes().to_vec(),
            None,
            app.buffer.path(),
        );
        let document = OutlineDocument::from_resource(
            crate::mode::mode_for(app.buffer.path()),
            resource,
            app.buffer.path(),
        )
        .unwrap();
        app = App::from_document(&document, app.buffer.path(), 100, 30);
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        let identity = app
            .link_preview
            .as_ref()
            .unwrap()
            .selected
            .as_ref()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .identity();
        let byte = app.source.rfind("*Alpha][beta]").unwrap();
        app.point = app
            .buffer
            .prepared_document()
            .position(byte, crate::document::Affinity::Before);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(
            app.link_preview
                .as_ref()
                .unwrap()
                .selected
                .as_ref()
                .unwrap()
                .preparation
                .as_ref()
                .unwrap()
                .identity(),
            identity
        );
        assert!(!app.link_preview_waiting());
    }

    #[test]
    fn no_target_retains_preview_until_mode_is_disabled() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        let point = app.source_point().cloned();
        let folds = app.folded.clone();
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_some());
        assert_eq!(app.source_point(), point.as_ref());
        assert_eq!(app.folded, folds);
        app.reflow(100, 30);
        app.link_preview.as_mut().unwrap().preview.settle_for_test();
        let shown = app
            .link_preview
            .as_ref()
            .unwrap()
            .preview
            .displayed_target()
            .unwrap()
            .clone();
        let plain_row = app
            .view
            .plain_rows()
            .position(|line| line.contains("plain row"))
            .unwrap();
        app.set_point_row(plain_row);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.frame_layout().link_preview.is_some());
        let companion = app.link_preview.as_ref().unwrap();
        assert_eq!(
            companion
                .preview
                .displayed_target()
                .unwrap()
                .preparation
                .as_ref()
                .unwrap()
                .identity(),
            shown.preparation.as_ref().unwrap().identity()
        );
        assert!(!companion.preview.waiting());
        app.toggle_link_preview();
        assert!(app.link_preview.is_none());
    }

    fn card_with_groups() -> App {
        let source = "#+TITLE: Card\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: C2, C3\n:END:\n* Body\nbody [[file:x.org][x]]\n";
        let path = std::path::Path::new("notes/C1/index.org");
        let resource =
            crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
        let document =
            OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
        App::from_document(&document, path, 100, 30)
    }
    fn owned_fact(target: &str) -> PreviewLink<'_> {
        PreviewLink {
            target,
            anchor: false,
            prepared_offset: 0,
            owned: true,
            minimum_columns: 0,
        }
    }
    #[test]
    fn owned_links_at_one_offset_select_separately() {
        let path = std::path::Path::new("/notes/C1/index.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), "* A\n", path);
        let mut companion = Companion::new();
        let update = |companion: &mut Companion, fact: PreviewLink<'_>| {
            companion.update(&document, Some(fact), path, &None, None, Duration::ZERO);
        };
        update(&mut companion, owned_fact("file:../C2/index.org"));
        let second = companion.generation;
        update(&mut companion, owned_fact("file:../C3/index.org"));
        assert_ne!(companion.generation, second, "C3 gets its own request");
        assert!(companion
            .offset
            .as_ref()
            .unwrap()
            .matches(&owned_fact("file:../C3/index.org")));
        assert!(!companion
            .offset
            .as_ref()
            .unwrap()
            .matches(&owned_fact("file:../C2/index.org")));
        // The same link again keeps its selection and allocates nothing to say so.
        let generation = companion.generation;
        let same = owned_fact("file:../C3/index.org");
        let key = companion.offset.clone().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(key.matches(&same));
            }
        });
        assert_eq!(allocations, 0);
        update(&mut companion, same);
        assert_eq!(companion.generation, generation);
        // A source link at the same offset and with the same text differs
        // from the owned link, in both directions.
        let source_fact = PreviewLink {
            owned: false,
            ..owned_fact("file:../C3/index.org")
        };
        assert!(!key.matches(&source_fact));
        update(&mut companion, source_fact);
        assert!(companion.offset.as_ref().unwrap().owned.is_none());
        assert!(!companion.offset.as_ref().unwrap().matches(&same));
        update(&mut companion, same);
        assert!(companion.offset.as_ref().unwrap().owned.is_some());
    }
    #[test]
    fn hovered_owned_links_replace_each_other_and_survive_reflow() {
        let mut app = card_with_groups();
        let row = app
            .view
            .plain_rows()
            .position(|row| row.starts_with("Groups:"))
            .unwrap();
        app.set_point_row(app.link_hits().last().unwrap().row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        let key = |app: &App| app.link_preview.as_ref().unwrap().offset.clone();
        let hover = |app: &mut App, nth: usize| {
            let hit = app.view.links_on(row)[nth];
            app.hovered_link = Some((hit.row, hit.start, hit.end));
            app.poll_link_preview(false, Duration::ZERO);
        };
        hover(&mut app, 0);
        let second = key(&app);
        assert_eq!(
            app.preview_link(true).unwrap().target,
            "file:../C2/index.org"
        );
        hover(&mut app, 1);
        let third = key(&app);
        assert_ne!(second, third);
        assert_eq!(
            app.preview_link(true).unwrap().target,
            "file:../C3/index.org"
        );
        // Leaving the link keeps the retained owned target through a reflow.
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(key(&app), third);
        let retained = RetainedLink::from_fact(owned_fact("file:../C3/index.org"));
        assert_eq!(retained.fact(&app).unwrap().target, "file:../C3/index.org");
        assert!(retained.fact(&app).unwrap().owned);
    }

    #[test]
    fn armed_owned_hover_retention_polls_without_allocating() {
        let mut app = card_with_groups();
        let row = app
            .view
            .plain_rows()
            .position(|row| row.starts_with("Groups:"))
            .unwrap();
        app.set_point_row(app.link_hits().last().unwrap().row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        for nth in [0, 1] {
            let hit = app.view.links_on(row)[nth];
            app.hovered_link = Some((hit.row, hit.start, hit.end));
            app.poll_link_preview(false, Duration::ZERO);
        }
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        let companion = app.link_preview.as_ref().unwrap();
        assert!(companion.retained_hover.as_ref().unwrap().owned.is_some());
        let before = companion
            .retained_hover
            .as_ref()
            .unwrap()
            .owned
            .clone()
            .unwrap();
        // A hover that returns to the retained link reuses its allocation too.
        let hit = app.view.links_on(row)[1];
        app.hovered_link = Some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        for stationary_hover in [false, true] {
            app.hovered_link = stationary_hover.then_some((hit.row, hit.start, hit.end));
            app.poll_link_preview(false, Duration::ZERO);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.poll_link_preview(false, Duration::ZERO);
                }
            });
            assert_eq!(allocations, 0, "hover held: {stationary_hover}");
        }
        let after = app
            .link_preview
            .as_ref()
            .unwrap()
            .retained_hover
            .as_ref()
            .unwrap()
            .owned
            .clone()
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&before, &after));
    }
}
