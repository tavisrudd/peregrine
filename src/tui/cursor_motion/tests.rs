use super::*;
use crate::{
    document::Affinity,
    tui::{canvas::Rect, App, Navigation},
};
use std::path::Path;

fn witness(top: usize, height: usize) -> Witness {
    let path = Path::new("cursor.org");
    let nav = Navigation::new(
        App::new("* H\ntext\n", path, 54, 30),
        None,
        false,
        path.to_owned(),
    );
    let buffer = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let mut witness = nav.app.position_witness(buffer, nav.app.frame_layout());
    witness.body = Rect {
        x: 0,
        y: 0,
        width: 12,
        height,
    };
    witness.top = top;
    witness
}
fn image(witness: &Witness, lines: &[&str]) -> PresentedCells {
    let mut cells = PresentedCells::default();
    cells.begin(
        witness.body.x + witness.body.width,
        witness.body.y + witness.body.height,
    );
    let owner = cells.owner(witness);
    for (row, line) in lines.iter().enumerate() {
        for (column, ch) in line.chars().take(witness.body.width).enumerate() {
            let byte = (witness.top + row) * 100 + column;
            cells.glyph(
                owner,
                witness.body.y + row,
                witness.body.x + column..witness.body.x + column + 1,
                byte,
                byte + 1,
                ch.is_alphanumeric() || ch == '_',
            );
        }
        cells.boundary(
            owner,
            witness.body.y + row,
            witness.body.x + line.chars().count(),
            super::super::cell_map::Hit {
                byte: (witness.top + row) * 100 + line.chars().count(),
                affinity: Affinity::Before,
            },
        );
    }
    cells.completed();
    cells
}
fn state(cells: &PresentedCells, witness: &Witness, row: usize, column: usize) -> CursorState {
    CursorState {
        target: cells.nearest_cell(witness, row, column).unwrap(),
        goal_column: None,
    }
}
fn target(outcome: Outcome) -> (OwnedStop, Option<usize>) {
    match outcome {
        Outcome::Moved { stop, goal } => (stop, goal),
        _ => panic!("expected moved"),
    }
}
fn continuation(outcome: Outcome) -> Continuation {
    match outcome {
        Outcome::NeedRows(continuation) => continuation,
        _ => panic!("expected continuation"),
    }
}
#[test]
fn word_motion_work_per_frame_is_bounded_by_the_viewport() {
    // A word or a separator run spanning thousands of screens: each frame
    // reveals one row edge, and the cells examined in it never exceed a
    // small multiple of the viewport, however many frames have passed.
    let (width, height) = (12usize, 3usize);
    let viewport = width * height;
    for (fill, forward) in [
        ("xxxxxxxxxxxx", true),
        ("xxxxxxxxxxxx", false),
        ("............", true),
        ("............", false),
    ] {
        let command = if forward {
            CursorCommand::ForwardWord
        } else {
            CursorCommand::BackwardWord
        };
        let mut frame = witness(5000, height);
        let mut cells = image(&frame, &[fill, fill, fill]);
        let column = if forward { 2 } else { 9 };
        let current = state(&cells, &frame, 1, column);
        let mut pending: Option<Continuation> = None;
        let (mut most, mut total, mut frames) = (0usize, 0usize, 0usize);
        for _ in 0..4000 {
            EXAMINED.with(|count| count.set(0));
            let outcome = move_cursor(&cells, &frame, &current, command, pending.as_ref());
            let seen = EXAMINED.with(|count| count.get());
            most = most.max(seen);
            total += seen;
            frames += 1;
            pending = Some(continuation(outcome));
            frame.top = if forward {
                frame.top + 1
            } else {
                frame.top - 1
            };
            cells = image(&frame, &[fill, fill, fill]);
        }
        assert!(
            most <= 2 * viewport,
            "{fill} forward={forward}: {most} cells in one frame, viewport {viewport}"
        );
        assert!(total <= frames * 2 * viewport);
        // The scan ends at the first boundary it meets, however far away.
        let end = if fill.starts_with('x') {
            "xxx........."
        } else {
            "...xxx......"
        };
        let rows = if forward {
            [fill, fill, end]
        } else {
            [end, fill, fill]
        };
        let cells = image(&frame, &rows);
        EXAMINED.with(|count| count.set(0));
        let outcome = move_cursor(&cells, &frame, &current, command, pending.as_ref());
        assert!(matches!(outcome, Outcome::Moved { .. }), "{fill} {forward}");
        assert!(EXAMINED.with(|count| count.get()) <= 2 * viewport);
    }
}
fn horizontal_image(witness: &Witness, origin: usize, text: &str) -> PresentedCells {
    let mut cells = PresentedCells::default();
    cells.begin(witness.body.width, witness.body.height);
    let owner = cells.owner(witness);
    for (column, ch) in text
        .chars()
        .skip(origin)
        .take(witness.body.width)
        .enumerate()
    {
        cells.glyph(
            owner,
            0,
            column..column + 1,
            origin + column,
            origin + column + 1,
            ch.is_alphanumeric(),
        );
    }
    // An unrelated following row must never be reached before the clipped
    // suffix of this row has been presented and consumed.
    cells.glyph(owner, 1, 0..1, 100, 101, true);
    cells.completed();
    cells
}

