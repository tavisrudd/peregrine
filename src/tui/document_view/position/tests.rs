//! A card's metadata rows are the buffer's generated text (window plan,
//! =decision-buffer-text=): with `d` on, the raw title line and drawer show
//! the same file text at other buffer positions, and every position
//! consumer treats the two as unrelated text.

use crate::tui::cell_map::{CellTarget, Witness};
use crate::tui::cursor_motion::{CursorCommand, CursorState};
use crate::tui::cursor_tests::{present, step};
use crate::tui::motion::VisualPoint;
use crate::tui::{App, Canvas, Navigation};
use crossterm::event::KeyModifiers;
use std::path::Path;

const CARD: &str = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:  C9001\n:TODO_STATE: STARTED\n:GROUPS:   C1154\n:DEPENDS_ON: C1155 C1154\n:END:\n#+title: Fixture card rendered from the title line\n\n* Context\nBody mentions C1154 once.\n";

const PATH: &str = "notes/C9001/index.org";

/// Which text point is on: the file's raw text or the generated rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copy {
    Raw,
    Rendered,
}

/// A card window at `width` with the metadata toggle on.
fn card(width: usize) -> Navigation {
    card_from(CARD, width)
}

fn card_from(text: &str, width: usize) -> Navigation {
    let path = Path::new(PATH);
    let mut nav = Navigation::new(
        App::new(text, path, width, 30),
        None,
        false,
        path.to_owned(),
    );
    toggle_drawers(&mut nav);
    assert!(nav.app.show_drawers);
    nav
}

/// `d`, as the event loop runs it: the named command stages the change and
/// the window adopts the staged rows.
fn toggle_drawers(nav: &mut Navigation) {
    let document = nav.app.buffer.prepared_document().clone();
    let screen = crate::tui::ScreenSize {
        width: nav.app.width,
        height: nav.app.height,
    };
    assert_eq!(
        crate::tui::visibility_dispatch::run_visibility_command(
            nav,
            &document,
            None,
            crate::tui::keymap::Command::ToggleDrawers,
            screen,
            None,
        ),
        None
    );
    if let Some(stage) = nav.stage_rx.take() {
        nav.app.adopt_stage(stage.recv().unwrap());
        crate::tui::visibility_dispatch::run_waiting_command(nav, &document, None, screen);
    }
}

/// The first row at or after `from` whose text contains `needle`.
fn row_with(app: &App, from: usize, needle: &str) -> usize {
    (from..app.view.source_lines.len())
        .find(|row| app.view.plain_row(*row).contains(needle))
        .unwrap_or_else(|| panic!("no row with {needle:?}"))
}

/// The raw row holding `needle`, below the metadata rows.
fn raw_row(app: &App, needle: &str) -> usize {
    row_with(app, app.view.meta_rows, needle)
}

/// The presented cell of the glyph at `column` of the plain `row`.
fn cell(app: &App, canvas: &Canvas, witness: &Witness, row: usize, column: usize) -> CellTarget {
    let screen = witness.body.y + row - witness.top;
    let target = canvas
        .positions
        .pointer_cell(witness, screen, witness.body.x + column)
        .unwrap_or_else(|| panic!("row {row} column {column} has a presented cell"));
    assert_eq!(target.row, screen, "{:?}", app.view.plain_row(row));
    target
}

/// Put point on the glyph at `column` of `row`, as motion or a click does.
fn install(nav: &mut Navigation, width: usize, row: usize, column: usize) -> CellTarget {
    let (canvas, witness) = present(nav, width);
    let target = cell(&nav.app, &canvas, &witness, row, column);
    crate::tui::cursor_dispatch::install_stop(
        &mut nav.app,
        VisualPoint {
            witness,
            target,
            goal_column: None,
        },
        true,
    );
    target
}

fn point_copy(app: &App) -> Copy {
    let byte = app.source_point().expect("point has a position").byte();
    if app
        .buffer
        .prepared_document()
        .generated()
        .is_some_and(|region| region.contains(byte))
    {
        Copy::Rendered
    } else {
        Copy::Raw
    }
}

