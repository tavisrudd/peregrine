//! Presented entry identities for named directory pointer commands.
use super::{
    buffer_store::{ProviderIdentity, RuntimeId},
    canvas::Rect,
    entry_view::Follow,
    keymap::{Command, Keymap, PointerArea},
    navigation::Navigation,
    outline_tree::TreeViewport,
    window::{FrameLayout, WindowRef},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use pere_core::mode::MajorMode;
use std::{path::PathBuf, time::Instant};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RootChange {
    Directory(PathBuf, bool),
    Follow(Follow),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Witness {
    owner: WindowRef,
    runtime: RuntimeId,
    generation: u64,
    top: usize,
    root_painted_end: usize,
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
        root_painted_end: entries.root_painted_end(),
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
    entries.tree.commit_paint_extents(serial.is_some());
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
        commit_window(entries, serial);
    }
}

fn root_column(
    entries: &super::entry_view::EntryWindow,
    rect: Rect,
    painted_end: usize,
    mouse: MouseEvent,
) -> Option<usize> {
    let column = (mouse.column as usize).checked_sub(rect.x)?;
    if column >= rect.width {
        return None;
    }
    let viewport = TreeViewport {
        body_start: rect.y,
        height: rect.height,
        width: rect.width,
    };
    entries
        .root_row_at(mouse.row as usize, viewport)
        .then_some(())?;
    super::segment_targets::hit_painted(
        column,
        painted_end,
        entries
            .root_segment(column)
            .map(|_| (0, rect.width, column)),
    )
}

/// A pointer leaving this window must clear its retained root hover too.
pub(super) fn clear_root_hover_outside(
    nav: &mut Navigation,
    layout: FrameLayout,
    mouse: MouseEvent,
    serial: Option<u64>,
) -> bool {
    let Some(current) = witness(nav, layout) else {
        return false;
    };
    let Some(entries) = nav.app.entries.as_mut() else {
        return false;
    };
    let cleared = (entries
        .segment_target((mouse.row as usize, mouse.column as usize), layout, serial)
        .is_none()
        && entries.clear_preview_row_hover())
        | if !entries.preview_contains(layout, mouse.row as usize, mouse.column as usize) {
            entries.hover_preview_row(mouse, serial)
        } else {
            false
        };
    if root_column(entries, current.allocation, current.root_painted_end, mouse).is_some() {
        return cleared;
    }
    entries.root_segment_hover(None) || cleared
}

/// Resolve the row press through its mode map before applying shared tree movement.
/// Other pointer input over an entry buffer has no document-carrier fallback.
#[cfg(test)]
pub(super) fn dispatch(
    nav: &mut Navigation,
    keymap: &mut Keymap,
    layout: FrameLayout,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> bool {
    dispatch_with_root(nav, keymap, layout, serial, mouse).0
}

pub(super) fn dispatch_with_root(
    nav: &mut Navigation,
    keymap: &mut Keymap,
    layout: FrameLayout,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> (bool, Option<RootChange>) {
    if let Some(result) = dispatch_double(nav, keymap, layout, serial, mouse) {
        return result;
    }
    let Some(current) = witness(nav, layout) else {
        return (false, None);
    };
    let mode = nav.major_mode();
    let entries = nav.app.entries.as_mut().expect("entry witness owner");
    let mut root = None;
    let changed = dispatch_entries(
        entries,
        layout,
        current,
        serial,
        mouse,
        Some(&mut root),
        |area| {
            keymap
                .mouse_command(area, mouse)
                .map(|command| (command, mode))
        },
    );
    (changed, root)
}

/// Route a proven second tree click before any preview consumes its cell.
pub(super) fn dispatch_double(
    nav: &mut Navigation,
    keymap: &mut Keymap,
    layout: FrameLayout,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> Option<(bool, Option<RootChange>)> {
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) || !mouse.modifiers.is_empty() {
        return None;
    }
    let current = witness(nav, layout)?;
    if current.owner.frame != layout.frame || current.owner.window != layout.window {
        return None;
    }
    if keymap.mouse_command(PointerArea::DirectoryRow, mouse)
        != Some(Command::EntrySelectOrAcceptRow)
    {
        return None;
    }
    let mode = nav.major_mode();
    let entries = nav.app.entries.as_mut()?;
    if entries
        .segment_target((mouse.row as usize, mouse.column as usize), layout, serial)
        .is_some()
    {
        return None;
    }
    let target = entries
        .pointer_double_click((mouse.column as usize, mouse.row as usize), Instant::now())?;
    super::interaction_context::command(Command::EntrySelectOrAcceptRow, entries.root());
    super::pointer_context::capture(
        layout,
        serial,
        crate::event_trace::PointerRegion::DirectoryRow,
        None,
        None,
    );
    super::pointer_context::owner(mode, entries.root());
    super::pointer_context::target(&target);
    let root = match entries.accept_pointer_target(target) {
        super::entry_view::Action::EnterDirectory(path) => Some(RootChange::Directory(path, true)),
        _ => None,
    };
    Some((true, root))
}

/// Resolve commands for a parked entry window without changing frame focus.
pub(super) fn dispatch_window(
    mode: &'static MajorMode,
    entries: &mut super::entry_view::EntryWindow,
    keymap: &mut Keymap,
    layout: FrameLayout,
    runtime: RuntimeId,
    serial: Option<u64>,
    mouse: MouseEvent,
) -> bool {
    let current = entry_witness(entries, runtime, layout);
    dispatch_entries(entries, layout, current, serial, mouse, None, |area| {
        keymap
            .mouse_command_for(
                mode,
                &[
                    super::keymap::Mode::Minibuffer,
                    super::keymap::Mode::EntrySearch,
                ],
                area,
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
    root: Option<&mut Option<RootChange>>,
    resolve: impl FnOnce(PointerArea) -> Option<(Command, &'static MajorMode)>,
) -> bool {
    if current.owner.frame != layout.frame || current.owner.window != layout.window {
        return false;
    }
    let column = mouse.column as usize;
    let row = mouse.row as usize;
    let rect = current.allocation;
    let now = Instant::now();
    if matches!(
        mouse.kind,
        MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
    ) && entries.pointer_presentation().current(current, serial)
        && let Some((link, segment)) = entries.segment_target((row, column), layout, serial)
    {
        let Some((command, _)) = resolve(PointerArea::DirectoryLinkSegment) else {
            return false;
        };
        super::interaction_context::command(command, entries.root());
        if command == Command::EntryLinkHover {
            return entries.preview_row_hover(row, column, layout)
                | entries.hover_preview_row(mouse, serial);
        }
        if command == Command::EntryLinkClick {
            let follow = RootChange::Follow(Follow {
                link: link.to_owned(),
                from_end: segment.from_end,
            });
            entries.clear_segment_click();
            if let Some(root) = root {
                *root = Some(follow);
            }
            return true;
        }
        return false;
    }
    if entries.preview_contains(layout, row, column)
        && matches!(
            mouse.kind,
            MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
        )
    {
        let cleared = entries.root_segment_hover(None);
        let Some((command, _mode)) = resolve(PointerArea::DirectoryPreview) else {
            return cleared;
        };
        super::interaction_context::command(command, entries.root());
        return match command {
            Command::EntryPreviewClick => {
                entries.select_preview_row(row, column, serial) || cleared
            }
            Command::EntryPreviewHover => entries.hover_preview_row(mouse, serial) || cleared,
            _ => cleared,
        };
    }
    if !column.checked_sub(rect.x).is_some_and(|x| x < rect.width)
        || !row.checked_sub(rect.y).is_some_and(|y| y < rect.height)
        || !layout.body_input(layout.leaf_target()).is_some_and(|body| {
            column
                .checked_sub(layout.rects.total.x)
                .zip(row.checked_sub(layout.rects.total.y))
                .is_some_and(|(column, row)| body.contains(column, row))
        })
    {
        return entries.root_segment_hover(None);
    }
    let local_column = column - rect.x;
    let area = if matches!(
        mouse.kind,
        MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
    ) && root_column(entries, rect, current.root_painted_end, mouse).is_some()
    {
        PointerArea::DirectoryRoot
    } else {
        PointerArea::DirectoryRow
    };
    let cleared = entries.clear_preview_row_hover()
        | if area != PointerArea::DirectoryRoot {
            entries.root_segment_hover(None)
        } else {
            false
        };
    let Some((command, mode)) = resolve(area) else {
        return cleared;
    };
    // The presented witness alone admits a click: it proves the painted rows
    // and root segments are the installed ones. Replacement rows still being
    // prepared leave both painted and installed, so a click lands on them.
    if matches!(command, Command::EntryRootClick | Command::EntryRootHover) {
        if !entries.pointer_presentation().current(current, serial) {
            return cleared;
        }
        super::interaction_context::command(command, entries.root());
        if command == Command::EntryRootHover {
            return entries.root_segment_hover(Some(local_column)) || cleared;
        }
        if let Some(path) = entries
            .root_segment(local_column)
            .filter(|path| *path != entries.root())
            && let Some(root) = root
        {
            *root = Some(RootChange::Directory(path.to_owned(), false));
        }
        return true;
    }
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
    if !matches!(
        command,
        Command::EntrySelectRow | Command::EntrySelectOrAcceptRow
    ) {
        return false;
    }
    if !entries.pointer_presentation().current(current, serial) {
        return true;
    }
    super::interaction_context::command(command, entries.root());
    let selected = entries.pointer_select(
        (column, row),
        TreeViewport {
            body_start: rect.y,
            height: rect.height,
            width: rect.width,
        },
        now,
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
