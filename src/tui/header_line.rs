//! The header line: a minor mode every window runs over its buffer, as
//! Emacs's breadcrumb header lines and `which-function-mode` ask a major
//! mode's imenu index. The buffer answers the outline question through
//! [`HeaderOutline`]: which entry of the outline its major mode built (Org
//! headings, Markdown headings, tree-sitter symbols, `*log*` entries)
//! encloses the header's anchor, each entry's parent, and whether an
//! entry's own row is on screen. The header owns everything else: the
//! breadcrumb of the enclosing entries under an explicit visibility policy, the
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
//!
//! The anchor (user decision 2026-09-29): while the window scrolls fast
//! (a wheel run, held arrows, repeated paging) the header follows the
//! window's top row; once the fast scrolling ends it follows point again,
//! and it always follows point for motion that does not scroll fast.

use super::canvas::{Canvas, Rect};
use super::faces;
use super::label::{label_width, LabelFit};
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
    /// Point, or the tree's selection while the tree is shown.
    Point,
    /// The window's top row, while the window scrolls fast: the header
    /// follows the text on screen, as Emacs's `org-sticky-header` follows
    /// the window start, and returns to point when the scrolling stops.
    WindowStart,
}

/// Whether visible declarations still belong in the enclosing breadcrumb.
#[derive(Clone, Copy)]
pub(super) enum HeaderVisibility {
    Offscreen,
    Always,
}

/// Cheap immutable header facts. Offsets use the buffer's source coordinates;
/// geometry and generations invalidate both breadcrumb and layout decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeaderInputs {
    pub offset: usize,
    pub top: usize,
    pub projection: u64,
    pub outline: u64,
    pub folds: u64,
    pub narrowing: Option<(usize, usize)>,
    pub theme: u64,
    pub geometry: super::window::LayoutInputs,
    pub pending: bool,
    pub headerless: bool,
}

#[derive(Clone, Copy)]
struct HeaderReuse {
    inputs: HeaderInputs,
    anchor: HeaderAnchor,
    terminal: Option<usize>,
    start: usize,
    end: usize,
}

/// The outline question a header asks its buffer. The buffer answers from
/// the outline its major mode built; entries are indices into it.
pub(super) trait HeaderOutline {
    /// No lookup, walk or layout resolution. Uncached adapters may return None.
    fn header_inputs(&self, _anchor: HeaderAnchor) -> Option<HeaderInputs> {
        None
    }

    /// Exact anchor offset needed only after reuse fails. Window-start
    /// adapters may translate a projected row here rather than on every pass.
    fn header_anchor_offset(&self, anchor: HeaderAnchor) -> Option<usize> {
        self.header_inputs(anchor).map(|inputs| inputs.offset)
    }

    /// The interval containing the anchor in which this terminal node remains
    /// deepest. Child ranges bound it; compute only after a full entry lookup.
    fn header_node_range(&self, _entry: usize, _offset: usize) -> Option<(usize, usize)> {
        None
    }

    fn header_visibility(&self) -> HeaderVisibility {
        HeaderVisibility::Offscreen
    }

    /// The innermost outline entry enclosing `anchor`.
    fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize>;

    /// The entry that encloses `entry`.
    fn outline_parent(&self, entry: usize) -> Option<usize>;

    /// Synthetic preamble entries are navigable outline data, not breadcrumbs.
    fn entry_is_preamble(&self, _entry: usize) -> bool {
        false
    }

    /// The row just past the opening row of the first outline entry that is
    /// not front matter (`usize::MAX` without one): the window shows no
    /// header while its viewport top is above it (decision-header-bof).
    /// A narrowed window measures from its own node. `None` keeps an
    /// ordinary header row, for a stand-in view that is not the buffer's.
    /// This is independent of point, tree selection and breadcrumb holds.
    fn initial_headerless_end(&self) -> Option<usize> {
        None
    }

    /// Whether the entry's own row is on screen. The visibility policy
    /// decides whether to omit it.
    fn entry_on_screen(&self, entry: usize) -> bool;

    /// The entry's target and depth; its label is written to `label`,
    /// which arrives empty.
    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize);

    /// Prepared link spans in the label, absent on outlines without links.
    fn entry_links(&self, _entry: usize) -> Option<HeaderLinks> {
        None
    }

    /// Immutable preparation and heading identity for cached inline faces.
    /// None keeps the plain-label default; providers with faces supply a key.
    fn entry_face_key(&self, _entry: usize) -> Option<(crate::document::PreparedRevision, usize)> {
        None
    }

    /// Ordered disjoint faces in plain-label UTF-8 bytes, prepared only when
    /// the key changes. Providers retain no borrowed or window-local cells.
    /// This is appearance data, never source-hit authority.
    fn entry_faces(&self, _entry: usize, _label: &str, _faces: &mut Vec<HeaderFace>) {}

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

/// Immutable prepared links travel with the held label, including its snapshot.
#[derive(Clone, Debug, Eq)]
pub(super) struct HeaderLinks {
    pub(super) revision: crate::document::PreparedRevision,
    pub(super) links: std::sync::Arc<[crate::render::TitleLink]>,
    pub(super) label_prefix: usize,
}
impl PartialEq for HeaderLinks {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision
            && self.label_prefix == other.label_prefix
            && (std::sync::Arc::ptr_eq(&self.links, &other.links) || self.links == other.links)
    }
}

#[derive(Clone, Copy)]
struct EmbeddedHit {
    start: usize,
    end: usize,
    segment: usize,
    link: usize,
}

/// An inline layer over the heading face, in plain-label byte coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeaderFace {
    pub start: usize,
    pub end: usize,
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
}

#[derive(Default, PartialEq)]
struct HeadingFaces {
    key: Option<(crate::document::PreparedRevision, usize, u64)>,
    spans: Vec<HeaderFace>,
}

struct PreparedFaces {
    revision: crate::document::PreparedRevision,
    theme: u64,
    headings: rustc_hash::FxHashMap<usize, Vec<HeaderFace>>,
}

