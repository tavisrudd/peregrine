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

fn minibuffer_layout(height: usize, active: bool, candidates: usize, extra: u16) -> FrameLayout {
    let mut space = PanelSpace::exact(active, candidates);
    space.minibuffer_extra = extra;
    ResponsivePolicy::resolve(LayoutRequest::for_screen(
        ScreenSize { width: 54, height },
        space,
        BodyMinimum(1),
        false,
    ))
}

#[test]
fn wrapped_minibuffer_grows_the_prompt_or_echo_and_shortens_the_body() {
    // An active panel's prompt grows; its candidates move down with it.
    let one = minibuffer_layout(30, true, 5, 0);
    let three = minibuffer_layout(30, true, 5, 2);
    assert_eq!(three.panel.prompt.height, 3);
    assert_eq!(three.panel.prompt.y + 2, one.panel.prompt.y);
    assert_eq!(three.panel.candidates.y, three.panel.prompt.y + 3);
    assert_eq!(three.panel.candidates.height, one.panel.candidates.height);
    assert_eq!(three.rects.body.height + 2, one.rects.body.height);
    assert_eq!(three.rects.modeline.y + 2, one.rects.modeline.y);
    assert_eq!(three.echo, one.echo);
    assert_eq!(
        three.panel_rows_for_height(30),
        one.panel_rows_for_height(30) + 2
    );
    // Without a panel the echo row grows upward, ending on the last row.
    let one = minibuffer_layout(30, false, 0, 0);
    let two = minibuffer_layout(30, false, 0, 1);
    assert_eq!(two.echo.height, 2);
    assert_eq!(two.echo.y + 2, 30);
    assert_eq!(two.rects.modeline.y + 1, two.echo.y);
    assert_eq!(two.rects.body.height + 1, one.rects.body.height);
    // A short window keeps one body row; the minibuffer gets what is left.
    let short = minibuffer_layout(8, true, 2, 6);
    assert_eq!(short.rects.body.height, 1);
    assert_eq!(short.panel.prompt.height, 2);
    assert_eq!(short.echo.y, 7);
    assert_eq!(short.panel.candidates.y + 2, short.echo.y);
}

#[test]
fn minibuffer_growth_stops_at_a_quarter_of_the_frame() {
    assert_eq!(ResponsivePolicy::max_minibuffer_rows(30), 7);
    assert_eq!(ResponsivePolicy::max_minibuffer_rows(12), 3);
    assert_eq!(ResponsivePolicy::max_minibuffer_rows(3), 1);
}

#[test]
fn minibuffer_growth_keeps_the_panel_space_size() {
    // Layout requests, their cache keys and frame layouts carry PanelSpace
    // and are copied and compared on every frame; the minibuffer's extra
    // rows ride in its padding rather than growing them (C1149).
    assert_eq!(std::mem::size_of::<PanelSpace>(), 24);
}
