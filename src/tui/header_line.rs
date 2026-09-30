//! The header line: a minor mode every window runs over its buffer, as
//! Emacs's breadcrumb header lines and `which-function-mode` ask a major
//! mode's imenu index. The buffer answers the outline question through
//! [`HeaderOutline`]: which entry of the outline its major mode built (Org
//! headings, Markdown headings, tree-sitter symbols, `*log*` entries)
//! encloses the header's anchor, each entry's parent, and whether an
//! entry's own row is on screen. The header owns everything else: the
//! breadcrumb of the enclosing entries whose rows are off screen, the
//! fast-scroll hold, the header row's layout and drawing, and the hit test
//! of its segments.
//!
//! The hold (user decision 2026-09-29): while the window scrolls fast (the
//! window's input pace), a breadcrumb that only shrinks (point reaches top
//! level, or an entry's own row scrolls into view, even when point has left
//! that entry) keeps its segments for [`HEADER_HOLD`], so the header does
//! not flicker empty while a fast scroll crosses text outside the outline.
//! When the window is not scrolling fast, the header shows the current state
//! at once.

use super::canvas::Canvas;
use super::{faces, label_width, shorten_label};
use crate::render::heading_style;
use std::time::{Duration, Instant};

/// How long a shrinking breadcrumb is held while the window scrolls fast.
pub(super) const HEADER_HOLD: Duration = Duration::from_millis(250);
/// Scroll motions closer together than this are fast scrolling, for the
/// hold.
pub(super) const FAST_SCROLL_GAP: Duration = Duration::from_millis(100);

/// One breadcrumb segment: the entry's target (what a click visits: a byte
/// offset in a document, a line in source), its depth from 1, and its label.
pub(super) type Segment = (usize, usize, String);

/// Which position the header follows. The buffer resolves it to the
/// innermost enclosing outline entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HeaderAnchor {
    /// Point, or the tree's selection while the tree is shown. The top
    /// row's rule while scrolling (C85) becomes a second anchor here.
    Point,
}

/// The outline question a header asks its buffer. The buffer answers from
/// the outline its major mode built; entries are indices into it.
pub(super) trait HeaderOutline {
    /// The innermost outline entry enclosing `anchor`.
    fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize>;

    /// The entry that encloses `entry`.
    fn outline_parent(&self, entry: usize) -> Option<usize>;

    /// Whether the entry's own row is on screen, so the header need not
    /// name it.
    fn entry_on_screen(&self, entry: usize) -> bool;

    /// The entry's target and depth; its label is written to `label`,
    /// which arrives empty.
    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize);

    /// Whether a shrinking breadcrumb may be held now: not while the
    /// header follows a tree selection instead of a scrolled window.
    fn header_may_hold(&self) -> bool {
        true
    }
}

/// A view that holds its window's header line over its own outline.
pub(super) trait WithHeader: HeaderOutline + Sized {
    fn header_line(&mut self) -> &mut HeaderLine;

    /// Runs `run` on the header with the view as its outline: the header is
    /// taken out of the view for the call (the empty default allocates
    /// nothing) and put back after.
    fn with_header<R>(&mut self, run: impl FnOnce(&mut HeaderLine, &Self) -> R) -> R {
        let mut header = std::mem::take(self.header_line());
        let result = run(&mut header, self);
        *self.header_line() = header;
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeaderHit {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) offset: usize,
}

/// One window's header line.
#[derive(Default)]
pub(super) struct HeaderLine {
    /// The segments on screen.
    shown: Vec<Segment>,
    /// The segments the buffer answers now; kept to reuse their strings.
    next: Vec<Segment>,
    /// The enclosing entries, innermost first; kept to reuse its storage.
    chain: Vec<usize>,
    ready: bool,
    /// When a held breadcrumb must show the current state.
    hold_until: Option<Instant>,
    /// A hold ended (`expire`) before a refresh showed the current state:
    /// the next refresh shows it and starts no new hold.
    hold_expired: bool,
    /// Until when the window scrolls fast, from its input pace.
    fast_until: Option<Instant>,
    hover: Option<usize>,
    /// The laid-out row and its segments' columns, for `laid_out`'s width,
    /// hover and theme generation.
    text: String,
    hits: Vec<HeaderHit>,
    laid_out: Option<(usize, Option<usize>, u64)>,
}

impl HeaderLine {
    /// The position the header follows now.
    fn anchor(&self) -> HeaderAnchor {
        HeaderAnchor::Point
    }

    /// Takes the window's pace: until when it scrolls fast, if it does.
    pub(super) fn note_pace(&mut self, fast_until: Option<Instant>) {
        self.fast_until = fast_until;
    }

