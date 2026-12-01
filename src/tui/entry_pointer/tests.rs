use super::*;
use crate::entry_source::EntryPreviewPlacement;
use crate::tui::ScreenSize;
use crate::tui::entry_view::{HistoryDirection, Opening};
use std::time::Instant;

fn identities() -> [RuntimeId; 2] {
    use crate::tui::buffer_store::{BufferStore, Provisional, ResourceKey};
    let mut store = BufferStore::default();
    let first = store
        .register(
            Provisional {
                key: ResourceKey("first.org".into(), None),
                payload: (),
            },
            &crate::document::mode::ORG_MODE,
        )
        .unwrap();
    let second = store
        .register(
            Provisional {
                key: ResourceKey("second.org".into(), None),
                payload: (),
            },
            &crate::document::mode::ORG_MODE,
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
        root_painted_end: 30,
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
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Fixture(
        crate::test_fixtures::fixture_temp_root().join(format!("pere-entry-pointer-{unique}")),
    );
    let path = root.0.clone();
    directory_at(width, root, path)
}
fn directory_at(width: usize, root: Fixture, path: std::path::PathBuf) -> (Fixture, Navigation) {
    use crate::tui::{App, ScreenSize, entry_view::Opening};
    std::fs::create_dir_all(&path).unwrap();
    let origin = path.join("origin.org");
    std::fs::write(&origin, "* Origin\n").unwrap();
    for file in ["alpha.org", "beta.org"] {
        std::fs::write(path.join(file), "* Preview\nBody.\n").unwrap();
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
        path,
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
            EntryPreviewPlacement::Responsive,
        )
        .entries;
        let row = (allocation.y..allocation.y + allocation.height)
            .find(|row| canvas.row_text(*row).contains("beta.org"))
            .unwrap();
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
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
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("beta.org")
        );
        if width == 100 && offset == 0 {
            std::thread::sleep(std::time::Duration::from_millis(450));
            assert!(dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(7),
                click(allocation.x, row)
            ));
            assert!(
                nav.app
                    .entries
                    .as_mut()
                    .unwrap()
                    .take_accept(width, 30)
                    .is_none()
            );
            assert!(
                nav.app
                    .entries
                    .as_ref()
                    .unwrap()
                    .selected_target()
                    .unwrap()
                    .0
                    .ends_with("beta.org")
            );
        }
        let up = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollUp,
            ..click(allocation.x, allocation.y)
        };
        assert!(dispatch(&mut nav, &mut map, layout, Some(7), up));
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("alpha.org")
        );
        let down = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            ..up
        };
        assert!(dispatch(&mut nav, &mut map, layout, Some(7), down));
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("beta.org")
        );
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
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("alpha.org")
        );
    }
}
#[test]
fn dispatch_rejects_unpresented_filters_and_newer_source_frames() {
    use crate::tui::keymap::Mode;
    let (_fixture, mut nav) = directory(100);
    let layout = nav.app.frame_layout();
    let allocation = super::super::window::ResponsivePolicy::entry_preview(
        layout.rects.body,
        EntryPreviewPlacement::Responsive,
    )
    .entries;
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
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
    assert!(
        nav.app
            .entries
            .as_mut()
            .unwrap()
            .pointer_presentation()
            .current(current, Some(6))
    );
}