/// The row the painted cursor is on, as a content row.
fn painted_row(nav: &mut Navigation, width: usize) -> usize {
    let (canvas, witness) = present(nav, width);
    let (_, row) = canvas.cursor().expect("the cursor is painted");
    row - witness.body.y + witness.top
}

/// The painted cursor's column and row.
fn painted(nav: &mut Navigation, width: usize) -> (usize, usize) {
    let (canvas, witness) = present(nav, width);
    let (column, row) = canvas.cursor().expect("the cursor is painted");
    (column - witness.body.x, row - witness.body.y + witness.top)
}

/// Apply `command` from the painted cursor, as the key does.
fn key(nav: &mut Navigation, width: usize, command: CursorCommand) {
    let (canvas, witness) = present(nav, width);
    let state = CursorState {
        target: canvas
            .cursor()
            .and_then(|(column, row)| canvas.positions.pointer_cell(&witness, row, column))
            .expect("the cursor has a cell"),
        goal_column: None,
    };
    let next = step(&canvas, &witness, state, command);
    crate::tui::cursor_dispatch::install_stop(
        &mut nav.app,
        VisualPoint {
            witness,
            target: next.target,
            goal_column: next.goal_column,
        },
        true,
    );
}

#[test]
fn motion_walks_every_raw_row_and_both_copies_stay_across_reflow() {
    for (width, other) in [(100, 54), (54, 100)] {
        let mut nav = card(width);
        // Down from the top passes every row, raw drawer lines included.
        install(&mut nav, width, 0, 0);
        let last = row_with(&nav.app, 0, "Body mentions");
        let mut seen = vec![nav.app.cursor];
        while nav.app.cursor < last {
            let before = nav.app.cursor;
            key(&mut nav, width, CursorCommand::NextRow);
            assert!(nav.app.cursor > before, "Down stuck on row {before}");
            seen.push(nav.app.cursor);
        }
        for needle in [":GROUPS:", ":DEPENDS_ON:", ":END:", "#+title:"] {
            assert!(
                seen.contains(&raw_row(&nav.app, needle)),
                "{needle} at {width}: {seen:?}"
            );
        }
        // And Up back to the top.
        while nav.app.cursor > 0 {
            let before = nav.app.cursor;
            key(&mut nav, width, CursorCommand::PreviousRow);
            assert!(nav.app.cursor < before, "Up stuck on row {before}");
        }

        // The card ID on the raw line, then on the rendered row.
        let groups = raw_row(&nav.app, ":GROUPS:");
        let id = nav.app.view.plain_row(groups).find("C1154").unwrap();
        install(&mut nav, width, groups, id);
        assert_eq!(point_copy(&nav.app), Copy::Raw);
        for size in [other, width] {
            nav.app.reflow(size, 30);
            let row = painted_row(&mut nav, size);
            assert_eq!(nav.app.cursor, row);
            assert!(nav.app.view.plain_row(row).contains(":GROUPS:"));
        }
        let rendered = row_with(&nav.app, 0, "Groups:");
        assert!(rendered < nav.app.view.meta_rows);
        let id = nav.app.view.plain_row(rendered).find("C1154").unwrap();
        install(&mut nav, width, rendered, id);
        assert_eq!(point_copy(&nav.app), Copy::Rendered);
        for size in [other, width] {
            nav.app.reflow(size, 30);
            let row = painted_row(&mut nav, size);
            assert_eq!(nav.app.cursor, row);
            assert!(nav.app.view.plain_row(row).starts_with("Groups:"));
        }
    }
}