    /// When the header must be refreshed although nothing else changed: the
    /// end of a hold, or of the fast scrolling that allows it.
    pub(super) fn due(&self) -> Option<Instant> {
        let hold = self.hold_until?;
        Some(self.fast_until.map_or(hold, |fast| hold.min(fast)))
    }

    /// Ends a hold that is due at `now`, whether or not a frame draws the
    /// header, so a frame that skips it (an overlay, a terminal too small)
    /// cannot leave a past deadline for the event loop to wake for. Returns
    /// whether a hold ended: the header shows the current state when next
    /// drawn.
    pub(super) fn expire(&mut self, now: Instant) -> bool {
        if self.due().is_none_or(|due| now < due) {
            return false;
        }
        self.hold_until = None;
        self.hold_expired = true;
        true
    }

    /// Updates the segments from the buffer's outline. Returns whether the
    /// header changed.
    pub(super) fn refresh(&mut self, outline: &dyn HeaderOutline, now: Instant) -> bool {
        self.chain.clear();
        let mut entry = outline.header_entry(self.anchor());
        while let Some(current) = entry {
            self.chain.push(current);
            entry = outline.outline_parent(current);
        }
        let mut count = 0;
        for &entry in self.chain.iter().rev() {
            if outline.entry_on_screen(entry) {
                continue;
            }
            if count == self.next.len() {
                self.next.push((0, 0, String::new()));
            }
            let segment = &mut self.next[count];
            segment.2.clear();
            (segment.0, segment.1) = outline.entry_segment(entry, &mut segment.2);
            count += 1;
        }
        self.next.truncate(count);
        if self.ready && self.next == self.shown {
            self.hold_until = None;
            self.hold_expired = false;
            return false;
        }
        let shrinking = self.next.len() < self.shown.len() && self.shown.starts_with(&self.next);
        let fast = self.fast_until.is_some_and(|until| now < until);
        if self.ready && shrinking && fast && !self.hold_expired && outline.header_may_hold() {
            let until = *self.hold_until.get_or_insert(now + HEADER_HOLD);
            if now < until {
                return false;
            }
        }
        std::mem::swap(&mut self.shown, &mut self.next);
        self.ready = true;
        self.hold_until = None;
        self.hold_expired = false;
        self.laid_out = None;
        true
    }

    /// Refreshes the header and draws its row at the top of `canvas`.
    pub(super) fn draw(
        &mut self,
        outline: &dyn HeaderOutline,
        canvas: &mut Canvas,
        width: usize,
        now: Instant,
    ) {
        self.refresh(outline, now);
        if self.shown.is_empty() {
            self.hits.clear();
            self.laid_out = None;
            if let Some(background) = faces::HEADER.bg {
                canvas.fill_background(0, 0, width, background);
            }
            return;
        }
        self.lay_out(width);
        canvas.text(0, 0, &self.text, width);
    }

    fn lay_out(&mut self, width: usize) {
        let key = Some((width, self.hover, faces::generation()));
        if self.laid_out != key {
            (self.text, self.hits) = layout(&self.shown, width, self.hover);
            self.laid_out = key;
        }
    }

    /// The segments on screen.
    #[cfg(test)]
    pub(super) fn segments(&self) -> &[Segment] {
        &self.shown
    }

    /// The target of the segment drawn at `column`.
    pub(super) fn hit(&self, column: usize) -> Option<usize> {
        self.hits
            .iter()
            .find(|hit| (hit.start..hit.end).contains(&column))
            .map(|hit| hit.offset)
    }

    pub(super) fn hover(&self) -> Option<usize> {
        self.hover
    }

    /// Underlines the segment with target `hover`. Returns whether that
    /// changed.
    pub(super) fn set_hover(&mut self, hover: Option<usize>) -> bool {
        let changed = self.hover != hover;
        self.hover = hover;
        changed
    }

