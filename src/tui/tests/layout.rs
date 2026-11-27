//! Presented bounds, shifted painting, inactive faces and preview allocation.

use crate::glyph_width::visible_width;
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, Canvas, ViewportPreview, canvas};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::{path::Path, time::Instant};

#[test]
fn inactive_companion_uses_content_column_for_acceptance() {
    use crate::tui::window::{self, InputRegion};
    let mut app = App::new("* A\nbody\n* B\nbody\n", Path::new("offset.org"), 100, 30);
    app.enter_tree();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut canvas = Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    let body = InputRegion {
        origin: (20, 3),
        visible: canvas::Rect {
            x: 20,
            y: 3,
            width: 10,
            height: 3,
        },
    };
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 20,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    let binding = window::inactive_companion_mouse_in(&app, click, Some(body)).unwrap();
    assert_eq!(binding.command, ViewCommand::AcceptTree);
    let outside =
        window::inactive_companion_mouse_in(&app, MouseEvent { row: 6, ..click }, Some(body))
            .unwrap();
    assert_eq!(outside.command, ViewCommand::ToggleTree);
}

#[test]
fn an_unselected_window_draws_an_inactive_modeline_and_current_line() {
    use crate::faces;
    use crate::tui::current_line::{CurrentLine, cell_background};
    use crate::tui::window::Placement;
    let raw = format!("* Root\n{}", "body\n".repeat(20));
    let mut app = App::new(&raw, Path::new("inactive.org"), 50, 12);
    app.current_line_frame();
    app.set_point_row(3);
    let mut canvas = Canvas::new(101, 12);
    for (active, x) in [(true, 0), (false, 51)] {
        let mut layout = app.frame_layout().placed(Placement {
            x,
            frame_width: 101,
        });
        layout.active = active;
        app.draw_in(&mut canvas, layout).unwrap();
        let modeline = layout.rects.modeline;
        assert_eq!(modeline.x, x);
        let band = cell_background(&canvas, modeline.y, modeline.x + modeline.width - 1);
        assert_eq!(
            band == faces::MODELINE_INACTIVE.bg,
            !active,
            "active {active}"
        );
        let line = cell_background(
            &canvas,
            layout.rects.body.y + 3 - app.top,
            layout.rects.body.x,
        );
        let expected = if active {
            faces::SELECTED_LINE.bg
        } else {
            faces::SELECTED_LINE_INACTIVE.bg
        };
        assert_eq!(line, expected, "active {active}");
        assert_ne!(
            cell_background(
                &canvas,
                layout.rects.body.y + 3 - app.top,
                layout.rects.body.x + 1
            ),
            expected,
            "the inactive marker stays in the first cell"
        );
    }
}

#[test]
fn the_dim_background_mixes_into_blocks_and_leaves_other_backgrounds() {
    use crate::faces;
    use crate::tui::current_line::{CurrentLine, cell_background};
    use crate::tui::window::Placement;
    let raw = "* Root\nSee [[https://example.com][a link]] here.\n\
                   #+begin_src sh\necho one\n#+end_src\n\nbody\n";
    crate::tui::theme::activate_auto_dim("#0c0c0c");
    let mut app = App::new(raw, Path::new("dim.org"), 50, 12);
    app.current_line_frame();
    app.set_point_row(0);
    let mut canvas = Canvas::new(101, 12);
    let mut layout = app.frame_layout().placed(Placement {
        x: 51,
        frame_width: 101,
    });
    layout.active = false;
    let rows = |app: &mut App| -> Vec<String> {
        let mut plain = Canvas::new(101, 12);
        app.draw_in(&mut plain, layout).unwrap();
        (0..12).map(|y| plain.row_text(y)).collect()
    };
    let text = rows(&mut app);
    let body = layout.rects.body;
    let find = |needle: &str| {
        (body.y..body.y + body.height)
            .find_map(|y| {
                text[y]
                    .find(needle)
                    .map(|byte| (y, body.x + visible_width(&text[y][body.x..byte])))
            })
            .unwrap_or_else(|| panic!("{needle} in {text:#?}"))
    };
    let (link_y, link_x) = find("a link");
    let (block_y, block_x) = find("echo one");
    app.hovered_link = Some((
        app.top + link_y - body.y,
        link_x - body.x,
        link_x - body.x + 6,
    ));
    app.draw_in(&mut canvas, layout).unwrap();
    let dim = faces::AUTO_DIM.bg.unwrap();
    let block = faces::ORG_BLOCK.bg.unwrap();
    let halfway: [u8; 3] =
        std::array::from_fn(|i| ((u16::from(block[i]) + u16::from(dim[i])) / 2) as u8);
    assert_eq!(cell_background(&canvas, block_y, block_x), Some(halfway));
    assert_eq!(
        cell_background(&canvas, link_y, link_x),
        faces::LINK_HOVER.bg,
        "the hovered link keeps its background"
    );
    let blank_y = body.y + body.height - 1;
    for x in body.x..body.x + body.width {
        assert_eq!(cell_background(&canvas, blank_y, x), Some(dim), "{x}");
    }
    // The text keeps its foreground.
    let mut active = Canvas::new(101, 12);
    layout.active = true;
    app.draw_in(&mut active, layout).unwrap();
    let foreground = |canvas: &Canvas| canvas.palette.rgb_of(canvas.row(link_y)[link_x].fg);
    assert!(foreground(&active).is_some());
    assert_eq!(foreground(&active), foreground(&canvas));
    assert_ne!(cell_background(&active, blank_y, body.x), Some(dim));
    assert_eq!(cell_background(&active, block_y, block_x), Some(block));
}

