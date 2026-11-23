use super::*;
use crate::tui::canvas::{Canvas, Rect};
use crate::tui::label_width;

fn draw_header(app: &mut App, width: usize) -> Canvas {
    let row = app
        .view
        .plain_rows()
        .position(|row| row.contains("BODY"))
        .unwrap();
    app.set_point_row(row);
    app.top = row;
    let mut canvas = Canvas::new(width, 1);
    app.with_header(|header, app| {
        header.draw(
            app,
            &mut canvas,
            Rect {
                x: 0,
                y: 0,
                width,
                height: 1,
            },
            Instant::now(),
        )
    });
    canvas
}

#[test]
fn plain_generated_headings_need_no_face_preparation_allocation() {
    let node = crate::org_node::OrgNode::new(None, "Plain generated heading");
    let projection =
        crate::org_node::write_document("", [node], 128, crate::org_node::Spacing::Blank);
    let document = crate::document::OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        projection,
    )
    .unwrap();
    let app = App::from_document(&document, Path::new("*generated*"), 54, 30);
    let mut label = String::new();
    app.entry_segment(0, &mut label, &Default::default());
    let mut faces = Vec::new();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        app.entry_faces(0, &label, &mut faces, &Default::default());
    });
    assert!(faces.is_empty());
    assert_eq!(
        allocations, 0,
        "plain text literals need no renderer or canvas"
    );
}

#[test]
fn prepared_units_keep_their_face_in_a_section_header() {
    use crate::document::prepared_text::SourceFace;
    use crate::document::{OutlineDocument, prepared_text::Projection};
    let (themes, problems) = crate::tui::theme::parse_faces_file(
        r##"[themes.changed]
org-level-2 = { fg = "#112233" }
stats-summary = { fg = "#445566" }
org-block = { bg = "#778899" }
"##,
    );
    assert!(problems.is_empty(), "{problems:?}");
    let text = format!(
        "* Before\nintro\n** Record =1= · 8.30 ms\n{}",
        "BODY\n".repeat(40)
    );
    let start = text.find("ms").unwrap();
    let mut projection = Projection::generated(text.clone(), Vec::new());
    projection.appearance.push(SourceFace {
        start,
        end: start + 2,
        face: faces::STATS_SUMMARY,
        background: Some(faces::ORG_BLOCK),
    });
    let document =
        OutlineDocument::from_projection(&crate::document::mode::ORG_MODE, projection).unwrap();
    let base = text.find("**").unwrap();
    for width in [100, 54] {
        let mut app = App::from_document(
            &document.section(base..text.len()),
            Path::new("*stats*"),
            width,
            30,
        );
        app.source_byte_base = base;
        app.reflow(width, 30);
        let mut segment = String::new();
        app.entry_segment(0, &mut segment, &Default::default());
        let captured = faces::current();
        let mut expected = Vec::new();
        app.entry_faces_in(0, &segment, &mut expected, captured, &Default::default());
        assert!(!expected.is_empty());
        faces::activate(&[&themes.themes["changed"]]);
        let mut switched = Vec::new();
        app.entry_faces_in(0, &segment, &mut switched, captured, &Default::default());
        faces::activate(&[]);
        assert_eq!(switched, expected, "producer theme switch at width {width}");
        let canvas = draw_header(&mut app, width);
        let label = canvas.row_text(0);
        assert!(label.contains("Record 1 · 8.30 ms"), "{label}");
        let at = label_width(&label[..label.find("ms").unwrap()]);
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[at].fg),
            faces::STATS_SUMMARY.fg
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[at].bg),
            faces::ORG_BLOCK.bg
        );
        assert_ne!(canvas.row(0)[at].fg, canvas.row(0)[at - 2].fg);
    }
}