/// Cold fitting and appearance state stay behind one pointer: the generic header
/// accessor moves HeaderLine on every query, including wholly retained frames.
#[derive(Default)]
struct HeaderCache {
    next: Vec<HeadingFaces>,
    shown: Vec<HeadingFaces>,
    inline: Vec<HeaderFace>,
    prepared: Option<PreparedFaces>,
    fits: Vec<(usize, LabelFit)>,
}

impl HeaderCache {
    fn prepare(
        &mut self,
        index: usize,
        key: Option<(crate::document::PreparedRevision, usize, u64)>,
        outline: &dyn HeaderOutline,
        entry: usize,
        label: &str,
    ) {
        self.next
            .resize_with((index + 1).max(self.next.len()), Default::default);
        let cached = &mut self.next[index];
        if key == cached.key {
            return;
        }
        cached.spans.clear();
        if let Some((revision, heading, theme)) = &key {
            let cache = self.prepared.get_or_insert_with(|| PreparedFaces {
                revision: revision.clone(),
                theme: *theme,
                headings: rustc_hash::FxHashMap::default(),
            });
            if cache.revision != *revision || cache.theme != *theme {
                cache.headings.clear();
                cache.revision = revision.clone();
                cache.theme = *theme;
            }
            let faces = cache.headings.entry(*heading).or_insert_with(|| {
                let mut faces = Vec::new();
                outline.entry_faces(entry, label, &mut faces);
                faces
            });
            cached.spans.extend_from_slice(faces);
        }
        cached.key = key;
    }

    fn release_unused(slots: &mut [HeadingFaces]) {
        for cached in slots {
            cached.key = None;
            cached.spans.clear();
        }
    }

    fn show(&mut self, len: usize) {
        self.shown
            .resize_with(len.max(self.shown.len()), Default::default);
        for (shown, next) in self.shown[..len].iter_mut().zip(&self.next[..len]) {
            shown.key = next.key.clone();
            shown.spans.clear();
            shown.spans.extend_from_slice(&next.spans);
        }
        Self::release_unused(&mut self.shown[len..]);
    }
}

/// A breadcrumb's segments, in storage kept between refreshes: clearing
/// keeps every segment's label string, so a breadcrumb that shrinks and
/// grows again, or changes its labels, reuses them.
#[derive(Default)]
struct Breadcrumb {
    slots: Vec<Segment>,
    links: Vec<Option<HeaderLinks>>,
    len: usize,
}

impl Breadcrumb {
    fn clear(&mut self) {
        self.links[..self.len].fill(None);
        self.len = 0;
    }

    /// Appends a segment and returns it, its label empty.
    fn push(&mut self) -> &mut Segment {
        if self.len == self.slots.len() {
            self.slots.push((0, 0, String::new()));
            self.links.push(None);
        }
        let segment = &mut self.slots[self.len];
        self.len += 1;
        segment.2.clear();
        self.links[self.len - 1] = None;
        segment
    }

    /// Makes this breadcrumb a copy of `other`, in its own storage.
    fn copy_from(&mut self, other: &Self) {
        self.clear();
        for (index, (target, depth, label)) in other.iter().enumerate() {
            let segment = self.push();
            (segment.0, segment.1) = (*target, *depth);
            segment.2.push_str(label);
            self.links[index] = other.links[index].clone();
        }
    }
}

impl std::ops::Deref for Breadcrumb {
    type Target = [Segment];

    fn deref(&self) -> &[Segment] {
        &self.slots[..self.len]
    }
}

/// One window's header line.
#[derive(Default)]
pub(super) struct HeaderLine {
    paint_owner: Option<super::cell_map::PaintOwner>,
    revision: u64,
    /// The segments on screen.
    shown: Breadcrumb,
    /// The segments the buffer answers now.
    next: Breadcrumb,
    /// The enclosing entries, innermost first; kept to reuse its storage.
    chain: Vec<usize>,
    ready: bool,
    reuse: Option<HeaderReuse>,
    /// When a held breadcrumb must show the current state.
    hold_until: Option<Instant>,
    /// A hold ended (`expire`) before a refresh showed the current state:
    /// the next refresh shows it and starts no new hold.
    hold_expired: bool,
    /// Until when the window scrolls fast, from its input pace.
    fast_until: Option<Instant>,
    /// The last refresh followed the window's top row, so the end of the
    /// fast scrolling is a deadline: the next refresh follows point.
    at_window_start: bool,
    hover: Option<usize>,
    link_hover: Option<usize>,
    /// The laid-out row and its segments' columns, for `laid_out`'s width,
    /// hover and theme generation.
    text: String,
    hits: Vec<HeaderHit>,
    embedded_hits: Vec<EmbeddedHit>,
    cache: Option<Box<HeaderCache>>,
    /// Width, hover and theme of the cached layout.
    laid_out: Option<(usize, Option<usize>, u64)>,
}

impl HeaderLine {
    pub(super) fn paint_identity(
        &mut self,
        outline: &dyn HeaderOutline,
        now: Instant,
    ) -> Option<(super::cell_map::PaintOwner, u64)> {
        self.refresh(outline, now);
        (!self.has_hover()).then(|| {
            (
                self.paint_owner
                    .get_or_insert_with(Default::default)
                    .clone(),
                self.revision,
            )
        })
    }

    /// The position the header follows now.
    fn anchor(&self, now: Instant) -> HeaderAnchor {
        if self.fast_until.is_some_and(|until| now < until) {
            HeaderAnchor::WindowStart
        } else {
            HeaderAnchor::Point
        }
    }

    /// Takes the window's pace: until when it scrolls fast, if it does.
    pub(super) fn note_pace(&mut self, fast_until: Option<Instant>) {
        self.fast_until = fast_until;
    }

    /// When the header must be refreshed although nothing else changed: the
    /// end of a hold, or of the fast scrolling that allows it or that
    /// anchors the header to the window's top row.
    pub(super) fn due(&self) -> Option<Instant> {
        match (self.hold_until, self.fast_until) {
            (Some(hold), Some(fast)) => Some(hold.min(fast)),
            (Some(hold), None) => Some(hold),
            (None, fast) => fast.filter(|_| self.at_window_start),
        }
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
        self.reuse = None;
        self.hold_expired = self.hold_until.take().is_some();
        self.at_window_start = false;
        true
    }

