//! Frame orchestration for one shared viewport cursor engine.
use super::{
    cell_map::{Hit, Witness},
    cursor_motion::{self, Continuation, CursorCommand, CursorState, Outcome},
    cursor_visibility,
    frame_state::SessionRuntime,
    keymap::{KeyChord, Resolution},
    motion::{self, CursorWindow, VisualPoint},
    ViewCommand,
};

pub(super) struct Pending {
    pub command: ViewCommand,
    key: Option<KeyChord>,
    owner: Witness,
    anchor: Hit,
    initial: Option<CursorState>,
    continuation: Option<Continuation>,
    refreshed: bool,
    horizontal_reveal: bool,
}

impl Pending {
    pub(super) fn diagnostic(&self) -> serde_json::Value {
        serde_json::json!({
            "command": format!("{:?}", self.command),
            "owner": super::interaction_diagnostics::witness(&self.owner),
            "anchor": {"byte": self.anchor.byte, "affinity": format!("{:?}", self.anchor.affinity)},
            "initial": self.initial.map(|state| serde_json::json!({"byte": state.target.hit.byte, "column": state.target.column, "row": state.target.row, "goal_column": state.goal_column})),
            "continuation": self.continuation.as_ref().map(|continuation| continuation.kind()),
            "refreshed": self.refreshed, "horizontal_reveal": self.horizontal_reveal,
        })
    }
}

fn cursor_command(command: ViewCommand) -> Option<CursorCommand> {
    Some(match command {
        ViewCommand::ForwardChar => CursorCommand::ForwardCell,
        ViewCommand::BackwardChar => CursorCommand::BackwardCell,
        ViewCommand::BeginningOfLine => CursorCommand::RowStart,
        ViewCommand::EndOfLine => CursorCommand::RowEnd,
        ViewCommand::LineDown => CursorCommand::NextRow,
        ViewCommand::LineUp => CursorCommand::PreviousRow,
        ViewCommand::ForwardWord => CursorCommand::ForwardWord,
        ViewCommand::BackwardWord => CursorCommand::BackwardWord,
        _ => return None,
    })
}

/// A command this dispatcher runs; one that waited for a stage replays by name.
fn is_cursor_command(command: ViewCommand) -> bool {
    cursor_command(command).is_some()
}

/// Transfer a landed key-driven wait to the frame's existing replay slots.
/// Retaining the original event lets cursor replay recognize held followers.
pub(super) fn replay_stage_command(runtime: &mut SessionRuntime) {
    if runtime.navigation.staging()
        || !runtime
            .navigation
            .stage_wait
            .is_some_and(|command| command.is_window_command() || is_cursor_command(command))
    {
        return;
    }
    let (command, key) = runtime.navigation.take_stage_wait().unwrap();
    runtime.frame.input.deferred_command = Some(command);
    let permit = is_cursor_command(command)
        .then(|| runtime.frame.input.cursor_publication.take_admitted())
        .flatten();
    if let Some(key) = key {
        let mut event =
            super::interaction_input::InputEvent::synthetic(crossterm::event::Event::Key(key));
        if let Some(permit) = permit {
            event.restore_cursor_publication(permit);
        }
        runtime.frame.input.deferred_event = Some(event);
    } else {
        runtime.frame.input.deferred_event = None;
        if let Some(permit) = permit {
            runtime.frame.input.current_cursor_publication = Some(permit);
        }
    }
}

fn same_owner(a: &Witness, b: &Witness) -> bool {
    a.window == b.window && a.buffer == b.buffer && a.snapshot == b.snapshot
}
fn same_projection(a: &Witness, b: &Witness) -> bool {
    same_owner(a, b)
        && a.layout == b.layout
        && a.folds == b.folds
        && a.scope == b.scope
        && a.body.width == b.body.width
}

pub(super) fn install_stop(view: &mut impl CursorWindow, point: VisualPoint, cell_moved: bool) {
    if !view.cell_point_valid(&point) {
        return;
    }
    // Movement can change a cell within a tab or wide glyph without changing
    // the source byte. It still cancels temporary visibility restoration.
    if let Some(state) = view.visibility_state() {
        state.explicit_motion();
        if cell_moved {
            state.record_cell_motion();
        }
    }
    view.put_cell_point(point);
}

