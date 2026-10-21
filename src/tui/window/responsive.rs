//! The frame's responsive decisions, resolved to its existing immutable layout.
//! Features supply space intent; formatting and state ownership remain local.

mod fitting;
pub(in crate::tui) use fitting::{MeasuredItems, ModalLayout, ModalRequest, PrefixMenuFit};

mod presentation;
pub(in crate::tui) use presentation::{
    DisplayRequirement, IconLabelRequest, LocationScope, MarkContextRequest,
    MarkLocationBudgetRequest, MarkLocationFitRequest, QueryPromptRequest, RightNoticeDecision,
    RightNoticeRequest,
};

use super::{
    CompanionLayout, FrameId, FrameLayout, PanelRects, PanelRequest, Rect, ScreenSize, WindowId,
    WindowRects, HEADER_ROWS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum CandidateCapacity {
    LineMatches,
    HalfFrame,
    Maximum(usize),
    NativeOutline,
    Exact(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct PanelSpace {
    pub active: bool,
    pub capacity: CandidateCapacity,
}

impl PanelSpace {
    fn exact_for_layout(active: bool, rows: usize) -> Self {
        Self {
            active,
            capacity: CandidateCapacity::Exact(rows),
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn exact(active: bool, rows: usize) -> Self {
        Self {
            active,
            capacity: CandidateCapacity::Exact(rows),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct BodyMinimum(pub usize);

/// Whether the origin window requests a passive link-preview allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) enum LinkPreviewSpace {
    #[default]
    Disabled,
    // Policy regressions isolate right placement from top fallback.
    #[cfg(test)]
    RightOnly,
    RightOrAbove,
    Below,
}

/// Geometry for the existing contents/outline pair, not an arbitrary window tree.
/// The outline companion is addressed as a pane of its owning window.
#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct LayoutRequest {
    pub frame: FrameId,
    pub window: WindowId,
    pub surface: Rect,
    pub panel: PanelSpace,
    pub minimum_body: BodyMinimum,
    pub companion: bool,
    pub link_preview: LinkPreviewSpace,
    /// Contents columns needed to retain the selected visual-row link.
    pub link_preview_min_columns: usize,
    pub(super) focus_tree: Option<bool>,
    /// The companion's width as its window's divider drag left it.
    pub tree_share: Option<super::TreeShare>,
}

impl LayoutRequest {
    pub(in crate::tui) fn for_screen(
        size: ScreenSize,
        panel: PanelSpace,
        minimum_body: BodyMinimum,
        companion: bool,
    ) -> Self {
        Self {
            frame: FrameId(0),
            window: WindowId::FIRST,
            surface: Rect {
                x: 0,
                y: 0,
                width: size.width,
                height: size.height,
            },
            panel,
            minimum_body,
            companion,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        }
    }

    pub(in crate::tui) fn focused(mut self, tree: bool) -> Self {
        self.focus_tree = Some(tree);
        self
    }
}

pub(in crate::tui) struct ResponsivePolicy;

/// A tree companion beside its contents is at least this wide.
const MIN_TREE_COLUMNS: usize = 28;
/// The contents a summoned tree leaves beside it. The tree's own rule: the
/// window minimum setting does not change it.
const MIN_CONTENTS_COLUMNS: usize = 40;

impl ResponsivePolicy {
    /// Shared terminal-width heuristic until device detection is available.
    pub(in crate::tui) fn phone_width(columns: usize) -> bool {
        columns <= 60
    }

    pub(in crate::tui) fn candidate_rows(height: usize, capacity: CandidateCapacity) -> usize {
        match capacity {
            CandidateCapacity::LineMatches => height.saturating_sub(8).min(8),
            CandidateCapacity::HalfFrame => (height / 2).min(height.saturating_sub(5)),
            CandidateCapacity::Maximum(maximum) => {
                maximum.min(height / 2).min(height.saturating_sub(5))
            }
            CandidateCapacity::NativeOutline => height.saturating_sub(3) / 2,
            CandidateCapacity::Exact(rows) => rows,
        }
    }

    pub(in crate::tui) fn resolve(request: LayoutRequest) -> FrameLayout {
        let panel = PanelRequest {
            active: request.panel.active,
            rows: Self::candidate_rows(request.surface.height, request.panel.capacity),
        };
        let mut layout = Self::resolve_rect(
            request.frame,
            request.window,
            request.surface,
            panel,
            request.minimum_body.0,
        );
        match Self::companion_layout(
            request.surface.width,
            layout.rects.body.height,
            request.companion,
            request.tree_share,
        ) {
            CompanionLayout::Hidden => {}
            CompanionLayout::Whole => {
                layout.tree = true;
            }
            CompanionLayout::Beside { tree_width } => {
                let tree = Rect {
                    width: tree_width,
                    height: layout.rects.modeline.y.saturating_sub(request.surface.y),
                    ..layout.rects.total
                };
                layout.companion = Some(WindowRects {
                    total: tree,
                    header: Rect {
                        height: HEADER_ROWS,
                        ..tree
                    },
                    body: Rect {
                        y: tree.y + HEADER_ROWS,
                        height: tree.height.saturating_sub(HEADER_ROWS),
                        ..tree
                    },
                    modeline: Rect {
                        height: 0,
                        ..layout.rects.modeline
                    },
                });
                layout.divider = Some(Rect {
                    x: request.surface.x + tree_width,
                    width: 1,
                    ..tree
                });
                let contents_extent = tree_width + 1;
                let contents_x = request.surface.x + contents_extent;
                for rect in [
                    &mut layout.rects.total,
                    &mut layout.rects.header,
                    &mut layout.rects.body,
                ] {
                    rect.x = contents_x;
                    rect.width = request.surface.width.saturating_sub(contents_extent);
                }
            }
        }
        layout.panel_space = request.panel;
        layout.link_preview_space = request.link_preview;
        layout.link_preview_min_columns = request.link_preview_min_columns;
        layout = layout.focused(request.focus_tree.unwrap_or(layout.tree));
        Self::allocate_link_preview(&mut layout, panel.active);
        layout
    }

    /// Allocate only the contents body after the outline and frame chrome.
    /// The passive pane has no focus or mouse target of its own.
    pub(super) fn allocate_link_preview(layout: &mut FrameLayout, panel_active: bool) {
        layout.link_preview = None;
        if layout.link_preview_space == LinkPreviewSpace::Disabled
            || (layout.tree && layout.companion.is_none())
        {
            return;
        }
        let body = layout.rects.body;
        if layout.link_preview_space == LinkPreviewSpace::Below {
            if !panel_active && body.width >= 20 && body.height >= 8 {
                // Keep a usable box on short terminals; larger inspections
                // give four rows back to the host compared with half-height.
                let height = (body.height / 2).saturating_sub(4).max(4);
                layout.rects.body.height = body.height - height;
                layout.link_preview = Some(Rect {
                    y: body.y + body.height - height,
                    height,
                    ..body
                });
            }
            return;
        }
        // Reserve an ordinary preview header/modeline and usable source rows.
        const MIN_PREVIEW_COLUMNS: usize = 28;
        let right_minimum = layout
            .link_preview_min_columns
            .checked_add(1 + MIN_PREVIEW_COLUMNS);
        if body.width >= 80
            && body.height >= 6
            && right_minimum.is_some_and(|minimum| body.width >= minimum)
        {
            let contents_width = ((body.width - 1) / 2).max(layout.link_preview_min_columns);
            layout.rects.body.width = contents_width;
            layout.link_preview = Some(Rect {
                x: body.x.saturating_add(contents_width).saturating_add(1),
                width: body.width.saturating_sub(contents_width + 1),
                ..body
            });
        } else if layout.link_preview_space == LinkPreviewSpace::RightOrAbove
            && !panel_active
            && body.width >= 20
            && body.height >= 12
        {
            let preview_height = body.height.div_ceil(2);
            layout.link_preview = Some(Rect {
                y: layout.rects.header.y,
                height: preview_height,
                ..body
            });
            layout.rects.header.y = layout.rects.header.y.saturating_add(preview_height);
            layout.rects.body.y = body.y.saturating_add(preview_height);
            layout.rects.body.height = body.height.saturating_sub(preview_height);
        }
    }

    /// Beside its contents the summoned tree takes 30 percent of the window,
    /// 28 to 48 columns, or the width a divider drag chose (`share`), kept
    /// between the tree's 28 columns and a contents of at least
    /// [`MIN_CONTENTS_COLUMNS`] (window plan, decision-tree-border-drag).
    pub(in crate::tui) fn companion_layout(
        width: usize,
        body_rows: usize,
        summoned: bool,
        share: Option<super::TreeShare>,
    ) -> CompanionLayout {
        const MIN_COLUMNS: usize = 100;
        const MIN_BODY_ROWS: usize = 8;
        const MAX_TREE_COLUMNS: usize = 48;
        if !summoned {
            CompanionLayout::Hidden
        } else if width >= MIN_COLUMNS && body_rows >= MIN_BODY_ROWS {
            CompanionLayout::Beside {
                tree_width: match share {
                    None => (width / 10 * 3 + width % 10 * 3 / 10)
                        .clamp(MIN_TREE_COLUMNS, MAX_TREE_COLUMNS),
                    Some(share) => Self::tree_columns(width, share.columns_in(width)),
                },
            }
        } else {
            CompanionLayout::Whole
        }
    }

    /// `columns` kept within the widths a tree beside contents can take in
    /// a window `width` columns wide.
    pub(in crate::tui) fn tree_columns(width: usize, columns: usize) -> usize {
        let widest = width
            .saturating_sub(1 + MIN_CONTENTS_COLUMNS)
            .max(MIN_TREE_COLUMNS);
        columns.clamp(MIN_TREE_COLUMNS, widest)
    }

    fn resolve_rect(
        frame: FrameId,
        window: WindowId,
        rect: Rect,
        panel: PanelRequest,
        minimum_body: usize,
    ) -> FrameLayout {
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
        FrameLayout {
            frame,
            window,
            active: true,
            input_active: true,
            companion: None,
            link_preview: None,
            link_preview_space: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            divider: None,
            tree: false,
            preamble_end: None,
            boundary_header: 0,
            prefix_menu: None,
            surface: rect,
            rects: WindowRects {
                total: Rect {
                    height: HEADER_ROWS + body_height + 1,
                    ..rect
                },
                header,
                body,
                modeline,
            },
            panel_space: PanelSpace::exact_for_layout(panel.active, panel.rows),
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

    fn link_layout(
        width: usize,
        height: usize,
        space: LinkPreviewSpace,
        panel: bool,
        tree: bool,
    ) -> FrameLayout {
        let mut request = LayoutRequest::for_screen(
            ScreenSize { width, height },
            PanelSpace::exact(panel, 0),
            BodyMinimum(1),
            tree,
        );
        request.link_preview = space;
        ResponsivePolicy::resolve(request)
    }

    #[test]
    fn below_preview_compacts_half_body_and_preserves_origin_chrome() {
        for width in [54, 100, 200] {
            let normal = link_layout(width, 30, LinkPreviewSpace::Disabled, false, false);
            let below = link_layout(width, 30, LinkPreviewSpace::Below, false, false);
            let preview = below.link_preview.unwrap();
            assert_eq!(below.rects.header, normal.rects.header);
            assert_eq!(below.rects.modeline, normal.rects.modeline);
            assert_eq!(below.echo, normal.echo);
            assert_eq!(below.rects.body.width, normal.rects.body.width);
            assert_eq!(preview.y, below.rects.body.y + below.rects.body.height);
            assert_eq!(
                preview.height + below.rects.body.height,
                normal.rects.body.height
            );
            assert_eq!(
                preview.height,
                (normal.rects.body.height / 2).saturating_sub(4).max(4)
            );
        }
        assert!(link_layout(54, 30, LinkPreviewSpace::Below, true, false)
            .link_preview
            .is_none());
    }
    #[test]
    fn link_preview_preserves_chrome_and_yields_top_to_panels() {
        let wide = link_layout(100, 30, LinkPreviewSpace::RightOnly, false, false);
        let preview = wide.link_preview.unwrap();
        assert_eq!(
            (wide.rects.body.width, preview.x, preview.width),
            (49, 50, 50)
        );
        assert_eq!((preview.y, preview.height), (1, 27));
        assert_eq!(
            (wide.rects.header.width, wide.rects.modeline.width),
            (100, 100)
        );
        assert_eq!(wide.echo.y, 29);
        let phone = link_layout(54, 30, LinkPreviewSpace::RightOrAbove, false, false);
        assert_eq!(phone.rects.body.height, 13);
        assert_eq!(
            phone.link_preview.unwrap(),
            Rect {
                x: 0,
                y: 0,
                width: 54,
                height: 14
            }
        );
        assert!(
            link_layout(54, 30, LinkPreviewSpace::RightOnly, false, false)
                .link_preview
                .is_none()
        );
        assert!(
            link_layout(54, 30, LinkPreviewSpace::RightOrAbove, true, false)
                .link_preview
                .is_none()
        );
        assert!(
            link_layout(100, 30, LinkPreviewSpace::RightOrAbove, true, false)
                .link_preview
                .is_some()
        );
        assert!(
            link_layout(54, 14, LinkPreviewSpace::RightOrAbove, false, false)
                .link_preview
                .is_none()
        );
        assert!(
            link_layout(19, 30, LinkPreviewSpace::RightOrAbove, false, false)
                .link_preview
                .is_none()
        );
    }

    #[test]
    fn link_preview_retains_long_visual_row_and_falls_back_when_it_cannot_fit() {
        let make = |width, space, columns| {
            let mut request = LayoutRequest::for_screen(
                ScreenSize { width, height: 30 },
                PanelSpace::exact(false, 0),
                BodyMinimum(1),
                false,
            );
            request.link_preview = space;
            request.link_preview_min_columns = columns;
            ResponsivePolicy::resolve(request)
        };
        let right = make(100, LinkPreviewSpace::RightOnly, 70);
        assert_eq!(right.rects.body.width, 70);
        assert_eq!(right.link_preview.unwrap().width, 29);
        let edge = make(99, LinkPreviewSpace::RightOnly, 70);
        assert_eq!(edge.link_preview.unwrap().width, 28);
        let hidden = make(98, LinkPreviewSpace::RightOnly, 70);
        assert!(hidden.link_preview.is_none());
        assert_eq!(hidden.rects.body.width, 98);
        let above = make(98, LinkPreviewSpace::RightOrAbove, 70);
        assert_eq!(above.rects.body.width, 98);
        assert_eq!(above.link_preview.unwrap().width, 98);
        assert!(above.link_preview.unwrap().y < above.rects.body.y);
        assert!(make(100, LinkPreviewSpace::RightOnly, usize::MAX)
            .link_preview
            .is_none());
        let shared = right.sharing_rows(make(100, LinkPreviewSpace::RightOnly, 40));
        assert_eq!(shared.rects.body.width, 70);
        assert_eq!(shared.link_preview.unwrap().width, 29);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(make(100, LinkPreviewSpace::RightOnly, 70));
                std::hint::black_box(make(98, LinkPreviewSpace::RightOrAbove, 70));
                std::hint::black_box(right.sharing_rows(hidden));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn link_preview_resolves_after_tree_and_never_replaces_whole_tree() {
        let beside = link_layout(160, 30, LinkPreviewSpace::RightOrAbove, false, true);
        let tree = beside.companion.unwrap();
        let preview = beside.link_preview.unwrap();
        assert!(preview.x > tree.total.x + tree.total.width);
        assert_eq!(
            beside.rects.body.width + 1 + preview.width,
            beside.rects.header.width
        );
        let narrow_contents = link_layout(100, 30, LinkPreviewSpace::RightOrAbove, false, true);
        assert!(narrow_contents.companion.is_some());
        assert!(narrow_contents.link_preview.unwrap().y < narrow_contents.rects.body.y);
        let whole = link_layout(54, 30, LinkPreviewSpace::RightOrAbove, false, true);
        assert!(whole.tree);
        assert!(whole.link_preview.is_none());
    }

    #[test]
    fn link_preview_geometry_is_bounded_at_nonzero_origins_without_allocations() {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [0, 1, 19, 20, 54, 79, 80, 100, 160] {
                for height in 0..32 {
                    for panel in [false, true] {
                        let mut request = LayoutRequest::for_screen(
                            ScreenSize { width, height },
                            PanelSpace::exact(panel, 0),
                            BodyMinimum(0),
                            false,
                        );
                        request.surface.x = 7;
                        request.surface.y = 11;
                        request.link_preview = LinkPreviewSpace::RightOrAbove;
                        let layout = ResponsivePolicy::resolve(request);
                        if let Some(preview) = layout.link_preview {
                            assert!(preview.x >= 7 && preview.y >= 11);
                            assert!(preview.x + preview.width <= 7 + width);
                            assert!(preview.y + preview.height <= 11 + height);
                            assert!(preview.width >= 20 && preview.height >= 6);
                            assert!(
                                layout.rects.body.x + layout.rects.body.width <= preview.x
                                    || preview.y + preview.height <= layout.rects.body.y
                            );
                        }
                        std::hint::black_box(layout);
                    }
                }
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn capacity_purposes_preserve_distinct_height_edges() {
        // Expected legacy capacities: line matches, half-frame, fixed 12,
        // native source outline. A source outline intentionally differs.
        for (height, expected) in [
            (0, [0, 0, 0, 0]),
            (4, [0, 0, 0, 0]),
            (5, [0, 0, 0, 1]),
            (6, [0, 1, 1, 1]),
            (7, [0, 2, 2, 2]),
            (8, [0, 3, 3, 2]),
            (9, [1, 4, 4, 3]),
            (15, [7, 7, 7, 6]),
            (16, [8, 8, 8, 6]),
            (24, [8, 12, 12, 10]),
            (26, [8, 13, 12, 11]),
        ] {
            for (capacity, rows) in [
                CandidateCapacity::LineMatches,
                CandidateCapacity::HalfFrame,
                CandidateCapacity::Maximum(12),
                CandidateCapacity::NativeOutline,
            ]
            .into_iter()
            .zip(expected)
            {
                assert_eq!(ResponsivePolicy::candidate_rows(height, capacity), rows);
            }
            assert_eq!(
                ResponsivePolicy::candidate_rows(height, CandidateCapacity::Exact(17)),
                17
            );
        }
    }

    #[test]
    fn companion_edges_use_body_after_prompt_and_candidate_reservation() {
        for (width, height, active, rows, beside) in [
            (99, 12, false, 0, false),
            (100, 10, false, 0, false),
            (100, 11, false, 0, true),
            (101, 12, false, 0, true),
            (100, 11, true, 0, false),
            (100, 12, true, 0, true),
            (100, 13, true, 1, true),
            (100, 12, true, 1, false),
        ] {
            for focused in [false, true] {
                let layout = ResponsivePolicy::resolve(
                    LayoutRequest::for_screen(
                        ScreenSize { width, height },
                        PanelSpace::exact(active, rows),
                        BodyMinimum(1),
                        true,
                    )
                    .focused(focused),
                );
                assert_eq!(layout.companion.is_some(), beside);
                assert_eq!(layout.echo.y, height - 1);
                assert_eq!(layout.panel.candidates.height, rows);
                assert_eq!(layout.panel.prompt.height, usize::from(active));
                assert_eq!(layout.tree, !beside && focused);
            }
        }
    }

    #[test]
    fn narrow_companion_focus_routes_wheel_to_the_displayed_window() {
        use super::super::MouseTarget;
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

        for window in [WindowId::FIRST, WindowId::at(11)] {
            for (width, companion, focus) in [
                (54, true, None),
                (54, true, Some(true)),
                (54, true, Some(false)),
                (54, false, Some(false)),
                (100, true, Some(false)),
                (100, true, Some(true)),
            ] {
                let mut request = LayoutRequest::for_screen(
                    ScreenSize { width, height: 30 },
                    PanelSpace::exact(false, 0),
                    BodyMinimum(1),
                    companion,
                );
                request.window = window;
                request.focus_tree = focus;
                let layout = ResponsivePolicy::resolve(request);
                let tree = width < 100 && companion && focus.unwrap_or(true);
                let target = if tree {
                    MouseTarget::Companion(window)
                } else {
                    MouseTarget::Window(window)
                };
                assert_eq!(layout.tree, tree);
                assert_eq!(layout.window, window);
                let mouse = MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: layout.rects.body.x as u16 + 2,
                    row: layout.rects.body.y as u16 + 2,
                    modifiers: KeyModifiers::NONE,
                };
                assert_eq!(layout.route_mouse(mouse).unwrap().target, target);
                if let Some(companion) = layout.companion {
                    assert_eq!(
                        layout
                            .route_mouse(MouseEvent {
                                column: companion.body.x as u16 + 2,
                                ..mouse
                            })
                            .unwrap()
                            .target,
                        MouseTarget::Companion(window)
                    );
                }
            }
        }
    }

    #[test]
    fn shifted_surface_companion_and_mouse_use_the_same_coordinates() {
        use super::super::MouseTarget;
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let layout = ResponsivePolicy::resolve(LayoutRequest {
            frame: FrameId(7),
            window: WindowId::at(11),
            surface: Rect {
                x: 5,
                y: 7,
                width: 100,
                height: 17,
            },
            panel: PanelSpace::exact(true, 2),
            minimum_body: BodyMinimum(1),
            companion: true,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        });
        let tree = layout.companion.unwrap();
        assert_eq!(
            (
                tree.total.x,
                tree.total.y,
                tree.total.width,
                tree.total.height
            ),
            (5, 7, 30, 12)
        );
        assert_eq!((tree.body.x, tree.body.y, tree.body.height), (5, 8, 11));
        assert_eq!(
            (
                layout.rects.body.x,
                layout.rects.body.y,
                layout.rects.body.width,
                layout.rects.body.height
            ),
            (36, 8, 69, 11)
        );
        assert_eq!(
            (layout.divider.unwrap().x, layout.divider.unwrap().y),
            (35, 7)
        );
        assert_eq!((layout.rects.modeline.y, layout.echo.y), (19, 23));
        let mouse = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        for (column, row, target, local_column, local_row) in [
            (7, 9, MouseTarget::Companion(WindowId::at(11)), 2, 2),
            (37, 9, MouseTarget::Window(WindowId::at(11)), 1, 2),
            (34, 9, MouseTarget::Companion(WindowId::at(11)), 29, 2),
            (36, 9, MouseTarget::Window(WindowId::at(11)), 0, 2),
            (7, 21, MouseTarget::Frame(FrameId(7)), 2, 14),
            (5, 23, MouseTarget::Frame(FrameId(7)), 0, 16),
        ] {
            let routed = layout.route_mouse(mouse(column, row)).unwrap();
            assert_eq!(routed.target, target);
            assert_eq!(
                (routed.event.column, routed.event.row),
                (local_column, local_row)
            );
        }
        assert!(layout.route_mouse(mouse(35, 8)).is_none());
        assert!(layout.route_mouse(mouse(4, 8)).is_none());
    }

    #[test]
    fn warm_resolution_preserves_zero_body_and_allocates_nothing() {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for height in [0, 1, 2, 3, 4, 5, 11, 30] {
                for width in [0, 12, 54, 99, 100, 101, 160] {
                    for minimum in [0, 1] {
                        let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
                            ScreenSize { width, height },
                            PanelSpace::exact(true, 0),
                            BodyMinimum(minimum),
                            true,
                        ));
                        assert_eq!(
                            layout.rects.body.height,
                            height.saturating_sub(4).max(minimum)
                        );
                        assert_eq!(layout.echo.height, usize::from(height > 0));
                        std::hint::black_box(layout);
                    }
                }
            }
        });
        assert_eq!(allocations, 0);
    }
}
