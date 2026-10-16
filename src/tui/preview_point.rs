//! On-demand position reconstruction for an already presented preview.
//!
//! The caller supplies authority committed by the real presenter. The scratch
//! canvas reconstructs that same projection through its ordinary producer; it
//! is never published or treated as another terminal presentation.

use super::{
    buffer::{LandOnMark, StyledRows},
    buffer_store::BufferId,
    canvas::Canvas,
    cell_map::Witness,
    motion::{CursorWindow, PointMotion, VisualPoint, WindowRows},
    navigation::BufferKey,
    window::{FrameLayout, WindowPaint, WindowRef},
    App, FileMark,
};
use std::{io, time::Instant};

pub(super) enum PreviewCheckpoint {
    Mark(FileMark),
    Viewport(WindowRows),
}

/// Small answers supplied by the same view used for painting and motion.
pub(super) trait PreviewPoint:
    PointMotion + CursorWindow + WindowPaint + LandOnMark
{
    fn bind_window(&mut self, owner: WindowRef);
    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness;
    fn preview_location(&self, key: &BufferKey) -> FileMark;
    fn scroll_preview(&mut self, amount: isize) {
        self.scroll(amount);
    }
    fn preview_checkpoint(&mut self, key: &BufferKey) -> PreviewCheckpoint {
        PreviewCheckpoint::Mark(self.preview_location(key))
    }
    fn restore_preview_checkpoint(&mut self, checkpoint: &PreviewCheckpoint) {
        if let PreviewCheckpoint::Mark(mark) = checkpoint {
            self.restore_on_mark(mark);
        }
    }
    fn clear_preview_hover(&mut self) -> bool {
        false
    }
    fn preview_hover(
        &mut self,
        _mouse: crossterm::event::MouseEvent,
        _layout: FrameLayout,
    ) -> bool {
        false
    }
    fn prepared_action(
        &self,
        _position: &crate::document::PreparedPosition,
    ) -> Option<super::prepared_action::Action> {
        None
    }
    fn action_selection(&self) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        None
    }
    fn preview_point_supported(&self, _point: &VisualPoint) -> bool {
        true
    }
}

impl PreviewPoint for App {
    fn action_selection(&self) -> Option<&std::sync::Arc<super::prepared_action::Selection>> {
        self.action_selection.as_ref()
    }
    fn clear_preview_hover(&mut self) -> bool {
        super::buffer::LinkHover::clear_link_hover(self)
    }
    fn preview_hover(&mut self, mouse: crossterm::event::MouseEvent, layout: FrameLayout) -> bool {
        super::buffer::LinkHover::hover_link(
            self,
            mouse,
            layout,
            super::window::MouseTarget::Window(layout.window),
        )
    }

    fn prepared_action(
        &self,
        position: &crate::document::PreparedPosition,
    ) -> Option<super::prepared_action::Action> {
        (position.revision() == &self.buffer.prepared_document().revision())
            .then(|| App::prepared_action(self, position.byte()))
            .flatten()
    }

    fn bind_window(&mut self, owner: WindowRef) {
        self.frame_id = owner.frame;
        self.window_id = owner.window;
    }

    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness {
        let mut witness = self.position_witness(buffer, layout);
        if let Some(entries) = &self.entries {
            witness.top = entries.tree_top();
            witness.layout = entries.pointer_generation();
        }
        witness
    }

    fn preview_location(&self, key: &BufferKey) -> FileMark {
        super::mark_ring::file_location(self, None, &key.0, key.1.as_deref())
    }

    fn scroll_preview(&mut self, amount: isize) {
        if let Some(entries) = &mut self.entries {
            entries.scroll_preview(amount);
        } else {
            self.scroll(amount);
        }
    }

    fn preview_checkpoint(&mut self, key: &BufferKey) -> PreviewCheckpoint {
        if let Some(entries) = &mut self.entries {
            PreviewCheckpoint::Viewport(entries.preview_rows())
        } else {
            PreviewCheckpoint::Mark(self.preview_location(key))
        }
    }

    fn restore_preview_checkpoint(&mut self, checkpoint: &PreviewCheckpoint) {
        match checkpoint {
            PreviewCheckpoint::Mark(mark) => {
                self.restore_on_mark(mark);
            }
            PreviewCheckpoint::Viewport(rows) => {
                if let Some(entries) = &mut self.entries {
                    entries.restore_preview_rows(*rows);
                }
            }
        }
    }