/// C1303: while a query's replacement rows are still being prepared, the
/// previous complete listing stays painted (no loading state), so a click
/// lands on the row and root segment the presented frame shows.
#[test]
fn clicks_land_on_painted_rows_while_replacement_rows_prepare() {
    use crate::tui::{canvas::Canvas, keymap::Mode};
    for width in [100, 54] {
        let (_fixture, mut nav) = directory(width);
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
        );
        let layout = nav.app.frame_layout();
        let entries = nav.app.entries.as_mut().unwrap();
        entries.command_text(Command::InputSelfInsert, "b");
        assert!(
            !entries.pointer_rows_ready(),
            "the filter's rows must still be preparing"
        );
        // The presented frame echoes the query over the retained rows.
        let mut canvas = Canvas::new(width, 30);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        stage(&mut nav, layout);
        commit(&mut nav, Some(9));
        let entries = nav.app.entries.as_ref().unwrap();
        let rect = entries.allocations(layout).entries;
        let row = (rect.y..rect.y + rect.height)
            .find(|row| canvas.row_text(*row).contains("alpha.org"))
            .expect("retained alpha row stays painted");
        let root = entries.root().to_owned();
        let ancestor = root.parent().unwrap().to_owned();
        let ancestor_col = (0..rect.width)
            .find(|&col| entries.root_segment(col) == Some(ancestor.as_path()))
            .expect("painted ancestor segment");
        assert_eq!(
            dispatch_with_root(
                &mut nav,
                &mut map,
                layout,
                Some(9),
                click(rect.x + ancestor_col, rect.y)
            )
            .1
            .map(|change| match change {
                RootChange::Directory(path, _) => path,
                _ => panic!("directory reroot"),
            }),
            Some(ancestor),
            "width {width}: the click follows the painted root segment"
        );
        assert!(dispatch(
            &mut nav,
            &mut map,
            layout,
            Some(9),
            click(rect.x, row)
        ));
        let entries = nav.app.entries.as_ref().unwrap();
        assert!(!entries.pointer_rows_ready(), "width {width}");
        assert!(
            entries.selected_target().unwrap().0.ends_with("alpha.org"),
            "width {width}: the click selects the painted row"
        );
    }
}