fn horizontal_continuation(outcome: Outcome) -> Continuation {
    match outcome {
        Outcome::NeedColumns(continuation) => continuation,
        _ => panic!("expected a horizontal reveal"),
    }
}

#[test]
fn horizontal_cell_replay_keeps_display_cells_and_precedes_the_next_row() {
    let mut frame = witness(0, 2);
    frame.body.width = 6;
    for (origin, column, forward, delta, expected) in [(0, 5, true, 3, 6), (3, 0, false, -3, 2)] {
        let cells = horizontal_image(&frame, origin, "abcdefghijkl");
        let current = state(&cells, &frame, 0, column);
        let command = if forward {
            CursorCommand::ForwardCell
        } else {
            CursorCommand::BackwardCell
        };
        let pending = horizontal_continuation(move_cursor_with_reveal(
            &cells.keyboard(),
            &frame,
            &current,
            command,
            None,
            &mut |stop, direction| {
                assert_eq!(direction, forward);
                assert_eq!(stop.target.column, column);
                Some(delta)
            },
        ));
        let next_origin = origin.saturating_add_signed(delta);
        let mut next_frame = frame.clone();
        next_frame.layout = frame.layout.wrapping_add(1);
        let cells = horizontal_image(&next_frame, next_origin, "abcdefghijkl");
        let (stop, _) = target(move_cursor_with_reveal(
            &cells.keyboard(),
            &next_frame,
            &current,
            command,
            Some(&pending),
            &mut |_, _| None,
        ));
        assert_eq!(stop.target.row, 0);
        assert_eq!(stop.target.hit.byte, expected);
    }
}

#[test]
fn horizontal_replay_keeps_distinct_cells_of_one_tab() {
    let mut frame = witness(0, 1);
    frame.body.width = 6;
    let mut cells = PresentedCells::default();
    cells.begin(6, 1);
    let owner = cells.owner(&frame);
    cells.glyph(owner, 0, 0..6, 0, 1, false);
    cells.completed();
    let current = state(&cells, &frame, 0, 5);
    let pending = horizontal_continuation(move_cursor_with_reveal(
        &cells.keyboard(),
        &frame,
        &current,
        CursorCommand::ForwardCell,
        None,
        &mut |_, _| Some(3),
    ));
    frame.layout = frame.layout.wrapping_add(1);
    cells.begin(6, 1);
    let owner = cells.owner(&frame);
    cells.glyph(owner, 0, 0..5, 0, 1, false);
    cells.glyph(owner, 0, 5..6, 1, 2, true);
    cells.completed();
    let (stop, _) = target(move_cursor_with_reveal(
        &cells.keyboard(),
        &frame,
        &current,
        CursorCommand::ForwardCell,
        Some(&pending),
        &mut |_, _| None,
    ));
    assert_eq!(stop.target.column, 3);
    assert_eq!(stop.target.hit.byte, 0);
}

