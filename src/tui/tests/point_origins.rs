//! Exact Unicode bytes, includes and physical-origin gaps.

use crate::document::OrgCapabilities as _;
use crate::document::literals::Literals;
use crate::glyph_width::visible_width;
use crate::position::Affinity;
use crate::position::{Origin, Snapshot};
use crate::tui::{App, SearchMode};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn c307_included_occurrences_keep_member_snapshot_and_do_not_leak_to_another_wrap() {
    use crate::document::{
        origins::{Mapping, Origins, Run},
        prepared_text::Projection,
    };
    let text = "* Host\nmember-selected λ界 body\nmember-selected λ界 body\n";
    let raw = "ignored\nmember-selected λ界 body\n";
    let member = std::sync::Arc::new(Snapshot {
        path: std::path::PathBuf::from("member.org"),
        resource: crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None),
    });
    let first = text.find("member-selected").unwrap();
    let second = text.rfind("member-selected").unwrap();
    let length = "member-selected λ界 body\n".len();
    let origins = Origins::new(
        text,
        vec![
            Run {
                prepared: first..first + length,
                source: member.clone(),
                mapping: Mapping::Copied { start: 8 },
            },
            Run {
                prepared: second..second + length,
                source: member.clone(),
                mapping: Mapping::Copied { start: 8 },
            },
        ],
    )
    .unwrap();
    assert!(
        origins
            .locate(&Origin {
                source: member.clone(),
                offset: 8
            })
            .is_none()
    );
    let document = crate::document::OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed(text),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(origins),
        },
    )
    .unwrap();
    for width in [100, 54] {
        let mut app = App::from_document(&document, Path::new("host.org"), width, 30);
        app.start_search(1);
        app.search_mut().unwrap().query = "member-selected".to_owned();
        app.select_search_match(false);
        super::support::settle_document_search(&mut app);
        let origin = app.editor_origin().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &origin.source.resource,
            &member.resource
        ));
        assert_eq!(origin.line_column(), (2, 16));
        let point = app.exact_point().unwrap();
        assert_eq!(point.byte(), first + "member-selected".len());
        assert_ne!(point, &document.position(second, Affinity::Before).unwrap());
    }
    let mut app = App::new(
        "* H\naaaaa bbbbb ccccc selected ddddd eeeee fffff ggggg hhhhh iiiii jjjjj\n",
        Path::new("wrap.org"),
        24,
        30,
    );
    app.start_search(1);
    app.search_mut().unwrap().query = "selected".to_owned();
    app.select_search_match(false);
    super::support::settle_document_search(&mut app);
    let saved = app.editor_origin().unwrap().offset;
    app.set_point_row(app.cursor + 1);
    assert_ne!(app.source_point().unwrap().byte(), saved);
    assert_ne!(app.editor_origin().unwrap().offset, saved);
}

#[test]
fn c307_persistent_point_survives_search_cancel_fold_return_and_reflow() {
    for width in [100, 54] {
        let text = "* Heading\nfirst λ界 selected text\nother result elsewhere\n";
        let mut app = App::new(text, Path::new("point.org"), width, 30);
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".to_owned();
        app.select_search_match(false);
        super::support::settle_document_search(&mut app);
        app.take_search();
        let original = app.current_mark().unwrap();
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 18));
        app.start_search(1);
        app.search_mut().unwrap().query = "other".to_owned();
        app.select_search_match(false);
        super::support::settle_document_search(&mut app);
        assert_eq!(app.editor_origin().unwrap().line_column(), (3, 6));
        app.cancel_search();
        assert_eq!(app.current_mark().unwrap().exact, original.exact);
        let saved = crate::tui::FoldReturn {
            exact: app.source_point().cloned(),
            heading_line: 1,
            point_line: original.source_line,
            visual_row: original.visual_row,
            screen_offset: original.screen_offset,
        };
        app.set_fold(Some(true));
        app.set_fold(Some(false));
        crate::tui::restore_fold_point(&mut app, &saved);
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 18));
        app.reflow(if width == 100 { 54 } else { 100 }, 30);
        assert_eq!(app.current_mark().unwrap().exact, original.exact);
        use crate::tui::motion::CursorWindow;
        let before = app.source_point().unwrap().byte();
        app.move_character(true);
        assert_eq!(app.source_point().unwrap().byte(), before + 1);
        app.move_character(false);
        let returned = app.source_point().unwrap();
        assert_eq!(
            returned.byte(),
            original.exact.as_ref().unwrap().prepared().unwrap().byte()
        );
        assert_eq!(returned.affinity(), Affinity::Before);
    }
}

