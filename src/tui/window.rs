//! Frame-owned geometry. The live frame has one window; splits and focus
//! remain in the design spike until their commands land.

use super::{canvas::Rect, search_ui::PanelRows, ScreenSize, HEADER_ROWS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameId(pub usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowId(pub usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowRects {
    pub total: Rect,
    pub header: Rect,
    pub body: Rect,
    pub modeline: Rect,
}

/// A panel may have a prompt and no candidates (tree search).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PanelRequest {
    pub active: bool,
    pub rows: usize,
}

/// Menu geometry is independent of the buffer it previews. A future menu
/// command may request a side window; the layout policy can reserve columns
/// and return the same prompt/candidate rectangles, or adapt the bottom panel.
#[derive(Clone, Copy, Debug)]
pub(super) struct PanelRects {
    pub prompt: Rect,
    pub candidates: Rect,
    pub modeline: Rect,
}

impl PanelRects {
    /// Bottom-panel row API for existing frame menus. Candidate controllers
    /// do not choose the placement; future vertical menus use the rectangles.
    pub(super) fn rows(self) -> PanelRows {
        PanelRows {
            modeline: self.modeline.y,
            prompt: self.prompt.y,
            results: self.candidates.y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameLayout {
    // C251 will use these identities for frame-local focus routing.
    #[allow(dead_code)]
    pub frame: FrameId,
    #[allow(dead_code)] // C250 will route mouse input to this window.
    pub window: WindowId,
    pub rects: WindowRects,
    pub panel: PanelRects,
    pub echo: Rect,
}

impl FrameLayout {
    pub(super) fn single(size: ScreenSize, panel: PanelRequest, minimum_body: usize) -> Self {
        Self::in_rect(
            FrameId(0),
            WindowId(0),
            Rect {
                x: 0,
                y: 0,
                width: size.width,
                height: size.height,
            },
            panel,
            minimum_body,
        )
    }

    /// The minimum body preserves the existing document/tree one-row rule;
    /// source contents allow an empty body at tiny terminal heights. Canvas
    /// regions clip either policy to the real frame boundary.
    pub(super) fn in_rect(
        frame: FrameId,
        window: WindowId,
        rect: Rect,
        panel: PanelRequest,
        minimum_body: usize,
    ) -> Self {
        let body_height = rect
            .height
            .saturating_sub(HEADER_ROWS + 2 + panel.rows + usize::from(panel.active))
            .max(minimum_body);
        let header = Rect {
            height: HEADER_ROWS,
            ..rect
        };
        let body = Rect {
            y: rect.y + HEADER_ROWS,
            height: body_height,
            ..rect
        };
        let modeline = Rect {
            y: body.y + body.height,
            height: 1,
            ..rect
        };
        Self {
            frame,
            window,
            rects: WindowRects {
                total: Rect {
                    height: HEADER_ROWS + body_height + 1,
                    ..rect
                },
                header,
                body,
                modeline,
            },
            panel: PanelRects {
                modeline,
                prompt: Rect {
                    y: modeline.y + 1,
                    height: usize::from(panel.active),
                    ..rect
                },
                candidates: Rect {
                    y: modeline.y + 2,
                    height: panel.rows,
                    ..rect
                },
            },
            echo: Rect {
                y: rect.y + rect.height.saturating_sub(1),
                height: usize::from(rect.height > 0),
                ..rect
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_window_reserves_panel_and_echo_once() {
        for (width, height) in [(100, 30), (54, 30), (40, 10)] {
            for rows in [0, 3, 5] {
                for active in [false, true] {
                    let layout = FrameLayout::single(
                        ScreenSize { width, height },
                        PanelRequest { active, rows },
                        1,
                    );
                    assert_eq!(layout.rects.body.width, width);
                    assert_eq!(
                        layout.rects.body.height,
                        height.saturating_sub(3 + rows + usize::from(active)).max(1)
                    );
                    assert_eq!(layout.panel.rows().modeline, layout.rects.modeline.y);
                    assert_eq!(layout.panel.prompt.y, layout.rects.modeline.y + 1);
                    assert_eq!(layout.panel.candidates.y, layout.rects.modeline.y + 2);
                    assert_eq!(layout.echo.y, height - 1);
                }
            }
        }
    }

    #[test]
    fn layout_keeps_frame_identity_and_nonzero_origin() {
        let layout = FrameLayout::in_rect(
            FrameId(3),
            WindowId(7),
            Rect {
                x: 12,
                y: 4,
                width: 54,
                height: 30,
            },
            PanelRequest {
                active: true,
                rows: 5,
            },
            1,
        );
        assert_eq!((layout.frame, layout.window), (FrameId(3), WindowId(7)));
        assert_eq!(
            (
                layout.rects.body.x,
                layout.rects.body.y,
                layout.rects.body.height
            ),
            (12, 5, 21)
        );
        assert_eq!(
            (
                layout.rects.modeline.x,
                layout.panel.prompt.y,
                layout.panel.candidates.y,
                layout.echo.y
            ),
            (12, 27, 28, 33)
        );
    }

    #[test]
    fn tiny_frames_follow_explicit_body_policy_without_underflow() {
        for height in 0..5 {
            let size = ScreenSize { width: 0, height };
            assert_eq!(
                FrameLayout::single(size, PanelRequest::default(), 0)
                    .rects
                    .body
                    .height,
                height.saturating_sub(3)
            );
            assert_eq!(
                FrameLayout::single(size, PanelRequest::default(), 1)
                    .rects
                    .body
                    .height,
                height.saturating_sub(3).max(1)
            );
        }
    }
}