#[test]
fn a_click_on_either_copy_puts_point_on_that_copy() {
    use crate::tui::window::MouseTarget;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    for width in [100, 54] {
        let mut nav = card(width);
        let groups = raw_row(&nav.app, ":GROUPS:");
        let depends = raw_row(&nav.app, ":DEPENDS_ON:");
        let title = raw_row(&nav.app, "#+title:");
        let rendered = row_with(&nav.app, 0, "Groups:");
        let at = |row: usize, needle: &str| nav.app.view.plain_row(row).find(needle).unwrap();
        for (row, column, copy) in [
            (groups, at(groups, "C1154"), Copy::Raw),
            (rendered, 1, Copy::Rendered),
            (depends, at(depends, "C1155"), Copy::Raw),
            (title, at(title, "title"), Copy::Raw),
            (title, at(title, "Fixture"), Copy::Raw),
        ] {
            let (canvas, witness) = present(&mut nav, width);
            let target = cell(&nav.app, &canvas, &witness, row, column);
            let layout = nav.app.frame_layout();
            nav.app.mouse_in_with_position(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: target.column as u16,
                    row: target.row as u16,
                    modifiers: KeyModifiers::NONE,
                },
                layout,
                MouseTarget::Window(layout.window),
                Some(VisualPoint {
                    witness,
                    target,
                    goal_column: None,
                }),
            );
            assert_eq!(nav.app.cursor, row, "width {width} column {column}");
            assert_eq!(point_copy(&nav.app), copy);
            assert_eq!(painted_row(&mut nav, width), row);
        }
    }
}

#[test]
fn search_counts_and_lands_on_both_copies() {
    for width in [100, 54] {
        let mut nav = card(width);
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "C1154".into();
        nav.app.refresh_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        let rows: Vec<usize> = nav
            .app
            .search()
            .unwrap()
            .occurrences
            .occurrences
            .iter()
            .map(|occurrence| occurrence.row)
            .collect();
        let meta = nav.app.view.meta_rows;
        let expected = vec![
            row_with(&nav.app, 0, "Groups:"),
            row_with(&nav.app, 0, "Depends on:"),
            raw_row(&nav.app, ":GROUPS:"),
            raw_row(&nav.app, ":DEPENDS_ON:"),
            raw_row(&nav.app, "Body mentions"),
        ];
        assert_eq!(rows, expected, "width {width}");
        for (index, row) in expected.iter().copied().enumerate() {
            if index > 0 {
                nav.app.move_search_match(1, false);
            }
            assert_eq!(nav.app.cursor, row, "match {index} at width {width}");
            let rendered = row < meta;
            assert_eq!(
                point_copy(&nav.app),
                if rendered { Copy::Rendered } else { Copy::Raw },
                "match {index}"
            );
            assert_eq!(painted_row(&mut nav, width), row, "match {index}");
        }
        // Accept on the raw :GROUPS: match; point stays there and moves.
        nav.app.move_search_match(-2, false);
        let groups = raw_row(&nav.app, ":GROUPS:");
        assert_eq!(nav.app.cursor, groups);
        assert!(nav.app.search_input_command(
            Some(crate::tui::keymap::Command::MenuAccept),
            None,
            None
        ));
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert!(nav.app.search().is_none());
        assert_eq!(point_copy(&nav.app), Copy::Raw);
        nav.app.reflow(if width == 100 { 54 } else { 100 }, 30);
        nav.app.reflow(width, 30);
        assert_eq!(nav.app.cursor, raw_row(&nav.app, ":GROUPS:"));
        let before = painted(&mut nav, width);
        key(&mut nav, width, CursorCommand::ForwardCell);
        assert_ne!(painted(&mut nav, width), before, "Right moves");
    }
}

/// Selecting the raw `#+title` match keeps a painted cursor that moves.
#[test]
fn a_raw_title_match_lands_with_a_working_cursor() {
    for width in [100, 54] {
        let mut nav = card(width);
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "rendered from".into();
        nav.app.refresh_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        let title = raw_row(&nav.app, "#+title:");
        for _ in 0..6 {
            if nav.app.cursor == title {
                break;
            }
            nav.app.move_search_match(1, false);
        }
        assert_eq!(nav.app.cursor, title, "the raw title match is selected");
        assert!(nav.app.search_input_command(
            Some(crate::tui::keymap::Command::MenuAccept),
            None,
            None
        ));
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert_eq!(point_copy(&nav.app), Copy::Raw);
        let (column, row) = painted(&mut nav, width);
        assert_eq!(row, title, "width {width}");
        key(&mut nav, width, CursorCommand::ForwardCell);
        assert_eq!(painted(&mut nav, width), (column + 1, row));
        key(&mut nav, width, CursorCommand::NextRow);
        assert!(painted(&mut nav, width).1 > row);
    }
}