#[test]
fn by_default_an_inactive_window_keeps_its_body_background() {
    use crate::faces;
    use crate::tui::current_line::{CurrentLine, cell_background};
    use crate::tui::window::Placement;
    let raw = "* Root\nSee [[https://example.com][a link]] here.\n\
                   #+begin_src sh\necho one\n#+end_src\n\nbody\n";
    faces::activate(&[]);
    assert_eq!(faces::AUTO_DIM.bg, None);
    let mut app = App::new(raw, Path::new("nodim.org"), 50, 12);
    app.current_line_frame();
    app.set_point_row(0);
    let mut drawn = |active: bool, x: usize| {
        let mut canvas = Canvas::new(101, 12);
        let mut layout = app.frame_layout().placed(Placement {
            x,
            frame_width: 101,
        });
        layout.active = active;
        app.draw_in(&mut canvas, layout).unwrap();
        (canvas, layout.rects)
    };
    let (active, active_rects) = drawn(true, 0);
    let (inactive, rects) = drawn(false, 51);
    let (active_body, body) = (active_rects.body, rects.body);
    for dy in 0..body.height {
        if dy == 0 {
            // The current line takes its own inactive face.
            continue;
        }
        for dx in 0..body.width {
            assert_eq!(
                cell_background(&inactive, body.y + dy, body.x + dx),
                cell_background(&active, active_body.y + dy, active_body.x + dx),
                "{dx},{dy}"
            );
        }
    }
    // Only the modeline differs.
    assert_ne!(
        cell_background(
            &active,
            active_rects.modeline.y,
            active_rects.modeline.x + 1
        ),
        cell_background(&inactive, rects.modeline.y, rects.modeline.x + 1)
    );
}

#[test]
fn header_preview_and_tree_handlers_consume_supplied_allocations() {
    use crate::tui::window::{FrameLayout, MouseTarget, PanelRequest};
    let raw = format!("* Root\n** Child\n{}", "body\n".repeat(40));
    let mut app = App::new(&raw, Path::new("bounds.org"), 54, 12);
    app.top = 3;
    app.set_point_row(5);
    let layout = app.frame_layout();
    let target = MouseTarget::Window(layout.window);
    let mut canvas = Canvas::new(54, 12);
    app.draw_in(&mut canvas, layout).unwrap();
    let column = (0..54)
        .rev()
        .find(|column| app.header.hit(*column).is_some())
        .unwrap();
    app.width = 1;
    app.height = 1;
    let moved = MouseEvent {
        kind: MouseEventKind::Moved,
        column: column as u16,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.header_mouse_in(moved, layout.header_input(target)).0);
    assert!(
        app.header_mouse_in(MouseEvent { row: 1, ..moved }, layout.header_input(target))
            .1
    );
    app.viewport_preview = Some(ViewportPreview {
        lines: (0..40).map(|i| format!("row {i}")).collect(),
        source_lines: vec![Some(1); 40],
        code_blocks: Vec::new(),
        code_work: Default::default(),
        highlighted_code: Vec::new(),
        source_start: 0,
        first_line: 1,
        point: None,
        source_end: 0,
        render_width: 54,
        cursor: 0,
        top: 0,
        wheel_scrolled: false,
        point_first: false,
        header_end: None,
        meta_points: Vec::new(),
        projection: Default::default(),
    });
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 6,
        modifiers: KeyModifiers::NONE,
    };
    let epoch = app.cursor_visibility.motion_epochs().0;
    assert!(app.preview_mouse_in(click, layout.body_input(target)));
    assert!(app.cursor_visibility.motion_epochs().0 > epoch);
    // The supplied body maps the click, including a row the header covers.
    let (_, row) = layout
        .body_input(target)
        .unwrap()
        .content_offset(2, 6)
        .unwrap();
    assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, row);
    assert!(!app.preview_mouse_in(
        MouseEvent {
            row: layout.echo.y as u16,
            ..click
        },
        layout.body_input(target)
    ));
    app.viewport_preview = None;
    app.width = 54;
    app.height = 12;
    app.enter_tree();
    let tree_layout = FrameLayout::with_tree(
        crate::tui::ScreenSize {
            width: 54,
            height: 6,
        },
        PanelRequest {
            active: false,
            rows: 0,
        },
        1,
        true,
    )
    .focused(true);
    let tree_target = MouseTarget::Window(tree_layout.window);
    app.height = 30;
    assert!(!app.tree_mouse_in(
        MouseEvent { row: 8, ..click },
        tree_layout.body_input(tree_target)
    ));
    assert!(app.tree_mouse_in(
        MouseEvent { row: 1, ..click },
        tree_layout.body_input(tree_target)
    ));
}