    /// The row as it would be drawn at `width` now, and its segments'
    /// columns.
    #[cfg(test)]
    pub(super) fn row(
        &mut self,
        outline: &dyn HeaderOutline,
        width: usize,
        now: Instant,
    ) -> (String, Vec<HeaderHit>) {
        self.refresh(outline, now);
        if self.shown.is_empty() {
            return (String::new(), Vec::new());
        }
        self.lay_out(width);
        (self.text.clone(), self.hits.clone())
    }
}

/// The breadcrumb row for `segments` at `max_width` columns: labels shorten,
/// middle ones first, then middle segments drop, so the row fits.
fn layout(
    segments: &[Segment],
    max_width: usize,
    hover: Option<usize>,
) -> (String, Vec<HeaderHit>) {
    let mut shown = segments.to_vec();
    let width = |entries: &[Segment]| {
        entries
            .iter()
            .map(|entry| label_width(&entry.2))
            .sum::<usize>()
            + entries.len().saturating_sub(1) * 3
    };
    if width(&shown) > max_width {
        for entry in shown
            .iter_mut()
            .skip(1)
            .take(segments.len().saturating_sub(2))
        {
            entry.2 = shorten_label(&entry.2, 8);
        }
    }
    if width(&shown) > max_width {
        for entry in shown
            .iter_mut()
            .skip(1)
            .take(segments.len().saturating_sub(2))
        {
            entry.2 = shorten_label(&entry.2, 1);
        }
    }
    // Squeezed to a character each, the middle entries say nothing: drop
    // them, so the first and the current entry keep their names.
    while width(&shown) > max_width && shown.len() > 2 {
        shown.remove(1);
    }
    if width(&shown) > max_width && shown.len() > 1 {
        shown[0].2 = shorten_label(&shown[0].2, (max_width / 3).max(4));
        let last = shown.len() - 1;
        shown[last].2 = shorten_label(&shown[last].2, (max_width / 2).max(4));
    }
    while width(&shown) > max_width {
        let candidate = (0..shown.len())
            .filter(|index| label_width(&shown[*index].2) > 1)
            .max_by_key(|index| label_width(&shown[*index].2));
        if let Some(index) = candidate {
            let current = label_width(&shown[index].2);
            let excess = width(&shown) - max_width;
            shown[index].2 = shorten_label(&shown[index].2, current.saturating_sub(excess).max(1));
        } else if shown.len() > 1 {
            shown.remove(1);
        } else {
            break;
        }
    }
    let mut out = String::from(faces::HEADER.ansi);
    let mut hits = Vec::with_capacity(shown.len());
    let mut column = 0;
    for (index, (offset, level, label)) in shown.iter().enumerate() {
        if index > 0 {
            out.push_str(faces::HEADER_SEPARATOR.ansi);
            out.push_str(" › \x1b[0m");
            out.push_str(faces::HEADER.ansi);
            column += 3;
        }
        let start = column;
        out.push_str(heading_style(*level, false));
        if hover == Some(*offset) {
            out.push_str("\x1b[4m");
        }
        out.push_str(label);
        out.push_str("\x1b[0m");
        out.push_str(faces::HEADER.ansi);
        column += label_width(label);
        hits.push(HeaderHit {
            start,
            end: column,
            offset: *offset,
        });
    }
    out.push_str(&" ".repeat(max_width.saturating_sub(column)));
    out.push_str("\x1b[0m");
    (out, hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A nested outline, one entry per line: `(line, depth, parent)`.
    struct Outline {
        entries: Vec<(usize, usize, Option<usize>)>,
        point: usize,
        top: usize,
        rows: usize,
        holds: bool,
    }

    impl Outline {
        fn new() -> Self {
            // alpha (line 10) > inner (line 20); beta (line 60), top level.
            Self {
                entries: vec![(10, 1, None), (20, 2, Some(0)), (60, 1, None)],
                point: 25,
                top: 22,
                rows: 10,
                holds: true,
            }
        }
    }

    impl HeaderOutline for Outline {
        fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
            let index = self
                .entries
                .partition_point(|entry| entry.0 <= self.point)
                .checked_sub(1)?;
            // Point after alpha's body (line 40 on) is at top level.
            (self.point < 40 || index == 2).then_some(index)
        }

        fn outline_parent(&self, entry: usize) -> Option<usize> {
            self.entries[entry].2
        }

        fn entry_on_screen(&self, entry: usize) -> bool {
            (self.top..self.top + self.rows).contains(&self.entries[entry].0)
        }

        fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
            label.push_str(["alpha", "inner", "beta"][entry]);
            (self.entries[entry].0, self.entries[entry].1)
        }

        fn header_may_hold(&self) -> bool {
            self.holds
        }
    }