    fn preview_point_supported(&self, point: &VisualPoint) -> bool {
        if self.entries.is_some() {
            return false;
        }
        let current = self.position_witness(point.witness.buffer, self.frame_layout());
        point.content_row(&current).is_some()
            && self
                .buffer
                .prepared_document()
                .position(point.target.hit.byte, point.target.hit.affinity)
                .is_some_and(|position| {
                    self.buffer
                        .prepared_document()
                        .resolve_position(&position)
                        .is_none_or(|origin| {
                            std::sync::Arc::ptr_eq(
                                &origin.source.resource,
                                self.buffer.prepared_document().resource(),
                            )
                        })
                })
    }
}

impl PreviewPoint for super::SourceView {
    fn clear_preview_hover(&mut self) -> bool {
        super::buffer::LinkHover::clear_link_hover(self)
    }
    fn preview_hover(&mut self, mouse: crossterm::event::MouseEvent, layout: FrameLayout) -> bool {
        super::buffer::LinkHover::hover_link(
            self,
            mouse,
            layout,
            super::window::MouseTarget::Window(layout.window),
        )
    }

    fn bind_window(&mut self, owner: WindowRef) {
        self.frame_id = owner.frame;
        self.window_id = owner.window;
    }

    fn preview_witness(&self, buffer: BufferId, layout: FrameLayout) -> Witness {
        self.position_witness(buffer, layout)
    }

    fn preview_location(&self, key: &BufferKey) -> FileMark {
        FileMark::source(&key.0, key.1.as_deref(), self.mark())
    }
}

/// Allocates only on the first click; no work is performed during ordinary draw.
#[derive(Default)]
pub(super) struct PointProjection {
    canvas: Option<Box<Canvas>>,
}

impl PointProjection {
    /// Resolve and install a clicked producer-proved point. Coordinates belong
    /// to the real frame, not to the preview's local content allocation.
    pub(super) fn click<V: PreviewPoint + StyledRows + ?Sized>(
        &mut self,
        view: &mut V,
        key: &BufferKey,
        committed: &Witness,
        layout: FrameLayout,
        row: usize,
        column: usize,
    ) -> io::Result<Option<FileMark>> {
        if view.geometry_pending()
            || layout.tree
            || view.preview_witness(committed.buffer, layout) != *committed
            || row < committed.body.y
            || row >= committed.body.y.saturating_add(committed.body.height)
            || column < committed.body.x
            || column >= committed.body.x.saturating_add(committed.body.width)
        {
            return Ok(None);
        }
        let width = layout.surface_width().max(
            layout
                .rects
                .total
                .x
                .saturating_add(layout.rects.total.width),
        );
        let height = layout.echo.y.saturating_add(layout.echo.height).max(
            layout
                .rects
                .total
                .y
                .saturating_add(layout.rects.total.height),
        );
        let canvas = self
            .canvas
            .get_or_insert_with(|| Box::new(Canvas::new(width, height)));
        canvas.begin_frame(width, height);
        canvas.positions.buffer = Some(committed.buffer);
        view.paint_leaf(canvas, layout, Instant::now())?;
        if view.geometry_pending() || view.preview_witness(committed.buffer, layout) != *committed {
            return Ok(None);
        }
        let Some(target) = canvas
            .positions
            .projected_pointer_cell(committed, row, column)
        else {
            return Ok(None);
        };
        let point = VisualPoint {
            witness: committed.clone(),
            target,
            goal_column: None,
        };
        if !view.cell_point_valid(&point) || !view.preview_point_supported(&point) {
            return Ok(None);
        }
        let previous = view.preview_location(key);
        view.put_cell_point(point);
        let location = view.preview_location(key);
        // Coordinate-only fallbacks do not prove the requested source point.
        // Source-origin preflight rejects redirects before mutation; this is a
        // defensive fallback if a provider cannot produce its promised mark.
        if location.mark.exact.is_none() {
            view.restore_on_mark(&previous);
            return Ok(None);
        }
        if let Some(state) = view.visibility_state() {
            state.explicit_motion();
        }
        Ok(Some(location))
    }
}

#[cfg(test)]
mod tests {
    use super::super::navigation::Navigation;
    use super::*;
    use std::path::Path;