#[test]
fn document_hits_use_presented_bounds_after_new_geometry_is_requested() {
    use crate::tui::window::{FrameLayout, MouseTarget, PanelRequest};
    let source = "* Heading\n[[https://example.com][link]]\nbody\n".repeat(20);
    let mut app = App::new(&source, Path::new("presented.org"), 54, 6);
    let layout = FrameLayout::single(
        crate::tui::ScreenSize {
            width: 54,
            height: 6,
        },
        PanelRequest {
            active: false,
            rows: 0,
        },
        1,
    );
    let target = MouseTarget::Window(layout.window);
    let mut canvas = Canvas::new(54, 6);
    app.draw_in(&mut canvas, layout).unwrap();
    app.height = 30;
    app.width = 100;
    let click = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let before = app.cursor;
    for mouse in [click(2, 8), click(54, 2), click(2, layout.echo.y as u16)] {
        app.mouse_in(mouse, layout, target);
        assert_eq!(
            app.cursor, before,
            "unpresented rows/cells cannot move point"
        );
        assert!(app.link_at_in(mouse, layout.body_input(target)).is_none());
    }
    let first = layout.body_input(target).unwrap();
    app.mouse_in(click(20, first.visible.y as u16), layout, target);
    assert_eq!(
        app.cursor, app.top,
        "first body maps to original content origin"
    );
    let large = FrameLayout::single(
        crate::tui::ScreenSize {
            width: 100,
            height: 30,
        },
        PanelRequest {
            active: false,
            rows: 0,
        },
        1,
    );
    app.height = 6;
    app.width = 54;
    app.top = 0;
    app.set_point_row(0);
    app.mouse_in(click(20, 8), large, target);
    assert_eq!(
        app.cursor, 7,
        "old presented body survives a smaller request"
    );
}

#[test]
fn minimum_display_uses_stored_height_and_allocated_body_width() {
    use crate::tui::window::{FrameLayout, PanelRequest};
    for (stored, requested, width, allowed) in [
        (3, 30, 12, false),
        (4, 3, 12, true),
        (6, 30, 3, false),
        (5, 30, 4, true),
    ] {
        let mut app = App::new("* Boundary\nbody\n", Path::new("boundary.org"), 40, stored);
        let layout = FrameLayout::single(
            crate::tui::ScreenSize {
                width,
                height: requested,
            },
            PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        let mut canvas = Canvas::new(40, 32);
        app.draw_leaf(&mut canvas, layout, Instant::now()).unwrap();
        assert_eq!(
            canvas.row_text(0).starts_with("Ter"),
            !allowed,
            "stored={stored}, requested={requested}, width={width}"
        );
    }
}

#[test]
fn right_notice_fit_keeps_strict_gap_and_nonempty_zero_cell_text() {
    assert_eq!(
        crate::tui::echo_with_right(Some("界"), Some("R"), 4).unwrap(),
        "界"
    );
    assert_eq!(
        crate::tui::echo_with_right(Some("界"), Some("R"), 5).unwrap(),
        "界 R"
    );
    assert_eq!(
        pere_text::strip_ansi(&crate::tui::echo_with_right(Some("L"), Some("\x1b[0m"), 3).unwrap()),
        "L "
    );
    assert_eq!(
        crate::tui::echo_with_right(Some("left"), Some(""), 3).unwrap(),
        "l…"
    );
}

#[test]
fn document_draw_clips_chrome_body_and_search_at_shifted_origin() {
    use crate::tui::window::{FrameId, FrameLayout, PanelRequest, WindowId};
    let source = "* Parent\n** Child\nUnique body with 界 and a long tail.\n".repeat(20);
    let mut app = App::new(&source, Path::new("shifted.org"), 40, 10);
    for searching in [false, true] {
        if searching {
            app.start_search(1);
            app.search_mut().unwrap().query = "Unique".into();
            app.refresh_search();
            super::support::settle_document_search(&mut app);
        }
        let layout = FrameLayout::in_rect(
            FrameId(2),
            WindowId::at(3),
            canvas::Rect {
                x: 7,
                y: 3,
                width: 40,
                height: 10,
            },
            PanelRequest {
                active: searching,
                rows: if searching { app.search_rows() } else { 0 },
            },
            1,
        );
        let mut frame = Canvas::new(60, 18);
        for y in 0..18 {
            frame.text(y, 0, &"X".repeat(60), 60);
        }
        app.draw_in(&mut frame, layout).unwrap();
        for y in 0..18 {
            let text = frame.row_text(y);
            assert_eq!(&text[..7], "XXXXXXX");
            assert!(text.ends_with("XXXXXXXXXXXXX"));
            if !(3..13).contains(&y) {
                assert_eq!(text, "X".repeat(60));
            }
        }
        assert!(
            frame
                .row_text(layout.rects.modeline.y)
                .contains("shifted.org")
        );
        if searching {
            assert!(frame.row_text(layout.panel.prompt.y).contains("Isearch"));
        }
    }
}