/// `C-e` and Right reach the end of a rendered row with `d` on.
#[test]
fn row_end_and_right_reach_the_end_of_rendered_rows() {
    for width in [100, 54] {
        let mut nav = card(width);
        // The title row wraps at phone width, where its end is a row break.
        let needles: &[&str] = if width == 100 {
            &["Title:", "Depends on:"]
        } else {
            &["Depends on:"]
        };
        for &needle in needles {
            let row = row_with(&nav.app, 0, needle);
            let shown = nav.app.view.plain_row(row).to_owned();
            install(&mut nav, width, row, 3);
            key(&mut nav, width, CursorCommand::RowEnd);
            assert_eq!(
                painted(&mut nav, width),
                (shown.chars().count(), row),
                "C-e on {needle:?} at {width}"
            );
            assert_eq!(point_copy(&nav.app), Copy::Rendered);
            install(&mut nav, width, row, 3);
            let mut columns = vec![painted(&mut nav, width).0];
            loop {
                key(&mut nav, width, CursorCommand::ForwardCell);
                let (column, at) = painted(&mut nav, width);
                if at != row {
                    break;
                }
                columns.push(column);
            }
            let end = shown.chars().count();
            assert_eq!(
                columns,
                (3..=end).collect::<Vec<_>>(),
                "Right on {needle:?} at {width}"
            );
        }
    }
}

/// Point on the raw `:GROUPS:` card ID, then `d` off.
fn raw_point_with_the_toggle_off(text: &str, width: usize) -> (Navigation, usize) {
    let mut nav = card_from(text, width);
    let groups = raw_row(&nav.app, ":GROUPS:");
    let id = nav.app.view.plain_row(groups).find("C1154").unwrap();
    install(&mut nav, width, groups, id + 2);
    let byte = nav.app.source_point().unwrap().byte();
    toggle_drawers(&mut nav);
    assert!(!nav.app.show_drawers);
    (nav, byte)
}

#[test]
fn the_toggle_off_moves_a_raw_point_to_the_same_place_in_the_rendered_row() {
    for width in [100, 54] {
        let (mut nav, byte) = raw_point_with_the_toggle_off(CARD, width);
        let (column, row) = painted(&mut nav, width);
        assert!(nav.app.view.plain_row(row).starts_with("Groups:"));
        assert_eq!(nav.app.cursor, row);
        assert_eq!(point_copy(&nav.app), Copy::Rendered);
        let document = nav.app.buffer.prepared_document();
        let point = nav.app.source_point().unwrap().byte();
        assert_eq!(document.body_byte(point), byte);
        // The same glyph: two into the card ID.
        let id = nav.app.view.plain_row(row).find("C1154").unwrap();
        assert_eq!(column, id + 2, "width {width}");
    }
}

#[test]
fn the_toggle_off_and_straight_back_on_restores_the_raw_point() {
    for width in [100, 54] {
        let (mut nav, byte) = raw_point_with_the_toggle_off(CARD, width);
        let marks = nav.app.buffer.marks().len();
        // The loop presents a frame between the two keys.
        painted_row(&mut nav, width);
        toggle_drawers(&mut nav);
        let groups = raw_row(&nav.app, ":GROUPS:");
        assert_eq!(painted_row(&mut nav, width), groups, "width {width}");
        assert_eq!(nav.app.cursor, groups);
        assert_eq!(nav.app.source_point().unwrap().byte(), byte);
        assert_eq!(nav.app.buffer.marks().len(), marks);
    }
}

#[test]
fn motion_while_the_toggle_is_off_keeps_the_rendered_copy() {
    for width in [100, 54] {
        let (mut nav, _) = raw_point_with_the_toggle_off(CARD, width);
        painted_row(&mut nav, width);
        key(&mut nav, width, CursorCommand::BackwardCell);
        toggle_drawers(&mut nav);
        let row = painted_row(&mut nav, width);
        assert!(row < nav.app.view.meta_rows, "width {width}");
        assert_eq!(point_copy(&nav.app), Copy::Rendered);
    }
}