#[test]
fn visible_inline_markers_keep_faces_across_a_theme_switch() {
    let (theme, problems) = crate::tui::theme::parse_faces_file(
        r##"[themes.changed]
hide-emphasis-markers = false
org-verbatim = { fg = "#123456" }
org-emphasis-marker = { fg = "#6789ab" }
"##,
    );
    assert!(problems.is_empty(), "{problems:?}");
    for width in [100, 54] {
        faces::show_emphasis_markers();
        let text = format!("* Title _under_ =code= pre界\n{}", "BODY\n".repeat(40));
        let mut app = App::new(&text, Path::new("markers.org"), width, 30);
        for changed in [false, true] {
            if changed {
                faces::activate(&[&theme.themes["changed"]]);
            }
            let mut canvas = draw_header(&mut app, width);
            let label = canvas.row_text(0);
            assert!(label.contains("Title _under_ =code= pre界"), "{label}");
            let under = label_width(&label[..label.find("under").unwrap()]);
            assert_ne!(canvas.row(0)[under].attrs & pere_render::Face::UNDERLINE, 0);
            for (needle, face) in [
                ("code", faces::ORG_VERBATIM),
                ("_under", faces::ORG_EMPHASIS_MARKER),
                ("_ =", faces::ORG_EMPHASIS_MARKER),
                ("=code", faces::ORG_EMPHASIS_MARKER),
                ("= pre", faces::ORG_EMPHASIS_MARKER),
            ] {
                let at = label_width(&label[..label.find(needle).unwrap()]);
                assert_eq!(canvas.palette.rgb_of(canvas.row(0)[at].fg), face.fg);
            }
            let rect = Rect {
                x: 0,
                y: 0,
                width,
                height: 1,
            };
            let now = Instant::now();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.with_header(|header, app| header.draw(app, &mut canvas, rect, now));
                }
            });
            assert_eq!(allocations, 0, "warm marker-visible header");
        }
    }
    faces::activate(&[]);
}

