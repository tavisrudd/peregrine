//! The current-line highlight: a window behaviour every view draws the same
//! way, as Emacs's `hl-line-mode` does for any buffer. The view answers
//! small questions through [`CurrentLine`]: which line point is on, what
//! the window is doing (viewing, previewed by a picker, a stand-in render,
//! the tree), and whether an incremental search is active. The highlight
//! owns everything else: when the line first appears, whether a picker's
//! preview shows it, which face it takes, and the extent of its background.
//!
//! Where uses differ they set [`CurrentLineOptions`] instead of copying the
//! code: ordinary buffers mark their first cell, while tree and search
//! selections fill their row. Each picker's `PreviewOptions` says whether
//! its preview shows the marker.

use super::buffer::PickerRows;
#[cfg(test)]
use super::canvas::Canvas;
use super::canvas::RowCanvas;
use super::faces::{self, FaceId};

/// Where the highlight's uses differ.
#[derive(Clone, Copy)]
pub(super) struct CurrentLineOptions {
    /// The line's face.
    face: FaceId,
    /// The line's face while an incremental search in the window is active.
    search_face: FaceId,
    /// Ordinary buffer point marks one cell; list selection fills its row.
    extent: HighlightExtent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HighlightExtent {
    FirstCell,
    Row,
}

impl CurrentLineOptions {
    /// Org, Markdown and generated buffers (`*log*`, `*help*`). Every view
    /// keeps the darker line of the search results while searching (user
    /// decision, C60).
    pub(super) const DOCUMENT: Self = Self {
        face: faces::SELECTED_LINE,
        search_face: faces::SEARCH_SELECTED_RESULT,
        extent: HighlightExtent::FirstCell,
    };
    /// Source and commit views, with the same search line as documents.
    pub(super) const SOURCE: Self = Self {
        face: faces::SELECTED_LINE,
        search_face: faces::SEARCH_SELECTED_RESULT,
        extent: HighlightExtent::FirstCell,
    };
    /// The heading and symbol tree: its selected row, always shown.
    pub(super) const TREE: Self = Self {
        face: faces::SELECTED_LINE,
        search_face: faces::SEARCH_SELECTED_RESULT,
        extent: HighlightExtent::Row,
    };
}

/// What the window is doing, for the current-line highlight.
#[derive(Clone, Copy)]
pub(super) enum LineContext {
    /// Ordinary viewing: the highlight appears once point moves.
    Normal,
    /// Contents paired with a companion: always shown, independent of focus.
    Companion,
    /// A picker previews this view: the picker's `current_line` decides.
    Picker,
    /// A bounded render stands in while the whole view renders again (a
    /// drawer or fold change): the line stays as it was, on the stand-in's
    /// point, and this frame does not change whether it is shown.
    Standin,
    /// No current line: the tree, which draws its own selection with
    /// [`CurrentLineFrame::always`].
    Hidden,
}

/// One window's current-line highlight. It appears once point has moved
/// from where the view opened, and never in a view that only previews
/// text, unless the picker previewing it asks for the line (`in_picker`,
/// a preview knob).
#[derive(Clone)]
pub(super) struct CurrentLineHighlight {
    options: CurrentLineOptions,
    initial_point: Option<usize>,
    activated: bool,
    /// Shown while a picker previews this view.
    in_picker: bool,
}

/// The highlight decided for one frame: the background of point's row, if
/// it is drawn. Decided once before the row loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CurrentLineFrame {
    background: Option<[u8; 3]>,
    extent: HighlightExtent,
}

/// The questions the highlight asks the view that holds it.
pub(super) trait CurrentLine {
    fn current_line_highlight(&mut self) -> &mut CurrentLineHighlight;
    /// The line point is on, in the view's own numbering.
    fn point_line(&self) -> usize;
    /// What the window is doing now.
    fn line_context(&self) -> LineContext;
    /// Whether an incremental search in the contents is active and drawn
    /// (not while a picker covers it).
    fn contents_searching(&self) -> bool;

    /// This frame's highlight. Call once per frame, before drawing rows:
    /// it records where point is, which decides when the line first shows.
    fn current_line_frame(&mut self) -> CurrentLineFrame {
        let point = self.point_line();
        let context = self.line_context();
        let searching = self.contents_searching();
        self.current_line_highlight()
            .frame(point, context, searching)
    }

    /// This frame's highlight in a window that is `active` (selected) or not:
    /// an unselected window shows its line in the dimmer inactive face.
    fn current_line_frame_in(&mut self, active: bool) -> CurrentLineFrame {
        self.current_line_frame().in_window(active)
    }
}

impl CurrentLineHighlight {
    pub(super) fn new(options: CurrentLineOptions) -> Self {
        Self {
            options,
            initial_point: None,
            activated: false,
            in_picker: false,
        }
    }

