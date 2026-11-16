//! Cursor regressions use producer cells accepted by the real presenter.
use super::{
    App, Navigation,
    buffer::BufferMarks,
    canvas::Canvas,
    cell_map::{Hit, Witness},
    cursor_motion::{CursorCommand, CursorState, Outcome, move_cursor},
    motion::{CursorWindow, VisualPoint},
    presenter::ScreenPresenter,
    window::WindowPaint,
};
use crate::document::Affinity;
use std::{io, path::Path};

pub(super) fn document(text: &str, path: &str, width: usize) -> Navigation {
    let path = Path::new(path);
    Navigation::new(
        App::new(text, path, width, 30),
        None,
        false,
        path.to_owned(),
    )
}

pub(super) fn present(nav: &mut Navigation, width: usize) -> (Canvas, Witness) {
    let mut canvas = Canvas::new(width, 30);
    let buffer = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    canvas.positions.buffer = Some(buffer);
    let layout = nav.app.frame_layout();
    nav.app.reconcile_cursor(layout, Some(buffer));
    canvas.request_cursor(nav.app.projected_cursor(layout, Some(buffer)));
    nav.app.draw_in(&mut canvas, layout).unwrap();
    let witness = nav.app.position_witness(buffer, layout);
    ScreenPresenter::default()
        .present(&mut io::sink(), &mut canvas)
        .unwrap();
    (canvas, witness)
}

