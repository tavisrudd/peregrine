//! Frame-owned geometry and focus. The live frame has one window; splits
//! remain in the design spike until their commands land.

use crossterm::event::MouseEvent;

use super::{canvas::Rect, search_ui::PanelRows, ScreenSize, HEADER_ROWS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameId(pub usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowId(pub usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FocusTarget {
    Window(WindowId),
}

/// Selection is retained by the frame independently of its geometry and
/// buffer switches. Focus changes go through `select_window` only.
pub(super) struct Frame {
    id: FrameId,
    selected: WindowId,
    focus: FocusTarget,
}

impl Frame {
    pub(super) fn new(id: FrameId, selected: WindowId) -> Self {
        Self {
            id,
            selected,
            focus: FocusTarget::Window(selected),
        }
    }

    pub(super) fn selected(&self) -> WindowId {
        self.selected
    }

    pub(super) fn focused<T>(&self, modes: impl FnOnce(WindowId) -> T) -> T {
        match self.focus {
            FocusTarget::Window(window) => modes(window),
        }
    }

    /// The caller clears transient input state when this returns true.
    pub(super) fn select_window(&mut self, window: WindowId) -> bool {
        let focus = FocusTarget::Window(window);
        self.selected = window;
        if self.focus == focus {
            return false;
        }
        self.focus = focus;
        true
    }

    pub(super) fn owns(&self, layout: FrameLayout) -> bool {
        self.id == layout.frame
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MouseTarget {
    Window(WindowId),
    Frame(FrameId),
}

/// Coordinates belong to the target's allocation, with the window header
/// at row zero. Frame panels keep frame-local coordinates, independently
/// of the buffer they preview. The single window shares its frame's origin.
#[derive(Clone, Copy, Debug)]
pub(super) struct RoutedMouse {
    pub target: MouseTarget,
    pub event: MouseEvent,
}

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
    pub frame: FrameId,
    pub window: WindowId,
    pub rects: WindowRects,
    pub panel: PanelRects,
    pub echo: Rect,
}

impl FrameLayout {
    /// Route against the presented layout, clipping synthetic minimum-body
    /// rows to the surface. The echo and panel belong to the frame even when
    /// they overlap a window's minimum geometry in a tiny terminal.
    pub(super) fn route_mouse(self, mouse: MouseEvent) -> Option<RoutedMouse> {
        let contains = |rect: Rect| {
            (mouse.column as usize)
                .checked_sub(rect.x)
                .is_some_and(|x| x < rect.width)
                && (mouse.row as usize)
                    .checked_sub(rect.y)
                    .is_some_and(|y| y < rect.height)
        };
        // The reserved echo row bounds the frame; keep no duplicate rectangle
        // in the layout copied by every draw.
        let surface = Rect {
            height: self.echo.y.saturating_sub(self.rects.total.y) + self.echo.height,
            ..self.rects.total
        };
        if !contains(surface) {
            return None;
        }
        let target = if contains(self.echo)
            || contains(self.panel.prompt)
            || contains(self.panel.candidates)
        {
            MouseTarget::Frame(self.frame)
        } else if contains(self.rects.total) {
            MouseTarget::Window(self.window)
        } else {
            MouseTarget::Frame(self.frame)
        };
        let origin = match target {
            MouseTarget::Window(_) => self.rects.total,
            MouseTarget::Frame(_) => surface,
        };
        Some(RoutedMouse {
            target,
            event: MouseEvent {
                column: (mouse.column as usize - origin.x) as u16,
                row: (mouse.row as usize - origin.y) as u16,
                ..mouse
            },
        })
    }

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
    use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

    #[test]
    fn mouse_routing_uses_target_origins_and_half_open_bounds() {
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
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            for (row, target) in [
                (4, MouseTarget::Window(WindowId(7))),
                (5, MouseTarget::Window(WindowId(7))),
                (26, MouseTarget::Window(WindowId(7))),
                (27, MouseTarget::Frame(FrameId(3))),
                (28, MouseTarget::Frame(FrameId(3))),
                (29, MouseTarget::Frame(FrameId(3))),
                (33, MouseTarget::Frame(FrameId(3))),
            ] {
                let mouse = MouseEvent {
                    kind,
                    row,
                    column: 65,
                    modifiers: KeyModifiers::ALT,
                };
                let routed = layout.route_mouse(mouse).unwrap();
                assert_eq!(routed.target, target);
                assert_eq!(
                    routed.event,
                    MouseEvent {
                        row: row - 4,
                        column: 53,
                        ..mouse
                    }
                );
            }
        }
        for (row, column) in [(3, 12), (4, 11), (34, 12), (4, 66)] {
            assert!(layout
                .route_mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    row,
                    column,
                    modifiers: KeyModifiers::NONE,
                })
                .is_none());
        }
    }

    #[test]
    fn mouse_routing_clips_tiny_frames_and_does_not_allocate() {
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: 0,
            column: 0,
            modifiers: KeyModifiers::NONE,
        };
        for height in 0..4 {
            let layout =
                FrameLayout::single(ScreenSize { width: 1, height }, PanelRequest::default(), 1);
            assert_eq!(layout.route_mouse(mouse).is_some(), height > 0);
            if height > 0 {
                assert_eq!(
                    layout
                        .route_mouse(MouseEvent {
                            row: height as u16 - 1,
                            ..mouse
                        })
                        .unwrap()
                        .target,
                    MouseTarget::Frame(FrameId(0))
                );
            }
            assert!(layout
                .route_mouse(MouseEvent {
                    row: height as u16,
                    ..mouse
                })
                .is_none());
        }
        let layout = FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest::default(),
            1,
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for row in 0..30 {
                std::hint::black_box(layout.route_mouse(MouseEvent { row, ..mouse }));
            }
        });
        assert_eq!(allocations, 0);
    }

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
