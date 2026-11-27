#[test]
fn layout_cache_releases_its_borrow_before_resolving_a_miss() {
    let app = crate::tui::App::new(
        "* Heading\nbody\n",
        std::path::Path::new("layout-cache.org"),
        54,
        30,
    );
    let layout = app.frame_layout();
    let cache = LayoutCache::<usize>::default();
    cache.get(0, || layout);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        cache.get(1, || {
            assert_eq!(cache.get(0, || panic!("existing entry")), layout);
            layout
        });
        assert_eq!(cache.get(1, || panic!("warm hit")), layout);
    });
    assert_eq!(allocations, 0);
}

#[test]
fn an_undrawn_retained_window_queries_body_once_but_a_painter_still_revalidates() {
    use crate::tui::cell_map::{BodyPaint, PaintOwner, PaintRole};
    struct View {
        paint: BodyPaint,
        owner: PaintOwner,
        revision: u64,
        queries: usize,
        paints: usize,
        mutate: bool,
    }
    impl WindowPaint for View {
        fn hovering_link(&self) -> bool {
            false
        }
        fn draw_window(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()> {
            draw_windows(self, canvas, layout, Instant::now())
        }

        fn companion_focused(&self) -> bool {
            false
        }
        fn chrome_paint(
            &mut self,
            _: &FrameLayout,
            _: Instant,
            _: PaintRole,
        ) -> Option<(PaintOwner, u64)> {
            Some((self.owner.clone(), self.revision))
        }
        fn body_paint(
            &mut self,
            _: &FrameLayout,
            _: Option<crate::tui::buffer_store::BufferId>,
            _: Instant,
        ) -> Option<(BodyPaint, Option<usize>)> {
            self.queries += 1;
            Some((self.paint.clone(), None))
        }
        fn paint_leaf(
            &mut self,
            canvas: &mut Canvas,
            layout: FrameLayout,
            _: Instant,
        ) -> io::Result<()> {
            self.paints += 1;
            for rect in [
                layout.rects.header,
                layout.rects.body,
                layout.rects.modeline,
            ] {
                canvas.region(rect).text(0, 0, "window", rect.width);
            }
            if self.mutate {
                self.paint.revisions[0] += 1;
            }
            Ok(())
        }
    }
    let app = crate::tui::App::new(
        "* Heading\nordinary body\n",
        std::path::Path::new("retained.org"),
        54,
        30,
    );
    let mut layout = app.frame_layout();
    layout.active = false;
    let mut view = View {
        paint: BodyPaint {
            witness: app.paint_witness(None, layout),
            decoration: None,
            search: None,
            hover: None,
            revisions: [0; 6],
        },
        owner: PaintOwner::default(),
        revision: 0,
        queries: 0,
        paints: 0,
        mutate: false,
    };
    let mut canvas = Canvas::new(54, 30);
    let draw = |canvas: &mut Canvas, view: &mut View, retained| {
        canvas.begin_retained((54, 30), layout, retained);
        draw_windows(view, canvas, layout, Instant::now()).unwrap();
        assert!(!canvas.finish_body_plan());
    };
    draw(&mut canvas, &mut view, false);
    assert_eq!((view.queries, view.paints), (2, 1));
    canvas.positions.completed();
    canvas.verified_surface();
    // Warm the retained vectors before allocation-counted frames.
    draw(&mut canvas, &mut view, true);
    canvas.positions.completed();
    canvas.verified_surface();
    let before = canvas.image();
    for _ in 0..3 {
        view.queries = 0;
        view.paints = 0;
        let (_, allocations) =
            crate::alloc_count::count_allocations(|| draw(&mut canvas, &mut view, true));
        assert_eq!(allocations, 0);
        assert_eq!((view.queries, view.paints), (1, 0));
        canvas.positions.completed();
        canvas.verified_surface();
        canvas.assert_image(&before, "undrawn retained producer");
    }
    view.revision += 1;
    view.mutate = true;
    view.queries = 0;
    draw(&mut canvas, &mut view, true);
    assert_eq!(
        view.queries, 2,
        "a chrome painter can change the body identity"
    );
    assert!(canvas.kept_body_broken());
}

#[test]
fn covered_prefix_rows_route_to_frame_over_divider_and_parked_window() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let mut selected = FrameLayout::in_rect(
        FrameId(4),
        WindowId::FIRST,
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 16,
        },
        PanelRequest::default(),
        0,
    );
    selected.prefix_menu = Some(Rect {
        x: 0,
        y: 11,
        width: 100,
        height: 4,
    });
    selected.divider = Some(Rect {
        x: 49,
        y: 0,
        width: 1,
        height: 15,
    });
    let mouse = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(selected.prefix_menu_contains(mouse(49, 12)));
    assert_eq!(
        selected.route_mouse(mouse(49, 12)).unwrap().target,
        MouseTarget::Frame(FrameId(4))
    );
    assert!(!selected.prefix_menu_contains(mouse(49, 10)));
    assert!(selected.route_mouse(mouse(49, 10)).is_none());

    let parked = FrameLayout::in_rect(
        FrameId(4),
        WindowId::at(1),
        Rect {
            x: 50,
            y: 0,
            width: 50,
            height: 16,
        },
        PanelRequest::default(),
        0,
    )
    .sharing_rows(selected);
    assert!(parked.prefix_menu_contains(mouse(90, 12)));
    assert_eq!(
        parked.route_mouse(mouse(90, 12)).unwrap().target,
        MouseTarget::Frame(FrameId(4))
    );
    assert!(!parked.prefix_menu_contains(mouse(100, 12)));
}

