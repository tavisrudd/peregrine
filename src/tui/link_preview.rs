//! Passive link selection over the shared preview engine and frame policy.
use super::{
    buffer::{LineLinks, PreviewLink, SelectedLink},
    canvas::{Canvas, Rect},
    motion::PointMotion,
    preview::{AuxiliaryPreview, PreviewOptions, Target},
    window::{FrameLayout, LinkPreviewSpace},
    App, Navigation,
};
use crate::document::{OutlineDocument, PreparedRevision};
use std::{collections::VecDeque, io, time::Duration};

mod target;

/// Window-local intent. The preview engine owns its provisional interpretation,
/// requests and publication; this owner supplies only selection and placement.
pub(super) struct Companion {
    preview: AuxiliaryPreview,
    revision: Option<PreparedRevision>,
    offset: Option<(usize, bool)>,
    selected: Option<Target>,
    generation: u64,
    visible: bool,
    requests: VecDeque<CachedTarget>,
    anchor: Option<crate::document::PreparedPosition>,
    surface: (usize, usize),
    layout_epoch: Option<LayoutEpoch>,
    hover: Option<(usize, usize, usize)>,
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
    origin: Option<std::sync::Arc<crate::document::origins::Snapshot>>,
    target_text: String,
    target: Target,
}
impl Companion {
    fn new() -> Self {
        Self {
            preview: AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION),
            revision: None,
            offset: None,
            selected: None,
            generation: 0,
            visible: false,
            requests: VecDeque::new(),
            anchor: None,
            surface: (0, 0),
            layout_epoch: None,
            hover: None,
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
        let offset = fact.map(|fact| (fact.prepared_offset, fact.anchor));
        let revision = document.revision();
        let changed = self.offset != offset || self.revision.as_ref() != Some(&revision);
        if changed {
            self.offset = offset;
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
                    let cached = self
                        .requests
                        .iter()
                        .find(|cached| {
                            cached.target_text == label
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
                            let target = target::request(
                                document.clone(),
                                SelectedLink {
                                    target: label.clone(),
                                    prepared_offset: Some(fact.prepared_offset),
                                },
                                (path.to_owned(), resource_revision.clone()),
                                self.generation,
                            );
                            if self.requests.len() == 4 {
                                self.requests.pop_front();
                            }
                            self.requests.push_back(CachedTarget {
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
    fn update_placement(&mut self, rect: Option<Rect>, interval: Duration, changed: bool) -> bool {
        let visible = rect.is_some();
        let visibility_changed = self.visible != visible;
        if !visible && self.visible {
            self.preview.suspend();
        }
        self.visible = visible;
        if let (Some(rect), Some(target)) = (rect, self.selected.as_ref()) {
            let fit = super::window::InsetWindow::new(rect).fit;
            self.preview.set_frame_interval(interval);
            if changed || visibility_changed {
                self.preview.select(target.clone(), fit.width, fit.height);
            } else {
                self.preview.resize(fit.width, fit.height);
            }
        }
        changed | visibility_changed | (visible && self.preview.poll())
    }
    pub(super) fn waiting(&self) -> bool {
        self.visible && self.preview.waiting()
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
        let inset = super::window::InsetWindow::new(rect);
        let layout = Self::provider_layout(owner, rect);
        // Status never overwrites provider chrome. Errors occupy the body below
        // the blank header; loading leaves the shown provider intact.
        if let Some(error) = self.preview.error() {
            {
                let mut pane = canvas.region(layout.rects.body);
                pane.text(0, 0, error, layout.rects.body.width);
            }
            super::window::draw_box_border(canvas, inset.border, &super::faces::PREVIEW_BORDER);
            return Ok(());
        }
        self.preview.draw_in(canvas, layout)?;
        super::window::draw_box_border(canvas, inset.border, &super::faces::PREVIEW_BORDER);
        Ok(())
    }
    fn provider_layout(owner: FrameLayout, rect: Rect) -> FrameLayout {
        super::window::InsetWindow::new(rect)
            .layout(owner)
            .with_preview_chrome(true)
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
        if let Some(rect) = layout
            .link_preview
            .filter(|_| self.visible && self.preview.error().is_none())
        {
            self.preview
                .stage_paint(owner, Self::provider_layout(layout, rect));
        }
    }
    pub(super) fn commit_paint(&mut self, serial: Option<u64>) {
        self.preview.commit_paint(serial);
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
            self.link_preview = Some(Box::new(Companion::new()));
        }
    }
    pub(super) fn poll_link_preview(&mut self, covered: bool, interval: Duration) -> bool {
        let Some(mut companion) = self.link_preview.take() else {
            return false;
        };
        // Incomplete host projections do not establish absence of a link. Keep
        // the last settled intent while still updating cover and placement.
        if self.viewport_preview.is_some() || self.reflow_pending() {
            let covered_changed = self.link_preview_covered != covered;
            self.link_preview_covered = covered;
            if companion.revision.as_ref() != Some(&self.buffer.document.revision()) {
                let was_visible = companion.visible;
                companion.suspend();
                self.link_preview = Some(companion);
                return covered_changed | was_visible;
            }
            let changed =
                companion.update_placement(self.frame_layout().link_preview, interval, false);
            self.link_preview = Some(companion);
            return covered_changed | changed;
        }
        let previous_minimum = self.link_preview_min_columns;
        let layout_epoch = LayoutEpoch {
            folds: self.buffer.shared.layout_generation(),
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
        let revision = self.buffer.document.revision();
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
        let fact = self.preview_link(true);
        companion.hover = self.hovered_link;
        companion.layout_epoch = Some(layout_epoch);
        companion.anchor = point;
        companion.surface = (self.width, self.height);
        let minimum = fact.map_or(40, |fact| fact.minimum_columns.max(40));
        self.link_preview_min_columns = self.link_preview_min_columns.max(minimum);
        let changed_intent = self.link_preview_covered != covered
            || previous_minimum != self.link_preview_min_columns
            || self.link_preview_space == LinkPreviewSpace::Disabled;
        self.link_preview_space = LinkPreviewSpace::RightOrBelow;
        self.link_preview_covered = covered;
        if changed_intent {
            self.keep_point_visible();
        }
        let layout = self.frame_layout();
        let fact = self.preview_link(true);
        let changed = companion.update(
            &self.buffer.document,
            fact,
            &self.path,
            &self.buffer.resource.revision,
            layout.link_preview,
            interval,
        );
        self.link_preview = Some(companion);
        changed_intent | changed
    }
    pub(super) fn link_preview_waiting(&self) -> bool {
        self.link_preview
            .as_ref()
            .is_some_and(|preview| preview.waiting())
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
            let inset = super::super::window::InsetWindow::new(rect);
            let provider = inset.layout(layout);
            for row in provider.rects.total.y..provider.rects.total.y + provider.rects.total.height
            {
                let text = canvas.row_text(row);
                assert!(text
                    .chars()
                    .skip(provider.rects.total.x)
                    .take(provider.rects.total.width)
                    .all(char::is_whitespace));
            }
            assert!(canvas.row_text(rect.y).contains('┌'));
            assert!(canvas.row_text(rect.y + rect.height - 1).trim().is_empty());
        }
    }

    #[test]
    fn error_starts_below_border_without_header() {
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
    fn ready_companion_uses_full_pane_without_duplicate_target_label() {
        let mut app = linked();
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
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
        assert!(matches!(
            nav.bury_buffer(100, 30),
            Some(super::super::navigation::Visit::Shown)
        ));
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
        let offset = app.link_preview.as_ref().unwrap().offset;
        app.viewport_preview = Some(super::super::ViewportPreview {
            lines: Vec::new(),
            source_lines: Vec::new(),
            code_blocks: Vec::new(),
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
        assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrBelow);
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
        app.buffer.document = OutlineDocument::from_source(
            app.buffer.document.mode(),
            "* Replacement\nUnlinked body\n",
            &app.path,
        );
        app.rendered_width = usize::MAX;
        assert!(app.reflow_pending());
        app.poll_link_preview(false, Duration::ZERO);
        let companion = app.link_preview.as_ref().unwrap();
        assert_eq!(companion.revision, old_revision);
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
            app.buffer.document.mode(),
            "* Replacement\nUnlinked body\n",
            &app.path,
        );
        let rect = app.frame_layout().link_preview;
        let path = app.path.clone();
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
        app.buffer.shared.set_fill_column(Some(60));
        app.reflow(100, 30);
        assert!(app.poll_link_preview(false, Duration::ZERO));
        assert_eq!(app.link_preview_min_columns, 40);
        assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrBelow);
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
        assert!(preview.y >= layout.rects.body.y + layout.rects.body.height);
        assert_eq!(app.source_point(), point.as_ref());
        let target = app.link_preview.as_ref().unwrap().offset;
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
            .document
            .position(byte, crate::document::Affinity::Before);
        assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
        let hit = app.view.links_on(row).first().unwrap();
        app.hovered_link = Some((row, hit.start, hit.end));
        assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
        assert_eq!(app.preview_link(true).unwrap().target, "*Alpha");
    }
    #[test]
    fn hover_overrides_point_and_leaving_restores_it() {
        let mut app = linked();
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(100, 30);
        let byte = app.source.find("*Beta][beta]").unwrap();
        app.point = app
            .buffer
            .document
            .position(byte, crate::document::Affinity::Before);
        app.poll_link_preview(false, Duration::ZERO);
        let point = app.source_point().cloned();
        let beta = app.link_preview.as_ref().unwrap().offset;
        let hit = app.view.links_on(row).first().unwrap();
        app.hovered_link = Some((row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        assert_ne!(app.link_preview.as_ref().unwrap().offset, beta);
        assert_eq!(app.source_point(), point.as_ref());
        app.hovered_link = None;
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
        assert_eq!(app.source_point(), point.as_ref());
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
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                assert!(!app.poll_link_preview(false, Duration::ZERO));
                app.link_preview
                    .as_mut()
                    .unwrap()
                    .draw(&mut canvas, layout, rect)
                    .unwrap();
                super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
                super::super::window::WindowPaint::commit_auxiliary_paint(app, Some(1));
            }
        });
        assert_eq!(allocations, 0);
        let plain = app
            .view
            .plain_rows()
            .position(|row| row.contains("plain row"))
            .unwrap();
        app.set_point_row(plain);
        app.poll_link_preview(false, Duration::ZERO);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                assert!(!app.poll_link_preview(false, Duration::ZERO));
                app.link_preview
                    .as_mut()
                    .unwrap()
                    .draw(&mut canvas, layout, rect)
                    .unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn same_origin_links_reuse_preparation_identity_and_cached_provider() {
        let mut app = linked();
        let raw = app.source.replace("[[*Beta][beta]]", "[[*Alpha][beta]]");
        let resource =
            crate::resource::ResourceData::from_file(raw.as_bytes().to_vec(), None, &app.path);
        let document =
            OutlineDocument::from_resource(crate::mode::mode_for(&app.path), resource, &app.path)
                .unwrap();
        app = App::from_document(&document, &app.path, 100, 30);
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
            .document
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
}