    fn labels(header: &HeaderLine) -> Vec<&str> {
        header
            .segments()
            .iter()
            .map(|segment| segment.2.as_str())
            .collect()
    }

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn names_the_enclosing_entries_whose_rows_are_off_screen() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        assert!(header.refresh(&outline, start));
        assert_eq!(labels(&header), ["alpha", "inner"]);
        outline.top = 15;
        assert!(header.refresh(&outline, start));
        assert_eq!(labels(&header), ["alpha"]);
        assert!(!header.refresh(&outline, start), "unchanged");
    }

    #[test]
    fn a_very_deep_breadcrumb_keeps_the_first_and_the_current_names() {
        let segments: Vec<Segment> = (1..=59)
            .map(|level| (level, level, format!("Level {level}")))
            .collect();
        for width in [100, 54, 30] {
            let (text, hits) = layout(&segments, width, None);
            let plain = crate::tui::strip_ansi(&text);
            assert_eq!(label_width(&plain), width, "{plain:?}");
            assert!(plain.starts_with("Level 1"), "{width}: {plain:?}");
            assert!(plain.trim_end().ends_with("Level 59"), "{width}: {plain:?}");
            assert_eq!(hits.last().map(|hit| hit.offset), Some(59));
        }
    }

    #[test]
    fn slow_motion_shows_a_shrinking_breadcrumb_at_once() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        header.refresh(&outline, start);
        // Not scrolling fast: point reaches top level, and the header
        // follows at once.
        header.note_pace(None);
        outline.point = 45;
        outline.top = 40;
        assert!(header.refresh(&outline, at(start, 10)));
        assert!(header.segments().is_empty());
        assert_eq!(header.due(), None);
        // Fast scrolling that has ended holds nothing either.
        outline.point = 25;
        outline.top = 22;
        header.refresh(&outline, at(start, 20));
        header.note_pace(Some(at(start, 30)));
        outline.top = 15;
        assert!(header.refresh(&outline, at(start, 30)));
        assert_eq!(labels(&header), ["alpha"]);
    }

    #[test]
    fn fast_scrolling_holds_a_shrinking_breadcrumb_for_the_hold() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        header.refresh(&outline, start);
        header.note_pace(Some(at(start, 1000)));
        // Point leaves alpha for top level while scrolling fast: held.
        outline.point = 45;
        outline.top = 40;
        let held = at(start, 10);
        assert!(!header.refresh(&outline, held));
        assert_eq!(labels(&header), ["alpha", "inner"]);
        assert_eq!(header.due(), Some(held + HEADER_HOLD));
        let last = held + HEADER_HOLD - Duration::from_millis(1);
        assert!(!header.refresh(&outline, last));
        assert!(header.refresh(&outline, held + HEADER_HOLD));
        assert!(header.segments().is_empty());
        assert_eq!(header.due(), None);
    }

    #[test]
    fn a_hold_ends_when_fast_scrolling_ends_or_the_breadcrumb_changes() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        header.refresh(&outline, start);
        header.note_pace(Some(at(start, 50)));
        outline.top = 15;
        assert!(!header.refresh(&outline, at(start, 10)));
        assert_eq!(
            header.due(),
            Some(at(start, 50)),
            "fast scrolling ends first"
        );
        assert!(header.refresh(&outline, at(start, 50)));
        assert_eq!(labels(&header), ["alpha"]);
        // A breadcrumb that grows or changes is never held.
        header.note_pace(Some(at(start, 1000)));
        outline.point = 25;
        outline.top = 40;
        assert!(header.refresh(&outline, at(start, 60)));
        assert_eq!(labels(&header), ["alpha", "inner"]);
        outline.point = 65;
        outline.top = 0;
        assert!(header.refresh(&outline, at(start, 70)));
        assert_eq!(labels(&header), ["beta"]);
    }

    #[test]
    fn a_due_hold_expires_without_a_refresh_and_is_not_held_again() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        header.refresh(&outline, start);
        header.note_pace(Some(at(start, 10_000)));
        outline.top = 15;
        assert!(!header.refresh(&outline, at(start, 10)));
        let due = at(start, 10) + HEADER_HOLD;
        assert!(!header.expire(due - Duration::from_millis(1)));
        assert_eq!(header.due(), Some(due));
        // A frame that does not draw the header: the hold still ends.
        assert!(header.expire(due));
        assert_eq!(header.due(), None);
        assert!(!header.expire(due + HEADER_HOLD));
        // Still scrolling fast, the next refresh shows the current state
        // instead of holding again.
        assert!(header.refresh(&outline, due + HEADER_HOLD));
        assert_eq!(labels(&header), ["alpha"]);
        assert_eq!(header.due(), None);
    }

    #[test]
    fn the_tree_is_never_held() {
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        header.refresh(&outline, start);
        header.note_pace(Some(at(start, 1000)));
        outline.holds = false;
        outline.top = 15;
        assert!(header.refresh(&outline, at(start, 10)));
        assert_eq!(labels(&header), ["alpha"]);
    }

    #[test]
    fn hits_follow_the_drawn_row() {
        let start = Instant::now();
        let outline = Outline::new();
        let mut header = HeaderLine::default();
        let (row, hits) = header.row(&outline, 80, start);
        assert!(row.contains("alpha"));
        assert_eq!(hits.len(), 2);
        assert_eq!(header.hit(hits[1].start), Some(20));
        assert_eq!(header.hit(79), None);
        assert!(header.set_hover(Some(20)));
        assert!(header.row(&outline, 80, start).0.contains("\x1b[4minner"));
    }
}
