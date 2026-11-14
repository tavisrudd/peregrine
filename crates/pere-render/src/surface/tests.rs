use super::*;

fn cell(glyph: u32) -> StyledCell {
    StyledCell {
        glyph,
        ..StyledCell::default()
    }
}

#[test]
fn staged_damage_reports_forced_image_and_unchanged_staging() {
    let mut composer = FrameComposer::new(4, 2, 4).unwrap();
    let window = WindowSurface::new(4, 2).unwrap();
    composer.stage_spans(&window, &[]).unwrap();
    assert!(composer.requires_full_output());
    assert_eq!(composer.staged_damage(), &[Rect::new(0, 0, 4, 2)]);
    composer.commit();
    let span = Rect::new(1, 1, 2, 1);
    composer.stage_spans(&window, &[span]).unwrap();
    assert_eq!(composer.staged_damage(), &[span]);
    assert!(!composer.requires_full_output());
    assert_eq!(
        composer.diff().count(),
        0,
        "staging is distinct from change"
    );
}

#[test]
fn bulk_spans_skip_kept_cells_across_bitset_words_and_reset_on_accept_or_discard() {
    let mut window = WindowSurface::new(12, 130).unwrap();
    window.cells_mut().fill(cell(1));
    let mut frame = FrameComposer::new(12, 130, 16).unwrap();
    frame.stage_rows(&window, &[true; 130]).unwrap();
    frame.commit();
    window.cells_mut().fill(cell(9));
    let rows = [0, 63, 64, 65, 127, 128, 129];
    let mut spans = Vec::new();
    for y in rows {
        for x in [2, 8] {
            window.cells_mut()[y * 12 + x..y * 12 + x + 2].fill(cell(2));
            spans.push(Rect::new(x, y, 2, 1));
        }
    }
    frame.stage_spans(&window, &spans).unwrap();
    let calls = std::cell::Cell::new(0);
    let trim = |front: &[StyledCell], back: &[StyledCell]| {
        // Poisoned kept columns and stale scratch gaps must never reach
        // the comparator, even between two spans on the same row.
        assert_eq!(front, &[cell(1); 2]);
        assert_eq!(back, &[cell(2); 2]);
        calls.set(calls.get() + 1);
        Some(0..2)
    };
    let runs: Vec<_> = frame
        .diff_with(&trim)
        .map(|r| (r.y, r.x, r.cells.len()))
        .collect();
    let expected: Vec<_> = rows
        .into_iter()
        .flat_map(|y| [(y, 2, 2), (y, 8, 2)])
        .collect();
    assert_eq!(runs, expected);
    assert_eq!(calls.get(), spans.len());
    frame.discard_pending();
    let never = |_: &[StyledCell], _: &[StyledCell]| panic!("clean or forced rows do not compare");
    assert_eq!(frame.diff_with(&never).count(), 0);
    frame.stage_spans(&window, &spans).unwrap();
    frame.commit();
    assert_eq!(frame.diff_with(&never).count(), 0);
    for y in rows {
        assert_eq!(frame.presented_row(y)[5], cell(1));
        assert_eq!(frame.presented_row(y)[2], cell(2));
    }
    frame.stage_spans(&window, &spans).unwrap();
    assert_eq!(frame.diff_with(&super::fuzz::reference_trim).count(), 0);
    frame.commit();
    assert_eq!(frame.diff_with(&never).count(), 0);
    frame.terminal_state_unknown();
    frame.stage_spans(&window, &[]).unwrap();
    assert_eq!(frame.diff_with(&never).count(), 130);
    frame.commit();
    frame.fill(Rect::new(3, 62, 2, 5), cell(7)).unwrap();
    assert_eq!(
        frame
            .diff_with(&super::fuzz::reference_trim)
            .map(|r| r.y)
            .collect::<Vec<_>>(),
        [62, 63, 64, 65, 66]
    );
}

#[test]
fn bulk_span_right_halo_does_not_read_kept_scratch() {
    let mut window = WindowSurface::new(8, 1).unwrap();
    window.cells_mut().fill(cell(1));
    let mut frame = FrameComposer::new(8, 1, 2).unwrap();
    frame.stage_rows(&window, &[true]).unwrap();
    frame.commit();
    window.cells_mut()[2..4].fill(cell(2));
    frame
        .stage_spans(&window, &[Rect::new(2, 0, 2, 1)])
        .unwrap();
    // Kept scratch is not part of the staged span, even if it resembles
    // a continuation. Staging already supplied any required glyph halo.
    frame.back[4] = StyledCell {
        flags: StyledCell::WIDE_CONTINUATION,
        ..cell(0)
    };
    let runs: Vec<_> = frame
        .diff_with(&super::fuzz::reference_trim)
        .map(|run| (run.x, run.y, run.cells.len()))
        .collect();
    assert_eq!(runs, [(2, 0, 2)]);
}

