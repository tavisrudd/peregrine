//! The session's result at exit, gathered from the session for
//! `--result-file` ([`crate::session_result`]): the exit's intent, the
//! session's directory and the selections, each checked against the disk
//! once, here, never per frame.

use super::navigation::Navigation;
use super::quit_wait::ExitIntent;
use super::selection::SelectionSession;
use crate::mode::ModeCapabilities as _;
use crate::selection::Target;
use crate::session_result::{Intent, Selection, SessionResult};
use std::path::{Path, PathBuf};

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
/// counted.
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
    let (selections, dropped) = selections(&navigation.selections);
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
        let path = crate::paths::absolute_from_working_directory(member.target.path());
        let metadata = std::fs::metadata(&path).ok();
        let selection = match (&member.target, metadata) {
            (Target::File(_), Some(metadata)) if !metadata.is_dir() => Selection::File(path),
            (Target::Directory(_), Some(metadata)) if metadata.is_dir() => {
                Selection::Directory(path)
            }
            (Target::Location { hint, .. }, Some(metadata)) if !metadata.is_dir() => {
                let stale = crate::resource::FileStamp::from_metadata(&metadata) != hint.stamp;
                let (line, column) = details
                    .captured
                    .line_column
                    .unwrap_or_else(|| line_column_on_disk(&path, hint.byte));
                Selection::Location {
                    path,
                    line,
                    column,
                    byte: hint.byte,
                    stale,
                }
            }
            _ => {
                dropped += 1;
                continue;
            }
        };
        selections.push(selection);
    }
    (selections, dropped)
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