/// Toggling `d` with point at the end of a rendered row leaves it there,
/// and every key still moves it.
#[test]
fn toggles_never_leave_point_stuck() {
    for width in [100, 54] {
        let mut nav = card(width);
        toggle_drawers(&mut nav);
        assert!(!nav.app.show_drawers);
        let depends = row_with(&nav.app, 0, "Depends on:");
        install(&mut nav, width, depends, 3);
        key(&mut nav, width, CursorCommand::RowEnd);
        let end = painted(&mut nav, width);
        toggle_drawers(&mut nav);
        assert!(nav.app.show_drawers);
        assert_eq!(painted(&mut nav, width), end, "width {width}");
        for command in [
            CursorCommand::BackwardCell,
            CursorCommand::ForwardCell,
            CursorCommand::RowStart,
            CursorCommand::NextRow,
            CursorCommand::PreviousRow,
        ] {
            let before = painted(&mut nav, width);
            key(&mut nav, width, command);
            assert_ne!(painted(&mut nav, width), before, "{command:?} at {width}");
        }
        // Down from far along the title row reaches the shorter row below.
        if width == 100 {
            install(&mut nav, width, 0, 40);
            key(&mut nav, width, CursorCommand::NextRow);
            let (column, row) = painted(&mut nav, width);
            assert_eq!(row, 1);
            assert_eq!(column, nav.app.view.plain_row(1).chars().count());
        }
    }
}

/// A line jump to the `#+title:` line lands on the raw line with `d` on
/// and on the rendered row with `d` off.
#[test]
fn a_line_jump_to_the_title_line_picks_the_visible_copy() {
    use crate::navigation_target::{InitialTarget, JumpTarget};
    let line = CARD
        .lines()
        .position(|line| line.starts_with("#+title"))
        .unwrap()
        + 1;
    for width in [100, 54] {
        for drawers in [true, false] {
            let mut nav = card(width);
            if !drawers {
                toggle_drawers(&mut nav);
            }
            nav.app
                .apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(line)))
                .unwrap();
            // The landing row (and its pulse) is the painted one.
            let landed = nav.app.cursor;
            let row = painted_row(&mut nav, width);
            assert_eq!((landed, nav.app.cursor), (row, row));
            assert_eq!(nav.app.show_drawers, drawers, "the jump keeps d");
            let shown = nav.app.view.plain_row(row);
            if drawers {
                assert!(
                    shown.trim_start().starts_with("#+title:"),
                    "{width}: {shown:?}"
                );
                assert_eq!(point_copy(&nav.app), Copy::Raw);
            } else {
                assert!(shown.starts_with("Title:"), "{width}: {shown:?}");
                assert_eq!(point_copy(&nav.app), Copy::Rendered);
            }
        }
    }
}

/// Editor handoff from a rendered label letter or value opens the file's
/// line and column of the byte it copies.
#[test]
fn editor_handoff_from_a_rendered_row_names_the_file_position() {
    for drawers in [true, false] {
        let mut nav = card(100);
        if !drawers {
            toggle_drawers(&mut nav);
        }
        let rendered = row_with(&nav.app, 0, "Groups:");
        let line = CARD
            .lines()
            .position(|line| line.starts_with(":GROUPS:"))
            .unwrap()
            + 1;
        let id = nav.app.view.plain_row(rendered).find("C1154").unwrap();
        // `r` stands for the key's `R`, column 3 of the line; the ID starts
        // at column 12.
        for (column, expected) in [(1, 3), (id, 12)] {
            install(&mut nav, 100, rendered, column);
            assert_eq!(point_copy(&nav.app), Copy::Rendered);
            let origin = nav.app.editor_origin().expect("the copy has an origin");
            assert_eq!(origin.line_column(), (line, expected), "column {column}");
        }
    }
}

