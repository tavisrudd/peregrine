use super::super::window::WindowId;
use super::*;
fn layout() -> FrameLayout {
    super::super::App::new("* Heading\n", std::path::Path::new("pointer.org"), 100, 30)
        .frame_layout()
}
#[test]
fn accepted_geometry_distinguishes_chrome_preview_and_unproved_padding() {
    use super::super::canvas::Rect;
    let mut layout = layout();
    layout.rects.header = Rect {
        x: 10,
        y: 2,
        width: 80,
        height: 1,
    };
    layout.rects.modeline = Rect {
        x: 10,
        y: 24,
        width: 80,
        height: 1,
    };
    layout.link_preview = Some(Rect {
        x: 50,
        y: 3,
        width: 40,
        height: 20,
    });
    let modeline_mouse = MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: 20,
        row: 24,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    std::assert_matches!(
        route_record(
            Context::root(trace::EventId(9)),
            layout,
            Some(11),
            MouseTarget::Companion(layout.window),
            modeline_mouse,
        ),
        Some(Record::PointerTarget {
            region: PointerRegion::Modeline,
            ..
        })
    );
    let context = Context::root(trace::EventId(9));
    for (column, row, expected) in [
        (20, 2, PointerRegion::Header),
        (20, 24, PointerRegion::Modeline),
        (60, 10, PointerRegion::Preview),
        (20, 10, PointerRegion::Contents),
    ] {
        let mouse = MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        std::assert_matches!(route_record(context, layout, Some(11), MouseTarget::Window(layout.window), mouse), Some(Record::PointerTarget {region,point_byte:None,action:None,..}) if region == expected
        );
    }
}

#[test]
fn pointer_evidence_requires_serial_and_keeps_exact_window_generation() {
    let mut layout = layout();
    layout.window = WindowId::new(7, 4);
    let context = Context::root(trace::EventId(9));
    assert!(
        target_record(
            context,
            layout,
            None,
            PointerRegion::PreparedAction,
            Some(77),
            Some(3)
        )
        .is_none()
    );
    let record = target_record(
        context,
        layout,
        Some(12),
        PointerRegion::PreparedAction,
        Some(77),
        Some(3),
    )
    .unwrap();
    std::assert_matches!(
        record,
        Record::PointerTarget {
            id: trace::EventId(9),
            window: Some((7, 4)),
            serial: 12,
            region: PointerRegion::PreparedAction,
            point_byte: Some(77),
            action: Some(3),
            ..
        }
    );
}
#[test]
fn drag_target_keeps_its_initiating_divider_and_padding_has_no_point() {
    let layout = layout();
    let context = Context::root(trace::EventId(9));
    let initiating = MouseTarget::VerticalLine(WindowId::new(3, 2));
    let mouse = MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
        column: 99,
        row: 10,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::assert_matches!(
                route_record(context, layout, Some(8), initiating, mouse),
                Some(Record::PointerTarget {
                    window: Some((3, 2)),
                    region: PointerRegion::VerticalDivider,
                    point_byte: None,
                    action: None,
                    ..
                })
            );
            std::assert_matches!(
                route_record(
                    context,
                    layout,
                    Some(8),
                    MouseTarget::Window(WindowId::new(6, 1)),
                    mouse
                ),
                Some(Record::PointerTarget {
                    window: Some((6, 1)),
                    region: PointerRegion::Contents,
                    point_byte: None,
                    ..
                })
            );
        }
    });
    assert_eq!(allocations, 0);
}