    fn navigation(text: &str) -> Navigation {
        let path = Path::new("preview-point.org");
        Navigation::new(App::new(text, path, 54, 30), None, false, path.to_owned())
    }

    fn witness(nav: &Navigation) -> Witness {
        let buffer = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        nav.app.preview_witness(buffer, nav.app.frame_layout())
    }

    #[test]
    fn lazy_projection_resolves_unicode_and_wrapped_rows() {
        let text = "* Heading\nα界 é words words words words words words words words words words words words words words words words words tail\n";
        let mut nav = navigation(text);
        let mut projection = PointProjection::default();
        assert!(projection.canvas.is_none());
        let layout = nav.app.frame_layout();
        let committed = witness(&nav);
        let key = (Path::new("preview-point.org").to_owned(), None);
        let first = nav.app.view.plain_row(1);
        let alpha = first.find('α').unwrap();
        let column = committed.body.x + crate::render::visible_width(&first[..alpha]);
        let location = projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + 1,
                column,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            location
                .mark
                .exact
                .as_ref()
                .unwrap()
                .prepared()
                .unwrap()
                .byte(),
            text.find('α').unwrap()
        );
        assert!(projection.canvas.is_some());
        let last_row = (0..nav.app.view.source_lines.len())
            .find(|row| nav.app.view.plain_row(*row).contains("tail"))
            .unwrap();
        assert!(last_row > 1, "fixture must wrap");
        let last = nav.app.view.plain_row(last_row);
        let tail = last.find("tail").unwrap();
        let column = committed.body.x + crate::render::visible_width(&last[..tail]);
        let committed = witness(&nav);
        let location = projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + last_row,
                column,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            location
                .mark
                .exact
                .as_ref()
                .unwrap()
                .prepared()
                .unwrap()
                .byte(),
            text.find("tail").unwrap()
        );
    }

    #[test]
    fn stale_projection_and_blank_rows_are_rejected_without_motion() {
        let mut nav = navigation("* Heading\nα body\n");
        let key = (Path::new("preview-point.org").to_owned(), None);
        let layout = nav.app.frame_layout();
        let committed = witness(&nav);
        let before = nav.app.preview_location(&key);
        let mut projection = PointProjection::default();
        assert!(projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + committed.body.height - 1,
                committed.body.x
            )
            .unwrap()
            .is_none());
        assert_eq!(nav.app.preview_location(&key), before);
        let mut stale = committed.clone();
        stale.top += 1;
        assert!(projection
            .click(
                &mut nav.app,
                &key,
                &stale,
                layout,
                committed.body.y + 1,
                committed.body.x
            )
            .unwrap()
            .is_none());
        assert_eq!(nav.app.preview_location(&key), before);
    }

    #[test]
    fn literal_picker_clicks_keep_tab_and_crlf_byte_authority() {
        let nav = navigation("* Origin\n");
        let id = witness(&nav).buffer;
        let path = Path::new("preview-point.txt");
        let text = "\tα界 tail\r\nsecond\r\n";
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = super::super::FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = super::super::SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            54,
            30,
            Some(super::super::buffer::PickerRows {
                rows: 8,
                contents_only: true,
                current_line: false,
            }),
            resource,
        )
        .unwrap();
        let layout = view.frame_layout();
        let committed = view.preview_witness(id, layout);
        let key = (path.to_owned(), None);
        let mut projection = PointProjection::default();
        let mut canvas = Canvas::new(54, 30);
        canvas.positions.buffer = Some(id);
        view.paint_leaf(&mut canvas, layout, Instant::now())
            .unwrap();
        let target = (committed.body.x..committed.body.x + committed.body.width)
            .find_map(|column| {
                canvas
                    .positions
                    .projected_pointer_cell(&committed, committed.body.y, column)
                    .filter(|target| target.hit.byte == text.find('α').unwrap())
            })
            .unwrap();
        let location = projection
            .click(
                &mut view,
                &key,
                &committed,
                layout,
                target.row,
                target.column,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            location
                .mark
                .exact
                .as_ref()
                .unwrap()
                .literal()
                .unwrap()
                .byte(),
            text.find('α').unwrap()
        );
        let committed = view.preview_witness(id, layout);
        let location = projection
            .click(
                &mut view,
                &key,
                &committed,
                layout,
                committed.body.y + 1,
                committed.body.x,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            location
                .mark
                .exact
                .as_ref()
                .unwrap()
                .literal()
                .unwrap()
                .byte(),
            text.find("second").unwrap()
        );
    }

    #[test]
    fn included_resource_click_is_rejected_before_point_mutation() {
        use crate::document::{
            origins::{Mapping, Origins, Run, Snapshot},
            Literals, Projection,
        };
        let text = "* Host\nmember body\n";
        let member_text = "member body\n";
        let member = std::sync::Arc::new(Snapshot {
            path: Path::new("member.org").to_owned(),
            resource: crate::resource::ResourceData::new(member_text.as_bytes().to_vec(), None),
        });
        let offset = text.find("member").unwrap();
        let document = crate::document::OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(text),
                literals: Literals::default(),
                origins: Some(
                    Origins::new(
                        text,
                        vec![Run {
                            prepared: offset..text.len(),
                            source: member,
                            mapping: Mapping::Copied { start: 0 },
                        }],
                    )
                    .unwrap(),
                ),
            },
        )
        .unwrap();
        let path = Path::new("host.org");
        let app = App::from_document(&document, path, 54, 30);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let committed = witness(&nav);
        let layout = nav.app.frame_layout();
        let key = (path.to_owned(), None);
        let before = nav.app.preview_location(&key);
        let mut projection = PointProjection::default();
        assert!(projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + 1,
                committed.body.x
            )
            .unwrap()
            .is_none());
        assert_eq!(nav.app.preview_location(&key), before);
    }

    #[test]
    fn loaded_org_picker_click_after_wheel_retains_exact_point() {
        let text = (0..100)
            .map(|row| format!("* ROW_{row:03} preview content\n"))
            .collect::<String>();
        let fixture = crate::test_fixtures::FixtureDir::new(&[("preview.org", text.as_bytes())]);
        let path = fixture.path().join("preview.org");
        let key = (path.clone(), None);
        let permit = crate::worker::WorkerPermit::for_test();
        let request = super::super::preview::Request {
            target: super::super::preview::Target {
                key: key.clone(),
                landing: super::super::preview::Landing::Start,
                text: None,
                preparation: None,
                search: None,
            },
            width: 100,
            height: 30,
            picker: super::super::buffer::PickerRows {
                rows: 8,
                contents_only: true,
                current_line: false,
            },
        };
        let mut buffer = super::super::navigation::load_preview(&permit, &request).unwrap();
        let id = witness(&navigation("* Host\n")).buffer;
        let view = buffer.view_mut();
        for _ in 0..8 {
            view.scroll(1);
        }
        let layout = buffer.frame_layout();
        let view = buffer.view_mut();
        let committed = view.preview_witness(id, layout);
        let mut projection = PointProjection::default();
        let clicked = projection
            .click(
                view,
                &key,
                &committed,
                layout,
                committed.body.y,
                committed.body.x + 2,
            )
            .unwrap();
        assert!(
            clicked.is_some(),
            "loaded file preview must resolve clicked heading"
        );
        assert_eq!(clicked.unwrap().source_mark().line, 9);
        let auxiliary_request = super::super::preview::Request {
            width: 59,
            height: 27,
            picker: super::super::buffer::PickerRows {
                rows: 0,
                contents_only: true,
                current_line: false,
            },
            ..request
        };
        let mut buffer =
            super::super::navigation::load_preview(&permit, &auxiliary_request).unwrap();
        for _ in 0..8 {
            buffer.view_mut().scroll(1);
        }
        let owner = super::super::window::WindowRef {
            frame: super::super::window::FrameId(0),
            window: super::super::window::WindowId::FIRST,
        };
        let layout = FrameLayout::in_rect(
            owner.frame,
            owner.window,
            super::super::canvas::Rect {
                x: 41,
                y: 1,
                width: 59,
                height: 27,
            },
            super::super::window::PanelRequest::default(),
            0,
        );
        let view = buffer.view_mut();
        view.bind_window(owner);
        let committed = view.preview_witness(id, layout);
        let clicked = projection
            .click(
                view,
                &key,
                &committed,
                layout,
                committed.body.y,
                committed.body.x + 2,
            )
            .unwrap();
        assert!(
            clicked.is_some(),
            "placed auxiliary file preview must resolve clicked heading"
        );
        assert_eq!(clicked.unwrap().source_mark().line, 9);
    }
}