#[test]
fn shared_rows_preserve_each_windows_preview_chrome() {
    let ordinary = FrameLayout::in_rect(
        FrameId(0),
        WindowId::FIRST,
        Rect {
            x: 0,
            y: 0,
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        0,
    );
    let preview = ordinary.with_preview_chrome(true);
    let peer = ordinary.sharing_rows(preview);
    assert_eq!(peer.rects.header.height, ordinary.rects.header.height);
    assert_eq!(peer.rects.body, ordinary.rects.body);
    let peer = preview.sharing_rows(ordinary);
    assert_eq!(peer.rects.header.height, 0);
    assert_eq!(peer.rects.body, preview.rects.body);
    assert_eq!(peer.rects.modeline, ordinary.rects.modeline);
}

#[test]
fn lower_subtree_row_sharing_preserves_independent_chrome_and_preview_origins() {
    for width in [54, 120] {
        let size = ScreenSize { width, height: 30 };
        let frame_size = ScreenSize {
            width: width * 2 + 1,
            height: 59,
        };
        for selected_preview in [false, true] {
            for peer_preview in [false, true] {
                for headerless in [false, true] {
                    for tree in [false, true] {
                        let make = |preview, headerless| {
                            let mut request = LayoutRequest::for_screen(
                                size,
                                PanelSpace::exact(false, 0),
                                BodyMinimum(1),
                                tree,
                            );
                            if preview {
                                request.link_preview = LinkPreviewSpace::RightOrAbove;
                            }
                            ResponsivePolicy::resolve(request).with_preview_chrome(headerless)
                        };
                        let selected_local = make(selected_preview, false);
                        let frame = selected_local.with_frame_surface(frame_size);
                        let selected = selected_local.placed_window(
                            Rect {
                                x: 0,
                                y: 29,
                                width,
                                height: 29,
                            },
                            frame,
                        );
                        let peer = make(peer_preview, headerless).placed_window(
                            Rect {
                                x: width + 1,
                                y: 29,
                                width,
                                height: 29,
                            },
                            frame,
                        );
                        let shared = peer.sharing_rows(selected);
                        assert_eq!(shared.rects, peer.rects);
                        assert_eq!(shared.companion, peer.companion);
                        assert_eq!(shared.divider, peer.divider);
                        assert_eq!(shared.link_preview, peer.link_preview);
                        assert_eq!(shared.echo, selected.echo);
                        assert_eq!(shared.panel.prompt, selected.panel.prompt);
                        assert_eq!(shared.rects.total.y, 29);
                        assert!(shared.rects.body.y >= shared.rects.total.y);
                        assert_eq!(shared.rects.modeline.y, 57);
                        if let Some(companion) = shared.companion {
                            assert_eq!(companion.header.y, 29);
                            assert!(companion.body.y >= shared.rects.total.y);
                        }
                        let (_, allocations) = crate::alloc_count::count_allocations(|| {
                            for _ in 0..20 {
                                std::hint::black_box(peer.sharing_rows(selected));
                            }
                        });
                        assert_eq!(allocations, 0);
                    }
                }
            }
        }
    }
}

#[test]
fn preview_chrome_reclaims_header_without_moving_modeline_or_panels() {
    for height in 0..32 {
        let normal = FrameLayout::in_rect(
            FrameId(0),
            WindowId::FIRST,
            Rect {
                x: 4,
                y: 3,
                width: 54,
                height,
            },
            PanelRequest {
                active: true,
                rows: 5,
            },
            0,
        );
        let preview = normal.with_preview_chrome(true);
        assert_eq!(preview.rects.header.height, 0);
        assert_eq!(preview.rects.body.y, normal.rects.header.y);
        assert_eq!(
            preview.rects.body.height,
            normal.rects.body.height + normal.rects.header.height
        );
        assert_eq!(preview.rects.modeline, normal.rects.modeline);
        assert_eq!(preview.panel.modeline, normal.panel.modeline);
        assert_eq!(preview.panel.prompt, normal.panel.prompt);
        assert_eq!(preview.panel.candidates, normal.panel.candidates);
        assert_eq!(preview.echo, normal.echo);
        assert_eq!(preview.with_preview_chrome(true).rects, preview.rects);
        assert_eq!(normal.with_preview_chrome(false).rects, normal.rects);
    }
}

#[test]
fn vertical_auxiliary_content_uses_every_row_except_its_separator() {
    let owner = super::FrameLayout::single(
        super::ScreenSize {
            width: 100,
            height: 30,
        },
        super::PanelRequest::default(),
        0,
    );
    for height in 1..20 {
        let surface = super::Rect {
            x: 3,
            y: 5,
            width: 54,
            height,
        };
        let allocation = super::AuxiliaryAllocation::content_only(surface, true);
        let layout = allocation.layout(owner);
        assert_eq!(layout.rects.header.height, 0);
        assert_eq!(layout.rects.modeline.height, 0);
        assert_eq!(layout.rects.body.x, surface.x);
        assert_eq!(layout.rects.body.width, surface.width);
        assert_eq!(layout.rects.body.y, surface.y);
        assert_eq!(layout.rects.body.height, height - 1);
        assert_eq!(layout.without_modeline().rects, layout.rects);
        assert!(!allocation.contains_body(owner, surface.y + height - 1, surface.x));
        if height > 1 {
            assert!(allocation.contains_body(owner, layout.rects.body.y, surface.x));
            assert!(allocation.contains_body(
                owner,
                layout.rects.body.y + height - 2,
                surface.x + surface.width - 1
            ));
        }
    }
}

#[test]
fn top_preview_row_sharing_keeps_each_host_header_with_its_document() {
    let ordinary = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        1,
    );
    let mut request = LayoutRequest::for_screen(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelSpace::exact(false, 0),
        BodyMinimum(1),
        false,
    );
    request.link_preview = LinkPreviewSpace::RightOrAbove;
    let top = ResponsivePolicy::resolve(request);
    assert_eq!(top.link_preview.unwrap().y, 0);
    assert_eq!(top.rects.header.y, 14);
    assert_eq!(top.rects.body.y, 15);
    let peer = ordinary.sharing_rows(top);
    assert_eq!(peer.rects.header.y, 0);
    assert_eq!(peer.rects.body.y, 1);
    assert_eq!(peer.rects.body.height, 27);
    let refitted = top.sharing_rows(ordinary);
    assert_eq!(refitted.rects, top.rects);
    assert_eq!(refitted.link_preview, top.link_preview);
    assert_eq!(top.sharing_rows(top).rects, top.rects);
}