    /// Updates the segments from the buffer's outline. Returns whether the
    /// header changed.
    pub(super) fn refresh(&mut self, outline: &dyn HeaderOutline, now: Instant) -> bool {
        let anchor = self.anchor(now);
        let inputs = outline.header_inputs(anchor);
        if !self.hold_expired && self.due().is_none_or(|due| now < due) {
            if let (Some(inputs), Some(reuse)) = (inputs, self.reuse) {
                debug_assert_eq!(self.chain.first().copied(), reuse.terminal);
                // Reject point/range and anchor changes before comparing the
                // cheap context facts, then the full responsive request.
                if anchor == reuse.anchor
                    && (anchor == HeaderAnchor::WindowStart
                        || (inputs.offset >= reuse.start && inputs.offset < reuse.end))
                    && super::window::LayoutKey::from(inputs)
                        == super::window::LayoutKey::from(reuse.inputs)
                {
                    return false;
                }
            }
        }
        self.reuse = None;
        self.chain.clear();
        self.at_window_start = anchor == HeaderAnchor::WindowStart;
        let mut entry = outline.header_entry(anchor);
        if let Some(inputs) = inputs {
            let range = match entry {
                Some(terminal) => outline
                    .header_anchor_offset(anchor)
                    .and_then(|offset| outline.header_node_range(terminal, offset)),
                // Without an outline node, exact same-line reuse remains safe.
                None => Some((inputs.offset, inputs.offset.saturating_add(1))),
            };
            if let Some((start, end)) = range {
                self.reuse = Some(HeaderReuse {
                    inputs,
                    anchor,
                    terminal: entry,
                    start,
                    end,
                });
            }
        }
        while let Some(current) = entry {
            self.chain.push(current);
            entry = outline.outline_parent(current);
        }
        match outline.header_visibility() {
            HeaderVisibility::Offscreen => self.collect::<true>(outline),
            HeaderVisibility::Always => self.collect::<false>(outline),
        }
        if self.ready
            && *self.next == *self.shown
            && self.next.links[..self.next.len] == self.shown.links[..self.shown.len]
            && self
                .cache
                .as_ref()
                .is_none_or(|faces| faces.next[..self.next.len] == faces.shown[..self.shown.len])
        {
            self.hold_until = None;
            self.hold_expired = false;
            return false;
        }
        let shrinking = self.next.len() < self.shown.len()
            && self.shown.starts_with(&self.next)
            && self.shown.links[..self.next.len] == self.next.links[..self.next.len]
            && self
                .cache
                .as_ref()
                .is_none_or(|faces| faces.shown[..self.next.len] == faces.next[..self.next.len]);
        let fast = self.fast_until.is_some_and(|until| now < until);
        if self.ready
            && shrinking
            && fast
            && !self.hold_expired
            && outline.header_may_hold()
            && self.cache.as_ref().is_none_or(|faces| {
                let theme = super::faces::generation();
                faces.shown[..self.shown.len].iter().all(|face| {
                    face.key
                        .as_ref()
                        .is_none_or(|(_, _, generation)| *generation == theme)
                })
            })
        {
            let until = *self.hold_until.get_or_insert(now + HEADER_HOLD);
            if now < until {
                return false;
            }
        }
        self.revision = self.revision.wrapping_add(1);
        self.shown.copy_from(&self.next);
        if let Some(faces) = self.cache.as_mut() {
            faces.show(self.shown.len);
        }
        self.ready = true;
        self.hold_until = None;
        self.hold_expired = false;
        self.laid_out = None;
        true
    }

    fn collect<const HIDE_VISIBLE: bool>(&mut self, outline: &dyn HeaderOutline) {
        self.next.clear();
        for &entry in self.chain.iter().rev() {
            if outline.entry_is_preamble(entry) || (HIDE_VISIBLE && outline.entry_on_screen(entry))
            {
                continue;
            }
            let segment = self.next.push();
            (segment.0, segment.1) = outline.entry_segment(entry, &mut segment.2);
            let index = self.next.len - 1;
            self.next.links[index] = outline.entry_links(entry);
            let key = outline
                .entry_face_key(entry)
                .map(|(revision, heading)| (revision, heading, faces::generation()));
            if key.is_some() || self.cache.is_some() {
                let faces = self.cache.get_or_insert_with(Default::default);
                faces
                    .shown
                    .resize_with(self.shown.len.max(faces.shown.len()), Default::default);
                faces.prepare(index, key, outline, entry, &self.next.slots[index].2);
            }
        }
        if let Some(faces) = self.cache.as_mut() {
            HeaderCache::release_unused(&mut faces.next[self.next.len..]);
        }
    }

    /// Refreshes the header and draws its row at the top of `canvas`.
    pub(super) fn draw(
        &mut self,
        outline: &dyn HeaderOutline,
        canvas: &mut Canvas,
        rect: Rect,
        now: Instant,
    ) {
        if rect.height == 0 {
            self.hits.clear();
            self.embedded_hits.clear();
            self.laid_out = None;
            return;
        }
        let mut region = canvas.region(rect);
        let canvas = &mut region;
        let width = rect.width;
        self.refresh(outline, now);
        if self.shown.is_empty() {
            self.hits.clear();
            self.embedded_hits.clear();
            self.laid_out = None;
            if let Some(background) = faces::HEADER.bg {
                canvas.fill_background(0, 0, width, background);
            }
            return;
        }
        self.lay_out(width);
        canvas.text(0, 0, &self.text, width);
        for face in self.cache.iter().flat_map(|faces| &faces.inline) {
            canvas.patch(
                0,
                face.start,
                face.end,
                super::canvas::Patch {
                    fg: face.fg,
                    bg: face.bg,
                    attrs: face.attrs,
                },
            );
        }
        let link_style = super::canvas::Patch::face(&faces::LINK);
        for hit in &self.embedded_hits {
            canvas.patch(0, hit.start, hit.end, link_style);
        }
        if let Some(hit) = self.link_hover.and_then(|column| {
            self.embedded_hits
                .iter()
                .find(|hit| (hit.start..hit.end).contains(&column))
        }) {
            canvas.patch(
                0,
                hit.start,
                hit.end,
                super::canvas::Patch::face(&faces::LINK_HOVER),
            );
        }
    }