#[test]
fn directory_row_double_click_uses_keymap_and_enter_acceptance() {
    use crate::tui::{canvas::Canvas, keymap::Mode};
    for (width, directory_target) in [(100, false), (54, false), (100, true), (54, true)] {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = Fixture(
            crate::test_fixtures::fixture_temp_root().join(format!("pere-double-{unique}")),
        );
        let path = fixture.0.clone();
        std::fs::create_dir_all(path.join("child")).unwrap();
        let (_fixture, mut nav) = directory_at(width, fixture, path.clone());
        let layout = nav.app.frame_layout();
        let mut canvas = Canvas::new(width, 30);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        let rect = nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .allocations(layout)
            .entries;
        let name = if directory_target {
            "child"
        } else {
            "alpha.org"
        };
        let row = (rect.y + 1..rect.y + rect.height)
            .find(|&row| canvas.row_text(row).contains(name))
            .unwrap();
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(7));
        let first = dispatch_with_root(&mut nav, &mut map, layout, Some(7), click(rect.x, row));
        assert!(first.0);
        assert!(first.1.is_none());
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with(name)
        );
        nav.app.entries.as_mut().unwrap().repeat_pointer_click(true);
        // Selection can move the tree below a preview at phone width.
        nav.app
            .draw_in(&mut Canvas::new(width, 30), layout)
            .unwrap();
        if width == 54 {
            let moved = nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .allocations(layout)
                .entries;
            assert!(row < moved.y, "the first cell now belongs to the preview");
        }
        stage(&mut nav, layout);
        commit(&mut nav, Some(8));
        let second = dispatch_double(&mut nav, &mut map, layout, Some(8), click(rect.x, row))
            .unwrap_or_else(|| {
                panic!("double click not detected at width {width}, directory {directory_target}")
            });
        assert!(second.0, "second click must reach the tree row");
        if directory_target {
            let mut root = second.1;
            let entries = nav.app.entries.as_mut().unwrap();
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while root.is_none() {
                entries.fit(layout);
                entries.poll();
                if entries.take_pending_accept()
                    && let super::super::entry_view::Action::EnterDirectory(path) =
                        entries.named_command(Command::MenuAccept)
                {
                    root = Some(RootChange::Directory(path, true));
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(root, Some(RootChange::Directory(path.join(name), true)));
        } else {
            assert!(second.1.is_none());
            let entries = nav.app.entries.as_mut().unwrap();
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            loop {
                entries.fit(layout);
                entries.poll();
                if entries.take_pending_accept() {
                    entries.named_command(Command::MenuAccept);
                }
                if let Some((key, _)) = entries.take_accept(width, 30) {
                    assert_eq!(key.0, path.join(name));
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

fn first_row_click(
    width: usize,
    name: &str,
) -> (Fixture, Navigation, Keymap, FrameLayout, MouseEvent) {
    use crate::tui::{canvas::Canvas, keymap::Mode};
    let (fixture, mut nav) = directory(width);
    let layout = nav.app.frame_layout();
    let mut canvas = Canvas::new(width, 30);
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let rect = nav
        .app
        .entries
        .as_ref()
        .unwrap()
        .allocations(layout)
        .entries;
    let row = (rect.y + 1..rect.y + rect.height)
        .find(|&row| canvas.row_text(row).contains(name))
        .unwrap();
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    stage(&mut nav, layout);
    commit(&mut nav, Some(7));
    let mouse = click(rect.x, row);
    assert!(dispatch_with_root(&mut nav, &mut map, layout, Some(7), mouse).0);
    assert!(
        nav.app
            .entries
            .as_ref()
            .unwrap()
            .selected_target()
            .unwrap()
            .0
            .ends_with(name)
    );
    nav.app.entries.as_mut().unwrap().repeat_pointer_click(true);
    (fixture, nav, map, layout, mouse)
}

#[test]
fn double_click_never_accepts_a_replacement_row() {
    let (_fixture, mut nav, mut map, layout, mouse) = first_row_click(54, "alpha.org");
    let entries = nav.app.entries.as_mut().unwrap();
    entries.command_text(Command::InputSelfInsert, "beta");
    let deadline = Instant::now() + std::time::Duration::from_millis(350);
    while entries.waiting() {
        entries.poll();
        assert!(
            Instant::now() < deadline,
            "query must settle inside the click interval"
        );
        std::thread::yield_now();
    }
    assert!(entries.selected_target().unwrap().0.ends_with("beta.org"));
    nav.app
        .draw_in(&mut super::super::canvas::Canvas::new(54, 30), layout)
        .unwrap();
    stage(&mut nav, layout);
    commit(&mut nav, Some(8));
    assert!(dispatch_double(&mut nav, &mut map, layout, Some(8), mouse).is_some());
    let entries = nav.app.entries.as_mut().unwrap();
    assert!(!entries.take_pending_accept());
    assert!(entries.take_accept(54, 30).is_none());
}

#[test]
fn double_click_follows_the_first_target_after_rows_move() {
    let (_fixture, mut nav, mut map, layout, mouse) = first_row_click(54, "beta.org");
    let entries = nav.app.entries.as_mut().unwrap();
    entries.command_text(Command::InputSelfInsert, "beta");
    let deadline = Instant::now() + std::time::Duration::from_millis(350);
    while entries.waiting() {
        entries.poll();
        assert!(
            Instant::now() < deadline,
            "query must settle inside the click interval"
        );
        std::thread::yield_now();
    }
    nav.app
        .draw_in(&mut super::super::canvas::Canvas::new(54, 30), layout)
        .unwrap();
    stage(&mut nav, layout);
    commit(&mut nav, Some(8));
    assert!(dispatch_double(&mut nav, &mut map, layout, Some(8), mouse).is_some());
    assert!(
        nav.app
            .entries
            .as_ref()
            .unwrap()
            .selected_target()
            .unwrap()
            .0
            .ends_with("beta.org")
    );
}

#[test]
fn pending_query_double_click_never_opens_replacement_file() {
    let mut opened = Vec::new();
    for width in [100, 54] {
        let (_fixture, mut nav, mut map, layout, mouse) = first_row_click(width, "alpha.org");
        let entries = nav.app.entries.as_mut().unwrap();
        entries.command_text(Command::InputSelfInsert, "beta");
        assert!(
            entries.waiting(),
            "query must still be pending at the second click"
        );
        let (handled, root) = dispatch_with_root(&mut nav, &mut map, layout, Some(7), mouse);
        assert!(handled);
        assert!(root.is_none());
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let entries = nav.app.entries.as_mut().unwrap();
        loop {
            entries.fit(layout);
            entries.poll();
            if entries.take_pending_accept() {
                entries.named_command(Command::MenuAccept);
            }
            if let Some((key, _)) = entries.take_accept(width, 30) {
                opened.push((width, key.0));
            }
            if !entries.waiting() {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(entries.selected_target().unwrap().0.ends_with("beta.org"));
        if let Some((key, _)) = entries.take_accept(width, 30) {
            opened.push((width, key.0));
        }
    }
    assert!(opened.is_empty(), "replacement files opened: {opened:?}");
}

#[test]
fn rejected_double_click_does_not_change_selection() {
    use crate::tui::keymap::{Mode, Scope};
    let (_fixture, mut nav, mut map, layout, mouse) = first_row_click(54, "alpha.org");
    map.bind_kbd_in(
        Scope::Minor(Mode::EntrySearch),
        "<directory-row> <down-mouse-1>",
        Command::EntrySelectRow,
    )
    .unwrap();
    let entries = nav.app.entries.as_mut().unwrap();
    entries.named_command(Command::MenuNext);
    assert!(entries.selected_target().unwrap().0.ends_with("beta.org"));
    let preview_started = entries.preview_load_started_for_test();
    assert!(dispatch_double(&mut nav, &mut map, layout, Some(7), mouse).is_none());
    let entries = nav.app.entries.as_ref().unwrap();
    assert!(entries.selected_target().unwrap().0.ends_with("beta.org"));
    assert_eq!(entries.preview_load_started_for_test(), preview_started);
}

#[test]
fn root_segments_use_painted_witness_and_named_pointer_commands() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_pointer::tests::root_segments_use_painted_witness_and_named_pointer_commands",
    ) {
        return;
    }
    use crate::tui::{canvas::Canvas, keymap::Mode};
    for width in [100, 54] {
        let (_fixture, mut nav) = directory(width);
        let layout = nav.app.frame_layout();
        let mut canvas = Canvas::new(width, 30);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        let rect = nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .allocations(layout)
            .entries;
        let root = nav.app.entries.as_ref().unwrap().root().to_owned();
        let ancestor = root.parent().unwrap();
        let entries = nav.app.entries.as_ref().unwrap();
        let ancestor_col = (0..rect.width)
            .find(|&col| entries.root_segment(col) == Some(ancestor))
            .expect("visible ancestor");
        let final_col = (0..rect.width)
            .find(|&col| entries.root_segment(col) == Some(root.as_path()))
            .expect("visible root");
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
        );
        assert_eq!(
            canvas.row(rect.y)[rect.x + ancestor_col].attrs & pere_render::Face::BOLD,
            0
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(7));
        assert_eq!(
            dispatch_with_root(
                &mut nav,
                &mut map,
                layout,
                Some(6),
                click(rect.x + ancestor_col, rect.y)
            )
            .1,
            None
        );
        let motion = MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            ..click(rect.x + ancestor_col, rect.y)
        };
        assert!(dispatch_with_root(&mut nav, &mut map, layout, Some(7), motion).0);
        let mut hovered = Canvas::new(width, 30);
        nav.app.draw_in(&mut hovered, layout).unwrap();
        let row = hovered.row(rect.y);
        assert_ne!(
            row[rect.x + ancestor_col].attrs & pere_render::Face::BOLD,
            0
        );
        assert_eq!(
            row[rect.x + final_col].attrs,
            canvas.row(rect.y)[rect.x + final_col].attrs
        );
        assert_eq!(
            pere_text::strip_ansi(&hovered.row_text(rect.y)),
            pere_text::strip_ansi(&canvas.row_text(rect.y))
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(8));
        assert_eq!(
            dispatch_with_root(
                &mut nav,
                &mut map,
                layout,
                Some(8),
                click(rect.x + final_col, rect.y)
            )
            .1,
            None
        );
        assert_eq!(
            dispatch_with_root(
                &mut nav,
                &mut map,
                layout,
                Some(8),
                click(rect.x + ancestor_col, rect.y)
            )
            .1
            .as_ref()
            .map(|change| match change {
                RootChange::Directory(path, _) => path.as_path(),
                _ => panic!("directory reroot"),
            }),
            Some(ancestor)
        );
        assert!(
            dispatch_with_root(
                &mut nav,
                &mut map,
                layout,
                Some(8),
                MouseEvent {
                    row: (rect.y + 1) as u16,
                    ..motion
                }
            )
            .0
        );
        let mut cleared = Canvas::new(width, 30);
        nav.app.draw_in(&mut cleared, layout).unwrap();
        assert_eq!(
            cleared.row(rect.y)[rect.x + ancestor_col].attrs,
            canvas.row(rect.y)[rect.x + ancestor_col].attrs
        );
    }
}

#[test]
fn truncated_root_row_only_routes_visible_proved_segments() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_pointer::tests::truncated_root_row_only_routes_visible_proved_segments",
    ) {
        return;
    }
    use crate::tui::{canvas::Canvas, keymap::Mode};
    let (_fixture, mut nav) = directory(22);
    let layout = nav.app.frame_layout();
    let mut canvas = Canvas::new(22, 30);
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let entries = nav.app.entries.as_ref().unwrap();
    let rect = entries.allocations(layout).entries;
    let root = entries.root().to_owned();
    let ancestor = root.parent().unwrap();
    let col = (0..rect.width)
        .find(|&col| entries.root_segment(col) == Some(ancestor))
        .expect("visible ancestor");
    let partial_root = (0..rect.width)
        .find(|&col| entries.root_segment(col) == Some(root.as_path()))
        .expect("visible root prefix");
    assert!(
        !canvas
            .row_text(rect.y)
            .contains(root.file_name().unwrap().to_str().unwrap())
    );
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    stage(&mut nav, layout);
    commit(&mut nav, Some(9));
    assert_eq!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(9),
            click(rect.x + col, rect.y)
        )
        .1
        .as_ref()
        .map(|change| match change {
            RootChange::Directory(path, _) => path.as_path(),
            _ => panic!("directory reroot"),
        }),
        Some(ancestor)
    );
    assert_eq!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(9),
            click(rect.x + partial_root, rect.y)
        )
        .1,
        None
    );
    assert_eq!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(9),
            click(rect.x + rect.width, rect.y)
        )
        .1,
        None
    );
}