    /// Observe pending movement before a projection can renumber its point.
    /// Preview and hidden contexts retain the same eligibility rules as drawing.
    pub(super) fn observed_at(&self, point: usize, context: LineContext) -> Self {
        let mut snapshot = self.clone();
        snapshot.visible(point, context);
        snapshot
    }

    /// The same highlight state for a fresh render of the window's buffer,
    /// where point is now row `point`: a shown line stays shown, and one not
    /// yet shown still waits for point to move from that line.
    pub(super) fn carried_to(&self, point: usize) -> Self {
        Self {
            options: self.options,
            initial_point: self.initial_point.map(|_| point),
            activated: self.activated,
            in_picker: self.in_picker,
        }
    }

    /// Shows the window above a picker, or with `None` alone again.
    pub(super) fn set_picker(&mut self, picker: Option<PickerRows>) {
        self.in_picker = picker.is_some_and(|picker| picker.current_line);
    }

    /// Whether a picker previewing this view shows the line.
    #[cfg(test)]
    pub(super) fn in_picker(&self) -> bool {
        self.in_picker
    }

    /// The frame's highlight for point on `point`. An active search draws
    /// point's line in the search face even before the line would show.
    pub(super) fn frame(
        &mut self,
        point: usize,
        context: LineContext,
        searching: bool,
    ) -> CurrentLineFrame {
        let visible = self.visible(point, context);
        let face = if searching {
            Some(self.options.search_face)
        } else if visible {
            Some(self.options.face)
        } else {
            None
        };
        CurrentLineFrame {
            background: face.and_then(|face| face.bg),
            extent: if searching {
                HighlightExtent::Row
            } else {
                self.options.extent
            },
        }
    }

    fn visible(&mut self, point: usize, context: LineContext) -> bool {
        match context {
            LineContext::Hidden => return false,
            LineContext::Standin => return self.activated,
            LineContext::Picker if !self.in_picker => return false,
            LineContext::Picker | LineContext::Companion => {
                // The line stays highlighted once the preview is kept.
                self.initial_point.get_or_insert(point);
                self.activated = true;
                return true;
            }
            LineContext::Normal => {}
        }
        match self.initial_point {
            Some(initial) if initial != point => self.activated = true,
            None => self.initial_point = Some(point),
            _ => {}
        }
        self.activated
    }
}

impl CurrentLineFrame {
    /// A list's selected row, such as the tree's: always drawn.
    pub(super) fn always(options: CurrentLineOptions, searching: bool) -> Self {
        let face = if searching {
            options.search_face
        } else {
            options.face
        };
        Self {
            background: face.bg,
            extent: if searching {
                HighlightExtent::Row
            } else {
                options.extent
            },
        }
    }

    /// The line in a window that is `active` (selected) or not: an
    /// unselected window draws a shown line in the dimmer inactive face,
    /// its contents and its tree alike.
    pub(super) fn in_window(self, active: bool) -> Self {
        if active {
            self
        } else {
            Self {
                background: self.background.and(faces::SELECTED_LINE_INACTIVE.bg),
                ..self
            }
        }
    }

    /// The marker background, if it is drawn.
    #[cfg(test)]
    pub(super) fn background(self) -> Option<[u8; 3]> {
        self.background
    }

    /// The pulse compositor needs the same background extent as the marker.
    pub(super) fn pulse_underlay(self) -> Option<super::pulse::PulseUnderlay> {
        self.background.map(|background| match self.extent {
            HighlightExtent::FirstCell => super::pulse::PulseUnderlay::FirstCell(background),
            HighlightExtent::Row => super::pulse::PulseUnderlay::Row(background),
        })
    }

    /// Paints the first cell or full row, clipped to `width`, after its text
    /// and matches are written.
    pub(super) fn draw(self, canvas: &mut impl RowCanvas, y: usize, width: usize) {
        if let Some(background) = self.background {
            canvas.fill_background(
                y,
                0,
                match self.extent {
                    HighlightExtent::FirstCell => width.min(1),
                    HighlightExtent::Row => width,
                },
                background,
            );
        }
    }
}