#[test]
fn c307_character_motion_and_projection_use_validated_unicode_point() {
    use crate::tui::{motion::CursorWindow, window::WindowPaint};
    let mut app = App::new("* H\nλ界 body\n", Path::new("unicode.org"), 54, 30);
    app.point = app
        .buffer
        .prepared_document()
        .position("* H\n".len(), Affinity::Before);
    app.set_point_row(
        app.view
            .row_for_position(
                app.buffer.prepared_document(),
                0,
                app.source_point().unwrap(),
            )
            .unwrap(),
    );
    let byte = app.source_point().unwrap().byte();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            app.move_character(true);
            app.move_character(false);
        }
    });
    assert_eq!(allocations, 0);
    app.move_character(true);
    assert_eq!(app.source_point().unwrap().byte(), byte + "λ".len());
    let mut nav =
        crate::tui::Navigation::new(app, None, false, std::path::PathBuf::from("unicode.org"));
    let id = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let layout = nav.app.frame_layout();
    assert!(nav.app.projected_cursor(layout, Some(id)).is_some());
    let mut keys = crate::tui::Keymap::document_defaults(crate::test_fixtures::catalog());
    let command = match keys.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)) {
        crate::tui::keymap::Resolution::Command(command) => command,
        _ => panic!("character key is not named"),
    };
    assert_eq!(command, crate::tui::ViewCommand::ForwardChar);
    let old_byte = nav.app.source_point().unwrap().byte();
    let mut canvas = crate::tui::Canvas::new(54, 30);
    canvas.begin_frame(54, 30);
    canvas.positions.buffer = Some(id);
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let mut presenter = crate::tui::ScreenPresenter::default();
    presenter
        .present(&mut std::io::sink(), &mut canvas)
        .unwrap();
    let witness = nav.app.position_witness(id, layout);
    let hit = nav.app.character_hit().unwrap();
    let original_cell = canvas.positions.cell_for_hit(&witness, hit).unwrap();
    assert!(crate::tui::motion::move_presented_cell(
        &mut nav.app,
        &canvas.positions,
        witness.clone(),
        canvas.positions.accepted_cursor(&witness, hit),
        true,
    ));
    // A wide glyph's second cell has the same exact source position.
    assert_eq!(nav.app.source_point().unwrap().byte(), old_byte);
    assert_eq!(
        nav.app.visual_point.as_ref().unwrap().target.column,
        original_cell.column + 1
    );
    nav.app.enter_tree();
    assert!(
        nav.app
            .projected_cursor(nav.app.frame_layout(), Some(id))
            .is_none()
    );
}