#[test]
fn long_root_row_ends_with_an_inert_ellipsis_at_phone_width() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_pointer::tests::long_root_row_ends_with_an_inert_ellipsis_at_phone_width",
    ) {
        return;
    }
    use crate::tui::{canvas::Canvas, keymap::Mode};
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Fixture(crate::test_fixtures::fixture_temp_root().join(format!("p{unique}")));
    let path = root
        .0
        .join("aaaaaaaaaaaa/bbbbbbbbbbbbbbb/cccccccccccccccc/dddddddddddddd/eeeeeeeeeeeee");
    let (_fixture, mut nav) = directory_at(54, root, path.clone());
    let layout = nav.app.frame_layout();
    let mut canvas = Canvas::new(54, 30);
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let entries = nav.app.entries.as_ref().unwrap();
    let rect = entries.allocations(layout).entries;
    assert_eq!(rect.width, 54);
    let row = pere_text::strip_ansi(&canvas.row_text(rect.y));
    assert_eq!(row.trim_end().chars().last(), Some('…'), "{row}");
    assert_eq!(crate::tui::label_width(row.trim_end()), 54, "{row}");
    assert!(!row.contains("eeeeeeeeeeeee"), "{row}");
    // The `…` cell is outside the painted extent; the cell before it routes.
    assert_eq!(entries.root_painted_end(), 53);
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    stage(&mut nav, layout);
    commit(&mut nav, Some(11));
    assert_eq!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(11),
            click(rect.x + 53, rect.y)
        )
        .1,
        None
    );
    assert!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(11),
            click(rect.x + 52, rect.y)
        )
        .1
        .is_some()
    );
}