    fn lay_out(&mut self, width: usize) {
        let key = Some((width, self.hover, faces::generation()));
        if self.laid_out != key {
            let cache = self.cache.get_or_insert_with(Default::default);
            cache
                .shown
                .resize_with(self.shown.len.max(cache.shown.len()), Default::default);
            layout(
                &self.shown,
                width,
                self.hover,
                &mut cache.fits,
                &mut self.text,
                &mut self.hits,
            );
            self.embedded_hits.clear();
            cache.inline.clear();
            for (&(index, fit), hit) in cache.fits.iter().zip(&self.hits) {
                let label = &self.shown[index].2;
                let visible_end = match fit {
                    LabelFit::Whole { .. } => label.len(),
                    LabelFit::Cut { end, .. } => end,
                };
                let mut scanned = 0;
                let mut cells = hit.start;
                for face in &cache.shown[index].spans {
                    let start = face.start.min(visible_end);
                    let end = face.end.min(visible_end);
                    if start >= end {
                        continue;
                    }
                    cells += label_width(&label[scanned..start]);
                    let start_cell = cells;
                    cells += label_width(&label[start..end]);
                    scanned = end;
                    if start_cell < cells {
                        cache.inline.push(HeaderFace {
                            start: start_cell,
                            end: cells,
                            ..*face
                        });
                    }
                }
                let Some(facts) = &self.shown.links[index] else {
                    continue;
                };
                // Producer facts are ordered, disjoint display spans. Scan each
                // surviving label byte once; hidden suffix facts cost nothing.
                let mut scanned = 0;
                let mut cells = hit.start;
                for (link, fact) in facts.links.iter().enumerate() {
                    let start = fact.plain.start + facts.label_prefix;
                    if start >= visible_end {
                        break;
                    }
                    let end = (fact.plain.end + facts.label_prefix).min(visible_end);
                    if start >= end || end > label.len() {
                        continue;
                    }
                    debug_assert!(scanned <= start);
                    cells += label_width(&label[scanned..start]);
                    let start_cell = cells;
                    cells += label_width(&label[start..end]);
                    let end_cell = cells.min(width);
                    scanned = end;
                    if start_cell < end_cell {
                        self.embedded_hits.push(EmbeddedHit {
                            start: start_cell,
                            end: end_cell,
                            segment: index,
                            link,
                        });
                    }
                }
            }
            self.laid_out = key;
        }
    }

    /// The segments on screen.
    #[cfg(test)]
    pub(super) fn segments(&self) -> &[Segment] {
        &self.shown
    }

    pub(super) fn embedded_at(&self, column: usize) -> bool {
        self.embedded_hits
            .iter()
            .any(|hit| (hit.start..hit.end).contains(&column))
    }