#[test]
fn short_right_previews_reclaim_every_row_and_keep_their_gutter_passive() {
    let owner = FrameLayout::single(
        ScreenSize {
            width: 100,
            height: 15,
        },
        PanelRequest::default(),
        0,
    );
    let mut canvas = Canvas::new(100, 15);
    for height in 0..12 {
        let surface = Rect {
            x: 51,
            y: 2,
            width: 49,
            height,
        };
        for modeline in [false, true] {
            let allocation = AuxiliaryAllocation::beside(surface, modeline);
            let layout = allocation.layout(owner);
            assert_eq!(layout.rects.body, surface);
            assert_eq!(layout.rects.header.height, 0);
            assert_eq!(layout.rects.modeline.height, 0);
            assert!(!allocation.contains_body(owner, surface.y, surface.x - 1));
            if height > 0 {
                assert!(allocation.contains_body(owner, surface.y, surface.x));
                assert!(allocation.contains_body(
                    owner,
                    surface.y + height - 1,
                    surface.x + surface.width - 1
                ));
            }
            allocation.draw_border(&mut canvas);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    allocation.draw_border(&mut canvas);
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn inset_border_encloses_provider_chrome_with_external_blank_padding() {
    let surface = super::Rect {
        x: 50,
        y: 1,
        width: 49,
        height: 27,
    };
    let owner = super::FrameLayout::in_rect(
        super::FrameId(0),
        super::WindowId::FIRST,
        super::Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 30,
        },
        super::PanelRequest::default(),
        0,
    );
    let inset = super::InsetWindow::new(surface);
    let layout = inset.layout(owner);
    assert_eq!(layout.rects.header.y, 2);
    assert_eq!(layout.rects.body.y, 3);
    assert_eq!(layout.rects.body.width, 47);
    assert_eq!(layout.rects.modeline.y, 25);
    assert_eq!(inset.border.y + inset.border.height - 1, 26);
    assert_eq!(layout.echo.height, 0);
    assert_eq!(layout.surface, layout.rects.total);
    let mut canvas = super::Canvas::new(100, 30);
    super::draw_box_border(&mut canvas, inset.border, &crate::faces::PREVIEW_BORDER);
    assert!(canvas.row_text(1).contains("┌"));
    assert!(canvas.row_text(26).contains("┘"));
    assert!(canvas.row_text(27).trim().is_empty());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            super::draw_box_border(&mut canvas, inset.border, &crate::faces::PREVIEW_BORDER);
        }
    });
    assert_eq!(allocations, 0);
    for width in 0..3 {
        for height in 0..3 {
            super::draw_box_border(
                &mut canvas,
                super::Rect {
                    width,
                    height,
                    ..surface
                },
                &crate::faces::PREVIEW_BORDER,
            );
        }
    }
}

use super::*;

#[test]
fn passive_link_preview_placement_and_row_sharing_keep_mouse_authority() {
    let make = |width, panel| {
        let mut request = LayoutRequest::for_screen(
            ScreenSize { width, height: 30 },
            PanelSpace::exact(panel, 0),
            BodyMinimum(1),
            false,
        );
        request.link_preview = LinkPreviewSpace::RightOrAbove;
        ResponsivePolicy::resolve(request)
    };
    let wide = make(100, false).placed(Placement {
        x: 17,
        frame_width: 200,
    });
    let preview = wide.link_preview.unwrap();
    assert_eq!(preview.x, 67);
    let mouse = MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: preview.x as u16,
        row: preview.y as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(wide.route_mouse(mouse).is_none());
    assert!(
        wide.route_mouse(MouseEvent {
            column: 18,
            ..mouse
        })
        .is_some()
    );
    let panel = make(54, true);
    let hidden = make(54, false).sharing_rows(panel);
    assert!(hidden.link_preview.is_none());
    assert_eq!(hidden.rects.body.height, panel.rects.body.height);
    let restored = hidden.sharing_rows(make(54, false));
    assert!(restored.link_preview.is_some());
    assert_eq!(restored.rects.body.height, 13);
    let unsplit = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 30,
        },
        PanelRequest::default(),
        1,
    )
    .sharing_rows(make(54, false));
    assert!(unsplit.link_preview.is_none());
    assert_eq!(unsplit.rects.body.height, 27);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(wide.route_mouse(mouse));
            std::hint::black_box(hidden.sharing_rows(make(54, false)));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn entry_preview_moves_above_at_phone_width_and_right_at_desktop_width() {
    let body = Rect {
        x: 7,
        y: 3,
        width: 54,
        height: 21,
    };
    let phone = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Responsive);
    assert_eq!(phone.preview, Rect { height: 10, ..body });
    assert_eq!(
        phone.entries,
        Rect {
            y: 13,
            height: 11,
            ..body
        }
    );

    let desktop_body = Rect { width: 120, ..body };
    let desktop = ResponsivePolicy::entry_preview(desktop_body, EntryPreviewPlacement::Responsive);
    assert_eq!(
        desktop.entries,
        Rect {
            width: 48,
            ..desktop_body
        }
    );
    assert_eq!(
        desktop.preview,
        Rect {
            x: 56,
            width: 71,
            ..desktop_body
        }
    );
}