#[test]
fn clipped_wide_root_character_has_no_target_on_blank_cell() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_pointer::tests::clipped_wide_root_character_has_no_target_on_blank_cell",
    ) {
        return;
    }
    use crate::tui::{canvas::Canvas, keymap::Mode};
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Fixture(crate::test_fixtures::fixture_temp_root().join(format!("p{unique}")));
    let width = 54;
    let base = root.0.clone();
    let (root, mut initial) = directory_at(width, root, base.clone());
    let layout = initial.app.frame_layout();
    let mut canvas = Canvas::new(width, 30);
    initial.app.draw_in(&mut canvas, layout).unwrap();
    let painted = initial.app.entries.as_ref().unwrap().root_painted_end();
    // The base row already paints its trailing slash. Leave one column for
    // the padding component's slash and one for the clipped wide glyph.
    let padding = width.checked_sub(painted + 2).unwrap();
    drop(initial);
    let path = base.join("p".repeat(padding)).join("界").join("leaf");
    let (_fixture, mut nav) = directory_at(width, root, path.clone());
    let layout = nav.app.frame_layout();
    let mut canvas = Canvas::new(54, 30);
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let entries = nav.app.entries.as_ref().unwrap();
    let rect = entries.allocations(layout).entries;
    assert_eq!(rect.width, 54);
    assert_eq!(entries.root_segment(53), path.parent());
    // The clipped wide glyph's cell carries the root row's `…`, which is
    // no pointer target.
    assert_eq!(
        pere_text::strip_ansi(&canvas.row_text(rect.y))
            .chars()
            .last(),
        Some('…')
    );
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    stage(&mut nav, layout);
    commit(&mut nav, Some(10));
    assert_eq!(
        dispatch_with_root(
            &mut nav,
            &mut map,
            layout,
            Some(10),
            click(rect.x + 53, rect.y)
        )
        .1,
        None
    );
}

