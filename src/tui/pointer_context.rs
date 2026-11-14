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
            });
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
mod tests;