#[test]
fn above_entry_preview_keeps_full_width_and_bounds_without_allocations() {
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [0, 1, 54, 80, 120] {
            for height in 0..=30 {
                let body = Rect {
                    x: 7,
                    y: 3,
                    width,
                    height,
                };
                let pair = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Above);
                assert_eq!(pair.entries.width, body.width);
                assert_eq!(pair.preview.width, body.width);
                assert_eq!(pair.entries.x, body.x);
                assert_eq!(pair.preview.x, body.x);
                assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
                assert_eq!(pair.entries.height + pair.preview.height, body.height);
                if width == 0 || height < 7 {
                    assert_eq!(pair.preview.height, 0);
                } else {
                    assert!(pair.preview.height >= 4);
                    assert!(pair.entries.height >= 3);
                }
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn entry_preview_allocations_fit_tiny_and_offset_bodies_without_allocating() {
    for width in [0, 1, 32, 54, 79, 80, 120] {
        for height in 0..=12 {
            let body = Rect {
                x: 5,
                y: 9,
                width,
                height,
            };
            let pair = ResponsivePolicy::entry_preview(body, EntryPreviewPlacement::Responsive);
            for rect in [pair.entries, pair.preview] {
                assert!(rect.x >= body.x);
                assert!(rect.y >= body.y);
                assert!(rect.x + rect.width <= body.x + body.width);
                assert!(rect.y + rect.height <= body.y + body.height);
            }
            if height < 4 || (width < 80 && height < 7) || width == 0 {
                assert_eq!(pair.entries, body);
                assert_eq!(pair.preview.height, 0);
            } else if width < 80 {
                assert!(pair.entries.height >= 3);
                assert!(pair.preview.height >= 4);
                assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
            } else {
                assert_eq!(pair.entries.y, pair.preview.y);
                assert_eq!(pair.entries.x + pair.entries.width + 1, pair.preview.x);
            }
        }
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        std::hint::black_box(ResponsivePolicy::entry_preview(
            Rect {
                x: 7,
                y: 3,
                width: 120,
                height: 21,
            },
            EntryPreviewPlacement::Responsive,
        ));
    });
    assert_eq!(allocations, 0);
}
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

#[test]
fn stacked_placement_retains_local_chrome_and_routes_shared_echo() {
    let mouse = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    for width in [10, 54, 120] {
        let local =
            FrameLayout::single(ScreenSize { width, height: 11 }, PanelRequest::default(), 1);
        let frame = local.with_frame_surface(ScreenSize { width, height: 21 });
        let top = local.placed_window(
            Rect {
                x: 0,
                y: 0,
                width,
                height: 10,
            },
            frame,
        );
        let bottom = local.placed_window(
            Rect {
                x: 0,
                y: 10,
                width,
                height: 10,
            },
            frame,
        );
        assert_eq!(top.rects.modeline.y, 9);
        assert_eq!(bottom.rects.modeline.y, 19);
        assert_eq!(bottom.rects.header.y, 10);
        assert_eq!(bottom.rects.body.y, local.rects.body.y + 10);
        assert_eq!(top.echo.y, 20);
        assert_eq!(top.echo, bottom.echo);
        assert!(!top.window_contains(0, 10));
        assert!(!bottom.window_contains(0, 9));
        assert!(bottom.window_contains(0, 19));
        assert_eq!(
            bottom.route_mouse(mouse(0, 20)).unwrap().target,
            MouseTarget::Frame(bottom.frame)
        );
        assert_eq!(bottom.route_mouse(mouse(0, 10)).unwrap().event.row, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(local.placed_window(
                    Rect {
                        x: 0,
                        y: 10,
                        width,
                        height: 10,
                    },
                    frame,
                ));
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn placement_resolves_link_preview_once_from_the_full_contents_band() {
    for width in [54, 100] {
        for space in [LinkPreviewSpace::Disabled, LinkPreviewSpace::RightOrAbove] {
            let mut request = LayoutRequest::for_screen(
                ScreenSize { width, height: 30 },
                PanelSpace::exact(false, 0),
                BodyMinimum(1),
                false,
            );
            request.link_preview = space;
            let local = ResponsivePolicy::resolve(request);
            for (x, y, frame_width, frame_height) in [
                (0, 0, width, 30),
                (width + 1, 0, width * 2 + 1, 30),
                (0, 29, width, 59),
            ] {
                let frame = local.with_frame_surface(ScreenSize {
                    width: frame_width,
                    height: frame_height,
                });
                let placed = local.placed_window(
                    Rect {
                        x,
                        y,
                        width,
                        height: 29,
                    },
                    frame,
                );
                assert_eq!(placed.rects.header.y, local.rects.header.y + y);
                assert_eq!(placed.rects.body.y, local.rects.body.y + y);
                assert_eq!(placed.rects.body.height, local.rects.body.height);
                assert_eq!(placed.rects.body.width, local.rects.body.width);
                let preview = local.link_preview.map(|rect| Rect {
                    x: rect.x + x,
                    y: rect.y + y,
                    ..rect
                });
                assert_eq!(placed.link_preview, preview);
            }
        }
    }
}

#[test]
fn stacked_peers_clip_before_frame_candidates_for_either_selection() {
    let ordinary = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 11,
        },
        PanelRequest::default(),
        1,
    );
    let query = FrameLayout::single(
        ScreenSize {
            width: 54,
            height: 11,
        },
        PanelRequest {
            active: true,
            rows: 3,
        },
        1,
    );
    let frame = query.with_frame_surface(ScreenSize {
        width: 54,
        height: 21,
    });
    let panel_top = frame.panel.candidates.y.min(frame.panel.prompt.y);
    for selected_y in [0, 10] {
        let selected = query.placed_window(
            Rect {
                x: 0,
                y: selected_y,
                width: 54,
                height: 10,
            },
            frame,
        );
        let peer = ordinary.placed_window(
            Rect {
                x: 0,
                y: 10 - selected_y,
                width: 54,
                height: 10,
            },
            selected,
        );
        for placed in [selected, peer] {
            assert!(placed.rects.body.y + placed.rects.body.height <= panel_top);
            assert!(placed.rects.modeline.y + placed.rects.modeline.height <= panel_top);
            assert_eq!(placed.panel.prompt, frame.panel.prompt);
            assert_eq!(placed.panel.candidates, frame.panel.candidates);
        }
    }
}

#[test]
fn nested_split_admission_uses_the_selected_leaf_allocation() {
    let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
    frame.split_selected(Axis::Columns).unwrap();
    let size = ScreenSize {
        width: 41,
        height: 30,
    };
    let panel = FrameLayout::single(size, PanelRequest::default(), 1);
    let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
    let rect = leaves[0].1;
    assert!(frame.can_split(Axis::Columns, size));
    assert!(!frame.can_split_rect(Axis::Columns, rect));
    assert!(frame.can_split_rect(Axis::Rows, rect));
    assert!(!frame.can_split_rect(Axis::Rows, Rect { height: 5, ..rect }));
    assert!(frame.can_split_rect(Axis::Rows, Rect { height: 6, ..rect }));
    assert!(!frame.can_split_rect(
        Axis::Columns,
        Rect {
            height: 2,
            width: 100,
            ..rect
        }
    ));
}

#[test]
fn nested_boundaries_route_to_the_visible_leaf_on_each_segment() {
    let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
    let lower = frame.split_selected(Axis::Rows).unwrap();
    let upper_right = frame.split_selected(Axis::Columns).unwrap();
    frame.focus(FocusTarget::Window(lower));
    let lower_right = frame.split_selected(Axis::Columns).unwrap();
    let size = ScreenSize {
        width: 101,
        height: 25,
    };
    let panel = FrameLayout::single(size, PanelRequest::default(), 1);
    let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
    assert_eq!(dividers.len(), 2);
    assert_eq!(dividers[0].x, dividers[1].x);
    assert_eq!(
        vertical_line_at(&dividers, &leaves, 0..24, 50, 3),
        Some(MouseTarget::VerticalLine(WindowId::FIRST))
    );
    assert_eq!(
        vertical_line_at(&dividers, &leaves, 0..24, 50, 15),
        Some(MouseTarget::VerticalLine(lower))
    );
    assert_eq!(
        horizontal_line_at(&leaves, 3, 11),
        Some(MouseTarget::HorizontalLine(WindowId::FIRST))
    );
    assert_eq!(
        horizontal_line_at(&leaves, 70, 11),
        Some(MouseTarget::HorizontalLine(upper_right))
    );
    assert_eq!(horizontal_line_at(&leaves, 70, 23), None);
    assert_eq!(horizontal_line_at(&leaves, 70, 10), None);
    assert_eq!(horizontal_line_at(&leaves, 50, 11), None);
    assert_eq!(leaves[3].0, lower_right);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for row in 0..25 {
            std::hint::black_box(horizontal_line_at(&leaves, 30, row));
            std::hint::black_box(vertical_line_at(&dividers, &leaves, 0..24, 50, row));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn panel_rows_reduce_nested_split_admission_and_resize_space() {
    let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
    frame.split_selected(Axis::Rows).unwrap();
    let size = ScreenSize {
        width: 54,
        height: 15,
    };
    let mut request = LayoutRequest::for_screen(
        size,
        PanelSpace {
            active: true,
            capacity: CandidateCapacity::Exact(3),
        },
        BodyMinimum(1),
        false,
    );
    let panel = ResponsivePolicy::resolve(request);
    let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    let (fit, _) = frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
    request.surface.height = fit.height;
    let reserved = ResponsivePolicy::resolve(request).panel_rows_for_height(fit.height);
    assert!(reserved > 0);
    assert!(!frame.can_split_rect(Axis::Rows, leaves[0].1));
    let root = Rect {
        x: 0,
        y: 0,
        width: size.width,
        height: size.height - 1 - reserved,
    };
    assert!(frame.resize_selected(root, Axis::Rows, isize::MAX));
    frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
    assert_eq!(leaves[1].1.height, MIN_WINDOW_ROWS);
    assert_eq!(leaves[1].1.y + leaves[1].1.height, root.height);
    assert!(!frame.resize_selected(root, Axis::Rows, 1));
}

#[test]
fn horizontal_boundary_spans_a_lower_subtree_divider() {
    let upper = WindowId::FIRST;
    let mut frame = Frame::new(FrameId(0), upper);
    let lower = frame.split_selected(Axis::Rows).unwrap();
    frame.focus(FocusTarget::Window(lower));
    frame.split_selected(Axis::Columns).unwrap();
    let size = ScreenSize {
        width: 101,
        height: 25,
    };
    let panel = FrameLayout::single(size, PanelRequest::default(), 1);
    let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
    frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
    assert_eq!(
        horizontal_line_at(&leaves, 50, 11),
        Some(MouseTarget::HorizontalLine(upper))
    );
}

#[test]
fn split_admission_requires_both_tree_dimensions() {
    let frame = Frame::new(FrameId(0), WindowId::FIRST);
    assert!(!frame.can_split(
        Axis::Rows,
        ScreenSize {
            width: 9,
            height: 30
        }
    ));
    assert!(frame.can_split(
        Axis::Rows,
        ScreenSize {
            width: 10,
            height: 7
        }
    ));
    assert!(!frame.can_split(
        Axis::Columns,
        ScreenSize {
            width: 100,
            height: 3
        }
    ));
    assert!(frame.can_split(
        Axis::Columns,
        ScreenSize {
            width: 21,
            height: 4
        }
    ));
}

#[test]
fn frame_panel_budget_keeps_prepared_bodies_and_adjacent_window_chrome() {
    for capacity in [
        CandidateCapacity::Exact(0),
        CandidateCapacity::Exact(3),
        CandidateCapacity::HalfFrame,
        CandidateCapacity::LineMatches,
    ] {
        for selected_lower in [false, true] {
            let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
            let lower = frame.split_selected(Axis::Rows).unwrap();
            if selected_lower {
                frame.focus(FocusTarget::Window(lower));
            }
            let size = ScreenSize {
                width: 54,
                height: 30,
            };
            let mut request = LayoutRequest::for_screen(
                size,
                PanelSpace {
                    active: true,
                    capacity,
                },
                BodyMinimum(1),
                false,
            );
            let panel = ResponsivePolicy::resolve(request);
            let (mut leaves, mut dividers, mut stack) = (Vec::new(), Vec::new(), Vec::new());
            let (fit, _) =
                frame.layout_with_panel(size, panel, 0, &mut leaves, &mut dividers, &mut stack);
            request.surface.height = fit.height;
            let local = ResponsivePolicy::resolve(request);
            let owner = local.with_frame_surface(size);
            let selected = leaves
                .iter()
                .find(|(id, _)| *id == frame.selected())
                .unwrap()
                .1;
            let placed = local.placed_window(selected, owner);
            assert_eq!(placed.rects.modeline.y + 1, selected.y + selected.height);
            assert_eq!(placed.rects.body.height, local.rects.body.height);
            assert_eq!(leaves[0].1.y + leaves[0].1.height, leaves[1].1.y);
            let reserved = local.panel_rows_for_height(fit.height);
            assert_eq!(
                leaves[1].1.y + leaves[1].1.height + reserved + 1,
                size.height
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    std::hint::black_box(frame.layout_with_panel(
                        size,
                        panel,
                        0,
                        &mut leaves,
                        &mut dividers,
                        &mut stack,
                    ));
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn split_admission_keeps_two_window_chromes_and_one_frame_echo() {
    let frame = Frame::new(FrameId(0), WindowId::FIRST);
    assert!(!frame.can_split(
        Axis::Rows,
        ScreenSize {
            width: 54,
            height: 6
        }
    ));
    assert!(frame.can_split(
        Axis::Rows,
        ScreenSize {
            width: 54,
            height: 7
        }
    ));
    assert!(!frame.can_split(
        Axis::Columns,
        ScreenSize {
            width: 20,
            height: 30
        }
    ));
    assert!(frame.can_split(
        Axis::Columns,
        ScreenSize {
            width: 21,
            height: 30
        }
    ));
}

#[test]
fn placement_shifts_the_window_and_widens_only_the_frame_rows() {
    let size = ScreenSize {
        width: 50,
        height: 20,
    };
    let alone = FrameLayout::single(
        size,
        PanelRequest {
            active: true,
            rows: 3,
        },
        1,
    );
    let same = alone.placed(Placement {
        x: 0,
        frame_width: 50,
    });
    assert_eq!(
        format!("{same:?}"),
        format!("{alone:?}"),
        "one window is unchanged"
    );
    let right = alone.placed(Placement {
        x: 51,
        frame_width: 101,
    });
    for (placed, own) in [
        (right.rects.total, alone.rects.total),
        (right.rects.header, alone.rects.header),
        (right.rects.body, alone.rects.body),
        (right.rects.modeline, alone.rects.modeline),
    ] {
        assert_eq!(
            placed,
            Rect {
                x: own.x + 51,
                ..own
            }
        );
    }
    for (placed, own) in [
        (right.panel.prompt, alone.panel.prompt),
        (right.panel.candidates, alone.panel.candidates),
        (right.echo, alone.echo),
    ] {
        assert_eq!(placed, Rect { width: 101, ..own });
    }
    let mouse = |column: u16, row: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let body = right.route_mouse(mouse(53, 2)).unwrap();
    assert_eq!(body.target, MouseTarget::Window(alone.window));
    assert_eq!((body.event.column, body.event.row), (2, 2));
    let echo = right.route_mouse(mouse(3, 19)).unwrap();
    assert_eq!(echo.target, MouseTarget::Frame(alone.frame));
    assert_eq!(
        right.body_input(body.target).unwrap().content_offset(2, 2),
        alone.body_input(body.target).unwrap().content_offset(2, 2)
    );
}

#[test]
fn presented_input_queries_preserve_shift_and_clipped_mapping_origin() {
    let mut layout = FrameLayout::in_rect(
        FrameId(9),
        WindowId::at(2),
        Rect {
            x: 4,
            y: 8,
            width: 20,
            height: 20,
        },
        PanelRequest {
            active: false,
            rows: 0,
        },
        1,
    );
    layout.surface = Rect {
        x: 7,
        y: 11,
        width: 4,
        height: 3,
    };
    let body = layout
        .body_input(MouseTarget::Window(WindowId::at(2)))
        .unwrap();
    assert_eq!(body.origin, (0, 1));
    assert_eq!(body.content_offset(3, 3), Some((3, 2)));
    assert_eq!(body.content_offset(7, 3), None);
    assert!(
        layout
            .header_input(MouseTarget::Window(WindowId::at(2)))
            .unwrap()
            .content_offset(3, 3)
            .is_none()
    );
    assert!(
        layout
            .body_input(MouseTarget::Frame(layout.frame))
            .is_none()
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            std::hint::black_box(layout.body_input(MouseTarget::Window(WindowId::at(2))));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn frame_panel_is_surface_local_beside_contents_and_conversion_is_free() {
    let layout = ResponsivePolicy::resolve(LayoutRequest {
        frame: FrameId(8),
        window: WindowId::FIRST,
        surface: Rect {
            x: 5,
            y: 7,
            width: 100,
            height: 30,
        },
        panel: PanelSpace::exact(true, 6),
        minimum_body: BodyMinimum(1),
        companion: true,
        link_preview: LinkPreviewSpace::Disabled,
        link_preview_min_columns: 40,
        focus_tree: None,
        tree_share: None,
    });
    assert!(layout.companion.is_some());
    assert!(layout.rects.total.x > 5);
    let local = layout.frame_panel();
    for (absolute, translated) in [
        (layout.panel.prompt, local.prompt),
        (layout.panel.candidates, local.candidates),
        (layout.panel.modeline, local.modeline),
    ] {
        assert_eq!(
            translated,
            Rect {
                x: absolute.x - 5,
                y: absolute.y - 7,
                ..absolute
            }
        );
    }
    let mouse = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    for row in [
        layout.panel.prompt.y,
        layout.panel.candidates.y,
        layout.panel.candidates.y + 5,
        layout.echo.y,
    ] {
        let routed = layout.route_mouse(mouse(5, row as u16)).unwrap();
        assert_eq!(routed.target, MouseTarget::Frame(FrameId(8)));
        assert_eq!(
            (routed.event.column, routed.event.row as usize),
            (0, row - 7)
        );
    }
    assert!(
        layout
            .route_mouse(mouse(layout.divider.unwrap().x as u16, 8))
            .is_none()
    );
    assert!(
        layout
            .route_mouse(mouse(4, layout.panel.candidates.y as u16))
            .is_none()
    );
    assert!(
        layout
            .route_mouse(mouse(105, layout.panel.candidates.y as u16))
            .is_none()
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(layout.frame_panel());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn companion_policy_thresholds_and_resize() {
    use CompanionLayout::{Beside, Hidden, Whole};
    for (width, rows, shown, expected) in [
        (100, 8, false, Hidden),
        (99, 8, true, Whole),
        (100, 7, true, Whole),
        (100, 8, true, Beside { tree_width: 30 }),
        (109, 8, true, Beside { tree_width: 32 }),
        (160, 8, true, Beside { tree_width: 48 }),
        (usize::MAX, 8, true, Beside { tree_width: 48 }),
        (0, 0, true, Whole),
        (0, 0, false, Hidden),
    ] {
        assert_eq!(companion_layout(width, rows, shown), expected);
    }
    for width in [100, 54, 160, 99, 100] {
        let layout = FrameLayout::with_tree(
            ScreenSize { width, height: 30 },
            PanelRequest::default(),
            1,
            true,
        );
        assert_eq!(layout.companion.is_some(), width >= 100);
        assert_eq!(layout.echo.y, 29);
        assert_eq!(layout.rects.modeline.width, width);
        assert_eq!(layout.rects.modeline.y, 28);
    }
}

#[test]
fn companion_layout_reserves_panel_once_and_routes_each_rectangle() {
    let mouse = |column, row| MouseEvent {
        column,
        row,
        kind: MouseEventKind::Moved,
        modifiers: KeyModifiers::NONE,
    };
    let layout = FrameLayout::with_tree(
        ScreenSize {
            width: 100,
            height: 30,
        },
        PanelRequest {
            active: true,
            rows: 5,
        },
        1,
        true,
    );
    let tree = layout.companion.unwrap();
    assert_eq!(
        tree.body,
        Rect {
            x: 0,
            y: 1,
            width: 30,
            height: 21
        }
    );
    assert_eq!(
        layout.rects.body,
        Rect {
            x: 31,
            y: 1,
            width: 69,
            height: 21
        }
    );
    assert_eq!(
        layout.route_mouse(mouse(29, 21)).unwrap().target,
        MouseTarget::Companion(WindowId::FIRST)
    );
    assert!(layout.route_mouse(mouse(30, 21)).is_none());
    let contents = layout.route_mouse(mouse(31, 1)).unwrap();
    assert_eq!(contents.target, MouseTarget::Window(WindowId::FIRST));
    assert_eq!((contents.event.column, contents.event.row), (0, 1));
    for row in 22..30 {
        let routed = layout.route_mouse(mouse(0, row)).unwrap();
        assert_eq!(
            routed.target,
            if row == 22 {
                MouseTarget::Window(WindowId::FIRST)
            } else {
                MouseTarget::Frame(FrameId(0))
            }
        );
    }
    assert!(layout.route_mouse(mouse(100, 0)).is_none());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [0, 54, 99, 100, 160] {
            std::hint::black_box(FrameLayout::with_tree(
                ScreenSize { width, height: 30 },
                PanelRequest::default(),
                1,
                true,
            ));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn mouse_routing_uses_target_origins_and_half_open_bounds() {
    let layout = FrameLayout::in_rect(
        FrameId(3),
        WindowId::at(7),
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
            (4, MouseTarget::Window(WindowId::at(7))),
            (5, MouseTarget::Window(WindowId::at(7))),
            (26, MouseTarget::Window(WindowId::at(7))),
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
        assert!(
            layout
                .route_mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    row,
                    column,
                    modifiers: KeyModifiers::NONE,
                })
                .is_none()
        );
    }
}

#[test]
fn the_divider_routes_to_the_window_on_its_left_above_the_modelines() {
    let column = |x, width| Rect {
        x,
        y: 0,
        width,
        height: 30,
    };
    let (left, right) = (WindowId::at(0), WindowId::at(1));
    let leaves = [(left, column(0, 70)), (right, column(71, 50))];
    let dividers = [column(70, 1)];
    let hit = |x, y| vertical_line_at(&dividers, &leaves, 0..27, x, y);
    assert_eq!(hit(70, 0), Some(MouseTarget::VerticalLine(left)));
    assert_eq!(hit(70, 26), Some(MouseTarget::VerticalLine(left)));
    assert_eq!(hit(70, 27), None, "the modelines meet below the divider");
    assert_eq!(hit(69, 5), None);
    assert_eq!(hit(71, 5), None);
    assert_eq!(vertical_line_at(&[], &leaves[..1], 0..27, 70, 5), None);
    assert_eq!(MouseTarget::VerticalLine(left).focus(), None);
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
        assert!(
            layout
                .route_mouse(MouseEvent {
                    row: height as u16,
                    ..mouse
                })
                .is_none()
        );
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
                assert_eq!(layout.panel.modeline.y, layout.rects.modeline.y);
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
        WindowId::at(7),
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
    assert_eq!((layout.frame, layout.window), (FrameId(3), WindowId::at(7)));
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

#[test]
fn native_fallback_body_is_addressed_clipped_and_allocation_free() {
    let layout = ResponsivePolicy::resolve(LayoutRequest {
        frame: FrameId(8),
        window: WindowId::FIRST,
        surface: Rect {
            x: 5,
            y: 7,
            width: 100,
            height: 30,
        },
        panel: PanelSpace::exact(true, 6),
        minimum_body: BodyMinimum(1),
        companion: true,
        link_preview: LinkPreviewSpace::Disabled,
        link_preview_min_columns: 40,
        focus_tree: None,
        tree_share: None,
    });
    assert!(layout.panel_input(MouseTarget::Frame(FrameId(8))));
    assert!(!layout.panel_input(MouseTarget::Frame(FrameId(9))));
    assert!(!layout.panel_input(MouseTarget::Window(WindowId::FIRST)));
    for (target, rects) in [
        (MouseTarget::Window(WindowId::FIRST), layout.rects),
        (
            MouseTarget::Companion(WindowId::FIRST),
            layout.companion.unwrap(),
        ),
    ] {
        let body = layout.mouse_body(target).unwrap();
        assert_eq!(body.x, rects.body.x - rects.total.x);
        assert_eq!(body.y, rects.body.y - rects.total.y);
        assert_eq!(
            (body.width, body.height),
            (rects.body.width, rects.body.height)
        );
    }
    assert!(
        layout
            .mouse_body(MouseTarget::Frame(layout.frame))
            .is_none()
    );
    assert!(
        layout
            .mouse_body(MouseTarget::Window(WindowId::at(99)))
            .is_none()
    );
    for height in 0..=4 {
        let tiny = ResponsivePolicy::resolve(LayoutRequest {
            surface: Rect {
                height,
                ..layout.surface
            },
            companion: false,
            ..LayoutRequest {
                frame: layout.frame,
                window: layout.window,
                surface: layout.surface,
                panel: PanelSpace::exact(true, 0),
                minimum_body: BodyMinimum(1),
                companion: false,
                link_preview: LinkPreviewSpace::Disabled,
                link_preview_min_columns: 40,
                focus_tree: None,
                tree_share: None,
            }
        });
        let body = tiny.mouse_body(MouseTarget::Window(tiny.window)).unwrap();
        assert!(body.y + body.height <= height.max(body.y));
        if height == 0 {
            assert_eq!(body.height, 0);
        }
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(layout.mouse_body(MouseTarget::Window(WindowId::FIRST)));
            std::hint::black_box(layout.panel_input(MouseTarget::Frame(layout.frame)));
        }
    });
    assert_eq!(allocations, 0);
}
#[test]
fn preamble_chrome_maps_input_and_movement_without_shifting_frame_rows() {
    for width in [100, 54] {
        let normal =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        let hidden = normal.with_initial_header(Some(10), 9);
        let shown = normal.with_initial_header(Some(10), 10);
        assert_eq!(hidden.rects.header.height, 0);
        assert_eq!(hidden.content_top(9), 9);
        assert_eq!(shown.content_top(10), 11);
        assert_eq!(shown.rects.modeline, hidden.rects.modeline);
        assert_eq!(shown.echo, hidden.echo);
        let target = MouseTarget::Window(shown.window);
        assert_eq!(
            hidden.body_input(target).unwrap().content_offset(2, 0),
            Some((2, 0))
        );
        assert_eq!(
            shown.body_input(target).unwrap().content_offset(2, 1),
            Some((2, 1))
        );
        assert!(!shown.body_input(target).unwrap().contains(2, 0));
        assert_eq!(hidden.logical_top(10, 12, Moved::Wheel), 10);
        assert_eq!(shown.logical_top(10, 12, Moved::Wheel), 9);
        // Point motion translates against the boundary, whichever layout
        // asks: the boundary row itself reveals the opening line above.
        let rows = shown.rects.body.height + shown.rects.header.height;
        // The boundary row itself lands on the side the motion travels
        // toward: down from above, up from below.
        assert_eq!(hidden.logical_top(10, 12, Moved::Point), 10);
        assert_eq!(shown.logical_top(10, 12, Moved::Point), 9);
        for layout in [hidden, shown] {
            assert_eq!(layout.logical_top(11, 12, Moved::Point), 10);
            assert_eq!(layout.logical_top(20, 21, Moved::Point), 19);
            assert_eq!(layout.logical_top(4, 5, Moved::Point), 4);
            // Point below the window moves the top just far enough, with
            // the bottom drawn row fixed by the covering header.
            assert_eq!(
                layout.logical_top(9, 9 + rows, Moved::Point),
                10,
                "a point motion crosses the boundary"
            );
            // Point on a covered row brings the row above back.
            assert_eq!(layout.logical_top(21, 20, Moved::Point), 19);
            assert_eq!(layout.logical_top(12, 10, Moved::Point), 9);
        }
        let preview = shown.with_preview_chrome(true);
        assert_eq!(preview.rects.header.height, 0);
        assert_eq!(preview.content_top(10), 10);
        assert_eq!(preview.logical_top(10, 12, Moved::Point), 10);
        let peer = normal.sharing_rows(hidden);
        assert_eq!(peer.rects.header.height, 1);
        assert_eq!(peer.content_top(10), 10);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for top in 0..100 {
                let layout = normal.with_initial_header(Some(10), top);
                std::hint::black_box(layout.content_top(top));
                std::hint::black_box(layout.body_input(target));
            }
        });
        assert_eq!(allocations, 0);
    }
    // A first node on the top row still hides the header there
    // (decision-header-bof); past its opening row the header covers a
    // row. A window that does not start at the beginning of the file
    // keeps its row.
    for width in [100, 54] {
        let normal =
            FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
        let top = normal.with_initial_header(Some(1), 0);
        assert_eq!(top.rects.header.height, 0);
        assert_eq!(top.content_top(0), 0);
        let below = normal.with_initial_header(Some(1), 1);
        assert_eq!(below.rects.header.height, 1);
        assert_eq!(below.content_top(1), 2);
        assert_eq!(below.rects.body.y, top.rects.body.y + 1);
        assert_eq!(below.logical_top(2, 3, Moved::Wheel), 1);
        let narrowed = normal.with_initial_header(None, 0);
        assert_eq!(narrowed.rects.header.height, 1);
        assert_eq!(narrowed.content_top(0), 0);
    }
    for height in 0..6 {
        let normal =
            FrameLayout::single(ScreenSize { width: 1, height }, PanelRequest::default(), 1);
        let hidden = normal.with_initial_header(Some(10), 0);
        let body = hidden
            .body_input(MouseTarget::Window(hidden.window))
            .unwrap();
        assert!(body.visible.height <= height);
        assert_eq!(hidden.rects.modeline, normal.rects.modeline);
    }
}

#[test]
fn entry_preview_preferred_width_is_bounded() {
    let body = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 20,
    };
    for (desired, expected) in [(0, 40), (50, 50), (90, 65)] {
        let pair = ResponsivePolicy::entry_preview_with_width(
            body,
            EntryPreviewPlacement::Responsive,
            desired,
        );
        assert_eq!(pair.entries.width, expected);
        assert!(pair.preview.width >= 30);
    }
    let body = Rect { width: 80, ..body };
    let pair =
        ResponsivePolicy::entry_preview_with_width(body, EntryPreviewPlacement::Responsive, 100);
    assert_eq!((pair.entries.width, pair.preview.width), (49, 30));
    let body = Rect { width: 54, ..body };
    let pair =
        ResponsivePolicy::entry_preview_with_width(body, EntryPreviewPlacement::Responsive, 100);
    assert_eq!(pair.entries.width, 54);
    assert_eq!(pair.preview.width, 54);
}

#[test]
fn companion_accept_announces_motion_and_retains_origin() {
    use crate::tui::App;
    use std::path::Path;
    let mut app = App::new(
        "* One\nbody\n* Two\nbody\n",
        Path::new("tree-jump.org"),
        100,
        30,
    );
    let origin = app.current_mark().unwrap();
    app.enter_tree();
    focus_companion(&mut app, false, false);
    let epoch = app.cursor_visibility.motion_epochs().0;
    run_companion_mouse(
        &mut app,
        CompanionMouseBinding {
            command: Command::AcceptTree,
            entry: Some(1),
        },
    );
    assert_eq!(app.current_mark().unwrap().source_line, 3);
    assert_eq!(app.buffer.marks().last(), Some(origin));
    assert!(app.cursor_visibility.motion_epochs().0 > epoch);
}