    pub(super) fn link_hit(
        &self,
        column: usize,
        revision: &crate::document::PreparedRevision,
    ) -> Option<&crate::render::TitleLink> {
        let hit = self
            .embedded_hits
            .iter()
            .find(|hit| (hit.start..hit.end).contains(&column))?;
        let facts = self.shown.links[hit.segment].as_ref()?;
        (&facts.revision == revision).then(|| &facts.links[hit.link])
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

    pub(super) fn has_hover(&self) -> bool {
        self.hover.is_some() || self.link_hover.is_some()
    }

    /// Hover the individual embedded link before the surrounding heading.
    pub(super) fn set_pointer_hover(&mut self, column: Option<usize>) -> bool {
        let identity = |column: Option<usize>| {
            column.and_then(|column| {
                self.embedded_hits
                    .iter()
                    .find(|hit| (hit.start..hit.end).contains(&column))
                    .map(|hit| (hit.segment, hit.link))
            })
        };
        let link = column.filter(|&column| self.embedded_at(column));
        let heading = column
            .filter(|_| link.is_none())
            .and_then(|column| self.hit(column));
        let changed = self.hover != heading || identity(self.link_hover) != identity(link);
        self.hover = heading;
        self.link_hover = link;
        changed
    }

    pub(super) fn hovered_link(
        &self,
        revision: &crate::document::PreparedRevision,
    ) -> Option<&crate::render::TitleLink> {
        self.link_hit(self.link_hover?, revision)
    }

    /// Underlines the segment with target `hover`. Returns whether that
    /// changed.
    pub(super) fn set_hover(&mut self, hover: Option<usize>) -> bool {
        let changed = self.hover != hover || self.link_hover.is_some();
        self.hover = hover;
        self.link_hover = None;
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
/// middle ones first, then middle segments drop, so the row fits. Written
/// to `out` with each segment's columns in `hits`; `fits` holds the shown
/// segments' indices and fits while laying out. All three keep their
/// storage between calls.
fn layout(
    segments: &[Segment],
    max_width: usize,
    hover: Option<usize>,
    fits: &mut Vec<(usize, LabelFit)>,
    out: &mut String,
    hits: &mut Vec<HeaderHit>,
) {
    let label = |index: usize| segments[index].2.as_str();
    fits.clear();
    fits.extend(segments.iter().enumerate().map(|(index, segment)| {
        (
            index,
            LabelFit::Whole {
                width: label_width(&segment.2),
            },
        )
    }));
    struct HeaderItems<'a> {
        segments: &'a [Segment],
        fits: &'a mut Vec<(usize, LabelFit)>,
    }
    impl super::window::MeasuredItems for HeaderItems<'_> {
        fn len(&self) -> usize {
            self.fits.len()
        }
        fn cells(&self, index: usize) -> usize {
            self.fits[index].1.width()
        }
        fn narrow(&mut self, index: usize, cells: usize) {
            let entry = &mut self.fits[index];
            if entry.1.width() > cells {
                entry.1 = LabelFit::of(&self.segments[entry.0].2, cells);
            }
        }
        fn remove(&mut self, index: usize) {
            self.fits.remove(index);
        }
    }
    super::window::ResponsivePolicy::fit_header(&mut HeaderItems { segments, fits }, max_width);
    out.clear();
    out.push_str(faces::HEADER.ansi);
    hits.clear();
    let mut column = 0;
    for (position, &(index, fit)) in fits.iter().enumerate() {
        let (offset, level, _) = &segments[index];
        if position > 0 {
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
        fit.push(out, label(index));
        out.push_str("\x1b[0m");
        out.push_str(faces::HEADER.ansi);
        column += fit.width();
        hits.push(HeaderHit {
            start,
            end: column,
            offset: *offset,
        });
    }
    for _ in column..max_width {
        out.push(' ');
    }
    out.push_str("\x1b[0m");
}

/// The breadcrumb row for `segments`, laid out with fresh storage.
#[cfg(test)]
fn laid_out(
    segments: &[Segment],
    max_width: usize,
    hover: Option<usize>,
) -> (String, Vec<HeaderHit>) {
    let (mut text, mut hits) = (String::new(), Vec::new());
    layout(
        segments,
        max_width,
        hover,
        &mut Vec::new(),
        &mut text,
        &mut hits,
    );
    (text, hits)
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
        fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize> {
            let line = match anchor {
                HeaderAnchor::Point => self.point,
                HeaderAnchor::WindowStart => self.top,
            };
            let index = self
                .entries
                .partition_point(|entry| entry.0 <= line)
                .checked_sub(1)?;
            // A line after alpha's body (line 40 on) is at top level.
            (line < 40 || index == 2).then_some(index)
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

    struct LinkedOutline {
        entry: Option<usize>,
        facts: [HeaderLinks; 2],
    }
    impl HeaderOutline for LinkedOutline {
        fn header_visibility(&self) -> HeaderVisibility {
            HeaderVisibility::Always
        }
        fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
            self.entry
        }
        fn outline_parent(&self, _: usize) -> Option<usize> {
            None
        }
        fn entry_on_screen(&self, _: usize) -> bool {
            false
        }
        fn entry_segment(&self, _: usize, label: &mut String) -> (usize, usize) {
            label.push_str("TODO Prefix :: 子-é same tail");
            (17, 1)
        }
        fn entry_links(&self, entry: usize) -> Option<HeaderLinks> {
            Some(self.facts[entry].clone())
        }
    }
    fn linked_outline() -> LinkedOutline {
        let doc = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* Heading\n",
            std::path::Path::new("links.org"),
        );
        let make = |target: &str| HeaderLinks {
            revision: doc.revision(),
            label_prefix: 5,
            links: vec![crate::render::TitleLink {
                plain: 10..16,
                target: target.into(),
                offset: 2,
            }]
            .into(),
        };
        LinkedOutline {
            entry: Some(0),
            facts: [make("file:a.org"), make("file:b.org")],
        }
    }
    #[test]
    fn inline_faces_are_cached_clipped_and_invalidated_independently_of_labels() {
        use std::cell::Cell;
        struct StyledOutline {
            revision: crate::document::PreparedRevision,
            preparations: Cell<usize>,
            heading: usize,
            visible: bool,
            colour: [u8; 3],
        }
        impl HeaderOutline for StyledOutline {
            fn header_visibility(&self) -> HeaderVisibility {
                HeaderVisibility::Always
            }
            fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
                self.visible.then_some(0)
            }
            fn outline_parent(&self, _: usize) -> Option<usize> {
                None
            }
            fn entry_on_screen(&self, _: usize) -> bool {
                false
            }
            fn entry_segment(&self, _: usize, label: &mut String) -> (usize, usize) {
                label.push_str("pré 界 ms tail");
                (self.heading, 1)
            }
            fn entry_face_key(
                &self,
                _: usize,
            ) -> Option<(crate::document::PreparedRevision, usize)> {
                Some((self.revision.clone(), self.heading))
            }
            fn entry_faces(&self, _: usize, label: &str, faces: &mut Vec<HeaderFace>) {
                self.preparations.set(self.preparations.get() + 1);
                let start = label.find("ms").unwrap();
                faces.push(HeaderFace {
                    start,
                    end: start + 2,
                    fg: Some(self.colour),
                    bg: None,
                    attrs: ov_render::Face::ITALIC,
                });
            }
        }
        let mut outline = StyledOutline {
            revision: crate::document::OutlineDocument::org("one").revision(),
            preparations: Cell::new(0),
            heading: 0,
            visible: true,
            colour: [17, 37, 59],
        };
        let now = Instant::now();
        let mut header = HeaderLine::default();
        let mut canvas = Canvas::new(100, 1);
        let rect = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 1,
        };
        header.draw(&outline, &mut canvas, rect, now);
        let start = label_width("pré 界 ");
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[start].fg),
            Some(outline.colour)
        );
        assert_ne!(canvas.row(0)[start].attrs & ov_render::Face::ITALIC, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                header.draw(&outline, &mut canvas, rect, now);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            outline.preparations.get(),
            1,
            "refresh misses also reuse faces"
        );
        let narrow = Rect {
            width: start + 2,
            ..rect
        };
        header.draw(&outline, &mut canvas, narrow, now);
        assert_eq!(
            outline.preparations.get(),
            1,
            "fitting does not prepare faces"
        );
        assert_eq!(
            canvas.row_text(0).chars().filter(|ch| *ch == '…').count(),
            1
        );
        assert_ne!(
            canvas.palette.rgb_of(canvas.row(0)[narrow.width - 1].fg),
            Some(outline.colour)
        );
        outline.heading = 1;
        header.draw(&outline, &mut canvas, rect, now);
        assert_eq!(outline.preparations.get(), 2);
        outline.heading = 0;
        header.draw(&outline, &mut canvas, rect, now);
        assert_eq!(
            outline.preparations.get(),
            2,
            "revisited headings stay prepared"
        );
        outline.revision = crate::document::OutlineDocument::org("two").revision();
        outline.colour = [71, 83, 97];
        header.draw(&outline, &mut canvas, rect, now);
        assert_eq!(outline.preparations.get(), 3);
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[start].fg),
            Some(outline.colour)
        );
        outline.visible = false;
        header.note_pace(Some(now + FAST_SCROLL_GAP));
        assert!(
            !header.refresh(&outline, now),
            "ordinary shrinking holds its snapshot"
        );
        faces::show_emphasis_markers();
        assert!(
            header.refresh(&outline, now),
            "a new theme cannot hold old RGB faces"
        );
        assert!(header.segments().is_empty());
        faces::activate(&[]);
    }

    #[test]
    fn embedded_header_links_keep_individual_faces_and_hover_without_allocations() {
        let mut outline = linked_outline();
        let mut links = outline.facts[0].links.to_vec();
        links.push(crate::render::TitleLink {
            plain: 17..21,
            target: "file:second.org".into(),
            offset: 30,
        });
        outline.facts[0].links = links.into();
        let now = Instant::now();
        let mut header = HeaderLine::default();
        let mut canvas = Canvas::new(100, 1);
        let rect = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 1,
        };
        header.draw(&outline, &mut canvas, rect, now);
        let first = header.embedded_hits[0].start;
        let second = header.embedded_hits[1].start;
        assert_eq!(canvas.row_text(0).trim(), "TODO Prefix :: 子-é same tail");
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[first].fg),
            faces::LINK.fg
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[second].fg),
            faces::LINK.fg
        );
        assert_eq!(canvas.row(0)[0].attrs & ov_render::Face::UNDERLINE, 0);
        assert_ne!(canvas.row(0)[first].attrs & ov_render::Face::UNDERLINE, 0);
        assert_ne!(canvas.row(0)[second].attrs & ov_render::Face::UNDERLINE, 0);
        for column in [first, second] {
            assert!(header.set_pointer_hover(Some(column)));
            assert_eq!(
                header.hover(),
                None,
                "embedded hover must not underline the headline"
            );
            header.draw(&outline, &mut canvas, rect, now);
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[column].bg),
                faces::LINK_HOVER.bg
            );
            let other = if column == first { second } else { first };
            assert_ne!(canvas.row(0)[other].bg, canvas.row(0)[column].bg);
            assert_ne!(canvas.row(0)[0].bg, canvas.row(0)[column].bg);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                for column in [first, second] {
                    header.set_pointer_hover(Some(column));
                    header.draw(&outline, &mut canvas, rect, now);
                }
            }
        });
        assert_eq!(allocations, 0);
        assert!(header.set_pointer_hover(Some(0)));
        assert_eq!(header.hover(), Some(17));
        assert!(header.set_pointer_hover(None));
        assert!(!header.has_hover());
        // Clipped labels paint only surviving link cells, never the ellipsis.
        let narrow = Rect {
            width: first + 2,
            ..rect
        };
        header.draw(&outline, &mut canvas, narrow, now);
        let last = narrow.width - 1;
        assert!(!header.embedded_at(last));
        assert_eq!(canvas.row(0)[last].attrs & ov_render::Face::UNDERLINE, 0);
    }

    #[test]
    fn embedded_links_keep_held_identity_and_reject_new_snapshots() {
        let mut outline = linked_outline();
        let mut header = HeaderLine::default();
        let now = Instant::now();
        header.refresh(&outline, now);
        header.lay_out(100);
        let revision = outline.facts[0].revision.clone();
        let column = header.embedded_hits[0].start;
        assert_eq!(
            header.link_hit(column, &revision).unwrap().target,
            "file:a.org"
        );
        assert_eq!(header.hit(0), Some(17));
        header.note_pace(Some(now + FAST_SCROLL_GAP));
        outline.entry = None;
        header.refresh(&outline, now);
        header.lay_out(100);
        assert_eq!(
            header.link_hit(column, &revision).unwrap().target,
            "file:a.org"
        );
        outline.entry = Some(1);
        assert!(header.refresh(&outline, now));
        header.lay_out(100);
        assert_eq!(
            header.link_hit(column, &revision).unwrap().target,
            "file:b.org"
        );
        let other = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* Other\n",
            std::path::Path::new("links.org"),
        );
        assert!(header.link_hit(column, &other.revision()).is_none());
        for width in 0..30 {
            header.lay_out(width);
            for hit in &header.embedded_hits {
                assert!(hit.end <= width);
                assert!(hit.start < hit.end);
            }
            // The fitted ellipsis is chrome, never part of an embedded target.
            if let Some((_, LabelFit::Cut { width: fitted, .. })) =
                header.cache.as_deref().expect("laid out").fits.first()
            {
                if *fitted > 0 {
                    assert!(header.link_hit(fitted - 1, &revision).is_none());
                }
            }
        }
    }
    #[test]
    fn cleared_and_shortened_breadcrumbs_release_inactive_link_snapshots() {
        let outline = linked_outline();
        let mut deep = Breadcrumb::default();
        for _ in 0..3 {
            deep.push().2.push_str("label");
            deep.links[deep.len - 1] = Some(outline.facts[0].clone());
        }
        let mut shown = Breadcrumb::default();
        shown.copy_from(&deep);
        deep.clear();
        assert!(deep.links.iter().all(Option::is_none));
        deep.push().2.push_str("short");
        shown.copy_from(&deep);
        assert_eq!(shown.len, 1);
        assert!(shown.links.iter().all(Option::is_none));
        assert_eq!(shown.slots.len(), 3, "reusable label storage survives");
    }

    #[test]
    fn warmed_linked_refresh_layout_and_holds_allocate_nothing() {
        let mut outline = linked_outline();
        let mut header = HeaderLine::default();
        let now = Instant::now();
        let run = |header: &mut HeaderLine, outline: &mut LinkedOutline| {
            for width in [100, 54] {
                for entry in [Some(0), Some(1), None, Some(0)] {
                    outline.entry = entry;
                    header.note_pace(Some(now + FAST_SCROLL_GAP));
                    header.refresh(outline, now);
                    header.lay_out(width);
                }
            }
        };
        run(&mut header, &mut outline);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                run(&mut header, &mut outline);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    #[ignore = "release affected-path measurement"]
    fn linked_header_layout_harness() {
        let mut outline = linked_outline();
        let now = Instant::now();
        for width in [100, 54] {
            let started = Instant::now();
            let mut total_allocations = 0;
            for _ in 0..1000 {
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    let mut header = HeaderLine::default();
                    header.refresh(&outline, now);
                    header.lay_out(width);
                    std::hint::black_box(header);
                });
                total_allocations += allocations;
            }
            println!(
                "linked_header_cold width={width} ns_per_layout={} allocations_per_layout={}",
                started.elapsed().as_nanos() / 1000,
                total_allocations / 1000
            );
            let mut header = HeaderLine::default();
            header.refresh(&outline, now);
            header.lay_out(width);
            let started = Instant::now();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..10000 {
                    outline.entry = Some(0);
                    header.refresh(&outline, now);
                    header.lay_out(width);
                    std::hint::black_box(&header);
                }
            });
            assert_eq!(allocations, 0);
            println!(
                "linked_header_warm width={width} ns_per_refresh={} allocations={allocations}",
                started.elapsed().as_nanos() / 10000
            );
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
    fn last_equal_width_header_is_narrowed_and_hits_follow_fitted_labels() {
        let segments = vec![(1, 1, "abcd".into()), (2, 2, "efgh".into())];
        let (text, hits) = laid_out(&segments, 10, None);
        assert_eq!(ov_text::strip_ansi(&text), "abcd › ef…");
        assert_eq!(
            (hits[0].start, hits[0].end, hits[1].start, hits[1].end),
            (0, 4, 7, 10)
        );
        let (tiny, hits) = laid_out(&segments, 0, None);
        assert!(!ov_text::strip_ansi(&tiny).is_empty());
        assert_eq!(
            hits.len(),
            1,
            "minimum one-cell label remains canvas-clipped"
        );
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
    fn document_headers_omit_visible_org_and_markdown_parents() {
        use crate::{
            document::OutlineDocument,
            mode::{MARKDOWN_MODE, ORG_MODE},
        };
        for (mode, source, filename) in [
            (&ORG_MODE, "* Parent\n** Child\nBody.\n", "header.org"),
            (&MARKDOWN_MODE, "# Parent\n## Child\nBody.\n", "header.md"),
        ] {
            let path = std::path::Path::new(filename);
            let document = OutlineDocument::from_source(mode, source, path);
            let mut app = super::super::App::from_document(&document, path, 100, 30);
            app.cursor = app
                .view
                .source_lines
                .iter()
                .position(|line| *line == Some(2))
                .unwrap();
            app.top = 0;
            let child = app.header_entry(HeaderAnchor::Point).unwrap();
            assert!(app.entry_on_screen(child));
            assert!(app.entry_on_screen(app.outline_parent(child).unwrap()));
            app.with_header(|header, app| {
                header.refresh(app, Instant::now());
                assert!(header.segments().is_empty());
            });
        }
    }

    #[test]
    fn a_changing_breadcrumb_draws_without_allocating_once_warm() {
        use crate::alloc_count::count_allocations;
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        let mut canvas = Canvas::new(80, 3);
        // (point, top): alpha > inner, then alpha, nothing, beta, and back;
        // at 80 columns and at 12, where the labels shorten.
        let states = [(25, 22), (25, 15), (45, 40), (65, 70), (25, 22)];
        let mut sweep = |header: &mut HeaderLine, canvas: &mut Canvas| {
            for width in [80, 12] {
                for (point, top) in states {
                    outline.point = point;
                    outline.top = top;
                    header.draw(
                        &outline,
                        canvas,
                        Rect {
                            x: 0,
                            y: 0,
                            width,
                            height: 1,
                        },
                        start,
                    );
                }
            }
        };
        sweep(&mut header, &mut canvas);
        let ((), count) = count_allocations(|| sweep(&mut header, &mut canvas));
        assert_eq!(count, 0, "a warm header allocated");
        assert_eq!(labels(&header), ["alpha", "inner"]);
    }

    #[test]
    fn a_very_deep_breadcrumb_keeps_the_first_and_the_current_names() {
        let segments: Vec<Segment> = (1..=59)
            .map(|level| (level, level, format!("Level {level}")))
            .collect();
        for width in [100, 54, 30] {
            let (text, hits) = laid_out(&segments, width, None);
            let plain = ov_text::strip_ansi(&text);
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
        assert_eq!(
            header.due(),
            Some(at(start, 1000)),
            "the top row anchor ends with the fast scrolling"
        );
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
        outline.top = 22;
        assert!(header.refresh(&outline, at(start, 60)));
        assert_eq!(labels(&header), ["alpha", "inner"]);
        outline.point = 65;
        outline.top = 65;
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
        assert_eq!(header.due(), Some(at(start, 10_000)));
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
    fn fast_scrolling_follows_the_top_row_and_stopping_returns_to_point() {
        let start = Instant::now();
        let mut outline = Outline::new();
        outline.holds = false;
        let mut header = HeaderLine::default();
        // At rest the header follows point (line 25: alpha > inner), though
        // the top row (line 65) is in beta.
        outline.top = 65;
        header.refresh(&outline, start);
        assert_eq!(header.due(), None);
        // Fast scrolling down: the top row's section, not point's. A line
        // 45 point is above any heading, which would be empty.
        outline.point = 45;
        header.note_pace(Some(at(start, 150)));
        outline.top = 62;
        assert!(header.refresh(&outline, at(start, 50)));
        assert_eq!(labels(&header), ["beta"]);
        // Fast scrolling up leaves point on the bottom row; the header
        // still shows the top row's section.
        outline.point = 70;
        outline.top = 22;
        assert!(header.refresh(&outline, at(start, 60)));
        assert_eq!(labels(&header), ["alpha", "inner"]);
        // The end of the fast scrolling is a deadline, with no hold.
        assert_eq!(header.due(), Some(at(start, 150)));
        assert!(!header.expire(at(start, 149)));
        assert!(header.expire(at(start, 150)));
        assert_eq!(header.due(), None, "no further wakeup");
        // The next refresh follows point: beta (line 70).
        assert!(header.refresh(&outline, at(start, 150)));
        assert_eq!(labels(&header), ["beta"]);
        // Without scrolling fast, the top row never matters.
        header.note_pace(None);
        outline.top = 22;
        assert!(!header.refresh(&outline, at(start, 160)));
        assert_eq!(header.due(), None);
    }

    #[test]
    fn a_warm_header_follows_the_top_row_without_allocating() {
        use crate::alloc_count::count_allocations;
        let start = Instant::now();
        let mut outline = Outline::new();
        let mut header = HeaderLine::default();
        let mut canvas = Canvas::new(80, 3);
        let rect = Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 1,
        };
        let mut sweep = |header: &mut HeaderLine, canvas: &mut Canvas| {
            for (fast, top) in [(true, 22), (true, 65), (false, 65), (true, 22), (false, 22)] {
                outline.top = top;
                header.note_pace(fast.then(|| at(start, 100)));
                header.draw(&outline, canvas, rect, start);
                header.expire(at(start, 100));
            }
        };
        sweep(&mut header, &mut canvas);
        let ((), count) = count_allocations(|| sweep(&mut header, &mut canvas));
        assert_eq!(count, 0, "a warm header allocated");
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

#[cfg(test)]
mod input_cache_tests {
    use super::*;
    use crate::tui::window::{
        BodyMinimum, CandidateCapacity, LayoutCache, LayoutRequest, PanelSpace, ResponsivePolicy,
    };
    use crate::tui::ScreenSize;
    use std::cell::Cell;

    fn inputs(width: usize) -> HeaderInputs {
        HeaderInputs {
            offset: 120,
            top: 12,
            projection: 1,
            outline: 2,
            folds: 3,
            narrowing: None,
            theme: 4,
            geometry: request(width).into(),
            pending: false,
            headerless: false,
        }
    }

    fn request(width: usize) -> LayoutRequest {
        LayoutRequest::for_screen(
            ScreenSize { width, height: 30 },
            PanelSpace {
                active: false,
                capacity: CandidateCapacity::Exact(0),
            },
            BodyMinimum(1),
            false,
        )
    }

    struct Outline {
        inputs: Cell<HeaderInputs>,
        lookups: Cell<usize>,
        visibility: Cell<usize>,
        ranges: Cell<usize>,
    }

    impl HeaderOutline for Outline {
        fn header_inputs(&self, _: HeaderAnchor) -> Option<HeaderInputs> {
            Some(self.inputs.get())
        }
        fn header_entry(&self, _: HeaderAnchor) -> Option<usize> {
            self.lookups.set(self.lookups.get() + 1);
            Some(match self.inputs.get().offset {
                200..300 => 1,
                400..500 => 2,
                _ => 0,
            })
        }
        fn header_node_range(&self, entry: usize, offset: usize) -> Option<(usize, usize)> {
            self.ranges.set(self.ranges.get() + 1);
            Some(match entry {
                1 => (200, 300),
                2 => (400, 500),
                _ if offset < 200 => (100, 200),
                _ if offset < 400 => (300, 400),
                _ => (500, 900),
            })
        }
        fn outline_parent(&self, entry: usize) -> Option<usize> {
            (entry != 0).then_some(0)
        }
        fn entry_on_screen(&self, _: usize) -> bool {
            self.visibility.set(self.visibility.get() + 1);
            false
        }
        fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
            label.push_str(["parent", "first child", "second child"][entry]);
            (entry, entry + 1)
        }
    }

    fn outline(width: usize) -> Outline {
        Outline {
            inputs: Cell::new(inputs(width)),
            lookups: Cell::new(0),
            visibility: Cell::new(0),
            ranges: Cell::new(0),
        }
    }

    #[test]
    fn header_range_reuses_only_the_same_deepest_node() {
        for width in [100, 54] {
            let outline = outline(width);
            let mut header = HeaderLine::default();
            let now = Instant::now();
            assert!(header.refresh(&outline, now));
            for (offset, expected_node, expected_lookups) in [
                (130, 0, 1),
                (220, 1, 2),
                (250, 1, 2),
                (420, 2, 3),
                (450, 2, 3),
                (600, 0, 4),
                (650, 0, 4),
            ] {
                let before = (
                    outline.lookups.get(),
                    outline.visibility.get(),
                    outline.ranges.get(),
                );
                let mut inputs = outline.inputs.get();
                inputs.offset = offset;
                outline.inputs.set(inputs);
                header.refresh(&outline, now);
                assert_eq!(outline.lookups.get(), expected_lookups);
                assert_eq!(header.reuse.unwrap().terminal, Some(expected_node));
                if before.0 == expected_lookups {
                    assert_eq!(
                        (
                            outline.lookups.get(),
                            outline.visibility.get(),
                            outline.ranges.get()
                        ),
                        before
                    );
                }
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for offset in 650..700 {
                    let mut inputs = outline.inputs.get();
                    inputs.offset = offset;
                    outline.inputs.set(inputs);
                    assert!(!header.refresh(&outline, now));
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(outline.lookups.get(), 4);
        }
    }

    #[test]
    fn every_header_and_layout_input_invalidates_without_allocating() {
        let outline = outline(100);
        let now = Instant::now();
        let mut header = HeaderLine::default();
        header.refresh(&outline, now);
        let cache = LayoutCache::<crate::tui::window::LayoutKey>::default();
        let resolves = Cell::new(0);
        let resolve = || {
            resolves.set(resolves.get() + 1);
            ResponsivePolicy::resolve(request(100))
        };
        cache.get(outline.inputs.get().into(), resolve);
        let mut changed = outline.inputs.get();
        let mut keys = Vec::new();
        changed.offset += 1;
        keys.push(changed); // Point stays out of the layout key.
        changed.top += 1;
        keys.push(changed);
        changed.projection += 1;
        keys.push(changed);
        changed.outline += 1;
        keys.push(changed);
        changed.folds += 1;
        keys.push(changed);
        changed.narrowing = Some((100, 900));
        keys.push(changed);
        changed.theme += 1;
        keys.push(changed);
        changed.geometry = request(54).into();
        keys.push(changed);
        changed.pending = true;
        keys.push(changed);
        changed.headerless = true;
        keys.push(changed);
        for (index, key) in keys.iter().copied().enumerate() {
            outline.inputs.set(key);
            let before = outline.lookups.get();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                cache.get(key.into(), resolve);
                cache.get(key.into(), resolve);
                header.refresh(&outline, now);
                assert!(!header.refresh(&outline, now));
            });
            assert_eq!(allocations, 0);
            assert_eq!(resolves.get(), index + 1);
            assert_eq!(outline.lookups.get(), before + usize::from(index != 0));
        }
        let before = outline.lookups.get();
        header.note_pace(Some(now + HEADER_HOLD));
        header.refresh(&outline, now);
        assert_eq!(outline.lookups.get(), before + 1);
        header.refresh(&outline, now + HEADER_HOLD);
        assert_eq!(outline.lookups.get(), before + 2);
    }
}