#[test]
fn wheel_over_root_segments_uses_directory_row_commands() {
    use crate::tui::{canvas::Canvas, keymap::Mode};
    for width in [100, 54] {
        let (_fixture, mut nav) = directory(width);
        let layout = nav.app.frame_layout();
        nav.app
            .draw_in(&mut Canvas::new(width, 30), layout)
            .unwrap();
        let entries = nav.app.entries.as_ref().unwrap();
        let rect = entries.allocations(layout).entries;
        let column = (0..rect.width)
            .find(|&column| entries.root_segment(column).is_some())
            .unwrap();
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(6));
        let initial_down = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            ..click(rect.x + column, rect.y)
        };
        assert!(dispatch_with_root(&mut nav, &mut map, layout, Some(6), initial_down).0);
        let entries = nav.app.entries.as_mut().unwrap();
        assert!(entries.selected_target().unwrap().0.ends_with("alpha.org"));
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let layout = nav.app.frame_layout();
        nav.app
            .draw_in(&mut Canvas::new(width, 30), layout)
            .unwrap();
        let entries = nav.app.entries.as_ref().unwrap();
        let rect = entries.allocations(layout).entries;
        let column = (0..rect.width)
            .find(|&column| entries.root_segment(column).is_some())
            .unwrap();
        assert!(entries.selected_target().unwrap().0.ends_with("alpha.org"));
        stage(&mut nav, layout);
        commit(&mut nav, Some(7));
        let down = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            ..click(rect.x + column, rect.y)
        };
        assert!(dispatch_with_root(&mut nav, &mut map, layout, Some(7), down).0);
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("beta.org")
        );
        let up = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollUp,
            ..down
        };
        assert!(dispatch_with_root(&mut nav, &mut map, layout, Some(7), up).0);
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .unwrap()
                .0
                .ends_with("alpha.org")
        );
    }
}