#[test]
fn producer_spans_leave_same_row_neighbours_untouched() {
    let mut window = WindowSurface::new(12, 3).unwrap();
    window.cells_mut().fill(cell(1));
    let mut frame = FrameComposer::new(12, 3, 6).unwrap();
    frame.stage_rows(&window, &[true; 3]).unwrap();
    frame.commit();
    // Deliberately poison every kept cell: staging must never read it.
    window.cells_mut().fill(cell(9));
    let spans = [
        Rect::new(1, 0, 2, 1),
        Rect::new(8, 0, 2, 1),
        Rect::new(4, 2, 1, 1),
    ];
    for span in spans {
        let start = span.y * 12 + span.x;
        window.cells_mut()[start..start + span.width].fill(cell(2));
    }
    frame.stage_spans(&window, &spans).unwrap();
    assert_eq!(
        frame
            .diff()
            .map(|run| (run.x, run.y, run.cells.len()))
            .collect::<Vec<_>>(),
        [(1, 0, 2), (8, 0, 2), (4, 2, 1)]
    );
    frame.commit();
    assert_eq!(frame.presented_row(0)[5], cell(1));
    assert_eq!(frame.presented_row(1), &[cell(1); 12]);
    frame.stage_spans(&window, &[]).unwrap();
    assert_eq!(frame.diff().count(), 0);
    frame.terminal_state_unknown();
    frame.stage_spans(&window, &[]).unwrap();
    assert_eq!(frame.diff().count(), 3);
}

#[test]
fn producer_span_includes_both_halves_of_changed_wide_glyphs() {
    let mut window = WindowSurface::new(6, 1).unwrap();
    let mut frame = FrameComposer::new(6, 1, 2).unwrap();
    frame.stage_rows(&window, &[true]).unwrap();
    frame.commit();
    window.cells_mut()[2] = StyledCell {
        flags: StyledCell::WIDE_LEAD,
        ..cell(65)
    };
    window.cells_mut()[3] = StyledCell {
        flags: StyledCell::WIDE_CONTINUATION,
        ..cell(0)
    };
    frame
        .stage_spans(&window, &[Rect::new(3, 0, 1, 1)])
        .unwrap();
    let runs: Vec<_> = frame.diff().collect();
    assert_eq!((runs[0].x, runs[0].cells.len()), (2, 2));
    frame.commit();
    window.cells_mut()[2..4].fill(cell(66));
    frame
        .stage_spans(&window, &[Rect::new(2, 0, 1, 1)])
        .unwrap();
    let runs: Vec<_> = frame.diff().collect();
    assert_eq!((runs[0].x, runs[0].cells.len()), (2, 2));
}

#[test]
#[cfg(debug_assertions)]
fn persistent_rows_never_stage_compare_or_commit_unpainted_gaps() {
    let mut window = WindowSurface::new(170, 48).unwrap();
    window.cells_mut().fill(cell(1));
    let mut frame = FrameComposer::new(170, 48, 48).unwrap();
    frame.stage_rows(&window, &[true; 48]).unwrap();
    frame.diff().for_each(drop);
    frame.commit();
    for y in [3, 29] {
        window.cells_mut()[y * 170..(y + 1) * 170].fill(cell(2));
    }
    // A staged image must not read this unpainted row, even though it
    // deliberately disagrees with what was accepted.
    window.cells_mut()[17 * 170..18 * 170].fill(cell(9));
    let mut painted = [false; 48];
    painted[3] = true;
    painted[29] = true;
    frame.stage_rows(&window, &painted).unwrap();
    let rows: Vec<_> = frame.diff().map(|run| run.y).collect();
    assert_eq!(rows, [3, 29]);
    frame.commit();
    assert_eq!(frame.debug_row_work(), (2, 2, 2));
    assert!(
        frame
            .presented_row(17)
            .iter()
            .all(|value| *value == cell(1))
    );
    assert!(frame.presented_row(3).iter().all(|value| *value == cell(2)));
    frame.terminal_state_unknown();
    frame.stage_rows(&window, &painted).unwrap();
    frame.diff().for_each(drop);
    frame.commit();
    assert_eq!(frame.debug_row_work(), (48, 48, 48));
}

