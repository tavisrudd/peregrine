//! Generic region commands over the existing selected-window capabilities.
use super::Mark;
use super::buffer::SelectedView;
use super::commands::Invocation;
use super::cursor_dispatch;
use super::frame_state::SessionRuntime;
use super::keymap::{Command, ResolvedCommand};
use super::mark_ring::MarkRing;
use super::motion::{Move, VisualPoint};
use super::pulse::LinkPulse;
use super::window::CompanionView;

/// Apply interactive selection once against the landed selected buffer.
/// A staged motion retains its invocation before any mark or point mutation.
#[inline]
pub(super) fn handle_shift_selection(
    runtime: &mut SessionRuntime,
    command: Command,
    invocation: &Invocation<'_>,
) -> bool {
    if !invocation.shift_translated
        && !runtime
            .navigation
            .selected_view()
            .region_marks()
            .is_some_and(MarkRing::temporary)
    {
        return false;
    }
    handle_active_shift_selection(runtime, command, invocation)
}

// Keep command and invocation copies behind the inactive-region check.
#[inline(never)]
fn handle_active_shift_selection(
    runtime: &mut SessionRuntime,
    command: Command,
    invocation: &Invocation<'_>,
) -> bool {
    if !command.shift_select() || !runtime.frame.input.overlay.is_none() {
        return false;
    }
    let staging = runtime.navigation.staging();
    let view = runtime.navigation.selected_view_mut();
    let Some(marks) = view.region_marks() else {
        return false;
    };
    if view.tree_focused() {
        return false;
    }
    if staging {
        let resolved = ResolvedCommand {
            command,
            shift_translated: invocation.shift_translated,
        };
        if cursor_dispatch::cursor_command(command).is_some() {
            cursor_dispatch::run(runtime, command, invocation.key);
            if let Some(waiting) = runtime.navigation.stage_wait.as_mut()
                && waiting.command == command
            {
                *waiting = resolved;
            }
        } else {
            runtime.navigation.wait_for_stage(resolved, invocation.key);
        }
        return true;
    }
    if invocation.shift_translated {
        if !marks.active()
            && let Some(point) = view.command_mark()
        {
            start_temporary(view, point);
        }
    } else {
        marks.activate(false);
    }
    false
}

/// Plain clicks deactivate explicit regions too; extending preserves the anchor.
pub(super) fn mouse_point(
    view: &mut dyn SelectedView,
    point: Option<VisualPoint>,
    moved: bool,
    extend: bool,
) {
    if extend {
        if let Some(anchor) = view.command_mark() {
            start_temporary(view, anchor);
        }
    } else if let Some(marks) = view.region_marks() {
        marks.activate(false);
    }
    if let Some(point) = point {
        cursor_dispatch::install_stop(view, point, moved);
    }
}

pub(super) fn start_temporary(view: &mut dyn SelectedView, anchor: Mark) {
    let Some(marks) = view.region_marks().cloned().filter(|marks| !marks.active()) else {
        return;
    };
    view.push_mark(anchor);
    marks.activate_temporarily();
}

pub(super) fn run(view: &mut dyn SelectedView, command: Command, repeated: bool) {
    let Some(marks) = view.region_marks().cloned() else {
        view.set_echo(Some("No mark set in this buffer".to_owned().into()));
        return;
    };
    let message = match command {
        Command::DeactivateMark => {
            marks.activate(false);
            "Mark deactivated"
        }
        Command::SetMark => {
            let same = view
                .command_mark()
                .is_some_and(|point| marks.last().is_some_and(|mark| mark.same_location(&point)));
            if repeated && marks.last().is_some() {
                marks.activate(!marks.active());
            } else if same {
                marks.activate(true);
            } else if let Some(point) = view.command_mark() {
                marks.activate(false);
                view.push_mark(point);
                marks.activate(true);
            }
            if marks.active() && !repeated && !same {
                "Mark set"
            } else if marks.active() {
                "Mark activated"
            } else {
                "Mark deactivated"
            }
        }
        Command::ExchangePointAndMark => {
            let Some(mark) = marks.last() else {
                view.set_echo(Some("No mark set in this buffer".to_owned().into()));
                return;
            };
            let Some(point) = view.command_mark() else {
                return;
            };
            if !view.land_local_mark(&mark) {
                return;
            }
            marks.replace_mark(point);
            marks.activate(true);
            "Mark activated"
        }
        Command::MarkWholeBuffer => {
            let Some((origin, range)) = view
                .command_mark()
                .zip(view.command_accessible_range())
                .filter(|(_, range)| {
                    view.command_accepts_byte(range.start) && view.command_accepts_byte(range.end)
                })
            else {
                view.set_echo(Some("No mark set in this buffer".to_owned().into()));
                return;
            };
            marks.activate(false);
            view.push_mark(origin);
            marks.activate(true);
            view.set_tree_focus(false);
            view.command_move(range.end, false);
            let Some(end) = view.command_mark() else {
                return;
            };
            view.command_move(range.start, false);
            marks.activate(false);
            view.push_mark(end);
            marks.activate(true);
            "Mark set"
        }
        _ => return,
    };
    view.set_echo(Some(message.to_owned().into()));
}

/// Local pop changes the shared ring only after the selected window lands.
pub(super) fn pop(view: &mut dyn SelectedView) -> bool {
    let Some(mark) = view.region_marks().and_then(|marks| marks.last()) else {
        view.set_echo(Some("No mark set in this buffer".to_owned().into()));
        return false;
    };
    if !view.land_local_mark(&mark) {
        return false;
    }
    view.region_marks().unwrap().rotate();
    *view.link_flash_mut() = Some(LinkPulse::new(mark.source_line, String::new()));
    true
}

/// Record the origin only when a shared window operation changes point.
pub(super) fn jump<V: CompanionView + ?Sized>(view: &mut V, navigate: impl FnOnce(&mut V)) {
    view.point_motion_started();
    let before = view.contents_mark();
    navigate(view);
    push_changed(view, before);
}

/// Accept navigation whose origin was retained before preview or replacement.
pub(super) fn jump_from<V: CompanionView + ?Sized>(view: &mut V, origin: Option<Mark>) {
    view.point_motion_started();
    push_changed(view, origin);
}

fn push_changed<V: CompanionView + ?Sized>(view: &mut V, origin: Option<Mark>) {
    if let Some(origin) = origin
        && view
            .contents_mark()
            .is_some_and(|after| !after.same_location(&origin))
    {
        view.push_origin(origin);
    }
}

pub(super) fn edge(view: &mut dyn SelectedView, motion: Move) {
    jump(view, |view| view.apply_move(motion));
}

#[cfg(test)]
mod tests;