#[test]
fn directory_modeline_segments_use_shared_keymap_and_reroot_action() {
    if !crate::test_fixtures::run_with_fixture_home(
        "tui::entry_pointer::tests::directory_modeline_segments_use_shared_keymap_and_reroot_action",
    ) {
        return;
    }
    use crate::tui::{ModelineData, canvas::Canvas, keymap::Mode};
    for width in [100, 54] {
        let root = Fixture(
            crate::test_fixtures::fixture_temp_root().join(format!("m{}", std::process::id())),
        );
        let path = root.0.clone();
        let (_fixture, mut nav) = directory_at(width, root, path.clone());
        let entries = nav.app.entries.as_mut().unwrap();
        entries.command(
            Command::MenuNext,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while entries.pending() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let layout = nav.app.frame_layout();
        let mut canvas = Canvas::new(width, 30);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        assert_eq!(
            nav.app.modeline_resource_path(),
            Some(path.join("alpha.org").as_path())
        );
        let cache = nav.app.modeline_cache().unwrap();
        let directory_column = (0..width)
            .find(|&column| {
                cache
                    .target(column)
                    .is_some_and(|target| target.is_directory && target.directory != path)
            })
            .unwrap_or_else(|| {
                panic!(
                    "width {width}, modeline: {}",
                    canvas.row_text(layout.rects.modeline.y)
                )
            });
        let basename_column = (0..width)
            .find(|&column| {
                cache
                    .target(column)
                    .is_some_and(|target| !target.is_directory)
            })
            .unwrap();
        let directory = cache.target(directory_column).unwrap().directory.clone();
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[Mode::Minibuffer, Mode::EntrySearch],
        );
        let click_event = click(directory_column, layout.rects.modeline.y);
        let command = map
            .mouse_command_for(
                &crate::mode::DIRECTORY_MODE,
                &[],
                PointerArea::ModelineFilename,
                click_event,
            )
            .unwrap();
        assert_eq!(command, Command::ModelineOpenPath);
        assert!(
            matches!(nav.app.entries.as_ref().unwrap().modeline_pointer_action(command, directory_column),
            Some(super::super::entry_view::Action::Root(root)) if root == directory)
        );
        assert!(matches!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .modeline_pointer_action(command, basename_column),
            Some(super::super::entry_view::Action::Handled)
        ));
        let motion = MouseEvent {
            kind: MouseEventKind::Moved,
            ..click_event
        };
        assert_eq!(
            map.mouse_command_for(
                &crate::mode::DIRECTORY_MODE,
                &[],
                PointerArea::ModelineFilename,
                motion
            ),
            Some(Command::ModelineHoverPath)
        );
        assert!(
            nav.app
                .modeline_cache()
                .unwrap()
                .hover_at(Some(directory_column))
        );
        let mut hovered = Canvas::new(width, 30);
        nav.app.draw_in(&mut hovered, layout).unwrap();
        assert_ne!(
            hovered.row(layout.rects.modeline.y)[directory_column].attrs & pere_render::Face::BOLD,
            0
        );
        assert_eq!(
            pere_text::strip_ansi(&canvas.row_text(layout.rects.modeline.y)),
            pere_text::strip_ansi(&hovered.row_text(layout.rects.modeline.y))
        );
        assert!(nav.app.modeline_cache().unwrap().hover_at(None));
    }
}

