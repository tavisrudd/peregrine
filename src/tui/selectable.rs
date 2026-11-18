//! `core/selection-dwim`: select or unselect what is selectable at point, in
//! the session's selections ([`super::selection::SelectionSession`]).
//!
//! The selected window answers what is at point through [`Selectable`]: a
//! listing its focused row's own target, a document or source buffer point's
//! exact position in its file, the tree its selected heading's or symbol's
//! line. The command written once here refuses what has no physical,
//! unrevised file behind it, captures the selection's facts and toggles it.

use super::App;
use super::selection::{Captured, SelectionSession};
use crate::mode::ModeCapabilities as _;
use crate::position::LiteralPosition;
use crate::selection::Candidate;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The longest context kept with a selection, in bytes.
const CONTEXT_BYTES: usize = 240;

/// What point selects.
pub(super) enum AtPoint {
    /// A listing row's own target, with the facts its listing captured.
    Row(Arc<Candidate>, Captured),
    /// An exact position in the file the buffer shows.
    Position(Position),
}

/// An exact position and the outline around it.
pub(super) struct Position {
    /// The spelling the window visits the file by.
    pub path: PathBuf,
    pub position: LiteralPosition,
    /// The Org outline path or the source symbol path, outermost first.
    pub outline_path: Vec<String>,
    /// The `ID` of the nearest enclosing Org entry that has one.
    pub entry_id: Option<String>,
}

/// Why nothing at point can be selected.
pub(super) const NOTHING_HERE: &str = "Nothing here can be selected";
const NO_FILE: &str = "This buffer has no file to select from";

/// What a window offers to the session's selections at point. A view
/// answers only where point is; [`select_at_point`] does the rest.
pub(super) trait Selectable {
    /// The selection at point in a window that visits `path` at `revision`,
    /// or why there is none.
    fn selectable(&self, _path: &Path, _revision: Option<&str>) -> Result<AtPoint, &'static str> {
        Err(NOTHING_HERE)
    }
    /// What an accepting exit with nothing selected returns from this
    /// window ([`super::session_result`]): a listing its focused row, a
    /// buffer the file it shows. `None` offers nothing.
    fn implicit_exit_target(&self) -> Option<ExitTarget<'_>> {
        None
    }
}

/// A window's answer to [`Selectable::implicit_exit_target`].
pub(super) enum ExitTarget<'a> {
    /// A listing row's own target, as `core/selection-dwim` selects it.
    Row(Arc<Candidate>, Captured),
    /// The file a buffer visits, with the text it shows; the exit takes it
    /// only when that text is the file's own unrevised bytes on disk.
    File(&'a crate::resource::ResourceData),
}

/// Whether a buffer in `mode` that visits `path` has no file to select
/// from: a special buffer (`*log*`, `*help*`, `*selections*`) or standard
/// input.
pub(super) fn has_no_file(mode: &'static pere_core::mode::MajorMode, path: &Path) -> bool {
    mode.is_special() || crate::paths::is_stdin_buffer(path)
}

/// `core/selection-dwim` in the selected window: toggle what it offers at
/// point and echo the result or the refusal.
pub(super) fn run(runtime: &mut super::frame_state::SessionRuntime) -> super::frame_state::Turn {
    let nav = &mut runtime.navigation;
    let mode = nav.major_mode();
    let buffer = super::modeline::buffer_label(
        mode,
        &nav.primary.current_path,
        nav.primary.current_revision.as_deref(),
    );
    let view = selected_view(&nav.source_view, &nav.app);
    let message = select_at_point(
        view,
        (
            &nav.primary.current_path,
            nav.primary.current_revision.as_deref(),
        ),
        buffer,
        mode,
        nav.primary.selections(&mut nav.selections),
    );
    match message {
        Ok(message) => nav.echo(message),
        Err(refusal) => nav.echo(refusal),
    }
    if let Some(entries) = nav.app.entries.as_mut() {
        entries.dirty |= super::entry_view::ENTRY_COLLECTION;
    }
    super::frame_state::Turn::Redraw
}

/// The view that answers for the selected window: its source view when it
/// shows one, else its document or listing.
pub(super) fn selected_view<'a>(
    source_view: &'a Option<super::source_view::SourceView>,
    app: &'a App,
) -> &'a dyn super::buffer::SelectedView {
    match source_view {
        Some(view) => view,
        None => app,
    }
}

/// Toggle what the selected view offers at point in `selections`. `buffer`
/// and `mode` name the buffer it is selected in. Returns the echo message.
pub(super) fn select_at_point(
    view: &dyn super::buffer::SelectedView,
    visit: (&Path, Option<&str>),
    buffer: String,
    mode: &'static pere_core::mode::MajorMode,
    selections: Option<&mut SelectionSession>,
) -> Result<String, String> {
    let Some(selections) = selections else {
        return Err("Selections are off in a pick that returns one result".to_owned());
    };
    let no_file = has_no_file(mode, visit.0);
    let at_point = view
        .selectable(visit.0, visit.1)
        .map_err(|refusal| if no_file { NO_FILE } else { refusal })?;
    let (candidate, captured) = match at_point {
        AtPoint::Row(candidate, captured) => (candidate, captured),
        AtPoint::Position(position) => {
            if no_file {
                return Err(NO_FILE.to_owned());
            }
            let candidate = Candidate::from_literal(&position.path, &position.position)
                .ok_or("Point has no exact position in an unchanged file")?;
            let captured = captured_position(&position, buffer, mode);
            (candidate, captured)
        }
    };
    let label = candidate.label.clone();
    let before = selections.len();
    selections
        .toggle(candidate, captured)
        .map_err(|error| error.to_string())?;
    let count = selections.len();
    Ok(if count > before {
        format!("Selected {label} ({count} selected)")
    } else {
        format!("Unselected {label} ({count} selected)")
    })
}

