//! The session's result at exit, gathered from the session for
//! `--result-file` ([`crate::session_result`]): the exit's intent, the
//! session's directory and the selections, each checked against the disk
//! once, here, never per frame.

use super::navigation::Navigation;
use super::quit_wait::ExitIntent;
use super::selectable::ExitTarget;
use super::selection::SelectionSession;
use crate::mode::ModeCapabilities as _;
use crate::selection::{Candidate, Target};
use crate::session_result::{Intent, Selection, SessionResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl From<ExitIntent> for Intent {
    fn from(intent: ExitIntent) -> Self {
        match intent {
            ExitIntent::Quit => Self::Quit,
            ExitIntent::Cd => Self::Cd,
            ExitIntent::Cancel => Self::Cancel,
        }
    }
}

/// The result of an exit with `intent`. A cd whose directory is gone is an
/// error, which keeps the session open; an ordinary exit leaves that
/// directory out instead. Selections never fail an exit: a changed file's
/// position is written as stale, and a vanished target is dropped and
/// counted. An accepting exit with nothing selected returns the selected
/// window's implicit target instead ([`implicit_selection`]).
pub(super) fn gather(
    navigation: &Navigation,
    start: &Path,
    intent: ExitIntent,
) -> Result<SessionResult, String> {
    if intent == ExitIntent::Cancel {
        return Ok(SessionResult::cancel());
    }
    let cwd = session_directory(navigation, start);
    let cwd = if cwd.is_dir() {
        Some(cwd)
    } else if intent == ExitIntent::Cd {
        return Err(format!(
            "Cannot exit to {}: not a directory",
            crate::paths::display_home_path(&cwd)
        ));
    } else {
        None
    };
    let (selections, dropped) = if navigation.selections.members().is_empty() {
        (
            implicit_selection(navigation, intent).into_iter().collect(),
            0,
        )
    } else {
        selections(&navigation.selections)
    };
    Ok(SessionResult {
        intent: intent.into(),
        cwd,
        selections,
        dropped,
    })
}

/// Where `core/session-exit-cd` goes: a listing's root (not its focused
/// child), else the directory of the current buffer's file, else the
/// directory the session started in.
pub(super) fn session_directory(navigation: &Navigation, start: &Path) -> PathBuf {
    let absolute = |path: &Path| start.join(path);
    if navigation.source_view.is_none()
        && let Some(entries) = navigation.app.entries.as_ref()
    {
        return absolute(entries.root());
    }
    let path = &navigation.primary.current_path;
    if !navigation.major_mode().is_special()
        && !crate::paths::is_stdin_buffer(path)
        && crate::frontend::label(path).is_none()
        && let Some(parent) = absolute(path).parent()
    {
        return parent.to_owned();
    }
    start.to_owned()
}

/// The selections in selection order as the result carries them, and how
/// many were dropped because their target is gone.
fn selections(session: &SelectionSession) -> (Vec<Selection>, usize) {
    let mut selections = Vec::with_capacity(session.len());
    let mut dropped = 0;
    for (member, details) in session.members().iter().zip(session.details()) {
        match selection(&member.target, details.captured.line_column) {
            Some(selection) => selections.push(selection),
            None => dropped += 1,
        }
    }
    (selections, dropped)
}

/// What an exit that `intent` names with nothing selected returns
/// ([`ExitIntent::takes_implicit_target`]): the selected window's
/// [`super::selectable::Selectable::implicit_exit_target`] as the one
/// selection. A listing offers its focused row, the target
/// `core/selection-dwim` would select there; a buffer the file it shows,
/// never point's position, and only when it shows that file's own
/// unrevised bytes from disk (not `*log*`, `*help*`, `*selections*`,
/// standard input or a pinned revision). A target that is gone adds
/// nothing: nothing was selected to drop.
fn implicit_selection(navigation: &Navigation, intent: ExitIntent) -> Option<Selection> {
    let (candidate, line_column) = implicit_candidate(navigation, intent)?;
    selection(&candidate.target, line_column)
}

/// An implicit exit target and the line and column it was captured at.
pub(super) type ImplicitTarget = (Arc<Candidate>, Option<(usize, usize)>);

/// The selected window's implicit target for an exit with `intent`, as a
/// candidate with its captured line and column: what an accepting exit
/// takes when nothing is selected, for the session result and for a pick's
/// exit hook alike.
pub(super) fn implicit_candidate(
    navigation: &Navigation,
    intent: ExitIntent,
) -> Option<ImplicitTarget> {
    if !intent.takes_implicit_target() {
        return None;
    }
    implicit_target(
        super::selectable::selected_view(&navigation.source_view, &navigation.app),
        (
            &navigation.primary.current_path,
            navigation.primary.current_revision.as_deref(),
        ),
        navigation.major_mode(),
    )
}

/// [`implicit_candidate`] for `view`, which visits `visit` (a path and a
/// revision) in a buffer in `mode`.
fn implicit_target(
    view: &dyn super::buffer::SelectedView,
    visit: (&Path, Option<&str>),
    mode: &'static pere_core::mode::MajorMode,
) -> Option<ImplicitTarget> {
    match view.implicit_exit_target()? {
        ExitTarget::Row(candidate, captured) => Some((candidate, captured.line_column)),
        ExitTarget::File(resource)
            if !super::selectable::has_no_file(mode, visit.0)
                && visit.1.is_none()
                && resource.revision.is_none()
                && resource.has_physical_origin()
                && resource.file_stamp.is_some() =>
        {
            let path = crate::paths::absolute_from_working_directory(visit.0);
            let label = path.display().to_string();
            Some((crate::directory::candidate_for(path, None, label), None))
        }
        ExitTarget::File(_) => None,
    }
}

/// `target` as the result carries it, checked against the disk now; `None`
/// when it is gone. A location without its `line_column` counts them in the
/// file.
fn selection(target: &Target, line_column: Option<(usize, usize)>) -> Option<Selection> {
    let path = crate::paths::absolute_from_working_directory(target.path());
    let metadata = std::fs::metadata(&path).ok()?;
    Some(match target {
        Target::File(_) if !metadata.is_dir() => Selection::File(path),
        Target::Directory(_) if metadata.is_dir() => Selection::Directory(path),
        Target::Location { hint, .. } if !metadata.is_dir() => {
            let stale = crate::resource::FileStamp::from_metadata(&metadata) != hint.stamp;
            let (line, column) =
                line_column.unwrap_or_else(|| line_column_on_disk(&path, hint.byte));
            Selection::Location {
                path,
                line,
                column,
                byte: hint.byte,
                stale,
            }
        }
        _ => return None,
    })
}

/// The line and column of `byte` in the file as it is now, for a position
/// selected without them; (1, 1) when the file cannot be read.
fn line_column_on_disk(path: &Path, byte: usize) -> (usize, usize) {
    let Ok(bytes) = std::fs::read(path) else {
        return (1, 1);
    };
    let before = &bytes[..byte.min(bytes.len())];
    let start = before
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    let line = 1 + before.iter().filter(|byte| **byte == b'\n').count();
    let column = 1 + String::from_utf8_lossy(&before[start..]).chars().count();
    (line, column)
}

#[cfg(test)]
mod tests;
