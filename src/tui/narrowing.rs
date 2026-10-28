//! Narrowing: the one set of narrowing commands every window runs, as
//! Emacs's `narrow-to-subtree`, `widen` and `org-toggle-narrow-to-subtree`
//! run over any outline. A window answers through [`Narrowing`]: whether it
//! is narrowed, how to narrow to the subtree at point (from a tree, the
//! selected entry) and how to widen. [`run`] owns the rule of each command,
//! so the toggle decides narrow or widen in one place for documents, source
//! views and both trees.
//!
//! Narrowing is window state, the window plan's zoom
//! (`decision-folds`: folds belong to the buffer, zoom to the window): a
//! subtree narrowed with `z`, a `--zoom` section and a source view's
//! symbol zoom are all the window being narrowed, and each widens to the
//! whole buffer.

use super::keymap::Command;

/// What a narrowing command does in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NarrowStep {
    /// Narrow to the subtree at point, or the tree's selected entry.
    Narrow,
    /// Show the whole buffer.
    Widen,
}

impl NarrowStep {
    /// The step `command` takes in a window that is `narrowed` or not, or
    /// `None` when `command` is not a narrowing command. The toggle widens
    /// a narrowed window, whatever narrowed it, and otherwise narrows.
    pub(super) fn of(command: Command, narrowed: bool) -> Option<Self> {
        match command {
            Command::NarrowToSubtree => Some(Self::Narrow),
            Command::Widen => Some(Self::Widen),
            Command::NarrowToSubtreeToggle if narrowed => Some(Self::Widen),
            Command::NarrowToSubtreeToggle => Some(Self::Narrow),
            _ => None,
        }
    }
}

/// A window's narrowing, for the narrowing commands.
pub(super) trait Narrowing {
    /// Whether the window shows only part of its buffer.
    fn narrowed(&self) -> bool;

    /// Narrow to the subtree at point, or to the selected entry while the
    /// window's tree shows (leaving the tree). The error is the echo.
    fn narrow_to_subtree(&mut self) -> Result<(), String>;

    /// Show the whole buffer, leaving the tree if it shows. The error is
    /// the echo.
    fn widen(&mut self) -> Result<(), String>;
}

/// Run a narrowing `command` in `window`; the error is the echo. A command
/// that does not narrow or widen does nothing.
pub(super) fn run(window: &mut dyn Narrowing, command: Command) -> Result<(), String> {
    match NarrowStep::of(command, window.narrowed()) {
        Some(NarrowStep::Narrow) => window.narrow_to_subtree(),
        Some(NarrowStep::Widen) => window.widen(),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
