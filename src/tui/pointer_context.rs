//! Bounded telemetry evidence from already accepted pointer routing. These
//! helpers never hit-test or authorize input; callers supply the same accepted
//! layout/serial and producer proof consumed by the actual operation.
use super::window::{FrameLayout, MouseTarget};
use crate::event_trace::{self as trace, Context, PointerRegion, Record};
use crossterm::event::MouseEvent;

pub(super) fn capture(
    layout: FrameLayout,
    serial: Option<u64>,
    region: PointerRegion,
    point_byte: Option<usize>,
    action: Option<u32>,
) {
    if let Some(context) = trace::current().filter(|_| trace::enabled()) {
        if let Some(record) = target_record(context, layout, serial, region, point_byte, action) {
            trace::emit(record);
        }
    }
}

/// A frame-owned overlay consumes input independently of the selected window.
pub(super) fn capture_frame(layout: FrameLayout, serial: Option<u64>, region: PointerRegion) {
    let Some(context) = trace::current().filter(|_| trace::enabled()) else {
        return;
    };
    if let Some(mut record) = target_record(context, layout, serial, region, None, None) {
        if let Record::PointerTarget { window, .. } = &mut record {
            *window = None;
        }
        trace::emit(record);
    }
}

fn target_record(
    context: Context,
    layout: FrameLayout,
    serial: Option<u64>,
    region: PointerRegion,
    point_byte: Option<usize>,
    action: Option<u32>,
) -> Option<Record> {
    Some(Record::PointerTarget {
        id: context.event_id,
        frame: layout.frame.0 as u64,
        window: Some((layout.window.slot() as u32, layout.window.generation())),
        serial: serial?,
        region,
        point_byte: point_byte.map(|byte| byte as u64),
        action,
    })
}

/// The target carries divider ownership, including a drag's original boundary.
/// Its current pointer coordinates do not retarget a drag to another window.
pub(super) fn route(
    layout: FrameLayout,
    serial: Option<u64>,
    target: MouseTarget,
    mouse: MouseEvent,
) {
    let Some(context) = trace::current().filter(|_| trace::enabled()) else {
        return;
    };
    if let Some(record) = route_record(context, layout, serial, target, mouse) {
        trace::emit(record);
    }
}

fn route_record(
    context: Context,
    mut layout: FrameLayout,
    serial: Option<u64>,
    target: MouseTarget,
    mouse: MouseEvent,
) -> Option<Record> {
    let region = match target {
        MouseTarget::Window(window) => {
            layout.window = window;
            let contains = |rect: super::canvas::Rect| {
                (mouse.column as usize)
                    .checked_sub(rect.x)
                    .is_some_and(|x| x < rect.width)
                    && (mouse.row as usize)
                        .checked_sub(rect.y)
                        .is_some_and(|y| y < rect.height)
            };
            if contains(layout.rects.modeline) {
                PointerRegion::Modeline
            } else if contains(layout.rects.header) {
                PointerRegion::Header
            } else if layout.link_preview.is_some_and(contains) {
                PointerRegion::Preview
            } else {
                PointerRegion::Contents
            }
        }
        MouseTarget::Companion(window) => {
            layout.window = window;
            let rect = layout.rects.modeline;
            if (mouse.column as usize)
                .checked_sub(rect.x)
                .is_some_and(|x| x < rect.width)
                && (mouse.row as usize)
                    .checked_sub(rect.y)
                    .is_some_and(|y| y < rect.height)
            {
                PointerRegion::Modeline
            } else {
                PointerRegion::Companion
            }
        }
        MouseTarget::VerticalLine(window) => {
            layout.window = window;
            PointerRegion::VerticalDivider
        }
        MouseTarget::HorizontalLine(window) => {
            layout.window = window;
            PointerRegion::HorizontalDivider
        }
        MouseTarget::CompanionLine(window) => {
            layout.window = window;
            PointerRegion::CompanionDivider
        }
        MouseTarget::Frame(frame) => {
            return Some(Record::PointerTarget {
                id: context.event_id,
                frame: frame.0 as u64,
                window: None,
                serial: serial?,
                region: PointerRegion::Frame,
                point_byte: None,
                action: None,
            })
        }
    };
    target_record(context, layout, serial, region, None, None)
}

/// Capture this routing witness's owner before focus, point or preview changes.
/// The resource is borrowed; paths never allocate or undergo display formatting.
pub(super) fn owner(mode: &'static crate::mode::MajorMode, path: &std::path::Path) {
    if let Some(context) = trace::current().filter(|_| trace::enabled()) {
        trace::emit(Record::OwnerMode {
            id: context.event_id,
            mode: mode.name,
        });
        trace::emit(super::interaction_context::resource_record(
            context.event_id,
            trace::ResourceRole::OwnerAtDispatch,
            path,
        ));
    }
}

/// A producer-proved semantic target, retained separately from raw coordinates.
pub(super) fn target(path: &std::path::Path) {
    if let Some(context) = trace::current().filter(|_| trace::enabled()) {
        trace::emit(super::interaction_context::resource_record(
            context.event_id,
            trace::ResourceRole::PointerTarget,
            path,
        ));
    }
}

#[cfg(test)]
mod tests {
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
        assert!(matches!(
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
        ));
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
            assert!(
                matches!(route_record(context, layout, Some(11), MouseTarget::Window(layout.window), mouse), Some(Record::PointerTarget {region,point_byte:None,action:None,..}) if region == expected)
            );
        }
    }

    #[test]
    fn pointer_evidence_requires_serial_and_keeps_exact_window_generation() {
        let mut layout = layout();
        layout.window = WindowId::new(7, 4);
        let context = Context::root(trace::EventId(9));
        assert!(target_record(
            context,
            layout,
            None,
            PointerRegion::PreparedAction,
            Some(77),
            Some(3)
        )
        .is_none());
        let record = target_record(
            context,
            layout,
            Some(12),
            PointerRegion::PreparedAction,
            Some(77),
            Some(3),
        )
        .unwrap();
        assert!(matches!(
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
        ));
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
                assert!(matches!(
                    route_record(context, layout, Some(8), initiating, mouse),
                    Some(Record::PointerTarget {
                        window: Some((3, 2)),
                        region: PointerRegion::VerticalDivider,
                        point_byte: None,
                        action: None,
                        ..
                    })
                ));
                assert!(matches!(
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
                ));
            }
        });
        assert_eq!(allocations, 0);
    }
}