/// With point on a rendered row the header and `TAB` answer for the front
/// matter, with `d` on and off.
#[test]
fn rendered_rows_belong_to_the_front_matter() {
    for drawers in [true, false] {
        let mut nav = card(100);
        if !drawers {
            toggle_drawers(&mut nav);
        }
        for needle in ["Title:", "Groups:"] {
            let row = row_with(&nav.app, 0, needle);
            install(&mut nav, 100, row, 2);
            assert!(nav.app.contents_outline_index().is_none(), "{needle}");
            assert!(
                matches!(
                    nav.app.cycle_at_point(),
                    crate::tui::CycleAt::Message("Before first heading")
                ),
                "{needle} with d {drawers}"
            );
            let (header, _) = nav.app.breadcrumb(100);
            assert!(!header.contains("meta"), "{needle}: {header:?}");
        }
    }
}

/// Reload `nav`'s window into `edited`, as a file change does.
fn reload(nav: &mut Navigation, edited: &str, width: usize) -> App {
    use crate::tui::document_view::reload::{Map, State};
    let permit = crate::worker::WorkerPermit::for_test();
    let state = State::capture(&mut nav.app, false);
    let target = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        edited,
        Path::new(PATH),
    );
    let mut reloaded = App::from_document(&target, Path::new(PATH), width, 30);
    let map = Map::new(&state, &target, &[], &permit).unwrap();
    state
        .restore_with_map(&mut reloaded, &map, &permit, true)
        .unwrap();
    reloaded
}

#[test]
fn marks_and_reload_keep_the_copy() {
    for width in [100, 54] {
        let mut nav = card(width);
        let groups = raw_row(&nav.app, ":GROUPS:");
        let rendered = row_with(&nav.app, 0, "Groups:");
        let raw_id = nav.app.view.plain_row(groups).find("C1154").unwrap();
        install(&mut nav, width, groups, raw_id);
        let raw_mark = nav.app.current_mark().unwrap();
        let id = nav.app.view.plain_row(rendered).find("C1154").unwrap();
        install(&mut nav, width, rendered, id);
        let rendered_mark = nav.app.current_mark().unwrap();
        assert!(!raw_mark.same_location(&rendered_mark));
        assert_eq!(nav.app.row_for_mark(&raw_mark), Some(groups));
        assert_eq!(nav.app.row_for_mark(&rendered_mark), Some(rendered));
        assert!(rendered_mark.heading_offset.is_none(), "front matter");
        nav.app.retain_exact_mark(&raw_mark);
        assert_eq!(nav.app.cursor, groups);
        assert_eq!(painted_row(&mut nav, width), groups);
        nav.app.retain_exact_mark(&rendered_mark);
        assert_eq!(nav.app.cursor, rendered);

        // Reload into an edited file keeps point and saved marks on their
        // copies.
        let edited = CARD.replace("Body mentions", "Body now mentions");
        for (row, column, mark, copy) in [
            (groups, raw_id, raw_mark.clone(), Copy::Raw),
            (rendered, id, rendered_mark.clone(), Copy::Rendered),
        ] {
            install(&mut nav, width, row, column);
            nav.app.buffer.marks().push(mark);
            let reloaded = reload(&mut nav, &edited, width);
            assert!(reloaded.show_drawers);
            assert_eq!(reloaded.cursor, row, "width {width} {copy:?}");
            assert_eq!(point_copy(&reloaded), copy);
            let saved = reloaded.buffer.marks().pop().unwrap();
            assert_eq!(reloaded.row_for_mark(&saved), Some(row));
            nav.app.buffer.marks().pop();
        }
    }
}