#[test]
fn horizontal_word_replay_preserves_scan_phase_in_both_directions() {
    let mut frame = witness(0, 2);
    frame.body.width = 6;
    for (text, origin, column, forward, delta, expected) in [
        ("abcdefgh ij", 0, 1, true, 3, 8),
        ("... abcdefgh", 6, 5, false, -3, 4),
        ("... abcdefgh", 4, 1, false, -3, 4),
    ] {
        let cells = horizontal_image(&frame, origin, text);
        let current = state(&cells, &frame, 0, column);
        let command = if forward {
            CursorCommand::ForwardWord
        } else {
            CursorCommand::BackwardWord
        };
        let mut reveal = |stop: &OwnedStop, direction| {
            assert_eq!(direction, forward);
            (stop.target.column == if forward { 5 } else { 0 }).then_some(delta)
        };
        let pending = horizontal_continuation(move_cursor_with_reveal(
            &cells.keyboard(),
            &frame,
            &current,
            command,
            None,
            &mut reveal,
        ));
        let next_origin = origin.saturating_add_signed(delta);
        let mut next_frame = frame.clone();
        next_frame.layout = frame.layout.wrapping_add(1);
        let cells = horizontal_image(&next_frame, next_origin, text);
        let (stop, _) = target(move_cursor_with_reveal(
            &cells.keyboard(),
            &next_frame,
            &current,
            command,
            Some(&pending),
            &mut |_, _| None,
        ));
        assert_eq!(stop.target.row, 0);
        assert_eq!(stop.target.hit.byte, expected);
        assert!(stop.witness == next_frame);
    }
}