/// The background of cell `x` on row `y`, for tests of each view's line.
#[cfg(test)]
pub(super) fn cell_background(canvas: &Canvas, y: usize, x: usize) -> Option<[u8; 3]> {
    canvas.palette.rgb_of(canvas.row(y)[x].bg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn background(frame: CurrentLineFrame) -> Option<[u8; 3]> {
        frame.background()
    }

    #[test]
    fn the_line_shows_once_point_moves_and_a_search_takes_the_option_face() {
        for options in [CurrentLineOptions::DOCUMENT, CurrentLineOptions::SOURCE] {
            let mut highlight = CurrentLineHighlight::new(options);
            let normal = LineContext::Normal;
            assert_eq!(background(highlight.frame(3, normal, false)), None);
            assert_eq!(background(highlight.frame(3, normal, false)), None);
            assert_eq!(
                background(highlight.frame(3, normal, true)),
                options.search_face.bg
            );
            assert_eq!(
                background(highlight.frame(4, normal, false)),
                faces::SELECTED_LINE.bg
            );
            // Once shown it stays shown, and the stand-in keeps it.
            assert_eq!(
                background(highlight.frame(3, normal, false)),
                faces::SELECTED_LINE.bg
            );
            assert_eq!(
                background(highlight.frame(9, LineContext::Standin, false)),
                faces::SELECTED_LINE.bg
            );
            assert_eq!(
                background(highlight.frame(3, LineContext::Hidden, false)),
                None
            );
        }
        assert_eq!(
            CurrentLineOptions::DOCUMENT.search_face.bg,
            faces::SEARCH_SELECTED_RESULT.bg
        );
        // One dark search line in every view (C60).
        assert_eq!(
            CurrentLineOptions::SOURCE.search_face.bg,
            CurrentLineOptions::DOCUMENT.search_face.bg
        );
    }

    #[test]
    fn a_picker_preview_shows_the_line_only_when_the_picker_asks() {
        let mut highlight = CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT);
        let picker = LineContext::Picker;
        assert_eq!(background(highlight.frame(0, picker, false)), None);
        highlight.set_picker(Some(PickerRows {
            contents_only: true,
            rows: 5,
            current_line: true,
        }));
        assert_eq!(
            background(highlight.frame(0, picker, false)),
            faces::SELECTED_LINE.bg
        );
        // The kept preview keeps the line.
        highlight.set_picker(None);
        assert_eq!(
            background(highlight.frame(0, LineContext::Normal, false)),
            faces::SELECTED_LINE.bg
        );
        let carried = highlight.carried_to(7);
        assert!(carried.activated);
    }

    #[test]
    fn transfer_observes_movement_before_the_next_draw() {
        let mut initial = CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT);
        assert_eq!(
            background(initial.frame(3, LineContext::Normal, false)),
            None
        );
        let mut moved = initial.observed_at(4, LineContext::Normal).carried_to(9);
        assert_eq!(
            background(moved.frame(9, LineContext::Normal, false)),
            faces::SELECTED_LINE.bg
        );
        for context in [
            LineContext::Standin,
            LineContext::Hidden,
            LineContext::Picker,
        ] {
            let mut suppressed = initial.observed_at(4, context).carried_to(9);
            assert_eq!(
                background(suppressed.frame(9, LineContext::Normal, false)),
                None
            );
        }
        let mut untouched = initial.observed_at(3, LineContext::Normal).carried_to(9);
        assert_eq!(
            background(untouched.frame(9, LineContext::Normal, false)),
            None
        );
    }

    #[test]
    fn buffer_marker_fills_only_first_cell_and_keeps_its_extent_when_inactive() {
        for options in [CurrentLineOptions::DOCUMENT, CurrentLineOptions::SOURCE] {
            let mut highlight = CurrentLineHighlight::new(options);
            highlight.frame(0, LineContext::Normal, false);
            for active in [true, false] {
                let marker = highlight
                    .frame(1, LineContext::Normal, false)
                    .in_window(active);
                let expected = if active {
                    faces::SELECTED_LINE.bg
                } else {
                    faces::SELECTED_LINE_INACTIVE.bg
                };
                let mut canvas = Canvas::new(8, 1);
                canvas.text(0, 0, "first", 8);
                marker.draw(&mut canvas, 0, 0);
                assert_eq!(cell_background(&canvas, 0, 0), None);
                marker.draw(&mut canvas, 0, 8);
                assert_eq!(cell_background(&canvas, 0, 0), expected);
                for column in 1..8 {
                    assert_eq!(cell_background(&canvas, 0, column), None);
                }
                assert_eq!(canvas.row_text(0).trim_end(), "first");
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        marker.draw(&mut canvas, 0, 8);
                    }
                });
                assert_eq!(allocations, 0);
            }
            let search = highlight.frame(1, LineContext::Normal, true);
            let mut canvas = Canvas::new(8, 1);
            search.draw(&mut canvas, 0, 8);
            for column in 0..8 {
                assert_eq!(
                    cell_background(&canvas, 0, column),
                    faces::SEARCH_SELECTED_RESULT.bg
                );
            }
        }
    }

    #[test]
    fn a_tree_row_is_always_drawn_and_fills_the_row() {
        let mut canvas = Canvas::new(10, 2);
        canvas.text(1, 0, "row", 10);
        CurrentLineFrame::always(CurrentLineOptions::TREE, false).draw(&mut canvas, 1, 8);
        let bg = |column: usize| canvas.palette.rgb_of(canvas.row(1)[column].bg);
        assert_eq!(bg(0), faces::SELECTED_LINE.bg);
        assert_eq!(bg(7), faces::SELECTED_LINE.bg);
        assert_eq!(bg(8), None);
        assert_eq!(
            CurrentLineFrame::always(CurrentLineOptions::TREE, true).background(),
            faces::SEARCH_SELECTED_RESULT.bg
        );
    }
}