#[test]
fn document_headers_keep_inline_code_emphasis_and_links() {
    for (path, heading, emphasis, code_face) in [
        (
            "faces.org",
            "* TODO =code= _emphasis_ [[file:a.org][linked]]",
            pere_render::Face::UNDERLINE,
            faces::ORG_VERBATIM,
        ),
        (
            "faces.md",
            "# `code` *emphasis* [linked](a.org)",
            pere_render::Face::ITALIC,
            faces::ORG_CODE,
        ),
    ] {
        for width in [100, 54] {
            let text = format!("{heading}\n{}", "BODY\n".repeat(40));
            let mut app = App::new(&text, Path::new(path), width, 30);
            let mut canvas = draw_header(&mut app, width);
            let label = canvas.row_text(0);
            for (needle, face) in [("code", code_face), ("linked", faces::LINK)] {
                let at = label_width(&label[..label.find(needle).unwrap()]);
                assert_eq!(
                    canvas.palette.rgb_of(canvas.row(0)[at].fg),
                    face.fg,
                    "{path}: {needle}"
                );
            }
            let at = label_width(&label[..label.find("emphasis").unwrap()]);
            let heading = app.view.headings[0].row;
            let mut body = Canvas::new(width, 1);
            body.text(0, 0, app.view.row(heading), width);
            let plain = app.view.plain_row(heading);
            let body_at = label_width(&plain[..plain.find("emphasis").unwrap()]);
            assert_eq!(
                canvas.row(0)[at].attrs & emphasis,
                body.row(0)[body_at].attrs & emphasis,
                "{path}: header preserves the prepared heading's emphasis"
            );
            let now = Instant::now();
            let rect = Rect {
                x: 0,
                y: 0,
                width,
                height: 1,
            };
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.with_header(|header, app| header.draw(app, &mut canvas, rect, now));
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

fn card_text(properties: &str) -> String {
    format!(
        "#+TITLE: Review\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C776\n:TODO_STATE: STARTED\n{properties}:END:\n* Section\n{}",
        "BODY\n".repeat(60)
    )
}

#[test]
fn card_link_rows_stay_out_of_the_sticky_header() {
    let text = card_text(":GROUPS: C779\n:DEPENDS_ON: C778 C777\n");
    for width in [100, 54] {
        let mut app = App::new(&text, Path::new("notes/C776/index.org"), width, 30);
        let rows = app.plain_rows();
        assert!(rows[1].starts_with("Groups: C779"), "{rows:?}");
        assert!(rows[2].starts_with("Depends on: C778, C777"), "{rows:?}");
        // Scroll so the title rows are above the viewport.
        let canvas = draw_header(&mut app, width);
        assert!(app.top > 2);
        let header = canvas.row_text(0);
        assert!(!header.contains("Groups:"), "{header}");
        assert!(!header.contains("Depends on:"), "{header}");
        assert!(!header.contains("C779"), "{header}");
    }
}

fn burst_frames_name_only_sections_containing_point(wheel: bool) {
    use crate::tui::keymap::{Command, Keymap, Resolution};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use std::time::Duration;

    let source = format!(
        "* Parent\n** Alpha\n{}** Beta\n{}",
        "Alpha body\n\n".repeat(60),
        "Beta body\n\n".repeat(60)
    );
    for width in [100, 54] {
        {
            let mut app = App::new(&source, Path::new("burst.org"), width, 20);
            let beta = app
                .view
                .plain_rows()
                .position(|row| row.contains("Beta"))
                .unwrap();
            app.cursor = beta - 4;
            app.top = beta - 14;
            let now = Instant::now();
            app.with_header(|header, app| header.refresh(app, now));
            app.header.note_pace(Some(now + Duration::from_secs(10)));
            let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
            keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
            let mut saw_beta = false;
            for _ in 0..24 {
                if wheel {
                    app.mouse(MouseEvent {
                        kind: MouseEventKind::ScrollDown,
                        column: 2,
                        row: 5,
                        modifiers: KeyModifiers::NONE,
                    });
                } else {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
                    let Resolution::Command(command) = keymap.feed(key) else {
                        panic!("Down must resolve through the keymap");
                    };
                    assert_eq!(command, Command::LineDown);
                    app.named_input_command(command);
                }
                let mut canvas = Canvas::new(width, 20);
                app.draw(&mut canvas).unwrap();
                let text = canvas.row_text(0);
                let forbidden = if app.cursor >= beta {
                    saw_beta = true;
                    "Alpha"
                } else {
                    "Beta"
                };
                assert!(
                    !text.contains(forbidden),
                    "point {}, top {}, header {text:?}",
                    app.cursor,
                    app.top
                );
            }
            assert!(saw_beta, "burst did not reach Beta");
        }
    }
}

#[test]
fn key_burst_frames_name_only_sections_containing_point() {
    burst_frames_name_only_sections_containing_point(false);
}

#[test]
fn wheel_burst_frames_name_only_sections_containing_point() {
    burst_frames_name_only_sections_containing_point(true);
}

#[test]
fn preview_header_resolves_outline_once_per_draw() {
    let text = format!("* Parent\n** Child\n*** Leaf\n{}", "BODY\n".repeat(40));
    let mut app = App::new(&text, Path::new("preview.org"), 100, 8);
    let row = app
        .view
        .plain_rows()
        .position(|row| row.contains("BODY"))
        .unwrap();
    app.set_point_row(row);
    app.top = row;
    app.viewport_preview = app.prepare_viewport_preview(!app.show_drawers, &app.folded, None);
    assert!(app.viewport_preview.is_some());
    let mut canvas = Canvas::new(100, 1);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 1,
    };
    let now = Instant::now();
    app.with_header(|header, outline| header.draw(outline, &mut canvas, rect, now));
    crate::document::OUTLINE_CALLS.with(|calls| calls.set(0));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        app.with_header(|header, outline| header.draw(outline, &mut canvas, rect, now));
    });
    assert_eq!(crate::document::OUTLINE_CALLS.with(|calls| calls.get()), 1);
    assert_eq!(allocations, 0);
    let label = canvas.row_text(0);
    assert!(
        label.contains("Parent") && label.contains("Child") && label.contains("Leaf"),
        "{label}"
    );
}

#[test]
fn warm_document_header_does_not_resolve_outline() {
    let text = format!("* Parent\n** Child\n*** Leaf\n{}", "BODY\n".repeat(40));
    let mut app = App::new(&text, Path::new("header.org"), 100, 8);
    let mut canvas = draw_header(&mut app, 100);
    let rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 1,
    };
    let now = Instant::now();
    crate::document::OUTLINE_CALLS.with(|calls| calls.set(0));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        app.with_header(|header, outline| header.draw(outline, &mut canvas, rect, now));
    });
    assert_eq!(crate::document::OUTLINE_CALLS.with(|calls| calls.get()), 0);
    assert_eq!(allocations, 0);
}
