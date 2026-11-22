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
//! The anchor is point at every input pace. A fast-scroll hold may retain a
//! shrinking breadcrumb only while point remains inside every held entry.

use super::canvas::{Canvas, Rect};
use super::label::{LabelFit, label_width};
use crate::faces;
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
    terminal: Option<usize>,
    start: usize,
    end: usize,
}

/// The outline question a header asks its buffer. The buffer answers from
/// the outline its major mode built; entries are indices into it.
pub(super) trait HeaderOutline {
    type Context<'a>: Default
    where
        Self: 'a;

    /// No lookup, walk or layout resolution. Uncached adapters may return None.
    fn header_inputs(&self, _anchor: HeaderAnchor) -> Option<HeaderInputs> {
        None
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
    fn header_entry<'a>(
        &'a self,
        anchor: HeaderAnchor,
        context: &Self::Context<'a>,
    ) -> Option<usize>;

    /// The entry that encloses `entry`.
    fn outline_parent<'a>(&'a self, entry: usize, context: &Self::Context<'a>) -> Option<usize>;

    /// Synthetic preamble entries are navigable outline data, not breadcrumbs.
    fn entry_is_preamble(&self, _entry: usize) -> bool {
        false
    }

    /// The row just past the complete opening line of the first outline entry
    /// that is not front matter. The window shows no header while its top is
    /// above that boundary (decision-header-bof). A narrowed window measures
    /// from its own node. `usize::MAX` retains a headerless region; `None`
    /// keeps ordinary header chrome without asserting a boundary, for a
    /// stand-in or a previously proved visible row whose extent is unavailable.
    /// This is independent of point, tree selection and breadcrumb holds.
    fn initial_headerless_end(&self, _body_width: usize) -> Option<usize> {
        None
    }

    /// Whether the entry's own row is on screen. The visibility policy
    /// decides whether to omit it.
    fn entry_on_screen<'a>(&'a self, entry: usize, context: &Self::Context<'a>) -> bool;

    /// The entry's target and depth; its label is written to `label`,
    /// which arrives empty.
    fn entry_segment<'a>(
        &'a self,
        entry: usize,
        label: &mut String,
        context: &Self::Context<'a>,
    ) -> (usize, usize);

    /// Prepared link spans in the label, absent on outlines without links.
    fn entry_links<'a>(
        &'a self,
        _entry: usize,
        _context: &Self::Context<'a>,
    ) -> Option<HeaderLinks> {
        None
    }

    /// Immutable preparation and heading identity for cached inline faces.
    /// None keeps the plain-label default; providers with faces supply a key.
    fn entry_face_key<'a>(
        &'a self,
        _entry: usize,
        _context: &Self::Context<'a>,
    ) -> Option<(crate::document::PreparedRevision, usize)> {
        None
    }

    /// Ordered disjoint faces in plain-label UTF-8 bytes, prepared only when
    /// the key changes. Providers retain no borrowed or window-local cells.
    /// This is appearance data, never source-hit authority.
    fn entry_faces<'a>(
        &'a self,
        _entry: usize,
        _label: &str,
        _faces: &mut Vec<HeaderFace>,
        _context: &Self::Context<'a>,
    ) {
    }

    /// Whether a shrinking breadcrumb may be held now: not while the
    /// header follows a tree selection instead of a scrolled window.
    fn header_may_hold(&self) -> bool {
        true
    }
}

/// A view lends its window's header line.
pub(super) trait HeaderAccess {
    fn header(&self) -> &HeaderLine;
    fn header_mut(&mut self) -> &mut HeaderLine;
}

/// A view that holds its window's header line over its own outline.
pub(super) trait WithHeader: HeaderOutline + HeaderAccess + Sized {
    /// Runs `run` on the header with the view as its outline: the header is
    /// taken out of the view for the call (the empty default allocates
    /// nothing) and put back after.
    fn with_header<R>(&mut self, run: impl FnOnce(&mut HeaderLine, &Self) -> R) -> R {
        let mut header = std::mem::take(self.header_mut());
        let result = run(&mut header, self);
        *self.header_mut() = header;
        result
    }
}