fn install(runtime: &mut SessionRuntime, stop: cursor_motion::OwnedStop, goal: Option<usize>) {
    let point = VisualPoint {
        witness: stop.witness,
        target: stop.target,
        goal_column: goal,
    };
    if let Some(view) = runtime.navigation.source_view.as_mut() {
        install_stop(view, point, true);
    } else {
        install_stop(&mut runtime.navigation.app, point, true);
    }
}

/// Point's content anchor: what a deferred command compares on replay. A
/// frame's visibility reconciliation can swap point between a hidden content
/// anchor and its visible proxy (an unfold given just before the command
/// restores it); that is not movement, so the command still applies.
fn content_anchor(runtime: &mut SessionRuntime, witness: &Witness, hit: Hit) -> Hit {
    let state = if let Some(view) = runtime.navigation.source_view.as_mut() {
        view.visibility_state()
    } else {
        runtime.navigation.app.visibility_state()
    };
    state.map_or(hit, |state| {
        state.content_anchor(&cursor_visibility::CursorOwner::from(witness), hit)
    })
}

pub(super) fn capture_projection(view: &mut impl CursorWindow) {
    if let Some(hit) = view.underlying_point() {
        if let Some(state) = view.visibility_state() {
            state.capture_before_projection(hit);
        }
    }
}

/// Compare the pointer's proved cell with the selected window's accepted point.
/// The canvas supplies the natural cursor cell when no cell preference exists.
pub(super) fn point_changes_cell(
    view: &impl CursorWindow,
    cells: &super::cell_map::PresentedCells,
    point: &VisualPoint,
) -> bool {
    let Some(hit) = view.character_hit() else {
        return true;
    };
    current_cell(&cells.keyboard(), &point.witness, hit, view.visual_point())
        .is_some_and(|previous| previous != point.target)
}

fn current_cell(
    cells: &super::cell_map::KeyboardCells<'_>,
    witness: &Witness,
    hit: Hit,
    visual: Option<&VisualPoint>,
) -> Option<super::cell_map::CellTarget> {
    visual
        .and_then(|point| point.projected(witness, hit))
        .or_else(|| {
            cells
                .accepted_cursor(witness, hit)
                .and_then(|(column, row)| cells.nearest_cell(witness, row, column))
        })
        .or_else(|| cells.cell_for_hit(witness, hit))
}

pub(super) fn pointer_point(
    runtime: &SessionRuntime,
    row: usize,
    column: usize,
) -> Option<VisualPoint> {
    let witness = runtime
        .navigation
        .position_witness(runtime.frame.display.presented)?;
    // Routed input is local to the window; presented cells are frame-wide.
    let origin = runtime.frame.display.presented.rects.total;
    let target = runtime.frame.display.canvas.positions.pointer_cell(
        &witness,
        row + origin.y,
        column + origin.x,
    )?;
    Some(VisualPoint {
        witness,
        target,
        goal_column: None,
    })
}

/// Point has no source (it is on the title row): the stop motion starts from,
/// the nearest proven cell. Forward commands take the first cell at or after
/// the row, backward ones the last at or before it. The stored point is
/// untouched, so a deliberate title-row point survives until motion lands.
pub(super) fn nearest_start(
    view: &impl CursorWindow,
    cells: &super::cell_map::PresentedCells,
    witness: &Witness,
    operation: CursorCommand,
) -> Option<VisualPoint> {
    let row = view.unproven_content_row()?;
    let backward = matches!(
        operation,
        CursorCommand::BackwardCell
            | CursorCommand::PreviousRow
            | CursorCommand::BackwardWord
            | CursorCommand::RowStart
    );
    let screen_row = witness.body.y + row.checked_sub(witness.top)?;
    Some(VisualPoint {
        witness: witness.clone(),
        target: cells.nearest_row_cell(witness, screen_row, backward)?,
        goal_column: None,
    })
}

