//! Presented entry identities for named directory pointer commands.
use super::{
    buffer_store::{ProviderIdentity, RuntimeId},
    canvas::Rect,
    keymap::{Command, Keymap, PointerArea},
    navigation::Navigation,
    outline_tree::TreeViewport,
    window::{FrameLayout, WindowRef},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Witness {
    owner: WindowRef,
    runtime: RuntimeId,
    generation: u64,
    top: usize,
    allocation: Rect,
}

/// Each entry window retains its painted rows; the presenter authorizes them.
#[derive(Default)]
pub(super) struct Presentation {
    pending: Option<Witness>,
    accepted: Option<(Witness, u64)>,
}
impl Presentation {
    fn stage(&mut self, witness: Witness) {
        self.pending = Some(witness);
    }
    fn commit(&mut self, serial: Option<u64>) {
        self.accepted = self.pending.take().zip(serial);
    }
    /// Relative movement needs the presented allocation, not exact row identities.
    fn current_allocation(&self, witness: Witness, serial: Option<u64>) -> bool {
        self.accepted.is_some_and(|(shown, accepted_serial)| {
            serial == Some(accepted_serial)
                && shown.owner == witness.owner
                && shown.runtime == witness.runtime
                && shown.allocation == witness.allocation
        })
    }
    fn current(&self, witness: Witness, serial: Option<u64>) -> bool {
        self.accepted == serial.map(|serial| (witness, serial)) && serial.is_some()
    }
}

fn witness(nav: &Navigation, layout: FrameLayout) -> Option<Witness> {
    if nav.source_view.is_some() {
        return None;
    }
    let entries = nav.app.entries.as_ref()?;
    let runtime = nav
        .displayed_identity
        .as_ref()
        .and_then(ProviderIdentity::runtime)?;
    let mut shown = entry_witness(entries, runtime, layout);
    shown.owner = nav.selected_window_ref();
    Some(shown)
}

fn entry_witness(
    entries: &super::entry_view::EntryWindow,
    runtime: RuntimeId,
    layout: FrameLayout,
) -> Witness {
    Witness {
        owner: WindowRef {
            frame: layout.frame,
            window: layout.window,
        },
        runtime,
        generation: entries.pointer_generation(),
        top: entries.tree_top(),
        allocation: entries.allocations(layout).entries,
    }
}

/// Stage a painted entry window, whether focused or parked.
pub(super) fn stage_window(
    entries: &mut super::entry_view::EntryWindow,
    runtime: RuntimeId,
    layout: FrameLayout,
) {
    let witness = entry_witness(entries, runtime, layout);
    entries.pointer_presentation().stage(witness);
    entries.stage_preview_paint(runtime.buffer, layout);
}

/// Commit the same presentation contract for a parked window.
pub(super) fn commit_window(entries: &mut super::entry_view::EntryWindow, serial: Option<u64>) {
    entries.pointer_presentation().commit(serial);
}

/// Stage after drawing, before the terminal write. No source-cell authority is made.
pub(super) fn stage(nav: &mut Navigation, layout: FrameLayout) {
    let Some(witness) = witness(nav, layout) else {
        return;
    };
    if let Some(entries) = &mut nav.app.entries {
        entries.pointer_presentation().stage(witness);
        entries.stage_preview_paint(witness.runtime.buffer, layout);
    }
}

/// The frame coordinator commits only a complete terminal image.
pub(super) fn commit(nav: &mut Navigation, serial: Option<u64>) {
    if let Some(entries) = &mut nav.app.entries {
        entries.pointer_presentation().commit(serial);
    }
}

/// Resolve the row press through its mode map before applying shared tree movement.
/// Other pointer input over an entry buffer has no document-carrier fallback.
pub(super) fn dispatch(
    nav: &mut Navigation,
    keymap: &mut Keymap,
    layout: FrameLayout,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> bool {
    let Some(current) = witness(nav, layout) else {
        return false;
    };
    let mode = nav.major_mode();
    let entries = nav.app.entries.as_mut().expect("entry witness owner");
    dispatch_entries(entries, layout, current, serial, mouse, || {
        keymap
            .mouse_command(PointerArea::DirectoryRow, mouse)
            .map(|command| (command, mode))
    })
}

/// Resolve commands for a parked entry window without changing frame focus.
pub(super) fn dispatch_window(
    mode: &'static crate::mode::MajorMode,
    entries: &mut super::entry_view::EntryWindow,
    keymap: &mut Keymap,
    layout: FrameLayout,
    runtime: RuntimeId,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> bool {
    let current = entry_witness(entries, runtime, layout);
    dispatch_entries(entries, layout, current, serial, mouse, || {
        keymap
            .mouse_command_for(
                mode,
                &[
                    super::keymap::Mode::Minibuffer,
                    super::keymap::Mode::EntrySearch,
                ],
                PointerArea::DirectoryRow,
                mouse,
            )
            .map(|command| (command, mode))
    })
}

fn dispatch_entries(
    entries: &mut super::entry_view::EntryWindow,
    layout: FrameLayout,
    current: Witness,
    serial: Option<u64>,
    mouse: MouseEvent,
    resolve: impl FnOnce() -> Option<(Command, &'static crate::mode::MajorMode)>,
) -> bool {
    if current.owner.frame != layout.frame || current.owner.window != layout.window {
        return false;
    }
    let column = mouse.column as usize;
    let row = mouse.row as usize;
    let rect = current.allocation;
    if !column.checked_sub(rect.x).is_some_and(|x| x < rect.width)
        || !row.checked_sub(rect.y).is_some_and(|y| y < rect.height)
        || !layout.body_input(layout.leaf_target()).is_some_and(|body| {
            column
                .checked_sub(layout.rects.total.x)
                .zip(row.checked_sub(layout.rects.total.y))
                .is_some_and(|(column, row)| body.contains(column, row))
        })
    {
        return false;
    }
    let Some((command, mode)) = resolve() else {
        return false;
    };
    if matches!(command, Command::MenuNext | Command::MenuPrevious) {
        if entries
            .pointer_presentation()
            .current_allocation(current, serial)
        {
            super::pointer_context::capture(
                layout,
                serial,
                crate::event_trace::PointerRegion::DirectoryRow,
                None,
                None,
            );
            super::pointer_context::owner(mode, entries.root());
            super::interaction_context::command(command, entries.root());
            entries.command(command, KeyEvent::new(KeyCode::Null, KeyModifiers::NONE));
        }
        return true;
    }
    if command != Command::EntrySelectRow {
        return false;
    }
    if !entries.pointer_rows_ready() || !entries.pointer_presentation().current(current, serial) {
        return true;
    }
    super::interaction_context::command(command, entries.root());
    let selected = entries.pointer_select(
        row,
        TreeViewport {
            body_start: rect.y,
            height: rect.height,
            width: rect.width,
        },
        Instant::now(),
    );
    if selected {
        super::pointer_context::capture(
            layout,
            serial,
            crate::event_trace::PointerRegion::DirectoryRow,
            None,
            None,
        );
        super::pointer_context::owner(mode, entries.root());
        if let Some((path, _)) = entries.selected_target() {
            super::pointer_context::target(path);
        }
    }
    selected
}

#[cfg(test)]
mod tests;
