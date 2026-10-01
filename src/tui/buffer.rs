//! Small interfaces over a buffer's view, one per behaviour, for code that
//! works on any buffer without knowing its mode.
//!
//! Each view (the Org and Markdown `App`, including generated buffers such
//! as `*log*`, and the source `SourceView`) implements the ones it
//! supports; a method with a default answers for views that lack the
//! behaviour. Each answers a small question about the view: whether its
//! rows on screen are styled yet, how much room a picker takes, where point
//! lands. The behaviour built on them, such as the picker preview in
//! `preview.rs`, is written once against these traits.

use super::{FileMark, Mark};
use std::time::{Duration, Instant};

/// Rows on screen and their styling.
pub(super) trait StyledRows {
    /// Starts styling the rows on screen (syntax colour, code blocks) and
    /// answers whether every one of them is styled, or can never be.
    fn visible_rows_styled(&mut self) -> bool {
        true
    }
}

/// How long a frame waits for its rows to be styled before drawing them
/// plain. A safety bound for a pathologically slow highlighter: the frame
/// is held while rows are styled (performance.org, frame invariant 2), but
/// not forever. Tests wait on the highlight worker itself: a loaded machine
/// must not reach the bound and publish plain rows.
#[cfg(not(test))]
pub(super) const STYLE_HOLD_LIMIT: Duration = Duration::from_secs(1);
#[cfg(test)]
pub(super) const STYLE_HOLD_LIMIT: Duration = Duration::from_secs(60);

/// Whether to hold the frame of `view`, keeping the previous screen whole,
/// because rows on screen are not styled yet. `since` is when the hold
/// started; it resets once the rows are styled.
pub(super) fn hold_for_styling(
    view: &mut dyn StyledRows,
    since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if view.visible_rows_styled() {
        *since = None;
        return false;
    }
    let started = *since.get_or_insert(now);
    now.saturating_duration_since(started) < STYLE_HOLD_LIMIT
}

/// The picker panel below a window that shows a preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PickerRows {
    /// Rows the picker takes below the window.
    pub(super) rows: usize,
    /// Suppress companions while another buffer is being previewed.
    pub(super) contents_only: bool,
    /// Draw the current-line highlight on the previewed line.
    pub(super) current_line: bool,
}

/// Room for a picker below the window.
pub(super) trait PickerPanel {
    /// Shows the window above a picker panel, or with `None` alone again.
    fn set_picker(&mut self, picker: Option<PickerRows>);
}

/// The screen size a view is laid out for.
pub(super) trait Fit {
    fn fitted(&self) -> (usize, usize);
    fn fit(&mut self, width: usize, height: usize);
}

/// Putting point on a saved mark.
pub(super) trait LandOnMark {
    /// Puts point on `mark` and shows it; `false` when this view does not
    /// hold the marked line, such as a view of part of a file.
    fn land_on_mark(&mut self, _mark: &FileMark) -> bool {
        false
    }
    /// Preview a position while preserving which window has focus.
    fn preview_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
    /// Restore a saved viewport rather than placing a fresh jump.
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
}

/// The buffer's own mark ring: the marks set in it since it was last
/// shown. Leaving the buffer moves them to the global ring, which keeps
/// them under the buffer's key, so the buffer's ring as `g m` lists it is
/// these marks and the global ring's entries for the buffer.
pub(super) trait BufferMarks {
    /// The marks, oldest first.
    fn own_marks(&self) -> Vec<Mark>;
    /// Drops the marks, once the global ring holds them.
    fn clear_marks(&mut self);
}

/// Background highlighting that a buffer off screen does not keep.
pub(super) trait Highlighting {
    /// Stops highlighting and drops highlighted rows, for a buried buffer.
    fn pause_highlighting(&mut self) {}
    /// Starts highlighting again for a buffer about to be shown.
    fn restart_highlighting(&mut self) {}
}

/// Everything a picker preview asks of a view.
pub(super) trait PreviewView:
    StyledRows + PickerPanel + Fit + LandOnMark + BufferMarks + Highlighting
{
}

impl<T: StyledRows + PickerPanel + Fit + LandOnMark + BufferMarks + Highlighting> PreviewView
    for T
{
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rows(bool);
    impl StyledRows for Rows {
        fn visible_rows_styled(&mut self) -> bool {
            self.0
        }
    }

    #[test]
    fn a_frame_is_held_until_rows_are_styled_but_not_past_the_limit() {
        let now = Instant::now();
        let mut since = None;
        assert!(hold_for_styling(&mut Rows(false), &mut since, now));
        assert!(hold_for_styling(
            &mut Rows(false),
            &mut since,
            now + STYLE_HOLD_LIMIT / 2
        ));
        assert!(!hold_for_styling(
            &mut Rows(false),
            &mut since,
            now + STYLE_HOLD_LIMIT
        ));
        assert!(!hold_for_styling(&mut Rows(true), &mut since, now));
        assert_eq!(since, None);
    }
}