fn start_from_nearest_cell(
    runtime: &mut SessionRuntime,
    witness: &Witness,
    operation: CursorCommand,
) {
    if runtime.navigation.staging() {
        return;
    }
    let cells = &runtime.frame.display.canvas.positions;
    let Some(point) = nearest_start(&runtime.navigation.app, cells, witness, operation) else {
        return;
    };
    install_stop(&mut runtime.navigation.app, point, true);
}

fn follows(
    keymap: &super::keymap::Keymap,
    event: &crossterm::event::Event,
    chord: KeyChord,
    command: ViewCommand,
) -> bool {
    matches!(event, crossterm::event::Event::Key(key)
        if key.kind != crossterm::event::KeyEventKind::Release
            && KeyChord::from(*key) == chord
            && matches!(keymap.resolve_single(*key), Resolution::Command(next) if next == command))
}

fn finish_horizontal_reveal(runtime: &mut SessionRuntime) {
    if let Some(view) = runtime.navigation.source_view.as_mut() {
        view.horizontal_reveal_finished();
    } else {
        runtime.navigation.app.horizontal_reveal_finished();
    }
}

/// Cancel one owned continuation without deriving a new source position.
/// Reveal the existing point again and let ordinary producer composition prove it.
pub(super) fn cancel_pending(runtime: &mut SessionRuntime) -> bool {
    let Some(pending) = runtime.frame.input.pending_cursor.take() else {
        return false;
    };
    let same = runtime
        .navigation
        .position_witness(runtime.frame.display.presented)
        .is_some_and(|witness| same_owner(&pending.owner, &witness));
    if same {
        if pending.horizontal_reveal {
            finish_horizontal_reveal(runtime);
        }
        if let Some(view) = runtime.navigation.source_view.as_mut() {
            motion::PointMotion::keep_point_visible(view);
        } else {
            motion::PointMotion::keep_point_visible(&mut runtime.navigation.app);
        }
    }
    runtime.frame.input.cancel_deferred(pending.command);
    runtime
        .frame
        .input
        .cancel_typeahead(super::interaction_statistics::Outcome::Cancelled);
    runtime.frame.input.interaction_timing.cancel_pending(
        super::interaction_statistics::Outcome::Cancelled,
        std::time::Instant::now(),
    );
    runtime.frame.input.cursor_publication.cancel_cursor();
    runtime.frame.display.redraw = true;
    true
}

fn move_in(
    view: &mut impl CursorWindow,
    cells: &super::cell_map::KeyboardCells<'_>,
    witness: &Witness,
    state: &CursorState,
    operation: CursorCommand,
    continuation: Option<&Continuation>,
) -> Outcome {
    cursor_motion::move_cursor_in_window(cells, witness, state, operation, continuation, view)
}

pub(super) fn run(
    runtime: &mut SessionRuntime,
    command: ViewCommand,
    key: Option<crossterm::event::KeyEvent>,
) {
    if runtime.frame.input.pending_cursor.is_none() {
        let Some(permit) = runtime.frame.input.current_cursor_publication.take() else {
            return;
        };
        runtime.frame.input.cursor_publication.fresh_input(permit);
        runtime.frame.input.cursor_publication.activate();
    } else {
        // An already-owned continuation uses its original admission. A caller
        // coalescing another physical key must not leave its token available
        // for a later synthetic redispatch.
        runtime.frame.input.current_cursor_publication.take();
    }
    run_projection(runtime, command, key, Projection::Accepted);
}

#[derive(Clone, Copy)]
enum Projection<'a> {
    Accepted,
    Composed(&'a super::window::FrameLayout),
}
impl Projection<'_> {
    fn cells<'a>(
        self,
        cells: &'a super::cell_map::PresentedCells,
    ) -> super::cell_map::KeyboardCells<'a> {
        match self {
            Self::Accepted => cells.keyboard(),
            Self::Composed(_) => cells.staged_keyboard(),
        }
    }
}

/// Continue the original command from producer-proved composition, without a
/// second interactive dispatch or granting any pointer authority.
pub(super) fn resume_composed(
    runtime: &mut SessionRuntime,
    layout: super::window::FrameLayout,
) -> bool {
    if runtime.navigation.staging() || runtime.navigation.window().geometry_pending() {
        return false;
    }
    if let Some(command) = runtime
        .frame
        .input
        .pending_cursor
        .as_ref()
        .map(|pending| pending.command)
    {
        run_projection(runtime, command, None, Projection::Composed(&layout));
    }
    true
}