/// The facts kept with a selected position: its line and column, and its
/// line's text.
fn captured_position(
    position: &Position,
    buffer: String,
    mode: &'static pere_core::mode::MajorMode,
) -> Captured {
    let resource = position.position.resource();
    let byte = position.position.byte();
    let line_column = resource.line_column(byte);
    let context = line_column
        .and_then(|(line, _)| line_text(resource, line))
        .unwrap_or_default();
    Captured {
        line_column,
        buffer,
        mode,
        outline_path: position.outline_path.clone(),
        entry_id: position.entry_id.clone(),
        context,
    }
}

/// Line `line` (one-based) of `resource`, trimmed and cut to
/// [`CONTEXT_BYTES`] at a character boundary.
fn line_text(resource: &crate::resource::ResourceData, line: usize) -> Option<String> {
    let text = resource.text().ok()?;
    let start = *resource.line_starts.get(line.checked_sub(1)?)?;
    let end = resource
        .line_starts
        .get(line)
        .copied()
        .unwrap_or(text.len());
    let line = text.get(start..end)?.trim();
    let mut cut = line.len().min(CONTEXT_BYTES);
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(pere_text::sanitize_label_owned(line[..cut].to_owned()))
}

/// The names of the symbols in `outline` (in order, with their depth) whose
/// extent holds `line`, outermost first.
pub(super) fn symbol_path(outline: &[pere_syntax::outline::Symbol], line: usize) -> Vec<String> {
    let mut path: Vec<&str> = Vec::new();
    for symbol in outline.iter().take_while(|symbol| symbol.line <= line) {
        if symbol.preamble {
            continue;
        }
        path.truncate(symbol.depth);
        if symbol.end_line >= line && path.len() == symbol.depth {
            path.push(&symbol.name);
        }
    }
    path.into_iter().map(str::to_owned).collect()
}

impl Selectable for App {
    /// A listing answers for its focused row. Otherwise point, or with the
    /// tree focused the start of the selected heading's line, in the file
    /// its text came from, with the outline path to the heading around it.
    fn selectable(&self, path: &Path, revision: Option<&str>) -> Result<AtPoint, &'static str> {
        if let Some(entries) = &self.entries {
            return entries.selectable(path, revision);
        }
        let tree = super::window::CompanionView::tree_focused(self);
        // The window's point; with the tree focused, the row the contents
        // follow, which shows the selected heading.
        let mark = if tree {
            self.mark_at(self.cursor, self.top)
        } else {
            self.current_mark()
        };
        let location = super::mark_ring::file_location(self, None, path, revision);
        if location.revision.is_some() {
            return Err("A file revision cannot be selected");
        }
        let position = if tree {
            // The start of the heading's line in the file it came from.
            self.source_origin(self.cursor).and_then(|origin| {
                let resource = &origin.source.resource;
                let start = *resource
                    .line_starts
                    .get(origin.line_column().0.checked_sub(1)?)?;
                LiteralPosition::new(resource, start, crate::document::Affinity::Before)
            })
        } else {
            location.source_mark().exact
        }
        .ok_or("Point has no exact position in an unchanged file")?;
        let own = self.source_origin(self.cursor).is_some_and(|origin| {
            Arc::ptr_eq(
                &origin.source.resource,
                self.buffer.prepared_document().resource(),
            )
        });
        let heading = mark
            .filter(|_| own)
            .and_then(|mark| mark.heading_offset?.checked_sub(self.source_byte_base))
            .and_then(|offset| {
                let index = self.outline.partition_point(|item| item.offset < offset);
                self.outline[index..]
                    .iter()
                    .position(|item| item.offset == offset && !item.preamble)
                    .map(|found| index + found)
            });
        let outline_path = heading.map_or_default(|index| {
            self.outline[index]
                .segments
                .iter()
                .map(|(_, title)| title.clone())
                .collect()
        });
        let entry_id = std::iter::successors(heading, |index| self.outline[*index].parent)
            .find_map(|index| self.outline[index].id.clone());
        Ok(AtPoint::Position(Position {
            path: location.path,
            position,
            outline_path,
            entry_id,
        }))
    }
    /// A listing's focused row, else the file the document shows.
    fn implicit_exit_target(&self) -> Option<ExitTarget<'_>> {
        if let Some(entries) = &self.entries {
            return entries.implicit_exit_target();
        }
        Some(ExitTarget::File(self.buffer.prepared_document().resource()))
    }
}

#[cfg(test)]
mod tests;