#[test]
fn windows_compose_and_only_changed_runs_emit() {
    let mut left = WindowSurface::new(2, 2).unwrap();
    left.cells_mut()
        .copy_from_slice(&[cell(1), cell(2), cell(3), cell(4)]);
    let mut right = WindowSurface::new(2, 2).unwrap();
    right
        .cells_mut()
        .copy_from_slice(&[cell(5), cell(6), cell(7), cell(8)]);
    let mut frame = FrameComposer::new(4, 2, 4).unwrap();
    frame
        .blit_window(Rect::new(0, 0, 2, 2), &left, Rect::new(0, 0, 2, 2))
        .unwrap();
    frame
        .blit_window(Rect::new(2, 0, 2, 2), &right, Rect::new(0, 0, 2, 2))
        .unwrap();
    let first: Vec<_> = frame
        .diff()
        .map(|run| (run.x, run.y, run.cells.len()))
        .collect();
    assert_eq!(first, [(0, 0, 4), (0, 1, 4)]);
    frame.commit();
    assert_eq!(frame.diff().count(), 0);
    right.cells_mut()[2] = cell(9);
    frame
        .blit_window(Rect::new(2, 0, 2, 2), &right, Rect::new(0, 1, 2, 1))
        .unwrap();
    let change: Vec<_> = frame
        .diff()
        .map(|run| (run.x, run.y, run.cells.len()))
        .collect();
    assert_eq!(change, [(2, 1, 1)]);
}

#[test]
fn failed_write_does_not_advance_completed_baseline() {
    let mut frame = FrameComposer::new(3, 1, 1).unwrap();
    frame.fill(Rect::new(1, 0, 1, 1), cell(8)).unwrap();
    assert_eq!(frame.diff().count(), 1);
    assert_eq!(frame.diff().count(), 1); // writer failed: no commit
    frame.commit();
    assert_eq!(frame.diff().count(), 0);
}

#[test]
fn full_dirty_set_merges_instead_of_failing() {
    let mut frame = FrameComposer::new(7, 1, 1).unwrap();
    frame.commit();
    frame.fill(Rect::new(0, 0, 1, 1), cell(1)).unwrap();
    frame.fill(Rect::new(6, 0, 1, 1), cell(2)).unwrap();
    assert_eq!(frame.dirty_count(), 1);
    let runs: Vec<_> = frame
        .diff()
        .map(|run| (run.x, run.cells[0].glyph))
        .collect();
    assert_eq!(runs, [(0, 1), (6, 2)]);
    frame.commit();
    assert_eq!(frame.diff().count(), 0);
}

#[test]
fn full_dirty_set_merges_the_closest_rectangles() {
    let mut frame = FrameComposer::new(20, 1, 2).unwrap();
    frame.commit();
    frame.fill(Rect::new(0, 0, 1, 1), cell(1)).unwrap();
    frame.fill(Rect::new(10, 0, 1, 1), cell(2)).unwrap();
    // Each fill also marks its neighbouring columns: 0..2, 9..12, 15..18.
    frame.fill(Rect::new(16, 0, 1, 1), cell(3)).unwrap();
    assert_eq!(frame.dirty_count(), 2);
    assert_eq!(frame.dirty, [Rect::new(0, 0, 2, 1), Rect::new(9, 0, 9, 1)]);
}

#[test]
fn zero_dirty_capacity_is_an_error() {
    let mut frame = FrameComposer::new(2, 1, 0).unwrap();
    assert_eq!(
        frame.fill(Rect::new(0, 0, 1, 1), cell(1)),
        Err(SurfaceError::NeedDirtyCapacity)
    );
}

#[test]
fn diff_runs_come_out_in_row_major_order() {
    let mut frame = FrameComposer::new(9, 3, 4).unwrap();
    frame.commit();
    frame.fill(Rect::new(6, 1, 2, 2), cell(9)).unwrap();
    frame.fill(Rect::new(0, 0, 2, 3), cell(7)).unwrap();
    let positions: Vec<_> = frame.diff().map(|run| (run.x, run.y)).collect();
    assert_eq!(positions, [(0, 0), (0, 1), (6, 1), (0, 2), (6, 2)]);
}

