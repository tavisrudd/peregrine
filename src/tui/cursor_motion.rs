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
    // A proved row-end boundary can belong to the following wrapped row.
    // Skip cells the window cannot install, while keeping the last accepted
    // stop as the anchor if the next candidate needs another viewport.
    let outcome = if matches!(
        command,
        CursorCommand::ForwardCell | CursorCommand::BackwardCell
    ) {
        let forward = command == CursorCommand::ForwardCell;
        let mut outcome = outcome;
        while let Outcome::Moved { stop, .. } = &outcome {
            if !cells.is_boundary(stop.target.row, stop.target.column) {
                break;
            }
            let point = super::motion::VisualPoint {
                witness: stop.witness.clone(),
                target: stop.target,
                goal_column: None,
            };
            if view.cell_point_valid(&point) {
                break;
            }
            let anchor = match continuation {
                Some(Continuation::Cell { last, .. }) => last.clone(),
                _ => placed(witness, state.target),
            };
            outcome = cells
                .next_cell(witness, (stop.target.column, stop.target.row), forward)
                .map_or_else(
                    || {
                        Outcome::NeedRows(Continuation::Cell {
                            forward,
                            last: anchor.clone(),
                        })
                    },
                    |target| moved(placed(witness, target), None),
                );
        }
        outcome
    } else {
        outcome
    };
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
mod tests;