#[test]
fn horizontal_reveal_does_not_allocate() {
    let mut frame = witness(0, 2);
    frame.body.width = 6;
    let cells = horizontal_image(&frame, 0, "abcdefghijkl");
    let current = state(&cells, &frame, 0, 5);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            std::hint::black_box(move_cursor_with_reveal(
                &cells.keyboard(),
                &frame,
                &current,
                CursorCommand::ForwardCell,
                None,
                &mut |_, _| Some(3),
            ));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn warm_visible_movement_does_not_allocate() {
    let witness = witness(0, 3);
    let cells = image(&witness, &["first word", "", "third word"]);
    let current = state(&cells, &witness, 0, 2);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for command in [
            CursorCommand::ForwardCell,
            CursorCommand::BackwardCell,
            CursorCommand::RowStart,
            CursorCommand::RowEnd,
            CursorCommand::NextRow,
            CursorCommand::PreviousRow,
            CursorCommand::ForwardWord,
            CursorCommand::BackwardWord,
        ] {
            std::hint::black_box(move_cursor(&cells, &witness, &current, command, None));
        }
    });
    assert_eq!(allocations, 0);
}
#[test]
fn row_commands_retain_goal_across_short_and_empty_rows() {
    let witness = witness(0, 3);
    let cells = image(&witness, &["abcdefgh", "", "abcdefgh"]);
    let current = state(&cells, &witness, 0, 6);
    let (short, goal) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    assert_eq!(
        (short.target.row, short.target.column, goal),
        (1, 0, Some(6))
    );
    let current = CursorState {
        target: short.target,
        goal_column: goal,
    };
    let (long, goal) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    assert_eq!((long.target.row, long.target.column, goal), (2, 6, Some(6)));
    let current = CursorState {
        target: long.target,
        goal_column: goal,
    };
    let (end, goal) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::RowEnd,
        None,
    ));
    assert_eq!((end.target.column, goal), (8, None));
    let (start, _) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::RowStart,
        None,
    ));
    assert_eq!(start.target.column, 0);
}
#[test]
fn preferred_column_survives_body_origin_changes_and_narrow_reflow() {
    let mut old = witness(0, 1);
    old.body.x = 4;
    old.body.y = 2;
    let cells = image(&old, &["abcdefgh"]);
    let current = state(&cells, &old, 2, 10);
    let pending = continuation(move_cursor(
        &cells,
        &old,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    let mut narrow = old.clone();
    narrow.top = 1;
    narrow.body.x = 9;
    narrow.body.y = 3;
    narrow.body.width = 3;
    let cells = image(&narrow, &["ab"]);
    let (stop, goal) = target(move_cursor(
        &cells,
        &narrow,
        &current,
        CursorCommand::NextRow,
        Some(&pending),
    ));
    assert_eq!(
        (stop.target.column, stop.target.row, goal),
        (11, 3, Some(6))
    );
    let current = CursorState {
        target: stop.target,
        goal_column: goal,
    };
    let pending = continuation(move_cursor(
        &cells,
        &narrow,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    let mut wide = narrow.clone();
    wide.top = 2;
    wide.body.x = 1;
    wide.body.y = 1;
    wide.body.width = 12;
    let cells = image(&wide, &["abcdefgh"]);
    let (stop, goal) = target(move_cursor(
        &cells,
        &wide,
        &current,
        CursorCommand::NextRow,
        Some(&pending),
    ));
    assert_eq!((stop.target.column, stop.target.row, goal), (7, 1, Some(6)));
}
#[test]
fn row_motion_skips_unproved_rows_without_skipping_proved_blank_rows() {
    let witness = witness(0, 4);
    let mut cells = image(&witness, &["abc", "border", "", "abc"]);
    // Masking a row removes its authority; the proved empty next row stays.
    cells.begin(12, 4);
    let owner = cells.owner(&witness);
    cells.glyph(owner, 0, 0..3, 0, 3, true);
    cells.boundary(
        owner,
        2,
        0,
        super::super::cell_map::Hit {
            byte: 200,
            affinity: Affinity::Before,
        },
    );
    cells.glyph(owner, 3, 0..3, 300, 303, true);
    cells.completed();
    let current = state(&cells, &witness, 0, 2);
    let (stop, goal) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    assert_eq!((stop.target.row, stop.target.column, goal), (2, 0, Some(2)));
    let current = state(&cells, &witness, 3, 2);
    let (stop, _) = target(move_cursor(
        &cells,
        &witness,
        &current,
        CursorCommand::PreviousRow,
        None,
    ));
    assert_eq!((stop.target.row, stop.target.column), (2, 0));
}
#[test]
fn visual_words_follow_painted_classification_in_both_directions() {
    let witness = witness(0, 1);
    let cells = image(&witness, &[" α_β xx!"]);
    let first = state(&cells, &witness, 0, 0);
    let (end, goal) = target(move_cursor(
        &cells,
        &witness,
        &first,
        CursorCommand::ForwardWord,
        None,
    ));
    assert_eq!((end.target.column, goal), (4, None));
    let (begin, _) = target(move_cursor(
        &cells,
        &witness,
        &CursorState {
            target: end.target,
            goal_column: None,
        },
        CursorCommand::BackwardWord,
        None,
    ));
    assert_eq!(begin.target.column, 1);
    let last = state(&cells, &witness, 0, 8);
    let (begin, _) = target(move_cursor(
        &cells,
        &witness,
        &last,
        CursorCommand::BackwardWord,
        None,
    ));
    assert_eq!(begin.target.column, 5);
}
#[test]
fn continuations_skip_retained_rows_and_preserve_the_original_word_stop() {
    let old = witness(0, 2);
    let cells = image(&old, &["first", "second"]);
    let current = state(&cells, &old, 1, 6);
    let pending = continuation(move_cursor(
        &cells,
        &old,
        &current,
        CursorCommand::ForwardCell,
        None,
    ));
    let mut new = old.clone();
    new.top = 1;
    let cells = image(&new, &["second", "third"]);
    let (stop, _) = target(move_cursor(
        &cells,
        &new,
        &current,
        CursorCommand::ForwardCell,
        Some(&pending),
    ));
    assert_eq!(
        (stop.witness.top, stop.target.row, stop.target.column),
        (1, 1, 0)
    );

    let old = witness(1, 1);
    let cells = image(&old, &["word "]);
    let current = state(&cells, &old, 0, 4);
    let pending = continuation(move_cursor(
        &cells,
        &old,
        &current,
        CursorCommand::BackwardWord,
        None,
    ));
    let mut new = old.clone();
    new.top = 0;
    let cells = image(&new, &[" "]);
    let (stop, _) = target(move_cursor(
        &cells,
        &new,
        &current,
        CursorCommand::BackwardWord,
        Some(&pending),
    ));
    assert!(stop.witness == old);
    assert_eq!(stop.target.column, 0);
}
#[test]
fn one_row_vertical_continuation_preserves_goal_and_failed_images_reject_motion() {
    let old = witness(0, 1);
    let cells = image(&old, &["abcdefgh"]);
    let current = state(&cells, &old, 0, 6);
    let pending = continuation(move_cursor(
        &cells,
        &old,
        &current,
        CursorCommand::NextRow,
        None,
    ));
    let mut new = old.clone();
    new.top = 1;
    let mut cells = image(&new, &["ab"]);
    let (stop, goal) = target(move_cursor(
        &cells,
        &new,
        &current,
        CursorCommand::NextRow,
        Some(&pending),
    ));
    assert_eq!((stop.target.column, goal), (2, Some(6)));
    cells.failed();
    assert!(matches!(
        move_cursor(
            &cells,
            &new,
            &current,
            CursorCommand::NextRow,
            Some(&pending)
        ),
        Outcome::Unavailable(Unavailable::StalePresentedCells)
    ));
}
