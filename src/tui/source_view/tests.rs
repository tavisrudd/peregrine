use super::super::cell_map::PointInput;
use super::super::command_palette::CommandPalette;
use super::super::file_picker::FilePicker;
use super::super::frame_state::tests::{Fixture, rust_session};
use super::super::header_line::WithHeader;
use super::super::motion::half_page;
use super::super::preview::PreviewOptions;
use super::super::window::{CompanionView, focus_companion};
use super::super::{Overlay, update_optional_work};
use crate::alloc_count::count_allocations;
use crate::position::Affinity;

use crate::folds::Fold;
use crate::position::LiteralPosition;
use crate::provenance;

use crate::retirement::Retired;
use crate::tui::buffer::{EchoOwner, SelectedView};
use crate::tui::tests::support as appearance;
use crate::tui::tests::support::{
    file_link, search_unique_tree_target, unique_tree_search_fixture, view_from_resource,
    view_from_text,
};
use pere_lang::modes::RUST_MODE;
use std::mem::take;

use super::*;
use crate::tui::{
    keymap::{Command, Keymap, Mode, Resolution},
    narrowing,
};

#[test]
fn tabs_match_org_code_block_with_wide_characters() {
    let line = "\t界\tword\tend";
    let mut projector =
        buffer::LiteralProjector::new(80, crate::tui::line_layout::WrapOptions::default(), true);
    let source = buffer::LiteralSource {
        raw: line,
        display: line,
        hidden: &[],
    };
    let projected = projector
        .project_source_checked(line, source, || Ok(()))
        .unwrap();
    let expected = "    界  word    end";
    assert_eq!(pere_text::strip_ansi(&projected.rows[0].text), expected);
    let sliced =
        buffer::LiteralLine::project_source_for_slicing_checked(line, source, || Ok(())).unwrap();
    let word_byte = line.find("word").unwrap();
    assert_eq!(
        sliced.column_for_raw_byte(word_byte, Affinity::Before),
        Some(8)
    );
    let viewport = sliced.slice_columns(8, 8);
    assert_eq!(pere_text::strip_ansi(&viewport.text), "word    ");
    assert!(
        viewport
            .positions
            .iter()
            .any(|run| run.source.start == word_byte)
    );
    let org = format!("#+begin_src text\n{line}\n#+end_src\n");
    let rendered = pere_text::strip_ansi(&crate::render::render(&org, 80, false));
    assert!(
        rendered.lines().any(|row| row.contains(expected)),
        "{rendered}"
    );
}

#[test]
fn linked_line_projection_matches_drawing_links_then_projecting() {
    // Whole-file projection and both search paths share this one step.
    let syntax: &dyn pere_core::mode::CommentLinks = &pere_syntax::prog::CommonCommentLinks;
    let options = crate::tui::line_layout::WrapOptions::default();
    for display in [
        "let x = 1; // see [[https://a.org/x][docs]] and https://b.org/y",
        "// [[file:a][表]] https://b.org [[https://c.org][c]] https://d.org",
        "\tfn 表() {} // [[file:a.rs::7][日本]] tail",
        "no links here\u{7} at all",
    ] {
        let raw = format!("{display}\n");
        let expected_links = CommentLinks::parse(display, 0);
        let styled = expected_links.style(display);
        let source = buffer::LiteralSource {
            raw: &raw,
            display,
            hidden: &expected_links.hidden,
        };
        for (width, wrapped) in [(12, true), (54, true), (54, false)] {
            let mut projector = buffer::LiteralProjector::new(width, options, wrapped);
            let (line, links) =
                CommentLinks::project_line(&mut projector, display, &raw, Some(syntax), || Ok(()))
                    .unwrap();
            assert_eq!(links, expected_links);
            let expected = if wrapped {
                buffer::LiteralLine::project_source_with_options_checked(
                    &styled,
                    width,
                    source,
                    options,
                    || Ok(()),
                )
            } else {
                buffer::LiteralLine::project_source_for_slicing_checked(&styled, source, || Ok(()))
            }
            .unwrap();
            assert_eq!(line.plain, expected.plain, "{display} at {width}");
            assert_eq!(line.rows.len(), expected.rows.len());
            for (row, want) in line.rows.iter().zip(&expected.rows) {
                assert_eq!(row.text, want.text);
                assert_eq!(row.columns, want.columns);
                assert_eq!(row.positions, want.positions);
            }
        }
    }
    assert!(
        !CommentLinks::parse("// [[https://a.org][x]]", 0)
            .hidden
            .is_empty()
    );
}

#[test]
fn pending_source_query_edits_keep_the_last_accepted_occurrence_anchor() {
    for width in [100, 54] {
        let link = file_link("pending-anchor.rs");
        let text = (0..40)
            .map(|line| format!("// needle occurrence {line:02}\n"))
            .collect::<String>();
        let mut view = view_from_text(
            &link,
            &pere_syntax::prog::FUNDAMENTAL_MODE,
            &text,
            width,
            30,
        );
        search_for(&mut view, "need");
        view.wait_for_search_work();
        for _ in 0..3 {
            view.step_search(1, true);
        }
        assert_eq!(view.point, 4);
        for ch in ['l', 'e'] {
            view.search_mut().unwrap().query.push(ch);
            view.refresh_search();
            assert!(view.search().unwrap().occurrences.occurrences.is_empty());
        }
        view.wait_for_search_work();
        assert_eq!(
            view.point, 4,
            "a second pending edit keeps the accepted occurrence rather than starting after its end"
        );
        assert_eq!(
            view.source_point().unwrap().byte(),
            text.match_indices("needle").nth(3).unwrap().0 + 6
        );
    }
}

#[test]
fn reopened_forward_source_search_uses_accepted_point_instead_of_cached_selection() {
    for width in [100, 54] {
        let link = file_link("reopen-point.rs");
        let text = (0..40)
            .map(|line| format!("// needle occurrence {line:02}\n"))
            .collect::<String>();
        let mut view = view_from_text(
            &link,
            &pere_syntax::prog::FUNDAMENTAL_MODE,
            &text,
            width,
            30,
        );
        search_for(&mut view, "needle");
        view.wait_for_search_work();
        for _ in 0..3 {
            view.step_search(1, true);
        }
        assert_eq!(view.point, 4);
        view.apply_line_search_action(
            super::super::search_ui::SearchKeyAction::Accept,
            None,
            None,
            None,
        );
        let accepted = view.source_point().unwrap().byte();
        assert_eq!(accepted, text.match_indices("needle").nth(3).unwrap().0 + 6);
        search_for(&mut view, "needle");
        view.wait_for_search_work();
        assert_eq!(
            view.point, 5,
            "forward search begins after the accepted endpoint"
        );
        assert_eq!(
            view.source_point().unwrap().byte(),
            text.match_indices("needle").nth(4).unwrap().0 + 6
        );
    }
}

#[test]
fn source_style_admission_cannot_consume_a_semantic_search_publication() {
    let link = file_link("search-admission.rs");
    let mut view = view_from_text(
        &link,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        b"// needle one\n// needle two\n",
        100,
        30,
    );
    view.wait_until("idle source", |view| !view.waiting());
    search_for(&mut view, "needle");
    view.search_work.as_ref().unwrap().wait_finished();
    assert!(buffer::StyledRows::visible_rows_styled(&mut view));
    assert!(
        view.search_work_pending(),
        "style probes cannot consume a result after composing old search state"
    );
    assert!(view.search().unwrap().occurrences.occurrences.is_empty());
    assert!(
        view.poll(),
        "the ordinary owner must report the semantic redraw"
    );
    assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 2);
}

#[test]
fn idle_source_search_reopen_remains_waiting_until_its_result_is_adopted() {
    for width in [100, 54] {
        let link = file_link("idle-search.rs");
        let mut view = view_from_text(
            &link,
            &pere_syntax::prog::FUNDAMENTAL_MODE,
            (0..40)
                .map(|line| format!("// needle occurrence {line:02}\n"))
                .collect::<String>(),
            width,
            30,
        );
        view.wait_until("idle syntax", |view| !view.waiting());
        for cycle in 0..4 {
            search_for(&mut view, "needle");
            assert!(
                view.waiting(),
                "the idle owner must poll a newly pending search"
            );
            view.wait_until("search result", |view| !view.waiting());
            assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 40);
            for _ in 0..3 {
                view.step_search(1, true);
            }
            view.resize(if cycle % 2 == 0 { 54 } else { 100 }, 30);
            view.apply_line_search_action(
                if cycle % 2 == 0 {
                    super::super::search_ui::SearchKeyAction::Accept
                } else {
                    super::super::search_ui::SearchKeyAction::Cancel
                },
                None,
                None,
                None,
            );
            view.wait_until("closed search", |view| !view.waiting());
            assert!(view.search().is_none());
        }
    }
}

#[test]
fn source_search_query_edit_preserves_the_authoritative_warm_selection() {
    for width in [100, 54] {
        let link = file_link("query-anchor.rs");
        let text = "needle first\nneedle second\n";
        let mut view = view_from_text(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, text, width, 30);
        search_for(&mut view, "need");
        view.wait_for_search_work();
        view.step_search(1, true);
        assert!(
            !view.search_work_pending(),
            "a prepared visible row proves warm selection immediately"
        );
        assert_eq!(view.point, 2);
        view.search_mut().unwrap().query.push('l');
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(
            view.point, 2,
            "derived cache selection cannot override the captured UI selection"
        );
        assert_eq!(
            view.source_point().unwrap().byte(),
            text.find("needle second").unwrap() + 5
        );
        view.prepare_worker_view();
        view.apply_line_search_action(
            super::super::search_ui::SearchKeyAction::Cancel,
            None,
            None,
            None,
        );
        view.wait_for_search_work();
        assert_eq!(
            view.point, 1,
            "private preparation restores locally without publishing canonical folds"
        );
        assert!(!view.publish_folds);
    }
}

#[test]
fn source_isearch_worker_rejects_stale_queries_and_geometry_without_stale_counts() {
    for width in [100, 54] {
        let link = file_link("search-worker.rs");
        let mut view = view_from_text(
            &link,
            &pere_syntax::prog::FUNDAMENTAL_MODE,
            b"alpha needle\nbeta needle\ngamma target\n",
            width,
            30,
        );
        search_for(&mut view, "needle");
        assert!(view.search_work_pending());
        assert!(view.search().unwrap().occurrences.occurrences.is_empty());
        view.search_mut().unwrap().query = "target".into();
        view.refresh_search();
        view.resize(if width == 100 { 54 } else { 100 }, 30);
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().query, "target");
        assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 1);
        assert_eq!(view.point, 3);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!view.poll_search_work());
                assert!(!view.search_work_pending());
            }
        });
        assert_eq!(allocations, 0);
        view.search_mut().unwrap().query = "needle".into();
        view.refresh_search();
        view.apply_line_search_action(
            super::super::search_ui::SearchKeyAction::Cancel,
            None,
            None,
            None,
        );
        assert!(view.search().is_none());
        view.wait_for_search_work();
        assert_eq!(
            view.point, 1,
            "cancel cannot adopt an obsolete query landing"
        );
    }
}

#[test]
fn cursor_install_uses_prepared_column_at_a_long_lines_wrapped_tail() {
    let text = format!("{}Z\nnext\n", "λ".repeat(16_384));
    let byte = text.find('Z').unwrap();
    let link = file_link("cursor-column.txt");
    let mut view = view_from_text(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, text, 54, 30);
    view.show_line(2);
    let hit = super::super::cell_map::Hit {
        byte,
        affinity: Affinity::Before,
    };
    assert_eq!(
        view.bounded_source_column(1, byte, hit.affinity),
        Some(16_385)
    );
    assert!(view.install_source_anchor(hit));
    assert_eq!(view.point_column, Some((1, 16_385)));
    assert_eq!(view.source_point().unwrap().byte(), byte);
    let next = super::super::cell_map::Hit {
        byte: byte + 2,
        affinity: hit.affinity,
    };
    assert!(view.install_source_anchor(next));
    assert!(view.install_source_anchor(hit));
    // Both physical lines share a syntax chunk. Install its worker result
    // before measuring warm movement rather than pending highlight demand.
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            assert!(view.install_source_anchor(next));
            assert!(view.install_source_anchor(hit));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn cursor_install_defers_unindexed_sanitized_scalar_columns() {
    let text = format!("{}\u{80}Z\nnext\n", "λ".repeat(5_000));
    let byte = text.find('Z').unwrap();
    let link = file_link("cursor-sanitized.txt");
    let mut view = view_from_text(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, text, 54, 30);
    view.show_line(2);
    let affinity = Affinity::Before;
    assert!(!Arc::ptr_eq(
        &view.buffer.source,
        &view.buffer.resource.bytes
    ));
    assert_eq!(view.bounded_source_column(1, byte, affinity), None);
    assert!(view.install_source_anchor(super::super::cell_map::Hit { byte, affinity }));
    assert_eq!(view.point_column, None);
    assert_eq!(view.source_point().unwrap().byte(), byte);
    assert_eq!(view.editor_column(), 5_002);
    assert_eq!(view.current_mark().source_column, 5_002);
}

#[test]
fn resource_source_views_share_bytes_and_line_facts_but_not_workers_or_windows() {
    let source = "fn first() {\n    let one = 1;\n}\nfn second() {}\n";
    let path = std::env::temp_dir().join(format!("pere-shared-source-{}.rs", std::process::id()));
    let link = FileLink {
        revision: Some("immutable-fixture".to_owned()),
        ..file_link(path.clone())
    };
    let resource =
        crate::resource::ResourceData::new(source.as_bytes().to_vec(), link.revision.clone());
    let mut first = view_from_resource(&link, mode_for(&path), 100, 30, &resource);
    let mut second = view_from_resource(&link, mode_for(&path), 54, 12, &resource);
    first.wait_for_outline();
    second.wait_for_outline();
    assert!(Arc::ptr_eq(&first.buffer.resource, &second.buffer.resource));
    assert!(Arc::ptr_eq(&first.buffer.source, &resource.bytes));
    assert!(Arc::ptr_eq(
        &second.buffer.line_starts,
        &resource.line_starts
    ));
    assert!(!Arc::ptr_eq(&first.worker_token, &second.worker_token));
    second.point = 4;
    second.top = 2;
    second.zoom = Some(1);
    second.folded.insert(fold_key(&second.outline[0]));
    second.start_search(false);
    assert_eq!((first.point, first.top, first.zoom), (1, 0, None));
    assert!(first.folded.is_empty());
    assert!(first.search().is_none());
    assert_eq!(
        first.buffer.resource.revision.as_deref(),
        Some("immutable-fixture")
    );
    assert_eq!(first.worker_setup.source.as_slice(), source.as_bytes());
}

#[test]
fn source_painted_link_columns_map_from_offset_body() {
    use super::super::window::MouseTarget;
    let (mut view, path) = open_ready(
        "offset-link",
        "rs",
        "// https://example.test/one\nfn body() {}\n",
        None,
    );
    view.resize(100, 30);
    let mut layout = view.frame_layout();
    layout.rects.body.x += 7;
    layout.rects.body.width -= 7;
    let mut canvas = Canvas::new(100, 30);
    view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
    let hit = view
        .visible_links
        .iter()
        .find(|hit| hit.target == "https://example.test/one")
        .unwrap()
        .clone();
    let body = layout
        .body_input(MouseTarget::Window(layout.window))
        .unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: (body.origin.0 + hit.start) as u16,
        row: hit.row as u16,
        modifiers: KeyModifiers::NONE,
    };
    view.handle_in(
        Event::Mouse(click),
        Some((layout, MouseTarget::Window(layout.window))),
    );
    assert_eq!(view.take_pending_link().unwrap().0, hit.target);
    view.handle_in(
        Event::Mouse(MouseEvent { column: 0, ..click }),
        Some((layout, MouseTarget::Window(layout.window))),
    );
    assert!(view.take_pending_link().is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_body_hits_use_presented_bounds_after_resize() {
    use super::super::window::MouseTarget;
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("presented-body", "rs", &source, None);
    view.resize(54, 6);
    let layout = view.frame_layout();
    let target = MouseTarget::Window(layout.window);
    let mut canvas = Canvas::new(54, 6);
    view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
    view.resize(100, 30);
    let before = view.point;
    for (column, row) in [(2, 8), (54, 2), (2, layout.echo.y as u16)] {
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, target)),
        );
        assert_eq!(
            view.point, before,
            "new requested geometry is not a hit allocation"
        );
    }
    let body = layout.body_input(target).unwrap();
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: (body.visible.y + 1) as u16,
            modifiers: KeyModifiers::NONE,
        }),
        Some((layout, target)),
    );
    assert_eq!(view.point, view.visible.line_at(view.top + 1).unwrap());
    let large = view.frame_layout();
    view.resize(54, 6);
    view.top = 0;
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 8,
            modifiers: KeyModifiers::NONE,
        }),
        Some((large, target)),
    );
    // Screen row 8 through the large layout's own body and header.
    assert_eq!(
        view.point,
        view.visible
            .line_at(large.content_top(0) + 8 - large.rects.body.y)
            .unwrap(),
        "old large body survives a smaller request"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn rust_outline_tree_and_menu_share_keyword_and_name_faces() {
    let (mut view, path) = open_ready(
        "outline-syntax-faces",
        "rs",
        "struct Widget;\nimpl Widget {\n    fn run(&self) {}\n}\n",
        None,
    );
    view.wait_for_outline();
    view.resize(80, 24);
    let mut text = String::with_capacity(512);
    for symbol in view.outline.iter() {
        for qualified in [false, true] {
            text.clear();
            super::super::outline_tree::write_label(symbol, qualified, &mut text);
            let mut canvas = Canvas::new(80, 1);
            canvas.text(0, 0, &text, 80);
            let plain = if qualified {
                &symbol.qualified
            } else {
                &symbol.label
            };
            assert_eq!(canvas.row_text(0).trim_end(), plain);
            for span in if qualified {
                &symbol.qualified_spans
            } else {
                &symbol.label_spans
            } {
                let at = plain[..span.bytes.start].chars().count();
                let expected = match span.role {
                    pere_syntax::outline::LabelRole::Keyword => faces::OUTLINE_KEYWORD,
                    pere_syntax::outline::LabelRole::Name => SYMBOL_STYLE,
                };
                assert_eq!(
                    canvas.palette.rgb_of(canvas.row(0)[at].fg),
                    expected.get().fg
                );
            }
        }
        write_source_tree_row(&mut text, symbol, false, true);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            for symbol in view.outline.iter() {
                write_source_tree_row(&mut text, symbol, false, true);
            }
        }
    });
    assert_eq!(allocations, 0, "warm outline label formatting allocated");
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    let mut canvas = Canvas::new(80, 24);
    view.draw(&mut canvas).unwrap();
    let panel = view.frame_layout().panel.candidates;
    let at = panel.x + super::super::search_ui::RESULT_INDENT + 7;
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(panel.y)[at].fg),
        faces::OUTLINE_KEYWORD.get().fg
    );
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(panel.y)[at + 7].fg),
        SYMBOL_STYLE.get().fg
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn rust_outline_faces_compose_with_selection_focus_and_search() {
    use super::super::{current_line::cell_background, outline_tree::OutlineTree};
    use pere_render::Face;
    let (mut view, path) = open_ready("outline-face-overlays", "rs", "fn run() {}\n", None);
    view.wait_for_outline();
    view.resize(80, 24);
    let mut symbol = view.outline[0].clone();
    let mut text = String::new();
    super::super::outline_tree::write_label(&symbol, false, &mut text);
    symbol.label = text;
    let entries = vec![symbol];
    let tree = OutlineTree::new(1);
    let viewport = TreeViewport {
        body_start: 0,
        height: 1,
        width: 80,
    };
    for focused in [true, false] {
        let mut canvas = Canvas::new(80, 1);
        tree.draw(&entries, &mut canvas, viewport, None, focused, true);
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[0].fg),
            faces::OUTLINE_KEYWORD.get().fg
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[3].fg),
            SYMBOL_STYLE.get().fg
        );
        assert_eq!(cell_background(&canvas, 0, 3), faces::SELECTED_LINE.bg);
        assert_eq!(canvas.row(0)[3].attrs & Face::BOLD != 0, focused);
        assert_eq!(canvas.row(0)[3].attrs & Face::DIM != 0, !focused);
        for (query, at, other, expected_other) in [
            ("fn", 0, 3, SYMBOL_STYLE),
            ("run", 3, 0, faces::OUTLINE_KEYWORD),
        ] {
            let search = SourceTreeSearch {
                query: query.to_owned(),
                input_cursor: query.len(),
                matches: vec![0],
                selected: 0,
                origin_cursor: 0,
                origin_top: 0,
                direction: 1,
            };
            canvas.begin_frame(80, 1);
            tree.draw(
                &entries,
                &mut canvas,
                viewport,
                Some(&search),
                focused,
                true,
            );
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[at].fg),
                faces::SEARCH_CURRENT_MATCH.get().fg
            );
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[other].fg),
                expected_other.get().fg
            );
            assert_eq!(canvas.row(0)[at].attrs & Face::BOLD != 0, focused);
            assert_eq!(canvas.row(0)[at].attrs & Face::DIM != 0, !focused);
        }
    }
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    for ch in ['r', 'u', 'n'] {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    let mut canvas = Canvas::new(80, 24);
    view.draw(&mut canvas).unwrap();
    let panel = view.frame_layout().panel.candidates;
    let at = panel.x + super::super::search_ui::RESULT_INDENT + 7;
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(panel.y)[at].fg),
        faces::OUTLINE_KEYWORD.get().fg
    );
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(panel.y)[at + 3].fg),
        faces::SEARCH_CURRENT_MATCH.get().fg
    );
    assert!(canvas.row_text(panel.y).contains("fn run"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn shifted_source_mouse_hits_links_columns_and_hover_paint() {
    use super::super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
    let (mut view, path) = open_ready(
        "shifted-mouse",
        "rs",
        "// See [[https://example.com][target]].\nfn unique() {}\n",
        None,
    );
    view.resize(40, 10);
    let layout = FrameLayout::in_rect(
        FrameId(2),
        WindowId::at(3),
        canvas::Rect {
            x: 7,
            y: 3,
            width: 40,
            height: 10,
        },
        PanelRequest::default(),
        0,
    );
    let layout = layout.with_initial_header(
        view.initial_headerless_end(layout.rects.body.width),
        view.top,
    );
    let mut frame = Canvas::new(60, 18);
    view.draw_in(&mut frame, layout, Instant::now()).unwrap();
    let hit = view.visible_links[0].clone();
    assert_eq!((hit.row, hit.start), (0, 7));
    let at = |kind, row: usize, column: usize| {
        Event::Mouse(
            layout
                .route_mouse(MouseEvent {
                    kind,
                    row: (layout.rects.total.y + row) as u16,
                    column: (layout.rects.total.x + column) as u16,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap()
                .event,
        )
    };
    view.handle(at(MouseEventKind::Moved, hit.row, hit.start));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, Some((hit.row, hit.start, hit.end)));
    view.draw_in(&mut frame, layout, Instant::now()).unwrap();
    let cell = frame.row(layout.rects.total.y + hit.row)[layout.rects.total.x + hit.start];
    assert_eq!(frame.palette.rgb_of(cell.bg), faces::LINK_HOVER.get().bg);
    view.handle(at(
        MouseEventKind::Down(MouseButton::Left),
        hit.row,
        hit.start,
    ));
    view.wait_for_search_work();
    assert_eq!(
        view.take_pending_link(),
        Some(("https://example.com".to_owned(), false))
    );
    view.handle(at(MouseEventKind::Down(MouseButton::Left), hit.row + 1, 4));
    view.wait_for_search_work();
    assert_eq!((view.point, view.editor_column()), (2, 5));
    assert!(view.hovered_link.is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn companion_pointer_excludes_contents_links_and_keeps_keyboard_focus() {
    use super::super::window::{self, CompanionView};
    let (mut view, path) = open_ready(
        "paired-pointer",
        "rs",
        "// [[https://example.com][target]]\nfn first() {}\nfn second() {}\n",
        None,
    );
    view.wait_for_outline();
    view.resize(100, 30);
    window::focus_companion(&mut view, true, false);
    window::focus_companion(&mut view, false, true);
    view.draw(&mut Canvas::new(100, 30)).unwrap();
    let hit = view.visible_links[0].clone();
    let layout = view.frame_layout();
    let pointer = |kind| {
        layout
            .route_mouse(MouseEvent {
                kind,
                row: (layout.rects.total.y + hit.row) as u16,
                column: (layout.rects.body.x + hit.start) as u16,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap()
    };
    let routed = pointer(MouseEventKind::Moved);
    view.handle_in(Event::Mouse(routed.event), Some((layout, routed.target)));
    assert!(view.hovered_link.is_some());
    view.pointer_window(Some(true));
    assert!(view.hovered_link.is_none());
    let routed = pointer(MouseEventKind::Down(MouseButton::Left));
    view.handle_in(Event::Mouse(routed.event), Some((layout, routed.target)));
    assert!(view.take_pending_link().is_none());
    view.pointer_window(None);
    assert!(
        !view.tree_only(),
        "temporary pointer target leaves keyboard focus alone"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn source_companion_previews_cancel_and_accept_without_extra_marks() {
    use super::super::window::{self, CompanionView};
    for width in [100, 54] {
        let text = (0..80)
            .map(|i| format!("fn item_{i}() {{}}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("source-pair", "rs", &text, None);
        view.wait_for_outline();
        view.resize(width, 30);
        view.point_to_row(3);
        let origin = view.current_mark();
        focus_tree(&mut view);
        assert!(view.tree_only());
        assert_eq!(view.frame_layout().companion.is_some(), width == 100);
        view.tree.cursor = 60;
        window::synchronize_companion(&mut view);
        assert_eq!(view.point, view.outline[60].line);
        assert!(view.top > 0);
        assert!(view.marks.is_empty());
        key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(view.current_mark(), origin);
        window::focus_companion(&mut view, true, false);
        view.tree.cursor = 50;
        window::synchronize_companion(&mut view);
        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(view.marks, vec![origin]);
        assert!(!view.tree_only());
        assert!(view.companion().unwrap().shown);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_gap_inside_parent_selects_following_child() {
    use super::super::window::CompanionView;
    let (mut view, path) = open_ready(
        "nested-gap",
        "rs",
        "impl Unit {\n fn first() {}\n\n fn second() {}\n}\n",
        None,
    );
    view.wait_for_outline();
    assert_eq!(view.outline.len(), 3);
    view.point = 3;
    assert_eq!(view.current_symbol_index(), Some(0));
    assert_eq!(view.contents_entry(), Some(2));
    view.point = 5;
    assert_eq!(view.contents_entry(), Some(0));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn inactive_source_companion_clicks_jump_or_focus() {
    use super::super::{
        ViewCommand,
        window::{self, CompanionView},
    };
    let (mut view, path) = open_ready(
        "inactive-click",
        "rs",
        "// preamble\n\nfn first() {}\nfn second() {}\n",
        None,
    );
    view.wait_for_outline();
    view.resize(100, 30);
    focus_tree(&mut view);
    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    let mut canvas = Canvas::new(100, 30);
    view.draw(&mut canvas).unwrap();
    let end = view.companion_label_end(1).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: end as u16,
        row: 2,
        modifiers: KeyModifiers::NONE,
    };
    let binding = window::inactive_companion_mouse(&view, click).unwrap();
    assert_eq!(binding.command, ViewCommand::AcceptTree);
    let origin = view.current_mark();
    let epoch = view.cursor_visibility.motion_epochs().0;
    window::run_companion_mouse(&mut view, binding);
    assert!(!view.tree_only());
    assert_eq!(view.point, 3);
    assert_eq!(view.buffer.marks.last(), Some(origin));
    assert!(view.cursor_visibility.motion_epochs().0 > epoch);
    let top = view.top;
    let binding = window::inactive_companion_mouse(
        &view,
        MouseEvent {
            row: 3,
            column: (view.companion_label_end(2).unwrap() + 1) as u16,
            ..click
        },
    )
    .unwrap();
    assert_eq!(binding.command, ViewCommand::ToggleTree);
    window::run_companion_mouse(&mut view, binding);
    assert!(view.tree_only());
    assert_eq!(view.tree.cursor, 1);
    assert_eq!(view.point, 3);
    assert_eq!(view.top, top);
    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    let binding = window::inactive_companion_mouse(
        &view,
        MouseEvent {
            row: 1,
            column: 0,
            ..click
        },
    )
    .unwrap();
    window::run_companion_mouse(&mut view, binding);
    assert!(!view.tree_only());
    assert_eq!(view.point, 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_companion_ctrl_click_accepts_symbol_and_hides() {
    use super::super::window::{self, CompanionView, MouseTarget};
    let (mut view, path) = open_ready(
        "source-ctrl-click",
        "rs",
        "// preamble\n\nfn first() {}\nfn second() {}\n",
        None,
    );
    view.wait_for_outline();
    view.resize(100, 30);
    focus_tree(&mut view);
    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    view.tree.top = 2;
    let layout = view.frame_layout();
    let target = MouseTarget::Companion(layout.window);
    let body = layout.body_input(target).unwrap();
    let mut canvas = Canvas::new(100, 30);
    view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: view.companion_label_end(2).unwrap() as u16,
        row: body.origin.1 as u16,
        modifiers: KeyModifiers::CONTROL,
    };
    let binding = window::companion_node_click(&view, click, Some(body)).unwrap();
    window::run_companion_mouse(&mut view, binding);
    assert!(!view.companion().unwrap().shown);
    assert!(!view.tree_only());
    assert_eq!(view.point, 4);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_routed_clicks_select_front_matter_and_ignore_the_header() {
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "preamble-click",
            "rs",
            "// preamble\n// more preamble\nfn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(width, 30);
        focus_tree(&mut view);
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        let layout = view.frame_layout();
        let tree = layout.companion.unwrap_or(layout.rects);
        let at = |row| {
            layout
                .route_mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: tree.total.x as u16 + 2,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap()
                .event
        };
        view.handle(Event::Mouse(at(tree.header.y)));
        view.wait_for_search_work();
        assert_eq!(view.tree.cursor, 1);
        let first = at(tree.body.y);
        view.handle(Event::Mouse(first));
        view.wait_for_search_work();
        assert_eq!(view.tree.cursor, 0);
        assert_eq!(view.point, 1);
        view.tree.repeated_click = true;
        view.handle(Event::Mouse(first));
        view.wait_for_search_work();
        assert!(!view.tree_only());
        assert_eq!(view.point, 1);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn imenu_preamble_uses_the_tree_face_and_keeps_match_italics() {
    let (mut view, path) = open_ready(
        "preamble-menu-face",
        "rs",
        "// preamble\nfn first() {}\n",
        None,
    );
    view.wait_for_outline();
    view.resize(80, 24);
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let panel = view.frame_layout().panel.candidates;
    let column = panel.x + super::super::search_ui::RESULT_INDENT + 7;
    let cell = frame.row(panel.y)[column];
    assert!(frame.row_text(panel.y).contains("Front Matter"));
    assert_eq!(
        frame.palette.rgb_of(cell.fg),
        faces::OUTLINE_FRONT_MATTER.get().fg
    );
    assert_ne!(cell.attrs & pere_render::Face::ITALIC, 0);
    let ordinary = frame.row(panel.y + 1)[column];
    assert_eq!(
        frame.palette.rgb_of(ordinary.fg),
        faces::OUTLINE_KEYWORD.get().fg
    );
    assert_eq!(ordinary.attrs & pere_render::Face::ITALIC, 0);
    key(&mut view, KeyCode::Char('F'), KeyModifiers::NONE);
    view.draw(&mut frame).unwrap();
    let cell = frame.row(panel.y)[column];
    assert_eq!(
        frame.palette.rgb_of(cell.fg),
        faces::SEARCH_CURRENT_MATCH.get().fg
    );
    assert_ne!(cell.attrs & pere_render::Face::ITALIC, 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn header_parent_range_excludes_children_without_allocating() {
    let (mut view, path) = open_ready(
        "header-parent-range",
        "rs",
        "fn outer() {\n let a = 1;\n fn first() {\n  let b = 2;\n }\n let c = 3;\n fn second() {\n  let d = 4;\n }\n let e = 5;\n}\n",
        None,
    );
    view.wait_for_outline();
    let parent = view.symbol_index_at(2).unwrap();
    assert_ne!(view.symbol_index_at(4), Some(parent));
    assert_ne!(view.symbol_index_at(8), Some(parent));
    assert_eq!(view.symbol_index_at(6), Some(parent));
    let offset = view.buffer.line_starts[5];
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert_eq!(
            view.header_node_range(parent, offset),
            Some((view.buffer.line_starts[5], view.buffer.line_starts[6]))
        );
        view.frame_layout();
        view.frame_layout();
    });
    assert_eq!(allocations, 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_preamble_is_searchable_in_tree_and_imenu() {
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "source-preamble-search",
            "rs",
            "// preamble\n\nfn first() {}\nfn last() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(width, 30);
        assert!(view.outline[0].preamble);
        assert_eq!((view.outline[0].line, view.outline[0].end_line), (1, 2));
        view.go_to(4);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        for ch in "Front Matter".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.picker.as_ref().unwrap().matches, [0]);
        assert_eq!(view.point, 1);
        key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(view.point, 4);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        for ch in "Front Matter".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(view.point, 1);
        view.go_to(4);
        super::super::window::focus_companion(&mut view, true, false);
        key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
        for ch in "Front Matter".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.tree_search().unwrap().matches, [0]);
        assert_eq!(view.tree.cursor, 0);
        key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(view.tree.cursor, 2);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_preamble_has_no_header_text_or_targets() {
    use super::super::header_line::{HEADER_HOLD, WithHeader};
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "preamble-header",
            "rs",
            "// preamble\n\nfn first() {}\nfn last() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(width, 30);
        let now = Instant::now();
        assert!(view.outline[0].preamble);
        view.go_to(1);
        let (text, hits) = view.with_header(|header, view| header.row(view, width, now));
        assert!(pere_text::strip_ansi(&text).is_empty());
        assert!(hits.is_empty());
        view.go_to(3);
        let (text, hits) = view.with_header(|header, view| header.row(view, width, now));
        assert!(pere_text::strip_ansi(&text).contains("first"));
        assert_eq!(hits.len(), 1);
        view.header.note_pace(Some(now + Duration::from_secs(1)));
        view.go_to(1);
        view.with_header(|header, view| header.refresh(view, now));
        let (text, hits) =
            view.with_header(|header, view| header.row(view, width, now + HEADER_HOLD));
        assert!(pere_text::strip_ansi(&text).is_empty());
        assert!(hits.is_empty());
        super::super::window::focus_companion(&mut view, true, false);
        let (text, hits) =
            view.with_header(|header, view| header.row(view, width, now + Duration::from_secs(2)));
        assert!(pere_text::strip_ansi(&text).is_empty());
        assert!(hits.is_empty());
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_page_from_the_top_keeps_point_drawn_and_the_next_line_motion_still() {
    // Space from the top of a file that starts with `fn`: the header
    // appears over the first logical row and point stays drawn.
    let text: String = (0..8)
        .map(|index| {
            format!(
                "fn item_{index:02}() {{\n{}}}\n\n",
                "    // body\n".repeat(40)
            )
        })
        .collect();
    for width in [100, 54] {
        let (mut view, path) = open_ready("page-from-top", "rs", &text, None);
        view.wait_for_outline();
        view.resize(width, 30);
        let first_drawn = |view: &mut SourceView| {
            let mut frame = Canvas::new(width, 30);
            view.draw(&mut frame).unwrap();
            frame.row_text(view.frame_layout().rects.body.y)
        };
        key(&mut view, KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(view.top > 0, "{width}");
        assert_eq!(view.frame_layout().rects.header.height, 1, "{width}");
        assert!(view.window_rows().shows_point(), "{width}: point hidden");
        let before = first_drawn(&mut view);
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        assert!(view.window_rows().shows_point(), "{width}");
        assert_eq!(first_drawn(&mut view), before, "{width}: content jumped");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_narrowed_window_has_no_header_at_its_node() {
    let (mut view, path) = open_ready(
        "narrow-header",
        "rs",
        "// lead\nfn first() {\n    let a = 1;\n    let b = 2;\n}\n",
        None,
    );
    view.wait_for_outline();
    let index = view
        .outline
        .iter()
        .position(|entry| !entry.preamble)
        .unwrap();
    view.zoom = Some(index);
    view.rebuild_visibility(0);
    view.top = 0;
    assert_eq!(view.frame_layout().rects.header.height, 0);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    assert!(frame.row_text(0).starts_with("fn first() {"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn deep_source_header_waits_for_the_exact_outline() {
    let text = format!(
        "mod outer {{\n    fn inner() {{\n{}    }}\n}}\n",
        "        let value = 1;\n".repeat(500)
    );
    let (path, link) = temp_source("deep-header", "rs", text);
    let link = FileLink {
        line: Some(400),
        ..link
    };
    for width in [100, 54] {
        let mut view = SourceView::open(&link, width, 24).unwrap();
        assert!(!view.outline_ready);
        for _ in 0..3 {
            let layout = view.frame_layout();
            assert_eq!(layout.rects.header.height, 0);
            let (breadcrumb, _) =
                view.with_header(|header, view| header.row(view, width, Instant::now()));
            assert_eq!(pere_text::strip_ansi(&breadcrumb), "");
            let mut frame = Canvas::new(width, 24);
            view.draw(&mut frame).unwrap();
            let screen = pere_text::strip_ansi(&frame.ansi());
            assert!(!screen.contains("outer"), "{screen}");
            assert!(!screen.contains("inner"), "{screen}");
            assert!(!screen.to_lowercase().contains("loading"), "{screen}");
        }
        view.wait_for_outline();
        let layout = view.frame_layout();
        assert_eq!(layout.rects.header.height, 1);
        let mut frame = Canvas::new(width, 24);
        view.draw(&mut frame).unwrap();
        let header = pere_text::strip_ansi(&frame.row_ansi(0));
        assert_eq!(header.trim(), "mod outer › fn inner");
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_header_arriving_with_the_outline_keeps_point_on_screen() {
    let text: String = (0..8)
        .map(|index| {
            format!(
                "fn marker_{index:02}() {{\n{}}}\n\n",
                "    // body\n".repeat(60)
            )
        })
        .collect();
    let (path, link) = temp_source("header-point", "rs", &text);
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    assert!(!view.outline_ready);
    let pending = view.frame_layout();
    assert_eq!(pending.rects.header.height, 0);
    // Point on the top body row while the header is still withheld: the
    // arriving header covers that row (decision-sticky-header), so the
    // window scrolls back the one row point needs.
    let rows = view.window_rows();
    view.go_to(40);
    view.top = view.visible_row();
    assert!(view.window_rows().shows_point());
    let top = view.top;
    view.wait_for_outline();
    assert_eq!(view.frame_layout().rects.header.height, 1);
    assert!(view.window_rows().shows_point(), "point left the window");
    assert_eq!(view.top, top - 1);
    assert_eq!(view.point, 40);

    // On the last body row the covering header moves nothing.
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.go_to(40);
    view.top = view.visible_row() + 1 - rows.height;
    let top = view.top;
    view.wait_for_outline();
    assert_eq!(view.frame_layout().rects.header.height, 1);
    assert!(view.window_rows().shows_point());
    assert_eq!(view.top, top);

    // Point that a wheel scroll left off screen stays off screen.
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.go_to(40);
    view.top = view.visible_row() - rows.height - 5;
    assert!(!view.window_rows().shows_point());
    let top = view.top;
    view.wait_for_outline();
    assert_eq!(view.top, top);
    assert!(!view.window_rows().shows_point());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn initial_source_frame_does_not_wait_for_the_outline() {
    use super::super::buffer::StyledRows;
    for text in ["// initial text\nfn first() {}\n", "fn first() {}\n"] {
        let (path, link) = temp_source("preamble-ready", "rs", text);
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        assert!(!view.outline_ready);
        assert!(!view.geometry_pending());
        let pending = view.frame_layout();
        assert_eq!(pending.rects.header.height, 0);
        assert_eq!(pending.content_top(view.top), view.top);
        let point = view.point;
        let top = view.top;
        view.wait_for_outline();
        let resolved = view.frame_layout();
        assert_eq!(view.point, point);
        assert_eq!(view.top, top);
        assert_eq!(resolved.rects.modeline, pending.rects.modeline);
        assert_eq!(resolved.echo, pending.echo);
        // At the top of the file the outline cannot change the layout,
        // whether or not the file starts with a symbol (decision-header-bof).
        assert_eq!(resolved.rects.body, pending.rects.body);
        assert_eq!(resolved.rects.header.height, 0);
        assert_eq!(resolved.content_top(view.top), view.top);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn frame_fixture_fences_syntax_publication_after_demand_is_ready() {
    #[derive(Debug, PartialEq, Eq)]
    enum Progress {
        FenceQueued,
        Settled,
    }
    let source = "fn example() { let word = \"界\"; }\n".repeat(200);
    let (mut view, path) = open_ready("frame-fixture-fence", "rs", &source, None);
    view.resize(54, 24);
    view.wait_for_frame_fixture();
    let before = view.frame_fixture_state();
    let gate = view.gate_syntax_publication_for_test();
    // The old fixture's predicate returns with a valid syntax result
    // held on the worker, despite installed outline and final geometry.
    view.wait_until("old highlighting readiness", |view| !view.waiting());
    assert_eq!(view.frame_fixture_state(), before);

    let (notify, progress) = mpsc::channel();
    let settling = WorkerJob::spawn("Source frame fixture fence", move |_| {
        view.wait_for_frame_fixture_observed(|| notify.send(Progress::FenceQueued).unwrap());
        notify.send(Progress::Settled).unwrap();
        Ok(view)
    });
    assert_eq!(progress.recv().unwrap(), Progress::FenceQueued);
    assert_eq!(
        progress.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "the fixture must wait while syntax publication is gated"
    );
    drop(gate);
    assert_eq!(progress.recv().unwrap(), Progress::Settled);
    let mut view = settling.wait_result().unwrap();
    let after = view.frame_fixture_state();
    assert!(
        after.0 > before.0,
        "queued syntax changed paint: {before:?} -> {after:?}"
    );
    assert_eq!(after.1, before.1, "syntax did not change final geometry");
    assert!(!view.poll(), "the fenced publication was already installed");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_header_appears_past_the_first_symbol_line() {
    for width in [100, 54] {
        let text = format!(
            "{}fn first() {{\n{} }}\n",
            (0..12)
                .map(|line| format!("// initial comment line {line:02} with enough text\n"))
                .collect::<String>(),
            (0..24)
                .map(|line| format!("    let value_{line} = {line};\n"))
                .collect::<String>(),
        );
        let (mut view, path) = open_ready("source-preamble-geometry", "rs", &text, None);
        view.wait_for_outline();
        view.resize(width, 18);
        let initial = view.frame_layout();
        assert_eq!(initial.rects.header.height, 0);
        let mut frame = Canvas::new(width, 18);
        view.draw_in(&mut frame, initial, Instant::now()).unwrap();
        assert!(frame.row_text(0).contains("initial comment line 00"));

        let symbol = view.outline.iter().find(|entry| !entry.preamble).unwrap();
        // The header appears once the top row is past the symbol's
        // opening line (decision-header-bof).
        let boundary = view.visible.row_of(symbol.line).unwrap() + 1;
        view.go_to(symbol.line + 3);
        view.top = boundary - 1;
        let scroll_point = view.source_point();
        view.scroll(1);
        assert_eq!(view.top, boundary);
        assert_eq!(view.frame_layout().rects.header.height, 1);
        assert_eq!(view.source_point(), scroll_point);
        view.scroll(-1);
        assert_eq!(view.top, boundary - 1);
        assert_eq!(view.frame_layout().rects.header.height, 0);
        assert_eq!(view.source_point(), scroll_point);
        view.top = boundary;
        let covered = view.frame_layout();
        assert_eq!(covered.rects.header.height, 1);
        assert_eq!(covered.content_top(view.top), view.top + 1);
        let source_point = view.source_point();
        assert!(source_point.is_some());
        let mut covered_frame = Canvas::new(width, 18);
        view.draw_in(&mut covered_frame, covered, Instant::now())
            .unwrap();

        let full_body = covered.with_preview_chrome(true);
        let mut control = Canvas::new(width, 18);
        view.draw_in(&mut control, full_body, Instant::now())
            .unwrap();
        for row in covered.rects.body.y..covered.rects.body.y + covered.rects.body.height {
            assert_eq!(
                covered_frame.row_text(row),
                control.row_text(row),
                "row {row}"
            );
        }
        assert_eq!(view.source_point(), source_point);

        view.top = 0;
        assert_eq!(view.frame_layout().rects.header.height, 0);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn companion_toggle_prepares_source_header_for_the_new_body_width() {
    let text = format!("fn opening({}) {{}}\n", "argument: usize, ".repeat(12));
    let (mut view, path) = open_ready("companion-header-fit", "rs", &text, None);
    view.resize(100, 30);
    view.wait_for_frame_fixture();
    let full_width = view.frame_layout().rects.body.width;
    assert_eq!(view.projection_width, full_width);
    assert!(super::super::window::companion_command(
        &mut view,
        Command::ToggleTree
    ));
    let beside_width = view.frame_layout().rects.body.width;
    assert!(beside_width < full_width);
    assert_eq!(view.projection_request_width, beside_width);
    view.wait_for_frame_fixture();
    assert_eq!(view.projection_width, beside_width);
    let opening_end = view.projection_counts[0];
    assert_eq!(view.projection_header_end, Some(opening_end));
    view.top = opening_end - 1;
    assert_eq!(view.frame_layout().rects.header.height, 0);
    view.top = opening_end;
    assert_eq!(view.frame_layout().rects.header.height, 1);
    assert!(super::super::window::companion_command(
        &mut view,
        Command::HideTree
    ));
    assert_eq!(view.projection_request_width, full_width);
    view.wait_for_frame_fixture();
    assert_eq!(view.projection_width, full_width);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_wrapped_opening_line_remains_headerless_until_its_last_row() {
    for width in [100, 54] {
        let text = format!(
            "fn first({}) {{}}\n{}",
            "argument: usize, ".repeat(12),
            "// trailing comment\n".repeat(30)
        );
        let (mut view, path) = open_ready("source-wrapped-opening", "rs", &text, None);
        view.wait_for_outline();
        view.resize(width, 18);
        view.wait_for_frame_fixture();
        let line = view
            .outline
            .iter()
            .find(|entry| !entry.preamble)
            .unwrap()
            .line;
        let start = view.visible.row_of(line).unwrap();
        let end = start + view.projection_counts[line - 1];
        assert_eq!(view.projection_header_end, Some(end));
        assert!(!view.projection_header_pending);
        assert!(end > start + 1, "opening line must wrap at {width}");
        for top in start..end {
            view.top = top;
            assert_eq!(
                view.frame_layout().rects.header.height,
                0,
                "width {width}, row {top}"
            );
        }
        view.top = end;
        assert_eq!(view.frame_layout().rects.header.height, 1);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn partial_source_window_retains_opening_extent_and_sticky_header() {
    let text = format!(
        "fn first({}) {{}}\n{}fn second({}) {{\n{}}}\n",
        "argument: usize, ".repeat(12),
        "// trailing comment\n".repeat(3000),
        "argument: usize, ".repeat(12),
        "    let value = 1;\n".repeat(40)
    );
    let (mut view, path) = open_ready("source-partial-opening", "rs", &text, None);
    view.wait_for_outline();
    view.resize(54, 18);
    view.wait_until("complete projection", |view| view.projection_job.is_none());
    let count = view.projection_counts[0];
    assert!(count > 1);
    let second = view
        .outline
        .iter()
        .position(|entry| entry.label.contains("second"))
        .unwrap();
    view.top = count + 1;
    let top = view.top;
    let now = Instant::now();
    view.point = 1;
    assert!(!view.header_segments(now).is_empty());
    let layout = view.frame_layout();
    view.point = 2;
    assert!(view.header_segments(now).is_empty());
    assert_eq!(view.frame_layout().rects.body, layout.rects.body);
    view.point = view.outline[second].line;
    assert!(!view.header_segments(now).is_empty());
    assert_eq!(view.frame_layout().rects.body, layout.rects.body);
    assert_eq!(view.top, top);
    view.go_to(2500);
    assert_eq!(view.frame_layout().rects.header.height, 1);
    assert!(view.project_window(2499..2510));
    assert!(!view.projection_window.as_ref().unwrap().contains(&0));
    assert_eq!(view.projection_opening, Some((0, true)));
    assert_eq!(view.projection_counts[0], count);
    assert_eq!(view.frame_layout().rects.header.height, 1);
    let top = view.top;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for step in 0..20 {
            view.top = top + step % 2;
            std::hint::black_box(view.frame_layout());
        }
    });
    assert_eq!(allocations, 0);
    // An over-cap opening cannot supply a boundary; keep the proved header.
    view.projection_opening = Some((0, false));
    view.prepare_header_end();
    view.projection_generation += 1;
    assert_eq!(view.frame_layout().rects.header.height, 1);
    view.projection_opening = Some((0, true));
    view.prepare_header_end();
    view.projection_generation += 1;
    view.top = view.visible.row_of(1).unwrap() + count - 1;
    assert_eq!(view.frame_layout().rects.header.height, 0);
    view.narrow_to_symbol(second);
    let line = view.outline[second].line;
    assert_eq!(view.projection_opening, Some((line - 1, true)));
    let start = view.visible.row_of(line).unwrap();
    let end = start + view.projection_counts[line - 1];
    assert_eq!(view.projection_header_end, Some(end));
    assert!(end > start + 1);
    view.top = end - 1;
    assert_eq!(view.frame_layout().rects.header.height, 0);
    view.top = end;
    assert_eq!(view.frame_layout().rects.header.height, 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_front_matter_and_gaps_use_outline_entries() {
    use super::super::window::{self, CompanionView};
    let text = "// preamble\n\nfn first() {}\n\n// between\nfn second() {}\n\n";
    for width in [100, 54] {
        let (mut view, path) = open_ready("source-front", "rs", text, None);
        view.wait_for_outline();
        view.resize(width, 30);
        assert_eq!(view.outline.len(), 3);
        window::focus_companion(&mut view, true, false);
        view.draw(&mut Canvas::new(width, 30)).unwrap();
        assert_eq!(pere_text::strip_ansi(&view.tree_lines[0]), "Front Matter");
        assert_eq!(view.tree.cursor, 0);
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        window::synchronize_companion(&mut view);
        assert_eq!(view.point, 3);
        key(&mut view, KeyCode::Up, KeyModifiers::NONE);
        window::synchronize_companion(&mut view);
        assert_eq!(view.point, 1);
        window::focus_companion(&mut view, false, false);
        for line in [4, 5] {
            view.point = line;
            assert_eq!(view.contents_entry(), Some(2));
            window::focus_companion(&mut view, true, false);
            assert_eq!(view.tree.cursor, 2);
            assert_eq!(view.point, line);
            window::focus_companion(&mut view, false, false);
        }
        view.point = 3;
        assert_eq!(view.contents_entry(), Some(1));
        view.point = 7;
        assert_eq!(view.contents_entry(), Some(2));
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_companion_focus_round_trips_preserve_contents_until_movement() {
    use super::super::window::{self, CompanionView};
    let text = format!(
        "fn first() {{\n{}\n}}\nfn second() {{}}\n",
        " // body\n".repeat(60)
    );
    for width in [100, 54] {
        for shown in [false, true] {
            for exit in [KeyCode::Char('t'), KeyCode::Enter] {
                let (mut view, path) = open_ready("source-focus-roundtrip", "rs", &text, None);
                view.wait_for_outline();
                view.resize(width, 30);
                if shown {
                    focus_tree(&mut view);
                    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
                }
                view.point = 15;
                view.top = 8;
                let origin = view.current_mark();
                let header = view.header_segments(Instant::now());
                assert!(!header.is_empty());
                if !view.companion().is_some_and(|tree| tree.shown) {
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                    assert_eq!(view.tree_focused(), width < 100);
                }
                if !view.tree_focused() {
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                }
                window::synchronize_companion(&mut view);
                assert_eq!(view.header_segments(Instant::now()), header);
                assert_eq!((view.point, view.top), (15, 8));
                key(&mut view, exit, KeyModifiers::NONE);
                assert_eq!((view.point, view.top), (15, 8));
                assert_eq!(view.current_mark(), origin);
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                assert!(view.tree_focused());
                key(&mut view, KeyCode::Down, KeyModifiers::NONE);
                window::synchronize_companion(&mut view);
                assert_eq!(view.point, view.outline[1].line);
                key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
                assert_eq!((view.point, view.top), (15, 8));
                std::fs::remove_file(path).unwrap();
            }
        }
    }
}

#[test]
fn source_companion_header_marks_focus_without_dimming_selected_lines() {
    use super::super::{
        current_line::cell_background,
        window::{self, CompanionView},
    };
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "companion-focus",
            "rs",
            "fn first() {\n // body\n}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(width, 30);
        focus_tree(&mut view);
        let mut frame = Canvas::new(width, 30);
        for focused in [true, false, true] {
            window::focus_companion(&mut view, focused, false);
            frame.begin_frame(width, 30);
            view.draw(&mut frame).unwrap();
            let layout = view.frame_layout();
            if let Some(tree) = layout.companion {
                assert_eq!(cell_background(&frame, tree.header.y, 1), faces::HEADER.bg);
                let header_attrs = frame.row(tree.header.y)[1].attrs;
                assert_eq!(header_attrs & pere_render::Face::BOLD != 0, focused);
                assert_eq!(header_attrs & pere_render::Face::DIM != 0, !focused);
                assert_eq!(
                    cell_background(&frame, tree.body.y + view.tree.cursor - view.tree.top, 1),
                    faces::SELECTED_LINE.bg
                );
                let row = view.visible.row_of(view.point).unwrap() - view.top;
                assert_eq!(
                    cell_background(&frame, layout.rects.body.y + row, layout.rects.body.x),
                    faces::SELECTED_LINE.bg
                );
            } else if focused {
                assert_eq!(frame.row_text(0).trim(), "Outline");
                assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
                assert_eq!(cell_background(&frame, 1, 1), faces::SELECTED_LINE.bg);
            }
        }
        view.pointer_window(Some(false));
        assert!(super::super::window::WindowPaint::companion_focused(&view));
        // Painting runs after pointer dispatch restores keyboard targeting.
        view.pointer_window(None);
        frame.begin_frame(width, 30);
        view.draw(&mut frame).unwrap();
        assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_picker_previews_preserve_companion_state_without_drawing_it() {
    use super::super::window::{self, CompanionView};
    use super::buffer::PickerPanel;
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "preview-companion",
            "rs",
            "fn first() {}\nfn second() {}\n",
            None,
        );
        view.resize(width, 30);
        view.wait_for_outline();
        focus_tree(&mut view);
        view.tree.cursor = 1;
        window::synchronize_companion(&mut view);
        let saved = (view.tree.cursor, view.tree.top, view.tree_lines.builds);
        view.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 10,
            current_line: true,
        }));
        let mut frame = Canvas::new(width, 30);
        for _ in 0..3 {
            window::synchronize_companion(&mut view);
            view.draw(&mut frame).unwrap();
        }
        assert!(!view.tree_focused());
        assert!(view.frame_layout().companion.is_none());
        assert_eq!(view.frame_layout().rects.body.width, width);
        assert_eq!(
            (view.tree.cursor, view.tree.top, view.tree_lines.builds),
            saved
        );
        assert!(view.tree.shown);
        view.set_picker(None);
        assert!(view.tree_focused());
        assert_eq!(view.frame_layout().companion.is_some(), width == 100);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_companion_focus_keys_open_accept_and_hide() {
    use super::super::window::CompanionView;
    for (width, height, immediate_focus) in [(100, 30, false), (54, 30, true)] {
        let (mut view, path) = open_ready(
            "source-toggle",
            "rs",
            "fn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(width, height);
        let before = (view.point, view.top);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        assert_eq!(view.tree_only(), immediate_focus);
        assert!(view.companion().unwrap().shown);
        for exit in [
            KeyCode::Char('t'),
            KeyCode::Enter,
            KeyCode::Char('q'),
            KeyCode::Char('-'),
        ] {
            if !view.companion().unwrap().shown {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                assert_eq!(view.tree_only(), immediate_focus);
            }
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            assert!(view.tree_only());
            assert!(!view.handle(Event::Key(KeyEvent::new(exit, KeyModifiers::NONE))));
            assert!(!view.tree_only());
            assert_eq!(
                view.companion().unwrap().shown,
                !matches!(exit, KeyCode::Char('q' | '-'))
            );
            assert_eq!((view.point, view.top), before);
        }
        focus_tree(&mut view);
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        let selected = view.point;
        assert_ne!(selected, before.0);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        assert!(view.companion().unwrap().shown);
        assert!(!view.tree_only());
        assert_eq!(view.point, selected);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_draw_clips_syntax_tree_chrome_and_search_at_shifted_origin() {
    use super::super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
    let (mut view, path) = open_ready(
        "shifted-window",
        "rs",
        &"fn unique() { let value = 123; }\n".repeat(40),
        None,
    );
    view.resize(40, 10);
    view.wait_until("typed syntax rows", |view| !view.typed_cache.is_empty());
    for tree in [false, true] {
        view.set_tree_only(tree);
        for searching in [false, true] {
            if searching {
                if tree {
                    view.start_tree_search(false);
                } else {
                    view.start_search(false);
                }
            }
            let request = view.frame_layout().panel;
            let mut layout = FrameLayout::in_rect(
                FrameId(2),
                WindowId::at(3),
                canvas::Rect {
                    x: 7,
                    y: 3,
                    width: 40,
                    height: 10,
                },
                PanelRequest {
                    active: request.prompt.height > 0,
                    rows: request.candidates.height,
                },
                usize::from(tree),
            );
            layout.tree = tree;
            let layout = layout.with_initial_header(
                view.initial_headerless_end(layout.rects.body.width),
                view.top,
            );
            let mut frame = Canvas::new(60, 18);
            for y in 0..18 {
                frame.text(y, 0, &"X".repeat(60), 60);
            }
            view.draw_in(&mut frame, layout, Instant::now()).unwrap();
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
                    .contains("shifted-window")
            );
            if searching {
                assert!(frame.row_text(layout.panel.prompt.y).contains("search"));
                key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
            }
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn warm_source_tree_redraw_does_not_allocate() {
    let rust: String = (0..60).map(|i| format!("fn case_{i}() {{}}\n")).collect();
    // Deep JSON keys whose qualified names the outline shortens.
    let json = include_str!("../../../tests/fixtures/outline/json-deep-keys.json");
    for (width, extension, source) in [
        (100, "rs", rust.as_str()),
        (54, "rs", rust.as_str()),
        (100, "json", json),
        (54, "json", json),
    ] {
        let (mut view, path) = open_ready("tree-alloc", extension, source, None);
        view.resize(width, 30);
        view.set_tree_only(true);
        let mut sweep = tree_redraw_sweep(width);
        sweep(&mut view);
        let (_, count) = crate::alloc_count::count_allocations(|| sweep(&mut view));
        assert_eq!(
            count, 0,
            "warm {extension} tree redraw allocated at {width}"
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_companion_fold_depth_hides_descendants_and_restores_them() {
    use super::super::{
        keymap::Command,
        window::{self, CompanionView},
    };
    let source =
        "fn root() {\n fn child() {\n  fn leaf() {}\n }\n fn sibling() {}\n}\nfn other() {}\n";
    for width in [100, 54] {
        let (mut view, path) = open_ready("tree-depth", "rs", source, None);
        view.resize(width, 30);
        window::focus_companion(&mut view, true, false);
        assert_eq!(view.tree_levels.len(), 5);
        for (command, count) in [
            (Command::FoldLevel(1), 2),
            (Command::FoldLevel(2), 4),
            (Command::FoldLevel(1), 2),
            (Command::FoldMoreLevels, 4),
            (Command::FoldFewerLevels, 2),
            (Command::FoldLevel(0), 5),
        ] {
            let selected: &mut dyn SelectedView = &mut view;
            assert!(selected.change_fold_depth(command).unwrap().is_none());
            assert!(view.folded.iter().all(|(_, value)| value == Fold::Subtree));
            window::reflect_contents_point(&mut view);
            assert!(view.tree_focused());
            assert_eq!(view.tree_levels.len(), count);
            for entry in 0..count {
                let node = view.tree_projection.node(entry).unwrap();
                assert!(view.visible.row_of(view.outline[node].line).is_some());
            }
        }
        view.set_child_folds(true);
        assert_eq!(view.tree_levels.len(), 4);
        view.set_child_folds(false);
        assert_eq!(view.tree_levels.len(), 5);
        view.set_fold(0, Some(true));
        assert_eq!(view.tree_levels.len(), 2);
        let mut canvas = Canvas::new(width, 30);
        view.draw(&mut canvas).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..5 {
                view.draw(&mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_depth_folds_nested_symbols_starting_on_the_same_line() {
    use super::super::keymap::Command;
    let source = "mod a { mod b {\n fn leaf() {\n  let x = 1;\n }\n} }\n";
    let (mut view, path) = open_ready("same-line-fold-depth", "rs", source, None);
    let a = view
        .outline
        .iter()
        .find(|symbol| symbol.name == "a")
        .unwrap();
    let b = view
        .outline
        .iter()
        .find(|symbol| symbol.name == "b")
        .unwrap();
    assert_eq!(a.line, b.line);
    let (a, b) = (fold_key(a), fold_key(b));
    assert_ne!(a, b);
    view.fold_depth(Command::FoldLevel(1));
    assert_eq!(view.folded.get(a), Some(Fold::Subtree));
    view.fold_depth(Command::FoldLevel(2));
    assert_eq!(view.folded.get(a), None);
    assert_eq!(view.folded.get(b), Some(Fold::Subtree));
    assert!(view.visible.row_of(2).is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn child_folds_outside_entries_cover_the_outline_at_both_widths() {
    use super::super::keymap::Command;
    let source = "use std::fmt;\n\nfn first() {\n    fn nested() {\n        let body = 1;\n    }\n}\n\n// gap\n\nfn second() {\n    let other_body = 2;\n}\n\n// trailing\n";
    for width in [100, 54] {
        let (mut view, path) = open_ready("outside-child-folds", "rs", source, Some(1));
        view.resize(width, 30);
        let every: Folds<_> = view
            .outline
            .iter()
            .enumerate()
            .filter(|(_, symbol)| symbol.end_line > symbol.line)
            .map(|(_, symbol)| fold_key(symbol))
            .collect();
        for line in [1, 8, 9, 10, 14, 15] {
            view.go_to(line);
            assert!(
                view.current_symbol_index()
                    .is_none_or(|index| view.outline[index].preamble)
            );
            assert!(view.named_input_command(Command::FoldChildren));
            assert_eq!(view.folded, every, "line {line}, width {width}");
            assert!(view.visible.row_of(5).is_none());
            assert!(view.visible.row_of(12).is_none());
            assert!(view.named_input_command(Command::UnfoldChildren));
            assert!(view.folded.is_empty());
            assert!(view.visible.row_of(5).is_some());
            assert!(view.visible.row_of(12).is_some());
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn named_fold_children_preserves_source_depth_and_zoom_scope_rules() {
    use super::super::keymap::Command;

    let source = "fn root() {\n    fn nested() {\n        fn leaf() {}\n    }\n\
                      fn branch() {\n        let value = 1;\n    }\n}\n\
                      fn top_leaf() {}\n";
    let (mut view, path) = open_ready("fold-children-depth", "rs", source, Some(1));
    let index = |view: &SourceView, label: &str| {
        view.outline
            .iter()
            .position(|symbol| symbol.label == label)
            .unwrap_or_else(|| panic!("missing {label}: {:?}", view.outline))
    };
    let (root, nested, leaf, branch, top_leaf) = (
        index(&view, "fn root"),
        index(&view, "fn nested"),
        index(&view, "fn leaf"),
        index(&view, "fn branch"),
        index(&view, "fn top_leaf"),
    );

    assert!(view.named_input_command(Command::FoldChildren));
    assert!(!view.folded.contains(&fold_key(&view.outline[root])));
    assert!(view.folded.contains(&fold_key(&view.outline[nested])));
    assert!(
        !view.folded.contains(&fold_key(&view.outline[leaf])),
        "single-line symbol is not foldable"
    );
    assert!(view.folded.contains(&fold_key(&view.outline[branch])));
    assert!(!view.folded.contains(&fold_key(&view.outline[top_leaf])));
    assert!(view.named_input_command(Command::UnfoldChildren));
    assert!(view.folded.is_empty());

    let leaf_line = view.buffer.outline[leaf].line;
    view.go_to(leaf_line);
    assert!(view.named_input_command(Command::FoldChildren));
    assert!(view.folded.is_empty());
    assert_eq!(view.echo_message.as_deref(), Some("No nested symbols"));

    let top_leaf_line = view.buffer.outline[top_leaf].line;
    view.go_to(top_leaf_line);
    view.narrow_to_subtree().unwrap();
    assert_eq!(view.zoom, Some(top_leaf));
    assert!(view.named_input_command(Command::FoldChildren));
    assert!(view.folded.is_empty());
    assert_eq!(view.zoom, Some(top_leaf));
    // Opening the narrowed leaf must preserve folds in other entries.
    view.folded
        .extend([root, nested, branch].map(|index| fold_key(&view.outline[index])));
    assert!(view.named_input_command(Command::UnfoldChildren));
    assert_eq!(
        view.folded,
        Folds::from([root, nested, branch].map(|index| fold_key(&view.outline[index])))
    );
    assert_eq!(view.zoom, Some(top_leaf));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_companion_rows_survive_folds_resize_and_hidden_bury() {
    use super::super::navigation::{Buffer, BufferList};
    let source = (0..120)
        .map(|i| format!("fn item_{i}() {{\n let value = {i};\n}}\n"))
        .collect::<String>();
    for width in [100, 54] {
        let (mut view, path) = open_ready("source-companion", "rs", &source, None);
        view.resize(width, 30);
        view.set_tree_only(true);
        view.draw(&mut Canvas::new(width, 30)).unwrap();
        assert_eq!(view.tree_lines.builds, view.tree_rows() * 2);
        assert!(view.tree_lines[100].is_empty());
        let before = view.tree_lines.builds;
        view.set_tree_only(false);
        view.set_fold(0, Some(true));
        view.resize(width - 5, 30);
        assert_eq!(view.tree_lines.builds, before);
        view.tree.cursor = 82;
        view.tree.top = 75;
        let mut buffers = BufferList::default();
        let key = (path.clone(), None);
        buffers.bury(key.clone(), Buffer::Source(Box::new(view)));
        let Buffer::Source(mut view) = buffers.take(&key).unwrap().split().1 else {
            panic!("source buffer");
        };
        assert!(!view.tree_only());
        assert_eq!((view.tree.cursor, view.tree.top), (82, 75));
        assert!(view.folded.contains(&fold_key(&view.outline[0])));
        assert_eq!(view.tree_lines.builds, before);
        // A fold at unchanged width reuses both cached marker variants.
        view.resize(width, 30);
        view.tree.cursor = 0;
        view.tree.top = 0;
        view.set_tree_only(true);
        view.draw(&mut Canvas::new(width, 30)).unwrap();
        assert_eq!(view.tree_lines.builds, before);
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_tree_rows_follow_folds_theme_and_outline() {
    let (mut view, path) = open_ready(
        "tree-cache",
        "rs",
        "fn outer() {\n fn inner() {}\n}\n",
        None,
    );
    view.set_tree_only(true);
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    assert!(!view.tree_lines[0].contains("▸"));
    view.set_fold(0, Some(true));
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    assert!(view.tree_lines[1].contains("▸"));
    view.set_fold(0, Some(false));
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    assert!(!view.tree_lines[0].contains("▸"));
    view.theme_generation = faces::generation().wrapping_sub(1);
    view.restyle();
    let builds = view.tree_lines.builds;
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    assert_eq!(
        view.tree_lines.builds, builds,
        "the active theme has not changed"
    );
    view.install_outline(prepare_outline(Vec::new(), view.total, view.major_mode));
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    assert!(view.tree_lines.is_empty());
    fs::remove_file(path).unwrap();
}

/// Hovering a link in a source buffer echoes its target as a transient
/// echo that the echo logger skips.
#[test]
fn a_hover_echo_in_a_rust_buffer_is_transient_and_stays_out_of_the_log() {
    let (mut view, _path) = open_ready(
        "hover-log",
        "rs",
        "// See [[file:o.org][label]] then x\nfn a() {}\n",
        None,
    );
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    let row = view.visible_links[0].row as u16;
    view.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 9,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    let (text, kind) = view.echo().expect("the hover echoes");
    assert_eq!(text, "file:o.org");
    assert_eq!(kind, EchoKind::Transient);
    let mut log = crate::tui::message_log::MessageLog::default();
    log.note_echo(text, kind);
    assert_eq!(log.entries().count(), 0, "a hover adds nothing to *log*");
    view.set_echo(Some("No nested symbols".to_owned().into()));
    let (text, kind) = view.echo().unwrap();
    log.note_echo(text, kind);
    assert_eq!(log.entries().count(), 1);
    view.clear_hover();
    assert_eq!(view.echo_message(), Some("No nested symbols"));
    assert!(view.hovered_link.is_none());
    view.update_hover(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 20,
        row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(view.echo_message(), Some("No nested symbols"));
    view.update_hover(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 9,
        row,
        modifiers: KeyModifiers::NONE,
    });
    view.set_echo(Some("Later notice".to_owned().into()));
    view.update_hover(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 20,
        row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(view.echo_message(), None);
}

#[test]
fn preview_worker_emits_only_requested_rows_and_no_idle_full_pass() {
    let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let setup = WorkerSetup {
        #[cfg(test)]
        parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        source: Arc::new(crate::resource::ResourceBytes::new(source.into_bytes())),
        line_starts: None,
        path: PathBuf::from("many.rs"),
        total: 1000,
        delta_rows: None,
        full_eligible: true,
        demand: HighlightDemand::Visible,
        typed_eligible: true,
        highlight: pere_syntax::prog::FUNDAMENTAL_MODE.highlight(),
        syntax: SyntaxColours::default(),
    };
    let offsets: Vec<_> = (0..12).collect();
    request_tx
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![0],
            visible: Some(vec![offsets.clone()]),
            full_pass: false,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
    match result_rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        HighlightResult::Chunk {
            chunk,
            visible,
            rows,
            typed,
            ..
        } => {
            assert_eq!(chunk, 0);
            assert_eq!(visible, Some(offsets));
            let rows = rows.unwrap();
            assert!(rows[..12].iter().all(|row| !row.is_empty()));
            assert!(rows[12..].iter().all(String::is_empty));
            assert!(typed.unwrap().row(12).is_none());
        }
        _ => panic!("a preview started a full pass"),
    }
    drop(request_tx);
    worker.join().unwrap();
    assert_eq!(
        std::iter::from_fn(|| result_rx.recv().ok()).count(),
        0,
        "unexpected offscreen work"
    );
}

/// Rust source inside one block comment, so rows parsed without the
/// opening line look like code and exact rows are comment-coloured.
fn commented_source(lines: usize) -> String {
    let mut source = String::from("/*\n");
    source.extend((1..lines - 1).map(|i| format!("fn f{i}() {{}}\n")));
    source.push_str("*/\n");
    source
}

/// The rows of line `line` (1-based) of `source` a viewport-only worker
/// for `name` sends, in order, each marked approximate or not.
/// A viewport-demand worker setup for `source` named `name`.
fn worker_setup(source: &str, name: &str) -> WorkerSetup {
    let total = source.lines().count();
    WorkerSetup {
        #[cfg(test)]
        parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        source: Arc::new(crate::resource::ResourceBytes::new(
            source.as_bytes().to_vec(),
        )),
        line_starts: None,
        path: PathBuf::from(name),
        total,
        delta_rows: None,
        full_eligible: false,
        demand: HighlightDemand::Visible,
        typed_eligible: true,
        highlight: crate::mode::mode_for(Path::new(name)).highlight(),
        syntax: SyntaxColours::default(),
    }
}

/// A mode on the shared tree colours keeps Python's policy (no full pass,
/// no typed rows, unlike Rust), names its grammar, and sends far rows with
/// the source text.
fn assert_shared_tree_colours(
    name: &str,
    mode: &'static pere_core::mode::MajorMode,
    language: tree_sitter::Language,
    source: &str,
    line: usize,
    text: &str,
) {
    let setup = worker_setup(source, name);
    assert_eq!(crate::mode::mode_for(Path::new(name)), mode);
    assert!(!setup.highlight.full_pass());
    assert!(!setup.highlight.typed_rows());
    let rust = crate::mode::mode_for(Path::new("fixture.rs")).highlight();
    assert!(rust.full_pass());
    assert!(rust.typed_rows());
    let colour = whole_parse(&setup)
        .unwrap_or_else(|| panic!("{} supplies the shared tree colour capability", mode.label));
    assert_eq!(colour.grammar.language(), language);
    let rows = far_rows(name, source, line);
    assert!(
        rows.iter()
            .all(|(_, row)| pere_text::strip_ansi(row) == text)
    );
}

#[test]
fn python_mode_uses_shared_tree_colours_without_changing_its_policy() {
    assert_shared_tree_colours(
        "fixture.py",
        &pere_lang::modes::PYTHON_MODE,
        tree_sitter_python::LANGUAGE.into(),
        "@decorator\nclass Café:\n    def answer(self) -> int:\n        return len('value')\n",
        2,
        "class Café:",
    );
}

#[test]
fn go_mode_uses_shared_tree_colours_without_changing_its_policy() {
    assert_shared_tree_colours(
        "fixture.go",
        &pere_lang::modes::GO_MODE,
        tree_sitter_go::LANGUAGE.into(),
        "package main\n\nfunc (r *Récepteur) Método() int {\n\treturn len(`value`)\n}\n",
        3,
        "func (r *Récepteur) Método() int {",
    );
}

fn far_rows(name: &str, source: &str, line: usize) -> Vec<(bool, String)> {
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let setup = worker_setup(source, name);
    let chunk = (line - 1) / CHUNK;
    let offset = (line - 1) % CHUNK;
    // A tree-sitter mode's exact rows wait for its whole parse, which
    // the outline job makes in a view.
    let mut whole = whole_parse(&setup).map(|colour| {
        let starts = crate::resource::line_starts(source.as_bytes());
        let mut runs = None;
        highlight::parse_whole(
            colour,
            crate::mode::mode_for(Path::new(name)),
            source.as_bytes(),
            &starts,
            None,
            &mut |built| runs = built,
            &WorkerPermit::for_test(),
        )
        .unwrap();
        Arc::new(runs.unwrap())
    });
    request_tx
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![chunk],
            visible: Some(vec![vec![offset]]),
            full_pass: false,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
    let mut received = Vec::new();
    for _ in 0..2 {
        match result_rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            HighlightResult::Chunk {
                chunk: got,
                rows,
                approximate,
                ..
            } => {
                assert_eq!(got, chunk);
                received.push((approximate, rows.unwrap()[offset].clone()));
            }
            HighlightResult::FullComplete(..) => panic!("viewport demand started a full pass"),
        }
        if let Some(runs) = whole.take() {
            request_tx.send(WorkerInput::Colours(Some(runs))).unwrap();
        }
    }
    drop(request_tx);
    worker.join().unwrap();
    assert!(
        received[0].0,
        "the far chunk did not get approximate rows first"
    );
    assert!(
        !received[1].0,
        "exact rows did not follow the approximate ones"
    );
    received
}

#[test]
fn far_rows_arrive_approximate_then_exact() {
    // C has no tree-sitter colouring: syntect's lookback starts inside
    // the comment, so its approximate row is coloured as code.
    let source = commented_source(3000);
    let exact =
        highlight::highlight_lines(source.as_bytes(), Path::new("far.c"), 2900, 2900, false)
            .unwrap()
            .rows;
    let received = far_rows("far.c", &source, 2900);
    assert_eq!(pere_text::strip_ansi(&received[0].1), "fn f2899() {}");
    assert_ne!(
        received[0].1, received[1].1,
        "the comment context changed nothing"
    );
    assert_eq!(received[1].1, exact[0]);
}

#[test]
fn tree_sitter_far_rows_arrive_from_the_window_parse_then_exact() {
    // A comment opened 320 lines above the row closes below it: the
    // window parse grows past its opening, so the approximate row is
    // already comment-coloured, and the exact row replaces it.
    let source = highlight::comment_closing_in_chunk();
    let line = 2820;
    let exact =
        highlight::highlight_lines(source.as_bytes(), Path::new("far.rs"), line, line, false)
            .unwrap()
            .rows;
    let received = far_rows("far.rs", &source, line);
    assert_eq!(pere_text::strip_ansi(&received[0].1), "fn f2819() {}");
    assert_eq!(
        received[0].1, exact[0],
        "the window parse missed the comment"
    );
    assert_eq!(received[1].1, exact[0]);
}

#[test]
fn a_tree_sitter_viewport_gets_only_its_rows_until_it_asks_for_more() {
    // A preview's demand (visible rows, no whole parse coming): the
    // worker answers only the rows asked for, parsing nothing for the
    // rest of the chunk, and a scrolled viewport's new rows later.
    let source: String = (0..600).map(|i| format!("fn item{i}() {{}}\n")).collect();
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let setup = worker_setup(&source, "viewport.rs");
    let demand = |rows: std::ops::Range<usize>| {
        WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![0],
            visible: Some(vec![rows.collect()]),
            full_pass: false,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        })
    };
    request_tx.send(demand(0..20)).unwrap();
    let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
    let next = || match result_rx.recv_timeout(Duration::from_secs(30)).unwrap() {
        HighlightResult::Chunk {
            chunk,
            visible,
            rows,
            approximate,
            ..
        } => (chunk, visible, rows.unwrap(), approximate),
        HighlightResult::FullComplete(..) => panic!("a preview started a full pass"),
    };
    let (chunk, visible, rows, approximate) = next();
    assert_eq!((chunk, approximate), (0, true));
    assert_eq!(visible, Some((0..20).collect()));
    assert!(rows[..20].iter().all(|row| row.contains("\x1b[")));
    assert!(rows[20..].iter().all(String::is_empty));
    assert!(
        result_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "rows nobody asked for"
    );
    // The same rows again cost nothing; scrolled rows come alone.
    request_tx.send(demand(0..20)).unwrap();
    request_tx.send(demand(10..30)).unwrap();
    let (_, visible, scrolled, _) = next();
    assert_eq!(visible, Some((10..30).collect()));
    assert_eq!(scrolled[10..20], rows[10..20]);
    assert!(scrolled[20..30].iter().all(|row| row.contains("\x1b[")));
    drop(request_tx);
    worker.join().unwrap();
}

#[test]
fn approximate_rows_draw_but_stay_requested_until_exact_rows() {
    let source: String = (0..600).map(|i| format!("fn item{i}() {{}}\n")).collect();
    let (mut view, path) = open_ready("approximate-rows", "rs", &source, None);
    // Force the real worker to cache chunk 3 first, then make both scripted
    // chunks uncached so their approximate rows can be admitted.
    view.wait_until("exact rows", |view| view.row_exact(3 * CHUNK + 1));
    for chunk in [2, 3] {
        view.cache.remove(&chunk);
        view.partial.remove(&chunk);
    }
    let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = receive;
    let epoch = view.highlight_epoch;
    let theme = view.worker_setup.syntax;
    let result =
        |chunk, text: &str, visible: Option<Vec<usize>>, approximate| HighlightResult::Chunk {
            epoch,
            chunk,
            visible,
            rows: Ok(Arc::new(vec![text.to_owned(); CHUNK])),
            typed: None,
            syntax: theme,
            approximate,
        };
    let line = 2 * CHUNK + 1;
    view.pending.insert(2);
    let paint = view.paint_revision;
    send.send(result(2, "approximate", None, true)).unwrap();
    view.source_dirty |= SOURCE_RESULTS_DIRTY;
    view.poll();
    assert_eq!(view.paint_revision, paint, "offscreen approximate rows");
    assert!(view.row_styled(line), "approximate rows are drawable");
    assert!(!view.row_exact(line));
    assert!(view.pending.contains(&2), "exact rows are still requested");
    assert!(view.waiting());

    send.send(result(2, "exact", Some(vec![0]), false)).unwrap();
    view.source_dirty |= SOURCE_RESULTS_DIRTY;
    view.poll();
    assert_eq!(view.paint_revision, paint, "offscreen exact replacement");
    assert!(view.approximate.is_empty());
    assert!(view.row_exact(line));
    assert!(
        !view.row_styled(line + 1),
        "uncovered approximate rows reset"
    );
    assert_eq!(view.cache[&2][0], "exact");

    send.send(result(2, "late", None, true)).unwrap();
    view.source_dirty |= SOURCE_RESULTS_DIRTY;
    view.poll();
    assert_eq!(
        view.cache[&2][0], "exact",
        "approximate rows replaced exact ones"
    );
    assert!(view.approximate.is_empty());

    send.send(result(3, "approximate", None, true)).unwrap();
    view.source_dirty |= SOURCE_RESULTS_DIRTY;
    view.poll();
    assert!(view.approximate.contains(&3));
    drop(send);
    view.source_dirty |= SOURCE_RESULTS_DIRTY;
    view.poll();
    assert!(
        view.approximate.is_empty(),
        "a stopped worker leaves nothing requested"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_far_first_view_replaces_approximate_rows_with_exact_ones() {
    let source = commented_source(3000);
    let exact =
        highlight::highlight_lines(source.as_bytes(), Path::new("far.rs"), 2900, 2900, false)
            .unwrap()
            .rows;
    let (mut view, path) = open_ready("far-approximate", "rs", &source, Some(2900));
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    view.wait_until("exact rows", |view| {
        view.approximate.is_empty() && !view.waiting()
    });
    let chunk = 2899 / CHUNK;
    assert_eq!(view.cache[&chunk][2899 % CHUNK], exact[0]);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn preview_partial_cache_expands_and_acceptance_restores_full_highlighting() {
    use buffer::{PickerPanel, StyledRows};
    // Syntect's exact visible rows: Emacs Lisp has the full pass too.
    let source: String = (0..400)
        .map(|i| format!("(defun item{i} () nil)\n"))
        .collect();
    let (path, link) = temp_source("preview-demand", "el", &source);
    let mut view = SourceView::open_in_window(
        &link,
        crate::mode::mode_for(&path),
        100,
        30,
        Some(buffer::PickerRows {
            contents_only: true,
            rows: 15,
            current_line: false,
        }),
    )
    .unwrap();
    assert!(
        !view.request.outline_started(),
        "preview deferred its outline"
    );
    assert!(
        !view.request.outline_started(),
        "no outline worker during preview"
    );
    view.wait_until("preview rows", |view| view.first_viewport_ready());
    assert!(!view.outline_ready);
    assert!(view.outline.is_empty());
    assert_eq!(view.tree_lines.builds, 0);
    let height = view.viewport();
    assert!(!view.full_pending);
    assert!(!view.fully_cached);
    assert_eq!(view.cache.len(), 1);
    assert_eq!(
        view.partial[&0].iter().filter(|ready| **ready).count(),
        height
    );
    assert!(!view.row_styled(height + 1));
    view.set_picker(Some(buffer::PickerRows {
        contents_only: true,
        rows: 10,
        current_line: false,
    }));
    view.wait_until("expanded preview rows", |view| view.first_viewport_ready());
    assert_eq!(
        view.partial[&0].iter().filter(|ready| **ready).count(),
        view.viewport()
    );
    assert!(view.visible_rows_styled());
    let mut frame = Canvas::new(100, 30);
    view.draw(&mut frame).unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..10 {
            assert!(view.visible_rows_styled());
            view.draw(&mut frame).unwrap();
        }
    });
    assert_eq!(allocations, 0, "warm preview redraw allocated");
    // Moving past this preview joins it for the kept-candidate cache.
    let (rest, parts) = super::super::navigation::PreviewedBuffer::split(
        (path.clone(), None),
        super::super::buffer_store::Provider::provisional(
            (path.clone(), None).into(),
            super::super::navigation::Buffer::Source(Box::new(view)),
        ),
    );
    let (_, candidate) = rest
        .join(parts)
        .unwrap_or_else(|_| panic!("matching preview parts"));
    let super::super::navigation::Buffer::Source(candidate) = candidate.split().1 else {
        panic!("source preview changed provider");
    };
    view = *candidate;
    assert!(!view.request.outline_started());
    assert!(
        !view.request.outline_started(),
        "kept preview must not start outline work"
    );
    view.set_picker(None);
    assert!(view.request.outline_started());
    assert!(view.request.outline_started());
    view.wait_for_outline();
    assert!(!view.outline.is_empty());
    view.wait_until("accepted full cache", |view| view.fully_cached);
    assert!(view.partial.is_empty());
    assert!(view.row_styled(400));
    view.suspend_highlighting();
    view.set_picker(Some(buffer::PickerRows {
        contents_only: true,
        rows: 15,
        current_line: false,
    }));
    view.resume_highlighting();
    view.wait_until("buried preview rows", |view| view.first_viewport_ready());
    assert!(!view.full_pending);
    assert_eq!(
        view.partial[&0].iter().filter(|ready| **ready).count(),
        view.viewport()
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn a_tree_sitter_preview_parses_whole_only_once_accepted() {
    use buffer::PickerPanel;
    let source: String = (0..400).map(|i| format!("fn item{i}() {{}}\n")).collect();
    let (path, link) = temp_source("preview-whole", "rs", &source);
    let mut view = SourceView::open_in_window(
        &link,
        crate::mode::mode_for(&path),
        100,
        30,
        Some(buffer::PickerRows {
            contents_only: true,
            rows: 15,
            current_line: false,
        }),
    )
    .unwrap();
    assert!(!view.request.outline_started(), "a preview parsed whole");
    view.wait_until("preview rows", |view| view.first_viewport_ready());
    assert!(
        view.approximate.contains(&0),
        "preview rows were not provisional"
    );
    assert!(!view.row_exact(1));
    assert!(!view.request.outline_started(), "whole parse is deferred");
    assert!(view.pending.contains(&0), "exact colour remains requested");
    assert!(view.waiting(), "exact refinement keeps background pending");
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!view.waiting_with_provisional(true));
        }
    });
    assert_eq!(allocations, 0, "provisional readiness allocates nothing");
    // An arriving refinement invalidates a previously retained ready proof.
    let publication = view.gate_syntax_publication_for_test();
    drop(publication);
    view.request.wait_fixture_idle(|| {});
    assert!(view.waiting_with_provisional(true));
    view.poll();
    assert!(view.row_exact(1), "the refinement is adopted");
    view.set_picker(None);
    assert!(view.request.outline_started());
    view.wait_for_outline();
    assert!(!view.outline.is_empty());
    view.wait_until("accepted full cache", |view| view.fully_cached);
    assert!(view.approximate.is_empty());
    assert!(view.row_exact(1) && view.row_exact(400));
    fs::remove_file(path).unwrap();
}

#[test]
fn source_motion_is_stable_across_outline_publication() {
    let run = |path: &Path, release_step: usize, width| {
        let link = file_link(path.to_path_buf());
        let mut view = SourceView::open_in_window(
            &link,
            crate::mode::mode_for(path),
            width,
            30,
            Some(buffer::PickerRows {
                contents_only: true,
                rows: 30,
                current_line: false,
            }),
        )
        .unwrap();
        view.external_picker_rows = None;
        view.go_to(view.total / 2);
        view.wait_until("provisional rows", |v| v.first_viewport_ready());
        let mut frame = Canvas::new(width, 30);
        let mut trace = Vec::new();
        for step in 0..120 {
            if step == release_step {
                view.start_outline();
                view.wait_for_outline();
                view.wait_until("exact rows", |v| v.row_exact(v.point));
            }
            let code = if step < 40 {
                KeyCode::Down
            } else if step < 80 {
                KeyCode::PageDown
            } else {
                KeyCode::Up
            };
            view.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
            view.poll();
            view.draw(&mut frame).unwrap();
            let content_top = view.frame_layout().content_top(view.top);
            let layout = view.frame_layout();
            let body = (layout.rects.body.y..layout.rects.body.y + layout.rects.body.height)
                .map(|row| frame.row_text(row))
                .collect::<Vec<_>>();
            trace.push((
                (
                    view.point,
                    view.point_part,
                    view.point_column,
                    view.point_position
                        .as_ref()
                        .map(|p| (p.byte(), p.affinity())),
                    view.horizontal_offset,
                    view.visible
                        .line_at(content_top)
                        .map(|line| (line, view.visible.part_at(content_top))),
                ),
                view.top,
                content_top.saturating_sub(view.top),
                body,
            ));
        }
        trace
    };
    for (extension, source) in [
        ("py", include_str!("../../../scripts/bench_ab.py")),
        ("rs", include_str!("../source_view.rs")),
    ] {
        let path = std::env::temp_dir().join(format!(
            "pere-motion-publication-{}.{}",
            std::process::id(),
            extension
        ));
        fs::write(&path, source).unwrap();
        for width in [100, 54] {
            let before = run(&path, 0, width);
            let during = run(&path, 60, width);
            let after = run(&path, usize::MAX, width);
            for (label, other) in [("during", during), ("after", after)] {
                for (step, (a, b)) in before.iter().zip(&other).enumerate() {
                    assert_eq!(
                        (a.0.0, a.0.1, a.0.2, a.0.3, a.0.4),
                        (b.0.0, b.0.1, b.0.2, b.0.3, b.0.4),
                        "{extension} width {width} {label} step {step}"
                    );
                    if a.2 == b.2 {
                        assert_eq!(
                            a.3, b.3,
                            "{extension} width {width} {label} step {step}: displayed body with same header"
                        );
                    }
                }
            }
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_preview_projects_only_its_viewport_until_accepted() {
    use buffer::PickerPanel;
    // Wrapped comment lines; one file below and one above the size at
    // which an open reflows on a worker.
    for (lines, name) in [(400, "small"), (3000, "large")] {
        let source: String = (0..lines)
            .map(|i| format!("// line {i:04} {}\n", "word ".repeat(20)))
            .collect();
        let (path, link) = temp_source(&format!("preview-window-{name}"), "rs", &source);
        for width in [100, 54] {
            let mut view = SourceView::open_in_window(
                &link,
                crate::mode::mode_for(&path),
                width,
                30,
                Some(buffer::PickerRows {
                    contents_only: true,
                    rows: 10,
                    current_line: false,
                }),
            )
            .unwrap();
            // Only lines around the viewport are laid out, with no
            // complete projection on any thread.
            let window = view.projection_window.clone().expect("windowed preview");
            assert!(view.projection_job.is_none(), "{name} {width}");
            assert!(window.len() < 4 * view.viewport(), "{window:?}");
            view.wait_until("preview rows", |view| view.first_viewport_ready());
            assert!(view.projection_job.is_none());
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            let windowed = canvas.text_rows();
            assert!(
                windowed.iter().any(|row| row.contains("// line 0000 word")),
                "{windowed:#?}"
            );
            // The same preview with every line projected draws the same text.
            let key = projection::Key {
                width: view.projection_request_width,
                theme: faces::generation(),
                wrapped: view.projection_wrapped,
                options: view.projection_options,
            };
            view.prepare_complete_projection(key);
            view.wait_until("complete projection", |view| {
                view.projection_job.is_none() && view.projection_window.is_none()
            });
            view.wait_until("complete rows", |view| view.first_viewport_ready());
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            assert_eq!(canvas.text_rows(), windowed, "{name} {width}");

            // A fresh preview scrolled past its window lays out a new
            // window there, still without a complete projection.
            let mut view = SourceView::open_in_window(
                &link,
                crate::mode::mode_for(&path),
                width,
                30,
                Some(buffer::PickerRows {
                    contents_only: true,
                    rows: 10,
                    current_line: false,
                }),
            )
            .unwrap();
            view.top = lines / 2;
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            let moved = view.projection_window.clone().expect("moved window");
            assert!(moved.start > window.end, "{moved:?} after {window:?}");
            assert!(view.projection_job.is_none());
            assert!(view.projection_covers_viewport());
            // Leaving the picker projects every line.
            view.set_picker(None);
            view.wait_until("accepted projection", |view| {
                view.projection_job.is_none() && view.projection_window.is_none()
            });
            assert_eq!(view.projection_counts.len(), lines);
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn ordinary_source_returns_keep_prefetch_without_restarting_the_full_pass() {
    use super::super::buffer::PickerPanel;
    use std::sync::atomic::Ordering;
    let source: String = (0..600)
        .map(|row| format!("fn item_{row:03}() {{}}\n"))
        .collect();
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            &format!("ordinary-return-demand-{width}"),
            "rs",
            &source,
            None,
        );
        view.resize(width, 24);
        view.wait_until("initial full syntax cache", |view| view.fully_cached);
        assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
        let worker = view.highlight_worker_token();
        let parsed = view.worker_setup.parsed_lines.clone();
        for _ in 0..3 {
            // The viewport stays in chunk zero, while its existing bounded
            // ahead prefetch reaches chunk one.
            let top = CHUNK - view.viewport() - 4;
            view.go_to(top + 1);
            view.top = top;
            view.suspend_highlighting();
            assert!(view.cache.is_empty());
            let before = parsed.load(Ordering::Relaxed);
            assert!(view.resume_highlighting());
            assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
            assert!(!view.full_pending);
            // Placement can repeat this call without an actual preview
            // acceptance; it must preserve the resumed demand policy.
            view.set_picker(None);
            assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
            view.wait_until("returned visible and nearby rows", |view| {
                view.pending.is_empty() && view.first_viewport_ready()
            });
            assert!(view.cache.contains_key(&0));
            assert!(view.cache.contains_key(&1), "ahead prefetch is retained");
            assert_eq!(view.cache.len(), 2, "offscreen file tail stays unrequested");
            assert!(!view.fully_cached && !view.full_pending);
            assert!(parsed.load(Ordering::Relaxed) - before <= 3 * CHUNK);
            assert_eq!(worker.strong_count(), 2, "the same parked worker resumes");
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    view.request_visible();
                    view.poll();
                }
            });
            assert_eq!(allocations, 0, "warm nearby demand and idle polling");
        }
        let themes = syntax_themes();
        faces::activate(&[&themes.themes["nord"]]);
        assert!(view.restyle());
        assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
        assert!(!view.full_pending);
        view.wait_until("returned rows in the new theme", |view| {
            view.pending.is_empty() && view.first_viewport_ready()
        });
        faces::activate(&[]);
        assert!(view.restyle());
        assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
        assert!(!view.full_pending);
        view.wait_until("returned rows in the default theme", |view| {
            view.pending.is_empty() && view.first_viewport_ready()
        });
        view.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 15,
            current_line: false,
        }));
        assert_eq!(view.worker_setup.demand, HighlightDemand::Visible);
        let attached = view.attached_view(width, 24);
        assert_eq!(attached.worker_setup.demand, HighlightDemand::FullCache);
        drop(attached);
        view.suspend_highlighting();
        assert_eq!(view.worker_setup.demand, HighlightDemand::Visible);
        view.set_picker(None);
        assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
        assert!(view.resume_highlighting());
        assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
        view.wait_until("explicit preview acceptance warms the full cache", |view| {
            view.fully_cached
        });
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn buried_distant_previews_reuse_checkpoints_on_the_same_parked_worker() {
    use std::sync::atomic::Ordering;
    // Syntect's checkpoints: Emacs Lisp, as Rust has no syntect parse.
    let source = (0..6000)
        .map(|i| format!(";; row {i:0128}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("parked-checkpoints", "el", &source, None);
    assert!(!view.worker_setup.full_eligible);
    view.jump_to(5000);
    // Approximate rows come first; the checkpoints belong to the exact pass.
    view.wait_until("distant rows", |view| {
        view.first_viewport_ready() && view.approximate.is_empty()
    });
    let parsed = Arc::clone(&view.worker_setup.parsed_lines);
    let worker = view.highlight_worker_token();
    let before = parsed.load(Ordering::Relaxed);
    assert!(before >= 5000);
    let themes = syntax_themes();
    for theme in [None, themes.themes["nord"].settings.syntax_theme] {
        view.suspend_highlighting();
        view.worker_setup.syntax = SyntaxColours {
            theme,
            ..SyntaxColours::default()
        };
        assert!(view.cache.is_empty());
        assert!(view.typed_cache.is_empty());
        assert_eq!(worker.strong_count(), 2, "buffer retains its parked worker");
        buffer::PickerPanel::set_picker(
            &mut view,
            Some(buffer::PickerRows {
                rows: 15,
                contents_only: true,
                current_line: false,
            }),
        );
        view.resume_highlighting();
        view.wait_until("reused distant preview", |view| {
            view.first_viewport_ready() && view.approximate.is_empty()
        });
        assert!(!view.full_pending);
    }
    assert!(
        parsed.load(Ordering::Relaxed) - before <= 4 * CHUNK,
        "returning previews must parse nearby context, not the preceding 5000 lines"
    );
    drop(view);
    let deadline = Instant::now() + Duration::from_secs(10);
    while worker.strong_count() != 0 {
        assert!(
            Instant::now() < deadline,
            "dropping the buffer must release the worker"
        );
        thread::yield_now();
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn burial_discards_queued_rows_and_full_pass_completion() {
    let (mut view, path) = open_ready("burial-results", "rs", "fn first() {}\n", None);
    let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = receive;
    send.send(HighlightResult::Chunk {
        epoch: view.highlight_epoch,
        chunk: 0,
        visible: None,
        rows: Ok(Arc::new(vec!["old row".to_owned()])),
        typed: None,
        syntax: view.worker_setup.syntax,
        approximate: false,
    })
    .unwrap();
    send.send(HighlightResult::FullComplete(
        Ok(()),
        view.worker_setup.syntax,
        view.highlight_epoch,
    ))
    .unwrap();
    view.suspend_highlighting();
    view.full_pending = true;
    view.poll();
    assert!(view.cache.is_empty());
    assert!(
        view.full_pending,
        "an old completion cannot finish a new pass"
    );
    assert!(view.error.is_none());
    fs::remove_file(path).unwrap();
}

#[test]
fn a_failed_full_pass_reports_once_and_goes_quiet() {
    let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let setup = WorkerSetup {
        #[cfg(test)]
        parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        source: Arc::new(crate::resource::ResourceBytes::new(source.into_bytes())),
        line_starts: None,
        path: PathBuf::from("many.rs"),
        total: 1000,
        delta_rows: None,
        full_eligible: true,
        demand: HighlightDemand::FullCache,
        typed_eligible: true,
        highlight: pere_syntax::prog::FUNDAMENTAL_MODE.highlight(),
        syntax: SyntaxColours::default(),
    };
    request_tx
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![0],
            visible: None,
            full_pass: true,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let worker = thread::spawn(move || {
        highlight::FAIL_AT_CHUNK.with(|chunk| chunk.set(Some(3)));
        highlight_worker(setup, request_rx, result_tx, None);
    });
    let mut messages = 0;
    let mut complete = None;
    while complete.is_none() {
        match result_rx.recv().unwrap() {
            HighlightResult::Chunk { .. } => messages += 1,
            HighlightResult::FullComplete(result, _, _) => complete = Some(result),
        }
        assert!(messages < 20, "the worker keeps resending a failed chunk");
    }
    assert!(complete.unwrap().is_err());
    // Nothing more arrives until the view asks again.
    assert!(result_rx.recv_timeout(Duration::from_millis(200)).is_err());
    request_tx
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![6, 1],
            visible: None,
            full_pass: true,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let mut answered = Vec::new();
    while answered.len() < 2 {
        if let HighlightResult::Chunk { chunk, .. } = result_rx.recv().unwrap() {
            answered.push(chunk);
        }
    }
    answered.sort_unstable();
    assert_eq!(answered, [1, 6]);
    assert!(result_rx.recv_timeout(Duration::from_millis(200)).is_err());
    drop(request_tx);
    worker.join().unwrap();
}

#[test]
fn leaving_the_symbol_tree_drops_its_search() {
    let (path, link) = temp_source("source-mode", "rs", "fn first() {}\nfn second() {}\n");
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    assert!(matches!(view.mode, SourceMode::Source));
    view.set_tree_only(true);
    view.start_tree_search(false);
    assert!(view.tree_search().is_some());
    // A header click leaves the tree while its search is open.
    view.set_tree_only(false);
    assert!(matches!(view.mode, SourceMode::Source));
    view.set_tree_only(true);
    assert!(view.tree_search().is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn partial_peer_demand_keeps_typed_rows_for_both_source_windows() {
    let source = (0..128)
        .map(|i| format!("fn symbol_{i}() {{ let value = {i}; }}\n"))
        .collect::<String>();
    let (path, link) = temp_source("partial-peer", "rs", source);
    let picker = Some(buffer::PickerRows {
        current_line: true,
        rows: 0,
        contents_only: true,
    });
    for (previous_rows, new_rows) in [(8, 5), (60, 5), (8, 12), (60, 12)] {
        let mut first = SourceView::open_in_window(
            &link,
            &pere_lang::modes::RUST_MODE,
            80,
            previous_rows,
            picker,
        )
        .unwrap();
        first.wait_until("first partial syntax", |view| view.first_viewport_ready());
        assert!(first.typed_cache[&0].row(0).is_some());
        let gate = first
            .request
            .gate_fixture_publication(HighlightResult::FullComplete(
                Ok(()),
                first.worker_setup.syntax,
                first.highlight_epoch,
            ));
        let (request_tx, result_rx) = first.buffer.service.attach();
        let mut second = SourceView::new_window(
            SourceWindowStart {
                buffer: first.buffer.clone(),
                point: 70,
                worker_setup: first.worker_setup.clone(),
                request_tx,
                result_rx,
                notice: None,
                worker_token: first.worker_token.clone(),
            },
            54,
            new_rows,
            picker,
            None,
        );
        second.project_rows(second.frame_layout().rects.body.width);
        second.place_source_jump();
        second.request_visible();
        second.poll();
        let mut generation = second.request.publication_generation();
        drop(gate);
        let mut allocations = 0;
        crate::test_fixtures::poll_until(
            || {
                let published = second.request.publication_generation();
                if published == generation {
                    return None;
                }
                generation = published;
                let (_, count) = crate::alloc_count::count_allocations(|| {
                    first.poll();
                    second.poll();
                });
                allocations += count;
                second.first_viewport_ready().then_some(())
            },
            "partial syntax readiness",
        );
        let (_, count) = crate::alloc_count::count_allocations(|| first.poll());
        allocations += count;
        assert!(
            allocations < 100,
            "partial adoption allocated {allocations} times"
        );
        assert!(
            Arc::ptr_eq(&first.cache[&0], &second.cache[&0]),
            "both windows must adopt the same ANSI rows without copying bytes"
        );
        assert!(
            Arc::ptr_eq(&first.typed_cache[&0], &second.typed_cache[&0]),
            "both windows must adopt the same typed runs"
        );
        assert!(!first.fully_cached && !second.fully_cached);
        for view in [&first, &second] {
            assert!(view.typed_cache[&0].row(0).is_some());
            assert!(view.typed_cache[&0].row(69).is_some());
        }
        drop(first);
        drop(second);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn managed_source_peer_preserves_facade_after_provider_eviction() {
    use crate::tui::navigation::{Buffer, Follow, Leave, Navigation, Opened};
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let source = "fn alpha() {\n    let first = 1;\n}\nfn beta() {\n    let needle = 2;\n}\nfn gamma() {\n    let last = 3;\n}\n";
    let (first, path) = open_ready("managed-peer-eviction", "rs", source, None);
    let link = file_link(path.clone());
    // Equal resource/mode does not identify the buffer's service, folds or marks.
    let independent = view_from_resource(
        &link,
        &pere_lang::modes::RUST_MODE,
        100,
        30,
        &first.buffer.resource,
    );
    assert!(!first.buffer.shares_authorities(&independent.buffer));
    drop(independent);
    let mut nav = Navigation::new(
        crate::tui::App::new("", &path, 100, 30),
        None,
        false,
        path.clone(),
    );
    nav.switch_buffer(
        (path.clone(), None),
        Buffer::Source(Box::new(first)),
        Leave::FORWARD,
    );
    let old_runtime = nav.primary.runtime.unwrap();
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Source(view) = &mut peer.view else {
        panic!("source peer");
    };
    let beta = view
        .outline
        .iter()
        .position(|symbol| symbol.name == "beta")
        .unwrap();
    view.zoom = Some(beta);
    view.rebuild_visibility(0);
    view.restore_external_mark(Mark::source(None, 5, 9, 1));
    view.tree.shown = true;
    view.tree.cursor = view.tree_projection.entry(beta);
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    let state = view.view_state();
    let point = view.mark();
    let tree = (
        view.tree.cursor,
        view.tree.top,
        view.tree.shown,
        view.tree.origin.clone(),
    );
    let other = path.with_extension("org");
    fs::write(&other, "* Other\nbody\n").unwrap();
    let other_app = crate::tui::App::new("* Other\nbody\n", &other, 100, 30);
    let other_document = other_app.buffer.prepared_document().clone();
    nav.switch_buffer(
        (other.clone(), None),
        Buffer::Document(Box::new(crate::tui::navigation::DocumentBuffer::new(
            other_app,
            other_document,
        ))),
        Leave::FORWARD,
    );
    drop(nav.buffers.take(&(path.clone(), None)));
    assert!(nav.store.validate(old_runtime).is_err());
    let Follow::Open(job) = nav.follow_source_link(link, 100, 30).unwrap() else {
        panic!("evicted source must prepare its surviving interpretation");
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let opened = loop {
        if let Some(result) = job.poll() {
            break result.unwrap();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "source resume completed"
        );
        std::thread::yield_now();
    };
    let Opened::Source(provider, _) = opened else {
        panic!("source result");
    };
    nav.finish_source_open(provider);
    assert_ne!(nav.primary.runtime.unwrap(), old_runtime);
    assert!(nav.store.validate(old_runtime).is_err());
    assert!(nav.source_view.as_ref().unwrap().zoom.is_none());
    let new_runtime = nav.primary.runtime;
    let peer = nav.attached_window_mut(reference).unwrap();
    assert_eq!(peer.state.runtime, new_runtime);
    let Buffer::Source(view) = &peer.view else {
        panic!("surviving source peer");
    };
    assert_eq!(view.view_state(), state);
    assert_eq!(view.mark(), point);
    assert_eq!(view.search().unwrap().query, "needle");
    assert_eq!(
        (
            view.tree.cursor,
            view.tree.top,
            view.tree.shown,
            view.tree.origin.clone()
        ),
        tree
    );
    drop(nav);
    fs::remove_file(path).unwrap();
    fs::remove_file(other).unwrap();
}

#[test]
fn managed_source_peer_retains_its_mode_view_and_rebases_reload_window_state() {
    use crate::tui::navigation::{Buffer, Leave, Navigation, Visit};
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let source = "fn alpha() {\n    let first = 1;\n}\nfn beta() {\n    let needle = 2;\n}\nfn gamma() {\n    let last = 3;\n}\n";
    let (first, path) = open_ready("managed-peer-state", "rs", source, None);
    let mut nav = Navigation::new(
        crate::tui::App::new("", &path, 100, 30),
        None,
        false,
        path.clone(),
    );
    nav.switch_buffer(
        (path.clone(), None),
        Buffer::Source(Box::new(first)),
        Leave::FORWARD,
    );
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Source(view) = &mut peer.view else {
        panic!("source peer");
    };
    let beta = view
        .outline
        .iter()
        .position(|symbol| symbol.name == "beta")
        .unwrap();
    view.zoom = Some(beta);
    view.rebuild_visibility(0);
    view.restore_external_mark(Mark::source(None, 5, 9, 1));
    view.tree.shown = true;
    view.tree.cursor = view.tree_projection.entry(beta);
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    let state = view.view_state();
    let point = view.mark();
    let tree = (
        view.tree.cursor,
        view.tree.top,
        view.tree.shown,
        view.tree.origin.clone(),
    );
    for _ in 0..2 {
        let visit = nav.toggle_fundamental_mode(100, 30);
        nav.finish_visit_for_test(visit, 100, 30);
    }
    assert!(nav.source_view.as_ref().unwrap().zoom.is_none());
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Source(view) = &mut peer.view else {
        panic!("restored source peer");
    };
    assert_eq!(view.view_state(), state);
    assert_eq!(view.mark(), point);
    assert_eq!(view.search().unwrap().query, "needle");
    assert_eq!(
        (
            view.tree.cursor,
            view.tree.top,
            view.tree.shown,
            view.tree.origin.clone()
        ),
        tree
    );
    // A peer publishes a fold immediately before the primary captures its
    // reload state. Primary's local snapshot has not yet refreshed.
    view.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    view.wait_for_search_work();
    let gamma = view
        .outline
        .iter()
        .position(|symbol| symbol.name == "gamma")
        .unwrap();
    view.set_fold(gamma, Some(true));
    let unmatched = SourceFoldKey {
        byte: usize::MAX - 1,
        depth: 99,
    };
    view.folded.insert(unmatched);
    view.rebuild_visibility(0);
    let reload_point = view.mark();
    assert!(
        !nav.source_view
            .as_ref()
            .unwrap()
            .folded
            .contains(&fold_key(&nav.source_view.as_ref().unwrap().outline[gamma]))
    );
    fs::write(
        &path,
        format!("fn inserted() {{\n    let x = 0;\n}}\n{source}"),
    )
    .unwrap();
    let Some(Visit::Pending(pending)) = nav.reload(100, 30) else {
        panic!("reload");
    };
    let opened = pending.job.wait_result().unwrap();
    assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
    let visibility = nav.source_view.as_ref().unwrap().buffer.visibility.clone();
    let (_, canonical, _, _) = visibility.search_snapshot();
    assert!(!canonical.contains(&unmatched));
    let marks = nav.source_view.as_ref().unwrap().marks.clone();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Source(view) = &mut peer.view else {
        panic!("reloaded source peer");
    };
    assert_eq!(view.mark().source_line, reload_point.source_line + 3);
    assert_eq!(view.mark().source_column, reload_point.source_column);
    let beta = view
        .outline
        .iter()
        .position(|symbol| symbol.name == "beta")
        .unwrap();
    let gamma = view
        .outline
        .iter()
        .position(|symbol| symbol.name == "gamma")
        .unwrap();
    assert_eq!(view.zoom, Some(beta));
    assert!(view.search().is_none());
    assert!(view.tree.shown);
    let gamma_key = fold_key(&view.outline[gamma]);
    assert!(view.folded.contains(&gamma_key));
    assert!(canonical.contains(&gamma_key));
    assert!(!view.folded.contains(&unmatched));
    assert!(Arc::ptr_eq(&view.buffer.visibility, &visibility));
    assert_eq!(view.marks, marks);
    drop(nav);
    fs::remove_file(path).unwrap();
}

#[test]
fn attached_source_windows_share_worker_facts_but_keep_demand_and_projection() {
    let source: String = (0..600)
        .map(|i| format!("fn symbol_{i}() {{ let value = {i}; }}\n"))
        .collect();
    let (mut first, path) = open_ready("shared-worker", "rs", &source, None);
    first.wait_until("shared outline", |view| view.outline_ready);
    first.wait_until("shared full-cache readiness", |view| view.fully_cached);
    let mut second = first.attached_view(54, 12);
    assert!(Arc::ptr_eq(&first.buffer.resource, &second.buffer.resource));
    assert!(Arc::ptr_eq(&first.buffer.outline, &second.buffer.outline));
    assert!(Arc::ptr_eq(&first.worker_token, &second.worker_token));
    second.wait_until("shared cached readiness", |view| {
        view.first_viewport_ready()
    });
    assert!(Arc::ptr_eq(&first.cache[&0], &second.cache[&0]));
    second.wait_until("attached complete-cache replay", |view| view.fully_cached);
    assert!(second.error.is_none());
    assert_eq!(second.cache.len(), first.cache.len());
    second.land_on_link(500, None, None);
    // Either view can ingest; delivery/readiness belongs to the service.
    first.poll();
    second.wait_until("second independent demand", |view| {
        view.first_viewport_ready()
    });
    assert_eq!(second.point, 500);
    assert_ne!(first.point, second.point);
    assert_ne!(first.width, second.width);
    first.wait_until("first independent demand", |view| {
        view.first_viewport_ready()
    });
    let first_point = first.point;
    first.suspend_highlighting();
    second.land_on_link(300, None, None);
    second.wait_until("surviving active demand", |view| {
        view.first_viewport_ready()
    });
    assert_eq!(second.point, 300);
    assert_eq!(first.point, first_point);
    first.resume_highlighting();
    first.wait_until("resumed own epoch", |view| view.first_viewport_ready());
    assert_eq!(first.point, first_point);
    drop(first);
    second.land_on_link(550, None, None);
    second.wait_until("surviving window", |view| view.first_viewport_ready());
    assert_eq!(second.point, 550);
    drop(second);
    fs::remove_file(path).unwrap();
}

#[test]
fn attached_source_folds_merge_stale_edits_without_sharing_zoom() {
    let source = "fn alpha() {\n    let a = 1;\n}\nfn beta() {\n    let b = 2;\n}\n";
    let (mut first, path) = open_ready("shared-source-folds", "rs", source, None);
    first.wait_until("shared source symbols", |view| view.outline_ready);
    let mut stale = first.attached_view(54, 12);
    let alpha = first
        .buffer
        .outline
        .iter()
        .position(|s| s.label.contains("alpha"))
        .unwrap();
    let beta = first
        .buffer
        .outline
        .iter()
        .position(|s| s.label.contains("beta"))
        .unwrap();
    first.set_fold(alpha, Some(true));
    assert!(!buffer::SharedFreshness::shared_fresh(&stale));
    // A different edit before refreshing must not erase the first fold.
    stale.folded.insert(fold_key(&stale.outline[beta]));
    stale.rebuild_visibility(0);
    first.refresh_buffer_state();
    assert!(first.folded.contains(&fold_key(&first.outline[alpha])));
    assert!(first.folded.contains(&fold_key(&first.outline[beta])));
    assert_eq!(first.folded, stale.folded);
    assert!(first.visible.row_of(2).is_none());
    assert!(stale.visible.row_of(5).is_none());
    let marker = stale.fold_markers.iter().next().unwrap() as *const usize;
    stale.narrow_to_symbol(beta);
    assert!(first.zoom.is_none());
    assert_eq!(stale.zoom, Some(beta));
    assert_eq!(
        marker,
        stale.fold_markers.iter().next().unwrap() as *const usize
    );
    stale.widen_zoom();
    assert_eq!(
        marker,
        stale.fold_markers.iter().next().unwrap() as *const usize
    );
    assert!(stale.fold_markers.contains(&stale.outline[alpha].line));
    assert!(stale.fold_markers.contains(&stale.outline[beta].line));
    drop(first);
    stale.set_fold(beta, Some(false));
    assert!(!stale.folded.contains(&fold_key(&stale.outline[beta])));
    fs::remove_file(path).unwrap();
}

#[test]
fn attached_source_search_cancel_preserves_other_window_edits() {
    let source = "fn alpha() {\n    let needle = 1;\n}\nfn beta() {\n    let other = 2;\n}\n";
    let (mut first, path) = open_ready("shared-source-cancel", "rs", source, None);
    first.wait_until("shared symbols", |view| view.outline_ready);
    let alpha = first
        .buffer
        .outline
        .iter()
        .position(|s| s.label.contains("alpha"))
        .unwrap();
    let beta = first
        .buffer
        .outline
        .iter()
        .position(|s| s.label.contains("beta"))
        .unwrap();
    first.set_fold(alpha, Some(true));
    let mut second = first.attached_view(54, 12);
    first.start_search(false);
    first.search_mut().unwrap().query = "needle".to_owned();
    first.refresh_search();
    first.wait_for_search_work();
    assert!(!first.folded.contains(&fold_key(&first.outline[alpha])));
    second.refresh_buffer_state();
    second.set_fold(beta, Some(true));
    first.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    first.wait_for_search_work();
    assert!(first.folded.contains(&fold_key(&first.outline[alpha])));
    assert!(first.folded.contains(&fold_key(&first.outline[beta])));
    drop(first);
    drop(second);
    fs::remove_file(path).unwrap();
}

#[test]
fn one_poll_installs_a_bounded_number_of_results() {
    let source: String = (0..40_000).map(|i| format!("x{i} = {i}\n")).collect();
    let (path, link) = temp_source("bounded-poll", "py", &source);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = rx;
    for chunk in 0..MAX_RESULTS_PER_POLL * 2 + 1 {
        tx.send(HighlightResult::Chunk {
            epoch: 0,
            chunk,
            visible: None,
            rows: Ok(Arc::new(vec![String::new()])),
            typed: None,
            syntax: SyntaxColours::default(),
            approximate: false,
        })
        .unwrap();
    }
    view.poll();
    assert!(view.waiting(), "results left over keep the view polling");
    view.poll();
    view.poll();
    assert!(rx_is_empty(&view));
    std::fs::remove_file(path).unwrap();
}

fn rx_is_empty(view: &SourceView) -> bool {
    matches!(view.result.try_recv(), Err(mpsc::TryRecvError::Empty))
}

#[test]
fn worker_serves_requests_then_completes_the_full_pass() {
    let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    let setup = WorkerSetup {
        #[cfg(test)]
        parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        source: Arc::new(crate::resource::ResourceBytes::new(
            source.clone().into_bytes(),
        )),
        line_starts: None,
        path: PathBuf::from("many.rs"),
        total: 1000,
        delta_rows: None,
        full_eligible: true,
        demand: HighlightDemand::FullCache,
        typed_eligible: true,
        highlight: pere_syntax::prog::FUNDAMENTAL_MODE.highlight(),
        syntax: SyntaxColours::default(),
    };
    request_tx
        .send(WorkerInput::Demand(Request {
            epoch: 0,
            chunks: vec![6],
            visible: None,
            full_pass: true,
            syntax: SyntaxColours::default(),
            context: None,
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }))
        .unwrap();
    let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
    let mut rows = IndexMap::default();
    loop {
        match result_rx.recv().unwrap() {
            HighlightResult::Chunk {
                chunk,
                rows: got,
                typed,
                ..
            } => {
                assert!(typed.is_some());
                rows.insert(chunk, got.unwrap());
            }
            HighlightResult::FullComplete(result, _, _) => {
                result.unwrap();
                break;
            }
        }
    }
    assert_eq!(rows.len(), 8);
    let expected =
        highlight::highlight_lines(source.as_bytes(), Path::new("many.rs"), 1, 1000, false)
            .unwrap()
            .rows;
    let all: Vec<_> = (0..8)
        .flat_map(|chunk| rows[&chunk].iter().cloned())
        .collect();
    assert_eq!(all, expected);
    drop(request_tx);
    worker.join().unwrap();
}

/// A theme file whose `nord` names bat's Nord, whose `plain` sets a
/// face only, and whose `storage` sets the storage keywords' face.
fn syntax_themes() -> crate::tui::theme::FacesFile {
    let (file, problems) = crate::tui::theme::parse_faces_file(
        "[themes.nord]\nsyntax-theme = \"Nord\"\n\
             [themes.plain]\norg-tag = { fg = \"#123456\" }\n\
             [themes.storage]\nsyntax-keyword-storage = { fg = \"#ff0000\" }\n",
    );
    assert!(problems.is_empty(), "{problems:?}");
    file
}

fn wait_until_styled(view: &mut SourceView) {
    if !buffer::StyledRows::visible_rows_styled(view) {
        view.wait_until("the rows on screen", SourceView::first_viewport_ready);
    }
}

#[test]
fn a_change_of_syntax_theme_highlights_the_source_again() {
    let source = "fn main() { let answer = \"λ forty-two\"; }\n";
    let (path, link) = temp_source("source-syntax-theme", "rs", source);
    let themes = syntax_themes();
    faces::activate(&[]);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    wait_until_styled(&mut view);
    let default_row = view.cache[&0][0].clone();
    view.prepare_literal_line(1);
    assert_eq!(view.literal_lines.styled_len(), 1);
    let version = view.literal_versions[0];
    assert!(!view.restyle(), "nothing changed");

    // Faces alone: the highlighted rows stand.
    faces::activate(&[&themes.themes["plain"]]);
    assert!(!view.restyle());
    assert_eq!(view.cache[&0][0], default_row);

    // Another syntax theme: the rows go at once, so the window holds its
    // frame until they come back in the new colours.
    faces::activate(&[&themes.themes["nord"]]);
    assert!(view.restyle());
    assert_eq!(view.literal_lines.styled_len(), 0);
    assert_eq!(view.literal_versions[0], version + 1);
    assert!(!view.first_viewport_ready());
    wait_until_styled(&mut view);
    let nord_row = view.cache[&0][0].clone();
    assert_eq!(
        pere_text::strip_ansi(&nord_row),
        pere_text::strip_ansi(&default_row)
    );
    assert_ne!(nord_row, default_row);
    let nord = themes.themes["nord"].settings.syntax_theme;
    let mut expected = highlight::TreeHighlighter::new(
        source.as_bytes(),
        None,
        &pere_lang::modes::RUST_COLOUR,
        SyntaxColours {
            theme: nord,
            faces: faces::SyntaxFaces::default(),
        },
        false,
    );
    assert_eq!(expected.rows(0, false).unwrap().rows[0], nord_row);

    // A syntax face over the syntax theme: the rows go again, and only
    // the storage keywords change colour.
    faces::activate(&[&themes.themes["nord"], &themes.themes["storage"]]);
    assert!(view.restyle());
    wait_until_styled(&mut view);
    let storage_row = view.cache[&0][0].clone();
    assert!(
        storage_row.starts_with("\x1b[38;2;255;0;0mfn"),
        "{storage_row:?}"
    );
    assert!(storage_row.contains("\x1b[38;2;255;0;0mlet"));
    assert_eq!(
        storage_row.replace("38;2;255;0;0m", "38;2;129;161;193m"),
        nord_row
    );

    // Back to bat's default.
    faces::activate(&[]);
    assert!(view.restyle());
    wait_until_styled(&mut view);
    assert_eq!(view.cache[&0][0], default_row);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn syntax_faces_leave_syntect_sources_alone() {
    let (path, link) = temp_source("source-syntax-faces", "el", "(defun main () 'forty-two)\n");
    faces::activate(&[]);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    wait_until_styled(&mut view);
    let row = view.cache[&0][0].clone();
    faces::activate(&[&syntax_themes().themes["storage"]]);
    assert!(!view.restyle(), "a syntax face restyled a syntect source");
    assert_eq!(view.cache[&0][0], row);
    faces::activate(&[]);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn results_in_colours_the_view_has_left_are_dropped() {
    let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let (path, link) = temp_source("source-stale-theme", "rs", &source);
    let themes = syntax_themes();
    faces::activate(&[]);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = rx;
    faces::activate(&[&themes.themes["nord"]]);
    assert!(view.restyle());
    assert!(view.full_pending);
    let nord = themes.themes["nord"].settings.syntax_theme;
    for (rows, syntax) in [("old colours", None), ("new colours", nord)] {
        tx.send(HighlightResult::Chunk {
            epoch: 0,
            chunk: 0,
            visible: None,
            rows: Ok(Arc::new(vec![rows.to_owned()])),
            typed: None,
            syntax: SyntaxColours {
                theme: syntax,
                ..SyntaxColours::default()
            },
            approximate: false,
        })
        .unwrap();
    }
    tx.send(HighlightResult::FullComplete(
        Ok(()),
        SyntaxColours::default(),
        0,
    ))
    .unwrap();
    view.poll();
    assert_eq!(&**view.cache.get(&0).unwrap(), &["new colours"]);
    assert!(view.full_pending, "the old pass's end is not this one's");
    assert!(view.error.is_none(), "{:?}", view.error);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn chunk_results_from_superseded_requests_are_kept() {
    let source: String = (0..1000).map(|i| format!("x{i} = {i}\n")).collect();
    let (path, link) = temp_source("source-stale-chunk", "py", &source);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = rx;
    view.pending.clear();
    tx.send(HighlightResult::Chunk {
        epoch: 0,
        chunk: 5,
        visible: None,
        rows: Ok(Arc::new(vec![
            "\x1b[38;2;1;2;3mx640 = 640\x1b[0m".to_owned(),
        ])),
        typed: None,
        syntax: SyntaxColours::default(),
        approximate: false,
    })
    .unwrap();
    view.poll();
    assert!(view.cache.contains_key(&5));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn highlighting_failure_keeps_plain_source_visible() {
    let (path, link) = temp_source("source-fallback", "mjs", "export const answer = 42;\n");
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    view.result = rx;
    view.pending.insert(0);
    tx.send(HighlightResult::Chunk {
        epoch: 0,
        chunk: 0,
        visible: None,
        rows: Err("Syntax highlighting failed".to_owned()),
        typed: None,
        syntax: SyntaxColours::default(),
        approximate: false,
    })
    .unwrap();
    assert!(view.poll());
    assert_eq!(view.cache[&0][0], "export const answer = 42;");
    assert_eq!(view.echo_message(), Some("Syntax highlighting failed"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_current_line_highlight_waits_for_navigation() {
    let (path, link) = temp_source(
        "source-line-highlight",
        "rs",
        "fn first() {}\nfn second() {}\n",
    );
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(!appearance::has_background(
        &frame,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));

    view.go_to(2);
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(appearance::has_background(
        &frame,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));

    view.external_picker_rows = Some(5);
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(!appearance::has_background(
        &frame,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn visible_pending_source_row_uses_cells_then_cached_syntax_stays_colored() {
    let (path, link) = temp_source("source-cell-row", "rs", "let sample = 42;\n");
    let mut view = SourceView::open(&link, 40, 12).unwrap();
    view.cache.clear();
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    let pending = frame.ansi();
    assert!(pending.contains("let sample = 42;"));
    assert!(!appearance::has_background(
        &frame,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));

    view.cache.insert(
        0,
        Arc::new(vec![
            "\x1b[38;2;125;200;125mlet sample = 42;\x1b[0m".to_owned(),
        ]),
    );
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(appearance::text_has_color(
        &frame,
        "let sample = 42;",
        [125, 200, 125],
        true
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn ready_typed_syntax_never_reconstructs_literal_geometry() {
    let source: String = (0..80)
        .map(|i| {
            format!(
                "fn item_{i}() {{ let text = \"source text with several tokens and wrapping\"; }}\n"
            )
        })
        .collect();
    let (mut view, path) = open_ready("typed-reuse-geometry", "rs", &source, None);
    view.wait_until("complete typed rows", |view| {
        view.typed_cache
            .get(&0)
            .is_some_and(|chunk| (0..80).all(|i| chunk.row(i).is_some()))
    });
    for width in [100, 54] {
        view.resize(width, 30);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        view.literal_styled.fill(false);
        let backing = view.literal_lines[0].rows.as_ptr();
        let proof = view.literal_lines[0].rows[0].positions.clone();
        for lines in [32, 64] {
            let (_, count) = crate::alloc_count::count_allocations(|| {
                for line in 1..=lines {
                    view.prepare_literal_line(line);
                }
            });
            assert_eq!(count, 0, "first typed styling: {lines} lines at {width}");
        }
        assert_eq!(view.literal_lines[0].rows.as_ptr(), backing);
        assert_eq!(view.literal_lines[0].rows[0].positions, proof);
        assert!(
            !view.literal_styled[0],
            "typed coverage is not retained ANSI styling"
        );
        let typed = std::mem::take(&mut view.typed_cache);
        view.prepare_literal_line(1);
        assert!(
            view.literal_styled[0],
            "retired typed rows must allow ANSI fallback"
        );
        view.typed_cache = typed;
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn typed_geometry_reuse_matches_ansi_fallback_cells_and_link_faces() {
    let source = "fn first() { let text = \"several words with spaces and punctuation\"; } // [[file:other.org][the label]] end\nfn second() {}\n";
    for width in [100, 54] {
        for wrapped in [true, false] {
            let (mut view, path) = open_ready(
                &format!("typed-geometry-parity-{width}-{wrapped}"),
                "rs",
                source,
                None,
            );
            view.wait_until("typed and ANSI rows", |view| {
                view.typed_cache
                    .get(&0)
                    .is_some_and(|rows| rows.row(0).is_some())
                    && view.row_styled(1)
            });
            if !wrapped {
                view.buffer.line_wrap.toggle();
            }
            view.resize(width, 24);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            let now = Instant::now();
            let mut typed = Canvas::new(width, 24);
            view.draw_at(&mut typed, now).unwrap();
            let typed_rows = std::mem::take(&mut view.typed_cache);
            view.literal_styled.fill(false);
            // Force the existing ANSI-only fallback. Neither its glyphs
            // nor its colors may differ from the typed path.
            for line in 1..=view.total {
                view.prepare_literal_line(line);
            }
            let mut fallback = Canvas::new(width, 24);
            view.draw_at(&mut fallback, now).unwrap();
            view.typed_cache = typed_rows;
            assert_eq!(typed.text_rows(), fallback.text_rows());
            for row in 0..24 {
                for column in 0..width {
                    let left = typed.row(row)[column];
                    let right = fallback.row(row)[column];
                    assert_eq!(
                        typed.palette.rgb_of(left.fg),
                        fallback.palette.rgb_of(right.fg),
                        "foreground at {row},{column}, {width}, {wrapped}"
                    );
                    assert_eq!(
                        typed.palette.rgb_of(left.bg),
                        fallback.palette.rgb_of(right.bg),
                        "background at {row},{column}, {width}, {wrapped}"
                    );
                    assert_eq!(
                        left.attrs, right.attrs,
                        "attributes at {row},{column}, {width}, {wrapped}"
                    );
                }
            }
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn typed_style_replacement_overrides_retained_ansi_without_reflow() {
    let source = "let answer = 42;\n";
    let (mut view, path) = open_ready("typed-replacement-geometry", "rs", source, None);
    view.wait_until("typed and ANSI rows", |view| {
        view.typed_cache
            .get(&0)
            .is_some_and(|rows| rows.row(0).is_some())
            && view.row_styled(1)
    });
    view.typed_cache.clear();
    view.prepare_literal_line(1);
    assert!(view.literal_styled[0]);
    let backing = view.literal_lines[0].rows.as_ptr();
    let now = Instant::now();
    let mut original = Canvas::new(80, 24);
    view.draw_at(&mut original, now).unwrap();

    let color = [12, 200, 111];
    let style = syntect::highlighting::Style {
        foreground: syntect::highlighting::Color {
            r: color[0],
            g: color[1],
            b: color[2],
            a: 255,
        },
        background: syntect::highlighting::Color {
            r: 1,
            g: 2,
            b: 3,
            a: 0,
        },
        font_style: syntect::highlighting::FontStyle::BOLD
            | syntect::highlighting::FontStyle::UNDERLINE,
    };
    let mut builder = typed_syntax::TypedChunkBuilder::new(1);
    builder.push_line(source, &[(style, source)], false);
    view.typed_cache.insert(0, Arc::new(builder.finish()));
    // Syntax publication invalidates ANSI readiness but not source geometry.
    view.literal_styled[0] = false;
    view.prepare_literal_line(1);
    assert_eq!(view.literal_lines[0].rows.as_ptr(), backing);
    let mut replacement = Canvas::new(80, 24);
    view.draw_at(&mut replacement, now).unwrap();
    assert_eq!(original.text_rows(), replacement.text_rows());
    let row = replacement
        .text_rows()
        .iter()
        .position(|row| row.starts_with("let answer"))
        .unwrap();
    for column in 0..source.trim_end().len() {
        let cell = replacement.row(row)[column];
        assert_eq!(replacement.palette.rgb_of(cell.fg), Some(color));
        assert_eq!(
            cell.attrs & (pere_render::Face::BOLD | pere_render::Face::UNDERLINE),
            pere_render::Face::BOLD | pere_render::Face::UNDERLINE
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn typed_syntax_chunk_reaches_visible_cell_row() {
    let (path, link) = temp_source("source-typed-row", "rs", "let answer = 42;\n");
    let mut view = SourceView::open(&link, 40, 12).unwrap();
    view.wait_until("typed syntax chunk", |view| {
        view.typed_cache.contains_key(&0)
    });
    let row = view
        .typed_cache
        .get(&0)
        .and_then(|chunk| chunk.row(0))
        .unwrap();
    let mut expected = Canvas::new(40, 1);
    let end = expected.text(0, 0, "let answer = 42;", 39);
    paint_syntax(&mut expected, 0, end, row, None);
    let mut frame = Canvas::new(40, 12);
    view.draw(&mut frame).unwrap();
    // At the top of the file the first row draws line 1, with no header.
    assert_eq!(frame.row_ansi(0), expected.row_ansi(0));
    assert!(frame.row(0)[0].fg != canvas::DEFAULT_COLOR);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn landing_pulse_composes_in_visible_source_row() {
    let (path, link) = temp_source("source-pulse-row", "rs", "let answer = 42;\n");
    let mut view = SourceView::open(&link, 40, 12).unwrap();
    view.cache.clear();
    let pulse = super::super::LinkPulse::new(1, "answer".to_owned());
    // Compose at the pulse's peak (300 ms in) by passing the time, so a
    // stalled machine cannot move the test past the pulse window.
    let now = pulse.started + Duration::from_millis(300);
    view.link_flash = Some(pulse);
    let mut frame = Canvas::new(200, 60);
    view.draw_at(&mut frame, now).unwrap();
    assert!(appearance::text_has_color(
        &frame,
        "answer",
        [44, 93, 164],
        false
    ));
    // The time decides the pulse, not the wall clock: a second later it
    // has ended.
    let mut stalled = Canvas::new(200, 60);
    view.draw_at(&mut stalled, now + Duration::from_secs(1))
        .unwrap();
    assert!(!appearance::text_has_color(
        &stalled,
        "answer",
        [44, 93, 164],
        false
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn elisp_shows_plain_rows_then_installs_one_background_full_cache() {
    let source = (0..300)
        .map(|index| format!("(defun sample-{index} () {index})\n"))
        .collect::<String>();
    let (path, link) = temp_source("elisp-full-cache", "el", source);
    let mut view = SourceView::open(&link, 80, 20).unwrap();
    view.cache.clear();
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(frame.ansi().contains("sample-0"));
    view.wait_until("full Elisp syntax cache", |view| view.fully_cached);
    assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
    view.resize(60, 20);
    assert!(view.fully_cached, "a resize keeps the full cache");
    assert!(!view.full_pending);
    assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_deep_open_requests_syntax_only_for_its_target() {
    // Over 64 KiB, so the first layout is a partial window laid out
    // before the jump is placed.
    let source = (0..4000)
        .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
        .collect::<String>();
    assert!(source.len() > 64 * 1024);
    let (path, link) = temp_source("deep-open-demand", "rs", source);
    let link = FileLink {
        line: Some(3900),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 20).unwrap();
    assert_ne!(view.optional_work() & SOURCE_DEMAND_DIRTY, 0);
    view.submit_visible_demand();
    assert!(!view.requested.is_empty());
    assert!(
        view.requested.iter().all(|chunk| *chunk >= 3800 / CHUNK),
        "requested {:?}",
        view.requested
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn fulfilled_whole_file_demand_survives_geometry_folds_and_marks_without_scanning() {
    use super::super::buffer::StyledRows;
    let source = (0..300)
        .map(|i| format!("fn sample_{i}() {{\n    let value = {i};\n}}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("fulfilled-demand", "rs", &source, None);
    view.wait_until("complete exact syntax cache", |view| view.fully_cached);
    assert!(view.partial.is_empty() && view.approximate.is_empty());
    let scans = view.request_scans;
    view.go_to(400);
    view.push_mark(view.current_mark());
    view.set_fold(0, Some(true));
    view.zoom_to(150);
    view.resize(54, 30);
    view.wait_until("changed geometry", |view| !view.geometry_pending());
    assert_eq!(view.request_scans, scans, "all source rows remain exact");
    assert!(view.visible_rows_styled());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            view.request_visible();
            assert!(view.visible_rows_styled());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(view.request_scans, scans);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn whole_file_demand_proof_rejects_changed_demand_and_incomplete_or_retired_rows() {
    let source = (0..300)
        .map(|i| format!("fn sample_{i}() {{}}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("fulfilled-demand-invalidation", "rs", &source, None);
    view.wait_until("complete exact syntax cache", |view| view.fully_cached);
    view.go_to(1);
    let mut scans = view.request_scans;
    // A demand change must reach the source service even with no missing rows.
    view.request_visible_with_demand(HighlightDemand::Nearby);
    view.submit_visible_demand();
    assert_eq!(view.request_scans, scans + 1);
    scans = view.request_scans;
    view.request_visible();
    view.submit_visible_demand();
    assert_eq!(view.request_scans, scans);

    view.cache.remove(&0);
    view.request_visible();
    view.submit_visible_demand();
    assert_eq!(view.request_scans, scans + 1);
    assert!(view.requested.contains(&0));
    assert!(
        view.pending.contains(&0),
        "missing exact rows are requested again"
    );
    view.wait_until("restored exact chunk", |view| view.cache.contains_key(&0));

    view.partial.insert(0, [false; CHUNK]);
    scans = view.request_scans;
    view.request_visible();
    view.submit_visible_demand();
    assert_eq!(view.request_scans, scans + 1);
    view.partial.clear();
    view.approximate.insert(0);
    scans = view.request_scans;
    view.request_visible();
    view.submit_visible_demand();
    assert_eq!(view.request_scans, scans + 1);
    view.approximate.clear();

    view.suspend_highlighting();
    assert!(!view.fully_cached);
    scans = view.request_scans;
    view.resume_highlighting();
    view.submit_visible_demand();
    assert!(
        view.request_scans > scans,
        "cancellation retires the complete-cache proof"
    );
    assert!(!view.pending.is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn rust_installs_full_syntax_cache_after_cold_jump() {
    let source = (0..300)
        .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
        .collect::<String>();
    let (path, link) = temp_source("rust-full-cache", "rs", source);
    let link = FileLink {
        line: Some(290),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 20).unwrap();
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(frame.ansi().contains("sample_"));
    view.wait_until("full Rust syntax cache", |view| view.fully_cached);
    assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
    assert!(view.colored_source_line(290).contains("\x1b["));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_height_only_shrink_scrolls_just_enough_to_show_point() {
    let source = (1..=40)
        .map(|n| format!("// needle{n}\nfn function_number_{n}() -> u32 {{\n    {n}\n}}\n\n"))
        .collect::<String>();
    for width in [100, 54] {
        let (mut view, path) = open_ready("height-shrink", "rs", &source, None);
        view.resize(width, 30);
        view.move_point(20);
        let before = view.window_rows();
        assert_eq!(before.top, 0, "point moved without scrolling");
        let point = before.point;
        // Still visible after a shrink: neither point nor the top moves.
        view.resize(width, 24);
        assert_eq!(view.window_rows().top, 0);
        // Point falls below the shorter body: scroll until it is the
        // last row shown, as Emacs does, without moving point.
        view.resize(width, 10);
        let rows = view.window_rows();
        assert_eq!(rows.point, point);
        assert!(rows.top > 0);
        assert_eq!(rows.top as usize + rows.height - 1, point, "{width}");
        let shown = (rows.top as usize..rows.top as usize + rows.height)
            .filter_map(|row| view.visible.line_at(row))
            .collect::<Vec<_>>();
        assert!(shown.contains(&view.point), "{width}: {shown:?}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn resize_keeps_the_syntax_cache_and_leaving_the_tree_requests_syntax() {
    let source = (0..300)
        .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
        .collect::<String>();
    let (path, link) = temp_source("resize-cache", "rs", source);
    let link = FileLink {
        line: Some(150),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 20).unwrap();
    view.wait_until("full syntax cache and outline", |view| {
        view.fully_cached && view.outline_ready
    });
    assert!(view.fully_cached);
    view.handle(Event::Resize(54, 20));
    view.wait_for_search_work();
    view.handle(Event::Resize(120, 30));
    view.wait_for_search_work();
    assert!(view.fully_cached);
    assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
    assert!(!view.waiting());
    assert!(view.first_viewport_has_syntax_color());

    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
    )));

    view.wait_for_search_work();

    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
    )));

    view.wait_for_search_work();
    assert!(view.tree_only());
    // Rows the contents need went missing while the tree was open.
    view.cache.clear();
    view.fully_cached = false;
    view.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    view.wait_for_search_work();
    assert!(!view.tree_only());
    view.submit_visible_demand();
    assert!(
        !view.pending.is_empty(),
        "leaving the tree must request syntax"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_header_holds_a_shrinking_breadcrumb_only_while_scrolling_fast() {
    let mut source = String::from("fn alpha() {\n");
    for index in 0..80 {
        source.push_str(&format!("    let _alpha_{index} = {index};\n"));
    }
    source.push_str("}\n\nfn beta() {\n");
    for index in 0..80 {
        source.push_str(&format!("    let _beta_{index} = {index};\n"));
    }
    source.push_str("}\n");
    let (path, link) = temp_source("header-hold", "rs", source);
    let link = FileLink {
        line: Some(50),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let now = Instant::now();
    let at = |millis| now + Duration::from_millis(millis);
    let header = |view: &mut SourceView, at: Instant| {
        view.with_header(|header, view| header.refresh(view, at))
    };
    assert!(header(&mut view, now));
    assert!(view.header.segments()[0].2.contains("alpha"));

    // Visible declarations retain the breadcrumb at every scroll pace.
    view.go_to(84);
    assert!(header(&mut view, at(10)));
    assert!(view.header.segments()[0].2.contains("beta"));
    view.go_to(120);
    assert!(!header(&mut view, at(20)));
    view.go_to(86);
    assert!(!header(&mut view, at(30)));

    // Leaving the symbol for the gap still shrinks immediately when slow.
    view.go_to(83);
    assert!(header(&mut view, at(40)));
    assert!(view.header.segments().is_empty());
    view.go_to(120);
    assert!(header(&mut view, at(50)));
    view.header.note_pace(Some(at(10_000)));
    view.go_to(83);
    // A symbol point has left drops immediately, even at fast pace.
    view.top = view.visible.row_of(83).unwrap();
    assert!(header(&mut view, at(60)));
    assert!(view.header.segments().is_empty());
    assert_eq!(view.header.due(), None);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_header_follows_point_while_scrolling_fast() {
    let mut source = String::from("fn alpha() {\n");
    for index in 0..80 {
        source.push_str(&format!("    let _alpha_{index} = {index};\n"));
    }
    source.push_str("}\n\nfn beta() {\n");
    for index in 0..80 {
        source.push_str(&format!("    let _beta_{index} = {index};\n"));
    }
    source.push_str("}\n");
    let (path, link) = temp_source("header-anchor", "rs", source);
    let link = FileLink {
        line: Some(120),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let now = Instant::now();
    let at = |millis| now + Duration::from_millis(millis);
    // Point in beta, the top row in alpha.
    view.go_to(120);
    view.top = view.visible.row_of(40).unwrap();
    view.header.note_pace(None);
    assert!(view.header_segments(now)[0].2.contains("beta"));
    view.header.note_pace(Some(at(100)));
    assert!(view.header_segments(at(10))[0].2.contains("beta"));
    assert_eq!(view.header.due(), None);
    assert!(!view.header.expire(at(100)));
    assert!(view.header_segments(at(100))[0].2.contains("beta"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn wide_tsv_rows_never_emit_terminal_tabs_or_carriage_returns() {
    let source = format!(
        "first\tsecond\tthird\r\n1\t{}\t3\r\n4\t5\t6\r\n",
        "long".repeat(60)
    );
    let (path, link) = temp_source("wide-tsv", "tsv", source);
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_until("first chunk", |view| view.cache.contains_key(&0));
    assert_eq!(view.cache.get(&0).map(|rows| rows.len()), Some(3));
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    let frame = frame.ansi();
    assert!(!frame.contains('\t'));
    assert!(!frame.contains('\r'));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_header_keeps_visible_impl_and_method_without_warm_allocations() {
    use super::super::window::CompanionView;
    use crate::alloc_count::count_allocations;
    let text =
        "struct Widget;\nimpl Widget {\n    fn run(&self) {\n        let value = 1;\n    }\n}\n";
    for width in [100, 54] {
        let (mut view, path) = open_ready("source-visible-parents", "rs", text, None);
        view.wait_for_outline();
        view.resize(width, 30);
        view.go_to(4);
        view.top = 0;
        let now = Instant::now();
        let chain = view.header_segments(now);
        assert_eq!(chain.len(), 2);
        assert!(chain[0].2.contains("impl Widget"), "{chain:?}");
        assert!(chain[1].2.contains("fn run"), "{chain:?}");
        let entry = view.current_symbol_index().unwrap();
        assert!(view.entry_on_screen(entry, &()));
        assert!(view.entry_on_screen(view.outline_parent(entry, &()).unwrap(), &()));
        let mut canvas = Canvas::new(width, 30);
        let rect = super::super::canvas::Rect {
            x: 0,
            y: 0,
            width,
            height: 1,
        };
        let mut sweep = |view: &mut SourceView| {
            for point in [0, 1, 2, 3, 4, 5, 3] {
                view.point = point;
                view.with_header(|header, view| header.draw(view, &mut canvas, rect, now));
            }
        };
        sweep(&mut view);
        let (_, allocations) = count_allocations(|| {
            for _ in 0..32 {
                sweep(&mut view);
            }
        });
        assert_eq!(allocations, 0);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        if !view.tree_focused() {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        }
        assert!(view.tree_focused());
        assert_eq!(view.header_segments(now), chain);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn imenu_header_keeps_visible_symbols() {
    let mut contents = String::from("fn long_function() {\n");
    for index in 0..40 {
        contents.push_str(&format!("    let value_{index} = {index};\n"));
    }
    contents.push_str("}\n");
    let (path, link) = temp_source("source-header", "rs", contents);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    assert_eq!(
        view.header_segments(Instant::now())[0].2,
        "fn long_function"
    );
    view.go_to(30);
    assert_eq!(
        view.header_segments(Instant::now())[0].2,
        "fn long_function"
    );
    view.go_to(1);
    assert_eq!(
        view.header_segments(Instant::now())[0].2,
        "fn long_function"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cancelled_search_returns_the_header_to_the_start_line() {
    let mut contents = String::from("fn long_function() {\n");
    for index in 0..40 {
        contents.push_str(&format!("    let value_{index} = {index};\n"));
    }
    contents.push_str("}\n");
    let (path, link) = temp_source("header-cancel", "rs", contents);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let origin = view.header_segments(Instant::now());
    assert_eq!(origin[0].2, "fn long_function");
    key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
    for ch in "value_35".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(view.point, 37);
    assert_eq!(
        view.header_segments(Instant::now())[0].2,
        "fn long_function",
        "the search moved into the function"
    );
    key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(view.point, 1);
    assert_eq!(view.header_segments(Instant::now()), origin);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn imenu_on_a_file_without_an_outline_echoes_instead_of_opening() {
    let (path, link) = temp_source("no-outline-imenu", "txt", "a: 1\nb: 2\n");
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    assert!(view.picker.is_none());
    assert_eq!(view.echo_message(), Some("No outline for this file"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn r_is_left_to_the_loop_and_the_view_lists_its_own_marks() {
    use super::buffer::BufferMarks;
    let contents = (1..=60)
        .map(|line| format!("// line {line}\n"))
        .collect::<String>();
    let (path, link) = temp_source("file-marks", "rs", contents);
    let link = FileLink {
        line: Some(5),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 16).unwrap();
    assert!(view.own_marks().is_empty());
    assert_eq!(view.input_mode(), None);
    view.go_to(40);
    view.push_mark(Mark::source(None, 5, 1, 0));
    // A plain `r` reaching the view opens nothing in it; the loop opens
    // the one mark picker for `r` and `g m`.
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::NONE,
    )));
    view.wait_for_search_work();
    assert_eq!(view.input_mode(), None);
    assert!(view.accepts_global_mark_keys());
    // The view answers the picker with its own marks.
    let lines: Vec<_> = view
        .own_marks()
        .iter()
        .map(|mark| mark.source_line)
        .collect();
    assert_eq!(lines, vec![5]);
    view.clear_marks();
    assert!(view.own_marks().is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn g_m_previews_a_far_mark_with_the_current_line_once_it_is_coloured() {
    use super::buffer::{StyledRows, hold_for_styling};
    // Past the whole-file pass, so rows far down are highlighted only
    // when asked for. Emacs Lisp has no tree-sitter colouring, so the far
    // rows wait for syntect long enough to observe the hold.
    let contents = (1..=40_000)
        .map(|line| format!("fn item_{line}() -> usize {{ {line} }}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("file-marks-far", "el", &contents, Some(1));
    view.wait_until(
        "the first rows highlighted",
        SourceView::first_viewport_ready,
    );
    view.push_mark(Mark::source(None, 1, 1, 0));
    view.push_mark(Mark::source(None, 39_000, 1, 3));
    // `g m` previews the file on screen through the one preview
    // pipeline, which moves point in place in a view it loaded.
    buffer::PickerPanel::set_picker(
        &mut view,
        Some(buffer::PickerRows {
            contents_only: true,
            rows: 6,
            current_line: PreviewOptions::FILE_MARKS.current_line,
        }),
    );
    assert!(view.previewing());
    assert_eq!(
        view.current_line_highlight.in_picker(),
        PreviewOptions::FILE_MARKS.current_line
    );
    // The picker moved to the far mark in place; the frame is held until
    // its rows are coloured, never drawn plain.
    view.restore_external_mark(Mark::source(None, 39_000, 1, 3));
    let mut since = None;
    let now = Instant::now();
    assert!(hold_for_styling(&mut view, &mut since, now));
    if !view.visible_rows_styled() {
        view.wait_until("the rows on screen", SourceView::first_viewport_ready);
    }
    assert!(!hold_for_styling(&mut view, &mut since, Instant::now()));
    assert!(view.first_viewport_has_syntax_color());
    // `g m` previews a location: its line is highlighted.
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    assert!(appearance::has_background(
        &frame,
        faces::SELECTED_LINE.bg.unwrap()
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn equal_source_fold_keys_share_one_fold_but_depth_distinguishes_nesting() {
    let symbols = vec![
        Symbol {
            line: 1,
            end_line: 2,
            start_byte: 0,
            depth: 0,
            ..Symbol::default()
        },
        Symbol {
            line: 1,
            end_line: 4,
            start_byte: 0,
            depth: 0,
            ..Symbol::default()
        },
        Symbol {
            line: 1,
            end_line: 3,
            start_byte: 0,
            depth: 1,
            ..Symbol::default()
        },
    ];
    let sibling = fold_key(&symbols[0]);
    let nested = fold_key(&symbols[2]);
    assert_eq!(sibling, fold_key(&symbols[1]));
    assert_ne!(sibling, nested);
    let folded = Folds::from([sibling]);
    let visible = VisibleLines::rebuild(5, &symbols, &folded, None);
    assert_eq!(visible.line_at(0), Some(1));
    assert_eq!(visible.line_at(1), Some(5));
    let nested_only = VisibleLines::rebuild(5, &symbols, &Folds::from([nested]), None);
    assert_eq!(nested_only.line_at(1), Some(4));
}

#[test]
fn visible_lines_skip_nested_folds_without_allocating_per_line() {
    let symbols = vec![
        Symbol {
            line: 2,
            end_line: 100_000,
            depth: 0,
            label: "outer".into(),
            qualified: "outer".into(),
            ..Symbol::default()
        },
        Symbol {
            line: 50,
            end_line: 80,
            depth: 1,
            label: "inner".into(),
            qualified: "outer / inner".into(),
            ..Symbol::default()
        },
    ];
    let folded = Folds::from([fold_key(&symbols[0]), fold_key(&symbols[1])]);
    let visible = VisibleLines::rebuild(100_010, &symbols, &folded, None);
    assert_eq!(visible.spans.len(), 2);
    assert_eq!(visible.len, 12);
    assert_eq!(visible.line_at(0), Some(1));
    assert_eq!(visible.line_at(1), Some(2));
    assert_eq!(visible.line_at(2), Some(100_001));
    assert_eq!(visible.row_of(50), None);
    assert_eq!(visible.nearest(50), Some(2));
    let zoomed = VisibleLines::rebuild(100_010, &symbols, &Folds::new(), Some(1));
    assert_eq!(zoomed.line_at(0), Some(50));
    assert_eq!(zoomed.line_at(30), Some(80));
    assert_eq!(zoomed.line_at(31), None);
}

#[test]
fn repeated_zoom_marks_restore_distinct_source_locations() {
    // Exercise the repository source navigation fixture at its connect symbol.
    let source = include_str!("../../../examples/link-test/source.rs");
    let (mut view, path) = open_ready("zoom-mark-dedup", "rs", source, None);
    let symbol = view
        .outline
        .iter()
        .find(|s| s.label.contains("connect"))
        .unwrap();
    let line = symbol.line;
    assert_eq!(line, 90, "the fixture's connect symbol moved");
    view.go_to(1);
    narrowing::run(&mut view, Command::NarrowToSubtree).unwrap();
    narrowing::run(&mut view, Command::Widen).unwrap();
    view.go_to(line);
    let original_offset = view.current_mark().screen_offset;
    narrowing::run(&mut view, Command::NarrowToSubtree).unwrap();
    narrowing::run(&mut view, Command::Widen).unwrap();
    view.named_input_command(Command::Recenter);
    assert_ne!(view.current_mark().screen_offset, original_offset);
    narrowing::run(&mut view, Command::NarrowToSubtree).unwrap();
    narrowing::run(&mut view, Command::Widen).unwrap();
    assert!(view.pop_source_mark());
    assert_eq!(view.point, line);
    assert_ne!(view.current_mark().screen_offset, original_offset);
    assert!(view.pop_source_mark());
    assert_eq!(view.point, line, "push-mark retains repeated positions");
    assert_eq!(view.current_mark().screen_offset, original_offset);
    assert!(view.pop_source_mark());
    assert_ne!(view.point, line);
    fs::remove_file(path).unwrap();
}

#[test]
fn source_mark_insertion_uses_exact_proof_and_bounded_storage() {
    let source = include_str!("../../../examples/link-test/source.rs");
    let (mut view, path) = open_ready("source-mark-policy", "rs", source, None);
    view.go_to(90);
    let original = view.current_mark();
    let position = original.exact.as_ref().unwrap().literal().unwrap();
    let mut opposite = original.clone();
    let affinity = match position.affinity() {
        Affinity::Before => Affinity::After,
        Affinity::After => Affinity::Before,
    };
    opposite.exact = LiteralPosition::new(position.resource(), position.byte(), affinity)
        .map(SnapshotPosition::Literal);
    assert_ne!(opposite.exact, original.exact);
    view.push_mark(original.clone());
    view.push_mark(opposite);
    assert_eq!(
        view.buffer.marks.len(),
        2,
        "affinity distinguishes exact points"
    );
    view.buffer.marks.clear();
    let mut next_byte = original.clone();
    next_byte.exact = LiteralPosition::new(
        position.resource(),
        position.byte() + 1,
        position.affinity(),
    )
    .map(SnapshotPosition::Literal);
    assert!(next_byte.exact.is_some());
    view.push_mark(original.clone());
    view.push_mark(next_byte);
    assert_eq!(view.buffer.marks.len(), 2, "exact bytes distinguish points");
    view.buffer.marks.clear();

    let (mut other, other_path) = open_ready("source-mark-other", "rs", source, None);
    other.go_to(90);
    let other_mark = other.current_mark();
    view.push_mark(original.clone());
    view.push_mark(other_mark.clone());
    assert_eq!(
        view.buffer.marks.len(),
        2,
        "push-mark retains repeated positions, including another snapshot"
    );
    let mut other_column = other_mark;
    other_column.source_column += 1;
    view.push_mark(other_column);
    assert_eq!(view.buffer.marks.len(), 3);
    view.buffer.marks.clear();
    let mut fallback = original.clone();
    fallback.exact = None;
    fallback.screen_offset += 1;
    view.push_mark(fallback);
    assert_eq!(
        view.buffer.marks.len(),
        1,
        "missing proof uses physical location"
    );
    for _ in 0..32 {
        view.push_mark(original.clone());
    }
    let (_, allocations) = count_allocations(|| {
        for _ in 0..32 {
            view.push_mark(original.clone());
        }
    });
    assert_eq!(allocations, 0);
    view.buffer.marks.clear();
    for line in 1..=65 {
        view.go_to(line);
        view.push_mark(view.current_mark());
    }
    assert_eq!(view.buffer.marks.len(), 17);
    assert_eq!(
        view.buffer.marks.snapshot().first().unwrap().source_line,
        49
    );
    let retained = view.buffer.marks.snapshot();
    let (_, allocations) = count_allocations(|| {
        for mark in retained.iter().cycle().take(128) {
            view.push_mark(mark.clone());
        }
    });
    assert_eq!(allocations, 0, "full ring evicts before insertion");
    fs::remove_file(path).unwrap();
    fs::remove_file(other_path).unwrap();
}

#[test]
fn source_folds_and_zooms_use_symbol_ranges_in_supported_languages() {
    let cases = [
        ("rs", "fn first() {\n    let x = 1;\n}\nfn second() {}\n"),
        (
            "py",
            "def first():\n    x = 1\n    return x\ndef second():\n    pass\n",
        ),
        (
            "js",
            "function first() {\n  const x = 1;\n}\nfunction second() {}\n",
        ),
        (
            "ts",
            "function first() {\n  const x = 1;\n}\nfunction second() {}\n",
        ),
        (
            "tsx",
            "function first() {\n  const x = <span />;\n}\nfunction second() {}\n",
        ),
        (
            "go",
            "package main\nfunc first() {\n  x := 1\n  _ = x\n}\nfunc second() {}\n",
        ),
    ];
    for (extension, contents) in cases {
        let path = std::env::temp_dir().join(format!(
            "pere-fold-{}-{extension}.{extension}",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            line: Some(1),
            ..file_link(path.clone())
        };
        let mut view = SourceView::open(&link, 80, 10).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready, "{extension}");
        let first = view
            .outline
            .iter()
            .position(|symbol| symbol.label.contains("first"))
            .unwrap();
        let symbol = view.outline[first].clone();
        assert!(symbol.end_line > symbol.line, "{extension}: {symbol:?}");
        let full = view.visible.len;
        view.go_to(symbol.line + 1);
        view.set_fold(first, Some(true));
        assert_eq!(view.point, symbol.line, "{extension}");
        assert!(view.visible.len < full, "{extension}");
        assert!(
            view.visible.row_of(symbol.line + 1).is_none(),
            "{extension}"
        );
        view.set_fold(first, Some(false));
        assert_eq!(view.visible.len, full, "{extension}");
        view.zoom_to(first);
        assert_eq!(view.visible.line_at(0), Some(symbol.line), "{extension}");
        assert!(view.visible.len < full, "{extension}");
        view.widen_zoom();
        assert_eq!(view.visible.len, full, "{extension}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_enter_does_not_fold_and_zoom_still_widens_without_hidden_chunks() {
    let mut contents = String::from("fn first() {\n");
    for line in 0..300 {
        contents.push_str(&format!("    let item_{line} = {line};\n"));
    }
    contents.push_str("}\nfn second() {}\n");
    let (path, link) = temp_source("source-fold", "rs", contents);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 10).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    view.handle(key(KeyCode::Enter));
    view.wait_for_search_work();
    assert!(view.folded.is_empty());
    assert_eq!(view.visible.line_at(1), Some(2));
    view.set_fold(0, None);
    assert!(view.folded.contains(&fold_key(&view.outline[0])));
    assert_eq!(view.visible.line_at(1), Some(303));
    assert!(
        !view.pending.contains(&1),
        "the folded middle chunk was not requested"
    );
    view.set_fold(0, Some(false));
    assert!(view.folded.is_empty());
    let toggle = Command::NarrowToSubtreeToggle;
    narrowing::run(&mut view, toggle).unwrap();
    assert_eq!(view.zoom, Some(0));
    assert_eq!(view.visible.line_at(view.visible.len - 1), Some(302));
    view.handle(key(KeyCode::Char('G')));
    view.wait_for_search_work();
    assert_eq!(view.point, 302);
    view.handle(key(KeyCode::Char('g')));
    view.wait_for_search_work();
    assert_eq!(view.point, 1);
    // Narrowed, the toggle widens.
    narrowing::run(&mut view, toggle).unwrap();
    assert_eq!(view.zoom, None);
    assert_eq!(view.visible.line_at(view.visible.len - 1), Some(303));
    // From the symbol tree: the selected symbol, then widen.
    view.handle(key(KeyCode::Char('t')));
    view.wait_for_search_work();
    if !view.tree_only() {
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
    }
    narrowing::run(&mut view, toggle).unwrap();
    assert!(!view.tree_only());
    assert_eq!(view.zoom, Some(0));
    super::super::window::focus_companion(&mut view, true, false);
    assert!(view.tree_only());
    narrowing::run(&mut view, toggle).unwrap();
    assert!(!view.tree_only());
    assert_eq!(view.zoom, None);
    narrowing::run(&mut view, Command::NarrowToSubtree).unwrap();
    assert_eq!(view.zoom, Some(0));
    narrowing::run(&mut view, Command::Widen).unwrap();
    assert_eq!(view.zoom, None);
    // `w` from the symbol tree widens and leaves it.
    narrowing::run(&mut view, toggle).unwrap();
    super::super::window::focus_companion(&mut view, true, false);
    narrowing::run(&mut view, Command::Widen).unwrap();
    assert!(!view.tree_only());
    assert_eq!(view.zoom, None);
    // `z` and `w` are commands now: the view does not read the keys.
    view.handle(key(KeyCode::Char('z')));
    view.wait_for_search_work();
    assert_eq!(view.zoom, None);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn highlighted_chunk_has_one_row_per_source_line() {
    let source = (1..=260)
        .map(|i| format!("let line_{i} = {i};\n"))
        .collect::<String>();
    let rows =
        highlight::highlight_lines(source.as_bytes(), Path::new("example.rs"), 129, 256, false)
            .unwrap()
            .rows;
    assert_eq!(rows.len(), 128);
    assert!(
        rows[0].contains("\x1b[38;2;"),
        "rows must carry syntax colors"
    );
    assert!(
        pere_text::strip_ansi(&rows[0])
            .trim_start()
            .starts_with("let line_129")
    );
    assert!(pere_text::strip_ansi(&rows[127]).contains("line_256"));

    let fixture = include_str!("../../../examples/link-test/source.rs");
    let total = fixture.lines().count();
    let rows =
        highlight::highlight_lines(fixture.as_bytes(), Path::new("source.rs"), 1, total, false)
            .unwrap()
            .rows;
    assert_eq!(rows.len(), total, "rows must match raw source lines");
}

#[test]
fn source_link_opens_at_target_and_loads_visible_chunk() {
    let path = std::env::temp_dir()
        .join(format!(
            "pere-embedded-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ))
        .with_extension("rs");
    let source = (1..=300)
        .map(|i| format!("let item_{i} = {i};\n"))
        .collect::<String>();
    std::fs::write(&path, source).unwrap();
    let link = FileLink {
        line: Some(200),
        ..file_link(path.clone())
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    assert_eq!(view.point, 200);
    view.wait_until("the worker's results", |view| !view.waiting());
    assert!(!view.waiting());
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(frame.ansi().contains("item_200"));
    assert!(!appearance::has_background(&frame, [38, 38, 38]));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_links_resolve_nested_rust_symbols_to_declarations() {
    use crate::test_fixtures::{FixtureDir, fixture};
    let dir = FixtureDir::new(&[
        fixture!("examples/link-test/links.org"),
        fixture!("examples/link-test/source.rs"),
    ]);
    let fixture = dir.path().join("examples/link-test/links.org");
    let source = std::fs::read_to_string(fixture.with_file_name("source.rs")).unwrap();
    for (target, declaration) in [
        ("file:source.rs::*source_marker", "pub fn source_marker"),
        (
            "file:source.rs::symbol:graph/algorithms/shortest_route",
            "pub fn shortest_route",
        ),
        ("file:source.rs::symbol:protocol/decode", "pub fn decode"),
        (
            "file:source.rs::symbol:tests/frame_round_trip_and_truncation",
            "fn frame_round_trip_and_truncation",
        ),
    ] {
        let link = super::super::file_link_target(&fixture, target).unwrap();
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let expected = source
            .lines()
            .position(|line| line.contains(declaration))
            .unwrap()
            + 1;
        assert_eq!(view.point, expected, "{target}");
        view.record_link_landing();
        if target.contains("::symbol:") {
            let pulse = view.link_flash.as_ref().unwrap();
            assert_eq!(pulse.line, expected);
            assert_eq!(pulse.needle, declaration.split_whitespace().last().unwrap());
            if target.contains("frame_round_trip_and_truncation") {
                view.landing_target = Some("/frame_.*truncation/".to_owned());
                view.record_link_landing();
                assert_eq!(
                    view.link_flash.as_ref().unwrap().needle,
                    "frame_round_trip_and_truncation"
                );
                view.landing_target = None;
                view.record_link_landing();
                assert_eq!(view.link_flash.as_ref().unwrap().needle, "");
            }
        }
    }
}

#[test]
fn structural_link_skips_earlier_text_mentions() {
    let (path, link) = temp_source(
        "source-symbol",
        "rs",
        "// run is mentioned here\nmod api { fn run() {} }\n",
    );
    let link = FileLink {
        search: Some("symbol:api/run".to_owned()),
        ..link
    };
    assert_eq!(SourceView::open(&link, 80, 24).unwrap().point, 2);
    std::fs::remove_file(path).unwrap();
}

/// The startup view `--zoom --jump TARGET` opens on `source`, or its
/// error.
fn open_zoomed(
    name: &str,
    extension: &str,
    source: &str,
    target: crate::navigation_target::JumpTarget,
) -> Result<SourceView, String> {
    let (path, link) = temp_source(&format!("zoom-{name}"), extension, source);
    let opened = super::super::async_open::prepare_initial_source(link, Some(target), None, 80, 24)
        .wait_result();
    std::fs::remove_file(path).unwrap();
    opened
}

#[test]
fn startup_source_location_keeps_exact_unicode_byte_on_wrapped_line() {
    let source = "fn first() {}\r\nlet text = \"café and more words after the wrap\";\r\n";
    let (path, link) = temp_source("source-location", "rs", source);
    let view = super::super::async_open::prepare_initial_source(link, None, Some((2, 20)), 16, 12)
        .wait_result()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let expected = view.buffer.resource.byte_at_line_column(2, 20).unwrap();
    assert_eq!(view.source_point().unwrap().byte(), expected);
    assert_eq!(view.point, 2);
}

#[test]
fn startup_zoom_narrows_to_the_printed_selection() {
    use crate::navigation_target::JumpTarget;
    let nested = "fn outer() {\n    fn inner() {\n        let x = 1;\n    }\n    let after_inner = 2;\n}\n\nfn tail() {}";
    // A line in the outer body after the inner function narrows to the
    // outer function's own lines, with original line numbers.
    let mut view = open_zoomed("outer", "rs", nested, JumpTarget::Line(5)).unwrap();
    let (point, _, _, zoom) = view.view_state();
    assert_eq!((point, zoom), (1, Some(0)));
    assert_eq!(view.visible.len, 6);
    assert!(view.buffer.marks.snapshot().is_empty());
    view.widen_zoom();
    assert_eq!(view.visible.len, 8);
    let view = open_zoomed("inner", "rs", nested, JumpTarget::Heading("inner".into())).unwrap();
    assert_eq!(view.view_state().0, 2);
    assert_eq!(view.visible.len, 3);
    // A line in no symbol, the preamble included, is an error naming it.
    let gap = "// preamble\n\nfn first() {\n}\n\n// OUTSIDE\nfn second() {}\n";
    for line in [1, 5, 6] {
        let error = open_zoomed("gap", "rs", gap, JumpTarget::Line(line))
            .err()
            .unwrap();
        assert_eq!(error, format!("line {line} is inside no source symbol"));
    }
    let error = open_zoomed(
        "python",
        "py",
        "x = 1\n",
        JumpTarget::Heading("nope".into()),
    )
    .err()
    .unwrap();
    assert!(error.contains("\"nope\" not found"), "{error}");
    let error = open_zoomed("text", "txt", "plain\n", JumpTarget::Line(1))
        .err()
        .unwrap();
    assert!(error.contains("source narrowing is unavailable"), "{error}");
}

#[test]
fn startup_heading_zoom_narrows_before_the_outline_and_keeps_it() {
    use crate::navigation_target::JumpTarget;
    let source = "//! inner is named here first.\nfn outer() {}\n#[cfg(test)]\nmod tests {\n    fn inner() {\n        let x = \"inner\";\n    }\n}\nfn tail() {}\n";
    let mut view =
        open_zoomed("pending", "rs", source, JumpTarget::Heading("inner".into())).unwrap();
    // Narrowed from the items around the name, whether or not the
    // whole outline has landed yet.
    assert_eq!(view.view_state().0, 5);
    assert_eq!(view.visible.len, 3);
    assert!(view.narrowed());
    view.wait_for_outline();
    let zoom = view.zoom.expect("the outline's own symbol is zoomed");
    assert!(view.zoom_pending.is_none());
    assert_eq!(view.buffer.outline[zoom].qualified, "mod tests / fn inner");
    assert_eq!(view.visible.len, 3);
    view.widen_zoom();
    assert_eq!(view.visible.len, 9);
    let error = open_zoomed(
        "dup",
        "rs",
        "mod a { fn run() {} }\nmod b { fn run() {} }\n",
        JumpTarget::Heading("run".into()),
    )
    .err()
    .unwrap();
    assert!(error.contains("ambiguous"), "{error}");
}

#[test]
fn settled_source_admission_skips_demand_scans_and_result_collection() {
    use buffer::{PickerPanel, StyledRows};
    let source: String = (0..400)
        .map(|row| format!("fn source_item_{row}() {{}}\n"))
        .collect();
    for preview in [false, true] {
        let (mut view, path) = open_ready(
            &format!("settled-source-admission-{preview}"),
            "rs",
            &source,
            None,
        );
        view.resize(170, 48);
        if preview {
            view.suspend_highlighting();
            view.set_picker(Some(buffer::PickerRows {
                contents_only: true,
                rows: 10,
                current_line: false,
            }));
            view.resume_highlighting();
        }
        view.wait_for_frame_fixture();
        for _ in 0..3 {
            view.visible_rows_styled();
            view.poll();
        }
        let entries = view.preparation_entries;
        let scans = view.request_scans;
        let readiness = view.source_result_readiness();
        assert_eq!(readiness.0, readiness.1);
        assert_eq!(view.optional_work(), 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(view.visible_rows_styled());
                assert!(view.visible_rows_styled());
                assert!(!view.poll());
                assert_eq!(view.source_result_readiness(), readiness);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(view.preparation_entries, entries);
        assert_eq!(view.request_scans, scans);
        if preview {
            view.top = CHUNK;
            view.request_visible();
            assert_ne!(view.optional_work() & SOURCE_DEMAND_DIRTY, 0);
            view.wait_until("changed visible demand", SourceView::first_viewport_ready);
            assert!(view.request_scans > scans);
        }
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn late_source_publication_arms_collection_after_settled_admission() {
    let (mut view, path) = open_ready(
        "source-publication-admission",
        "rs",
        "fn first() {}\nfn second() {}\n",
        None,
    );
    view.wait_for_frame_fixture();
    for _ in 0..3 {
        view.poll();
    }
    let published = view.source_result_readiness();
    let entries = view.preparation_entries;
    let paint = view.paint_revision;
    let result = HighlightResult::Chunk {
        epoch: view.highlight_epoch,
        chunk: 0,
        visible: None,
        rows: Ok(view.cache[&0].clone()),
        typed: None,
        syntax: view.worker_setup.syntax,
        approximate: false,
    };
    let gate = view.request.gate_fixture_publication(result);
    for _ in 0..100 {
        assert!(!view.poll());
    }
    assert_eq!(view.preparation_entries, entries);
    assert_eq!(view.source_result_readiness(), published);
    // This is the pacing boundary: a result published after the first
    // readiness observation must still be admitted before the next frame.
    drop(gate);
    view.request.wait_fixture_idle(|| {});
    let (committed, consumed) = view.source_result_readiness();
    assert_ne!(committed, consumed);
    assert_ne!(view.optional_work() & SOURCE_RESULTS_DIRTY, 0);
    assert!(buffer::StyledRows::visible_rows_styled(&mut view));
    assert!(view.paint_revision > paint);
    assert_eq!(view.source_result_readiness(), (committed, committed));
    fs::remove_file(path).unwrap();
}

#[test]
fn bounded_subscriber_drain_does_not_acknowledge_its_remaining_records() {
    let (mut view, path) = open_ready("source-bounded-publication", "rs", "fn first() {}\n", None);
    view.wait_for_frame_fixture();
    for _ in 0..3 {
        view.poll();
    }
    let result = HighlightResult::Chunk {
        epoch: view.highlight_epoch,
        chunk: 0,
        visible: None,
        rows: Ok(view.cache[&0].clone()),
        typed: None,
        syntax: view.worker_setup.syntax,
        approximate: false,
    };
    for _ in 0..=MAX_RESULTS_PER_POLL {
        drop(view.request.gate_fixture_publication(result.clone()));
        view.request.wait_fixture_idle(|| {});
    }
    let (committed, consumed) = view.source_result_readiness();
    assert_ne!(committed, consumed);
    assert!(view.poll());
    assert!(view.results_backlog);
    assert_eq!(view.source_result_readiness(), (committed, consumed));
    assert_ne!(view.optional_work() & SOURCE_RESULTS_DIRTY, 0);
    assert!(view.poll());
    assert!(!view.results_backlog);
    assert_eq!(view.source_result_readiness(), (committed, committed));
    fs::remove_file(path).unwrap();
}

#[test]
fn source_generation_is_published_before_waking_and_includes_cache_results() {
    let publications = AtomicU64::new(0);
    let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    assert!(publish_highlight_result_recorded(
        &send,
        1,
        true,
        &mut || {
            assert_eq!(publications.load(Ordering::Acquire), 1);
            assert_eq!(receive.try_recv(), Ok(1));
        },
        Some(&publications),
    ));
    let mut unexpected_wake = || panic!("quiet or failed publication woke");
    assert!(publish_highlight_result_recorded(
        &send,
        2,
        false,
        &mut unexpected_wake,
        Some(&publications),
    ));
    assert_eq!(publications.load(Ordering::Acquire), 2);
    assert_eq!(receive.try_recv(), Ok(2));
    drop(receive);
    assert!(!publish_highlight_result_recorded(
        &send,
        3,
        true,
        &mut unexpected_wake,
        Some(&publications),
    ));
    assert_eq!(publications.load(Ordering::Acquire), 2);
}

#[test]
fn source_actor_runs_with_managed_permit() {
    let (mut view, path) = open_ready("source-managed-permit", "rs", "fn main() {}\n", None);
    view.wait_for_frame_fixture();
    let (managed, release, result) = view.request.hold_fixture_permit();
    assert!(managed);
    release.send(()).unwrap();
    assert!(!result.recv_timeout(Duration::from_secs(10)).unwrap());
    drop(view);
    fs::remove_file(path).unwrap();
}

#[test]
fn source_actor_cancels_after_last_attached_window() {
    let (mut view, path) = open_ready("source-managed-owner", "rs", "fn main() {}\n", None);
    view.wait_for_frame_fixture();
    let peer = view.attached_view(54, 24);
    let token = view.highlight_worker_token();
    let (managed, release, result) = view.request.hold_fixture_permit();
    assert!(managed);
    drop(view);
    assert!(token.upgrade().is_some(), "peer retains the actor");
    drop(peer);
    release.send(()).unwrap();
    assert!(result.recv_timeout(Duration::from_secs(10)).unwrap());
    fs::remove_file(path).unwrap();
}

#[test]
fn parked_source_actor_exits_when_last_window_closes() {
    let (mut view, path) = open_ready("source-parked-owner", "rs", "fn main() {}\n", None);
    view.wait_for_frame_fixture();
    view.suspend_highlighting();
    view.request.wait_fixture_idle(|| {});
    let token = view.highlight_worker_token();
    drop(view);
    let deadline = Instant::now() + Duration::from_secs(10);
    while token.upgrade().is_some() {
        assert!(Instant::now() < deadline, "parked actor did not exit");
        thread::yield_now();
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn source_service_failed_start_closes_publication_and_arms_readiness() {
    let setup = worker_setup("fn main() {}\n", "failed-start.rs");
    let (outline_send, outline_receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
    WorkerJob::<()>::fail_next_start_for_test();
    let (demand, _results) = service::SourceService::start(
        setup,
        Arc::new(()),
        service::OutlineWork::new(outline_receive, Some(outline_send)),
    )
    .unwrap();
    assert_eq!(demand.publication_generation(), 1);
    demand.poll();
    assert!(demand.disconnected());
}

#[test]
fn source_worker_unwind_keeps_disconnect_collection_armed() {
    let publications = Arc::new(AtomicU64::new(0));
    let (send, receive) = mpsc::channel::<()>();
    let stopped = std::panic::catch_unwind({
        let publications = publications.clone();
        move || {
            let _completion = SourcePublicationEnd(Some(publications));
            let _sender = send;
            panic!("scripted source worker failure");
        }
    });
    assert!(stopped.is_err());
    assert_eq!(publications.load(Ordering::Acquire), 1);
    assert_eq!(receive.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[test]
fn demand_after_worker_failure_adopts_plain_rows_without_another_publication() {
    let (mut view, path) = open_ready(
        "source-after-worker-failure",
        "rs",
        "fn first() {}\nfn second() {}\n",
        None,
    );
    view.wait_for_frame_fixture();
    let worker = view.highlight_worker_token();
    view.request.stop_fixture_worker();
    // The existing token is held through worker teardown, after the sender
    // closes and the unwind publication is recorded. No sleep races a job.
    while worker.strong_count() > 1 {
        thread::yield_now();
    }
    view.poll();
    assert!(view.request.disconnected());
    view.suspend_highlighting();
    view.resume_highlighting();
    assert!(view.poll());
    assert!(view.pending.is_empty());
    assert!(!view.waiting());
    assert!(view.first_viewport_ready());
    assert!(view.error.as_ref().unwrap().contains("showing plain text"));
    fs::remove_file(path).unwrap();
}

/// Source work admitted by an otherwise idle pass: styling before and
/// after composition, then ordinary result collection. Setup, rendering,
/// terminal waiting and unrelated optional owners are excluded.
#[test]
#[ignore = "manual pinned source idle-pass instruction measurement"]
fn source_idle_pass_profile() {
    use std::hint::black_box;
    // Retention removes its build worktree; run from a checkout containing
    // the committed fixture instead of embedding the transient build path.
    let path = std::env::current_dir().unwrap().join("src/cli.rs");
    let link = FileLink {
        path,
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    for visible in [false, true] {
        let picker = visible.then_some(buffer::PickerRows {
            contents_only: true,
            rows: 10,
            current_line: false,
        });
        let mut view =
            SourceView::open_in_window(&link, &pere_lang::modes::RUST_MODE, 170, 48, picker)
                .unwrap();
        // Preview construction deliberately defers outline work. This
        // fixture settles it explicitly without changing Visible demand.
        view.start_outline();
        view.wait_for_frame_fixture();
        let now = Instant::now();
        let mut since = None;
        let mut pass = || {
            black_box(buffer::hold_for_styling(
                black_box(&mut view),
                &mut since,
                now,
            ));
            black_box(buffer::hold_for_styling(
                black_box(&mut view),
                &mut since,
                now,
            ));
            black_box(view.poll());
        };
        for _ in 0..100 {
            pass();
        }
        for sample in 0..3 {
            let (_, small) = crate::directory::profile_harness::sample(|| {
                for _ in 0..10_000 {
                    pass();
                }
            });
            let (_, large) = crate::directory::profile_harness::sample(|| {
                for _ in 0..20_000 {
                    pass();
                }
            });
            let instructions = large.instructions.unwrap() - small.instructions.unwrap();
            println!(
                "source_idle_pass visible={visible} sample={sample} instructions_per_pass={} allocations_per_pass={}",
                instructions as f64 / 10_000.0,
                large.allocations.saturating_sub(small.allocations) as f64 / 10_000.0
            );
        }
    }
}

#[test]
fn outline_terminal_failures_preserve_source_and_resolve_colours() {
    use buffer::PickerPanel;
    for failure in 0..3 {
        let source = "fn preserved() { let number = 42; }\n".repeat(100);
        let fixture = crate::test_fixtures::FixtureDir::new(&[("failure.rs", source.as_bytes())]);
        let path = fixture.path().join("failure.rs");
        let link = file_link(path.clone());
        let mut view = SourceView::open_in_window(
            &link,
            &pere_lang::modes::RUST_MODE,
            100,
            30,
            Some(buffer::PickerRows {
                contents_only: true,
                rows: 15,
                current_line: false,
            }),
        )
        .unwrap();
        assert!(!view.outline_ready);
        match failure {
            0 => WorkerJob::<()>::fail_next_start_for_test(),
            n => service::OUTLINE_FAILURE.set(n),
        }
        view.start_outline();
        view.request.wait_outline_job_for_test();
        view.request.wait_fixture_idle(|| {});
        // A terminal outline must be collected even after all syntax
        // publications have already been acknowledged.
        view.source_dirty = 0;
        view.publication_seen = view.request.publication_generation();
        view.poll();
        assert!(view.outline_ready, "terminal job left the outline pending");
        // Reload must observe the already-published error in its first
        // ordinary poll; no timeout or scheduling-dependent sleep is needed.
        let error = reload::ready_outline(&mut view, &WorkerPermit::for_test()).unwrap_err();
        let expected = match failure {
            0 => "Could not start Source outline worker: scripted start failure",
            1 => "scripted outline error",
            _ => "scripted outline panic",
        };
        assert!(error.contains(expected), "{error}");
        assert!(view.outline_ready);
        assert_eq!(view.no_outline_message(), Some(error.as_str()));
        view.named_input_command(super::super::keymap::Command::ToggleTree);
        assert_eq!(view.echo_message(), Some(error.as_str()));
        view.set_picker(None);
        view.wait_until("exact syntax after outline failure", |view| {
            view.first_viewport_ready() && !view.waiting() && view.approximate.is_empty()
        });
        assert!(view.row_styled(1));
        assert!(pere_text::strip_ansi(&view.cache[&0][0]).contains("fn preserved()"));
        let mut peer = view.attached_view(54, 30);
        peer.poll();
        assert_eq!(peer.no_outline_message(), Some(error.as_str()));
    }
}

/// Writes `text` to a per-process temporary file named after `name` and
/// `extension`, and returns it with a plain link to it.
pub(super) fn temp_source(
    name: &str,
    extension: &str,
    text: impl AsRef<[u8]>,
) -> (PathBuf, FileLink) {
    let path = std::env::temp_dir()
        .join(format!("pere-{name}-{}", std::process::id()))
        .with_extension(extension);
    std::fs::write(&path, text).unwrap();
    let link = file_link(path.clone());
    (path, link)
}

/// Opens a forward search on `view` for `query` and starts its work.
pub(super) fn search_for(view: &mut SourceView, query: &str) {
    view.start_search(false);
    view.search_mut().unwrap().query = query.into();
    view.refresh_search();
}

fn open_ready(
    name: &str,
    extension: &str,
    source: &str,
    line: Option<usize>,
) -> (SourceView, PathBuf) {
    let (path, link) = temp_source(name, extension, source);
    let link = FileLink { line, ..link };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    (view, path)
}

fn key(view: &mut SourceView, code: KeyCode, modifiers: KeyModifiers) {
    view.handle(Event::Key(KeyEvent::new(code, modifiers)));
    view.wait_for_search_work();
    view.wait_tree_labels();
}

/// A closure that sweeps the symbol tree point down and back up, drawing and
/// presenting a `width` by 30 frame each step, reusing its buffers.
fn tree_redraw_sweep(width: usize) -> impl FnMut(&mut SourceView) {
    let mut frame = Canvas::default();
    let mut presenter = super::super::ScreenPresenter::default();
    let mut output = Vec::with_capacity(65536);
    move |view| {
        for step in 0..40 {
            view.symbol_tree()
                .move_point(if step < 20 { 1 } else { -1 });
            frame.begin_frame(width, 30);
            view.draw(&mut frame).unwrap();
            output.clear();
            presenter.present(&mut output, &mut frame).unwrap();
        }
    }
}

/// Presses `t` until the symbol tree is the whole window: the first press
/// can only leave a companion focus that is already open.
fn focus_tree(view: &mut SourceView) {
    key(view, KeyCode::Char('t'), KeyModifiers::NONE);
    if !view.tree_only() {
        key(view, KeyCode::Char('t'), KeyModifiers::NONE);
    }
}

/// Rust with a short function (`short`, two lines) and a long one
/// (`long`, taller than any window) between filler, and in the symbol
/// tree a function (`leaf`) and a module (`many`) whose methods fill
/// more than the tree's window, both away from its ends.
fn jump_source() -> String {
    let filler = |name: &str| format!("fn {name}() {{\n{}}}\n", "    let x = 1;\n".repeat(40));
    let many: String = (0..40)
        .map(|index| format!("    fn method{index}() {{}}\n"))
        .collect();
    format!(
        "{}{}fn short() {{\n}}\nfn long() {{\n{}}}\nfn leaf() {{}}\n{}mod many {{\n{many}}}\n{}",
        (0..20)
            .map(|index| format!("fn top{index}() {{}}\n"))
            .collect::<String>(),
        filler("before"),
        "    let y = 2;\n".repeat(60),
        filler("middle"),
        filler("after"),
    )
}

/// The line of the first source line starting with `prefix`.
fn line_starting(source: &str, prefix: &str) -> usize {
    source
        .lines()
        .position(|line| line.starts_with(prefix))
        .unwrap()
        + 1
}

/// Where the placement rule puts a symbol: centred when it fits
/// (`fits`), else one fifth down, in a window `rows` tall.
fn placed_row(rows: usize, fits: bool) -> usize {
    if fits { rows / 2 } else { rows / 5 }
}

fn assert_placed(view: &SourceView, line: usize, fits: bool) {
    assert_eq!(view.point, line);
    // Below the top of the file the header covers the first logical row.
    assert_eq!(
        view.visible_row() - view.frame_layout().content_top(view.top),
        placed_row(view.viewport(), fits),
        "line {line}"
    );
}

#[test]
fn a_source_link_centres_a_short_symbol_and_puts_a_long_one_one_fifth_down() {
    let source = jump_source();
    let (mut view, path) = open_ready("jump-link", "rs", &source, None);
    for (prefix, fits) in [("fn short", true), ("fn long", false)] {
        let line = line_starting(&source, prefix);
        view.land_on_link(line, None, None);
        assert_placed(&view, line, fits);
    }
    // A line inside a symbol is centred.
    view.land_on_link(line_starting(&source, "fn long") + 30, None, None);
    assert_placed(&view, line_starting(&source, "fn long") + 30, true);
    std::fs::remove_file(path).unwrap();
    // A file opened at the symbol is placed by the same rule.
    let line = line_starting(&source, "fn long");
    let (view, path) = open_ready("jump-open", "rs", &source, Some(line));
    assert_placed(&view, line, false);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn sibling_motion_in_a_source_view_places_by_the_jump_rule() {
    let source = jump_source();
    let (mut view, path) = open_ready("jump-sibling", "rs", &source, None);
    let short = line_starting(&source, "fn short");
    let long = line_starting(&source, "fn long");
    view.land_on_link(short, None, None);
    key(&mut view, KeyCode::Char('l'), KeyModifiers::NONE);
    assert_placed(&view, long, false);
    key(&mut view, KeyCode::Char('h'), KeyModifiers::NONE);
    assert_placed(&view, short, true);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn pending_companion_summon_waits_for_complete_outline() {
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            "pending-companion",
            "rs",
            "fn first() {}\nfn second() {}\n",
            None,
        );
        view.resize(width, 30);
        let outline = PreparedOutline {
            symbols: take(&mut view.outline),
            parents: take(&mut view.outline_parents),
            at_line: take(&mut view.outline_at_line),
        };
        view.outline_ready = false;
        view.named_input_command(Command::ToggleTree);
        let mut frame = Canvas::new(width, 30);
        view.draw(&mut frame).unwrap();
        let screen = (0..30)
            .map(|row| frame.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!screen.contains("Parsing outline"), "{screen}");
        assert!(
            !view
                .echo_message()
                .is_some_and(|text| text.contains("still loading"))
        );
        assert!(!view.tree.shown);
        view.adopt_outline(Ok(Arc::new(outline)), Some(true));
        frame.begin_frame(width, 30);
        view.draw(&mut frame).unwrap();
        let screen = (0..30)
            .map(|row| frame.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("first"), "{screen}");
        assert!(view.tree.shown);
        view.named_input_command(Command::HideTree);
        let outline = PreparedOutline {
            symbols: take(&mut view.outline),
            parents: take(&mut view.outline_parents),
            at_line: take(&mut view.outline_at_line),
        };
        view.outline_ready = false;
        view.named_input_command(Command::ToggleTree);
        view.named_input_command(Command::ToggleTree);
        view.adopt_outline(Ok(Arc::new(outline)), Some(true));
        assert!(!view.tree.shown, "second toggle cancels the summon");
        view.install_outline(prepare_outline(Vec::new(), view.total, view.major_mode));
        view.set_tree_only(true);
        frame.begin_frame(width, 30);
        view.draw(&mut frame).unwrap();
        let screen = (0..30)
            .map(|row| frame.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("No symbols found"), "{screen}");
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn pending_companion_respects_search_and_focus_requests() {
    for width in [100, 54] {
        let (mut view, path) = open_ready("pending-search", "rs", "fn first() {}\n", None);
        view.resize(width, 30);
        let outline = PreparedOutline {
            symbols: take(&mut view.outline),
            parents: take(&mut view.outline_parents),
            at_line: take(&mut view.outline_at_line),
        };
        view.outline_ready = false;
        view.named_input_command(Command::ToggleTree);
        view.named_input_command(Command::IsearchForward);
        view.adopt_outline(Ok(Arc::new(outline)), Some(true));
        assert!(
            !view.tree.shown,
            "search keeps its contents at width {width}"
        );
        assert!(view.search().is_some());
        assert!(view.pending_companion.is_none());
        fs::remove_file(path).unwrap();

        let (mut view, path) = open_ready("pending-focus", "rs", "fn first() {}\n", None);
        view.resize(width, 30);
        let outline = PreparedOutline {
            symbols: take(&mut view.outline),
            parents: take(&mut view.outline_parents),
            at_line: take(&mut view.outline_at_line),
        };
        view.outline_ready = false;
        view.named_input_command(Command::ToggleTree);
        focus_companion(&mut view, true, false);
        view.adopt_outline(Ok(Arc::new(outline)), Some(true));
        assert!(
            view.tree.shown && view.tree_only(),
            "focus request at width {width}"
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn styling_adopts_outline_before_resolving_pending_companion() {
    for width in [100, 54] {
        for selected in [true, false] {
            let (mut view, path) = open_ready("pending-style", "rs", "fn first() {}\n", None);
            view.resize(width, 30);
            assert!(view.request.outline().is_some());
            view.outline_ready = false;
            view.named_input_command(Command::ToggleTree);
            buffer::StyledRows::visible_rows_styled(&mut view);
            assert!(
                view.outline_ready,
                "styling must adopt the ready outline at {width}"
            );
            assert!(!view.tree.shown);
            assert!(view.pending_companion.is_some());
            assert_ne!(view.optional_work() & SOURCE_RESULTS_DIRTY, 0);
            if selected {
                view.poll();
            } else {
                view.poll_parked();
            }
            assert_eq!(view.tree.shown, selected, "selection at width {width}");
            assert!(view.pending_companion.is_none());
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn pending_companion_is_dropped_under_frame_overlays() {
    for width in [100, 54] {
        for palette in [true, false] {
            let fixture = Fixture::new("pending-companion-overlay");
            let mut session = rust_session(&fixture, width);
            let view = session.navigation.source_view.as_mut().unwrap();
            assert!(view.request.outline().is_some());
            view.outline_ready = false;
            view.named_input_command(Command::ToggleTree);
            if palette {
                let picker = CommandPalette::new(&session.frame.input.keymap, &RUST_MODE);
                picker.adjust_viewport(
                    &mut session.navigation.app,
                    &mut session.navigation.source_view,
                    30,
                );
                session.frame.input.overlay = Overlay::CommandPalette(picker);
            } else {
                let mut picker = FilePicker::marked_buffers(
                    &session.navigation.current_path,
                    &[],
                    session.navigation.key(),
                );
                picker.adjust_viewport(&mut session.navigation, 30);
                session.frame.input.overlay = Overlay::FilePicker(Box::new(picker));
            }
            assert!(
                session
                    .navigation
                    .source_view
                    .as_ref()
                    .unwrap()
                    .input_mode()
                    .is_none()
            );
            session.frame.optional_dirty |= SOURCE_RESULTS_DIRTY;
            update_optional_work(&mut session, SOURCE_RESULTS_DIRTY);
            let view = session.navigation.source_view.as_ref().unwrap();
            assert!(view.outline_ready);
            assert!(!view.tree.shown, "overlay={palette}, width={width}");
            assert!(view.pending_companion.is_none());
        }
    }
}

#[test]
fn pending_companion_is_dropped_when_another_window_is_selected() {
    for width in [100, 54] {
        let fixture = Fixture::new("pending-companion-window");
        let mut session = rust_session(&fixture, width);
        session
            .navigation
            .source_view
            .as_mut()
            .unwrap()
            .wait_for_frame_fixture();
        session.run_window_command(Command::SplitWindowBelow);
        let origin = session.navigation.selected_window_ref();
        let view = session.navigation.source_view.as_mut().unwrap();
        assert!(view.request.outline().is_some());
        view.outline_ready = false;
        view.named_input_command(Command::ToggleTree);
        session.run_window_command(Command::OtherWindow);
        assert_ne!(session.navigation.selected_window_ref(), origin);
        session.poll_other_windows();
        session.run_window_command(Command::OtherWindow);
        assert_eq!(session.navigation.selected_window_ref(), origin);
        let view = session.navigation.source_view.as_mut().unwrap();
        assert!(view.outline_ready);
        assert!(!view.tree.shown);
        assert!(view.pending_companion.is_none());
    }
}

#[test]
fn a_source_jump_before_the_outline_arrives_is_placed_again_when_it_does() {
    let source = jump_source();
    let line = line_starting(&source, "fn long");
    let (mut view, path) = open_ready("jump-early", "rs", &source, None);
    // The symbols as the background parse hands them over, taken back
    // so the jump comes first.
    let outline = PreparedOutline {
        symbols: std::mem::take(&mut view.outline),
        parents: std::mem::take(&mut view.outline_parents),
        at_line: std::mem::take(&mut view.outline_at_line),
    };
    view.outline_ready = false;
    view.land_on_link(line, None, None);
    // With no symbols yet the line is one row: centred.
    assert_placed(&view, line, true);
    view.install_outline(outline);
    assert_placed(&view, line, false);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_symbol_search_places_its_match_by_the_jump_rule() {
    let source = jump_source();
    for (query, prefix, fits) in [("short", "fn short", true), ("long", "fn long", false)] {
        let (mut view, path) = open_ready("jump-mt", "rs", &source, Some(1));
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        for ch in query.chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_placed(&view, line_starting(&source, prefix), fits);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_mark_landing_places_it_by_the_jump_rule() {
    use super::super::buffer::LandOnMark;
    let source = jump_source();
    let (mut view, path) = open_ready("jump-mark", "rs", &source, None);
    for (prefix, fits) in [("fn short", true), ("fn long", false)] {
        let line = line_starting(&source, prefix);
        let mark = FileMark::source(&path, None, Mark::source(None, line, 1, 0));
        assert!(view.land_on_mark(&mark));
        assert_placed(&view, line, fits);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn symbol_tree_search_places_its_match_by_the_jump_rule() {
    let source = jump_source();
    for (query, label, fits) in [("leaf", "fn leaf", true), ("many", "mod many", false)] {
        let (mut view, path) = open_ready("jump-tree", "rs", &source, Some(1));
        focus_tree(&mut view);
        key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
        for ch in query.chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.outline[view.tree.cursor].label, label);
        assert_eq!(
            view.tree.cursor - view.tree.top,
            placed_row(view.tree_rows(), fits),
            "{query}"
        );
        std::fs::remove_file(path).unwrap();
    }
}

/// Rust and plain text source views draw point's row through the one
/// highlight: the first content cell takes the line face once point
/// moves, the row's text is unchanged, and a search swaps in the source
/// search face.
#[test]
fn source_views_draw_one_current_line() {
    use super::super::current_line::cell_background;
    for (name, extension, source) in [
        (
            "line-rust",
            "rs",
            "fn first() {}\nfn second() {}\nfn third() {}\n",
        ),
        ("line-text", "txt", "first line\nsecond line\nthird line\n"),
    ] {
        let (mut view, path) = open_ready(name, extension, source, None);
        let draw = |view: &mut SourceView| {
            let mut frame = Canvas::new(80, 24);
            view.draw(&mut frame).unwrap();
            frame
        };
        let frame = draw(&mut view);
        // No header row at the top of the file: row 1 draws line 2.
        assert_eq!(cell_background(&frame, 0, 0), None, "{extension}");
        let before = frame.row_text(1);
        view.go_to(2);
        let frame = draw(&mut view);
        assert_eq!(frame.row_text(1), before, "{extension}: text unchanged");
        assert_eq!(cell_background(&frame, 1, 0), faces::SELECTED_LINE.bg);
        for x in [1, 78, 79] {
            assert_eq!(
                cell_background(&frame, 1, x),
                None,
                "{extension}: column {x}"
            );
        }
        assert_eq!(cell_background(&frame, 0, 0), None, "{extension}");
        key(&mut view, KeyCode::Char('/'), KeyModifiers::NONE);
        assert!(view.search().is_some(), "{extension}");
        let frame = draw(&mut view);
        assert_eq!(
            cell_background(&frame, 1, 0),
            faces::SEARCH_SELECTED_RESULT.bg,
            "{extension}: searching"
        );
        assert_eq!(
            cell_background(&frame, 1, 78),
            faces::SEARCH_SELECTED_RESULT.bg
        );
        std::fs::remove_file(path).unwrap();
    }
}

/// The symbol tree's selected row takes the tree's line face, and the
/// tree search face while a tree search runs.
#[test]
fn source_tree_selection_uses_the_tree_line() {
    use super::super::current_line::cell_background;
    let source = "fn first() {}\nfn second() {}\n";
    let (mut view, path) = open_ready("line-tree", "rs", source, None);
    view.set_tree_only(true);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let row = 1 + view.tree.cursor - view.tree.top;
    assert_eq!(cell_background(&frame, row, 0), faces::SELECTED_LINE.bg);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn alt_arrows_fold_and_unfold_every_nested_symbol() {
    let source = "impl Thing {\n    fn a() {\n        let x = 1;\n    }\n    fn b() {\n        let y = 2;\n    }\n}\nfn lone() {\n    let z = 3;\n}\n";
    let (mut view, path) = open_ready("child-folds", "rs", source, Some(1));
    let lines: Vec<_> = view.outline.iter().map(|symbol| symbol.line).collect();
    assert_eq!(lines, [1, 2, 5, 9]);
    let visible = |view: &SourceView| {
        (0..view.visible.len)
            .filter_map(|row| view.visible.line_at(row))
            .collect::<Vec<_>>()
    };
    // On the impl: both methods fold, the impl stays open.
    key(&mut view, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(
        view.folded,
        Folds::from([1, 2].map(|index| fold_key(&view.outline[index])))
    );
    assert_eq!(visible(&view), [1, 2, 5, 8, 9, 10, 11]);
    key(&mut view, KeyCode::Left, KeyModifiers::ALT);
    assert!(view.folded.is_empty());
    // Inside a method, which has nothing nested in it.
    view.jump_to(3);
    key(&mut view, KeyCode::Right, KeyModifiers::ALT);
    assert!(view.folded.is_empty());
    assert_eq!(view.echo_message(), Some("No nested symbols"));
    // A top-level symbol with nothing nested applies to the whole file.
    view.jump_to(10);
    key(&mut view, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(
        view.folded,
        Folds::from([0, 1, 2, 3].map(|index| fold_key(&view.outline[index])))
    );
    assert_eq!(visible(&view), [1, 9]);
    assert_eq!(view.point, 9);
    key(&mut view, KeyCode::Left, KeyModifiers::ALT);
    assert!(view.folded.is_empty());
    // Plain arrows still fold and unfold only the symbol at point.
    key(&mut view, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        view.folded,
        Folds::from([3].map(|index| fold_key(&view.outline[index])))
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn folding_an_ancestor_of_the_zoom_keeps_the_zoomed_lines() {
    let symbols = vec![
        Symbol {
            line: 1,
            end_line: 100,
            ..Symbol::default()
        },
        Symbol {
            line: 10,
            end_line: 20,
            depth: 1,
            ..Symbol::default()
        },
    ];
    let visible = VisibleLines::rebuild(
        100,
        &symbols,
        &Folds::from([fold_key(&symbols[0])]),
        Some(1),
    );
    assert_eq!(visible.len, 11);
    assert_eq!(visible.line_at(0), Some(10));
}

#[test]
fn xref_point_bytes_count_invalid_runs_as_one_character() {
    // "a", a truncated three-byte sequence that lossy decoding shows as
    // one replacement character, "λ", "b": columns 1 to 4.
    let line = b"a\xe2\x82\xce\xbbb";
    assert_eq!(String::from_utf8_lossy(line).chars().count(), 4);
    assert_eq!(super::char_offset(line, 0), 0);
    assert_eq!(super::char_offset(line, 1), 1);
    assert_eq!(super::char_offset(line, 2), 3);
    assert_eq!(super::char_offset(line, 3), 5);
    assert_eq!(super::char_offset(line, 9), line.len());
    assert_eq!(super::char_offset(b"\tx", 1), 1);
}

#[test]
fn click_columns_count_characters_through_tabs() {
    assert_eq!(char_column_at("\tlet x", &[], 3), 1);
    assert_eq!(char_column_at("\tlet x", &[], 4), 2);
    assert_eq!(char_column_at("\tlet x", &[], 8), 6);
    assert_eq!(char_column_at("\tlet x", &[], 40), 7);
    let (mut view, path) = open_ready("tab-column", "rs", "fn a() {\n\tlet value = 1;\n}\n", None);
    // No header row at the top of the file: screen row 1 is line 2.
    view.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 8,
        row: 1,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(view.point, 2);
    // Display column 8 is the `v` of `value`, the sixth character.
    assert_eq!(view.editor_column(), 6);
    assert_eq!(view.xref_context().column, Some(6));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn tree_click_on_the_modeline_row_selects_nothing() {
    let source: String = (0..60).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let (mut view, path) = open_ready("tree-modeline-click", "rs", &source, None);
    focus_tree(&mut view);
    assert!(view.tree_only());
    let selected = view.tree.cursor;
    let modeline = view.tree_rows() + 1;
    view.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 4,
        row: modeline as u16,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(view.tree.cursor, selected);
    view.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 4,
        row: 3,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(view.tree.cursor, view.tree.top + 2);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn tree_selects_the_symbol_the_header_shows() {
    let source = "fn outer() {\n    fn inner() {}\n    let x = 1;\n}\n";
    let (mut view, path) = open_ready("tree-current", "rs", source, Some(3));
    assert_eq!(
        view.outline[view.current_symbol_index().unwrap()].label,
        "fn outer"
    );
    focus_tree(&mut view);
    assert_eq!(view.outline[view.tree.cursor].label, "fn outer");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cancelled_previews_restore_folds_and_zoom() {
    let source = "fn first() {\n    let needle = 1;\n}\nfn second() {\n    let other = 2;\n}\n";
    let (mut view, path) = open_ready("preview-folds", "rs", source, Some(4));
    view.set_fold(0, Some(true));
    assert!(view.folded.contains(&fold_key(&view.outline[0])));
    let origin = (view.point, view.top);
    // Isearch into the folded body, then cancel.
    key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
    for ch in "needle".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(view.point, 2);
    assert!(!view.folded.contains(&fold_key(&view.outline[0])));
    key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
    assert!(view.folded.contains(&fold_key(&view.outline[0])));
    assert_eq!((view.point, view.top), origin);
    // Imenu out of a zoom, then cancel.
    view.zoom_to(1);
    let origin = (view.point, view.top);
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    for ch in "first".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(view.point, 1);
    assert_eq!(view.zoom, None);
    key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(view.zoom, Some(1));
    assert!(view.folded.contains(&fold_key(&view.outline[0])));
    assert_eq!((view.point, view.top), origin);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn symbol_links_fall_back_to_text_and_still_open() {
    for (extension, search, line, notice) in [
        ("txt", "symbol:needle", 2, "no outline"),
        ("rs", "symbol:missing/needle", 2, "not found"),
        ("rs", "symbol:absent", 1, "not found"),
    ] {
        let (path, link) = temp_source(
            "symbol-fallback",
            extension,
            "fn start() {}\n// needle here\n",
        );
        let link = FileLink {
            search: Some(search.to_owned()),
            ..link
        };
        let view = SourceView::open(&link, 80, 24).unwrap();
        assert_eq!(view.point, line, "{search}");
        assert!(view.echo_message().unwrap().contains(notice), "{search}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn imenu_picker_filters_nested_symbols_and_restores_on_cancel() {
    let (path, link) = temp_source(
        "imenu",
        "rs",
        "mod api {\n struct Item;\n impl Item { fn run(&self) {} }\n}\n",
    );
    let link = FileLink {
        line: Some(4),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.wait_for_outline();
    assert!(
        view.outline
            .iter()
            .any(|symbol| symbol.depth > 0 && symbol.label.contains("run"))
    );
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::ALT,
    )));
    view.wait_for_search_work();
    for c in "api run".chars() {
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
    }
    assert_eq!(view.picker.as_ref().unwrap().matches.len(), 1);
    assert_eq!(view.point, 3);
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    view.wait_for_search_work();
    assert_eq!(view.point, 4);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_marks_support_back() {
    let source = (1..=40)
        .map(|line| format!("let item_{line} = {line};\n"))
        .collect::<String>();
    let (path, link) = temp_source("source-marks", "rs", source);
    let link = FileLink {
        line: Some(10),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
    view.handle(key(KeyCode::Char('g')));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Char('G')));
    view.wait_for_search_work();
    assert_eq!(
        view.marks
            .iter()
            .map(|mark| mark.source_line)
            .collect::<Vec<_>>(),
        vec![10, 1]
    );
    // Back pops the view's own marks, newest first.
    view.named_input_command(Command::PopMark);
    view.wait_for_search_work();
    assert_eq!(view.point, 1);
    assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(1));
    view.named_input_command(Command::PopMark);
    view.wait_for_search_work();
    assert_eq!(view.point, 10);
    assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(10));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_link_marks_skip_landing_only_while_still_there() {
    let (path, link) = temp_source(
        "source-link-marks",
        "rs",
        "fn a() {}\nfn b() {}\nfn c() {}\n",
    );
    let link = FileLink {
        line: Some(1),
        search: Some("fn b()".into()),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.record_link_origin();
    view.go_to(2);
    view.record_link_landing();
    let pulse = view.link_flash.as_ref().unwrap();
    assert_eq!(pulse.line, 2);
    let started = pulse.started;
    assert!(!view.expire_link_flash(started + Duration::from_millis(8)));
    assert!(view.expire_link_flash(started + Duration::from_millis(16)));
    assert!(view.expire_link_flash(started + Duration::from_millis(800)));
    assert_eq!(view.marks.len(), 1);
    view.named_input_command(Command::PopMark);
    view.wait_for_search_work();
    assert_eq!(view.point, 1);
    view.record_link_origin();
    view.go_to(2);
    view.record_link_landing();
    view.go_to(3);
    view.named_input_command(Command::PopMark);
    view.wait_for_search_work();
    assert_eq!(view.point, 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn imenu_accept_and_mouse_selection_push_source_marks() {
    let (path, link) = temp_source(
        "source-mark-input",
        "rs",
        "// start\nfn target() {}\nfn later() {}\n",
    );
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::ALT,
    )));
    view.wait_for_search_work();
    key(&mut view, KeyCode::Down, KeyModifiers::NONE);
    let epoch = view.cursor_visibility.motion_epochs().0;
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    view.wait_for_search_work();
    assert!(view.cursor_visibility.motion_epochs().0 > epoch);
    assert_eq!(view.point, 2);
    assert_eq!(view.marks.last().unwrap().source_line, 1);
    let layout = view.frame_layout();
    let mouse_row = layout.rects.body.y + (2usize.saturating_sub(layout.content_top(view.top)));
    view.handle(Event::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: mouse_row as u16,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(view.point, 3);
    assert_eq!(view.marks.last().unwrap().source_line, 2);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn imenu_mouse_wheel_and_click_select_visible_results() {
    let (path, link) = temp_source(
        "imenu-mouse",
        "rs",
        "fn first() {}\nfn second() {}\nfn third() {}\n",
    );
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::ALT,
    )));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().matches.len(), 3);
    let mouse = |kind, row| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    view.handle(mouse(MouseEventKind::ScrollDown, 8));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, 1);
    assert_eq!(view.point, 2);
    let first_result = view.frame_layout().frame_panel().candidates.y as u16;
    view.handle(mouse(MouseEventKind::Down(MouseButton::Left), first_result));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, 0);
    assert_eq!(view.point, 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_tree_shows_symbols_and_enter_jumps_with_a_mark() {
    let (path, link) = temp_source(
        "source-tree",
        "rs",
        "mod inner {\n    pub fn first() {}\n    pub fn second() {}\n}\n",
    );
    let link = FileLink {
        line: Some(2),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
    view.handle(key(KeyCode::Char('t')));
    view.wait_for_search_work();
    if !view.tree_only() {
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
    }
    assert!(view.tree_only());
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    let frame = pere_text::strip_ansi(&frame.ansi());
    assert!(frame.contains("fn first"));
    assert!(frame.contains("fn second"));
    view.handle(Event::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 0,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Enter));
    view.wait_for_search_work();
    assert!(!view.tree_only());
    assert_eq!(view.point, 3);
    assert_eq!(view.marks.last().unwrap().source_line, 2);
    view.handle(key(KeyCode::Char('t')));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Esc));
    view.wait_for_search_work();
    assert!(!view.tree_only());
    assert_eq!(view.point, 3);
    view.handle(key(KeyCode::Char('t')));
    view.wait_for_search_work();
    assert!(!view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
    ))));
    assert!(!view.tree_only());
    let enclosing = std::iter::successors(view.header_entry(HeaderAnchor::Point, &()), |entry| {
        view.outline_parent(*entry, &())
    });
    assert_eq!(enclosing.count(), 2);
    view.handle(Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::ALT,
    )));
    view.wait_for_search_work();
    for ch in "inner".chars() {
        view.handle(key(KeyCode::Char(ch)));
        view.wait_for_search_work();
    }
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!(appearance::has_background(&frame, [139, 0, 0]));
    view.handle(key(KeyCode::Esc));
    view.wait_for_search_work();
    assert!(!view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
    ))));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_isearch_accepts_and_cancels_with_marks() {
    let source = (1..=40)
        .map(|line| format!("let item_{line} = {line};\n"))
        .collect::<String>();
    let (path, link) = temp_source("source-search", "rs", source);
    let link = FileLink {
        line: Some(10),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let key = |code, modifiers| Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
    view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    assert_eq!(view.picker_rows(), 4);
    assert!(view.search().unwrap().matches.is_empty());
    for ch in "item_20".chars() {
        view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    assert_eq!(
        view.picker_rows(),
        4,
        "matches use the shared search height"
    );
    assert_eq!(view.point, 20);
    assert_eq!(view.search().unwrap().matches, vec![20]);
    for _ in "item_20".chars() {
        view.handle(key(KeyCode::Backspace, KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    assert_eq!(view.picker_rows(), 4);
    assert_eq!(
        view.point, 10,
        "clearing isearch restores its starting point"
    );
    for ch in "item_20".chars() {
        view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    let epoch = view.cursor_visibility.motion_epochs().0;
    view.handle(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(view.cursor_visibility.motion_epochs().0 > epoch);
    view.wait_for_search_work();
    assert!(view.search().is_none());
    assert_eq!(view.marks.last().unwrap().source_line, 10);
    view.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    for ch in "item_30".chars() {
        view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    assert_eq!(view.point, 30);
    view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    assert!(view.search().is_none());
    assert_eq!(view.point, 20);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_isearch_line_faces_keep_origin_through_repeat_wrap_resize_and_direction() {
    let text = format!(
        "// Heading\n// needle BEFORE\n// gap\n// needle ORIGIN {} needle\n// gap\n// needle AFTER\n",
        "padding ".repeat(7)
    );
    let text = text.as_str();
    for width in [100, 54] {
        for reverse in [false, true] {
            let link = FileLink {
                line: Some(4),
                ..file_link("origin.rs")
            };
            let mut view =
                view_from_text(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, text, width, 30);
            let mut mark = view.current_mark();
            mark.exact = crate::position::LiteralPosition::new(
                &view.resource,
                text.find("ORIGIN").unwrap(),
                Affinity::After,
            )
            .map(SnapshotPosition::Literal);
            mark.source_column = 11;
            view.restore_mark(mark);
            assert_eq!(
                view.source_point().unwrap().byte(),
                text.find("ORIGIN").unwrap()
            );
            view.start_search(reverse);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            view.wait_for_search_work();
            let original = view.search().unwrap().origin.clone();
            let check = |view: &mut SourceView, reverse: bool| {
                let mut canvas = Canvas::new(view.width, view.height);
                view.draw(&mut canvas).unwrap();
                let rect = view.frame_layout().panel.candidates;
                let expected = if view.search().unwrap().query == "needle ORIGIN" {
                    vec![(4, false), (4, false), (4, false)]
                } else {
                    vec![(2, !reverse), (4, false), (4, false), (6, reverse)]
                };
                assert_eq!(
                    super::super::search_ui::result_line_faces(
                        &canvas,
                        rect.y..rect.y + rect.height
                    ),
                    expected
                );
                assert_eq!(view.search().unwrap().origin, original);
            };
            for _ in 0..9 {
                check(&mut view, reverse);
                view.handle(Event::Key(KeyEvent::new(
                    KeyCode::Char(if reverse { 'r' } else { 's' }),
                    KeyModifiers::CONTROL,
                )));
                view.wait_for_search_work();
            }
            view.search_mut().unwrap().query = "needle ORIGIN".into();
            view.refresh_search();
            view.wait_for_search_work();
            check(&mut view, reverse);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            view.wait_for_search_work();
            let old_rows = view.visible.len;
            view.resize(if width == 100 { 54 } else { 100 }, 30);
            assert_ne!(view.visible.len, old_rows, "resize changes wrapped rows");
            check(&mut view, reverse);
            view.handle(Event::Key(KeyEvent::new(
                KeyCode::Char(if reverse { 's' } else { 'r' }),
                KeyModifiers::CONTROL,
            )));
            view.wait_for_search_work();
            check(&mut view, !reverse);
            view.handle(Event::Key(KeyEvent::new(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL,
            )));
            view.wait_for_search_work();
            assert!(view.search().is_none());
            assert_eq!(view.point, 4);
            view.land_on_link(6, None, None);
            search_for(&mut view, "needle");
            view.wait_for_search_work();
            let mut canvas = Canvas::new(view.width, view.height);
            view.draw(&mut canvas).unwrap();
            let rect = view.frame_layout().panel.candidates;
            assert_eq!(
                super::super::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                vec![(2, true), (4, true), (4, true), (6, false)]
            );
        }
    }
}

#[test]
fn source_search_reaches_wrapped_results_and_preserves_selection_on_reverse() {
    let (path, link) = temp_source(
        "source-search-order",
        "rs",
        "// root\n// needle one\n// needle two\n// needle three\n// needle four\n",
    );
    let link = FileLink {
        line: Some(3),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
    for _ in 0..3 {
        view.step_search(1, false);
        view.wait_for_search_work();
    }
    assert_eq!(view.point, 2);
    assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
    view.step_search(1, false);
    view.wait_for_search_work();
    assert_eq!(view.point, 3);
    view.switch_search_direction(true);
    view.wait_for_search_work();
    assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
    assert_eq!(view.point, 3);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_search_lists_lines_matching_every_component_in_any_order() {
    let (path, link) = temp_source(
        "source-search-orderless",
        "rs",
        "// root\n// needle one\n// needle two\n// two needles\n",
    );
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.start_search(false);
    let mut matched = |query: &str| {
        view.search_mut().unwrap().query = query.to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        let mut lines = view.search().unwrap().matches.clone();
        lines.sort_unstable();
        lines
    };
    assert_eq!(matched("needle"), [2, 3, 4]);
    assert_eq!(matched("two needle"), [3, 4]);
    assert_eq!(matched("needle two"), [3, 4]);
    assert_eq!(matched("!two needle"), [2]);
    assert_eq!(matched("^// r"), [1]);
    assert_eq!(matched(",nt"), [3]);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn same_line_search_selection_requests_newly_exposed_candidate_chunks() {
    use super::super::buffer::StyledRows;

    let source = format!(
        "// {}\n{}// needle\n",
        "needle ".repeat(30),
        "// filler\n".repeat(600)
    );
    for width in [100, 54] {
        let (mut view, path) = open_ready(
            &format!("search-candidate-demand-{width}"),
            "rs",
            &source,
            None,
        );
        view.resize(width, 24);
        view.wait_until("initial full cache", |view| view.fully_cached);
        view.suspend_highlighting();
        view.resume_highlighting();
        assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        view.wait_until("settled initial search demand", |view| {
            view.pending.is_empty() && view.first_viewport_ready()
        });
        let chunk = (602 - 1) / CHUNK;
        assert!(!view.row_exact(602));
        assert!(!view.pending.contains(&chunk));
        assert!(!view.visible_mark_chunks().contains(&chunk));
        let top = view.top;
        for _ in 0..29 {
            view.step_search(1, true);
            view.wait_for_search_work();
            assert_eq!(view.point, 1, "selection stays among first-line matches");
            assert_eq!(view.top, top, "contents viewport does not move");
            if view.visible_mark_chunks().contains(&chunk) {
                view.visible_rows_styled();
                assert!(
                    view.row_exact(602) || view.pending.contains(&chunk),
                    "newly exposed candidate line 602 needs exact or pending syntax"
                );
                break;
            }
        }
        assert!(view.visible_mark_chunks().contains(&chunk));
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_isearch_steps_between_same_line_occurrences_in_both_directions() {
    let text = "// needle needle needle\n";
    let (path, link) = temp_source("source-search-occurrences", "rs", text);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    assert_eq!(view.search().unwrap().matches, [1]);
    assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 3);
    let ends = [
        text.find("needle").unwrap() + 6,
        text.match_indices("needle").nth(1).unwrap().0 + 6,
        text.rfind("needle").unwrap() + 6,
    ];
    assert_eq!(view.source_point().unwrap().byte(), ends[0]);
    view.step_search(1, true);
    view.wait_for_search_work();
    assert_eq!(view.source_point().unwrap().byte(), ends[1]);
    view.step_search(1, true);
    view.wait_for_search_work();
    assert_eq!(view.source_point().unwrap().byte(), ends[2]);
    view.step_search(1, true);
    view.wait_for_search_work();
    assert_eq!(view.source_point().unwrap().byte(), ends[0]);
    view.switch_search_direction(true);
    view.wait_for_search_work();
    assert_eq!(
        view.search().unwrap().occurrences.selected().unwrap().start,
        3
    );
    view.step_search(-1, true);
    view.wait_for_search_work();
    assert_eq!(
        view.search().unwrap().occurrences.selected().unwrap().start,
        17
    );
    assert_eq!(
        view.source_point().unwrap().byte(),
        text.rfind("needle").unwrap()
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn clipped_source_search_keeps_tab_display_offsets_stable_after_anchor_proof() {
    let text = "// \tneedle needle\n";
    let (path, link) = temp_source("source-search-tab", "rs", text);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 30, 24).unwrap();
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    let first = view.search().unwrap().occurrences.occurrences.clone();
    assert_eq!(first.len(), 2);
    assert_eq!(
        first
            .iter()
            .map(|occurrence| occurrence.start)
            .collect::<Vec<_>>(),
        [4, 11]
    );
    view.refresh_search();
    view.wait_for_search_work();
    let refreshed = view.search().unwrap().occurrences.occurrences.clone();
    assert_eq!(refreshed, first);
    view.step_search(1, true);
    view.wait_for_search_work();
    assert_eq!(
        view.source_point().unwrap().byte(),
        text.rfind("needle").unwrap() + 6
    );
    let mut frame = Canvas::new(30, 24);
    view.draw(&mut frame).unwrap();
    let body_row = (0..frame.height())
        .find(|&row| {
            let text = frame.row_text(row);
            text.starts_with("//") && text.matches("needle").count() == 2
        })
        .unwrap();
    let body = frame.row_text(body_row);
    let body_matches: Vec<_> = body.match_indices("needle").map(|(at, _)| at).collect();
    assert_eq!(body_matches.len(), 2);
    assert_eq!(
        frame
            .palette
            .rgb_of(frame.row(body_row)[body_matches[0]].fg),
        faces::SEARCH_MATCH.get().fg
    );
    assert_eq!(
        frame
            .palette
            .rgb_of(frame.row(body_row)[body_matches[1]].fg),
        faces::SEARCH_CURRENT_MATCH.get().fg
    );
    let candidate_row = (0..frame.height())
        .find(|&row| {
            let text = frame.row_text(row);
            text.contains('»') && text.contains("needle")
        })
        .unwrap();
    let candidate = frame.row_text(candidate_row);
    let candidate_matches: Vec<_> = candidate
        .match_indices("needle")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(candidate_matches.len(), 2);
    assert_eq!(
        frame
            .palette
            .rgb_of(frame.row(candidate_row)[candidate_matches[0]].fg),
        faces::SEARCH_MATCH.get().fg
    );
    assert_eq!(
        frame
            .palette
            .rgb_of(frame.row(candidate_row)[candidate_matches[1]].fg),
        faces::SEARCH_CURRENT_MATCH.get().fg
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            view.step_search(1, true);
            view.wait_for_search_work();
            view.step_search(-1, true);
            view.wait_for_search_work();
        }
    });
    assert_eq!(allocations, 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn clipped_source_same_line_search_steps_scale_without_allocations() {
    let source = format!("fn repeated() {{\n // {}\n}}\n", "needle ".repeat(100_000));
    let (mut view, path) = open_ready("same-line-isearch", "rs", &source, None);
    view.buffer.line_wrap.toggle();
    super::super::line_wrap::LineWrapOwner::reconcile_line_wrap(&mut view);
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    assert!(!view.projection_wrapped);
    assert!(!view.literal_lines.is_empty());
    view.start_search(false);
    view.search_mut().unwrap().query = "needle".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    assert_eq!(
        view.search().unwrap().occurrences.occurrences.len(),
        100_000
    );
    assert_eq!(view.search_identity_fact(2), Some(true));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            view.step_search(1, true);
            view.wait_for_search_work();
            view.step_search(-1, true);
            view.wait_for_search_work();
        }
    });
    assert_eq!(allocations, 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn clipped_source_result_draw_allocations_do_not_scale_with_occurrences() {
    let draw_allocations = |count, width| {
        let source = format!("fn repeated() {{\n // {}\n}}\n", "needle ".repeat(count));
        let name = format!("isearch-draw-{count}-{width}");
        let (mut view, path) = open_ready(&name, "rs", &source, None);
        view.resize(width, 24);
        view.buffer.line_wrap.toggle();
        super::super::line_wrap::LineWrapOwner::reconcile_line_wrap(&mut view);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        assert!(!view.projection_wrapped);
        assert!(!view.literal_lines.is_empty());
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().occurrences.occurrences.len(), count);
        assert_eq!(view.search_identity_fact(2), Some(true));
        let mut frame = Canvas::new(width, 24);
        view.draw(&mut frame).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                view.draw(&mut frame).unwrap();
            }
        });
        std::fs::remove_file(path).unwrap();
        allocations
    };
    for width in [100, 54] {
        let allocations_100k = draw_allocations(100_000, width);
        let allocations_200k = draw_allocations(200_000, width);
        assert_eq!(allocations_100k, allocations_200k);
        assert!(
            allocations_100k <= 780,
            "{allocations_100k} allocations at width {width}"
        );
    }
}

#[test]
fn c307_sanitized_literal_point_uses_raw_wrap_map_after_resize() {
    use super::super::motion::CursorWindow;
    let raw = format!(
        "{}\u{85}界 selected {}\n",
        "a".repeat(48),
        "tail ".repeat(30)
    );
    let link = file_link("raw.txt");
    let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
    let mut view = view_from_resource(
        &link,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        100,
        30,
        &resource,
    );
    let byte = raw.find("selected").unwrap();
    view.put_character_point(byte);
    let saved = view.current_mark();
    for width in [54, 100, 54] {
        view.resize(width, 30);
        assert_eq!(view.current_mark().exact, saved.exact);
        let part = view.literal_lines[0]
            .row_for_raw_byte(byte, Affinity::Before)
            .unwrap();
        assert_eq!(view.point_part, Some((1, part)));
        assert_eq!(view.row_for_source_mark(saved.clone()), Some(part));
    }
    let state = reload::State::capture(&mut view);
    view.point_position = crate::position::LiteralPosition::new(&resource, byte, Affinity::After);
    assert!(!state.still_current(&mut view, false));
}

#[test]
fn c307_source_terminator_commands_present_exact_points() {
    use super::super::{
        buffer_store::{BufferStore, Provisional},
        motion::CursorWindow,
        presenter::ScreenPresenter,
    };
    for mode in [
        &pere_lang::modes::RUST_MODE,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
    ] {
        for width in [100, 54, 12] {
            for (raw, end_column) in [
                ("λ\r\n", 1),
                ("x\n", 1),
                ("\n", 0),
                ("\r\n", 0),
                ("λe\u{301}界\n", 4),
                ("λ界", 3),
                ("\t界\n", 6),
            ] {
                let link = file_link("terminators.rs");
                let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
                let mut view = view_from_resource(&link, mode, width, 30, &resource);
                view.wait_for_first_viewport(&WorkerPermit::for_test())
                    .unwrap();
                let mut store = BufferStore::default();
                let registered = store
                    .register(
                        Provisional {
                            key: (link.path.clone(), None).into(),
                            payload: (),
                        },
                        mode,
                    )
                    .unwrap();
                let runtime = registered.lease.runtime();
                store.admit_resource(runtime, resource.clone()).unwrap();
                store.activate(runtime).unwrap();
                let mut canvas = Canvas::new(width, 30);
                let mut presenter = ScreenPresenter::default();
                let mut output = Vec::new();
                let paint = |view: &mut SourceView,
                             canvas: &mut Canvas,
                             presenter: &mut ScreenPresenter,
                             output: &mut Vec<u8>| {
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(canvas).unwrap();
                    output.clear();
                    presenter.present(output, canvas).unwrap();
                };
                view.move_line_boundary(true);
                let line_end = raw.find('\n').unwrap_or(raw.len());
                assert_eq!(view.source_point().unwrap().byte(), line_end);
                paint(&mut view, &mut canvas, &mut presenter, &mut output);
                let layout = view.frame_layout();
                assert_eq!(
                    canvas.cursor(),
                    Some((layout.rects.body.x + end_column, layout.rects.body.y,)),
                    "mode {} width {width} raw {raw:?}",
                    mode.label,
                );
                // Scalar motion visits CR, LF and trailing-newline EOF
                // without changing their raw position or saved affinity.
                view.put_character_point(0);
                for byte in raw.char_indices().map(|(byte, _)| byte).chain([raw.len()]) {
                    assert_eq!(view.source_point().unwrap().byte(), byte);
                    for affinity in [Affinity::Before, Affinity::After] {
                        view.point_position =
                            crate::position::LiteralPosition::new(&resource, byte, affinity);
                        view.sync_point_part();
                        let mark = view.current_mark();
                        paint(&mut view, &mut canvas, &mut presenter, &mut output);
                        // Expanded tabs retain the shared replacement
                        // endpoint policy: their start proves Before.
                        // Terminator boundaries prove either affinity.
                        let replacement_start = view.projection_wrapped
                            && raw.as_bytes().get(byte) == Some(&b'\t')
                            && affinity == Affinity::After;
                        assert_eq!(
                            canvas.cursor().is_some(),
                            !replacement_start,
                            "{raw:?}: {byte} {affinity:?}",
                        );
                        assert_eq!(view.current_mark().exact, mark.exact);
                    }
                    view.move_character(true);
                }
                // Enter the actual warmed source command and presentation
                // paths, including the terminator proof on every frame.
                for _ in 0..3 {
                    view.put_character_point(0);
                    view.move_line_boundary(true);
                    paint(&mut view, &mut canvas, &mut presenter, &mut output);
                }
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..4 {
                        view.put_character_point(0);
                        view.move_line_boundary(true);
                        view.move_character(true);
                        view.move_character(false);
                        view.move_line_boundary(false);
                        paint(&mut view, &mut canvas, &mut presenter, &mut output);
                    }
                });
                assert_eq!(allocations, 0, "{raw:?}, width {width}");
            }
        }
    }
}

#[test]
fn c307_source_terminators_follow_final_wrap_and_reject_clipping() {
    use super::super::{
        buffer_store::{BufferStore, Provisional},
        motion::CursorWindow,
        presenter::ScreenPresenter,
    };
    for mode in [
        &pere_lang::modes::RUST_MODE,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
    ] {
        for width in [100, 54, 12] {
            let raw = format!("\t界{}end\r\n", "x".repeat(width * 2));
            let link = file_link("wrapped-terminators.rs");
            let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
            let mut view = view_from_resource(&link, mode, width, 30, &resource);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            let mut store = BufferStore::default();
            let registered = store
                .register(
                    Provisional {
                        key: (link.path.clone(), None).into(),
                        payload: (),
                    },
                    mode,
                )
                .unwrap();
            let runtime = registered.lease.runtime();
            store.admit_resource(runtime, resource.clone()).unwrap();
            store.activate(runtime).unwrap();
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            view.move_line_boundary(true);
            let lf = raw.len() - 1;
            assert_eq!(view.source_point().unwrap().byte(), lf);
            for byte in [lf - 1, lf, raw.len()] {
                view.put_character_point(byte);
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
                if let Some(literal) = view.literal_lines.first() {
                    let part = literal.rows.len() - 1;
                    assert_eq!(view.point_part, Some((1, part)));
                    let last = &literal.rows[part];
                    let layout = view.frame_layout();
                    let column = last.indent + last.columns.end - last.columns.start;
                    let expected = (column < layout.rects.body.width).then_some((
                        layout.rects.body.x + column,
                        layout.rects.body.y + part - view.top,
                    ));
                    assert_eq!(canvas.cursor(), expected, "wrapped {width}: {byte}");
                } else {
                    assert_eq!(canvas.cursor(), None, "clipped {width}: {byte}");
                    assert!(
                        canvas
                            .positions
                            .scratch
                            .iter()
                            .all(|run| run.kind != provenance::Kind::Hidden)
                    );
                }
            }
            // A bare CR is a sanitized source character. It cannot be
            // treated as omitted CRLF syntax at the body boundary.
            let raw = "x\r";
            let mut bare = view_from_text(&link, mode, raw, width, 30);
            bare.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            bare.move_line_boundary(true);
            assert_eq!(bare.source_point().unwrap().byte(), raw.len());
            canvas.begin_frame(width, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            bare.draw(&mut canvas).unwrap();
            assert!(
                canvas
                    .positions
                    .scratch
                    .iter()
                    .all(|run| run.kind != provenance::Kind::Hidden)
            );
        }
    }
}

#[test]
fn c307_source_newline_motion_keeps_blank_cursor_proved() {
    use super::super::{
        buffer_store::{BufferStore, Provisional},
        motion::CursorWindow,
        presenter::ScreenPresenter,
    };
    for mode in [
        &pere_lang::modes::RUST_MODE,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
    ] {
        for width in [100, 54, 12] {
            let link = file_link("boundaries.rs");
            let raw = "λ\r\n\r\n\t界\nlast";
            let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
            let mut view = view_from_resource(&link, mode, width, 30, &resource);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            let mut store = BufferStore::default();
            let registered = store
                .register(
                    Provisional {
                        key: (link.path.clone(), None).into(),
                        payload: (),
                    },
                    mode,
                )
                .unwrap();
            let runtime = registered.lease.runtime();
            store.admit_resource(runtime, resource.clone()).unwrap();
            store.activate(runtime).unwrap();
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            let paint =
                |view: &mut SourceView, canvas: &mut Canvas, presenter: &mut ScreenPresenter| {
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(canvas).unwrap();
                    presenter.present(&mut std::io::sink(), canvas).unwrap();
                };
            // Raw CRLF is crossed one scalar at a time; both physical blank
            // line boundaries and ordinary glyphs keep native authority.
            for byte in [0, 2, 3, 4, 5, 6, 7, 10] {
                super::super::motion::CursorWindow::put_character_point(&mut view, byte);
                assert_eq!(
                    view.current_mark()
                        .exact
                        .as_ref()
                        .unwrap()
                        .literal()
                        .unwrap()
                        .byte(),
                    byte
                );
                paint(&mut view, &mut canvas, &mut presenter);
                if byte == 4 || byte == 6 {
                    assert!(
                        canvas.cursor().is_some(),
                        "blank/source start: {width} {byte}"
                    );
                }
            }
            view.put_character_point(2);
            view.move_character(true);
            view.move_character(true);
            assert_eq!(
                view.current_mark().exact.unwrap().literal().unwrap().byte(),
                4
            );
            paint(&mut view, &mut canvas, &mut presenter);
            assert!(canvas.cursor().is_some());
            view.move_character(false);
            view.move_character(false);
            assert_eq!(
                view.current_mark().exact.unwrap().literal().unwrap().byte(),
                2
            );
            for _ in 0..3 {
                paint(&mut view, &mut canvas, &mut presenter);
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                view.move_character(true);
                view.move_character(false);
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn c307_literal_point_crosses_newlines_and_retains_mark_affinity() {
    use super::super::motion::CursorWindow;
    let link = file_link("literal.rs");
    let resource = crate::resource::ResourceData::new("λ\n\n界\n".as_bytes().to_vec(), None);
    let mut view = view_from_resource(&link, &pere_lang::modes::RUST_MODE, 54, 30, &resource);
    view.move_character(true);
    assert_eq!(
        (
            view.point,
            view.editor_column(),
            view.current_mark().exact.unwrap().literal().unwrap().byte()
        ),
        (1, 2, "λ".len())
    );
    view.move_character(true);
    assert_eq!(
        (
            view.point,
            view.editor_column(),
            view.current_mark().exact.unwrap().literal().unwrap().byte()
        ),
        (2, 1, "λ\n".len())
    );
    view.move_character(true);
    assert_eq!(view.point, 3);
    view.move_character(false);
    assert_eq!((view.point, view.editor_column()), (2, 1));
    let saved = view.current_mark();
    view.move_character(false);
    view.restore_mark(saved.clone());
    assert_eq!(view.current_mark().exact, saved.exact);
    CompanionView::push_origin(&mut view, saved.clone());
    assert_eq!(view.buffer.marks.last().unwrap(), saved);
}

#[test]
fn arrow_keys_move_point_after_isearch_when_file_fits_viewport() {
    let (path, link) = temp_source(
        "source-short-search",
        "rs",
        "fn first() {}\nfn target() {}\nfn last() {}\n",
    );
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    view.handle(key(KeyCode::Down));
    view.wait_for_search_work();
    assert_eq!(view.point, 2);
    view.handle(key(KeyCode::Up));
    view.wait_for_search_work();
    assert_eq!(view.point, 1);
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )));
    view.wait_for_search_work();
    for ch in "target".chars() {
        view.handle(key(KeyCode::Char(ch)));
        view.wait_for_search_work();
    }
    assert_eq!(view.point, 2);
    view.handle(key(KeyCode::Enter));
    view.wait_for_search_work();
    assert!(view.search().is_none());
    view.handle(key(KeyCode::Down));
    view.wait_for_search_work();
    assert_eq!(view.point, 3);
    view.handle(key(KeyCode::Up));
    view.wait_for_search_work();
    assert_eq!(view.point, 2);
    std::fs::remove_file(path).unwrap();
}

fn numbered_source_view(name: &str, lines: usize) -> (PathBuf, SourceView) {
    let contents: String = (1..=lines).map(|i| format!("// line {i}\n")).collect();
    let (path, link) = temp_source(&format!("source-{name}"), "rs", contents);
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.wait_for_outline();
    (path, view)
}

#[test]
fn named_shared_insertion_edits_source_search_with_unicode_and_shift() {
    let link = file_link("query.rs");
    let mut view = view_from_text(&link, &pere_lang::modes::RUST_MODE, "// é界A!\n", 80, 24);
    view.start_search(false);
    let mut map = super::super::tests::support::named_search_insertion(
        &pere_lang::modes::RUST_MODE,
        |command, key| view.search_input_command(Some(command), Some(key), None),
    );
    view.wait_for_search_work();
    assert_eq!(view.search().unwrap().query, "é界A!");
    assert_eq!(view.search().unwrap().input_cursor, "é界A!".len());
    assert!(view.search_input_command(Some(Command::InputSelfInsert), None, None));
    assert_eq!(view.search().unwrap().query, "é界A!");

    let mut pasted = view_from_text(
        &link,
        &pere_lang::modes::RUST_MODE,
        b"// alpha\n// alphaz\n",
        80,
        24,
    );
    pasted.start_search(false);
    let Resolution::Command(command) = map.feed_paste() else {
        panic!("isearch paste must use the named insertion command");
    };
    let paste = Event::Paste("alpha\n".to_owned());
    assert!(super::super::dispatch_paste_if_unowned(
        &paste,
        true,
        |text| {
            assert!(pasted.search_input_command(Some(command), None, Some(text)));
        }
    ));
    let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
    let Resolution::Command(command) = map.feed(z) else {
        panic!("typed input must use the named insertion command");
    };
    assert!(pasted.search_input_command(Some(command), Some(z), None));
    pasted.wait_for_search_work();
    assert_eq!(pasted.search().unwrap().query, "alphaz");
    assert!(!pasted.search().unwrap().occurrences.occurrences.is_empty());
}

#[test]
fn boundary_palette_commands_use_source_marks_with_rebound_keys() {
    use super::super::command_palette::{Action, CommandPalette, test_support};
    use super::super::keymap::{Command, CommandContext};
    for width in [100, 54] {
        let (path, source) = numbered_source_view(&format!("boundary-palette-{width}"), 80);
        let mut view = Some(source);
        view.as_mut().unwrap().resize(width, 30);
        let mut app = super::super::App::new("* Host\n", Path::new("host.org"), width, 30);
        let map = test_support::boundary_keymap();
        let context = CommandContext::for_mode(view.as_ref().unwrap().buffer.major_mode);
        let layout = super::super::window::FrameLayout::single(
            super::super::ScreenSize { width, height: 30 },
            super::super::window::PanelRequest {
                active: true,
                rows: 12,
            },
            1,
        );
        for (name, command, expected) in [
            ("end-of-buffer", Command::End, 80),
            ("beginning-of-buffer", Command::Start, 1),
        ] {
            let origin = view.as_ref().unwrap().current_mark();
            let mut palette = CommandPalette::for_context(&map, &context, &[]);
            test_support::type_query(&mut palette, name, &mut app, &mut view, layout);
            assert_eq!(palette.selected_command(), Some(command));
            assert_eq!(
                test_support::palette_key(&mut palette, KeyCode::Esc, &mut app, &mut view, layout),
                Action::Cancel
            );
            assert_eq!(view.as_ref().unwrap().point, origin.source_line);
            assert!(view.as_ref().unwrap().marks.is_empty());
            let mut palette = CommandPalette::for_context(&map, &context, &[]);
            test_support::type_query(&mut palette, name, &mut app, &mut view, layout);
            assert_eq!(
                test_support::palette_key(
                    &mut palette,
                    KeyCode::Enter,
                    &mut app,
                    &mut view,
                    layout
                ),
                Action::Run(command)
            );
            assert!(palette.accepts(command, &context));
            let source = view.as_mut().unwrap();
            assert!(source.named_input_command(command));
            assert_eq!(source.point, expected);
            assert_eq!(source.marks.last().unwrap().source_line, origin.source_line);
            assert!(source.named_input_command(Command::PopMark));
            assert_eq!(source.point, origin.source_line);
            assert_eq!(source.editor_column(), origin.source_column);
            // Begin the second command at the opposite boundary.
            source.named_input_command(command);
            source.marks.clear();
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn named_source_motion_and_search_match_the_raw_key_adapters() {
    let (named_path, mut named) = numbered_source_view("named-commands", 80);
    let (raw_path, mut raw) = numbered_source_view("raw-commands", 80);
    let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(named.named_input_command(super::super::keymap::Command::LineDown));
    raw.handle(down);
    raw.wait_for_search_work();
    assert_eq!((named.point, named.top), (raw.point, raw.top));

    let space = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(named.named_input_command(super::super::keymap::Command::PageDown));
    raw.handle(space);
    raw.wait_for_search_work();
    assert_eq!((named.point, named.top), (raw.point, raw.top));

    let control_s = Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(named.named_input_command(super::super::keymap::Command::IsearchForward));
    raw.handle(control_s);
    raw.wait_for_search_work();
    assert_eq!(named.search().is_some(), raw.search().is_some());
    assert_eq!(named.point, raw.point);
    std::fs::remove_file(named_path).unwrap();
    std::fs::remove_file(raw_path).unwrap();
}

#[test]
fn named_source_motion_restarts_the_recenter_cycle() {
    let (path, mut view) = numbered_source_view("named-recenter", 80);
    let control_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    view.go_to(40);
    view.named_input_command(super::super::keymap::Command::Recenter);
    assert_ne!(view.recenter, RecenterCycle::default());
    view.named_input_command(super::super::keymap::Command::LineDown);
    assert_eq!(view.recenter, RecenterCycle::default());
    let after_motion = view.point;
    view.named_input_command(super::super::keymap::Command::Recenter);
    let named_top = view.top;
    view.recenter.reset();
    view.go_to(after_motion);
    view.handle(control_l);
    view.wait_for_search_work();
    assert_eq!(view.top, named_top);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn arrow_keys_move_point_within_the_viewport_and_scroll_at_the_edges() {
    let (path, mut view) = numbered_source_view("point-edges", 200);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let rows = view.viewport();
    assert!(rows > 5);
    // Down walks point down the rows while the view stays put.
    for press in 1..rows {
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (press + 1, 0), "press {press}");
    }
    // At the bottom edge each press scrolls one line.
    for press in 1..=3 {
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        assert_eq!(view.point, rows + press);
        assert_eq!(view.top, press);
        assert_eq!(view.visible_row() - view.top, rows - 1);
    }
    // Up walks back to the top edge without scrolling, then scrolls.
    for _ in 1..rows {
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        assert_eq!(view.top, 3);
    }
    assert_eq!(view.visible_row(), view.top);
    view.handle(key(KeyCode::Up));
    view.wait_for_search_work();
    assert_eq!((view.point, view.top), (3, 2));
    // The drawn rows start at the top line and point is on screen. A
    // file without symbols never shows a header (decision-header-bof).
    let mut canvas = Canvas::default();
    canvas.begin_frame(80, 24);
    view.draw(&mut canvas).unwrap();
    assert_eq!(canvas.row_text(0).trim_end(), "// line 3");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_page_keys_move_point_and_wheel_keeps_it_on_screen() {
    let (path, mut view) = numbered_source_view("point-page", 200);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let rows = view.viewport();
    let half = half_page(rows);
    view.handle(key(KeyCode::PageDown));
    view.wait_for_search_work();
    assert_eq!((view.point, view.top), (1 + half, 0));
    view.handle(key(KeyCode::PageDown));
    view.wait_for_search_work();
    assert_eq!(view.point, 1 + 2 * half);
    assert_eq!(view.visible_row() - view.top, rows - 1);
    // A coalesced key burst follows the same rule as single keys.
    view.apply_scroll_burst(super::super::ScrollBurst::Line(-1), -1);
    assert_eq!(view.point, 2 * half);
    // The wheel scrolls the view; point stays on its line while visible
    // and is pulled onto the edge row once it would leave.
    let (point, top) = (view.point, view.top);
    view.apply_scroll_burst(super::super::ScrollBurst::Wheel(-1, 3), -1);
    assert_eq!((view.point, view.top), (point, top - 1));
    view.scroll(40);
    assert_eq!(view.top, top + 39);
    assert_eq!(view.visible_row(), view.top);
    view.scroll(-30);
    assert_eq!(view.visible_row(), view.top + rows - 1);
    // Point on the last line shows the end-of-file padding.
    view.handle(key(KeyCode::Char('G')));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Up));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Down));
    view.wait_for_search_work();
    assert_eq!((view.point, view.top), (200, view.max_top()));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_edges_and_recentre_follow_the_document_rules() {
    let (path, mut view) = numbered_source_view("point-edges-small", 200);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let control_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    // A window under twelve rows still shows the end padding at `G`,
    // as a document's `End` does.
    view.resize(80, 10);
    let rows = view.viewport();
    view.handle(key(KeyCode::Char('G')));
    view.wait_for_search_work();
    assert_eq!((view.point, view.top), (200, view.max_top()));
    assert_eq!(view.max_top(), super::super::eof_max_top(0, 200, rows));
    assert_eq!(view.marks.last().unwrap().source_line, 1, "G leaves a mark");
    view.handle(key(KeyCode::Char('g')));
    view.wait_for_search_work();
    assert_eq!((view.point, view.top), (1, 0));
    assert_eq!(view.marks.last().unwrap().source_line, 200);
    // `C-l` cycles middle, top, bottom; any other key restarts it.
    view.resize(80, 24);
    let rows = view.viewport();
    view.go_to(100);
    view.handle(control_l.clone());
    view.wait_for_search_work();
    assert_eq!(view.top, 99 - rows / 2);
    view.handle(control_l.clone());
    view.wait_for_search_work();
    assert_eq!(view.top, 99);
    view.handle(key(KeyCode::Down));
    view.wait_for_search_work();
    view.handle(key(KeyCode::Up));
    view.wait_for_search_work();
    view.handle(control_l);
    view.wait_for_search_work();
    assert_eq!(view.top, 99 - rows / 2, "a key restarts the cycle");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn symbol_tree_moves_by_its_rows_siblings_and_parents() {
    let mut source = String::from("mod a {\n    fn one() {}\n    fn two() {}\n}\n");
    for index in 0..40 {
        source.push_str(&format!("fn f{index}() {{}}\n"));
    }
    let (path, link) = temp_source("source-tree-motion", "rs", source);
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 16).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    view.handle(key(KeyCode::Char('t')));
    view.wait_for_search_work();
    if !view.tree_only() {
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
    }
    assert_eq!(view.tree.cursor, 0);
    let rows = view.tree_rows();
    let last = view.outline.len() - 1;
    let mut press = |code| {
        view.handle(key(code));
        view.wait_for_search_work();
        (view.tree.cursor, view.tree.top)
    };
    assert_eq!(press(KeyCode::Char('k')).0, 1);
    assert_eq!(press(KeyCode::Char('l')).0, 2, "sibling");
    assert_eq!(press(KeyCode::Char('l')).0, 2, "no sibling after the last");
    assert_eq!(press(KeyCode::Char('u')).0, 0, "parent");
    assert_eq!(press(KeyCode::Char('l')).0, 3, "top-level sibling");
    assert_eq!(press(KeyCode::Char('h')).0, 0);
    assert_eq!(press(KeyCode::PageDown), (half_page(rows), 0));
    assert_eq!(press(KeyCode::Char(' ')).0, half_page(rows) + rows);
    assert_eq!(press(KeyCode::Char('G')), (last, last + 1 - rows));
    assert_eq!(press(KeyCode::Char('g')), (0, 0));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_isearch_keeps_point_visible_when_prompt_appears() {
    let (path, link) = temp_source("source-search-start", "rs", "fn line() {}\n".repeat(30));
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.point = view.top + view.viewport();
    let point = view.point;
    view.start_search(false);
    assert_eq!(view.point, point);
    assert!(view.point <= view.top + view.viewport());
    assert_eq!(view.picker_rows(), 4);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_search_and_symbol_picker_page_half_the_list() {
    let source = "fn line() {}\n".repeat(60);
    let (mut view, path) = open_ready("page-keys", "rs", &source, Some(1));
    let event_for = |minor, key: KeyEvent, command| {
        let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
        keymap.set_modes(&pere_lang::modes::RUST_MODE, &[Mode::Minibuffer, minor]);
        assert_eq!(keymap.feed(key), Resolution::Command(command));
        key
    };
    view.start_search(false);
    for ch in "line".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    let half = half_page(view.picker_rows());
    let search = |view: &SourceView| {
        let search = view.search().unwrap();
        assert!(search.matches.len() > 3 * half);
        search.selected
    };
    let start = search(&view);
    let query = view.search().unwrap().query.clone();
    assert!(view.named_input_command(Command::HalfPageDown));
    assert_eq!(search(&view), start + half);
    assert!(view.named_input_command(Command::HalfPageUp));
    assert_eq!(search(&view), start);
    let down = event_for(
        Mode::Isearch,
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        Command::HalfPageDown,
    );
    view.handle(Event::Key(down));
    view.wait_for_search_work();
    assert_eq!(search(&view), start + half);
    assert_eq!(view.search().unwrap().query, query);
    let up = event_for(
        Mode::Isearch,
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        Command::HalfPageUp,
    );
    view.handle(Event::Key(up));
    view.wait_for_search_work();
    assert_eq!(search(&view), start);
    key(&mut view, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(search(&view), start + half);
    key(&mut view, KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!(search(&view), start);
    let cursor = view.search().unwrap().input_cursor;
    key(&mut view, KeyCode::Down, KeyModifiers::NONE);
    let home = event_for(
        Mode::Isearch,
        KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
        Command::SelectionStart,
    );
    view.handle(Event::Key(home));
    view.wait_for_search_work();
    assert_eq!(search(&view), 0);
    assert_eq!(view.search().unwrap().query, query);
    assert_eq!(view.search().unwrap().input_cursor, cursor);
    let end = event_for(
        Mode::Isearch,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        Command::SelectionEnd,
    );
    view.handle(Event::Key(end));
    view.wait_for_search_work();
    let last = view.search().unwrap().matches.len() - 1;
    assert_eq!(search(&view), last);
    let selected = search(&view);
    for (key, command, expected_cursor) in [
        (
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            Command::InputStart,
            0,
        ),
        (
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            Command::InputEnd,
            query.chars().count(),
        ),
    ] {
        let event = event_for(Mode::Isearch, key, command);
        view.handle(Event::Key(event));
        view.wait_for_search_work();
        assert_eq!(search(&view), selected);
        assert_eq!(view.search().unwrap().input_cursor, expected_cursor);
    }
    key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
    let half = half_page(view.picker_rows());
    assert!(view.picker.as_ref().unwrap().matches.len() > 3 * half);
    let query = view.picker.as_ref().unwrap().query.clone();
    assert!(view.named_input_command(Command::HalfPageDown));
    assert_eq!(view.picker.as_ref().unwrap().selected, half);
    assert!(view.named_input_command(Command::HalfPageUp));
    assert_eq!(view.picker.as_ref().unwrap().selected, 0);
    let down = event_for(
        Mode::HeadingSearch,
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        Command::HalfPageDown,
    );
    view.handle(Event::Key(down));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, half);
    assert_eq!(view.picker.as_ref().unwrap().query, query);
    let up = event_for(
        Mode::HeadingSearch,
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        Command::HalfPageUp,
    );
    view.handle(Event::Key(up));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, 0);
    key(&mut view, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(view.picker.as_ref().unwrap().selected, half);
    let picker_cursor = view.picker.as_ref().unwrap().input_cursor;
    let home = event_for(
        Mode::HeadingSearch,
        KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
        Command::SelectionStart,
    );
    view.handle(Event::Key(home));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, 0);
    let last = view.picker.as_ref().unwrap().matches.len() - 1;
    let end = event_for(
        Mode::HeadingSearch,
        KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        Command::SelectionEnd,
    );
    view.handle(Event::Key(end));
    view.wait_for_search_work();
    assert_eq!(view.picker.as_ref().unwrap().selected, last);
    assert_eq!(view.picker.as_ref().unwrap().input_cursor, picker_cursor);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn restarting_symbol_picker_clears_query_without_replacing_its_origin() {
    let (mut view, path) = open_ready(
        "restart-symbol-picker",
        "rs",
        "fn first() {}\nfn second() {}\n",
        Some(1),
    );
    let origin = view.current_mark();
    view.start_symbol_picker();
    let layout = view.picker.as_ref().unwrap().layout.clone();
    for ch in "second".chars() {
        assert!(view.search_input_command(
            None,
            Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            None,
        ));
    }
    assert_eq!(view.point, 2, "the query previews its matching symbol");
    assert!(view.search_input_command(
        Some(Command::SearchHeadings),
        Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT)),
        None,
    ));
    let picker = view.picker.as_ref().unwrap();
    assert!(picker.query.is_empty());
    assert_eq!(picker.origin, origin);
    assert!(picker.layout == layout);
    assert!(view.search_input_command(Some(Command::MenuCancel), None, None));
    assert!(view.picker.is_none());
    assert_eq!(view.current_mark(), origin);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn search_to_comment_url_then_enter_opens_that_url() {
    use super::super::buffer::LineLinks;

    let (mut view, path) = open_ready(
        "search-comment-url",
        "rs",
        "// https://first.example https://second.example\n",
        None,
    );
    key(&mut view, KeyCode::Char('/'), KeyModifiers::NONE);
    for ch in "https://second.example".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(view.enter_link().unwrap().target, "https://second.example");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn bare_urls_in_source_comments_are_links() {
    let targets = |raw: &str| -> Vec<(usize, usize, String)> {
        CommentLinks::parse(raw, 0)
            .hits(0, 0)
            .map(|hit| (hit.start, hit.end, hit.target))
            .collect()
    };
    assert_eq!(
        targets("// see https://example.com/rs"),
        [(7, 29, "https://example.com/rs".to_owned())]
    );
    // Sentence punctuation and a closing bracket stay outside the link.
    assert_eq!(
        targets("# (see http://x.org/a).")[0].2,
        "http://x.org/a".to_owned()
    );
    assert_eq!(
        targets("/* https://x.org/a(b) */")[0].2,
        "https://x.org/a(b)"
    );
    // Code is not a comment; a scheme glued to a word is not a URL.
    assert!(targets("let u = \"https://x.org\";").is_empty());
    assert!(targets("// xhttps://x.org").is_empty());
    // A bracket link's own URL is not a second link, and both forms mix.
    let mixed = targets("// [[https://a.org][a]] and https://b.org, [[file:c.org]]");
    assert_eq!(
        mixed.iter().map(|hit| hit.2.as_str()).collect::<Vec<_>>(),
        ["https://a.org", "https://b.org", "file:c.org"]
    );
    // Candidates inside consumed brackets are discarded; later URLs remain.
    assert_eq!(
        targets("// [[https://a.org][a]] [[file:b][https://label.org]] https://c.org")
            .iter()
            .map(|hit| hit.2.as_str())
            .collect::<Vec<_>>(),
        ["https://a.org", "file:b", "https://c.org"]
    );
    // An unclosed bracket does not hide a URL after it.
    assert_eq!(targets("// [[ open https://x.org")[0].2, "https://x.org");
    // Tabs move the link to the canvas's tab stop.
    assert_eq!(targets("\t// https://x.org")[0].0, 7);
}

#[test]
fn comment_link_bare_search_visits_linearly() {
    for count in [128, 512, 2048] {
        for suffix in ["", " https://example.org"] {
            let raw = format!("// {}{suffix}", "[[a]] ".repeat(count));
            let mut visited = 0;
            let links = CommentLinks::parse_with_work(
                &raw,
                0,
                Some(&pere_syntax::prog::CommonCommentLinks),
                |search, bytes| {
                    if search == super::CommentSearch::BareUrl {
                        visited += bytes;
                    }
                },
            );
            assert_eq!(links.links.len(), count + usize::from(!suffix.is_empty()));
            assert!(visited <= 2 * raw.len(), "{count}, {suffix:?}: {visited}");
        }
    }
}

#[test]
fn comment_link_absent_bracket_search_visits_linearly() {
    for count in [128, 512, 2048] {
        let raw = format!("// {}", "https://x.org ".repeat(count));
        let mut opener_searches = 0;
        let mut opener_bytes = 0;
        let links = CommentLinks::parse_with_work(
            &raw,
            0,
            Some(&pere_syntax::prog::CommonCommentLinks),
            |search, bytes| {
                if search == super::CommentSearch::BracketOpener {
                    opener_searches += 1;
                    opener_bytes += bytes;
                }
            },
        );
        assert_eq!(links.links.len(), count);
        assert_eq!(opener_searches, 1, "{count}");
        assert!(opener_bytes <= raw.len(), "{count}: {opener_bytes}");
    }
}

#[test]
fn source_enter_uses_link_under_point_then_first_link_on_displayed_row() {
    use super::super::buffer::LineLinks;

    let raw =
        "# prefix \u{1b}[31m[[file:first.org][first]] and [[file:second.org][second]] end\nplain\n";
    let (mut view, path) = open_ready("enter-link", "txt", raw, None);
    view.set_source_column(1, raw.find("second").unwrap() + 1);
    view.sync_point_part();
    assert_eq!(
        view.enter_link().map(|link| link.target),
        Some("file:second.org".to_owned())
    );
    view.set_source_column(1, raw.find("prefix").unwrap() + 1);
    view.sync_point_part();
    assert_eq!(
        view.enter_link().map(|link| link.target),
        Some("file:first.org".to_owned()),
    );
    view.resize(28, 24);
    view.set_source_column(1, raw.find("second]]").unwrap() + "second]]".len() + 1);
    view.sync_point_part();
    assert_eq!(
        view.enter_link().map(|link| link.target),
        Some("file:second.org".to_owned()),
        "the fallback link follows point's wrapped display row"
    );
    view.go_to(1);
    assert!(
        view.enter_link().is_some(),
        "the first wrapped row has a link"
    );
    view.go_to(2);
    assert!(view.enter_link().is_none(), "an unlinked line stays idle");
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&pere_syntax::prog::TEXT_MODE, &[]);
    assert_eq!(
        keymap.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Resolution::Command(Command::OrgEnter)
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_source_view_finds_bare_urls_in_comment_lines_only() {
    let (path, link) = temp_source(
        "source-bare-url",
        "rs",
        "// see https://example.com/rs.\nlet u = \"https://x.org\";\nfn main() {}\n",
    );
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    let hits = view.comment_link_line(1).unwrap().links.clone();
    assert_eq!(hits[0].target, "https://example.com/rs");
    assert!(view.comment_link_line(2).is_none());
    assert!(view.comment_link_line(3).is_none());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn org_link_in_source_comment_shows_its_label_and_is_clickable() {
    let (path, link) = temp_source(
        "source-comment-link",
        "rs",
        concat!(
            "// See [[file:other.org::*Target][the target]].\n",
            "\tx(); // tab\t[[file:x.org][x]] tail\n",
            "let u = \"http://example.com\"; w = v[[1]];\n",
            " * heading-like [[file:y.org][y]] in a docstring\n",
            "fn main() {}\n",
        ),
    );
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    let first_row = view.frame_layout().rects.body.y;
    let hits: Vec<LinkHit> = view.comment_link_line(1).unwrap().hits(1, 0).collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].target, "file:other.org::*Target");
    // Only the label is drawn: `// See the target.`
    assert_eq!((hits[0].start, hits[0].end), (7, 17));
    // A tab before the link moves it to the same stop the canvas uses.
    let tabbed = view.comment_link_line(2).unwrap().clone();
    assert_eq!(tabbed.links[0].target, "file:x.org");
    assert_eq!(tabbed.links[0].columns, 16..17);
    // `//` in a URL is not a comment, so `v[[1]]` stays code.
    assert!(view.comment_link_line(3).is_none());
    assert_eq!(
        view.comment_link_line(4).unwrap().links[0].target,
        "file:y.org"
    );

    let comment = "\x1b[38;2;117;113;94m";
    let bat_row = format!("{comment}// See [[file:other.org::*Target][the target]].\x1b[0m");
    let styled = view.comment_link_line(1).unwrap().style(&bat_row);
    assert_eq!(pere_text::strip_ansi(&styled), "// See the target.");
    assert!(styled.starts_with(&format!("{comment}// See {}the target", crate::faces::LINK)));
    assert!(styled.contains(&format!("target\x1b[0m{comment}.")));
    let mut row = Canvas::new(80, 1);
    row.text(
        0,
        0,
        &tabbed.style("\tx(); // tab\t[[file:x.org][x]] tail"),
        79,
    );
    let tab_row = row.row_text(0);
    assert_eq!(tab_row.trim_end(), "    x(); // tab x tail");
    assert_eq!(tab_row.rfind("x ").unwrap(), tabbed.links[0].columns.start);

    view.cache.insert(0, Arc::new(vec![bat_row.clone()]));
    let mut frame = Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    let rows = frame.text_rows();
    assert!(rows.iter().any(|row| row.starts_with("// See the target.")));
    assert!(!rows.iter().any(|row| row.contains("[[file")));
    let row = rows
        .iter()
        .position(|row| row.contains(" * heading-like y in a docstring"))
        .unwrap();
    let start = rows[row].find(" y ").unwrap() + 1;
    let link = frame.row(row)[start];
    assert_eq!(link.glyph, 'y' as u32);
    assert_eq!(
        link.attrs,
        pere_render::Face::BOLD | pere_render::Face::UNDERLINE
    );
    assert_eq!(frame.palette.rgb_of(link.fg), Some([81, 175, 239]));
    assert_eq!(frame.row(row)[start + 1].attrs, 0);
    assert!(
        view.visible_links
            .iter()
            .any(|hit| hit.row == row && hit.start == start && hit.end == start + 1)
    );
    assert!(rows.iter().any(|row| row.contains("w = v[[1]];")));
    view.handle(Event::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hits[0].start as u16,
        row: first_row as u16,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(
        view.take_pending_link(),
        Some(("file:other.org::*Target".to_owned(), false))
    );
    view.handle(Event::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: (hits[0].end - 1) as u16,
        row: first_row as u16,
        modifiers: KeyModifiers::ALT,
    }));
    view.wait_for_search_work();
    assert_eq!(
        view.take_pending_link(),
        Some(("file:other.org::*Target".to_owned(), true))
    );
    view.handle(Event::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hits[0].end as u16,
        row: first_row as u16,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!(view.take_pending_link(), None);

    // A click moves the hover with no pointer motion: hover the first
    // link, then click the second.
    let second = LinkHit {
        anchor: false,
        row: 2,
        start: 10,
        end: 20,
        target: "file:y.org".to_owned(),
        prepared_offset: None,
    };
    view.visible_links.push(second.clone());
    let at = |kind, column: usize, row: usize| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        })
    };
    view.handle(at(MouseEventKind::Moved, hits[0].start, first_row));
    view.wait_for_search_work();
    assert_eq!(
        view.hovered_link,
        Some((first_row, hits[0].start, hits[0].end))
    );
    view.handle(at(MouseEventKind::Down(MouseButton::Left), 12, 2));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, Some((2, 10, 20)));
    assert_eq!(view.take_pending_link().unwrap().0, "file:y.org");
    // A click off every link clears it.
    view.handle(at(MouseEventKind::Down(MouseButton::Left), 70, 5));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, None);

    // Isearch sees the displayed link label, not its hidden target.
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('/'),
        KeyModifiers::NONE,
    )));
    view.wait_for_search_work();
    for ch in "target".chars() {
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
    }
    assert_eq!(view.search().unwrap().matches, vec![1]);
    view.search_mut().unwrap().query = "file:other".into();
    view.refresh_search();
    view.wait_for_search_work();
    assert!(view.search().unwrap().matches.is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn linked_header_keeps_accepted_cells_after_projection_and_styling() {
    use super::super::{
        buffer_store::{BufferStore, Provisional},
        motion::CursorWindow,
        presenter::ScreenPresenter,
    };
    let raw = "* peregrine :: [[id:active][active:2]] tail\nbody\n";
    let link = file_link("cards:org-view/list.org");
    for width in [100, 54, 16] {
        let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
        let mut view =
            view_from_resource(&link, &pere_syntax::prog::PROG_MODE, width, 30, &resource);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (link.path.clone(), None).into(),
                    payload: (),
                },
                &pere_syntax::prog::PROG_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(width, 30);
        let mut presenter = ScreenPresenter::default();
        for preparation in 0..3 {
            if preparation > 0 {
                view.cache.insert(
                    0,
                    Arc::new(vec![format!(
                        "\x1b[31m{}\x1b[0m",
                        raw.lines().next().unwrap()
                    )]),
                );
                view.partial.remove(&0);
                view.literal_styled[0] = false;
                if preparation == 2 {
                    // Exercise the same worker used for large physical rows
                    // without making the fixture's content artificially huge.
                    view.prepare_large_literal_style(1);
                    view.wait_until("linked header worker styling", |view| {
                        view.literal_style_job.is_none() && view.literal_styled[0]
                    });
                }
            }
            view.put_character_point(0);
            canvas.begin_frame(width, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            view.draw(&mut canvas).unwrap();
            presenter
                .present(&mut std::io::sink(), &mut canvas)
                .unwrap();
            let witness = view.position_witness(runtime.buffer, view.frame_layout());
            let hit = view.character_hit().unwrap();
            let target = canvas
                .positions
                .cell_for_hit(&witness, hit)
                .expect("header prefix has an accepted cell");
            let state = super::super::cursor_motion::CursorState {
                target,
                goal_column: None,
            };
            assert!(matches!(
                super::super::cursor_motion::move_cursor(
                    &canvas.positions,
                    &witness,
                    &state,
                    super::super::cursor_motion::CursorCommand::ForwardCell,
                    None
                ),
                super::super::cursor_motion::Outcome::Moved { .. }
            ));
            let label = raw.find("active:2").unwrap();
            let close = raw.find("]]").unwrap();
            for byte in [label, close - 1, close + 2] {
                view.put_character_point(byte);
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
                let witness = view.position_witness(runtime.buffer, view.frame_layout());
                let target = canvas
                    .positions
                    .cell_for_hit(&witness, view.character_hit().unwrap())
                    .expect("label and suffix retain accepted cells");
                let outcome = super::super::cursor_motion::move_cursor(
                    &canvas.positions,
                    &witness,
                    &super::super::cursor_motion::CursorState {
                        target,
                        goal_column: None,
                    },
                    super::super::cursor_motion::CursorCommand::ForwardCell,
                    None,
                );
                let super::super::cursor_motion::Outcome::Moved { stop, .. } = outcome else {
                    panic!("linked content motion has a proved next cell");
                };
                assert_eq!(
                    stop.target.hit.byte,
                    if byte == close - 1 {
                        close + 2
                    } else {
                        byte + 1
                    }
                );
            }
            view.put_character_point(0);
            let search = view.search_projection(1);
            assert!(search.row_for_raw_byte(0, Affinity::Before).is_some());
        }
        for _ in 0..3 {
            canvas.begin_frame(width, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            view.draw(&mut canvas).unwrap();
            presenter
                .present(&mut std::io::sink(), &mut canvas)
                .unwrap();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..4 {
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
            }
        });
        // Existing link-hit collection clones one target per projected
        // header row per frame; the new producer proof adds no warm work.
        assert!(
            allocations <= 4 * view.literal_lines[0].rows.len() as u64,
            "warm linked header at {width} columns: {allocations}"
        );
    }
}

#[test]
fn fundamental_preserves_org_syntax_and_offers_no_source_links() {
    use super::super::{
        buffer::LineLinks,
        buffer_store::{BufferStore, Provisional},
        motion::CursorWindow,
        presenter::ScreenPresenter,
    };
    let raw = "* [[file:target.org][label]] /italic/ =code=\nbody\n";
    let link = file_link("cards:org-view/list.org");
    for width in [100, 54, 16] {
        let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
        let mut view = view_from_resource(
            &link,
            &pere_syntax::prog::FUNDAMENTAL_MODE,
            width,
            30,
            &resource,
        );
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        assert_eq!(
            view.literal_lines[0]
                .rows
                .iter()
                .map(|row| pere_text::strip_ansi(&row.text))
                .collect::<String>(),
            raw.lines().next().unwrap()
        );
        assert!(view.comment_links.is_empty());
        // No candidate scan or index is needed without comment-link syntax.
        assert!(view.buffer.link_candidates.is_empty());
        assert!(!view.buffer.may_hold_link(1));
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (link.path.clone(), None).into(),
                    payload: (),
                },
                &pere_syntax::prog::FUNDAMENTAL_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(width, 30);
        let mut presenter = ScreenPresenter::default();
        for byte in [
            0,
            raw.find("[[").unwrap(),
            raw.find("label").unwrap(),
            raw.find("]]").unwrap(),
        ] {
            view.put_character_point(byte);
            canvas.begin_frame(width, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            view.draw(&mut canvas).unwrap();
            presenter
                .present(&mut std::io::sink(), &mut canvas)
                .unwrap();
            assert!(view.visible_links.is_empty());
            assert!(view.link_at_point().is_none());
            assert!(view.first_link_on_line().is_none());
            let witness = view.position_witness(runtime.buffer, view.frame_layout());
            let hit = view.character_hit().unwrap();
            let target = canvas
                .positions
                .accepted_cursor(&witness, hit)
                .and_then(|(column, row)| canvas.positions.nearest_cell(&witness, row, column))
                .expect("literal point uses its accepted cursor cell, including wrap affinity");
            let outcome = super::super::cursor_motion::move_cursor(
                &canvas.positions,
                &witness,
                &super::super::cursor_motion::CursorState {
                    target,
                    goal_column: None,
                },
                super::super::cursor_motion::CursorCommand::ForwardCell,
                None,
            );
            let super::super::cursor_motion::Outcome::Moved { stop, .. } = outcome else {
                panic!("literal source has next cell");
            };
            assert_eq!(stop.target.hit.byte, byte + 1, "width {width}, byte {byte}");
        }
        let search = view.search_projection(1);
        assert_eq!(search.plain, raw.lines().next().unwrap());
    }
}

#[test]
fn comment_links_hide_brackets_and_described_targets() {
    let shown = |raw: &str| {
        let links = CommentLinks::parse(raw, 0);
        let text = links.style(raw);
        let labels: Vec<(String, String)> = links
            .links
            .iter()
            .map(|link| (raw[link.shown.clone()].to_owned(), link.target.clone()))
            .collect();
        (pere_text::strip_ansi(&text), labels)
    };
    // A link without a description shows its target, one with an empty
    // description too; a bare URL shows as typed.
    assert_eq!(
        shown("// [[file:c.org]], [[file:d.org][]] and https://b.org"),
        (
            "// file:c.org, file:d.org and https://b.org".to_owned(),
            vec![
                ("file:c.org".to_owned(), "file:c.org".to_owned()),
                ("file:d.org".to_owned(), "file:d.org".to_owned()),
                ("https://b.org".to_owned(), "https://b.org".to_owned()),
            ]
        )
    );
    let mixed = "// [[file:a][A]] https://b.org [[file:c][C]]";
    let links = CommentLinks::parse(mixed, 0);
    assert_eq!(links.hidden, [3..13, 14..16, 31..41, 42..44]);
    assert_eq!(
        links
            .hits(0, 0)
            .map(|hit| (hit.start, hit.end, hit.target))
            .collect::<Vec<_>>(),
        [
            (3, 4, "file:a".into()),
            (5, 18, "https://b.org".into()),
            (19, 20, "file:c".into())
        ]
    );
    // Wide characters in a label keep display columns and source bytes apart.
    let links = CommentLinks::parse("# 表 [[https://a.org/x][日本]] end", 0);
    assert_eq!(links.links[0].columns, 5..9);
    assert_eq!(
        pere_text::strip_ansi(&links.style("# 表 [[https://a.org/x][日本]] end")),
        "# 表 日本 end"
    );
    // Code is not rewritten.
    assert!(CommentLinks::parse("let v = w[[1]];", 0).is_empty());
}

#[test]
fn linked_row_keeps_typed_syntax_while_only_typed_rows_are_ready() {
    let raw = "fn a() {} // See [[file:o.org][the label]] end";
    let (mut view, path) = open_ready("label-typed", "rs", &format!("{raw}\nfn b() {{}}\n"), None);
    view.wait_until("typed syntax chunk", |view| {
        view.typed_cache.contains_key(&0)
    });
    // Only typed rows are ready: bat's ANSI rows are not.
    view.cache.clear();
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let rows = frame.text_rows();
    let linked = rows
        .iter()
        .position(|row| row.starts_with("fn a() {} // See the label end"))
        .unwrap();
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("[[") || row.contains("o.org"))
    );
    let plain = rows
        .iter()
        .position(|row| row.starts_with("fn b() {}"))
        .unwrap();
    // The keyword before the comment keeps its syntax colour.
    let keyword = frame.row(linked)[0];
    assert_ne!(keyword.fg, canvas::DEFAULT_COLOR);
    assert_eq!(keyword.fg, frame.row(plain)[0].fg);
    // The comment is coloured, and the label alone carries the link face.
    let comment = frame.row(linked)["fn a() {} //".len() - 1];
    assert_ne!(comment.fg, canvas::DEFAULT_COLOR);
    frame.text_face(23, 0, "x", 1, &faces::LINK);
    let link = frame.row(23)[0];
    let start = "fn a() {} // See ".len();
    for column in 0..rows[linked].trim_end().len() {
        let cell = frame.row(linked)[column];
        let on_label = (start..start + "the label".len()).contains(&column);
        assert_eq!(
            cell.fg == link.fg && cell.attrs == link.attrs,
            on_label,
            "column {column}"
        );
    }
    // Hits cover the drawn label.
    let hits: Vec<_> = view.comment_link_line(1).unwrap().hits(0, 0).collect();
    assert_eq!(
        (hits[0].start, hits[0].end),
        (start, start + "the label".len())
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn an_unselected_source_window_hovers_the_link_under_the_pointer() {
    use super::buffer::LinkHover;
    let raw = "// See [[file:o.org][label]] then x";
    let (mut view, path) = open_ready("other-hover", "rs", &format!("{raw}\nfn a() {{}}\n"), None);
    // Placed as the right-hand window of a split, not selected.
    let mut layout = view.frame_layout().placed(super::super::window::Placement {
        x: 61,
        frame_width: 61 + 80,
    });
    layout.active = false;
    let mut canvas = Canvas::new(61 + 80, 24);
    view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
    let hit = view.visible_links[0].clone();
    let routed = |column: usize| {
        layout
            .route_mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: (61 + column) as u16,
                row: (layout.rects.total.y + hit.row) as u16,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap()
    };
    let on = routed(9);
    assert!(view.hover_link(on.event, layout, on.target));
    assert_eq!(view.hovered_link, Some((hit.row, 7, 12)));
    assert_eq!(view.link_hover_echo(), Some("file:o.org"));
    // The highlight is drawn in the unselected window.
    view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
    assert_eq!(
        super::super::current_line::cell_background(
            &canvas,
            layout.rects.total.y + hit.row,
            61 + 9,
        ),
        faces::LINK_HOVER.bg
    );
    // Motion along the hovered link changes nothing and allocates
    // nothing.
    let along = [routed(9), routed(10), routed(11)];
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for at in along {
            assert!(!view.hover_link(at.event, layout, at.target));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(view.link_hover_echo(), Some("file:o.org"));
    view.set_echo(Some("Later notice".to_owned().into()));
    assert!(view.hover_link(on.event, layout, on.target));
    assert_eq!(view.link_hover_echo(), Some("file:o.org"));
    assert!(!view.hover_link(on.event, layout, on.target));
    view.visible_links[0].target = "file:new.org".to_owned();
    assert!(view.hover_link(on.event, layout, on.target));
    assert_eq!(view.link_hover_echo(), Some("file:new.org"));
    assert!(!view.hover_link(on.event, layout, on.target));
    view.visible_links[0].target = "file:o.org".to_owned();
    assert!(view.hover_link(on.event, layout, on.target));
    let off = routed(14);
    assert!(view.hover_link(off.event, layout, off.target));
    assert_eq!(view.link_hover_echo(), None);
    assert!(view.hover_link(on.event, layout, on.target));
    assert!(view.clear_link_hover());
    assert_eq!((view.hovered_link, view.echo_message()), (None, None));
    assert!(!view.clear_link_hover());
    // The selected window's mouse path maps the pointer through the same
    // helper: the link's first painted column, shifted by the window.
    assert_eq!(
        link_pointer(on.event, layout, on.target).map(|mouse| mouse.column),
        Some(9)
    );
    super::buffer::check_clear_link_hover(&mut view);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_click_on_a_link_label_maps_to_its_source_column() {
    let raw = "// See [[file:o.org][label]] then x";
    let links = CommentLinks::parse(raw, 0);
    // Drawn `// See label then x`: `l` at 7, the space after at 12.
    let column = |screen| char_column_at(raw, &links.hidden, screen);
    assert_eq!(column(7), raw.find("label").unwrap() + 1);
    assert_eq!(column(11), raw.find("l]]").unwrap() + 1);
    assert_eq!(column(12), raw.find("]] then").unwrap() + 3);
    assert_eq!(column(18), raw.len());
    assert_eq!(column(40), raw.len() + 1);

    let (mut view, path) = open_ready("label-click", "rs", &format!("{raw}\nfn a() {{}}\n"), None);
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    let layout = view.frame_layout();
    let click_row = view.visible_links[0].row;
    let click = |kind, column: u16| {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row: (layout.rects.total.y + click_row) as u16,
            modifiers: KeyModifiers::NONE,
        })
    };
    // Hover echoes the hidden target and clicks follow it.
    view.handle(click(MouseEventKind::Moved, 9));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, Some((0, 7, 12)));
    assert_eq!(view.echo_message(), Some("file:o.org"));
    view.handle(click(MouseEventKind::Moved, 14));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, None);
    assert_eq!(view.echo_message(), None);
    // Moving the text under the pointer drops the hover and its echo.
    view.handle(click(MouseEventKind::Moved, 9));
    view.wait_for_search_work();
    view.handle(click(MouseEventKind::ScrollDown, 9));
    view.wait_for_search_work();
    assert_eq!(view.hovered_link, None);
    assert_eq!(view.echo_message(), None);
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    view.handle(click(MouseEventKind::Down(MouseButton::Left), 11));
    view.wait_for_search_work();
    assert_eq!(
        view.take_pending_link(),
        Some(("file:o.org".to_owned(), false))
    );
    // A click past the link lands on the source character drawn there.
    view.handle(click(MouseEventKind::Down(MouseButton::Left), 13));
    view.wait_for_search_work();
    assert_eq!(view.take_pending_link(), None);
    assert_eq!(view.editor_column(), raw.find("then").unwrap() + 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn search_highlights_a_link_label_and_lists_it_as_drawn() {
    let raw = "// See [[file:o.org][the label]] here";
    let (mut view, path) = open_ready("label-search", "rs", &format!("fn a() {{}}\n{raw}\n"), None);
    key(&mut view, KeyCode::Char('/'), KeyModifiers::NONE);
    for ch in "label".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(view.search().unwrap().matches, vec![2]);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let rows = frame.text_rows();
    // No header row at the top of the file: row 1 draws line 2.
    assert!(rows[1].starts_with("// See the label here"));
    // The match is painted over the drawn label, not the source columns.
    let plain = frame.row(1)[3];
    let label = frame.row(1)["// See the ".len()];
    assert_ne!(label.bg, plain.bg);
    assert_eq!(frame.row(1)["// See the label".len()].bg, plain.bg);
    // The result list draws the row the same way, and its link hit
    // covers the label there.
    let listed = rows
        .iter()
        .position(|row| row.contains("See the label here") && !row.starts_with("//"))
        .unwrap();
    // Columns, not bytes: the selection marker is a wide byte sequence.
    let start = rows[listed][..rows[listed].find("the label").unwrap()]
        .chars()
        .count();
    assert!(view.visible_links.iter().any(|hit| hit.row == listed
        && hit.start == start
        && hit.end == start + "the label".len()));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn linked_rows_redraw_with_a_fixed_allocation_count() {
    let source: String = (0..40)
        .map(|i| {
            format!("// See [[file:t{i}.org][topic {i}]] and https://x.org/{i}\nfn f{i}() {{}}\n")
        })
        .collect();
    let (mut view, path) = open_ready("label-alloc", "rs", &source, None);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let ((), count) = crate::alloc_count::count_allocations(|| {
        frame.begin_frame(80, 24);
        view.draw(&mut frame).unwrap();
    });
    let linked = view.visible_links.len() / 2;
    assert!(linked >= 10, "fixture should fill the screen with links");
    // Measured 2026-09-29 at 43 for 11 linked rows of two links: per
    // linked row the drawn row and one target per link hit, nothing per
    // plain row.
    assert!(
        count <= 4 + linked as u64 * 4,
        "linked row redraw allocations rose: {count}"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn linked_rows_over_typed_syntax_redraw_without_a_drawn_row_allocation() {
    let source: String = (0..40)
        .map(|i| {
            format!("// See [[file:t{i}.org][topic {i}]] and https://x.org/{i}\nfn f{i}() {{}}\n")
        })
        .collect();
    let (mut view, path) = open_ready("label-typed-alloc", "rs", &source, None);
    view.wait_until("typed syntax chunk", |view| {
        view.typed_cache.contains_key(&0)
    });
    let mut counts = Vec::new();
    for bat_ready in [true, false] {
        if !bat_ready {
            view.cache.clear();
        }
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let ((), count) = crate::alloc_count::count_allocations(|| {
            frame.begin_frame(80, 24);
            view.draw(&mut frame).unwrap();
        });
        counts.push(count);
    }
    let linked = (view.visible_links.len() / 2) as u64;
    assert!(linked >= 10, "fixture should fill the screen with links");
    // Per linked row only one target per link hit remains: the drawn row
    // is built in a reused buffer, with typed runs or bat's colours alike.
    for count in counts {
        assert!(
            count <= 4 + linked * 2,
            "linked row redraw allocations: {count}"
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn tree_isearch_matches_its_rows_without_contents_or_hidden_qualified_names() {
    for width in [100, 54] {
        let source = format!(
            "mod outer {{\n{}\n}}\n",
            (0..60)
                .map(|i| format!("fn item_{i}() {{ let body_only = {i}; }}\n"))
                .collect::<String>()
        );
        let (mut view, path) = open_ready("tree-local-search", "rs", &source, None);
        view.wait_for_outline();
        view.resize(width, 30);
        focus_tree(&mut view);
        let origin = view.tree.cursor;
        for (query, count) in [("body_only", 0), ("outer", 1), ("item_59", 1)] {
            key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
            for ch in query.chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            assert!(
                view.search().is_none(),
                "contents isearch must stay inactive"
            );
            assert_eq!(view.tree_search().unwrap().matches.len(), count, "{query}");
            if query == "item_59" {
                assert_eq!(view.outline[view.tree.cursor].name, "item_59");
                assert!(view.tree.top > 0, "an uncached tree row is searchable");
            }
            key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
            assert!(view.tree_only());
            assert_eq!(view.tree.cursor, origin);
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn source_tree_labels_match_cached_and_undrawn_rows_across_folds() {
    for width in [100, 54] {
        let source = format!(
            "// preamble\nmod outer {{\nfn 界() {{}}\n{}\n}}\n",
            (0..60)
                .map(|i| format!("fn item_{i}() {{ let body_only = {i}; }}\n"))
                .collect::<String>()
        );
        let (mut view, path) = open_ready("tree-label-parity", "rs", &source, None);
        view.resize(width, 30);
        focus_tree(&mut view);
        let mut frame = Canvas::new(width, 30);
        view.draw(&mut frame).unwrap();
        key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
        key(&mut view, KeyCode::Char('i'), KeyModifiers::NONE);
        let builds = view.tree_labels.builds;
        for folded in [false, true] {
            if folded {
                let parent = view
                    .outline
                    .iter()
                    .position(|symbol| symbol.name == "outer")
                    .unwrap();
                view.folded.insert(fold_key(&view.outline[parent]));
                view.tree_projection_dirty = true;
                view.refresh_companion_projection();
                view.wait_tree_labels();
                assert_eq!(view.tree_labels.builds, builds, "fold rebuilt node labels");
            }
            let entries = SourceTreeEntries {
                projection: &view.tree_projection,
                symbols: view.buffer.outline.as_ref(),
                lines: &view.tree_lines,
                labels: &view.tree_labels,
                ready: true,
                folded: &view.folded,
            };
            for entry in 0..entries.entry_count() {
                let node = entries.projection.node(entry).unwrap();
                let symbol = &entries.symbols[node];
                let mut oracle = String::new();
                if symbol.preamble {
                    super::super::outline_tree::write_preamble(&symbol.label, &mut oracle);
                } else {
                    write_source_tree_row(
                        &mut oracle,
                        symbol,
                        view.folded.contains(&fold_key(&view.outline[node])),
                        true,
                    );
                }
                let oracle = pere_text::strip_ansi(&oracle);
                assert_eq!(entries.search_text(entry), oracle);
                let mut scratch = String::new();
                for query in [
                    "1",
                    "界",
                    "  fn",
                    "▸",
                    "preamble",
                    "body_only",
                    "outer::item",
                ] {
                    let matcher = Orderless::new(query);
                    assert_eq!(
                        entries.search_matches(entry, &matcher, &mut scratch),
                        matcher.matches(oracle.as_str()),
                        "{query:?} at {entry}"
                    );
                }
            }
        }
        let parent = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "outer")
            .unwrap();
        view.narrow_to_symbol(parent);
        view.refresh_tree_search();
        view.wait_tree_labels();
        assert_eq!(view.tree_labels.builds, builds, "narrowing rebuilt labels");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn later_source_tree_search_edits_do_not_allocate_per_symbol() {
    for width in [100, 54] {
        let mut counts = Vec::new();
        for symbols in [1000, 2000] {
            let source = (0..symbols)
                .map(|i| format!("fn item_{i}() {{}}\n"))
                .collect::<String>();
            let (mut view, path) = open_ready("tree-label-alloc", "rs", &source, None);
            view.wait_for_outline();
            view.resize(width, 30);
            focus_tree(&mut view);
            key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
            key(&mut view, KeyCode::Char('i'), KeyModifiers::NONE);
            let builds = view.tree_labels.builds;
            assert_eq!(builds, view.outline.len(), "one label per outline node");
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            });
            assert!(!view.tree_search().unwrap().matches.is_empty());
            assert_eq!(view.tree_labels.builds, builds, "later edit rebuilt labels");
            counts.push(allocations);
            std::fs::remove_file(path).unwrap();
        }
        assert!(
            counts[1] <= counts[0] + 4 && counts[1] < 64,
            "later edit allocations at {width} columns: {counts:?}"
        );
    }
}

#[test]
fn source_tree_labels_reject_equal_size_outline_replacement() {
    let (mut view, path) = open_ready(
        "tree-label-replacement",
        "rs",
        "fn needle() {}\nfn other() {}\n",
        None,
    );
    focus_tree(&mut view);
    key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
    for ch in "needle".chars() {
        key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(view.tree_search().unwrap().matches.len(), 1);
    let old_builds = view.tree_labels.builds;
    let mut replacement = (*view.buffer.outline).clone();
    let symbol = replacement
        .iter_mut()
        .find(|item| item.name == "needle")
        .unwrap();
    symbol.label = "fn fresh".into();
    view.buffer.outline = Arc::new(replacement);
    view.refresh_tree_search();
    view.wait_tree_labels();
    assert!(view.tree_search().unwrap().matches.is_empty());
    assert!(view.tree_labels.builds > old_builds);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_tree_search_step_restores_displaced_match() {
    let source = unique_tree_search_fixture(|i, target| {
        if target {
            "fn unique_target() {}\n".to_owned()
        } else {
            format!("fn heading_{i}() {{}}\n")
        }
    });
    let (mut view, path) = open_ready("tree-step-displaced", "rs", &source, None);
    view.resize(100, 20);
    focus_tree(&mut view);
    search_unique_tree_target(|key| {
        view.handle(Event::Key(key));
    });
    view.wait_tree_labels();
    let target = view.tree_search().unwrap().matches[0];
    assert_eq!(view.tree.cursor, target);
    view.symbol_tree().scroll(10);
    assert_ne!(view.tree.cursor, target);
    key(&mut view, KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert_eq!(view.tree.cursor, target);
    key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    assert!(view.tree_search().is_none());
    assert_eq!(view.tree.cursor, target);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_tree_search_keeps_rows_and_input_while_labels_are_held() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (mut view, path) = open_ready(
        "tree-label-held",
        "rs",
        "fn alpha() {}\nfn target() {}\n",
        None,
    );
    focus_tree(&mut view);
    let mut frame = Canvas::new(100, 30);
    view.draw(&mut frame).unwrap();
    let previous = view.tree_lines.lines.clone();
    let previous_screen: Vec<_> = (0..view.tree_rows())
        .map(|row| frame.row_text(row))
        .collect();
    key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let (gate, started_rx, release_tx) = super::super::outline_tree::tests::held_labels();
    view.tree_label_gate = Some(gate);
    let (returned_tx, returned_rx) = mpsc::channel();
    let dispatch = std::thread::spawn(move || {
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));
        let _ = returned_tx.send(view);
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let returned = returned_rx.recv_timeout(Duration::from_secs(5));
    if returned.is_err() {
        let _ = release_tx.send(());
    }
    let mut view = returned.expect("input waited for source labels");
    dispatch.join().unwrap();
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::NONE,
    )));
    assert_eq!(view.tree_search().unwrap().query, "ta");
    assert!(!view.tree.search_ready());
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert_eq!(view.tree_search().unwrap().query, "ta");
    assert!(!view.tree.search_ready());
    assert_eq!(view.tree_lines.lines, previous);
    frame.begin_frame(100, 30);
    view.draw(&mut frame).unwrap();
    let pending_screen: Vec<_> = (0..view.tree_rows())
        .map(|row| frame.row_text(row))
        .collect();
    assert_eq!(pending_screen, previous_screen[..pending_screen.len()]);
    assert!(started_rx.try_recv().is_err(), "edits share one producer");
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
    )));
    assert!(view.tree_search().is_none());
    assert!(!view.tree_label_work.pending());
    release_tx.send(()).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_tree_rejects_held_labels_for_a_replaced_outline() {
    use std::time::Duration;

    let (mut view, path) = open_ready(
        "tree-label-held-replacement",
        "rs",
        "fn needle() {}\nfn other() {}\n",
        None,
    );
    focus_tree(&mut view);
    key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let (gate, started, release) = super::super::outline_tree::tests::held_labels();
    view.tree_label_gate = Some(gate);
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('n'),
        KeyModifiers::NONE,
    )));
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    for ch in "eedle".chars() {
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
        )));
    }
    let mut replacement = (*view.buffer.outline).clone();
    let symbol = replacement
        .iter_mut()
        .find(|item| item.name == "needle")
        .unwrap();
    symbol.label = "fn fresh".into();
    view.buffer.outline = Arc::new(replacement);
    view.tree_label_gate = None;
    view.refresh_tree_search();
    release.send(()).unwrap();
    view.wait_tree_labels();
    assert!(view.tree_search().unwrap().matches.is_empty());
    view.tree_search_mut().unwrap().query = "fresh".into();
    view.refresh_tree_search();
    assert_eq!(view.tree_search().unwrap().matches.len(), 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_tree_search_stays_in_tree_and_cancel_restores_selection() {
    let (path, link) = temp_source(
        "source-tree-search",
        "rs",
        "mod inner {\n fn first() {}\n fn second() {}\n}\n",
    );
    let link = FileLink {
        line: Some(2),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    view.handle(key(KeyCode::Char('t'), KeyModifiers::NONE));
    view.wait_for_search_work();
    if !view.tree_only() {
        view.handle(key(KeyCode::Char('t'), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    let origin = view.tree.cursor;
    view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    assert!(view.tree_only() && view.tree_search().is_some());
    for ch in "second".chars() {
        view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    view.wait_tree_labels();
    assert_eq!(view.outline[view.tree.cursor].line, 3);
    view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    assert!(view.tree_only() && view.tree_search().is_none());
    assert_eq!(view.tree.cursor, origin);
    view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
    view.wait_for_search_work();
    for ch in "fn".chars() {
        view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        view.wait_for_search_work();
    }
    let search = |view: &SourceView| view.tree_search().unwrap().selected;
    assert_eq!(view.tree_search().unwrap().matches.len(), 2);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &pere_lang::modes::RUST_MODE,
        &[Mode::Minibuffer, Mode::TreeSearch],
    );
    let press_endpoint = |view: &mut SourceView, map: &mut Keymap, code, command| {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(map.feed(key), Resolution::Command(command));
        view.handle(Event::Key(key));
        view.wait_for_search_work();
    };
    let query = view.tree_search().unwrap().query.clone();
    let input_cursor = view.tree_search().unwrap().input_cursor;
    press_endpoint(
        &mut view,
        &mut keymap,
        KeyCode::Home,
        Command::SelectionStart,
    );
    assert_eq!(search(&view), 0);
    press_endpoint(&mut view, &mut keymap, KeyCode::End, Command::SelectionEnd);
    assert_eq!(search(&view), 1);
    assert_eq!(view.tree_search().unwrap().query, query);
    assert_eq!(view.tree_search().unwrap().input_cursor, input_cursor);
    for (character, command, expected_cursor) in [
        ('a', Command::InputStart, 0),
        ('e', Command::InputEnd, query.chars().count()),
    ] {
        let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL);
        assert_eq!(keymap.feed(key), Resolution::Command(command));
        view.handle(Event::Key(key));
        view.wait_for_search_work();
        assert_eq!(search(&view), 1);
        assert_eq!(view.tree_search().unwrap().input_cursor, expected_cursor);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_query_word_edits_match_org_controls() {
    let mut query = "alpha beta".to_owned();
    let mut cursor = query.len();
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)
        ),
        QueryEdit::Moved
    );
    assert_eq!(&query[cursor..], "beta");
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)
        ),
        QueryEdit::Changed
    );
    assert_eq!(query, "alpha ");
    query = "one tWo".to_owned();
    cursor = 4;
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT)
        ),
        QueryEdit::Changed
    );
    assert_eq!((query.as_str(), cursor), ("one Two", 7));
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)
        ),
        QueryEdit::Moved
    );
    assert_eq!(cursor, 0);
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)
        ),
        QueryEdit::Moved
    );
    assert_eq!(cursor, 1);
    assert_eq!(
        edit_query(
            &mut query,
            &mut cursor,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)
        ),
        QueryEdit::Changed
    );
    assert_eq!(query, "o");
}

#[test]
fn unsupported_source_tree_keeps_contents_visible() {
    let (path, link) = temp_source("no-outline", "txt", "ordinary text\n");
    let link = FileLink {
        line: Some(1),
        ..link
    };
    let mut view = SourceView::open(&link, 80, 24).unwrap();
    view.wait_for_outline();
    assert!(view.outline_ready);
    assert!(!view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
    ))));
    assert!(!view.tree_only());
    assert_eq!(view.echo_message(), Some("No outline for this file"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn click_below_the_end_of_file_keeps_point_and_marks() {
    let (path, link) = temp_source(
        "source-click-eof",
        "rs",
        "fn a() {}\nfn b() {}\nfn c() {}\n",
    );
    let mut view = SourceView::open(&link, 80, 12).unwrap();
    view.wait_for_outline();
    let click = |row| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let point = view.point;
    let marks = view.marks.len();
    view.handle(click(8));
    view.wait_for_search_work();
    assert_eq!(view.point, point);
    assert_eq!(view.marks.len(), marks);
    assert!(view.point >= 1);
    // At the top of the file there is no header row: row 1 is line 2.
    view.handle(click(1));
    view.wait_for_search_work();
    assert_eq!(view.point, 2);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn layout_transfer_keeps_wrapped_top_independent_of_point_and_observes_movement() {
    let source = format!(
        "{}\n{}",
        "αβγδ0123456789".repeat(30),
        "next line\n".repeat(40)
    );
    let (mut view, path) = open_ready("transfer-wrap", "txt", &source, None);
    view.resize(12, 12);
    view.draw(&mut Canvas::new(12, 12)).unwrap();
    // Point on a later row of the same wrapped line, shown below the top.
    view.move_point(5);
    view.top = 3;
    let column = view.editor_column();
    assert!(column > 12);
    let top = reload::capture_layout(&view);
    let super::super::state_transfer::Viewport::Source(anchor, _) = top.viewport else {
        panic!("missing wrapped top anchor");
    };
    assert!(anchor.source_column > 1);
    let cache = view.cache.len();
    view.resize(20, 12);
    assert_eq!(view.top, view.row_for_source_mark(anchor).unwrap());
    assert_eq!(view.cache.len(), cache);
    assert_eq!(view.editor_column(), column);
    assert!(
        view.current_line_highlight
            .frame(view.point_line(), LineContext::Normal, false)
            .background()
            .is_some()
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn fundamental_wrapped_movement_marks_clicks_and_resize_keep_source_columns() {
    let source = "0123456789abcdefghij\nnext line\n";
    let (mut view, path) = open_ready("wrap-position", "txt", source, None);
    super::super::line_wrap::LineWrapOwner::configure_line_wrap(
        &mut view,
        super::super::line_wrap::Defaults {
            style: super::super::line_wrap::Style::Character,
        },
    );
    view.resize(8, 24);
    assert_eq!(view.visible.len, 5);
    // No header row: screen rows are visible rows.
    let mut first_frame = Canvas::new(8, 24);
    view.draw(&mut first_frame).unwrap();
    view.move_point(1);
    view.draw(&mut first_frame).unwrap();
    assert_eq!(
        crate::tui::current_line::cell_background(&first_frame, 1, 0),
        faces::SELECTED_LINE.bg
    );
    assert_eq!(
        crate::tui::current_line::cell_background(&first_frame, 0, 0),
        None
    );
    assert_eq!(
        (view.point, view.editor_column(), view.visible_row()),
        (1, 8, 1)
    );
    let mark = view.current_mark();
    let external = FileMark::source(&path, None, mark.clone());
    assert_eq!(external.source_mark(), mark);
    view.resize(12, 24);
    assert_eq!(
        (view.point, view.editor_column(), view.visible_row()),
        (1, 8, 0)
    );
    view.restore_external_mark(mark.clone());
    view.resize(8, 24);
    assert_eq!(view.visible_row(), 1);
    view.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    view.wait_for_search_work();
    assert_eq!((view.point, view.editor_column()), (1, 17));
    view.restore_external_mark(mark);
    view.draw(&mut Canvas::new(8, 24)).unwrap();
    let mut frame = Canvas::new(8, 24);
    view.draw(&mut frame).unwrap();
    // A file without symbols never shows a header (decision-header-bof).
    assert_eq!(frame.row_text(0), "0123456↩");
    assert_eq!(frame.row_text(1), "789abcd↩");
    assert_eq!(frame.row_text(2).trim_end(), "efghij");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn wrapped_search_lands_on_the_match_and_highlights_across_a_break() {
    use crate::tui::current_line::cell_background;
    let source = "0123456789abcdefghij\nlast\n";
    let (mut view, path) = open_ready("wrap-search", "txt", source, None);
    super::super::line_wrap::LineWrapOwner::configure_line_wrap(
        &mut view,
        super::super::line_wrap::Defaults {
            style: super::super::line_wrap::Style::Character,
        },
    );
    view.resize(8, 24);
    view.start_search(false);
    view.search_mut().unwrap().query = "89abc".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    assert_eq!(
        (view.point, view.editor_column(), view.visible_row()),
        (1, 14, 1)
    );
    // A second match crosses the 7-column boundary.
    view.search_mut().unwrap().query = "6789".to_owned();
    view.refresh_search();
    view.wait_for_search_work();
    let mut frame = Canvas::new(8, 24);
    view.draw(&mut frame).unwrap();
    assert_eq!(
        cell_background(&frame, 0, 6),
        faces::SEARCH_CURRENT_MATCH.bg
    );
    assert_eq!(
        cell_background(&frame, 1, 0),
        faces::SEARCH_CURRENT_MATCH.bg
    );
    view.resize(12, 24);
    assert_eq!((view.point, view.editor_column()), (1, 11));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn continuation_and_end_markers_have_independent_live_faces() {
    let source = "    call.with_a_long_name().and_another_call().and_more();\n";
    for width in [100, 54] {
        // Force continuations at either real terminal width.
        let repeated = source.repeat(4).replace('\n', "");
        let (mut wrapped, wrapped_path) = open_ready("wrap-faces-wide", "txt", &repeated, None);
        wrapped.resize(width, 30);
        for swapped in [false, true] {
            let colours = if swapped {
                ([34, 51, 68], [85, 102, 119])
            } else {
                ([85, 102, 119], [34, 51, 68])
            };
            let theme = faces::Theme {
                faces: vec![
                    (
                        faces::LINE_WRAP_CONTINUATION,
                        faces::FaceAttributes {
                            fg: Some(Some(colours.0)),
                            ..Default::default()
                        },
                    ),
                    (
                        faces::LINE_WRAP_INDICATOR,
                        faces::FaceAttributes {
                            fg: Some(Some(colours.1)),
                            ..Default::default()
                        },
                    ),
                ],
                ..Default::default()
            };
            faces::activate(&[&theme]);
            let mut frame = Canvas::new(width, 30);
            wrapped.draw(&mut frame).unwrap();
            let mut counts = [0, 0];
            for row in 0..30 {
                for cell in frame.row(row) {
                    let marker = match char::from_u32(cell.glyph) {
                        Some('↪') => 0,
                        Some('↩') => 1,
                        _ => continue,
                    };
                    assert_eq!(
                        frame.palette.rgb_of(cell.fg),
                        Some(if marker == 0 { colours.0 } else { colours.1 })
                    );
                    counts[marker] += 1;
                }
            }
            assert!(counts.iter().all(|count| *count > 0), "{counts:?}");
        }
        faces::activate(&[]);
        std::fs::remove_file(wrapped_path).unwrap();
    }
}

#[test]
fn attached_windows_reuse_geometry_without_sharing_point_or_viewport() {
    let (mut original, path) = open_ready(
        "projection-sharing",
        "txt",
        &"let value = 123;\n".repeat(6000),
        None,
    );
    original.wait_until("initial projection", |view| view.projection_job.is_none());
    let mut peer = original.attached_view(80, 24);
    assert!(Arc::ptr_eq(
        &original.buffer.projections,
        &peer.buffer.projections
    ));
    assert!(
        peer.projection_job.is_none(),
        "same-width attachment is a cache hit"
    );
    peer.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    for _ in 0..9 {
        key(&mut peer, KeyCode::Down, KeyModifiers::NONE);
    }
    let point = peer.point;
    assert!(point > original.point);
    peer.resize(54, 24);
    peer.wait_until("peer projection", |view| view.projection_job.is_none());
    assert_eq!(peer.point, point);
    peer.resize(80, 24);
    assert!(
        peer.projection_job.is_none(),
        "returning to cached width is immediate"
    );
    assert_eq!(peer.point, point);
    assert_eq!(original.point, 1);
    assert_eq!(original.top, 0);
    assert_eq!(original.projection_width, 80);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn wrapped_warm_drawing_and_motion_do_not_allocate() {
    let source = "0123456789 abcdefghij ".repeat(10) + "\n";
    let (mut view, path) = open_ready("wrap-alloc", "txt", &source.repeat(40), None);
    for width in [100, 54] {
        view.resize(width, 30);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        let mut frame = Canvas::new(width, 30);
        // Prepare every line used by the warm scrolling loop.
        for line in 1..=view.total {
            view.prepare_literal_line(line);
        }
        for _ in 0..3 {
            view.draw(&mut frame).unwrap();
        }
        view.point_to_start();
        for _ in 0..8 {
            view.move_point(1);
            view.draw(&mut frame).unwrap();
        }
        view.point_to_start();
        view.draw(&mut frame).unwrap();
        let mut counts = [(0, 0); 8];
        for count in &mut counts {
            count.0 = crate::alloc_count::count_allocations(|| view.move_point(1)).1;
            count.1 = crate::alloc_count::count_allocations(|| view.draw(&mut frame).unwrap()).1;
        }
        assert_eq!(counts, [(0, 0); 8], "width {width}");
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn large_wrapped_resize_adopts_only_the_latest_projection() {
    let source = "0123456789 abcdefghij ".repeat(10) + "\n";
    let (mut view, path) = open_ready("wrap-worker", "txt", &source.repeat(400), None);
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    // The first viewport needs only a partial projection; let the
    // complete one land so it is cached for the resizes below.
    view.wait_until("complete projection", |view| view.projection_job.is_none());
    assert!(view.projection_window.is_none());
    use super::buffer::InteractionReadiness;
    assert!(!view.interaction_pending());
    assert!(!view.interaction_task_pending());
    // Background syntax outside the visible viewport does not delay a result.
    view.full_pending = true;
    view.pending.insert(usize::MAX);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!view.interaction_pending());
        }
    });
    assert_eq!(allocations, 0);
    view.pending.remove(&usize::MAX);
    view.full_pending = false;
    view.resize(54, 30);
    assert!(view.projection_job.is_some());
    // A window around the viewport is laid out while the rest reflows.
    assert!(view.projection_window.is_some());
    assert!(!view.interaction_pending());
    assert!(!view.interaction_task_pending());
    view.resize(80, 30);
    assert!(view.projection_job.is_none());
    assert_eq!(view.projection_width, 80);
    view.resize(54, 30);
    view.resize(100, 30);
    let deadline = Instant::now() + Duration::from_secs(10);
    while view.projection_job.is_some() && Instant::now() < deadline {
        view.poll();
        std::thread::yield_now();
    }
    assert!(view.projection_job.is_none());
    assert_eq!(view.projection_width, 100);
    assert_eq!(view.point, 1);
    let mut frame = Canvas::new(100, 30);
    view.draw(&mut frame).unwrap();
    assert_eq!(frame.row_text(1).chars().last(), Some('↩'));
    std::fs::remove_file(path).unwrap();
}
pub(super) fn hold_reflow(
    view: &mut SourceView,
    result: impl FnOnce() -> Result<Retired<projection::Reflow>, String> + Send + 'static,
) -> mpsc::Sender<()> {
    let (release, held) = mpsc::channel();
    view.projection_job = Some(WorkerJob::spawn_waking("held reflow", move |_| {
        held.recv().ok();
        result()
    }));
    release
}

fn projection_fixture(source: &str) -> SourceView {
    let link = file_link("projection-fixture.txt");
    let mut view = view_from_text(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, source, 80, 30);
    view.wait_until("initial projection", |view| view.projection_job.is_none());
    view
}

fn over_cap_source() -> String {
    format!(
        "{}{}\n{}",
        "short\n".repeat(1499),
        "x".repeat(PARTIAL_PROJECTION_BYTES + 1),
        "short\n".repeat(1500)
    )
}

#[test]
fn page_motion_is_independent_of_projection_adoption_step() {
    let source = (0..4000)
        .map(|line| format!("{line:04} {}\n", "word ".repeat(15 + line % 40)))
        .collect::<String>();
    let mut differences = Vec::new();
    for width in [100, 54] {
        let run = |release_step: usize, burst: bool| {
            let mut view = projection_fixture(&source);
            view.go_to(2000);
            view.resize(width, 30);
            assert!(view.projection_window.is_some());
            let source = Arc::clone(&view.buffer.source);
            let raw = view.buffer.resource.bytes.clone();
            let options = view.buffer.line_wrap.options();
            let release = hold_reflow(&mut view, move || {
                LiteralProjection::prepare(&source, &raw, width, true, options, None, None)
                    .map(|projection| Arc::new(projection).into())
            });
            let (_, allocations) = crate::alloc_count::count_allocations(|| view.prepare_page(1));
            assert_eq!(allocations, 0, "covered pre-motion check at width {width}");
            let mut release = Some(release);
            let mut adoption = None;
            let mut trace = Vec::new();
            let mut rewindows = 0;
            let mut frame = Canvas::new(width, 30);
            for step in 0..240 {
                if step == release_step {
                    let before = (view.point, view.visible_row(), view.top);
                    release.take().unwrap().send(()).unwrap();
                    view.wait_until("released projection", |view| view.projection_job.is_none());
                    adoption = Some((before, (view.point, view.visible_row(), view.top)));
                }
                let direction = if step < 80 {
                    KeyCode::PageDown
                } else {
                    KeyCode::PageUp
                };
                let generation = view.projection_generation;
                let before = (
                    view.point,
                    view.visible_row(),
                    view.top,
                    view.projection_window.clone(),
                );
                if burst && step == 10 {
                    view.apply_scroll_burst(super::super::ScrollBurst::Page(1), 400);
                } else {
                    view.handle(Event::Key(KeyEvent::new(direction, KeyModifiers::NONE)));
                }
                let moved = (view.point, view.visible_row(), view.top);
                view.poll();
                view.draw(&mut frame).unwrap();
                rewindows += view.projection_generation.wrapping_sub(generation);
                trace.push((before, moved, view.point, view.point_part));
            }
            (view.point, adoption.unwrap(), trace, rewindows)
        };
        let early = run(0, false);
        let late = run(160, false);
        let first = early
            .2
            .iter()
            .zip(&late.2)
            .position(|(a, b)| (a.2, a.3) != (b.2, b.3));
        assert_eq!(late.3, if width == 100 { 8 } else { 3 }, "re-window count");
        if early.0 != late.0 {
            differences.push((
                width,
                early.0,
                late.0,
                early.1,
                late.1,
                (early.3, late.3),
                first.map(|i| (i, early.2[i].clone(), late.2[i].clone())),
            ));
        }
        if width == 100 {
            let early_burst = run(0, true);
            let late_burst = run(160, true);
            assert_ne!(
                early_burst.0, late_burst.0,
                "a coalesced burst still crosses the prepared page"
            );
        }
    }
    assert!(differences.is_empty(), "{differences:?}");
}

#[test]
fn page_motion_estimates_an_unprepared_over_cap_line() {
    let mut view = projection_fixture(&over_cap_source());
    view.go_to(1000);
    view.resize(54, 30);
    let source = Arc::clone(&view.buffer.source);
    let raw = view.buffer.resource.bytes.clone();
    let options = view.buffer.line_wrap.options();
    let release = hold_reflow(&mut view, move || {
        LiteralProjection::prepare(&source, &raw, 54, true, options, None, None)
            .map(|projection| Arc::new(projection).into())
    });
    assert!(!view.projection_window.as_ref().unwrap().contains(&1499));
    assert_eq!(view.projection_counts[1499], 1);
    view.go_to(1499);
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::PageDown,
        KeyModifiers::NONE,
    )));
    assert!(view.point > 1500, "page crosses the one-row estimate");
    release.send(()).unwrap();
    view.wait_until("complete projection", |view| view.projection_job.is_none());
}

#[test]
fn a_partial_projection_keeps_point_visible_until_reflow_lands() {
    let line = "0123456789 abcdefghij ".repeat(10) + "\n";
    let (mut view, path) = open_ready("partial-reflow", "txt", &line.repeat(4000), None);
    view.wait_until("complete projection", |view| view.projection_job.is_none());
    let point_visible = |view: &SourceView| {
        let first = view.frame_layout().content_top(view.top);
        (first..first + view.viewport()).contains(&view.visible_row())
    };
    // A new width starts a complete reflow; hold it so the partial
    // projection stays in place for every check below.
    view.resize(54, 30);
    let source = Arc::clone(&view.buffer.source);
    let raw = view.buffer.resource.bytes.clone();
    let options = view.buffer.line_wrap.options();
    let release = hold_reflow(&mut view, move || {
        LiteralProjection::prepare(&source, &raw, 54, true, options, None, None)
            .map(|prepared| Arc::new(prepared).into())
    });
    for target in [3500, 4000] {
        view.go_to(target);
        let mut frame = Canvas::new(54, 30);
        view.draw(&mut frame).unwrap();
        let window = view
            .projection_window
            .clone()
            .expect("a partial projection");
        assert!(window.contains(&(target - 1)));
        assert!(window.len() < 1000, "the partial window is bounded");
        assert!(view.literal_lines.get(0).is_none());
        assert!(point_visible(&view), "line {target} is off screen");
        assert!(!buffer::StyledRows::geometry_pending(&view));
    }
    release.send(()).unwrap();
    view.wait_until("complete projection", |view| view.projection_job.is_none());
    assert!(view.projection_window.is_none());
    assert!(view.literal_lines.get(0).is_some());
    assert!(
        point_visible(&view),
        "the complete projection moved point off screen"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn completed_unpolled_recovery_cancellation_retires_the_counts_off_ui() {
    let line = "0123456789 abcdefghij ".repeat(3) + " tailtail\n";
    let (mut view, path) = open_ready("recovery-cancel", "txt", &line.repeat(40_000), None);
    view.wait_until("initial projection", |view| view.projection_job.is_none());
    view.suspend_highlighting();
    view.resize(54, 30);
    view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
        Err("forced reflow failure".to_owned())
    }));
    view.wait_until("failed projection", |view| view.projection_job.is_none());
    view.go_to(3500);
    assert!(view.project_viewport_window());
    let mut recovery = view.projection_job.take().unwrap().wait_result().unwrap();
    assert!(recovery.window.is_some());
    assert_eq!(recovery.projection.counts.len(), 40_000);
    let counts = Arc::downgrade(&recovery.projection.counts);
    assert_eq!(counts.strong_count(), 1, "uncached counts have one owner");
    let (sent, received) = std::sync::mpsc::channel();
    recovery.drop_probe = Some(projection::DropProbe(Box::new(move || {
        sent.send((thread::current().id(), counts.strong_count()))
            .unwrap();
    })));
    view.projection_job = Some(WorkerJob::spawn_waking("completed recovery", move |_| {
        Ok(recovery)
    }));
    // Retain a completed result in the production job's queue. A new
    // layout cancels it through project_rows without ordinary UI polling.
    view.projection_job.as_mut().unwrap().wait_ready();
    view.resize(80, 30);
    let (dropped_on, owners) = received.recv_timeout(Duration::from_secs(10)).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(owners, 0, "the last whole-file counts owner was destroyed");
    assert_ne!(dropped_on, thread::current().id(), "counts destroyed on UI");
}

#[test]
fn failed_recovery_metadata_stays_off_ui_as_offscreen_content_grows() {
    use super::buffer::StyledRows;
    let line = "0123456789 abcdefghij ".repeat(3) + " tailtail\n";
    for wrapped in [true, false] {
        let mut observations = Vec::new();
        for total in [4000, 40_000] {
            let (mut view, path) = open_ready(
                &format!("recovery-metadata-{wrapped}-{total}"),
                "txt",
                &line.repeat(total),
                None,
            );
            view.wait_until("initial projection", |view| view.projection_job.is_none());
            view.suspend_highlighting();
            if !wrapped {
                view.buffer.line_wrap.toggle();
            }
            view.resize(54, 30);
            view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                Err("forced reflow failure".to_owned())
            }));
            view.wait_until("failed projection", |view| view.projection_job.is_none());
            projection::METADATA_LINES.with(|count| count.set(0));
            view.go_to(3500);
            let deadline = Instant::now() + Duration::from_secs(30);
            while !view.visible_rows_styled() || view.geometry_pending() {
                view.poll();
                assert!(Instant::now() < deadline, "window recovery stalled");
                thread::yield_now();
            }
            let window = view.projection_window.clone().unwrap();
            assert!(window.contains(&3499) && window.len() < 1000);
            let visited = projection::METADATA_LINES.with(std::cell::Cell::get);
            observations.push((window, visited));
            view.draw(&mut Canvas::new(54, 30)).unwrap();
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(
            observations[0].0, observations[1].0,
            "the window must stay fixed"
        );
        assert_eq!(
            (observations[0].1, observations[1].1),
            (0, 0),
            "whole-file metadata visited on UI, wrapped={wrapped}"
        );
    }
}

#[test]
fn failed_reflow_arms_recovery_with_a_complete_syntax_cache() {
    use super::buffer::{InteractionReadiness, StyledRows};
    let source = (0..4000)
        .map(|index| format!("// row_{index:04} {}\n", "word ".repeat(12)))
        .collect::<String>();
    assert!(source.len() < 512 * 1024);
    for wrapped in [true, false] {
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                &format!("failed-cached-{wrapped}-{width}"),
                "rs",
                &source,
                None,
            );
            view.wait_until("complete syntax and geometry", |view| {
                view.fully_cached && view.projection_job.is_none()
            });
            if !wrapped {
                view.buffer.line_wrap.toggle();
            }
            view.resize(width, 30);
            assert!(view.projection_window.is_some());
            view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                Err("forced reflow failure".to_owned())
            }));
            view.wait_until("failed projection", |view| view.projection_job.is_none());
            view.wait_until("settled cached viewport", |view| view.optional_work() == 0);
            assert!(view.fully_cached && view.partial.is_empty() && view.approximate.is_empty());
            view.go_to(3500);
            let mark = view.current_mark();
            assert!(view.geometry_pending());
            assert_ne!(
                view.optional_work(),
                0,
                "geometry recovery must arm independently of syntax demand"
            );
            let deadline = Instant::now() + Duration::from_secs(30);
            // Exercise the ordinary poll and pre-composition readiness gate;
            // no direct call to projection recovery can rescue this fixture.
            while !view.visible_rows_styled() || view.geometry_pending() {
                view.poll();
                assert!(
                    Instant::now() < deadline,
                    "cached viewport recovery stalled"
                );
                thread::yield_now();
            }
            assert_eq!(view.current_mark(), mark);
            assert!(!view.interaction_pending());
            assert!(view.fully_cached);
            assert!(view.projection_job.is_none());
            assert!(view.projection_covers_viewport());
            view.draw(&mut Canvas::new(width, 30)).unwrap();
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn failed_reflow_rewindows_without_losing_point_or_viewport() {
    for wrapped in [true, false] {
        for width in [100, 54] {
            let line = "0123456789 abcdefghij ".repeat(12) + "\n";
            let (mut view, path) = open_ready(
                &format!("failed-reflow-{wrapped}-{width}"),
                "txt",
                &line.repeat(4000),
                None,
            );
            view.wait_until("initial projection", |view| view.projection_job.is_none());
            view.suspend_highlighting();
            if !wrapped {
                view.buffer.line_wrap.toggle();
            }
            view.resize(width, 30);
            let original = view.projection_window.clone().expect("partial adoption");
            let (release, receive) = mpsc::channel();
            view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", move |_| {
                receive.recv().unwrap();
                Err("forced reflow failure".to_owned())
            }));
            let point = view.current_mark();
            let top = view.top;
            release.send(()).unwrap();
            view.wait_until("failed projection", |view| view.projection_job.is_none());
            assert_eq!(view.error.as_deref(), Some("forced reflow failure"));
            assert_eq!(view.projection_window, Some(original.clone()));
            assert_eq!(view.current_mark(), point);
            assert_eq!(view.top, top);
            for target in [3500, 2000, 1] {
                view.go_to(target);
                let mark = view.current_mark();
                let first = view.frame_layout().content_top(view.top);
                let offset = view.visible_row() - first;
                assert!(!view.projection_covers_viewport());
                assert!(buffer::StyledRows::geometry_pending(&view));
                view.wait_until("recovered window", |view| view.projection_covers_viewport());
                assert_eq!(view.current_mark(), mark);
                let first = view.frame_layout().content_top(view.top);
                assert_eq!(view.visible_row() - first, offset);
                let top = view.top;
                let mut frame = Canvas::new(width, 30);
                view.draw(&mut frame).unwrap();
                assert_eq!(view.current_mark(), mark);
                assert_eq!(view.top, top);
                let window = view.projection_window.clone().expect("partial recovery");
                assert!(window.contains(&(target - 1)));
                assert!(
                    view.projection_job.is_none(),
                    "failed layout retried in full"
                );
                assert!(view.projection_covers_viewport());
                assert!(!buffer::StyledRows::geometry_pending(&view));
                assert!(!buffer::InteractionReadiness::interaction_pending(&view));
                let expected = buffer::LiteralProjector::new(
                    view.projection_width,
                    view.projection_options,
                    wrapped,
                )
                .project_source_checked(
                    &line,
                    buffer::LiteralSource {
                        raw: &line,
                        display: &line,
                        hidden: &[],
                    },
                    || Ok(()),
                )
                .unwrap();
                let actual = view.literal_lines.get(target - 1).unwrap();
                if wrapped {
                    assert_eq!(actual.rows.len(), expected.rows.len());
                    assert!(actual.rows.len() > 1);
                    for (actual, expected) in actual.rows.iter().zip(&expected.rows) {
                        assert_eq!(
                            pere_text::strip_ansi(&actual.text),
                            pere_text::strip_ansi(&expected.text)
                        );
                    }
                } else {
                    // Truncation stores 128-column chunks, but exposes one
                    // physical row per line to the viewport.
                    assert_eq!(actual.rows.len(), expected.rows.len());
                    let row = view.visible.row_of(target).unwrap();
                    assert_eq!(view.visible.part_at(row), 0);
                    assert_eq!(view.visible.line_at(row + 1), Some(target + 1));
                    assert!(frame.row_text(1).contains("0123456789"));
                }
                // Repeated polling/drawing must not restart the failed full job.
                for _ in 0..3 {
                    view.poll();
                    view.draw(&mut frame).unwrap();
                    assert!(view.projection_job.is_none());
                }
            }
            // An old partial window cannot cover a different wrapping policy.
            view.buffer.line_wrap.toggle();
            view.resize(width, 30);
            assert_eq!(view.projection_wrapped, !wrapped);
            assert_eq!(view.projection_width, if wrapped { 128 } else { width });
            view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                Err("second reflow failure".to_owned())
            }));
            view.wait_until("second failure", |view| view.projection_job.is_none());
            view.draw(&mut Canvas::new(width, 30)).unwrap();
            assert!(view.projection_covers_viewport());
            assert_eq!(view.projection_wrapped, !wrapped);
            // A genuinely new layout may prepare a complete projection again.
            if !view.buffer.line_wrap.effective() {
                view.buffer.line_wrap.toggle();
            }
            view.resize(width + 1, 30);
            view.wait_until("new projection", |view| view.projection_job.is_none());
            assert!(!view.projection_failed);
            assert!(view.projection_window.is_none());
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn failed_reflow_without_a_partial_window_stays_unready_without_retrying() {
    let line = "word ".repeat(40 * 1024) + "\n";
    let (mut view, path) = open_ready("failed-reflow-budget", "txt", &line.repeat(2), None);
    view.wait_until("initial projection", |view| view.projection_job.is_none());
    view.suspend_highlighting();
    view.resize(54, 30);
    assert!(view.projection_job.is_some());
    assert!(view.projection_window.is_none());
    view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
        Err("forced reflow failure".to_owned())
    }));
    view.wait_until("failed projection", |view| view.projection_job.is_none());
    for _ in 0..3 {
        view.project_rows(54);
        view.poll();
        assert!(view.projection_job.is_none());
        assert!(buffer::StyledRows::geometry_pending(&view));
    }
    // Returning to an already complete layout clears the failed request.
    view.resize(80, 24);
    assert!(!view.projection_failed);
    assert!(view.projection_job.is_none());
    assert!(!buffer::StyledRows::geometry_pending(&view));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn partial_projection_does_not_include_a_line_past_its_byte_budget() {
    let mut view = projection_fixture(&over_cap_source());
    view.go_to(1400);
    view.resize(54, 30);
    let window = view
        .projection_window
        .as_ref()
        .expect("bounded viewport projection");
    assert!(
        !window.contains(&1499),
        "oversized margin line was projected"
    );
    assert!(view.literal_lines.get(1499).is_none());
    assert_eq!(view.projection_counts[1499], 1);
}

#[test]
fn source_glyph_mapping_keeps_joined_and_combining_columns() {
    let raw = "a👩\u{200d}💻e\u{301}\t表x";
    for (screen, source) in [
        (0, 1),
        (1, 2),
        (2, 2),
        (3, 5),
        (4, 7),
        (7, 7),
        (8, 8),
        (9, 8),
        (10, 9),
        (11, 10),
    ] {
        assert_eq!(char_column_at(raw, &[], screen), source, "display {screen}");
    }
}

#[test]
fn buried_wrapped_link_marks_restore_the_source_column() {
    let source = "# prefix prefix [[file:other.org][表表 link label]] trailing trailing\n";
    let (mut view, path) = open_ready("wrap-buried-mark", "txt", source, None);
    view.resize(12, 24);
    view.move_point(2);
    let mark = view.current_mark();
    let part = view.visible_row();
    view.suspend_highlighting();
    view.restore_external_mark(mark.clone());
    assert_eq!(view.visible_row(), part);
    assert_eq!(view.editor_column(), mark.source_column);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn native_source_panel_uses_presented_rows_and_targets() {
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
        .collect::<String>();
    let event = |kind, row| {
        Event::Mouse(MouseEvent {
            kind,
            row: row as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        })
    };
    for imenu in [false, true] {
        for (old, current) in [(12, 30), (30, 12)] {
            let (mut view, path) =
                open_ready(&format!("native-target-{imenu}-{old}"), "rs", &source, None);
            view.resize(100, old);
            if imenu {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
            } else {
                search_for(&mut view, "needle");
                view.wait_for_search_work();
            }
            let set_selected = |view: &mut SourceView, index| {
                if imenu {
                    view.picker.as_mut().unwrap().selected = index;
                } else {
                    view.search_mut().unwrap().selected = index;
                }
            };
            let selected = |view: &SourceView| {
                if imenu {
                    view.picker.as_ref().unwrap().selected
                } else {
                    view.search().unwrap().selected
                }
            };
            set_selected(&mut view, 20);
            let layout = view.frame_layout();
            let panel = layout.frame_panel();
            view.resize(100, current);
            for offset in [0, panel.candidates.height - 1] {
                set_selected(&mut view, 20);
                let first = first_visible_match(40, 20, panel.candidates.height);
                view.handle_in(
                    event(
                        MouseEventKind::Down(MouseButton::Left),
                        panel.candidates.y + offset,
                    ),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!(
                    selected(&view),
                    first + offset,
                    "imenu={imenu} {old}->{current}"
                );
            }
            for row in [
                panel.prompt.y,
                panel.candidates.y + panel.candidates.height,
                layout.echo.y,
            ] {
                set_selected(&mut view, 20);
                let before = (view.point, view.top);
                view.handle_in(
                    event(MouseEventKind::Down(MouseButton::Left), row),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!(selected(&view), 20);
                assert_eq!((view.point, view.top), before);
                assert!(view.pending_link.is_none());
            }
            set_selected(&mut view, 20);
            view.handle_in(
                event(MouseEventKind::ScrollDown, panel.candidates.y),
                Some((layout, MouseTarget::Frame(layout.frame))),
            );
            assert_eq!(selected(&view), 21);
            set_selected(&mut view, 20);
            view.handle_in(
                event(MouseEventKind::Down(MouseButton::Left), panel.candidates.y),
                Some((layout, MouseTarget::Window(layout.window))),
            );
            assert_eq!(selected(&view), 20);
            // An external menu miss cannot use its row budget to select native matches.
            if let Event::Mouse(mouse) = event(MouseEventKind::ScrollDown, panel.candidates.y) {
                view.picker_wheel(mouse, layout, MouseTarget::Frame(layout.frame));
            }
            assert_eq!(selected(&view), 20);
            if imenu {
                let mut frame = Canvas::new(100, 30);
                view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
                let first = first_visible_match(40, 20, panel.candidates.height);
                let item = view.picker.as_ref().unwrap().matches[first];
                assert!(
                    frame
                        .row_text(layout.panel.candidates.y)
                        .contains(&view.outline[item].label)
                );
            }
            if imenu {
                view.picker = None;
            } else {
                view.set_search(None);
            }
            let before = (view.point, view.top);
            view.handle_in(
                event(MouseEventKind::Down(MouseButton::Left), panel.candidates.y),
                Some((layout, MouseTarget::Frame(layout.frame))),
            );
            assert_eq!(
                (view.point, view.top),
                before,
                "closed native state cannot body-click"
            );
            view.top = 0;
            view.handle_in(
                event(MouseEventKind::ScrollDown, panel.candidates.y),
                Some((layout, MouseTarget::Frame(layout.frame))),
            );
            assert_eq!(view.top, 1, "closed native state retains ordinary wheel");
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn native_source_zero_rows_and_imenu_prompt_thresholds() {
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
        .collect::<String>();
    for imenu in [false, true] {
        let (mut view, path) = open_ready(&format!("native-zero-{imenu}"), "rs", &source, None);
        if imenu {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        } else {
            search_for(&mut view, "needle");
            view.wait_for_search_work();
        }
        for height in 4..=6 {
            view.resize(54, height);
            let layout = view.frame_layout();
            assert_eq!(
                layout.panel.candidates.height,
                if imenu { usize::from(height >= 5) } else { 0 }
            );
            assert_eq!(
                layout.panel.prompt.height,
                usize::from(!imenu || height >= 5)
            );
        }
        let mut layout = view.frame_layout();
        layout.panel.candidates.height = 0;
        view.resize(54, 30);
        for empty in [false, true] {
            if empty {
                if imenu {
                    view.picker.as_mut().unwrap().matches.clear();
                } else {
                    view.search_mut().unwrap().matches.clear();
                }
            }
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::ScrollDown,
            ] {
                let before = (view.point, view.top);
                view.handle_in(
                    Event::Mouse(MouseEvent {
                        kind,
                        column: 3,
                        row: layout.frame_panel().candidates.y as u16,
                        modifiers: KeyModifiers::NONE,
                    }),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!((view.point, view.top), before);
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn native_source_shifted_candidate_links_and_draw_budget() {
    use super::super::window::{
        BodyMinimum, FrameId, LayoutRequest, PanelSpace, ResponsivePolicy, WindowId,
    };
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}} // needle https://example.test/{i}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("native-source-links", "rs", &source, None);
    view.resize(100, 30);
    search_for(&mut view, "needle");
    view.wait_for_search_work();
    view.search_mut().unwrap().selected = 20;
    let mut request = LayoutRequest::for_screen(
        super::super::ScreenSize {
            width: 100,
            height: 30,
        },
        PanelSpace::exact(true, 2),
        BodyMinimum(0),
        true,
    );
    request.frame = FrameId(8);
    request.window = WindowId::FIRST;
    request.surface.x = 5;
    request.surface.y = 7;
    let mut layout = ResponsivePolicy::resolve(request);
    assert!(layout.rects.total.x > 5);
    let mut frame = Canvas::new(110, 40);
    view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
    let first = first_visible_match(40, 20, 2);
    let expected_line = view.search().unwrap().matches[first];
    assert!(
        frame
            .row_text(layout.panel.candidates.y)
            .contains(&format!("item{}", expected_line - 1))
    );
    let panel = layout.frame_panel();
    let candidate_links: Vec<_> = view
        .visible_links
        .iter()
        .filter(|hit| (panel.candidates.y..panel.candidates.y + 2).contains(&hit.row))
        .cloned()
        .collect();
    assert_eq!(candidate_links.len(), 2);
    let hit = &candidate_links[0];
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Left),
    ] {
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind,
                column: hit.start as u16,
                row: hit.row as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
    }
    assert_eq!(view.take_pending_link().unwrap().0, hit.target);
    assert!(view.hovered_link.is_some());
    // A stale body-link cache numerically colliding with prompt/echo is ineligible.
    for row in [panel.prompt.y, layout.echo.y - 7] {
        view.visible_links.push(LinkHit {
            anchor: false,
            row,
            start: 1,
            end: 8,
            target: "https://wrong.test/body".into(),
            prepared_offset: None,
        });
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 2,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
        assert!(view.take_pending_link().is_none());
    }
    let mut clipped = Canvas::new(110, layout.panel.candidates.y + 1);
    view.draw_leaf(&mut clipped, layout, Instant::now())
        .unwrap();
    assert_eq!(
        view.visible_links
            .iter()
            .filter(|hit| hit.row >= panel.candidates.y)
            .count(),
        1,
        "clipped second candidate produces no ghost link"
    );
    layout.panel.candidates.height = 0;
    view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
    assert!(
        !view
            .visible_links
            .iter()
            .any(|hit| hit.row >= panel.candidates.y)
    );
    let point = view.point;
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 2,
            row: panel.prompt.y as u16,
            modifiers: KeyModifiers::NONE,
        }),
        Some((layout, MouseTarget::Frame(layout.frame))),
    );
    assert_eq!(
        view.point, point,
        "frame prompt does not enter bounded source fallback"
    );
    view.set_search(None);
    let layout = view.frame_layout();
    let before = view.top;
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 2,
            row: layout.echo.y as u16,
            modifiers: KeyModifiers::NONE,
        }),
        Some((layout, MouseTarget::Frame(layout.frame))),
    );
    assert!(view.top > before, "ordinary source wheel remains unbounded");
    std::fs::remove_file(path).unwrap();
}
#[test]
fn native_input_without_a_presented_frame_does_not_guess_geometry() {
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("native-no-present", "rs", &source, None);
    view.resize(100, 12);
    view.wait_until("warm source rows", |view| {
        view.row_exact(1) && view.row_exact(12)
    });
    let wheel = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        row: 0,
        column: 0,
        modifiers: KeyModifiers::NONE,
    });
    let before = view.top;
    view.handle_in(wheel.clone(), None);
    assert_eq!(view.top, before + 1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        view.handle_in(wheel.clone(), None);
    });
    assert_eq!(allocations, 0);
    search_for(&mut view, "needle");
    view.wait_for_search_work();
    let before = (view.point, view.top, view.search().unwrap().selected);
    for kind in [
        MouseEventKind::ScrollDown,
        MouseEventKind::Down(MouseButton::Left),
    ] {
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind,
                row: 6,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            None,
        );
        assert_eq!(
            (view.point, view.top, view.search().unwrap().selected),
            before
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn native_source_mark_fallback_keeps_native_selection_and_wheel_policy() {
    use super::super::{
        App, ScreenSize,
        mark_picker::{Action, MarkPicker, Ring},
        navigation::Navigation,
        window::{BodyMinimum, LayoutRequest, PanelSpace, ResponsivePolicy},
    };
    let source = (0..40)
        .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
        .collect::<String>();
    let (mut view, path) = open_ready("native-mark-fallback", "rs", &source, None);
    view.resize(100, 30);
    search_for(&mut view, "needle");
    view.wait_for_search_work();
    view.search_mut().unwrap().selected = 20;
    let app = App::new("* Placeholder\n", &path, 100, 30);
    let mut nav = Navigation::new(app, None, false, path.clone());
    nav.source_view = Some(view);
    let document = crate::document::OutlineDocument::org("* Placeholder\n");
    let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
    picker.matches.clear();
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
        screen,
        PanelSpace::exact(true, 12),
        BodyMinimum(0),
        false,
    ));
    for (row, target, scrolls) in [
        (
            layout.frame_panel().prompt.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout.frame_panel().candidates.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout
                .mouse_body(MouseTarget::Window(layout.window))
                .unwrap()
                .y,
            MouseTarget::Window(layout.window),
            true,
        ),
    ] {
        nav.source_view.as_mut().unwrap().top = 0;
        picker = match picker.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: row as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            &mut nav,
            screen,
            layout,
            Some(target),
        ) {
            Action::Keep(picker) => picker,
            _ => panic!("wheel keeps picker"),
        };
        let view = nav.source_view.as_ref().unwrap();
        assert_eq!(view.search().unwrap().selected, 20);
        assert_eq!(view.top, usize::from(scrolls));
    }
    let view = nav.source_view.as_mut().unwrap();
    view.set_search(None);
    view.top = 0;
    picker.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        }),
        &mut nav,
        screen,
        layout,
        Some(MouseTarget::Frame(layout.frame)),
    );
    assert_eq!(nav.source_view.as_ref().unwrap().top, 1);
    let view = nav.source_view.as_mut().unwrap();
    view.set_tree_only(true);
    let before = view.tree.top;
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        }),
        Some((layout, MouseTarget::Frame(layout.frame))),
    );
    assert_eq!(view.tree.top, before + 1);
    view.start_tree_search(false);
    view.tree_search_mut().unwrap().query = "item".into();
    view.refresh_tree_search();
    view.wait_tree_labels();
    let selected = view.tree_search().unwrap().selected;
    view.handle_in(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        }),
        Some((layout, MouseTarget::Frame(layout.frame))),
    );
    assert_eq!(
        view.tree_search().unwrap().selected,
        selected + 1,
        "source tree wheel retains search stepping"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn selected_source_capabilities_follow_prompt_and_commands() {
    use buffer::SelectedView;
    let link = file_link("selected.rs");
    let mut view = view_from_text(
        &link,
        &pere_lang::modes::RUST_MODE,
        b"fn banana() {}\n",
        80,
        24,
    );
    assert!(view.scroll_body_enabled());
    assert!(view.embedded_code_work().is_none());
    assert!(view.outline_unavailable().is_none());
    assert_eq!(view.selected_input_mode(), None);
    assert!(!view.selected_search_command(None, None, None));
    assert!(view.selected_named_command(Command::IsearchForward));
    assert!(view.selected_input_mode().is_some());
    assert!(!view.scroll_body_enabled());
    assert!(view.selected_search_command(Some(Command::InputSelfInsert), None, Some("banana")));
    assert!(view.link_flash_deadline().is_none());
    assert!(!view.expire_link_flash(Instant::now()));
}

#[test]
fn cut_symbol_rows_end_with_an_ellipsis_and_fitting_rows_do_not() {
    use super::super::outline_tree::OutlineTree;
    let source = "fn run() {}\nfn a_symbol_name_far_too_long_for_the_tree_pane() {}\n";
    let (mut view, path) = open_ready("outline-cut-rows", "rs", source, None);
    view.wait_for_outline();
    view.resize(80, 24);
    let entries: Vec<_> = view
        .outline
        .iter()
        .map(|symbol| {
            let mut symbol = symbol.clone();
            let mut text = String::new();
            super::super::outline_tree::write_label(&symbol, false, &mut text);
            symbol.label = text;
            symbol
        })
        .collect();
    assert_eq!(entries.len(), 2);
    let tree = OutlineTree::new(2);
    let viewport = TreeViewport {
        body_start: 0,
        height: 2,
        width: 20,
    };
    let mut canvas = Canvas::new(20, 2);
    tree.draw(&entries, &mut canvas, viewport, None, true, true);
    let fits = pere_text::strip_ansi(&canvas.row_text(0));
    let cut = pere_text::strip_ansi(&canvas.row_text(1));
    assert!(!fits.contains('…'), "{fits}");
    assert!(cut.trim_end().ends_with('…'), "{cut}");
    assert_eq!(crate::tui::label_width(cut.trim_end()), 20, "{cut}");
    std::fs::remove_file(path).unwrap();
}

#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built outline component"]
fn warm_guest_outline_tree_redraw_neither_allocates_nor_calls_the_guest() {
    // Its own guest, so other tests' calls do not reach its counter.
    let (guest_mode, guest) = crate::ext::outline::tests::guest_mode(&pere_lang::modes::JSON_MODE);
    let source = crate::ext::outline::tests::synthetic(80_000);
    let fixture = crate::test_fixtures::FixtureDir::new(&[("guest.json", source.as_bytes())]);
    let path = fixture.path().join("guest.json");
    let calls = || guest.calls.load(std::sync::atomic::Ordering::SeqCst);
    let link = file_link(path.clone());
    let mut outlines = Vec::new();
    for mode in [&pere_lang::modes::JSON_MODE, guest_mode] {
        for width in [100, 54] {
            let before = calls();
            let mut view = SourceView::open_in_mode(&link, mode, 80, 24).unwrap();
            view.wait_for_outline();
            assert_eq!(
                calls() > before,
                std::ptr::eq(mode, guest_mode),
                "only the guest mode calls the guest"
            );
            outlines.push(Arc::clone(&view.buffer.outline));
            view.resize(width, 30);
            view.set_tree_only(true);
            let mut sweep = tree_redraw_sweep(width);
            sweep(&mut view);
            let before_draw = calls();
            let (_, count) = crate::alloc_count::count_allocations(|| sweep(&mut view));
            assert_eq!(
                count, 0,
                "warm tree redraw allocated in {} at {width}",
                mode.label
            );
            assert_eq!(calls(), before_draw, "warm tree redraw called the guest");
        }
    }
    assert!(outlines[0].len() > 100);
    assert!(outlines.iter().all(|outline| **outline == *outlines[0]));
}

#[test]
fn position_notice_eligibility_tracks_source_picker_independently_of_search() {
    use super::super::PositionData;
    use super::super::window::WindowInput;

    let (mut view, path) = open_ready("position-notice-picker", "rs", "fn example() {}\n", Some(1));
    assert!(!view.search_active());
    assert!(view.position_notice_allowed());
    view.start_symbol_picker();
    assert!(!view.search_active());
    assert!(!view.position_notice_allowed());
    assert!(view.search_input_command(Some(Command::MenuCancel), None, None));
    assert!(view.position_notice_allowed());
    view.set_tree_only(true);
    view.start_tree_search(false);
    assert!(view.search_active());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn text_prompt_open_and_close_clear_both_view_panels() {
    use super::super::App;
    use super::super::Navigation;
    use super::super::buffer::{PickerPanel, PickerRows};
    use super::super::text_prompt::TextPrompt;

    let (view, path) = open_ready("text-prompt-panels", "rs", "fn example() {}\n", Some(1));
    let mut app = App::new("* Heading\n", &path, 80, 24);
    let rows = Some(PickerRows {
        rows: 2,
        contents_only: false,
        current_line: false,
    });
    app.set_picker(rows);
    let mut nav = Navigation::new(app, None, false, path.clone());
    nav.source_view = Some(view);
    TextPrompt::open(nav.selected_view_mut());
    assert_eq!(nav.app.picker_rows, Some(2));
    assert_eq!(
        nav.source_view.as_ref().unwrap().external_picker_rows,
        Some(0)
    );
    TextPrompt::close(&mut nav);
    assert_eq!(nav.app.picker_rows, None);
    assert_eq!(nav.source_view.as_ref().unwrap().external_picker_rows, None);
    nav.source_view = None;
    TextPrompt::open(nav.selected_view_mut());
    assert_eq!(nav.app.picker_rows, Some(0));
    TextPrompt::close(&mut nav);
    assert_eq!(nav.app.picker_rows, None);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn echo_capability_exposes_source_failure_as_logged() {
    let (mut view, path) = open_ready("echo-error", "rs", "fn example() {}\n", Some(1));
    view.error = Some("source failure".into());
    assert_eq!(
        SelectedView::echo_message(&view),
        Some(("source failure", EchoKind::Logged))
    );
    view.set_echo(Some("notice".to_owned().into()));
    assert_eq!(
        SelectedView::echo_message(&view),
        Some(("notice", EchoKind::Logged))
    );
    view.set_echo(None);
    assert_eq!(
        SelectedView::echo_message(&view),
        Some(("source failure", EchoKind::Logged))
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn source_worker_mark_handle_cannot_publish_global_history() {
    use crate::tui::mark_ring::{FileMark, GlobalMarkRing, ReturnTarget};
    let source = include_str!("../../../examples/link-test/source.rs");
    let (mut view, path) = open_ready("worker-mark-permission", "rs", source, None);
    let global = GlobalMarkRing::default();
    global.bind_view(&view, &path, None, ReturnTarget::Resource);
    let origin = view.current_mark();
    view.push_mark(origin.clone());
    assert_eq!(global.snapshot().len(), 1);
    global.push(FileMark::source(
        Path::new("review-notes.org"),
        None,
        origin.clone(),
    ));
    let before = global.snapshot();
    view.prepare_worker_view();
    view.push_mark(origin.clone());
    assert_eq!(global.snapshot(), before);
    view.commit_worker_view();
    view.push_mark(origin.clone());
    assert_eq!(
        global.snapshot(),
        before,
        "returning a worker is not itself UI installation"
    );
    global.bind_view(&view, &path, None, ReturnTarget::Resource);
    view.push_mark(origin);
    assert_eq!(global.snapshot().len(), 3);
    fs::remove_file(path).unwrap();
}

#[test]
fn region_narrowed_source_whole_buffer_and_copy_use_the_symbol_extent() {
    let text = "fn before() {}\nfn target() {\n    let boots = 1;\n}\nfn after() {}\n";
    let (path, link) = temp_source("region-narrow", "rs", text);
    for width in [100, 54] {
        let mut view = SourceView::open(&link, width, 30).unwrap();
        view.wait_for_outline();
        let index = view
            .buffer
            .outline
            .iter()
            .position(|symbol| symbol.name == "target")
            .unwrap();
        view.narrow_to_symbol(index);
        let range = view.command_accessible_range().unwrap();
        assert_eq!(
            &text[range.clone()],
            "fn target() {\n    let boots = 1;\n}\n"
        );
        mark_state::run(&mut view, Command::MarkWholeBuffer, false);
        assert_eq!(view.command_source().unwrap().1, range.start);
        mark_state::run(&mut view, Command::ExchangePointAndMark, false);
        assert_eq!(view.command_source().unwrap().1, range.end);
        assert!(view.narrowed());
        assert_eq!(
            view.command_region_text(range, false).unwrap(),
            "fn target() {\n    let boots = 1;\n}\n"
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unbound_source_b_neither_pops_nor_closes() {
    let link = file_link("unbound.rs");
    let mut view = view_from_text(
        &link,
        &RUST_MODE,
        "fn first() {}\nfn second() {}\n",
        100,
        30,
    );
    let origin = view.current_mark();
    view.push_mark(origin);
    view.show_line(2);
    let point = view.current_mark();
    let marks = view.buffer.marks.snapshot();
    assert!(!view.handle_input(
        Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
        None,
        PointInput::UnpresentedFixture,
    ));
    assert_eq!(view.current_mark(), point);
    assert_eq!(view.buffer.marks.snapshot(), marks);
}