#[test]
fn directory_preview_click_uses_keymap_and_clears_excluding_query() {
    use crate::tui::{canvas::Canvas, keymap::Mode};
    for width in [100, 54] {
        for (query, target_name) in [
            ("", "file.txt"),
            ("folder/$", "file.txt"),
            ("folder/$", "child"),
            ("folder", "file.txt"),
        ] {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = Fixture(
                crate::test_fixtures::fixture_temp_root()
                    .join(format!("pere-preview-click-{unique}")),
            );
            std::fs::create_dir_all(root.0.join("folder/child")).unwrap();
            std::fs::write(root.0.join("folder/file.txt"), "preview file").unwrap();
            let path = root.0.clone();
            let (_fixture, mut nav) = directory_at(width, root, path.clone());
            let layout = nav.app.frame_layout();
            let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
            map.set_modes(
                &crate::mode::DIRECTORY_MODE,
                &[Mode::Minibuffer, Mode::EntrySearch],
            );
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            for ch in query.chars() {
                nav.app.entries.as_mut().unwrap().command(
                    Command::InputSelfInsert,
                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                );
            }
            while nav.app.entries.as_ref().unwrap().waiting() {
                nav.app.entries.as_mut().unwrap().poll();
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let mut canvas = Canvas::new(width, 30);
            nav.app.draw_in(&mut canvas, layout).unwrap();
            let tree = nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .allocations(layout)
                .entries;
            let row = (tree.y..tree.y + tree.height)
                .find(|&y| canvas.row_text(y).contains("folder"))
                .unwrap();
            stage(&mut nav, layout);
            commit(&mut nav, Some(1));
            assert!(dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(1),
                click(tree.x, row)
            ));
            while nav.app.entries.as_ref().unwrap().waiting() {
                nav.app.entries.as_mut().unwrap().poll();
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            nav.app.draw_in(&mut canvas, layout).unwrap();
            let preview = nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .allocations(layout)
                .preview;
            let row = (preview.y..preview.y + preview.height)
                .find(|&y| canvas.row_text(y).contains(target_name))
                .unwrap();
            assert!(
                nav.app
                    .entries
                    .as_mut()
                    .unwrap()
                    .preview_for_test()
                    .pointer_target(row, preview.x + 4, Some(2))
                    .is_none(),
                "an unwritten directory preview has no target"
            );
            stage(&mut nav, layout);
            commit(&mut nav, Some(2));
            nav.app
                .entries
                .as_mut()
                .unwrap()
                .commit_preview_paint(Some(2), Instant::now());
            assert!(!dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(1),
                click(preview.x + 4, row)
            ));
            let target = nav
                .app
                .entries
                .as_mut()
                .unwrap()
                .preview_for_test()
                .pointer_target(row, preview.x + 4, Some(2));
            assert!(
                target.is_some(),
                "width {width} query {query:?} preview {preview:?} row {row} screen {:?} selection {:?}",
                canvas.row_text(row),
                nav.app.entries.as_ref().unwrap().selected_target()
            );
            let motion = MouseEvent {
                kind: MouseEventKind::Moved,
                ..click(preview.x + 4, row)
            };
            assert!(dispatch(&mut nav, &mut map, layout, Some(2), motion));
            let mut hovered = Canvas::new(width, 30);
            nav.app.draw_in(&mut hovered, layout).unwrap();
            assert_ne!(
                hovered.row(row)[preview.x + 4].attrs & pere_render::Face::BOLD,
                0
            );
            stage(&mut nav, layout);
            commit(&mut nav, Some(3));
            nav.app
                .entries
                .as_mut()
                .unwrap()
                .commit_preview_paint(Some(3), Instant::now());
            assert!(dispatch(
                &mut nav,
                &mut map,
                layout,
                Some(3),
                click(preview.x + 4, row)
            ));
            while nav.app.entries.as_ref().unwrap().waiting() {
                nav.app.entries.as_mut().unwrap().poll();
                assert!(Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(
                nav.app
                    .entries
                    .as_ref()
                    .unwrap()
                    .selected_target()
                    .unwrap()
                    .0,
                path.join("folder").join(target_name)
            );
            if query == "folder" {
                nav.app.draw_in(&mut canvas, layout).unwrap();
                assert!(
                    (0..30).all(|row| !canvas.row_text(row).contains("alpha.org")),
                    "matching query remains active"
                );
            }
            // The preview click was one history step: back restores the
            // query and selection it left, in place, and forward returns.
            let clicked = nav.app.entries.as_ref().unwrap().history_for_test();
            let after = (clicked.1.to_owned(), path.join("folder").join(target_name));
            assert_eq!(clicked.0, (1, 0));
            let size = ScreenSize { width, height: 30 };
            for (direction, query, selected, lengths) in [
                (
                    HistoryDirection::Back,
                    query.to_owned(),
                    path.join("folder"),
                    (0, 1),
                ),
                (HistoryDirection::Forward, after.0, after.1, (1, 0)),
            ] {
                let mut pending = None;
                Opening::travel(&mut nav, &mut pending, direction, size).unwrap();
                assert!(pending.is_none(), "the same listing restores in place");
                while nav.app.entries.as_ref().unwrap().waiting() {
                    nav.app.entries.as_mut().unwrap().poll();
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let entries = nav.app.entries.as_ref().unwrap();
                assert_eq!(entries.history_for_test(), (lengths, query.as_str()));
                assert_eq!(entries.selected_target().unwrap().0, selected);
            }
        }
    }
}

mod segment_clicks;
