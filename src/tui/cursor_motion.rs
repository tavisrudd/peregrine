//! Cursor commands over producer-proved viewport cells. Fresh commands use
//! accepted cells; owned continuations may use a private composed image.
#[cfg(test)]
use super::cell_map::PresentedCells;
use super::cell_map::{CellTarget, KeyboardCells, Witness};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CursorCommand {
    ForwardCell,
    BackwardCell,
    RowStart,
    RowEnd,
    NextRow,
    PreviousRow,
    ForwardWord,
    BackwardWord,
}

#[derive(Clone)]
pub(super) struct OwnedStop {
    pub witness: Witness,
    pub target: CellTarget,
    // Signed so a one-cell slice can reveal its neighbor even when the
    // previous stop falls just outside the new viewport.
    relative_column: isize,
}

#[derive(Clone, Copy)]
pub(super) struct CursorState {
    pub target: CellTarget,
    /// Preferred terminal column relative to the contents body's origin.
    pub goal_column: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WordPhase {
    SkipSeparators,
    SkipWord,
}

#[derive(Clone)]
pub(super) enum Continuation {
    Cell {
        forward: bool,
        last: OwnedStop,
    },
    Row {
        forward: bool,
        goal_column: usize,
        row: usize,
    },
    RowEdge {
        end: bool,
        row: usize,
    },
    Word {
        forward: bool,
        phase: WordPhase,
        last: OwnedStop,
    },
}

impl Continuation {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Cell { .. } => "cell",
            Self::Row { .. } => "row",
            Self::RowEdge { .. } => "row_edge",
            Self::Word { .. } => "word",
        }
    }

    pub fn forward(&self) -> bool {
        match self {
            Self::RowEdge { end, .. } => *end,
            Self::Cell { forward, .. } | Self::Row { forward, .. } | Self::Word { forward, .. } => {
                *forward
            }
        }
    }
    /// A word reaching the document edge lands at its last proved stop.
    pub fn boundary_stop(&self) -> Option<&OwnedStop> {
        match self {
            Self::Word { last, .. } => Some(last),
            _ => None,
        }
    }
}

/// A rejected command preserves its cause before the UI chooses an echo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Unavailable {
    StalePresentedCells,
    UnprovedStartingCell,
    UnprovedRowEdge,
    ContinuationOutsideViewport,
    UnprovedWordCell,
}

pub(super) enum Outcome {
    Moved {
        stop: OwnedStop,
        goal: Option<usize>,
    },
    NeedRows(Continuation),
    NeedColumns(Continuation),
    AtBoundary,
    Unavailable(Unavailable),
}