fn source(text: &str, width: usize) -> (super::SourceView, Canvas, Witness) {
    use super::{
        FileLink, SourceView,
        buffer_store::{BufferStore, Provisional},
    };
    let path = Path::new("cursor.rs");
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let link = FileLink {
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = SourceView::from_resource(
        &link,
        &crate::mode::RUST_MODE,
        width,
        30,
        None,
        resource.clone(),
    )
    .unwrap();
    view.wait_until("source cursor", SourceView::first_viewport_ready);
    let mut store = BufferStore::default();
    let registered = store
        .register(
            Provisional {
                key: (path.to_owned(), None).into(),
                payload: (),
            },
            &crate::mode::RUST_MODE,
        )
        .unwrap();
    let runtime = registered.lease.runtime();
    store.admit_resource(runtime, resource).unwrap();
    store.activate(runtime).unwrap();
    let mut canvas = Canvas::new(width, 30);
    canvas.positions.buffer = Some(runtime.buffer);
    view.draw(&mut canvas).unwrap();
    let witness = view.position_witness(runtime.buffer, view.frame_layout());
    ScreenPresenter::default()
        .present(&mut io::sink(), &mut canvas)
        .unwrap();
    (view, canvas, witness)
}

pub(super) fn at(canvas: &Canvas, witness: &Witness, byte: usize) -> CursorState {
    CursorState {
        target: canvas
            .positions
            .cell_for_hit(
                witness,
                Hit {
                    byte,
                    affinity: Affinity::Before,
                },
            )
            .unwrap_or_else(|| {
                panic!("prepared source byte {byte} has no successfully presented cell")
            }),
        goal_column: None,
    }
}

pub(super) fn step(
    canvas: &Canvas,
    witness: &Witness,
    state: CursorState,
    command: CursorCommand,
) -> CursorState {
    match move_cursor(&canvas.positions, witness, &state, command, None) {
        Outcome::Moved { stop, goal } => CursorState {
            target: stop.target,
            goal_column: goal,
        },
        _ => panic!(
            "{command:?} from {:?} must move between presented cells",
            state.target
        ),
    }
}

fn step_in_window(
    view: &mut impl CursorWindow,
    canvas: &Canvas,
    witness: &Witness,
    state: CursorState,
    command: CursorCommand,
) -> CursorState {
    match super::cursor_motion::move_cursor_in_window(
        &canvas.positions.keyboard(),
        witness,
        &state,
        command,
        None,
        view,
    ) {
        Outcome::Moved { stop, goal } => CursorState {
            target: stop.target,
            goal_column: goal,
        },
        _ => panic!("{command:?} must keep displayed-row semantics for wrapped content"),
    }
}

fn install_proved_cell(view: &mut impl CursorWindow, canvas: &Canvas, point: VisualPoint) {
    let moved = super::cursor_dispatch::point_changes_cell(view, &canvas.positions, &point);
    let before = view.visibility_state().unwrap().motion_epochs();
    super::cursor_dispatch::install_stop(view, point, moved);
    let after = view.visibility_state().unwrap().motion_epochs();
    assert_eq!(after.0, before.0.wrapping_add(1));
    assert_eq!(after.1, before.1.wrapping_add(u64::from(moved)));
}

#[test]
fn isearch_endpoints_across_markdown_markup_have_presented_cursor_cells() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for width in [100, 54] {
        let mut nav = document(
            "# Search fixture\n\n- needle **needle** [needle](https://example.com)\n",
            "matches.md",
            width,
        );
        nav.app.start_search(1);
        for character in "needle".chars() {
            nav.app
                .edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        super::tests::support::settle_document_search(&mut nav.app);
        for (direction, affinity) in [(1, Affinity::After), (-1, Affinity::Before)] {
            if direction < 0 {
                nav.app.search_direction(direction);
            }
            for index in 0..3 {
                if index > 0 {
                    nav.app.move_search_match(direction as isize, true);
                }
                super::tests::support::settle_document_search(&mut nav.app);
                let point = nav
                    .app
                    .source_point()
                    .expect("selected match has source proof")
                    .clone();
                let (canvas, witness) = present(&mut nav, width);
                let hit = Hit {
                    byte: point.byte(),
                    affinity: point.affinity(),
                };
                assert_eq!(point.affinity(), affinity);
                assert!(
                    canvas.positions.accepted_cursor(&witness, hit).is_some(),
                    "match {index}, direction {direction}, width {width}: {hit:?} has no presented producer boundary"
                );
                assert!(
                    canvas.cursor().is_some(),
                    "match {index}, direction {direction}, width {width}: cursor is absent"
                );
                assert_eq!(canvas.cursor_point(), Some(hit));
            }
        }
    }
}

#[test]
fn rendered_words_skip_hidden_org_and_markdown_link_destinations() {
    for (text, path, label, exact_raw_origin) in [
        (
            "* Heading\nbefore [[https://hidden.example/word][shown]] after\n",
            "cursor.org",
            "shown",
            true,
        ),
        (
            "# Heading\nbefore [shown](https://hidden.example/word) after\n",
            "cursor.md",
            "shown",
            false,
        ),
    ] {
        let mut nav = document(text, path, 80);
        let (canvas, witness) = present(&mut nav, 80);
        let label_byte = nav.app.buffer.prepared_document().find(label).unwrap();
        let after_byte = nav.app.buffer.prepared_document().find("after").unwrap();
        let state = at(&canvas, &witness, label_byte);
        let end = step(&canvas, &witness, state, CursorCommand::ForwardWord);
        let hidden = nav.app.buffer.prepared_document().find("https://").unwrap();
        assert!(
            !(hidden..hidden + "https://hidden.example/word".len()).contains(&end.target.hit.byte)
        );
        let after = step(&canvas, &witness, end, CursorCommand::ForwardWord);
        let back = step(&canvas, &witness, after, CursorCommand::BackwardWord);
        assert_eq!(back.target.hit.byte, after_byte);
        let label_start = step(&canvas, &witness, back, CursorCommand::BackwardWord);
        assert_eq!(label_start.target.hit.byte, label_byte);
        nav.app.put_cell_point(VisualPoint {
            witness,
            target: label_start.target,
            goal_column: label_start.goal_column,
        });
        let expected_origin = nav
            .app
            .buffer
            .prepared_document()
            .resolve_position(nav.app.exact_point().unwrap())
            .unwrap();
        assert_eq!(
            nav.app.editor_origin().unwrap().offset,
            expected_origin.offset
        );
        if exact_raw_origin {
            assert_eq!(expected_origin.offset, text.find(label).unwrap());
        }
    }
}

#[test]
fn horizontal_cells_reverse_through_unicode_and_spaces() {
    let text = "* Heading\na\u{301}界\t x\n";
    let mut nav = document(text, "cursor.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let mut state = at(&canvas, &witness, text.find("a\u{301}").unwrap());
    let mut visited = vec![state.target];
    while state.target.hit.byte < text.find('x').unwrap() {
        let next = step(&canvas, &witness, state, CursorCommand::ForwardCell);
        assert_eq!(next.target.row, state.target.row);
        assert_eq!(next.target.column, state.target.column + 1);
        assert_ne!(next.target.hit.byte, text.find('\u{301}').unwrap());
        visited.push(next.target);
        state = next;
    }
    assert!(
        visited.windows(2).any(|pair| pair[0].hit == pair[1].hit),
        "wide glyph or tab has individual cells"
    );
    for expected in visited[..visited.len() - 1].iter().rev() {
        state = step(&canvas, &witness, state, CursorCommand::BackwardCell);
        assert_eq!(&state.target, expected);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            let next = step(&canvas, &witness, state, CursorCommand::ForwardCell);
            let back = step(&canvas, &witness, next, CursorCommand::BackwardCell);
            assert_eq!(back.target, state.target);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn installed_wide_and_tab_cells_are_the_cursor_cells_actually_painted() {
    let text = "* Heading\na\u{301}界\t x\n";
    let mut nav = document(text, "cursor.org", 80);
    let (mut canvas, mut witness) = present(&mut nav, 80);
    let mut state = at(&canvas, &witness, text.find("a\u{301}").unwrap());
    let mut visited = Vec::new();
    loop {
        install_proved_cell(
            &mut nav.app,
            &canvas,
            VisualPoint {
                witness: witness.clone(),
                target: state.target,
                goal_column: state.goal_column,
            },
        );
        (canvas, witness) = present(&mut nav, 80);
        assert_eq!(
            canvas.cursor(),
            Some((state.target.column, state.target.row))
        );
        assert_eq!(canvas.cursor_point(), Some(state.target.hit));
        let epochs = nav.app.cursor_visibility.motion_epochs();
        let same = VisualPoint {
            witness: witness.clone(),
            target: state.target,
            goal_column: None,
        };
        assert!(!super::cursor_dispatch::point_changes_cell(
            &nav.app,
            &canvas.positions,
            &same
        ));
        install_proved_cell(&mut nav.app, &canvas, same);
        assert_eq!(nav.app.cursor_visibility.motion_epochs().1, epochs.1);
        assert_eq!(
            canvas.positions.accepted_cursor(&witness, state.target.hit),
            canvas.cursor()
        );
        visited.push(state.target);
        if state.target.hit.byte == text.find('x').unwrap() {
            break;
        }
        state = step(&canvas, &witness, state, CursorCommand::ForwardCell);
    }
    for expected in visited[..visited.len() - 1].iter().rev() {
        state = step(&canvas, &witness, state, CursorCommand::BackwardCell);
        assert_eq!(&state.target, expected);
        install_proved_cell(
            &mut nav.app,
            &canvas,
            VisualPoint {
                witness: witness.clone(),
                target: state.target,
                goal_column: state.goal_column,
            },
        );
        (canvas, witness) = present(&mut nav, 80);
        assert_eq!(canvas.cursor(), Some((expected.column, expected.row)));
        assert_eq!(canvas.cursor_point(), Some(expected.hit));
    }
}

#[test]
fn vertical_motion_preserves_column_across_a_short_row() {
    let text = "* Heading\n#+begin_example\nabcdefghij\nx\nabcdefghij\n#+end_example\n";
    let mut nav = document(text, "cursor.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let start = at(&canvas, &witness, text.find("ghij").unwrap());
    let short = step(&canvas, &witness, start, CursorCommand::NextRow);
    assert!(short.target.column < start.target.column);
    assert_eq!(short.goal_column, Some(start.target.column));
    let long = step(&canvas, &witness, short, CursorCommand::NextRow);
    assert_eq!(long.target.column, start.target.column);
    let back = step(&canvas, &witness, long, CursorCommand::PreviousRow);
    let original = step(&canvas, &witness, back, CursorCommand::PreviousRow);
    assert_eq!(original.target, start.target);
}

#[test]
fn row_boundaries_follow_wrapped_display_rows() {
    for width in [100, 54] {
        for (heading, path) in [("* Heading", "cursor.org"), ("# Heading", "cursor.md")] {
            let text = format!("{heading}\n- {}\n", "word ".repeat(80));
            let mut nav = document(&text, path, width);
            let (canvas, witness) = present(&mut nav, width);
            let first = at(&canvas, &witness, text.find("word").unwrap());
            let second = step(&canvas, &witness, first, CursorCommand::NextRow);
            let end = step_in_window(
                &mut nav.app,
                &canvas,
                &witness,
                second,
                CursorCommand::RowEnd,
            );
            let start = step_in_window(
                &mut nav.app,
                &canvas,
                &witness,
                end,
                CursorCommand::RowStart,
            );
            assert_eq!(end.target.row, second.target.row);
            assert_eq!(start.target.row, second.target.row);
            assert!(start.target.hit.byte > first.target.hit.byte);
            assert!(end.target.hit.byte < text.trim_end().len());
        }
    }
}

#[test]
fn wrapped_source_row_boundaries_stay_on_the_displayed_continuation() {
    use super::{
        FileLink, SourceView,
        buffer_store::{BufferStore, Provisional},
    };
    for (width, indent, body) in [100, 54, 12].into_iter().flat_map(|width| {
        [
            ("    ", "word "),
            ("\t", ".absdata_"),
            ("    ", "界\t.word "),
        ]
        .into_iter()
        .map(move |(indent, body)| (width, indent, body))
    }) {
        let text = format!("{indent}{}\n", body.repeat(80));
        let path = Path::new("wrapped-edge.rs");
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            width,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        view.wait_until("wrapped edge source", SourceView::first_viewport_ready);
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (path.to_owned(), None).into(),
                    payload: (),
                },
                &crate::mode::RUST_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(width, 30);
        canvas.positions.buffer = Some(runtime.buffer);
        view.draw(&mut canvas).unwrap();
        let witness = view.position_witness(runtime.buffer, view.frame_layout());
        ScreenPresenter::default()
            .present(&mut io::sink(), &mut canvas)
            .unwrap();
        let first = at(&canvas, &witness, indent.len());
        let second = step(&canvas, &witness, first, CursorCommand::NextRow);
        let end = step_in_window(&mut view, &canvas, &witness, second, CursorCommand::RowEnd);
        let start = step_in_window(&mut view, &canvas, &witness, end, CursorCommand::RowStart);
        assert_eq!(end.target.row, second.target.row);
        assert_eq!(start.target.row, second.target.row);
        assert!(start.target.hit.byte > first.target.hit.byte);
        assert!(end.target.hit.byte < text.trim_end().len());
        assert!(
            start.target.column > witness.body.x,
            "continuation has synthetic leading padding"
        );
        assert!(text.is_char_boundary(start.target.hit.byte));
        assert_eq!(start.target.hit.affinity, Affinity::Before);
        // Padding, the continuation marker, and the first real character all
        // land at the same proved text cell, including tabs and wide glyphs.
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for column in witness.body.x..=start.target.column {
                let clicked = canvas
                    .positions
                    .pointer_cell(&witness, start.target.row, column)
                    .unwrap();
                assert_eq!(clicked, start.target);
            }
        });
        assert_eq!(allocations, 0);
        super::cursor_dispatch::install_stop(
            &mut view,
            VisualPoint {
                witness: witness.clone(),
                target: start.target,
                goal_column: None,
            },
            true,
        );
        assert_eq!(view.underlying_point(), Some(start.target.hit));
        assert_eq!(view.visual_point().unwrap().target, start.target);
    }
}

#[test]
fn row_end_selects_the_last_link_in_source_and_document() {
    use super::buffer::LineLinks;

    for width in [100, 54] {
        let text = "// https://first.example https://second.example\n";
        let (mut view, canvas, witness) = source(text, width);
        let start = at(&canvas, &witness, 0);
        let end = step(&canvas, &witness, start, CursorCommand::RowEnd);
        super::cursor_dispatch::install_stop(
            &mut view,
            VisualPoint {
                witness,
                target: end.target,
                goal_column: None,
            },
            true,
        );
        assert_eq!(view.enter_link().unwrap().target, "https://second.example");

        let text = "* Heading\nhttps://first.example https://second.example\n";
        let mut nav = document(text, "links.org", width);
        let (canvas, witness) = present(&mut nav, width);
        let start = at(&canvas, &witness, text.find("https://first").unwrap());
        let end = step(&canvas, &witness, start, CursorCommand::RowEnd);
        super::cursor_dispatch::install_stop(
            &mut nav.app,
            VisualPoint {
                witness,
                target: end.target,
                goal_column: None,
            },
            true,
        );
        assert_eq!(
            nav.app.enter_link().unwrap().target,
            "https://second.example"
        );
    }
}

#[test]
fn resize_and_reflow_keep_the_source_point_and_saved_mark() {
    let text = format!("* Heading\n{}target after\n", "word ".repeat(30));
    let mut nav = document(&text, "cursor.org", 100);
    let (canvas, witness) = present(&mut nav, 100);
    let state = at(&canvas, &witness, text.find("target").unwrap());
    nav.app.put_cell_point(VisualPoint {
        witness,
        target: state.target,
        goal_column: state.goal_column,
    });
    let mark = nav.app.current_mark().unwrap();
    let byte = nav.app.exact_point().unwrap().byte();
    nav.app.push_mark(mark.clone());
    for width in [40, 80, 54, 100] {
        nav.app.reflow(width, 30);
        let (canvas, witness) = present(&mut nav, width);
        assert_eq!(nav.app.exact_point().unwrap().byte(), byte);
        let carried = at(&canvas, &witness, byte);
        assert_eq!(carried.target.hit.byte, state.target.hit.byte);
        assert_eq!(
            nav.app.current_mark().unwrap().source_column,
            mark.source_column
        );
    }
    assert!(nav.app.pop_mark());
    assert_eq!(nav.app.exact_point().unwrap().byte(), byte);
}

#[test]
fn source_cells_use_the_same_row_and_column_commands() {
    let text = "abcdefghij\nx\nabcdefghij\n";
    let (mut view, canvas, witness) = source(text, 80);
    let start = at(&canvas, &witness, 6);
    let short = step(&canvas, &witness, start, CursorCommand::NextRow);
    let long = step(&canvas, &witness, short, CursorCommand::NextRow);
    assert_eq!(long.target.column, start.target.column);
    let row_start = step(&canvas, &witness, long, CursorCommand::RowStart);
    assert_eq!(row_start.target.hit.byte, text.rfind("abcdefghij").unwrap());
    view.put_cell_point(VisualPoint {
        witness,
        target: long.target,
        goal_column: long.goal_column,
    });
    assert_eq!(view.character_hit(), Some(long.target.hit));
    let mark = view.mark();
    view.resize(40, 30);
    assert_eq!(view.character_hit(), Some(long.target.hit));
    view.restore_external_mark(mark);
    assert_eq!(view.character_hit(), Some(long.target.hit));
}

#[test]
fn restored_before_affinity_at_source_line_end_keeps_a_proved_cell() {
    for width in [100, 54] {
        let text = "ordinary line\nnext line\n";
        let (mut view, mut canvas, witness) = source(text, width);
        let end = text.find('\n').unwrap();
        view.put_character_point(end);
        let mark = view.mark();
        view.put_character_point(0);
        view.restore_external_mark(mark);
        let hit = view.character_hit().unwrap();
        assert_eq!(
            hit,
            Hit {
                byte: end,
                affinity: Affinity::Before
            }
        );
        canvas.begin_frame(width, 30);
        canvas.positions.buffer = Some(witness.buffer);
        view.draw(&mut canvas).unwrap();
        ScreenPresenter::default()
            .present(&mut io::sink(), &mut canvas)
            .unwrap();
        let witness = view.position_witness(witness.buffer, view.frame_layout());
        let cell = canvas.positions.cell_for_hit(&witness, hit).unwrap();
        assert_eq!(cell.hit.byte, end);
    }
}

#[test]
fn truncated_source_motion_replays_horizontal_slices_before_changing_lines() {
    use super::{
        FileLink, SourceView,
        buffer_store::{BufferId, BufferStore, Provisional},
        cursor_motion::{Continuation, move_cursor_in_window},
        line_wrap::LineWrapOwner,
    };

    fn run(
        view: &mut SourceView,
        buffer: BufferId,
        width: usize,
        command: CursorCommand,
    ) -> (Hit, usize) {
        let mut continuation: Option<Continuation> = None;
        let mut initial = None;
        let mut pans = 0;
        for _ in 0..32 {
            let mut canvas = Canvas::new(width, 30);
            canvas.positions.buffer = Some(buffer);
            view.draw(&mut canvas).unwrap();
            let witness = view.position_witness(buffer, view.frame_layout());
            ScreenPresenter::default()
                .present(&mut io::sink(), &mut canvas)
                .unwrap();
            let state = *initial.get_or_insert_with(|| CursorState {
                target: canvas
                    .positions
                    .cell_for_hit(&witness, view.character_hit().unwrap())
                    .unwrap_or_else(|| panic!("starting point {:?} is not proved for {command:?} at width {width}, pan {pans}, top {}", view.character_hit(), witness.top)),
                goal_column: None,
            });
            let outcome = move_cursor_in_window(
                &canvas.positions.keyboard(),
                &witness,
                &state,
                command,
                continuation.as_ref(),
                view,
            );
            match outcome {
                Outcome::Moved { stop, goal } => {
                    let hit = stop.target.hit;
                    view.put_cell_point(VisualPoint {
                        witness: stop.witness,
                        target: stop.target,
                        goal_column: goal,
                    });
                    view.horizontal_reveal_finished();
                    assert_eq!(view.character_hit(), Some(hit));
                    return (hit, pans);
                }
                Outcome::NeedColumns(next) => {
                    pans += 1;
                    continuation = Some(next);
                }
                Outcome::NeedRows(next) => {
                    if !super::motion::reveal_cell_edge(view, next.forward(), 1) {
                        view.horizontal_reveal_finished();
                        return (view.character_hit().unwrap(), pans);
                    }
                    continuation = Some(next);
                }
                Outcome::AtBoundary => {
                    view.horizontal_reveal_finished();
                    return (view.character_hit().unwrap(), pans);
                }
                Outcome::Unavailable(_) => panic!("proved source cursor became unavailable"),
            }
        }
        panic!("horizontal cursor command failed to land after bounded slices");
    }

    for width in [100, 54] {
        let text = format!("{} tail\nshort\n{} END", "x".repeat(240), "y".repeat(180));
        let path = Path::new("horizontal-cursor.txt");
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::TEXT_MODE,
            width,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        view.line_wrap_settings().toggle();
        view.reconcile_line_wrap();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (path.to_owned(), None).into(),
                    payload: (),
                },
                &crate::mode::TEXT_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.activate(runtime).unwrap();
        let (word, pans) = run(&mut view, runtime.buffer, width, CursorCommand::ForwardWord);
        assert_eq!(word.byte, 240);
        assert!(
            pans > 1,
            "word must span multiple horizontal slices at {width}"
        );
        let (next, _) = run(&mut view, runtime.buffer, width, CursorCommand::ForwardCell);
        assert_eq!(next.byte, 241);

        // Put a cell at the right edge from an unpanned starting slice.
        view.put_character_point(0);
        run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
        view.put_character_point(width - 3);
        let (edge, pans) = run(&mut view, runtime.buffer, width, CursorCommand::ForwardCell);
        assert_eq!(edge.byte, width - 2);
        assert!(
            pans > 0,
            "forward-char must reveal a clipped neighboring cell"
        );
        let mut left_pans = 0;
        for expected in (0..edge.byte).rev() {
            let (previous, pans) = run(
                &mut view,
                runtime.buffer,
                width,
                CursorCommand::BackwardCell,
            );
            assert_eq!(previous.byte, expected);
            left_pans += pans;
        }
        assert!(
            left_pans > 0,
            "backward-char must restore the hidden prefix"
        );

        let eol = text.find('\n').unwrap();
        view.put_character_point(eol / 2);
        let (end, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
        assert_eq!(
            end.byte, eol,
            "truncated C-e lands at physical EOL, before LF"
        );
        assert_eq!(pans, 1, "C-e reveals the final slice in one jump");
        let (same, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
        assert_eq!(same, end);
        assert_eq!(pans, 0, "repeated C-e is idle at EOL");
        let (start, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
        assert_eq!(start.byte, 0, "truncated C-a restores the hidden BOL");
        assert_eq!(pans, 1, "C-a reveals the first slice in one jump");
        let (same, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
        assert_eq!(same, start);
        assert_eq!(pans, 0, "repeated C-a is idle at BOL");
        view.put_character_point(eol);
        let (next_line, _) = run(&mut view, runtime.buffer, width, CursorCommand::ForwardCell);
        assert_eq!(
            next_line.byte,
            eol + 1,
            "EOL reveals the next line's beginning"
        );
        let (previous_end, _) = run(
            &mut view,
            runtime.buffer,
            width,
            CursorCommand::BackwardCell,
        );
        assert_eq!(
            previous_end.byte, eol,
            "BOL reveals the previous long line's end"
        );

        view.put_character_point(text.len() - 10);
        let (eof, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
        assert_eq!(
            eof.byte,
            text.len(),
            "C-e lands on EOF without a final newline"
        );
        assert!(pans <= 1);
        let (same, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
        assert_eq!(same, eof);
        assert_eq!(pans, 0);
        let (start, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
        assert_eq!(start.byte, text.rfind('\n').unwrap() + 1);
        assert_eq!(pans, 1);
        view.put_character_point(text.len());
        let (eof, pans) = run(&mut view, runtime.buffer, width, CursorCommand::ForwardCell);
        assert_eq!(eof.byte, text.len());
        assert_eq!(pans, 0, "the final EOF must never cycle horizontal slices");
    }
    // The final glyph and the EOL stop must both survive the narrowest body,
    // and the redraw before a repeated command must retain that proved stop.
    for width in [4, 100, 54] {
        for tail in ["界\r\n", "界", "\t\r\n", "\t"] {
            let text = format!("{}{tail}", "x".repeat(120));
            let eol = text.trim_end_matches(['\r', '\n']).len();
            let path = Path::new("line-edge.txt");
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let link = FileLink {
                path: path.to_owned(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::TEXT_MODE,
                width,
                30,
                None,
                resource.clone(),
            )
            .unwrap();
            view.line_wrap_settings().toggle();
            view.reconcile_line_wrap();
            let mut store = BufferStore::default();
            let registered = store
                .register(
                    Provisional {
                        key: (path.to_owned(), None).into(),
                        payload: (),
                    },
                    &crate::mode::TEXT_MODE,
                )
                .unwrap();
            let runtime = registered.lease.runtime();
            store.admit_resource(runtime, resource).unwrap();
            store.activate(runtime).unwrap();
            let (end, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
            assert_eq!(end.byte, eol, "width {width}, tail {tail:?}");
            assert_eq!(
                end.affinity,
                Affinity::After,
                "width {width}, tail {tail:?}"
            );
            assert_eq!(pans, 1);
            let (same, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowEnd);
            assert_eq!(same, end);
            assert_eq!(pans, 0, "the next redraw retains the proved EOL");
            let (start, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
            assert_eq!(start.byte, 0);
            assert_eq!(pans, 1);
            let (same, pans) = run(&mut view, runtime.buffer, width, CursorCommand::RowStart);
            assert_eq!(same, start);
            assert_eq!(pans, 0);
        }
    }
}

#[test]
fn copied_multiline_link_labels_keep_each_displayed_source_byte() {
    let text = "* Heading\nbefore [[https://hidden.example][first copied\nsecond copied]] after\n";
    let mut nav = document(text, "cursor.org", 54);
    let (canvas, witness) = present(&mut nav, 54);
    let first = at(&canvas, &witness, text.find("first copied").unwrap());
    let second = at(&canvas, &witness, text.find("second copied").unwrap());
    assert!(second.target.row > first.target.row || second.target.column > first.target.column);
    let mut state = first;
    while state.target != second.target {
        let previous = state.target;
        state = step(&canvas, &witness, state, CursorCommand::ForwardCell);
        assert_ne!(
            (state.target.column, state.target.row),
            (previous.column, previous.row)
        );
        let hidden = text.find("https://").unwrap();
        assert!(
            !(hidden..hidden + "https://hidden.example".len()).contains(&state.target.hit.byte)
        );
    }
    nav.app.put_cell_point(VisualPoint {
        witness,
        target: second.target,
        goal_column: second.goal_column,
    });
    assert_eq!(
        nav.app.exact_point().unwrap().byte(),
        text.find("second copied").unwrap()
    );
}

#[test]
fn paragraph_join_space_is_a_reversible_cell_and_reflows_with_its_source() {
    let prefix = "prefix ".repeat(8);
    for text in [
        format!("* Heading\n{prefix}alpha\nbeta tail\n"),
        format!("* Heading\n[[https://hidden.example][{prefix}alpha\nbeta]] tail\n"),
    ] {
        let mut nav = document(&text, "joined-cursor.org", 100);
        let join_byte = text.find("alpha\nbeta").unwrap() + "alpha".len();
        let (canvas, witness) = present(&mut nav, 100);
        let last = at(&canvas, &witness, join_byte - 1);
        let next = at(&canvas, &witness, join_byte + 1);
        assert_eq!(last.target.row, next.target.row);
        assert_eq!(next.target.column, last.target.column + 2);
        let join = step(&canvas, &witness, last, CursorCommand::ForwardCell);
        assert_eq!(join.target.row, last.target.row);
        assert_eq!(join.target.column, last.target.column + 1);
        assert_eq!(join.target.hit.byte, join_byte);
        assert_eq!(
            step(&canvas, &witness, join, CursorCommand::ForwardCell).target,
            next.target
        );
        assert_eq!(
            step(&canvas, &witness, next, CursorCommand::BackwardCell).target,
            join.target
        );
        assert_eq!(
            step(&canvas, &witness, join, CursorCommand::BackwardCell).target,
            last.target
        );
        nav.app.put_cell_point(VisualPoint {
            witness,
            target: join.target,
            goal_column: None,
        });
        let mark = nav.app.current_mark().unwrap();
        nav.app.push_mark(mark);
        for (width, expect_row_change) in [(54, true), (40, true), (100, false)] {
            nav.app.reflow(width, 30);
            let (canvas, witness) = present(&mut nav, width);
            assert_eq!(nav.app.underlying_point(), Some(join.target.hit));
            let carried = at(&canvas, &witness, join_byte);
            let last = at(&canvas, &witness, join_byte - 1);
            let next = at(&canvas, &witness, join_byte + 1);
            assert_eq!(
                canvas.positions.accepted_cursor(&witness, join.target.hit),
                Some((carried.target.column, carried.target.row))
            );
            if expect_row_change {
                assert_ne!(carried.target.row, join.target.row);
            }
            assert_eq!(
                step(&canvas, &witness, last, CursorCommand::ForwardCell).target,
                carried.target
            );
            assert_eq!(
                step(&canvas, &witness, next, CursorCommand::BackwardCell).target,
                carried.target
            );
            assert_eq!(
                step(&canvas, &witness, carried, CursorCommand::ForwardCell).target,
                next.target
            );
            assert_eq!(
                step(&canvas, &witness, carried, CursorCommand::BackwardCell).target,
                last.target
            );
        }
        assert!(nav.app.pop_mark());
        assert_eq!(nav.app.underlying_point(), Some(join.target.hit));
    }
}

#[test]
fn whitespace_and_empty_rows_have_proved_keyboard_stops() {
    let text = "* Heading\nalpha  beta\n\ngamma\n";
    let mut nav = document(text, "cursor.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let space = at(&canvas, &witness, text.find("  ").unwrap());
    let second_space = step(&canvas, &witness, space, CursorCommand::ForwardCell);
    assert_eq!(second_space.target.hit.byte, space.target.hit.byte + 1);
    let end = step(&canvas, &witness, second_space, CursorCommand::RowEnd);
    assert_eq!(end.target.hit.byte, text.find("\n\n").unwrap());
    let blank = step(&canvas, &witness, end, CursorCommand::NextRow);
    assert_eq!(blank.target.hit.byte, text.find("\n\n").unwrap() + 1);
    let gamma = step(&canvas, &witness, blank, CursorCommand::NextRow);
    assert_eq!(
        gamma.target.hit.byte,
        text.find("gamma").unwrap() + "gamma".len()
    );
}

#[test]
fn new_window_point_starts_on_the_title_row_so_the_cursor_shows_and_moves() {
    for text in [
        "#+title: T\n\nIntro text.\n\n* H\nBody.\n",
        "#+title: T\n* H\nBody.\n",
    ] {
        let mut nav = document(text, "cursor.org", 80);
        // The title row is ordinary text rendered from the title line.
        let (canvas, witness) = present(&mut nav, 80);
        assert!(nav.app.view.plain_row(0).starts_with("Title: T"));
        assert_eq!(nav.app.cursor, 0);
        let (column, row) = canvas.cursor().expect("cursor shows on the title row");
        let hit = canvas.cursor_point().expect("cursor has a source point");
        // A byte of the buffer's generated copy of the title line.
        let document = nav.app.buffer.prepared_document();
        assert!(hit.byte > text.len(), "{hit:?}");
        assert!(
            document.body_byte(hit.byte) <= text.find(':').unwrap(),
            "{hit:?}"
        );
        let state = CursorState {
            target: canvas.positions.cell_for_hit(&witness, hit).unwrap(),
            goal_column: None,
        };
        assert_eq!((state.target.column, state.target.row), (column, row));
        let down = step(&canvas, &witness, state, CursorCommand::NextRow);
        assert!(down.target.row > row, "first Down moves off the title row");
    }
}

#[test]
fn motion_reaches_every_letter_of_the_title_row() {
    let text = "#+title: Two words\n\nIntro text.\n\n* H\nBody.\n";
    let mut nav = document(text, "cursor.org", 80);
    nav.app.set_point_row(0);
    let (canvas, witness) = present(&mut nav, 80);
    assert_eq!(nav.app.view.plain_row(0), "Title: Two words");
    let start = canvas.cursor_point().expect("title row has a cursor cell");
    let mut state = CursorState {
        target: canvas.positions.cell_for_hit(&witness, start).unwrap(),
        goal_column: None,
    };
    let mut columns = vec![state.target.column];
    for _ in 0.."Title: Two words".len() - 1 {
        state = step(&canvas, &witness, state, CursorCommand::ForwardCell);
        columns.push(state.target.column);
    }
    let expected: Vec<_> = (columns[0]..columns[0] + "Title: Two words".len()).collect();
    assert_eq!(columns, expected, "every glyph is a stop");
    let words = text.find("words").unwrap();
    assert_eq!(
        nav.app
            .buffer
            .prepared_document()
            .body_byte(state.target.hit.byte),
        words + "words".len() - 1
    );
}

/// Motion has no start rule for an unset point, so every view starts with
/// one: a window opening on decoration (a table border, a block frame) or a
/// generated title row shows its cursor, and Down moves it.
#[test]
fn a_new_window_has_a_point_to_move_from() {
    for text in [
        "| a | b |\n|---+---|\n| 1 | 2 |\n\nAfter.\n",
        "#+begin_src sh\necho hi\n#+end_src\nAfter.\n",
        "#+title: T\n| a | b |\n|---+---|\n| 1 | 2 |\nAfter.\n",
        "#+title: T\n\nIntro.\n* H\nBody.\n",
    ] {
        let mut nav = document(text, "start.org", 80);
        let (canvas, witness) = present(&mut nav, 80);
        let start = canvas
            .cursor_point()
            .unwrap_or_else(|| panic!("no cursor for {text:?}"));
        let state = CursorState {
            target: canvas.positions.cell_for_hit(&witness, start).unwrap(),
            goal_column: None,
        };
        let down = step(&canvas, &witness, state, CursorCommand::NextRow);
        assert!(down.target.row > state.target.row, "Down moves in {text:?}");
    }
}

#[test]
fn files_without_a_title_keep_point_on_the_first_row() {
    let mut nav = document("* H\nBody.\n", "cursor.org", 80);
    let (canvas, _) = present(&mut nav, 80);
    assert_eq!(nav.app.cursor, 0);
    assert_eq!(canvas.cursor_point().map(|hit| hit.byte), Some(0));
}

#[test]
fn document_hide_reveal_restores_content_without_adding_marks() {
    let text = format!(
        "* Intro\nintro body\n\n* Heading\ninside content\n* Other\nother content\n{}",
        "tail row\n\n".repeat(40)
    );
    let text = text.as_str();
    let mut nav = document(text, "visibility.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let original = at(&canvas, &witness, text.find("content").unwrap());
    super::cursor_dispatch::install_stop(
        &mut nav.app,
        VisualPoint {
            witness,
            target: original.target,
            goal_column: None,
        },
        true,
    );
    present(&mut nav, 80);
    let marks = nav.app.own_marks().len();
    nav.app.set_fold(Some(true));
    let (hidden, witness) = present(&mut nav, 80);
    assert_ne!(nav.app.underlying_point(), Some(original.target.hit));
    assert!(
        hidden
            .positions
            .cell_for_hit(&witness, original.target.hit)
            .is_none()
    );
    let proxy = nav.app.underlying_point();
    let epochs = nav.app.cursor_visibility.motion_epochs();
    let top = nav.app.top;
    super::motion::PointMotion::apply_scroll_burst(
        &mut nav.app,
        super::ScrollBurst::Wheel(1, 2),
        1,
    );
    assert!(nav.app.top > top, "wheel actually scrolls the viewport");
    present(&mut nav, 80);
    assert_eq!(nav.app.underlying_point(), proxy);
    assert_eq!(nav.app.cursor_visibility.motion_epochs(), epochs);
    nav.app.set_fold(Some(false));
    let (revealed, witness) = present(&mut nav, 80);
    assert_eq!(nav.app.underlying_point(), Some(original.target.hit));
    assert!(
        revealed
            .positions
            .cell_for_hit(&witness, original.target.hit)
            .is_some()
    );
    assert_eq!(nav.app.own_marks().len(), marks);
}

#[test]
fn deliberate_cell_motion_cancels_document_hidden_point_restoration() {
    let text = "* Heading\ninside content\n* Other\nother content\n";
    let mut nav = document(text, "visibility.org", 80);
    let (canvas, witness) = present(&mut nav, 80);
    let original = at(&canvas, &witness, text.find("content").unwrap());
    super::cursor_dispatch::install_stop(
        &mut nav.app,
        VisualPoint {
            witness,
            target: original.target,
            goal_column: None,
        },
        true,
    );
    present(&mut nav, 80);
    let marks = nav.app.own_marks().len();
    nav.app.set_fold(Some(true));
    let (canvas, witness) = present(&mut nav, 80);
    let row = witness.body.y + nav.app.cursor.saturating_sub(witness.top);
    let proxy = CursorState {
        target: canvas
            .cursor()
            .and_then(|(column, row)| canvas.positions.nearest_cell(&witness, row, column))
            .or_else(|| canvas.positions.row_edge(&witness, row, true))
            .expect("folded heading supplies a visible cursor proxy"),
        goal_column: None,
    };
    let moved = step(&canvas, &witness, proxy, CursorCommand::BackwardCell);
    super::cursor_dispatch::install_stop(
        &mut nav.app,
        VisualPoint {
            witness,
            target: moved.target,
            goal_column: None,
        },
        true,
    );
    nav.app.folded = Default::default();
    nav.app.reflow(80, 30);
    present(&mut nav, 80);
    assert_eq!(nav.app.underlying_point(), Some(moved.target.hit));
    assert_ne!(nav.app.underlying_point(), Some(original.target.hit));
    assert_eq!(nav.app.own_marks().len(), marks);
}

#[test]
fn source_hide_reveal_and_motion_keep_window_local_restoration() {
    use super::{
        FileLink, SourceView,
        buffer_store::{BufferStore, Provisional},
    };
    let text = format!(
        "// Intro\n// More\n\n\tfn example() {{\n    let content = \"界\";\n}}\nfn other() {{}}\n{}",
        "// tail row\n".repeat(40)
    );
    let text = text.as_str();
    let path = Path::new("visibility.rs");
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let link = FileLink {
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = SourceView::from_resource(
        &link,
        &crate::mode::RUST_MODE,
        80,
        30,
        None,
        resource.clone(),
    )
    .unwrap();
    view.wait_for_outline();
    let mut store = BufferStore::default();
    let registered = store
        .register(
            Provisional {
                key: (path.to_owned(), None).into(),
                payload: (),
            },
            &crate::mode::RUST_MODE,
        )
        .unwrap();
    let runtime = registered.lease.runtime();
    store.admit_resource(runtime, resource).unwrap();
    store.activate(runtime).unwrap();
    let draw = |view: &mut SourceView| {
        let mut canvas = Canvas::new(80, 30);
        canvas.positions.buffer = Some(runtime.buffer);
        let layout = view.frame_layout();
        view.reconcile_cursor(layout, Some(runtime.buffer));
        canvas.request_cursor(view.projected_cursor(layout, Some(runtime.buffer)));
        view.draw(&mut canvas).unwrap();
        let witness = view.position_witness(runtime.buffer, layout);
        ScreenPresenter::default()
            .present(&mut io::sink(), &mut canvas)
            .unwrap();
        (canvas, witness)
    };
    let (canvas, witness) = draw(&mut view);
    let wide = at(&canvas, &witness, text.find('界').unwrap());
    install_proved_cell(
        &mut view,
        &canvas,
        VisualPoint {
            witness: witness.clone(),
            target: wide.target,
            goal_column: None,
        },
    );
    let (canvas, witness) = draw(&mut view);
    let same = VisualPoint {
        witness: witness.clone(),
        target: wide.target,
        goal_column: None,
    };
    assert!(!super::cursor_dispatch::point_changes_cell(
        &view,
        &canvas.positions,
        &same
    ));
    install_proved_cell(&mut view, &canvas, same);
    let moved = step(&canvas, &witness, wide, CursorCommand::ForwardCell);
    assert_eq!(moved.target.hit, wide.target.hit);
    assert_ne!(moved.target.column, wide.target.column);
    let epochs = view.visibility_state().unwrap().motion_epochs();
    install_proved_cell(
        &mut view,
        &canvas,
        VisualPoint {
            witness,
            target: moved.target,
            goal_column: None,
        },
    );
    assert_eq!(
        view.visibility_state().unwrap().motion_epochs().1,
        epochs.1 + 1
    );
    let (canvas, witness) = draw(&mut view);
    let original = at(&canvas, &witness, text.find("content").unwrap());
    super::cursor_dispatch::install_stop(
        &mut view,
        VisualPoint {
            witness,
            target: original.target,
            goal_column: None,
        },
        true,
    );
    draw(&mut view);
    let marks = view.own_marks().len();
    let fold = |view: &mut SourceView, close: bool| {
        view.set_fold_for_test(1, close);
    };
    fold(&mut view, true);
    draw(&mut view);
    assert_ne!(view.underlying_point(), Some(original.target.hit));
    let proxy = view.underlying_point();
    let epochs = view.visibility_state().unwrap().motion_epochs();
    let top = super::motion::PointMotion::window_rows(&view).top;
    super::motion::PointMotion::apply_scroll_burst(&mut view, super::ScrollBurst::Wheel(1, 2), 1);
    assert!(
        super::motion::PointMotion::window_rows(&view).top > top,
        "wheel actually scrolls the viewport"
    );
    draw(&mut view);
    assert_eq!(view.underlying_point(), proxy);
    assert_eq!(view.visibility_state().unwrap().motion_epochs(), epochs);
    fold(&mut view, false);
    draw(&mut view);
    assert_eq!(view.underlying_point(), Some(original.target.hit));
    assert_eq!(view.own_marks().len(), marks);
    fold(&mut view, true);
    let (canvas, witness) = draw(&mut view);
    let proxy = at(&canvas, &witness, view.underlying_point().unwrap().byte);
    let moved = step(&canvas, &witness, proxy, CursorCommand::ForwardCell);
    assert_eq!(
        moved.target.hit, proxy.target.hit,
        "tab interior movement retains the source byte"
    );
    assert_ne!(moved.target.column, proxy.target.column);
    assert!(super::cursor_dispatch::point_changes_cell(
        &view,
        &canvas.positions,
        &VisualPoint {
            witness: witness.clone(),
            target: moved.target,
            goal_column: None,
        }
    ));
    super::cursor_dispatch::install_stop(
        &mut view,
        VisualPoint {
            witness,
            target: moved.target,
            goal_column: None,
        },
        true,
    );
    fold(&mut view, false);
    draw(&mut view);
    assert_eq!(view.underlying_point(), Some(moved.target.hit));
    assert_eq!(view.own_marks().len(), marks);
}

#[test]
fn enter_prefers_the_link_under_the_visible_point_and_falls_back_on_the_row() {
    use super::buffer::LineLinks;
    let text = format!(
        "* Heading\n{}界 [[https://first.example][firstlabel]] and [[https://second.example][secondlabel]] tail\n",
        "prefix ".repeat(7)
    );
    let joined = "* Heading\n👩‍💻 [[https://first.example][firstlabel]] and [[https://second.example][secondlabel]] tail\n";
    for text in [&*text, joined] {
        for width in [100, 54] {
            let mut nav = document(text, "point-links.org", width);
            let (canvas, witness) = present(&mut nav, width);
            let first = at(&canvas, &witness, text.find("firstlabel").unwrap());
            let second = at(&canvas, &witness, text.find("secondlabel").unwrap());
            assert_eq!(
                first.target.row, second.target.row,
                "fixture places both links on one wrapped visual row"
            );
            assert!(second.target.column > first.target.column);
            super::cursor_dispatch::install_stop(
                &mut nav.app,
                VisualPoint {
                    witness: witness.clone(),
                    target: second.target,
                    goal_column: None,
                },
                true,
            );
            assert_eq!(
                nav.app.first_link_on_line().unwrap().target,
                "https://first.example"
            );
            assert_eq!(
                nav.app.enter_link().unwrap().target,
                "https://second.example"
            );
            let neutral = at(&canvas, &witness, text.find(" and ").unwrap() + 1);
            assert_eq!(neutral.target.row, second.target.row);
            super::cursor_dispatch::install_stop(
                &mut nav.app,
                VisualPoint {
                    witness,
                    target: neutral.target,
                    goal_column: None,
                },
                true,
            );
            assert_eq!(
                nav.app.enter_link().unwrap().target,
                "https://first.example"
            );
        }
    }
}

#[test]
fn visible_standard_and_custom_todo_keywords_have_individual_cursor_cells() {
    for (text, keyword) in [
        ("* TODO Heading\nbody\n", "TODO"),
        (
            "#+TODO: NEXT(n) WAIT(w) | FINISHED(f)\n* NEXT Heading\nbody\n",
            "NEXT",
        ),
    ] {
        for width in [100, 54] {
            let mut nav = document(text, "keyword-cells.org", width);
            let (mut canvas, mut witness) = present(&mut nav, width);
            let keyword_byte = text.rfind(keyword).unwrap();
            let mut state = at(&canvas, &witness, keyword_byte);
            for (offset, _) in keyword.char_indices() {
                assert_eq!(state.target.hit.byte, keyword_byte + offset);
                super::cursor_dispatch::install_stop(
                    &mut nav.app,
                    VisualPoint {
                        witness: witness.clone(),
                        target: state.target,
                        goal_column: None,
                    },
                    true,
                );
                (canvas, witness) = present(&mut nav, width);
                assert_eq!(
                    canvas.cursor(),
                    Some((state.target.column, state.target.row))
                );
                assert_eq!(canvas.cursor_point(), Some(state.target.hit));
                if offset + 1 < keyword.len() {
                    let next = step(&canvas, &witness, state, CursorCommand::ForwardCell);
                    assert_eq!(next.target.column, state.target.column + 1);
                    state = next;
                }
            }
            let before = step(&canvas, &witness, state, CursorCommand::BackwardCell);
            assert_eq!(before.target.hit.byte, keyword_byte + keyword.len() - 2);
        }
    }
}

#[test]
fn after_text_pointer_uses_the_same_end_cell_as_end_of_line() {
    let text = "* Heading\nshort 界 text\n";
    for width in [100, 54] {
        let mut nav = document(text, "pointer-end.org", width);
        let (canvas, witness) = present(&mut nav, width);
        let start = at(&canvas, &witness, text.find("short").unwrap());
        let end = step(&canvas, &witness, start, CursorCommand::RowEnd);
        let clicked = canvas
            .positions
            .pointer_cell(
                &witness,
                end.target.row,
                witness.body.x + witness.body.width - 1,
            )
            .unwrap();
        assert_eq!(clicked, end.target);
        assert!(
            canvas
                .positions
                .pointer_cell(
                    &witness,
                    end.target.row,
                    witness.body.x + witness.body.width
                )
                .is_none()
        );
        assert!(
            canvas
                .positions
                .pointer_cell(
                    &witness,
                    witness.body.y + witness.body.height,
                    end.target.column
                )
                .is_none()
        );
        super::cursor_dispatch::install_stop(
            &mut nav.app,
            VisualPoint {
                witness,
                target: clicked,
                goal_column: None,
            },
            true,
        );
        let (painted, _) = present(&mut nav, width);
        assert_eq!(painted.cursor(), Some((end.target.column, end.target.row)));
        assert_eq!(nav.app.underlying_point(), Some(end.target.hit));
    }
}

#[test]
fn visible_heading_stars_supply_painted_cursor_cells() {
    let text = "* Parent\nbody\n** Child\nchild body\n";
    for width in [100, 54] {
        let mut nav = document(text, "heading-star.org", width);
        let (mut canvas, mut witness) = present(&mut nav, width);
        for byte in [0, text.find("** Child").unwrap()] {
            let star = at(&canvas, &witness, byte);
            super::cursor_dispatch::install_stop(
                &mut nav.app,
                VisualPoint {
                    witness: witness.clone(),
                    target: star.target,
                    goal_column: None,
                },
                true,
            );
            (canvas, witness) = present(&mut nav, width);
            assert_eq!(canvas.cursor(), Some((star.target.column, star.target.row)));
            assert_eq!(canvas.cursor_point(), Some(star.target.hit));
            let next = step(&canvas, &witness, star, CursorCommand::ForwardCell);
            assert_ne!(
                (next.target.column, next.target.row),
                (star.target.column, star.target.row)
            );
            assert_eq!(
                step(&canvas, &witness, next, CursorCommand::BackwardCell).target,
                star.target
            );
        }
    }
}

#[test]
fn styled_heading_and_checkbox_content_survives_presentation_and_reflow() {
    for cookie in ["[#A]", "[#λ]"] {
        let text = format!(
            "* TODO {cookie} Heading\n* COMMENT Comment heading\n- [X] checked *content*\n"
        );
        for width in [100, 54] {
            let mut nav = document(&text, "classified-content.org", width);
            nav.app.set_show_drawers(true);
            nav.app.reflow(width, 30);
            let (mut canvas, mut witness) = present(&mut nav, width);
            for word in [cookie, "COMMENT", "TODO", "[X]"] {
                let byte = text.find(word).unwrap();
                let mut previous = None;
                for (offset, _) in word.char_indices() {
                    let state = at(&canvas, &witness, byte + offset);
                    if let Some(before) = previous {
                        assert_eq!(
                            step(&canvas, &witness, before, CursorCommand::ForwardCell).target,
                            state.target
                        );
                        assert_eq!(
                            step(&canvas, &witness, state, CursorCommand::BackwardCell).target,
                            before.target
                        );
                        assert_eq!(state.target.column, before.target.column + 1);
                    }
                    super::cursor_dispatch::install_stop(
                        &mut nav.app,
                        VisualPoint {
                            witness: witness.clone(),
                            target: state.target,
                            goal_column: None,
                        },
                        true,
                    );
                    (canvas, witness) = present(&mut nav, width);
                    assert_eq!(
                        canvas.cursor(),
                        Some((state.target.column, state.target.row))
                    );
                    assert_eq!(canvas.cursor_point(), Some(state.target.hit));
                    previous = Some(state);
                }
                let state = previous.unwrap();
                let start = step(&canvas, &witness, state, CursorCommand::RowStart);
                assert_eq!(start.target.row, state.target.row);
                assert!(start.target.column < state.target.column);
                let end = step(&canvas, &witness, start, CursorCommand::RowEnd);
                assert_eq!(end.target.row, state.target.row);
                assert!(end.target.column > state.target.column);
            }
            let priority = at(&canvas, &witness, text.find(cookie).unwrap() + 2);
            // The heading layout inserts a separator before the cookie, which
            // is chrome rather than a second source spelling of that cookie.
            let first = at(&canvas, &witness, text.find(cookie).unwrap());
            assert!(
                canvas
                    .positions
                    .cell_at(&witness, first.target.row, first.target.column - 1)
                    .is_none()
            );
            let star = at(&canvas, &witness, 0);
            assert_eq!(
                step(&canvas, &witness, star, CursorCommand::RowEnd)
                    .target
                    .row,
                star.target.row
            );
            super::cursor_dispatch::install_stop(
                &mut nav.app,
                VisualPoint {
                    witness,
                    target: priority.target,
                    goal_column: None,
                },
                true,
            );
            let mark = nav.app.current_mark().unwrap();
            nav.app.push_mark(mark);
            let other_width = if width == 100 { 54 } else { 100 };
            nav.app.reflow(other_width, 30);
            let (painted, witness) = present(&mut nav, other_width);
            let carried = at(&painted, &witness, priority.target.hit.byte);
            assert_eq!(nav.app.underlying_point(), Some(priority.target.hit));
            assert_eq!(
                painted.cursor(),
                Some((carried.target.column, carried.target.row))
            );
            assert!(nav.app.pop_mark());
            assert_eq!(nav.app.underlying_point(), Some(priority.target.hit));
        }
    }
}

#[test]
fn focused_document_and_source_trees_move_down_and_back_up_at_both_widths() {
    use super::{
        FileLink, SourceView,
        keymap::Command,
        window::{self, CompanionView},
    };
    fn roundtrip(view: &mut impl CompanionView) {
        assert!(window::companion_command(view, Command::ToggleTree));
        window::focus_companion(view, true, false);
        assert!(view.tree_focused());
        let before = view.companion().unwrap().cursor;
        assert!(window::companion_command(view, Command::LineDown));
        assert_eq!(view.companion().unwrap().cursor, before + 1);
        assert!(window::companion_command(view, Command::LineUp));
        assert_eq!(view.companion().unwrap().cursor, before);
    }
    for width in [100, 54] {
        let mut nav = document(
            "* First\nbody\n* Second\nbody\n* Third\nbody\n",
            "tree-motion.org",
            width,
        );
        let point = nav.app.underlying_point();
        let marks = nav.app.own_marks().len();
        roundtrip(&mut nav.app);
        assert_eq!(nav.app.underlying_point(), point);
        assert_eq!(nav.app.own_marks().len(), marks);
        let path = Path::new("tree-motion.rs");
        let resource = crate::resource::ResourceData::new(
            b"fn first() {}\nfn second() {}\nfn third() {}\n".to_vec(),
            None,
        );
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, width, 30, None, resource)
                .unwrap();
        view.wait_for_outline();
        let point = view.underlying_point();
        let marks = view.own_marks().len();
        roundtrip(&mut view);
        assert_eq!(view.underlying_point(), point);
        assert_eq!(view.own_marks().len(), marks);
    }
}

#[test]
fn viewport_vertical_motion_visits_empty_example_block_content() {
    let source = "* Heading\n#+begin_example\nalpha\n\nbeta\n#+end_example\n";
    for width in [100, 54] {
        let mut nav = document(source, "blank-block.org", width);
        let (canvas, witness) = present(&mut nav, width);
        let first = at(&canvas, &witness, source.find("alpha").unwrap());
        let blank = step(&canvas, &witness, first, CursorCommand::NextRow);
        assert_eq!(blank.target.hit.byte, source.find("\n\n").unwrap() + 1);
        assert_eq!(blank.target.row, first.target.row + 1);
        let next = step(&canvas, &witness, blank, CursorCommand::NextRow);
        assert_eq!(next.target.hit.byte, source.find("beta").unwrap());
    }
}

#[test]
fn block_labels_keep_clicked_point_visible_and_move_without_hidden_steps() {
    for width in [100, 54] {
        for (begin, label) in [("#+begin_example", "example"), ("#+begin_src rust", "rust")] {
            for folded in [false, true] {
                let kind = begin
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .trim_start_matches("#+begin_");
                let text = format!("* Heading\n{begin}\nblock body\n#+end_{kind}\nafter block\n");
                let mut nav = document(&text, "block-labels.org", width);
                if folded {
                    nav.app
                        .folded
                        .set(text.find(begin).unwrap(), Some(crate::folds::Fold::Block));
                    nav.app.reflow(width, 30);
                }
                let (canvas, witness) = present(&mut nav, width);
                let byte = text.find(label).unwrap();
                let state = at(&canvas, &witness, byte);
                let clicked = canvas
                    .positions
                    .pointer_cell(&witness, state.target.row, state.target.column)
                    .unwrap();
                assert_eq!(clicked.hit.byte, byte);
                super::cursor_dispatch::install_stop(
                    &mut nav.app,
                    VisualPoint {
                        witness,
                        target: clicked,
                        goal_column: None,
                    },
                    true,
                );
                let (canvas, witness) = present(&mut nav, width);
                assert_eq!(canvas.cursor(), Some((clicked.column, clicked.row)));
                let right = step(&canvas, &witness, state, CursorCommand::ForwardCell);
                assert_eq!(right.target.hit.byte, byte + 1);
                assert_eq!(right.target.column, clicked.column + 1);
                let left = step(&canvas, &witness, right, CursorCommand::BackwardCell);
                assert_eq!(left.target, clicked);
            }
        }
    }
}

#[test]
fn unproved_body_clicks_preserve_point_viewport_marks_and_hidden_restoration() {
    use super::window::MouseTarget;
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    for width in [100, 54] {
        let text = "* Heading\ninside content\n* Other\nother content\n";
        let mut nav = document(text, "unproved-click.org", width);
        let (canvas, witness) = present(&mut nav, width);
        let original = at(&canvas, &witness, text.find("content").unwrap());
        super::cursor_dispatch::install_stop(
            &mut nav.app,
            VisualPoint {
                witness,
                target: original.target,
                goal_column: None,
            },
            true,
        );
        present(&mut nav, width);
        nav.app.set_fold(Some(true));
        let (mut canvas, witness) = present(&mut nav, width);
        let point = nav.app.underlying_point();
        let top = nav.app.top;
        let marks = nav.app.own_marks().len();
        canvas.positions.failed();
        assert!(
            canvas
                .positions
                .pointer_cell(&witness, witness.body.y, witness.body.x)
                .is_none()
        );
        let layout = nav.app.frame_layout();
        nav.app.mouse_in_with_position(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: witness.body.x as u16,
                row: (witness.body.y + 1) as u16,
                modifiers: KeyModifiers::NONE,
            },
            layout,
            MouseTarget::Window(layout.window),
            None,
        );
        assert_eq!(nav.app.underlying_point(), point);
        assert_eq!(nav.app.top, top);
        assert_eq!(nav.app.own_marks().len(), marks);
        for stale in [false, true] {
            let mut rejected = VisualPoint {
                witness: witness.clone(),
                target: super::cell_map::CellTarget {
                    hit: Hit {
                        byte: usize::MAX,
                        affinity: Affinity::Before,
                    },
                    row: witness.body.y + 1,
                    column: witness.body.x,
                },
                goal_column: None,
            };
            if stale {
                rejected.witness.layout = rejected.witness.layout.wrapping_add(1);
                rejected.target.hit = point.unwrap();
            }
            nav.app.mouse_in_with_position(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: witness.body.x as u16,
                    row: (witness.body.y + 1) as u16,
                    modifiers: KeyModifiers::NONE,
                },
                layout,
                MouseTarget::Window(layout.window),
                Some(rejected.clone()),
            );
            super::cursor_dispatch::install_stop(&mut nav.app, rejected, true);
            assert_eq!(nav.app.underlying_point(), point);
            assert_eq!(nav.app.top, top);
            assert_eq!(nav.app.own_marks().len(), marks);
        }
        nav.app.set_fold(Some(false));
        present(&mut nav, width);
        assert_eq!(nav.app.underlying_point(), Some(original.target.hit));
        assert_eq!(nav.app.own_marks().len(), marks);

        let path = Path::new("unproved-click.txt");
        let link = super::FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource =
            crate::resource::ResourceData::new(b"first row\nsecond row\n".to_vec(), None);
        let mut view = super::SourceView::from_resource(
            &link,
            &crate::mode::TEXT_MODE,
            width,
            30,
            None,
            resource,
        )
        .unwrap();
        let layout = view.frame_layout();
        let point = view.underlying_point();
        let mark = view.mark();
        let marks = view.own_marks().len();
        view.handle_in_with_position(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (layout.rects.body.x + 1) as u16,
                row: (layout.rects.body.y + 1) as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Window(layout.window))),
            None,
        );
        assert_eq!(view.underlying_point(), point);
        assert_eq!(view.mark().screen_offset, mark.screen_offset);
        assert_eq!(view.own_marks().len(), marks);
        for byte in [usize::MAX, 0] {
            let rejected = VisualPoint {
                witness: view.position_witness(witness.buffer, layout),
                target: super::cell_map::CellTarget {
                    hit: Hit {
                        byte,
                        affinity: Affinity::Before,
                    },
                    row: layout.rects.body.y + 1,
                    column: layout.rects.body.x + 1,
                },
                goal_column: None,
            };
            view.handle_in_with_position(
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: (layout.rects.body.x + 1) as u16,
                    row: (layout.rects.body.y + 1) as u16,
                    modifiers: KeyModifiers::NONE,
                }),
                Some((layout, MouseTarget::Window(layout.window))),
                Some(rejected.clone()),
            );
            super::cursor_dispatch::install_stop(&mut view, rejected, true);
            assert_eq!(view.underlying_point(), point);
            assert_eq!(view.mark().screen_offset, mark.screen_offset);
            assert_eq!(view.own_marks().len(), marks);
        }
    }
}

#[test]
fn warm_presented_click_admission_allocates_nothing_for_documents_and_sources() {
    use super::{
        FileLink, SourceView,
        buffer_store::{BufferStore, Provisional},
        window::MouseTarget,
    };
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mouse = |point: &VisualPoint| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: point.target.column as u16,
        row: point.target.row as u16,
        modifiers: KeyModifiers::NONE,
    };
    for width in [100, 54] {
        // Two individual cells of one glyph exercise successful admission and
        // installation without manufacturing navigation marks in the warm loop.
        let text = "* Heading\ninside 界 content\n* Other\nother body\n";
        let mut nav = document(text, "click-alloc.org", width);
        let (canvas, witness) = present(&mut nav, width);
        let first = at(&canvas, &witness, text.find('界').unwrap());
        let second = step(&canvas, &witness, first, CursorCommand::ForwardCell);
        assert_eq!(first.target.hit, second.target.hit);
        assert_eq!(second.target.column, first.target.column + 1);
        let accepted = [first, second].map(|state| VisualPoint {
            witness: witness.clone(),
            target: state.target,
            goal_column: None,
        });
        let pointer = |point: &VisualPoint| VisualPoint {
            target: canvas
                .positions
                .pointer_cell(&witness, point.target.row, point.target.column)
                .unwrap(),
            ..point.clone()
        };
        let mut stale = accepted[0].clone();
        stale.witness.layout = stale.witness.layout.wrapping_add(1);
        let layout = nav.app.frame_layout();
        let click = |app: &mut App, point: Option<VisualPoint>, event: MouseEvent| {
            let moved = point.as_ref().is_some_and(|point| {
                super::cursor_dispatch::point_changes_cell(app, &canvas.positions, point)
            });
            app.mouse_in_with_position(
                event,
                layout,
                MouseTarget::Window(layout.window),
                point.clone(),
            );
            if let Some(point) = point {
                super::cursor_dispatch::install_stop(app, point, moved);
            }
        };
        for _ in 0..4 {
            for point in &accepted {
                click(&mut nav.app, Some(pointer(point)), mouse(point));
            }
            click(&mut nav.app, None, mouse(&accepted[0]));
            click(&mut nav.app, Some(stale.clone()), mouse(&stale));
        }
        let marks = nav.app.own_marks().len();
        let top = nav.app.top;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                for point in &accepted {
                    click(&mut nav.app, Some(pointer(point)), mouse(point));
                    assert_eq!(nav.app.underlying_point(), Some(point.target.hit));
                    assert_eq!(nav.app.visual_point().unwrap().target, point.target);
                }
                click(&mut nav.app, None, mouse(&accepted[0]));
                click(&mut nav.app, Some(stale.clone()), mouse(&stale));
                assert_eq!(nav.app.visual_point().unwrap().target, accepted[1].target);
                assert_eq!(nav.app.top, top);
            }
        });
        assert_eq!(
            allocations, 0,
            "warm App accepted and rejected click admission"
        );
        assert_eq!(nav.app.own_marks().len(), marks);
        nav.app.set_fold(Some(true));
        let (_, hidden) = present(&mut nav, width);
        let proxy = nav.app.underlying_point();
        let hidden_click = MouseEvent {
            row: hidden.body.y as u16,
            column: hidden.body.x as u16,
            ..mouse(&accepted[0])
        };
        let layout = nav.app.frame_layout();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                nav.app.mouse_in_with_position(
                    hidden_click,
                    layout,
                    MouseTarget::Window(layout.window),
                    None,
                );
                super::cursor_dispatch::install_stop(&mut nav.app, stale.clone(), true);
                assert_eq!(nav.app.underlying_point(), proxy);
            }
        });
        assert_eq!(
            allocations, 0,
            "rejected App clicks while content restoration is parked"
        );
        nav.app.folded = Default::default();
        nav.app.reflow(width, 30);
        present(&mut nav, width);
        assert_eq!(nav.app.underlying_point(), Some(first.target.hit));
        assert_eq!(nav.app.own_marks().len(), marks);

        let text = "fn example() {\n    let value = \"界 content\";\n}\nfn other() {}\n";
        let path = Path::new("click-alloc.rs");
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            width,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        view.wait_for_outline();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (path.to_owned(), None).into(),
                    payload: (),
                },
                &crate::mode::RUST_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource).unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(width, 30);
        canvas.positions.buffer = Some(runtime.buffer);
        let layout = view.frame_layout();
        view.reconcile_cursor(layout, Some(runtime.buffer));
        view.draw(&mut canvas).unwrap();
        let witness = view.position_witness(runtime.buffer, layout);
        ScreenPresenter::default()
            .present(&mut io::sink(), &mut canvas)
            .unwrap();
        let first = at(&canvas, &witness, text.find('界').unwrap());
        let second = step(&canvas, &witness, first, CursorCommand::ForwardCell);
        assert_eq!(first.target.hit, second.target.hit);
        assert_eq!(second.target.column, first.target.column + 1);
        let accepted = [first, second].map(|state| VisualPoint {
            witness: witness.clone(),
            target: state.target,
            goal_column: None,
        });
        let pointer = |point: &VisualPoint| VisualPoint {
            target: canvas
                .positions
                .pointer_cell(&witness, point.target.row, point.target.column)
                .unwrap(),
            ..point.clone()
        };
        let mut stale = accepted[0].clone();
        stale.witness.layout = stale.witness.layout.wrapping_add(1);
        let click = |view: &mut SourceView, point: Option<VisualPoint>, event: MouseEvent| {
            let moved = point.as_ref().is_some_and(|point| {
                super::cursor_dispatch::point_changes_cell(view, &canvas.positions, point)
            });
            view.handle_in_with_position(
                Event::Mouse(event),
                Some((layout, MouseTarget::Window(layout.window))),
                point.clone(),
            );
            if let Some(point) = point {
                super::cursor_dispatch::install_stop(view, point, moved);
            }
        };
        for _ in 0..4 {
            for point in &accepted {
                click(&mut view, Some(pointer(point)), mouse(point));
            }
            click(&mut view, None, mouse(&accepted[0]));
            click(&mut view, Some(stale.clone()), mouse(&stale));
        }
        let marks = view.own_marks().len();
        let screen_offset = view.mark().screen_offset;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                for point in &accepted {
                    click(&mut view, Some(pointer(point)), mouse(point));
                    assert_eq!(view.underlying_point(), Some(point.target.hit));
                    assert_eq!(view.visual_point().unwrap().target, point.target);
                }
                click(&mut view, None, mouse(&accepted[0]));
                click(&mut view, Some(stale.clone()), mouse(&stale));
                assert_eq!(view.visual_point().unwrap().target, accepted[1].target);
                assert_eq!(view.mark().screen_offset, screen_offset);
            }
        });
        assert_eq!(
            allocations, 0,
            "warm SourceView accepted and rejected click admission"
        );
        assert_eq!(view.own_marks().len(), marks);
        view.set_fold_for_test(0, true);
        view.reconcile_cursor(layout, Some(runtime.buffer));
        let proxy = view.underlying_point();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                view.handle_in_with_position(
                    Event::Mouse(mouse(&accepted[0])),
                    Some((layout, MouseTarget::Window(layout.window))),
                    None,
                );
                super::cursor_dispatch::install_stop(&mut view, stale.clone(), true);
                assert_eq!(view.underlying_point(), proxy);
            }
        });
        assert_eq!(
            allocations, 0,
            "rejected SourceView clicks while content restoration is parked"
        );
        view.set_fold_for_test(0, false);
        view.reconcile_cursor(layout, Some(runtime.buffer));
        assert_eq!(view.underlying_point(), Some(first.target.hit));
        assert_eq!(view.own_marks().len(), marks);
    }
}

