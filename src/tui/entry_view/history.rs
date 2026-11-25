//! A directory window's history of the listings it showed, for
//! `core/directory-history-back` and `core/directory-history-forward`.
//!
//! The history belongs to the window's entry view and moves to each listing
//! that replaces it in that window. It keeps paths and query text only;
//! returning re-opens a root through the ordinary re-root opening.
use super::EntryScope;
use crate::root_policy::RootPolicy;
use pere_core::mode::MajorMode;
use std::path::PathBuf;

/// Locations kept on each side of the current one; the oldest drops first.
const DIRECTORY_HISTORY_ENTRIES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum Direction {
    Back,
    Forward,
}

impl Direction {
    /// The echo when there is nowhere to go.
    pub(super) fn end_message(self) -> &'static str {
        match self {
            Direction::Back => "No earlier directory",
            Direction::Forward => "No later directory",
        }
    }

    /// The stack a step this way leaves the shown listing on.
    pub(super) fn departure_stack(self) -> Stack {
        match self {
            Direction::Back => Stack::Later,
            Direction::Forward => Stack::Earlier,
        }
    }
}

/// One listing a directory window showed: where, and the search in it.
#[derive(Clone)]
pub(super) struct Location {
    pub(super) mode: &'static MajorMode,
    pub(super) root: PathBuf,
    /// A pending follow's component (zero for the whole target) to replay.
    pub(super) follow_link: Option<usize>,
    /// The remembered project and invocation roots.
    pub(super) root_policy: Option<RootPolicy>,
    /// Whether the root was a zoom below the project root (`M-.` returns).
    pub(super) zoomed: bool,
    /// The query, its editing cursor and the selected entry.
    pub(super) scope: EntryScope,
}

impl Location {
    /// Whether `other` shows the same listing, so only its search differs.
    pub(super) fn same_listing(&self, other: &Self) -> bool {
        std::ptr::eq(self.mode, other.mode)
            && self.root == other.root
            && self.follow_link == other.follow_link
            && self.root_policy == other.root_policy
    }
}

/// One side of a [`DirectoryHistory`].
#[derive(Clone, Copy)]
pub(super) enum Stack {
    Earlier,
    Later,
}

/// The locations before and after the current one, nearest last.
#[derive(Clone, Default)]
pub(super) struct DirectoryHistory {
    back: Vec<Location>,
    forward: Vec<Location>,
}

impl DirectoryHistory {
    /// A new step: `departed` becomes the nearest earlier location and the
    /// later ones drop, as a browser's history does.
    pub(super) fn record(&mut self, departed: Location) {
        self.forward.clear();
        push_bounded(&mut self.back, departed);
    }

    /// Move one step in `direction` from `current`, which becomes the nearest
    /// location the other way. `None`, with nothing changed, at either end.
    pub(super) fn travel(&mut self, direction: Direction, current: Location) -> Option<Location> {
        let (from, to) = match direction {
            Direction::Back => (&mut self.back, &mut self.forward),
            Direction::Forward => (&mut self.forward, &mut self.back),
        };
        let target = from.pop()?;
        push_bounded(to, current);
        Some(target)
    }

    /// Replace the nearest location on `stack`: the shown listing as it is
    /// when the opening that recorded it installs, with text typed meanwhile.
    pub(super) fn replace_nearest(&mut self, stack: Stack, location: Location) {
        let stack = match stack {
            Stack::Earlier => &mut self.back,
            Stack::Later => &mut self.forward,
        };
        if let Some(nearest) = stack.last_mut() {
            *nearest = location;
        }
    }

    /// Drop every location showing `dead`'s listing, so a directory that
    /// can no longer open does not block the steps beyond it.
    pub(super) fn forget(&mut self, dead: &Location) {
        self.back.retain(|location| !location.same_listing(dead));
        self.forward.retain(|location| !location.same_listing(dead));
    }

    #[cfg(test)]
    pub(super) fn lengths(&self) -> (usize, usize) {
        (self.back.len(), self.forward.len())
    }
}

fn push_bounded(stack: &mut Vec<Location>, location: Location) {
    if stack.len() >= DIRECTORY_HISTORY_ENTRIES {
        stack.remove(0);
    }
    stack.push(location);
}

#[cfg(test)]
pub(super) const HISTORY_ENTRIES_FOR_TEST: usize = DIRECTORY_HISTORY_ENTRIES;