/// Placing point on a found mark row leaves what the row placement then
/// exact mark retention leave, for exact marks on either copy and for a line
/// mark, while the exact ones skip mapping their position again.
#[test]
fn point_on_a_found_mark_matches_row_then_exact_retention() {
    for width in [100, 54] {
        let mut nav = card(width);
        let groups = raw_row(&nav.app, ":GROUPS:");
        let rendered = row_with(&nav.app, 0, "Groups:");
        let raw_id = nav.app.view.plain_row(groups).find("C1154").unwrap();
        install(&mut nav, width, groups, raw_id);
        let raw_mark = nav.app.current_mark().unwrap();
        let id = nav.app.view.plain_row(rendered).find("C1154").unwrap();
        install(&mut nav, width, rendered, id);
        let rendered_mark = nav.app.current_mark().unwrap();
        let mut line_mark = raw_mark.clone();
        line_mark.exact = None;
        let state = |app: &App| (app.cursor, app.point.clone(), app.visual_point.is_none());
        for (mark, exact) in [(raw_mark, true), (rendered_mark, true), (line_mark, false)] {
            let found = nav.app.mark_row(&mark).unwrap();
            assert_eq!(found.exact, exact);
            nav.app.set_point_row(0);
            nav.app.set_point_row(found.row);
            nav.app.retain_exact_mark(&mark);
            let expected = state(&nav.app);
            nav.app.set_point_row(0);
            nav.app.place_point_on_mark(&mark, found);
            assert_eq!(state(&nav.app), expected, "width {width} exact {exact}");
            assert_eq!(nav.app.cursor, found.row);
        }
    }
}

/// A point on a rendered row stays on that row at its value offset, clamped
/// when the value shrinks.
#[test]
fn reload_keeps_a_rendered_point_on_its_row_clamped() {
    for width in [100, 54] {
        let mut nav = card(width);
        toggle_drawers(&mut nav);
        let title = row_with(&nav.app, 0, "Title:");
        let shown = nav.app.view.plain_row(title).to_owned();
        let at = shown.find("card").unwrap() + 2;
        install(&mut nav, width, title, at);
        let edited = CARD.replace("Fixture card rendered from the title line", "Fix");
        let reloaded = reload(&mut nav, &edited, width);
        assert_eq!(reloaded.cursor, 0, "width {width}");
        assert_eq!(point_copy(&reloaded), Copy::Rendered);
        let mut nav = Navigation::new(reloaded, None, false, Path::new(PATH).to_owned());
        let (column, row) = painted(&mut nav, width);
        assert_eq!(row, 0);
        assert_eq!(column, nav.app.view.plain_row(0).chars().count());
    }
}

/// `d` off from the end of a raw line lands at the end of its rendered row.
#[test]
fn the_toggle_off_from_a_raw_line_end_lands_at_the_rendered_row_end() {
    for width in [100, 54] {
        for (raw, rendered) in [(":DEPENDS_ON:", "Depends on:"), ("#+title:", "Title:")] {
            if width == 54 && rendered == "Title:" {
                // The title row wraps at phone width; its end is not on row 0.
                continue;
            }
            let mut nav = card(width);
            let row = raw_row(&nav.app, raw);
            install(&mut nav, width, row, 4);
            key(&mut nav, width, CursorCommand::RowEnd);
            toggle_drawers(&mut nav);
            let (column, at) = painted(&mut nav, width);
            let shown = row_with(&nav.app, 0, rendered);
            assert_eq!(
                (column, at),
                (nav.app.view.plain_row(shown).chars().count(), shown),
                "{raw} at {width}"
            );
            assert_eq!(point_copy(&nav.app), Copy::Rendered);
        }
    }
}

/// A reload that removes the row under point keeps `d` as it was and point
/// on a rendered row: the nearest remaining one, else the first row.
#[test]
fn reload_that_removes_the_row_under_point_keeps_d_and_a_rendered_row() {
    for width in [100, 54] {
        for (needle, removed, lands) in [
            ("Depends on:", ":DEPENDS_ON: C1155 C1154\n", "Groups:"),
            (
                "Title:",
                "#+title: Fixture card rendered from the title line\n",
                "Groups:",
            ),
        ] {
            let mut nav = card(width);
            toggle_drawers(&mut nav);
            assert!(!nav.app.show_drawers);
            let row = row_with(&nav.app, 0, needle);
            install(&mut nav, width, row, 2);
            key(&mut nav, width, CursorCommand::RowEnd);
            let reloaded = reload(&mut nav, &CARD.replace(removed, ""), width);
            assert!(!reloaded.show_drawers, "{needle} at {width}");
            assert_eq!(point_copy(&reloaded), Copy::Rendered, "{needle}");
            let row = reloaded.cursor;
            assert!(
                reloaded.view.plain_row(row).starts_with(lands),
                "{needle} at {width}: {:?}",
                reloaded.view.plain_row(row)
            );
        }
        // No generated rows left: the buffer's first row, d still off.
        let mut nav = card(width);
        toggle_drawers(&mut nav);
        let row = row_with(&nav.app, 0, "Groups:");
        install(&mut nav, width, row, 2);
        let bare = CARD
            .replace(":CARD_ID:  C9001\n", "")
            .replace("#+title: Fixture card rendered from the title line\n", "");
        let reloaded = reload(&mut nav, &bare, width);
        assert!(!reloaded.show_drawers, "bare at {width}");
        assert_eq!(reloaded.cursor, 0);
        assert!(reloaded.source_point().is_some(), "the cursor shows");
    }
}