impl<T: HeaderOutline + HeaderAccess> WithHeader for T {}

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
    fn prepare<'a, O: HeaderOutline>(
        &mut self,
        index: usize,
        key: Option<(crate::document::PreparedRevision, usize, u64)>,
        outline: &'a O,
        entry: usize,
        label: &str,
        context: &O::Context<'a>,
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
                outline.entry_faces(entry, label, &mut faces, context);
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
    entries: Vec<usize>,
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
            self.entries.push(0);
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
            self.entries[index] = other.entries[index];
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
    held_label: String,
    ready: bool,
    reuse: Option<HeaderReuse>,
    /// When a held breadcrumb must show the current state.
    hold_until: Option<Instant>,
    /// A hold ended (`expire`) before a refresh showed the current state:
    /// the next refresh shows it and starts no new hold.
    hold_expired: bool,
    /// Until when the window scrolls fast, from its input pace.
    fast_until: Option<Instant>,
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
    pub(super) fn paint_identity<O: HeaderOutline>(
        &mut self,
        outline: &O,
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

    /// Takes the window's pace: until when it scrolls fast, if it does.
    pub(super) fn note_pace(&mut self, fast_until: Option<Instant>) {
        self.fast_until = fast_until;
    }

    /// When a held breadcrumb must be refreshed.
    pub(super) fn due(&self) -> Option<Instant> {
        match (self.hold_until, self.fast_until) {
            (Some(hold), Some(fast)) => Some(hold.min(fast)),
            (Some(hold), None) => Some(hold),
            (None, _) => None,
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
        true
    }

    /// Updates the segments from the buffer's outline. Returns whether the
    /// header changed.
    pub(super) fn refresh<O: HeaderOutline>(&mut self, outline: &O, now: Instant) -> bool {
        let context = O::Context::default();
        let anchor = HeaderAnchor::Point;
        let inputs = outline.header_inputs(anchor);
        let reusable = inputs.zip(self.reuse).filter(|(inputs, reuse)| {
            let same_context = HeaderInputs {
                top: reuse.inputs.top,
                ..*inputs
            };
            inputs.offset >= reuse.start
                && inputs.offset < reuse.end
                && super::window::LayoutKey::from(same_context)
                    == super::window::LayoutKey::from(reuse.inputs)
        });
        if let Some((inputs, mut reuse)) = reusable {
            debug_assert_eq!(self.chain.first().copied(), reuse.terminal);
            if inputs.top == reuse.inputs.top
                && !self.hold_expired
                && self.due().is_none_or(|due| now < due)
            {
                return false;
            }
            // A changed top affects visibility and the hold, not ancestry.
            reuse.inputs = inputs;
            self.reuse = Some(reuse);
        } else {
            self.reuse = None;
            self.chain.clear();
            let mut entry = outline.header_entry(anchor, &context);
            if let Some(inputs) = inputs {
                let range = match entry {
                    Some(terminal) => outline.header_node_range(terminal, inputs.offset),
                    // Without an outline node, exact same-line reuse remains safe.
                    None => Some((inputs.offset, inputs.offset.saturating_add(1))),
                };
                if let Some((start, end)) = range {
                    self.reuse = Some(HeaderReuse {
                        inputs,
                        terminal: entry,
                        start,
                        end,
                    });
                }
            }
            while let Some(current) = entry {
                self.chain.push(current);
                entry = outline.outline_parent(current, &context);
            }
        }
        match outline.header_visibility() {
            HeaderVisibility::Offscreen => self.collect::<true, O>(outline, &context),
            HeaderVisibility::Always => self.collect::<false, O>(outline, &context),
        }
        if self.ready
            && *self.next == *self.shown
            && self.next.links[..self.next.len] == self.shown.links[..self.shown.len]
            && self
                .cache
                .as_ref()
                .is_none_or(|faces| faces.next[..self.next.len] == faces.shown[..self.shown.len])
        {
            self.shown.entries[..self.shown.len]
                .copy_from_slice(&self.next.entries[..self.next.len]);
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
        // A retained entry must still be in point's current ancestry and still
        // name the same target and label, even after outline replacement.
        let mut ancestors = self.chain.iter().rev();
        let held_entries_match = shrinking
            && fast
            && (0..self.shown.len).all(|index| {
                let entry = self.shown.entries[index];
                if !ancestors.any(|&current| current == entry) {
                    return false;
                }
                self.held_label.clear();
                let (target, depth) = outline.entry_segment(entry, &mut self.held_label, &context);
                let shown = &self.shown[index];
                (target, depth, self.held_label.as_str()) == (shown.0, shown.1, shown.2.as_str())
                    && outline.entry_links(entry, &context) == self.shown.links[index]
            });
        if self.ready
            && shrinking
            && fast
            && held_entries_match
            && !self.hold_expired
            && outline.header_may_hold()
            && self.cache.as_ref().is_none_or(|faces| {
                let theme = crate::faces::generation();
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

    fn collect<'a, const HIDE_VISIBLE: bool, O: HeaderOutline>(
        &mut self,
        outline: &'a O,
        context: &O::Context<'a>,
    ) {
        self.next.clear();
        for &entry in self.chain.iter().rev() {
            if outline.entry_is_preamble(entry)
                || (HIDE_VISIBLE && outline.entry_on_screen(entry, context))
            {
                continue;
            }
            let segment = self.next.push();
            (segment.0, segment.1) = outline.entry_segment(entry, &mut segment.2, context);
            let index = self.next.len - 1;
            self.next.entries[index] = entry;
            self.next.links[index] = outline.entry_links(entry, context);
            let key = outline
                .entry_face_key(entry, context)
                .map(|(revision, heading)| (revision, heading, faces::generation()));
            if key.is_some() || self.cache.is_some() {
                let faces = self.cache.get_or_insert_with(Default::default);
                faces
                    .shown
                    .resize_with(self.shown.len.max(faces.shown.len()), Default::default);
                faces.prepare(
                    index,
                    key,
                    outline,
                    entry,
                    &self.next.slots[index].2,
                    context,
                );
            }
        }
        if let Some(faces) = self.cache.as_mut() {
            HeaderCache::release_unused(&mut faces.next[self.next.len..]);
        }
    }

    /// Refreshes the header and draws its row at the top of `canvas`.
    pub(super) fn draw<O: HeaderOutline>(
        &mut self,
        outline: &O,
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
        if let Some(hit) = self.link_hover.and_then(|column| self.embedded_hit(column)) {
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

    fn embedded_hit(&self, column: usize) -> Option<&EmbeddedHit> {
        super::segment_targets::hit(
            column,
            self.embedded_hits
                .iter()
                .map(|hit| (hit.start, hit.end, hit)),
        )
    }

    pub(super) fn embedded_at(&self, column: usize) -> bool {
        self.embedded_hit(column).is_some()
    }

    pub(super) fn link_hit(
        &self,
        column: usize,
        revision: &crate::document::PreparedRevision,
    ) -> Option<&crate::render::TitleLink> {
        let hit = self.embedded_hit(column)?;
        let facts = self.shown.links[hit.segment].as_ref()?;
        (&facts.revision == revision).then(|| &facts.links[hit.link])
    }

    /// The target of the segment drawn at `column`.
    pub(super) fn hit(&self, column: usize) -> Option<usize> {
        super::segment_targets::hit(
            column,
            self.hits.iter().map(|hit| (hit.start, hit.end, hit.offset)),
        )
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
            column.and_then(|column| self.embedded_hit(column).map(|hit| (hit.segment, hit.link)))
        };
        let link = column.filter(|&column| self.embedded_at(column));
        let heading = column
            .filter(|_| link.is_none())
            .and_then(|column| self.hit(column));
        let mut old = (self.hover, identity(self.link_hover));
        let changed = super::segment_targets::update(&mut old, (heading, identity(link)));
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
    pub(super) fn row<O: HeaderOutline>(
        &mut self,
        outline: &O,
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
mod tests;

#[cfg(test)]
mod input_cache_tests;
