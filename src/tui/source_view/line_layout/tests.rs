use super::*;
use crate::tui::{
    line_wrap::{Defaults, LineWrapOwner, Style},
    motion::CursorWindow,
};

fn source(width: usize) -> SourceView {
    source_text(
        width,
        format!(
            "fn example() {{\n    let value = \"{}end\";\n}}\n",
            "word ".repeat(50)
        ),
    )
}

fn source_text(width: usize, text: String) -> SourceView {
    let link = FileLink {
        path: PathBuf::from("line-layout.rs"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let mut view =
        SourceView::from_resource(&link, &crate::mode::RUST_MODE, width, 30, None, resource)
            .unwrap();
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    view
}

#[test]
fn folded_truncated_definition_shows_both_markers() {
    let mut failures = Vec::new();
    for width in [100, 54] {
        let text = format!("fn {}() {{\n    1;\n}}\n", "long_name_".repeat(20));
        let mut view = source_text(width, text);
        view.wait_for_frame_fixture();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        assert!(view.fold_markers.contains(&1));
        let mut canvas = Canvas::new(width, 30);
        view.draw(&mut canvas).unwrap();
        let row = canvas.row_text(view.frame_layout().rects.body.y);
        let row = pere_text::strip_ansi(&row);
        let cells: Vec<_> = row.chars().collect();
        if cells[width - 3..] != [' ', '…', '…'] {
            failures.push(format!("{width}: {row}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn folded_horizontal_budget_covers_slices_and_narrow_bodies() {
    for width in [100, 54] {
        let text = format!("fn {}(\twide: 界) {{\n    1;\n}}\n", "name_".repeat(35));
        let mut view = source_text(width, text.clone());
        view.wait_for_frame_fixture();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        assert_eq!(view.horizontal_text_width(width, 1), width - 5);
        for narrow in 0usize..=6 {
            assert_eq!(
                view.horizontal_text_width(narrow, 1),
                narrow.saturating_sub(5)
            );
            assert_eq!(
                view.horizontal_text_width(narrow, 2),
                narrow.saturating_sub(2)
            );
        }
        let end = text.find('\n').unwrap();
        for point in [0, end / 2, end] {
            view.put_character_point(point);
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            let literal = horizontal_row(&view.horizontal_rows, 0, 1).unwrap();
            assert_eq!(literal.columns.start, view.horizontal_offset);
            assert!(literal.columns.end <= view.horizontal_offset + width - 5);
            let row = canvas.row_text(view.frame_layout().rects.body.y);
            assert!(row.contains('…'), "{width}: {row}");
            if point == end {
                assert!(!literal.continued, "the final slice exposes EOL");
                assert!(row.contains("界) {  …"), "{width}: {row}");
            } else {
                assert!(literal.continued, "the prefix is clipped");
                assert!(row.ends_with(" ……"), "{width}: {row}");
            }
        }
        view.set_fold_for_test(0, false);
        assert_eq!(view.horizontal_text_width(width, 1), width - 2);
    }
}

#[test]
fn folded_rows_clip_safely_at_narrow_body_widths() {
    for width in 1..=6 {
        let mut view = source_text(width, format!("fn {}() {{\n    1;\n}}\n", "x".repeat(80)));
        view.wait_for_frame_fixture();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        let mut canvas = Canvas::new(width, 30);
        view.draw(&mut canvas).unwrap();
        assert!(
            canvas
                .row_text(view.frame_layout().rects.body.y)
                .chars()
                .count()
                <= width
        );
    }
}

#[test]
fn folded_slice_proves_endpoints_without_proving_markers() {
    use crate::tui::{
        buffer_store::{BufferStore, Provisional},
        cursor_motion::{CursorCommand, CursorState, Outcome, move_cursor_in_window},
        motion::VisualPoint,
        presenter::ScreenPresenter,
    };
    let mut missing = Vec::new();
    for width in [100, 54] {
        let text = format!("fn {}(\t界: i32) {{\n    1;\n}}\n", "name_".repeat(40));
        let end = text.find('\n').unwrap();
        let mut view = source_text(width, text);
        view.wait_for_frame_fixture();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (PathBuf::from("line-layout.rs"), None).into(),
                    payload: (),
                },
                &crate::mode::RUST_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store
            .admit_resource(runtime, view.buffer.resource.clone())
            .unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(width, 30);
        let mut presenter = ScreenPresenter::default();
        for point in [0, end] {
            view.put_character_point(point);
            canvas.begin_frame(width, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            view.draw(&mut canvas).unwrap();
            presenter
                .present(&mut std::io::sink(), &mut canvas)
                .unwrap();
            let witness = view.position_witness(runtime.buffer, view.frame_layout());
            let target = canvas
                .positions
                .cell_for_hit(&witness, view.character_hit().unwrap());
            if target.is_none() {
                missing.push((width, point));
            }
            let row = witness.body.y;
            let rendered = canvas.row_text(row);
            let marker = rendered.chars().position(|ch| ch == '…').unwrap();
            assert!(canvas.positions.hit(&witness, row, marker).is_none());
            assert!(
                canvas
                    .positions
                    .keyboard()
                    .cell_word(&witness, (marker, row))
                    .is_none()
            );
            assert!(canvas.positions.hit(&witness, row, width - 1).is_none());
        }
        view.put_character_point(0);
        for (command, expected) in [
            (CursorCommand::RowEnd, end),
            (CursorCommand::RowEnd, end),
            (CursorCommand::RowStart, 0),
            (CursorCommand::RowEnd, end),
        ] {
            let mut continuation = None;
            let mut initial = None;
            let mut landed = false;
            for _ in 0..3 {
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
                let witness = view.position_witness(runtime.buffer, view.frame_layout());
                let state = *initial.get_or_insert_with(|| CursorState {
                    target: canvas
                        .positions
                        .cell_for_hit(&witness, view.character_hit().unwrap())
                        .unwrap(),
                    goal_column: None,
                });
                match move_cursor_in_window(
                    &canvas.positions.keyboard(),
                    &witness,
                    &state,
                    command,
                    continuation.as_ref(),
                    &mut view,
                ) {
                    Outcome::NeedColumns(next) => continuation = Some(next),
                    Outcome::Moved { stop, goal } => {
                        assert_eq!(stop.target.hit.byte, expected, "{width} {command:?}");
                        view.put_cell_point(VisualPoint {
                            witness: stop.witness,
                            target: stop.target,
                            goal_column: goal,
                        });
                        view.horizontal_reveal_finished();
                        landed = true;
                        break;
                    }
                    Outcome::AtBoundary => {
                        assert_eq!(view.character_hit().unwrap().byte, expected);
                        view.horizontal_reveal_finished();
                        landed = true;
                        break;
                    }
                    Outcome::NeedRows(_) => panic!("{width} {command:?} needs another row"),
                    Outcome::Unavailable(reason) => {
                        panic!("{width} {command:?}: {reason:?}")
                    }
                }
            }
            assert!(landed, "{width} {command:?} did not settle");
        }
    }
    assert!(
        missing.is_empty(),
        "unproved source boundaries: {missing:?}"
    );
}

#[test]
fn folded_suffix_does_not_extend_source_link_hits() {
    for width in [100, 54] {
        let text = format!(
            "fn {}() {{ // https://example.com/{}\n    1;\n}}\n",
            "name_".repeat(30),
            "path".repeat(20)
        );
        let end = text.find('\n').unwrap();
        let mut view = source_text(width, text);
        view.wait_for_frame_fixture();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        view.put_character_point(end);
        let mut canvas = Canvas::new(width, 30);
        view.draw(&mut canvas).unwrap();
        let row = canvas.row_text(view.frame_layout().rects.body.y);
        let marker = row.chars().position(|ch| ch == '…').unwrap();
        assert!(!view.visible_links.is_empty(), "{width}: {row}");
        assert!(view.visible_links.iter().all(|hit| hit.end <= marker));
    }
}

#[test]
fn folded_exact_fit_and_pending_styling_use_the_same_budget() {
    for width in [100, 54] {
        let first = format!("fn {}() {{", "x".repeat(width - 9));
        assert_eq!(first.len(), width - 2);
        let mut view = source_text(width, format!("{first}\n    1;\n}}\n"));
        view.wait_for_frame_fixture();
        view.cache.clear();
        view.typed_cache.clear();
        view.configure_line_wrap(Defaults { style: Style::Off });
        view.set_fold_for_test(0, true);
        for styled in [false, true] {
            if styled {
                view.cache
                    .insert(0, Arc::new(vec![format!("\x1b[31m{first}\x1b[0m")]));
                view.literal_styled[0] = false;
            }
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            let row = canvas.row_text(view.frame_layout().rects.body.y);
            assert!(row.ends_with(" ……"), "{width} styled={styled}: {row}");
            let slice = horizontal_row(&view.horizontal_rows, 0, 1).unwrap();
            assert!(slice.continued);
            if styled {
                assert!(view.literal_styled[0]);
            }
        }
    }
}

#[test]
fn missing_horizontal_line_drops_the_reused_slice() {
    let mut view = source(54);
    view.buffer.line_wrap.toggle();
    view.reconcile_line_wrap();
    view.size_horizontal_rows(1);
    view.prepare_horizontal_row(0, 1, 52);
    assert!(horizontal_row(&view.horizontal_rows, 0, 1).is_some());
    // A sparse projection can lack a physical line at a reused ring slot.
    view.literal_lines = projection::ProjectionLines::default();
    view.prepare_horizontal_row(2, 2, 52);
    assert!(view.horizontal_rows[0].is_none());
}

#[test]
fn shared_style_preserves_exact_point_and_reflows_each_window() {
    let mut left = source(100);
    left.put_character_point(180);
    let saved = left.current_mark().exact;
    let mut right = left.attached_view(54, 30);
    right.put_character_point(180);
    let mut canvas = Canvas::new(100, 30);
    left.draw(&mut canvas).unwrap();
    assert!(left.projection_wrapped);
    assert!(
        left.literal_lines[1]
            .rows
            .iter()
            .skip(1)
            .all(|row| row.indent == 6)
    );
    assert!((0..30).any(|row| canvas.row_text(row).contains('↩')));
    assert!((0..30).any(|row| canvas.row_text(row).contains('↪')));
    left.buffer.line_wrap.toggle();
    left.reconcile_line_wrap();
    right.poll();
    assert!(!left.projection_wrapped && !right.projection_wrapped);
    left.draw(&mut canvas).unwrap();
    right.draw(&mut Canvas::new(54, 30)).unwrap();
    assert_eq!(left.current_mark().exact, saved);
    assert!(left.horizontal_offset > 0);
    assert!(right.horizontal_offset > left.horizontal_offset);
    let row = left.frame_layout().rects.body.y + 1;
    assert_eq!(
        crate::tui::current_line::cell_background(&canvas, row, 0),
        faces::LINE_TRUNCATION_GUTTER.bg
    );
    left.buffer.line_wrap.reset();
    left.reconcile_line_wrap();
    right.poll();
    assert!(left.projection_wrapped && right.projection_wrapped);
    assert_eq!(left.current_mark().exact, saved);
    assert_eq!(left.horizontal_offset, 0);
}

#[test]
fn warm_wrapped_and_horizontal_slices_do_not_allocate() {
    for width in [100, 54] {
        let mut view = source(width);
        let mut canvas = Canvas::new(width, 30);
        for style in [Style::Indented, Style::Character, Style::Off] {
            view.configure_line_wrap(Defaults { style });
            view.put_character_point(180);
            for _ in 0..3 {
                canvas.begin_frame(width, 30);
                view.draw(&mut canvas).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..16 {
                    canvas.begin_frame(width, 30);
                    view.draw(&mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0, "{width} {style:?}");
        }
        assert_truncated_scroll_steps_do_not_allocate(width);
    }
}

/// With wrapping off, a vertical scroll step reuses the horizontal
/// slices of every line that stays on screen or was shown recently.
fn assert_truncated_scroll_steps_do_not_allocate(width: usize) {
    use crate::tui::motion::PointMotion;
    let text: String = (0..200)
        .map(|line| format!("    let value_{line} = \"{}end\";\n", "word ".repeat(40)))
        .collect();
    let mut view = source_text(width, text);
    let mut canvas = Canvas::new(width, 30);
    view.configure_line_wrap(Defaults { style: Style::Off });
    view.go_to(100);
    // Settle the full syntax cache first, as a warm window has it: until
    // then each scroll requests the missing chunks.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !view.fully_cached && std::time::Instant::now() < deadline {
        view.poll();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(view.fully_cached);
    let deltas = [1, 1, 3, 3, -1, -3, -3, -1, -4, 4];
    let step = |view: &mut SourceView, canvas: &mut Canvas, delta: isize| {
        view.scroll(delta);
        canvas.begin_frame(width, 30);
        view.draw(canvas).unwrap();
    };
    // Show every line the measured steps show, then measure each step.
    for delta in deltas {
        step(&mut view, &mut canvas, delta);
    }
    let top = view.top;
    for delta in deltas {
        let (_, allocations) =
            crate::alloc_count::count_allocations(|| step(&mut view, &mut canvas, delta));
        assert_eq!(allocations, 0, "{width} scroll by {delta}");
    }
    assert_eq!(view.top, top, "the steps return to their start");
    assert!(!view.projection_wrapped);
}

#[test]
fn prepared_line_publication_only_invalidates_visible_paint() {
    for width in [100, 54] {
        for (moved, retired) in [(false, false), (true, false), (true, true)] {
            let mut view = source_text(width, "// ordinary source row\n".repeat(400));
            view.wait_for_frame_fixture();
            view.literal_styled[0] = false;
            let version = view.literal_versions[0];
            view.prepare_large_literal_style(1);
            // Publication is deterministic; the normal adoption consumes it.
            view.literal_style_job.as_mut().unwrap().wait_ready();
            if moved {
                view.top = 200;
            }
            if retired {
                view.cache.remove(&0);
                assert!(!view.poll_literal_style());
                assert!(!view.literal_styled[0]);
                assert_eq!(view.literal_versions[0], version);
                assert!(view.literal_style_job.is_none());
                assert!(view.literal_style_line.is_none());
                continue;
            }
            let paint = view.paint_revision;
            assert!(view.first_viewport_ready());
            let computations = view.viewport_readiness.computations.get();
            assert!(view.poll_literal_style());
            assert_eq!(view.paint_revision, paint + u64::from(!moved));
            assert!(view.literal_styled[0], "offscreen preparation is installed");
            assert_eq!(view.literal_versions[0], version + 1);
            assert!(view.literal_style_job.is_none());
            assert!(view.literal_style_line.is_none());
            assert!(view.first_viewport_ready());
            assert_eq!(
                view.viewport_readiness.computations.get(),
                computations + 1,
                "adoption still invalidates cached readiness"
            );
        }
    }
}

#[test]
fn large_line_styling_holds_the_frame_until_prepared_rows_are_ready() {
    let text = format!(
        "fn example() {{ let text = \"{}\"; }}\n",
        "word ".repeat(20_000)
    );
    assert!(text.len() > 64 * 1024);
    let link = FileLink {
        path: PathBuf::from("large-style-readiness.rs"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let mut view =
        SourceView::from_resource(&link, &crate::mode::RUST_MODE, 54, 20, None, resource).unwrap();
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    assert!(view.first_viewport_ready());
    assert!(
        view.literal_styled[0],
        "initial readiness requires prepared syntax faces"
    );
    assert!(view.literal_style_job.is_none());

    // A syntax change invalidates the prepared faces while the cached
    // syntax row is already available, as during a theme replacement.
    view.paint_changed();
    view.literal_styled[0] = false;
    assert!(view.row_styled(1), "the syntax cache alone is ready");
    assert!(!view.first_viewport_ready());
    view.poll();
    assert!(
        view.literal_style_job.is_some(),
        "poll schedules preparation before painting"
    );
    assert_eq!(view.literal_style_line, Some(1));
    assert!(!view.first_viewport_ready());
    assert!(
        buffer::StyledRows::geometry_pending(&view),
        "the frame hold must survive the styling timeout"
    );
    view.wait_for_first_viewport(&WorkerPermit::for_test())
        .unwrap();
    assert!(view.literal_styled[0]);
    assert!(view.first_viewport_ready());
    assert!(view.literal_style_job.is_none());
    assert!(!buffer::StyledRows::geometry_pending(&view));
}

#[test]
fn pruned_syntax_retires_styled_lines_and_restyles_on_return() {
    for (wrap, suspend) in [
        (Style::Indented, false),
        (Style::Off, false),
        (Style::Indented, true),
        (Style::Off, true),
    ] {
        let text = "// λ wide 界 styled source line with words\n".repeat(CHUNK * 40);
        let mut view = source_text(54, text);
        view.configure_line_wrap(Defaults { style: wrap });
        view.wait_for_frame_fixture();
        view.fully_cached = false;
        view.full_pending = false;
        view.cache.clear();
        view.typed_cache.clear();
        let styled = Arc::new(vec![
            "\x1b[31m// λ wide 界 styled source line with words\x1b[0m".to_owned();
            CHUNK
        ]);
        let capture = |view: &mut SourceView| {
            let row = if wrap == Style::Off {
                view.size_horizontal_rows(30);
                view.prepare_horizontal_row(0, 1, 30);
                horizontal_row(&view.horizontal_rows, 0, 1).unwrap()
            } else {
                &view.literal_lines[0].rows[0]
            };
            let mut canvas = Canvas::new(54, 1);
            canvas.text(0, row.indent, &row.text, 54 - row.indent);
            let cells: Vec<_> = canvas
                .row(0)
                .iter()
                .map(|cell| {
                    (
                        canvas.palette.rgb_of(cell.fg),
                        canvas.palette.rgb_of(cell.bg),
                        cell.attrs,
                    )
                })
                .collect();
            (canvas.row_text(0), cells, row.positions.clone())
        };
        let mut before = None;
        for chunk in 0..40 {
            let line = chunk * CHUNK + 1;
            if suspend && chunk > 0 {
                view.suspend_highlighting();
                view.go_to(line);
                view.resume_highlighting();
                view.wait_for_frame_fixture();
                view.fully_cached = false;
                view.full_pending = false;
            } else {
                view.go_to(line);
            }
            view.cache.insert(chunk, Arc::clone(&styled));
            view.prepare_literal_line(line);
            if chunk == 0 {
                before = Some(capture(&mut view));
            }
            view.source_dirty |= SOURCE_RESULTS_DIRTY;
            view.poll();
        }
        // One styled line per visited chunk; the syntax owner prunes at 17
        // chunks and retains at most 16 here (no distant marks or wide viewport).
        assert!(view.literal_lines.styled_len() <= 16);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            view.literal_lines.retain_chunks(
                &view.cache,
                &mut view.literal_styled,
                &mut view.literal_versions,
            );
        });
        assert_eq!(allocations, 0, "retaining warm overlays allocates nothing");
        assert!(view.literal_styled.iter().filter(|styled| **styled).count() <= 16);
        assert!(!view.literal_styled[0]);
        view.cache.insert(0, Arc::clone(&styled));
        view.go_to(1);
        view.prepare_literal_line(1);
        assert_eq!(capture(&mut view), before.unwrap());
    }
}