fn run_projection(
    runtime: &mut SessionRuntime,
    command: ViewCommand,
    key: Option<crossterm::event::KeyEvent>,
    projection: Projection<'_>,
) {
    let Some(operation) = cursor_command(command) else {
        return;
    };
    if runtime.frame.input.pending_cursor.is_none()
        && matches!(command, ViewCommand::LineUp | ViewCommand::LineDown)
        && super::window::companion_command(super::companion_view(&mut runtime.navigation), command)
    {
        runtime.frame.input.pending_cursor = None;
        return;
    }
    if runtime.frame.input.pending_cursor.is_none() && runtime.navigation.staging() {
        // As a fold command given during a stage, a fresh motion waits for
        // the stage to land and then runs on the whole view; the input after
        // it waits behind it. A staged preview proves no point to move from.
        runtime.navigation.wait_for_stage(command, key);
        return;
    }
    let key = runtime.frame.input.pending_cursor.as_ref().and_then(|pending| pending.key)
        .or_else(|| key.filter(|key| key.code != crossterm::event::KeyCode::Null)
            .filter(|key| matches!(command, ViewCommand::LineUp | ViewCommand::LineDown)
                && matches!(runtime.frame.input.keymap.resolve_single(*key), Resolution::Command(next) if next == command))
            .map(KeyChord::from));
    runtime.navigation.refresh_buffer_state();
    let Some(witness) = runtime.navigation.position_witness(match projection {
        Projection::Accepted => runtime.frame.display.presented,
        Projection::Composed(layout) => *layout,
    }) else {
        runtime.frame.input.pending_cursor = None;
        return;
    };
    let hit = runtime.navigation.source_view.as_ref().map_or_else(
        || runtime.navigation.app.character_hit(),
        |view| view.character_hit(),
    );
    let Some(hit) = hit else {
        if runtime
            .frame
            .input
            .pending_cursor
            .as_ref()
            .is_some_and(|pending| {
                pending.horizontal_reveal && same_owner(&pending.owner, &witness)
            })
        {
            finish_horizontal_reveal(runtime);
        }
        runtime.frame.input.pending_cursor = None;
        start_from_nearest_cell(runtime, &witness, operation);
        return;
    };
    let anchor = content_anchor(runtime, &witness, hit);
    let mut pending = runtime.frame.input.pending_cursor.take();
    if pending.as_ref().is_some_and(|pending| {
        pending.command != command
            || !same_owner(&pending.owner, &witness)
            || pending.anchor != anchor
    }) {
        // A replay belongs to its original owner. Never reinterpret it as a
        // fresh command after a buffer replacement or focus change.
        if pending.as_ref().is_some_and(|pending| {
            pending.horizontal_reveal && same_owner(&pending.owner, &witness)
        }) {
            finish_horizontal_reveal(runtime);
        }
        return;
    }
    if let Some(pending) = pending.as_mut() {
        let deliberate_pan = pending.horizontal_reveal
            && same_owner(&pending.owner, &witness)
            && pending.owner.body == witness.body
            && pending.owner.top == witness.top
            && pending.owner.folds == witness.folds
            && pending.owner.scope == witness.scope;
        if !same_projection(&pending.owner, &witness) && !deliberate_pan {
            if pending.horizontal_reveal {
                finish_horizontal_reveal(runtime);
                pending.horizontal_reveal = false;
            }
            pending.continuation = None;
            pending.refreshed = false;
        }
    }
    if runtime.navigation.staging() {
        runtime.frame.input.pending_cursor = Some(pending.unwrap_or(Pending {
            command,
            key,
            owner: witness,
            anchor,
            initial: None,
            continuation: None,
            refreshed: false,
            horizontal_reveal: false,
        }));
        return;
    }
    let visual = runtime.navigation.source_view.as_ref().map_or_else(
        || runtime.navigation.app.visual_point(),
        |view| view.visual_point(),
    );
    let cells = projection.cells(&runtime.frame.display.canvas.positions);
    let target = current_cell(&cells, &witness, hit, visual);
    let initial = target.map(|target| CursorState {
        target,
        goal_column: visual
            .filter(|point| point.target.hit == hit)
            .and_then(|point| point.goal_column),
    });
    let state = initial.or_else(|| {
        pending
            .as_ref()
            .filter(|pending| pending.continuation.is_some())
            .and_then(|pending| pending.initial)
    });
    // An unproved source anchor may have a producer-proven visible proxy only
    // after the next frame. Refresh once, never interpret arbitrary source bytes.
    if !cells.current(&witness) || state.is_none() {
        if state.is_none() {
            // Reflow or wheel scrolling can leave point above or below the
            // painted viewport. Reveal that existing origin without moving it,
            // then let private composition prove the original command's start.
            let reveal = |view: &mut dyn motion::PointMotion| {
                let rows = view.window_rows();
                let top = rows.top.max(0) as usize;
                if rows.point < top || rows.point >= top.saturating_add(rows.height.max(1)) {
                    view.keep_point_visible();
                }
            };
            if let Some(view) = runtime.navigation.source_view.as_mut() {
                reveal(view);
            } else {
                reveal(&mut runtime.navigation.app);
            }
        }
        if pending.as_ref().is_some_and(|pending| pending.refreshed) && cells.current(&witness) {
            if pending
                .as_ref()
                .is_some_and(|pending| pending.horizontal_reveal)
            {
                finish_horizontal_reveal(runtime);
            }
            super::interaction_diagnostics::reject(
                runtime,
                command,
                super::interaction_diagnostics::Reason::PointUnprovedAfterRefresh,
                "Cursor movement is unavailable for this content.",
                pending.as_ref().map(Pending::diagnostic),
            );
            return;
        }
        runtime.frame.input.pending_cursor = Some(Pending {
            command,
            key,
            owner: witness,
            anchor,
            initial: state,
            horizontal_reveal: pending
                .as_ref()
                .is_some_and(|pending| pending.horizontal_reveal),
            continuation: pending.and_then(|pending| pending.continuation),
            refreshed: true,
        });
        return;
    }
    let mut state = state.unwrap();
    let mut horizontal_active = pending
        .as_ref()
        .is_some_and(|pending| pending.horizontal_reveal);
    loop {
        let cells = projection.cells(&runtime.frame.display.canvas.positions);
        let continuation = pending
            .as_ref()
            .and_then(|pending| pending.continuation.as_ref());
        // Choose the window adapter once, outside the engine's bounded scan.
        let outcome = if let Some(view) = runtime.navigation.source_view.as_mut() {
            move_in(view, &cells, &witness, &state, operation, continuation)
        } else {
            move_in(
                &mut runtime.navigation.app,
                &cells,
                &witness,
                &state,
                operation,
                continuation,
            )
        };
        match outcome {
            Outcome::Moved { stop, goal } => {
                state = CursorState {
                    target: stop.target,
                    goal_column: goal,
                };
                install(runtime, stop, goal);
                if horizontal_active {
                    finish_horizontal_reveal(runtime);
                    horizontal_active = false;
                }
                pending = None;
                let next = key.is_some_and(|key| {
                    runtime.frame.input.typeahead.front().is_some_and(|event| {
                        follows(&runtime.frame.input.keymap, &event.event, key, command)
                    })
                });
                if next {
                    let event = runtime.frame.input.typeahead.pop_front().unwrap();
                    super::interaction_context::input_context(&event, &runtime.frame.input.keymap);
                    super::interaction_context::input_command(&event, command);
                    runtime
                        .frame
                        .input
                        .interaction_timing
                        .absorb(event, std::time::Instant::now());
                    continue;
                }
            }
            Outcome::NeedColumns(continuation) => {
                let anchor = content_anchor(runtime, &witness, state.target.hit);
                runtime.frame.input.pending_cursor = Some(Pending {
                    command,
                    key,
                    owner: witness,
                    anchor,
                    initial: Some(state),
                    continuation: Some(continuation),
                    refreshed: true,
                    horizontal_reveal: true,
                });
            }
            Outcome::NeedRows(continuation) => {
                let forward = continuation.forward();
                let followers = key.map_or(0, |key| {
                    runtime
                        .frame
                        .input
                        .typeahead
                        .iter()
                        .take(witness.body.height.saturating_sub(1))
                        .take_while(|event| {
                            follows(&runtime.frame.input.keymap, &event.event, key, command)
                        })
                        .count()
                });
                let revealed = if let Some(view) = runtime.navigation.source_view.as_mut() {
                    motion::reveal_cell_edge(view, forward, 1 + followers)
                } else {
                    motion::reveal_cell_edge(&mut runtime.navigation.app, forward, 1 + followers)
                };
                if revealed {
                    let anchor = content_anchor(runtime, &witness, state.target.hit);
                    runtime.frame.input.pending_cursor = Some(Pending {
                        command,
                        key,
                        owner: witness,
                        anchor,
                        initial: Some(state),
                        continuation: Some(continuation),
                        refreshed: true,
                        horizontal_reveal: horizontal_active,
                    });
                } else if let Some(stop) = continuation.boundary_stop() {
                    let same_cell = stop.target.hit == state.target.hit
                        && stop.witness.top + stop.target.row - stop.witness.body.y
                            == witness.top + state.target.row - witness.body.y
                        && stop.target.column - stop.witness.body.x
                            == state.target.column - witness.body.x;
                    if !same_cell {
                        install(runtime, stop.clone(), None);
                    }
                }
            }
            Outcome::AtBoundary => {
                runtime
                    .frame
                    .input
                    .interaction_timing
                    .no_change_foreground(std::time::Instant::now());
                // Canonicalize the accepted cell without treating a boundary
                // no-op as movement or discarding a parked content anchor.
                let point = VisualPoint {
                    witness,
                    target: state.target,
                    goal_column: if matches!(
                        operation,
                        CursorCommand::NextRow | CursorCommand::PreviousRow
                    ) {
                        state.goal_column
                    } else {
                        None
                    },
                };
                if let Some(view) = runtime.navigation.source_view.as_mut() {
                    view.put_cell_point(point);
                } else {
                    runtime.navigation.app.put_cell_point(point);
                }
            }
            Outcome::Unavailable(reason) => {
                super::interaction_diagnostics::reject(
                    runtime,
                    command,
                    super::interaction_diagnostics::Reason::Cursor(reason),
                    "Cursor movement is unavailable for this content.",
                    pending.as_ref().map(Pending::diagnostic),
                );
            }
        }
        if horizontal_active && runtime.frame.input.pending_cursor.is_none() {
            finish_horizontal_reveal(runtime);
        }
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_trace::{Context, EventId, Record};
    use crate::tui::interaction_input::{InputEvent, Stamp};
    use crate::tui::interaction_statistics::Kind;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn executed_cursor_follower_keeps_its_resolved_name_and_original_observation() {
        let mut keymap = super::super::keymap::Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        let key = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        let follower = InputEvent::with_stamp(
            Event::Key(key),
            Some(Stamp {
                id: 42,
                kind: Kind::Key,
                started: std::time::Instant::now(),
            }),
        );
        let outer = Context::root(EventId(41));
        let _scope = crate::event_trace::context_guard(outer);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(follows(
                    &keymap,
                    &follower.event,
                    KeyChord::from(key),
                    ViewCommand::LineDown
                ));
                assert!(matches!(
                    super::super::interaction_context::input_command_record(&follower, ViewCommand::LineDown),
                    Some(Record::Command { context, name: "next-line", .. })
                        if context.event_id == EventId(42)
                ));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(crate::event_trace::current(), Some(outer));
        assert_eq!(follower.stamp.as_ref().unwrap().id, 42);
        keymap
            .bind_kbd_in(
                super::super::keymap::Scope::Override,
                "<down>",
                ViewCommand::BackwardChar,
            )
            .unwrap();
        assert!(!follows(
            &keymap,
            &follower.event,
            KeyChord::from(key),
            ViewCommand::LineDown
        ));
    }
}