// Cells the word and resume loops examine, counted so a test can prove the
// work per frame depends on the viewport, never on the word or the file.
#[cfg(test)]
thread_local! {
    static EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
fn examined_cell() {
    EXAMINED.with(|count| count.set(count.get() + 1));
}
#[cfg(not(test))]
#[inline(always)]
fn examined_cell() {}

fn placed(witness: &Witness, target: CellTarget) -> OwnedStop {
    OwnedStop {
        witness: witness.clone(),
        target,
        relative_column: target.column.saturating_sub(witness.body.x) as isize,
    }
}
fn moved(stop: OwnedStop, goal: Option<usize>) -> Outcome {
    Outcome::Moved { stop, goal }
}

/// Run one command against an authoritative viewport. `state` must identify
/// the current painted point; a continuation instead enters at the newly
/// revealed viewport edge, while retaining its previous source owner.
#[cfg(test)]
pub(super) fn move_cursor(
    cells: &PresentedCells,
    witness: &Witness,
    state: &CursorState,
    command: CursorCommand,
    continuation: Option<&Continuation>,
) -> Outcome {
    move_cursor_with_reveal(
        &cells.keyboard(),
        witness,
        state,
        command,
        continuation,
        &mut |_, _| None,
    )
}

/// Run the shared cell engine, then let a clipped window reveal an exact line
/// edge before accepting its displayed-row result. No unpresented source byte
/// becomes a stop: a requested reveal replays against the next complete image.
pub(super) fn move_cursor_in_window(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    state: &CursorState,
    command: CursorCommand,
    continuation: Option<&Continuation>,
    view: &mut impl super::motion::CursorWindow,
) -> Outcome {
    let outcome = move_cursor_with_reveal(
        cells,
        witness,
        state,
        command,
        continuation,
        &mut |stop, forward| view.reveal_horizontal_neighbor(stop, forward),
    );
    if continuation.is_none()
        && matches!(command, CursorCommand::RowStart | CursorCommand::RowEnd)
        && matches!(outcome, Outcome::Moved { .. } | Outcome::AtBoundary)
    {
        let end = command == CursorCommand::RowEnd;
        if view.reveal_horizontal_row_edge(&placed(witness, state.target), end) {
            return Outcome::NeedColumns(Continuation::RowEdge {
                end,
                row: global_row(witness, state.target),
            });
        }
    }
    outcome
}

/// A window may reveal an adjacent horizontal slice without granting source
/// authority. The next successfully presented image proves the next stop.
pub(super) fn move_cursor_with_reveal(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    state: &CursorState,
    command: CursorCommand,
    continuation: Option<&Continuation>,
    reveal: &mut impl FnMut(&OwnedStop, bool) -> Option<isize>,
) -> Outcome {
    if !cells.current(witness) {
        return Outcome::Unavailable(Unavailable::StalePresentedCells);
    }
    if let Some(continuation) = continuation {
        return resume(cells, witness, continuation, reveal);
    }
    if cells
        .cell_word(witness, (state.target.column, state.target.row))
        .is_none()
    {
        return Outcome::Unavailable(Unavailable::UnprovedStartingCell);
    }
    match command {
        CursorCommand::ForwardCell | CursorCommand::BackwardCell => {
            let forward = command == CursorCommand::ForwardCell;
            let last = placed(witness, state.target);
            if let Some(delta) = reveal(&last, forward).filter(|delta| *delta != 0) {
                return columns(Continuation::Cell { forward, last }, delta);
            }
            cells
                .next_cell(witness, (state.target.column, state.target.row), forward)
                .map_or(
                    Outcome::NeedRows(Continuation::Cell {
                        forward,
                        last: placed(witness, state.target),
                    }),
                    |target| moved(placed(witness, target), None),
                )
        }
        CursorCommand::RowStart | CursorCommand::RowEnd => cells
            .row_edge(witness, state.target.row, command == CursorCommand::RowEnd)
            .map_or(
                Outcome::Unavailable(Unavailable::UnprovedRowEdge),
                |target| {
                    if target == state.target {
                        Outcome::AtBoundary
                    } else {
                        moved(placed(witness, target), None)
                    }
                },
            ),
        CursorCommand::NextRow | CursorCommand::PreviousRow => {
            let forward = command == CursorCommand::NextRow;
            let goal_column = state
                .goal_column
                .unwrap_or_else(|| state.target.column.saturating_sub(witness.body.x));
            let row = if forward {
                global_row(witness, state.target).checked_add(1)
            } else {
                global_row(witness, state.target).checked_sub(1)
            };
            row.map_or(Outcome::AtBoundary, |row| {
                row_motion(cells, witness, row, forward, goal_column)
            })
        }
        CursorCommand::ForwardWord | CursorCommand::BackwardWord => {
            let forward = command == CursorCommand::ForwardWord;
            word(
                cells,
                witness,
                placed(witness, state.target),
                forward,
                WordPhase::SkipSeparators,
                false,
                reveal,
            )
        }
    }
}

fn global_row(witness: &Witness, target: CellTarget) -> usize {
    witness
        .top
        .saturating_add(target.row.saturating_sub(witness.body.y))
}

fn next_after(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    last: &OwnedStop,
    forward: bool,
) -> Option<CellTarget> {
    let origin = (global_row(&last.witness, last.target), last.relative_column);
    let mut target = cells.edge_cell(witness, forward)?;
    loop {
        examined_cell();
        let at = (
            global_row(witness, target),
            target.column.saturating_sub(witness.body.x) as isize,
        );
        if (forward && at > origin) || (!forward && at < origin) {
            return Some(target);
        }
        target = cells.next_cell(witness, (target.column, target.row), forward)?;
    }
}

fn row_motion(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    mut row: usize,
    forward: bool,
    goal_column: usize,
) -> Outcome {
    let end = witness.top.saturating_add(witness.body.height);
    while row >= witness.top && row < end {
        let screen = witness.body.y.saturating_add(row - witness.top);
        if let Some(target) =
            cells.nearest_cell(witness, screen, witness.body.x.saturating_add(goal_column))
        {
            return moved(placed(witness, target), Some(goal_column));
        }
        let Some(next) = (if forward {
            row.checked_add(1)
        } else {
            row.checked_sub(1)
        }) else {
            return Outcome::AtBoundary;
        };
        row = next;
    }
    Outcome::NeedRows(Continuation::Row {
        forward,
        goal_column,
        row,
    })
}

fn columns(mut continuation: Continuation, delta: isize) -> Outcome {
    let last = match &mut continuation {
        Continuation::Cell { last, .. } | Continuation::Word { last, .. } => last,
        Continuation::Row { .. } | Continuation::RowEdge { .. } => {
            unreachable!("row motion never requests column rebasing")
        }
    };
    // Rebase by cells rather than source bytes, so separate cells in a tab
    // remain separate. A narrow slice may leave the old stop outside it.
    last.relative_column = last.relative_column.saturating_sub(delta);
    last.target.column = last
        .witness
        .body
        .x
        .saturating_add_signed(last.relative_column);
    Outcome::NeedColumns(continuation)
}

fn resume(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    continuation: &Continuation,
    reveal: &mut impl FnMut(&OwnedStop, bool) -> Option<isize>,
) -> Outcome {
    match continuation {
        Continuation::Cell { forward, last } => next_after(cells, witness, last, *forward)
            .map_or_else(
                || Outcome::NeedRows(continuation.clone()),
                |target| moved(placed(witness, target), None),
            ),
        Continuation::RowEdge { end, row } => {
            let Some(relative) = row
                .checked_sub(witness.top)
                .filter(|row| *row < witness.body.height)
            else {
                return Outcome::Unavailable(Unavailable::ContinuationOutsideViewport);
            };
            cells
                .row_edge(witness, witness.body.y + relative, *end)
                .map_or(
                    Outcome::Unavailable(Unavailable::UnprovedRowEdge),
                    |target| moved(placed(witness, target), None),
                )
        }
        Continuation::Row {
            goal_column,
            row,
            forward,
        } => row_motion(cells, witness, *row, *forward, *goal_column),

        Continuation::Word {
            forward,
            phase,
            last,
        } => {
            let Some(target) = next_after(cells, witness, last, *forward) else {
                return Outcome::NeedRows(continuation.clone());
            };
            if !forward
                && *phase == WordPhase::SkipWord
                && cells.cell_word(witness, (target.column, target.row)) == Some(false)
            {
                // The last word cell may come from a deliberately shifted
                // slice. Accept it under the new witness only when this image
                // proves the same source hit at its rebased display cell.
                let stop = cells
                    .nearest_cell(witness, last.target.row, last.target.column)
                    .filter(|target| {
                        last.relative_column >= 0
                            && (last.relative_column as usize) < witness.body.width
                            && *target == last.target
                    })
                    .map_or_else(|| last.clone(), |target| placed(witness, target));
                return moved(stop, None);
            }
            word(
                cells,
                witness,
                placed(witness, target),
                *forward,
                *phase,
                true,
                reveal,
            )
        }
    }
}

fn word(
    cells: &KeyboardCells<'_>,
    witness: &Witness,
    mut current: OwnedStop,
    forward: bool,
    mut phase: WordPhase,
    resumed: bool,
    reveal: &mut impl FnMut(&OwnedStop, bool) -> Option<isize>,
) -> Outcome {
    // Backward-word examines the cell before point. On continuation the edge
    // itself is that previously unexamined cell.
    let mut examine_current = forward || resumed;
    loop {
        examined_cell();
        let candidate = if examine_current {
            Some(current.target)
        } else {
            if let Some(delta) = reveal(&current, false).filter(|delta| *delta != 0) {
                return columns(
                    Continuation::Word {
                        forward,
                        phase,
                        last: current,
                    },
                    delta,
                );
            }
            cells.next_cell(witness, (current.target.column, current.target.row), false)
        };
        let Some(candidate) = candidate else {
            return Outcome::NeedRows(Continuation::Word {
                forward,
                phase,
                last: current,
            });
        };
        let Some(is_word) = cells.cell_word(witness, (candidate.column, candidate.row)) else {
            return Outcome::Unavailable(Unavailable::UnprovedWordCell);
        };
        if phase == WordPhase::SkipSeparators && is_word {
            phase = WordPhase::SkipWord;
        } else if phase == WordPhase::SkipWord && !is_word {
            return moved(
                if forward {
                    placed(witness, candidate)
                } else {
                    current
                },
                None,
            );
        }
        current = placed(witness, candidate);
        if forward {
            if let Some(delta) = reveal(&current, true).filter(|delta| *delta != 0) {
                return columns(
                    Continuation::Word {
                        forward,
                        phase,
                        last: current,
                    },
                    delta,
                );
            }
            let Some(next) = cells.next_cell(witness, (candidate.column, candidate.row), true)
            else {
                return Outcome::NeedRows(Continuation::Word {
                    forward,
                    phase,
                    last: current,
                });
            };
            current = placed(witness, next);
        }
        examine_current = forward;
    }
}

#[cfg(test)]
mod tests {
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
        for (origin, column, forward, delta, expected) in [(0, 5, true, 3, 6), (3, 0, false, -3, 2)]
        {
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
}