#[test]
fn c307_paragraph_whitespace_motion_keeps_real_source_point() {
    use crate::tui::{motion::CursorWindow, window::WindowPaint};
    for width in [18, 100] {
        for (text, start, end, next) in [
            ("Alpha  \nBeta\n", 0, 7, 8),
            ("- alpha\n  beta\n", 8, 14, 15),
        ] {
            let app = App::new(text, Path::new("whitespace.org"), width, 30);
            let mut nav = crate::tui::Navigation::new(
                app,
                None,
                false,
                std::path::PathBuf::from("whitespace.org"),
            );
            let id = nav
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap()
                .buffer;
            nav.app.put_character_point(start);
            assert_eq!(nav.app.source_point().unwrap().byte(), start);
            nav.app.move_line_boundary(true);
            assert_eq!(nav.app.source_point().unwrap().byte(), end);
            assert!(
                nav.app
                    .projected_cursor(nav.app.frame_layout(), Some(id))
                    .is_some()
            );
            if next < text.len() {
                nav.app.move_character(true);
                assert_eq!(nav.app.source_point().unwrap().byte(), next);
                nav.app.move_character(false);
                assert_eq!(nav.app.source_point().unwrap().byte(), end);
            }
            nav.app.move_line_boundary(false);
            assert_eq!(nav.app.source_point().unwrap().byte(), start);
            assert!(
                nav.app
                    .projected_cursor(nav.app.frame_layout(), Some(id))
                    .is_some()
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..16 {
                    nav.app.move_character(true);
                    assert_eq!(nav.app.source_point().unwrap().byte(), start + 1);
                    nav.app.move_character(false);
                    assert_eq!(nav.app.source_point().unwrap().byte(), start);
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn c307_character_motion_refuses_unprojected_scope_and_closed_fold_bytes() {
    use crate::tui::motion::CursorWindow;
    let text = "* Before\nearlier body\n* Focus\ninside selected body\n* After\nlater body\n";
    let mut app = App::new(text, Path::new("scope.org"), 100, 30);
    app.select_heading(text.find("* Focus").unwrap());
    app.zoom_content().unwrap();
    let point = app.source_point().unwrap().clone();
    app.put_character_point(text.find("earlier").unwrap());
    assert_eq!(app.source_point(), Some(&point));
    app.put_character_point(text.find("later").unwrap());
    assert_eq!(app.source_point(), Some(&point));
    app.set_fold(Some(true));
    let folded = app.source_point().unwrap().clone();
    app.put_character_point(text.find("selected").unwrap());
    assert_eq!(app.source_point(), Some(&folded));
    app.enter_tree();
    app.move_character(true);
    assert_eq!(app.source_point(), Some(&folded));
}

#[test]
fn c307_preview_editor_handoff_does_not_reuse_installed_point() {
    let mut app = App::new(
        "* H\nfirst body\n\nlast selected line\n",
        Path::new("preview.org"),
        54,
        30,
    );
    app.start_search(1);
    app.search_mut().unwrap().query = "selected".into();
    app.select_search_match(false);
    super::support::settle_document_search(&mut app);
    app.take_search();
    assert_eq!(app.editor_origin().unwrap().line_column(), (4, 14));
    app.viewport_preview = app.prepare_viewport_preview(app.show_drawers, &app.folded, Some(2));
    assert_eq!(app.current_mark().unwrap().source_line, 2);
    assert_eq!(app.editor_origin().unwrap().line_column(), (2, 1));
}

#[test]
fn c307_joined_search_and_click_preserve_exact_physical_line() {
    let source = "* Heading\nrepeat first line\nrepeat λ界 selected text\nrepeat final line\n";
    for width in [100, 54] {
        let mut app = App::new(source, std::path::Path::new("joined.org"), width, 30);
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".to_owned();
        app.select_search_match(false);
        super::support::settle_document_search(&mut app);
        assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
        assert_eq!(app.current_mark().unwrap().source_line, 3);
        let candidate = app.cursor;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                app.preview_search_candidate(SearchMode::Lines, candidate);
                assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
            }
        });
        assert_eq!(allocations, 0);
        app.take_search();
        app.reflow(if width == 100 { 54 } else { 100 }, 30);
        assert_eq!(app.editor_origin().unwrap().line_column(), (3, 19));
        let row = app.cursor;
        let byte = app.view.plain_row(row).find("selected").unwrap();
        let column = visible_width(&app.view.plain_row(row)[..byte]);
        app.set_editor_column_from_click(row, column);
        assert_eq!(app.editor_origin().unwrap().line_column(), (3, 11));
    }
}

#[test]
fn source_position_agrees_with_heading_picker_and_wrapped_rows() {
    let app = App::new(
        "* Parent\nA long line with enough words to wrap across multiple display rows.\n** Child\n",
        Path::new("x.org"),
        24,
        20,
    );
    let child = &app.view.headings[1];
    assert_eq!(app.view.source_lines[child.row], Some(3));
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter(|(_, source)| **source == Some(2))
        .map(|(row, _)| row)
        .collect();
    assert!(wrapped.len() > 1);
    assert!(
        wrapped
            .iter()
            .all(|row| app.view.source_lines[*row] == Some(2))
    );
}

#[test]
fn control_l_cycles_middle_top_bottom_and_navigation_resets() {
    let source = format!(
        "* Root\n{}",
        (0..60).map(|n| format!("- item {n}\n")).collect::<String>()
    );
    let mut app = App::new(&source, Path::new("x.org"), 80, 14);
    app.set_point_row(30);
    // Point's drawn row and the window's drawn rows: below the top of the
    // file the header covers the first logical row.
    let drawn = |app: &App| app.cursor - app.frame_layout().content_top(app.top);
    let key = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
    app.key(key);
    assert_eq!(drawn(&app), app.viewport_height() / 2);
    app.key(key);
    assert_eq!(drawn(&app), 0);
    app.key(key);
    assert_eq!(drawn(&app), app.viewport_height() - 1);
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.key(key);
    assert_eq!(drawn(&app), app.viewport_height() / 2);
}

#[test]
fn explicit_origin_gaps_keep_buffer_history_but_reject_physical_resolution() {
    use crate::document::OutlineDocument;
    use crate::tui::buffer::LandOnMark;
    use crate::tui::file_location;
    use std::{borrow::Cow, io};
    let path = Path::new("origin-gap.org");
    let resource = crate::resource::ResourceData::new(b"* Host\nraw host\n".to_vec(), None);
    let text = "* Generated\n[[file:relative.org][Relative]]\n";
    let content = crate::document::mode::runtime::Content {
        resource,
        projection: crate::document::prepared_text::Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text.to_owned()),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(crate::document::origins::Origins::new(text, Vec::new()).unwrap()),
        },
        diagnostics: Default::default(),
    };
    let document = OutlineDocument::from_content(
        &crate::document::mode::ORG_MODE,
        &content,
        path,
        &crate::document::mode::ORG_MODE.create_runtime(path, &crate::test_fixtures::catalog()),
    )
    .unwrap();
    let mut app = App::from_document(&document, path, 100, 30);
    app.select_line_for_stage(2);
    let saved = file_location(&app, None, path, None);
    assert!(app.source_origin(app.cursor).is_none());
    assert_eq!(
        app.follow_link("file:relative.org").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(!crate::tui::link_needs_source_base("file:~/absolute.org"));
    assert!(!crate::tui::link_needs_source_base(
        "file-rev:abc1234:/absolute.org"
    ));
    assert!(!crate::tui::link_needs_source_base(
        "mailto:user@example.com"
    ));
    assert!(crate::tui::link_needs_source_base("id:target"));
    app.set_point_row(0);
    app.restore_on_mark(&saved);
    assert_eq!(app.current_mark().unwrap(), saved.mark);
    assert!(app.source_origin(app.cursor).is_none());
}

#[test]
fn copied_unicode_editor_position_accepts_the_unterminated_final_line_end() {
    let mut app = App::new("* Heading\nαβ", Path::new("unicode-end.org"), 100, 30);
    app.select_line_for_stage(2);
    app.point = Some(
        app.buffer
            .prepared_document()
            .position(app.buffer.prepared_document().len(), Affinity::After)
            .unwrap(),
    );
    assert_eq!(app.editor_origin().unwrap().line_column(), (2, 3));
    assert!(
        app.buffer
            .prepared_document()
            .origins()
            .resolve(app.buffer.prepared_document().len())
            .is_none()
    );
}
