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
mod tests {
    use super::*;

    fn identities() -> [RuntimeId; 2] {
        use crate::tui::buffer_store::{BufferStore, Provisional, ResourceKey};
        let mut store = BufferStore::default();
        let first = store
            .register(
                Provisional {
                    key: ResourceKey("first.org".into(), None),
                    payload: (),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        let second = store
            .register(
                Provisional {
                    key: ResourceKey("second.org".into(), None),
                    payload: (),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        [first.lease.runtime(), second.lease.runtime()]
    }
    fn record(runtime: RuntimeId) -> Witness {
        Witness {
            owner: WindowRef::PRIMARY,
            runtime,
            generation: 3,
            top: 4,
            allocation: Rect {
                x: 51,
                y: 2,
                width: 49,
                height: 20,
            },
        }
    }
    #[test]
    fn only_committed_matching_entry_rows_have_authority() {
        let [runtime, other] = identities();
        let shown = record(runtime);
        let mut map = Presentation::default();
        map.stage(shown);
        assert!(!map.current(shown, Some(1)));
        map.commit(Some(1));
        assert!(map.current(shown, Some(1)));
        map.commit(Some(2));
        assert!(
            !map.current(shown, Some(2)),
            "an overlay frame without painted entry rows clears their authority"
        );
        map.stage(shown);
        map.commit(Some(1));
        for changed in [
            Witness {
                generation: 4,
                ..shown
            },
            Witness { top: 5, ..shown },
            Witness {
                allocation: Rect {
                    width: 48,
                    ..shown.allocation
                },
                ..shown
            },
            Witness {
                runtime: other,
                ..shown
            },
            Witness {
                owner: WindowRef {
                    frame: super::super::window::FrameId(1),
                    ..shown.owner
                },
                ..shown
            },
        ] {
            assert!(!map.current(changed, Some(1)));
        }
        assert!(
            !map.current(shown, Some(2)),
            "a newer source frame invalidates retained rows"
        );
        assert!(!map.current(shown, None));
        map.stage(shown);
        map.commit(None);
        assert!(
            !map.current(shown, Some(1)),
            "a failed present cannot install rows"
        );
    }

    #[test]
    fn relative_movement_keeps_allocation_authority_through_row_changes() {
        let [runtime, other] = identities();
        let shown = record(runtime);
        let mut map = Presentation::default();
        map.stage(shown);
        map.commit(Some(1));
        let shifted = Witness {
            generation: 4,
            top: 5,
            ..shown
        };
        assert!(map.current_allocation(shifted, Some(1)));
        assert!(!map.current(shifted, Some(1)));
        for changed in [
            Witness {
                runtime: other,
                ..shown
            },
            Witness {
                allocation: Rect {
                    width: 48,
                    ..shown.allocation
                },
                ..shown
            },
            Witness {
                owner: WindowRef {
                    window: super::super::window::WindowId::at(1),
                    ..shown.owner
                },
                ..shown
            },
        ] {
            assert!(!map.current_allocation(changed, Some(1)));
        }
        assert!(!map.current_allocation(shown, None));
        assert!(!map.current_allocation(shown, Some(2)));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(map.current_allocation(shifted, Some(1)));
            }
        });
        assert_eq!(allocations, 0);
        map.commit(Some(2));
        assert!(
            !map.current_allocation(shown, Some(2)),
            "covering frame clears authority"
        );
        map.stage(shown);
        map.commit(None);
        assert!(
            !map.current_allocation(shown, Some(1)),
            "failed frame clears authority"
        );
    }

    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn directory(width: usize) -> (Fixture, Navigation) {
        use crate::tui::{entry_view::Opening, App, ScreenSize};
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Fixture(std::env::temp_dir().join(format!("ov-entry-pointer-{unique}")));
        std::fs::create_dir_all(&root.0).unwrap();
        let origin = root.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        for file in ["alpha.org", "beta.org"] {
            std::fs::write(root.0.join(file), "* Preview\nBody.\n").unwrap();
        }
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, width, 30),
            None,
            false,
            origin,
        );
        let opening = Opening::start(
            &nav,
            &crate::mode::DIRECTORY_MODE,
            root.0.clone(),
            ScreenSize { width, height: 30 },
        )
        .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let layout = nav.app.frame_layout();
        let entries = nav.app.entries.as_mut().unwrap();
        entries.fit(layout);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        (root, nav)
    }
    fn click(column: usize, row: usize) -> MouseEvent {
        MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: column as u16,
            row: row as u16,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }
    #[test]
    fn named_dispatch_selects_painted_rows_at_phone_and_translated_desktop_sizes() {
        use crate::tui::{canvas::Canvas, keymap::Mode, window::Placement};
        for (width, offset) in [(100, 0), (54, 0), (54, 55)] {
            let (_fixture, mut nav) = directory(width);
            if offset != 0 {
                let right = WindowRef {
                    frame: super::super::window::FrameId(0),
                    window: super::super::window::WindowId::at(1),
                };
                assert!(nav.split_window(right, width, 30));
                assert!(nav.select_parked(right));
                let local = nav.app.frame_layout();
                let entries = nav.app.entries.as_mut().unwrap();
                entries.fit(local);
                let deadline = Instant::now() + std::time::Duration::from_secs(10);
                while entries.waiting() {
                    entries.poll();
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            // Exercise pointer dispatch with the normal file-preview allocation.
            // Directory opening now starts on its root with the preview hidden.
            let entries = nav.app.entries.as_mut().unwrap();
            entries.command(
                Command::MenuNext,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            );
            assert!(entries.selected_target().unwrap().0.ends_with("alpha.org"));
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while entries.waiting() {
                entries.poll();
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let layout = nav.app.frame_layout().placed(Placement {
                x: offset,
                frame_width: width + offset,
            });
            let mut canvas = Canvas::new(width + offset, 30);
            nav.app.draw_in(&mut canvas, layout).unwrap();
            let allocation = super::super::window::ResponsivePolicy::entry_preview(
                layout.rects.body,
                super::super::window::EntryPreviewPlacement::Responsive,
            )
            .entries;
            let row = (allocation.y..allocation.y + allocation.height)
                .find(|row| canvas.row_text(*row).contains("beta.org"))
                .unwrap();
            let mut map = Keymap::document_defaults();
            map.set_modes(
                &crate::mode::DIRECTORY_MODE,
                &[Mode::Minibuffer, Mode::EntrySearch],
                &[],
            );
            stage(&mut nav, layout);
            commit(&mut nav, Some(7));
            let before = nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .clone();
            assert!(!dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(7),
                click(layout.rects.modeline.x, layout.rects.modeline.y)
            ));
            assert!(!dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(7),
                click(allocation.x, allocation.y + allocation.height - 1)
            ));
            assert_eq!(
                nav.app
                    .entries
                    .as_ref()
                    .unwrap()
                    .selected_target()
                    .unwrap()
                    .0,
                before
            );
            assert!(
                dispatch(
                    &mut nav,
                    &mut map,
                    layout,
                    Some(7),
                    click(allocation.x, row)
                ),
                "width {width}, offset {offset}, row {row}"
            );
            assert!(nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("beta.org"));
            let up = MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollUp,
                ..click(allocation.x, allocation.y)
            };
            assert!(dispatch(&mut nav, &mut map, layout, Some(7), up));
            assert!(nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("alpha.org"));
            let down = MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollDown,
                ..up
            };
            assert!(dispatch(&mut nav, &mut map, layout, Some(7), down));
            assert!(nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("beta.org"));
            assert!(!dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(7),
                MouseEvent {
                    row: layout.rects.modeline.y as u16,
                    ..down
                }
            ));
            // Keyboard movement continues from the clicked entry.
            nav.app.entries.as_mut().unwrap().command(
                Command::MenuPrevious,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Up,
                    crossterm::event::KeyModifiers::NONE,
                ),
            );
            assert!(nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("alpha.org"));
        }
    }
    #[test]
    fn dispatch_rejects_unpresented_filters_and_newer_source_frames() {
        use crate::tui::keymap::Mode;
        let (_fixture, mut nav) = directory(100);
        let layout = nav.app.frame_layout();
        let allocation = super::super::window::ResponsivePolicy::entry_preview(
            layout.rects.body,
            super::super::window::EntryPreviewPlacement::Responsive,
        )
        .entries;
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
            &[],
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(5));
        let before = nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .selected_target()
            .unwrap()
            .0
            .clone();
        assert!(dispatch(
            &mut nav,
            &mut map,
            layout,
            Some(6),
            click(allocation.x, allocation.y + 2)
        ));
        assert_eq!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0,
            before
        );
        nav.app.entries.as_mut().unwrap().command(
            Command::InputSelfInsert,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('b'),
                crossterm::event::KeyModifiers::NONE,
            ),
        );
        assert!(dispatch(
            &mut nav,
            &mut map,
            layout,
            Some(5),
            click(allocation.x, allocation.y + 2)
        ));
        assert_eq!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0,
            before
        );
        // A complete echo-only redraw renews the same row authority.
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !nav.app.entries.as_ref().unwrap().pointer_rows_ready() {
            assert!(Instant::now() < deadline);
            nav.app.entries.as_mut().unwrap().poll();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        stage(&mut nav, layout);
        commit(&mut nav, Some(6));
        let current = witness(&nav, layout).unwrap();
        assert!(nav
            .app
            .entries
            .as_mut()
            .unwrap()
            .pointer_presentation()
            .current(current, Some(6)));
    }
}