#[test]
fn retained_keyboard_stop_reveals_its_content_after_continuation_scrolling() {
    let text = format!("* Heading\n{}", "word on a displayed row\n\n".repeat(80));
    let mut nav = document(&text, "retained-stop.org", 54);
    let (canvas, witness) = present(&mut nav, 54);
    let original = at(&canvas, &witness, text.find("word").unwrap());
    let retained = VisualPoint {
        witness,
        target: original.target,
        goal_column: None,
    };
    nav.app.top = 45;
    assert!(
        retained
            .projected(
                &nav.app
                    .position_witness(retained.witness.buffer, nav.app.frame_layout()),
                retained.target.hit
            )
            .is_none()
    );
    super::cursor_dispatch::install_stop(&mut nav.app, retained.clone(), true);
    let (canvas, witness) = present(&mut nav, 54);
    assert_eq!(nav.app.underlying_point(), Some(retained.target.hit));
    assert!(
        canvas
            .positions
            .cell_for_hit(&witness, retained.target.hit)
            .is_some()
    );
    assert!(canvas.cursor().is_some());
}

#[test]
fn a_ten_column_window_wraps_its_text_and_keeps_the_cursor_visible() {
    for (text, path) in [
        (
            "* Heading\nalpha beta gamma delta epsilon zeta\n",
            "narrow.org",
        ),
        (
            "# Heading\n\nalpha beta gamma delta epsilon zeta\n",
            "narrow.md",
        ),
    ] {
        let mut nav = document(text, path, 10);
        let mut plain = Canvas::new(10, 30);
        let layout = nav.app.frame_layout();
        nav.app.draw_in(&mut plain, layout).unwrap();
        let shown = plain.text_rows().join("\n");
        let (canvas, witness) = present(&mut nav, 10);
        for word in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"] {
            assert!(shown.contains(word), "{path}: {word} clipped:\n{shown}");
        }
        let start = at(&canvas, &witness, text.find("alpha").unwrap());
        let mut state = start;
        // Row ends on every wrapped row stay inside the 10 columns.
        for _ in 0..6 {
            // A command with nowhere to go (already at the row's end) stays.
            for command in [CursorCommand::RowEnd, CursorCommand::NextRow] {
                if let Outcome::Moved { stop, goal } =
                    move_cursor(&canvas.positions, &witness, &state, command, None)
                {
                    state = CursorState {
                        target: stop.target,
                        goal_column: goal,
                    };
                }
                assert!(state.target.column < 10, "{path}: {command:?}");
            }
        }
        nav.app.put_cell_point(VisualPoint {
            witness,
            target: state.target,
            goal_column: state.goal_column,
        });
        let (canvas, _) = present(&mut nav, 10);
        assert!(canvas.cursor().is_some(), "{path}: cursor not shown");
    }
}