/// On a titled file too large to restage at once, `d` shows a bounded
/// viewport preview first. A point on a rendered row keeps its position
/// through the preview and the stage that replaces it, and the cursor shows.
#[test]
fn a_staged_toggle_on_a_large_file_keeps_a_rendered_point_by_position() {
    let text = format!(
        "{CARD}{}",
        "A body paragraph line of plain words.\n".repeat(2400)
    );
    assert!(text.len() > 64 * 1024);
    for width in [100, 54] {
        let mut nav = card_from(&text, width);
        for drawers in [false, true] {
            let row = row_with(&nav.app, 0, "Groups:");
            let id = nav.app.view.plain_row(row).find("C1154").unwrap();
            install(&mut nav, width, row, id);
            let byte = nav.app.source_point().unwrap().byte();
            let painted_before = painted(&mut nav, width);
            let document = nav.app.buffer.prepared_document().clone();
            let screen = crate::tui::ScreenSize {
                width: nav.app.width,
                height: nav.app.height,
            };
            crate::tui::visibility_dispatch::run_visibility_command(
                &mut nav,
                &document,
                None,
                crate::tui::keymap::Command::ToggleDrawers,
                screen,
                None,
            );
            assert!(nav.app.viewport_preview.is_some(), "a preview stands in");
            let stage = nav.stage_rx.take().expect("the toggle is staged");
            nav.app.adopt_stage(stage.recv().unwrap());
            assert!(nav.app.viewport_preview.is_none());
            assert_eq!(nav.app.show_drawers, drawers);
            assert_eq!(
                nav.app.source_point().map(|point| point.byte()),
                Some(byte),
                "width {width}, d {drawers}"
            );
            assert_eq!(nav.app.cursor, row_with(&nav.app, 0, "Groups:"));
            assert_eq!(painted(&mut nav, width), painted_before, "the cursor shows");
        }
    }
}

/// A point inside a rendered row stays on its position, not just its row,
/// when a search is cancelled and when the window's width changes.
#[test]
fn search_cancellation_and_resize_keep_a_rendered_point_by_position() {
    for (width, other) in [(100, 54), (54, 100)] {
        let mut nav = card(width);
        let row = row_with(&nav.app, 0, "Groups:");
        let id = nav.app.view.plain_row(row).find("C1154").unwrap();
        install(&mut nav, width, row, id + 2);
        let byte = nav.app.source_point().unwrap().byte();

        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "Body".into();
        nav.app.refresh_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert_ne!(nav.app.cursor, row, "the search moved point");
        nav.app.cancel_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert_eq!(
            nav.app.source_point().unwrap().byte(),
            byte,
            "cancel at {width}"
        );
        assert_eq!(nav.app.cursor, row);

        for size in [other, width] {
            let mut stage = None;
            crate::tui::preparation::fit_document(
                &mut nav.app,
                &mut stage,
                crate::tui::ScreenSize {
                    width: size,
                    height: 30,
                },
            );
            if let Some(stage) = stage {
                nav.app.adopt_stage(stage.recv().unwrap());
            }
            assert_eq!(nav.app.width, size);
            assert_eq!(
                nav.app.source_point().unwrap().byte(),
                byte,
                "resize {width} to {size}"
            );
            assert_eq!(nav.app.cursor, row_with(&nav.app, 0, "Groups:"));
            painted(&mut nav, size);
        }
    }
}