#[test]
fn blit_and_fill_clip_to_the_frame() {
    let mut frame = FrameComposer::new(3, 2, 2).unwrap();
    frame.commit();
    let mut window = WindowSurface::new(3, 2).unwrap();
    window
        .cells_mut()
        .copy_from_slice(&[cell(1), cell(2), cell(3), cell(4), cell(5), cell(6)]);
    // The window starts at column 1, row 1 and hangs off both edges.
    frame
        .blit_window(Rect::new(1, 1, 3, 2), &window, Rect::new(0, 0, 3, 2))
        .unwrap();
    let runs: Vec<_> = frame
        .diff()
        .map(|run| {
            (
                run.x,
                run.y,
                run.cells.iter().map(|c| c.glyph).collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(runs, [(1, 1, vec![1, 2])]);
    frame.fill(Rect::new(2, 0, 10, 10), cell(8)).unwrap();
    frame
        .blit_window(Rect::new(5, 5, 3, 2), &window, Rect::new(0, 0, 3, 2))
        .unwrap();
    frame.commit();
    let glyphs: Vec<_> = frame.front.iter().map(|c| c.glyph).collect();
    assert_eq!(glyphs, [0, 0, 8, 0, 1, 8]);
}

#[test]
fn superseded_frame_discards_unwritten_cells() {
    let mut frame = FrameComposer::new(2, 1, 2).unwrap();
    frame.commit();
    frame.fill(Rect::new(0, 0, 1, 1), cell(7)).unwrap();
    frame.discard_pending();
    frame.fill(Rect::new(1, 0, 1, 1), cell(8)).unwrap();
    let runs: Vec<_> = frame
        .diff()
        .map(|run| (run.x, run.cells[0].glyph))
        .collect();
    assert_eq!(runs, [(1, 8)]);
}

#[test]
fn partial_terminal_write_forces_full_repaint() {
    let mut frame = FrameComposer::new(3, 1, 1).unwrap();
    frame.commit();
    frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
    frame.terminal_state_unknown();
    let runs: Vec<_> = frame.diff().map(|run| (run.x, run.cells.len())).collect();
    assert_eq!(runs, [(0, 3)]);
}

const CJK: u32 = '中' as u32;
const CJK_OTHER: u32 = '文' as u32;
const EMOJI: u32 = '🙂' as u32;

/// The two cells of a double-width glyph.
fn wide(glyph: u32) -> [StyledCell; 2] {
    [
        StyledCell {
            glyph,
            flags: StyledCell::WIDE_LEAD,
            ..StyledCell::default()
        },
        StyledCell {
            glyph,
            flags: StyledCell::WIDE_CONTINUATION,
            ..StyledCell::default()
        },
    ]
}

fn row(cells: &[StyledCell]) -> WindowSurface {
    let mut surface = WindowSurface::new(cells.len(), 1).unwrap();
    surface.cells_mut().copy_from_slice(cells);
    surface
}

/// A committed one-row frame holding `cells`.
fn committed(cells: &[StyledCell]) -> FrameComposer {
    let mut frame = FrameComposer::new(cells.len(), 1, 4).unwrap();
    frame
        .blit_window(
            Rect::new(0, 0, cells.len(), 1),
            &row(cells),
            Rect::new(0, 0, cells.len(), 1),
        )
        .unwrap();
    frame.commit();
    frame
}

fn assert_glyphs_whole(frame: &FrameComposer) {
    for line in frame.back.chunks(frame.width) {
        for (x, cell) in line.iter().enumerate() {
            if cell.is_wide_lead() {
                assert!(
                    line.get(x + 1)
                        .is_some_and(|next| next.is_wide_continuation()),
                    "lead at {x} without continuation"
                );
            }
            if cell.is_wide_continuation() {
                assert!(
                    x > 0 && line[x - 1].is_wide_lead(),
                    "continuation at {x} without lead"
                );
            }
        }
    }
}

/// Runs as (x, glyph per cell, whether each cell is erased).
fn runs(frame: &FrameComposer) -> Vec<(usize, Vec<(u32, bool)>)> {
    frame
        .diff()
        .map(|run| {
            let cells = run
                .cells
                .iter()
                .map(|cell| (cell.glyph, cell.flags & StyledCell::ERASED != 0))
                .collect();
            (run.x, cells)
        })
        .collect()
}

#[test]
fn overwriting_right_half_of_cjk_erases_its_lead() {
    let [lead, cont] = wide(CJK);
    let mut frame = committed(&[lead, cont, cell(1)]);
    frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(runs(&frame), [(0, vec![(CJK, true), (7, false)])]);
    frame.commit();
    assert_eq!(frame.diff().count(), 0);
}

#[test]
fn overwriting_left_half_of_emoji_at_row_edge_erases_its_continuation() {
    let [lead, cont] = wide(EMOJI);
    let mut frame = committed(&[cell(1), cell(2), lead, cont]);
    frame.fill(Rect::new(2, 0, 1, 1), cell(7)).unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(runs(&frame), [(2, vec![(7, false), (EMOJI, true)])]);
}

#[test]
fn continuation_only_change_at_row_edge_emits_whole_glyph() {
    let [lead, cont] = wide(EMOJI);
    let mut frame = committed(&[cell(1), cell(2), lead, cont]);
    let recoloured = StyledCell { bg: 5, ..cont };
    frame
        .blit_window(
            Rect::new(0, 0, 4, 1),
            &row(&[cell(1), cell(2), lead, recoloured]),
            Rect::new(0, 0, 4, 1),
        )
        .unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(runs(&frame), [(2, vec![(EMOJI, false), (EMOJI, false)])]);
}

#[test]
fn lead_only_change_at_row_edge_emits_whole_glyph() {
    let [lead, cont] = wide(CJK);
    let mut frame = committed(&[cell(1), lead, cont]);
    let replaced = StyledCell {
        glyph: CJK_OTHER,
        ..lead
    };
    frame
        .blit_window(
            Rect::new(0, 0, 3, 1),
            &row(&[cell(1), replaced, cont]),
            Rect::new(0, 0, 3, 1),
        )
        .unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(runs(&frame), [(1, vec![(CJK_OTHER, false), (CJK, false)])]);
}

#[test]
fn blit_cutting_wide_glyphs_at_both_edges_erases_the_cut_halves() {
    let [cjk_lead, cjk_cont] = wide(CJK);
    let [emoji_lead, emoji_cont] = wide(EMOJI);
    // The window row is `中 a b 🙂`; its middle three cells start on the
    // CJK continuation and end on the emoji lead.
    let window = row(&[cjk_lead, cjk_cont, cell(1), emoji_lead, emoji_cont]);
    let mut frame = committed(&[cell(9); 5]);
    frame
        .blit_window(Rect::new(0, 0, 5, 1), &window, Rect::new(1, 0, 3, 1))
        .unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(
        runs(&frame),
        [(1, vec![(CJK, true), (1, false), (EMOJI, true)])]
    );
}

#[test]
fn blit_next_to_wide_glyphs_erases_orphaned_neighbours() {
    let [cjk_lead, cjk_cont] = wide(CJK);
    let [emoji_lead, emoji_cont] = wide(EMOJI);
    let mut frame = committed(&[cjk_lead, cjk_cont, emoji_lead, emoji_cont]);
    // A two-column window lands on the CJK continuation and emoji lead.
    let window = row(&[cell(3), cell(4)]);
    frame
        .blit_window(Rect::new(1, 0, 2, 1), &window, Rect::new(0, 0, 2, 1))
        .unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(
        runs(&frame),
        [(0, vec![(CJK, true), (3, false), (4, false), (EMOJI, true)])]
    );
}

#[test]
fn wide_lead_in_last_frame_column_is_erased() {
    let [lead, _] = wide(CJK);
    let mut frame = committed(&[cell(1), cell(2)]);
    frame
        .blit_window(Rect::new(1, 0, 1, 1), &row(&[lead]), Rect::new(0, 0, 1, 1))
        .unwrap();
    assert_glyphs_whole(&frame);
    assert_eq!(runs(&frame), [(1, vec![(CJK, true)])]);
}

#[test]
fn discarded_cut_restores_the_whole_glyph() {
    let [lead, cont] = wide(CJK);
    let mut frame = committed(&[lead, cont, cell(1)]);
    frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
    frame.discard_pending();
    assert_glyphs_whole(&frame);
    assert_eq!(frame.diff().count(), 0);
}

#[test]
fn staged_frames_swap_buffers_and_partial_writes_see_the_last_image() {
    let mut window = WindowSurface::new(3, 1).unwrap();
    window
        .cells_mut()
        .copy_from_slice(&[cell(1), cell(2), cell(3)]);
    let mut frame = FrameComposer::new(3, 1, 1).unwrap();
    frame.stage_frame(&mut window).unwrap();
    assert_eq!(frame.diff().count(), 1);
    frame.commit();
    // Same content again: nothing to emit.
    window
        .cells_mut()
        .copy_from_slice(&[cell(1), cell(2), cell(3)]);
    frame.stage_frame(&mut window).unwrap();
    assert_eq!(frame.diff().count(), 0);
    frame.commit();
    // A partial fill after a swapped commit starts from the last image.
    frame.fill(Rect::new(1, 0, 1, 1), cell(9)).unwrap();
    let runs: Vec<_> = frame.diff().collect();
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].x, runs[0].cells), (1, &[cell(9)][..]));
    assert_eq!(frame.row(0), &[cell(1), cell(9), cell(3)]);
    assert_eq!(
        frame.stage_frame(&mut WindowSurface::new(2, 1).unwrap()),
        Err(SurfaceError::InvalidRect)
    );
}