/// Row motions (`j`, `SPC`, paging) never leave point on a decoration row
/// without stops, such as a table border: they skip to the next row that has
/// a position (window plan `decision-row-motion-positions`).
#[test]
fn row_motion_onto_a_table_border_skips_to_the_next_row_with_a_position() {
    use crate::tui::motion::{Move, PointMotion};
    let mut nav = document(
        "| a | b |\n|---+---|\n| 1 | 2 |\nAfter.\n",
        "border.org",
        80,
    );
    let first = nav.app.cursor;
    nav.app.apply_move(Move::Lines(1));
    assert!(nav.app.cursor > first);
    assert!(!nav.app.view.plain_row(nav.app.cursor).contains('─'));
    assert!(nav.app.source_point().is_some(), "point is set");
    nav.app.apply_move(Move::Lines(-1));
    assert_eq!(nav.app.cursor, first);
    assert!(nav.app.source_point().is_some());
}

/// More than a page of border rows: a page lands on the last real row before
/// the run going down and the first real row after it going up, never inside.
#[test]
fn paging_across_a_long_border_run_stops_at_the_edge_of_the_run() {
    use crate::tui::motion::{Move, PointMotion};
    let mut text = String::from("| a | b |\n|---+---|\n| 1 | 2 |\n");
    for _ in 0..40 {
        text.push_str("|---+---|\n");
    }
    text.push_str("| 3 | 4 |\nAfter.\n");
    let mut nav = document(&text, "run.org", 100);
    let row_of = |nav: &Navigation, needle: &str| {
        (0..nav.app.content_range().1)
            .find(|&row| nav.app.view.plain_row(row).contains(needle))
            .unwrap()
    };
    let first = row_of(&nav, "1");
    let last = row_of(&nav, "3");
    let above = row_of(&nav, "a");
    // From above the run the first press lands before it, the second crosses.
    nav.app.set_point_row(above);
    nav.app.apply_move(Move::Page);
    assert_eq!(nav.app.cursor, first, "last real row before the run");
    assert!(nav.app.source_point().is_some());
    nav.app.apply_move(Move::Page);
    assert_eq!(nav.app.cursor, last, "second press crosses the run");
    assert!(nav.app.source_point().is_some());
    // Backward: the first press lands after the run, the second crosses.
    nav.app.set_point_row(last + 1);
    nav.app.apply_move(Move::HalfPages(-1));
    assert_eq!(nav.app.cursor, last, "first real row after the run");
    nav.app.apply_move(Move::HalfPages(-1));
    assert_eq!(nav.app.cursor, first, "crosses the run going up");
    assert!(nav.app.source_point().is_some());
    // Point left inside the run (the wheel can do that) never moves against
    // the direction of travel: a row motion crosses the run.
    nav.app.set_point_row(first + 5);
    nav.app.apply_move(Move::Lines(1));
    assert_eq!(nav.app.cursor, last, "forward crosses from inside the run");
    nav.app.set_point_row(last - 5);
    nav.app.apply_move(Move::Lines(-1));
    assert_eq!(
        nav.app.cursor, first,
        "backward crosses from inside the run"
    );
}

/// The wheel clamps point to a visible edge row; when that row is a table
/// border it lands on a nearby row with a position inside the window instead.
#[test]
fn wheel_scroll_never_leaves_point_on_a_border_row() {
    use crate::tui::motion::PointMotion;
    let mut text = String::new();
    for index in 0..60 {
        text.push_str(&format!("|---+---|\n| {index} | x |\n"));
    }
    text.push_str("|---+---|\nAfter.\n");
    for direction in [1isize, -1] {
        let mut nav = document(&text, "wheel.org", 100);
        if direction < 0 {
            nav.app.point_to_end();
        }
        for step in 0..40 {
            nav.app.scroll(direction);
            let rows = nav.app.window_rows();
            assert!(
                nav.app.row_has_position(rows.point),
                "direction {direction} step {step}: point on row {} without a position",
                rows.point
            );
            assert!(rows.shows_point(), "point stays in the window");
        }
    }
}
