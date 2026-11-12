//! Bounded rejection evidence captured before an interaction's owner changes.
use super::{
    cell_map::{Snapshot, Witness},
    cursor_motion::Unavailable,
    frame_state::SessionRuntime,
    motion::{CursorWindow, PointMotion},
    ViewCommand,
};
use crate::command_name::NameDisplay;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    Cursor(Unavailable),
    PointUnprovedAfterRefresh,
    StoreLink(&'static str),
    Command(CommandRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommandRefusal {
    UnmetInteractiveRequirement,
    CrossSessionReference,
    UnsupportedGuestBody,
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Report {
    pub command: String,
    pub reason: Reason,
    pub message: String,
    pub file: PathBuf,
    pub mode: String,
    pub terminal: Terminal,
    pub context: Value,
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Terminal {
    pub width: usize,
    pub height: usize,
}

/// Small owner-supplied facts; diagnostics never borrow a mode's internal state.
#[derive(Debug, Serialize)]
pub(super) struct PointValidity {
    pub stored: bool,
    pub snapshot_matches: bool,
    pub in_projected_row: bool,
    pub physical_origin: bool,
}

pub(super) fn witness(value: &Witness) -> Value {
    let snapshot = match value.snapshot {
        Snapshot::Prepared(_) => "prepared",
        Snapshot::Literal { .. } => "literal",
    };
    json!({
        "window": format!("{:?}", value.window),
        "buffer": format!("{:?}", value.buffer),
        "snapshot_kind": snapshot,
        "body": {"x": value.body.x, "y": value.body.y, "width": value.body.width, "height": value.body.height},
        "top": value.top, "layout": value.layout, "folds": value.folds, "scope": value.scope,
    })
}

fn view_context(view: &(impl CursorWindow + PointMotion)) -> Value {
    let rows = view.window_rows();
    let visual = view.visual_point().map(|point| json!({
        "owner": witness(&point.witness),
        "byte": point.target.hit.byte, "affinity": format!("{:?}", point.target.hit.affinity),
        "column": point.target.column, "row": point.target.row, "goal_column": point.goal_column,
    }));
    json!({
        "point": view.character_hit().map(|hit| json!({"byte": hit.byte, "affinity": format!("{:?}", hit.affinity)})),
        "underlying_point": view.underlying_point().map(|hit| json!({"byte": hit.byte, "affinity": format!("{:?}", hit.affinity)})),
        "visual_point": visual,
        "rows": {"point": rows.point, "top": rows.top, "start": rows.start, "end": rows.end, "height": rows.height},
        "unproven_content_row": view.unproven_content_row(),
        "validity": view.point_validity(),
    })
}

impl Report {
    pub(super) fn capture(
        runtime: &SessionRuntime,
        command: ViewCommand,
        reason: Reason,
        message: &str,
        pending: Option<Value>,
    ) -> Self {
        let nav = &runtime.navigation;
        let current = nav.position_witness(runtime.frame.display.presented);
        let cells = &runtime.frame.display.canvas.positions;
        let accepted = current
            .as_ref()
            .and_then(|owner| cells.diagnostic_owner(owner));
        let projection = current.as_ref().map(|owner| {
            json!({
                "current": witness(owner),
                "accepted": accepted.map(witness),
                "accepted_current": cells.current(owner),
                "same_snapshot": accepted.map(|old| old.snapshot == owner.snapshot),
                "same_buffer": accepted.map(|old| old.buffer == owner.buffer),
                "same_layout": accepted.map(|old| old.layout == owner.layout),
                "same_folds": accepted.map(|old| old.folds == owner.folds),
                "same_scope": accepted.map(|old| old.scope == owner.scope),
                "same_body": accepted.map(|old| old.body == owner.body),
                "same_top": accepted.map(|old| old.top == owner.top),
            "first_proved_stop": cells.nearest_row_cell(owner, owner.body.y, false).map(|target| json!({"byte": target.hit.byte, "column": target.column, "row": target.row, "affinity": format!("{:?}", target.hit.affinity)})),
            })
        });
        let view = nav
            .source_view
            .as_ref()
            .map_or_else(|| view_context(&nav.app), view_context);
        Self {
            command: command.identity().render(NameDisplay::Qualified),
            reason,
            message: message.to_owned(),
            file: nav.current_path.clone(),
            mode: nav.major_mode().name.render(NameDisplay::Qualified),
            terminal: Terminal {
                width: runtime.frame.display.surface.width,
                height: runtime.frame.display.surface.height,
            },
            context: json!({
                "frame": format!("{:?}", runtime.frame.selection.id()),
                "selected_window": format!("{:?}", nav.selected_window_ref()),
                "displayed_runtime": format!("{:?}", nav.displayed_identity.as_ref().and_then(super::buffer_store::ProviderIdentity::runtime)),
                "view": view, "projection": projection, "pending": pending,
                "staging": nav.staging(), "overlay": !runtime.frame.input.overlay.is_none(),
                "typeahead": runtime.frame.input.typeahead.len(),
                "source_view": nav.source_view.is_some(),
            }),
        }
    }
}

/// Record once per rejection, retaining evidence even when the echo text repeats.
pub(super) fn reject(
    runtime: &mut SessionRuntime,
    command: ViewCommand,
    reason: Reason,
    message: &str,
    pending: Option<Value>,
) {
    let report = Report::capture(runtime, command, reason, message, pending);
    runtime.messages.push_rejection(report);
    runtime.navigation.echo(message.to_owned());
    runtime.messages.mark_echo_logged(message);
}
