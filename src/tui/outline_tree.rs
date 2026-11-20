//! One outline tree controller, over the entries a buffer exposes.
#[cfg(test)]
use super::Canvas;
use super::canvas::{Patch, RowCanvas};
use super::current_line::{CurrentLineFrame, CurrentLineOptions};
use super::keymap::Command;
use super::message_log::Echo;
use super::motion::{
    MotionOptions, Move, Moved, OutlineLevels, OutlineMotion, PointMotion, RecenterCycle,
    WindowRows,
};
use super::search_ui::{self, QueryEdit, SearchKeyAction, SearchSelection, match_patch_with};
use super::{Orderless, half_page};
use crate::faces;
use crate::folds::{DepthText, Folds};
use crate::glyph_width::visible_width;
use crate::retirement::Retired;
use crate::worker::WorkerPermit;
use crossterm::event::KeyEvent;
use std::hash::Hash;
use std::{
    borrow::Cow,
    ops::Range,
    time::{Duration, Instant},
};

/// A prepared label and the optional decoration inserted at a byte boundary.
pub(super) struct TreeLabelParts<'a> {
    pub text: &'a str,
    pub insertion: usize,
    pub decoration: &'a str,
}

impl TreeLabelParts<'_> {
    fn compose(&self, text: &mut String) {
        text.clear();
        text.push_str(&self.text[..self.insertion]);
        text.push_str(self.decoration);
        text.push_str(&self.text[self.insertion..]);
    }
}

pub(super) trait TreeEntries: OutlineLevels {
    /// Whether the current search has complete matching facts.
    fn search_ready(&self) -> bool {
        true
    }
    /// Cached styled row, including the mode's fold marker; the canvas clips to width.
    fn styled_row(&self, entry: usize) -> &str;
    /// Anchor in the buffer's existing coordinate system (byte offset or source line).
    fn source_anchor(&self, entry: usize) -> Option<usize>;
    /// Prepared character spans, for projections whose search text differs from labels.
    fn prepared_matches(&self, _entry: usize) -> Option<&[(usize, usize)]> {
        None
    }
    /// The face of match spans on rows other than the selected one.
    fn match_face(&self) -> faces::FaceId {
        faces::SEARCH_MATCH
    }
    fn hovered_link(&self, _entry: usize) -> Option<(usize, usize)> {
        None
    }
    fn gutter(&self, _entry: usize) -> TreeGutter {
        TreeGutter::default()
    }
    fn label_end(&self, entry: usize) -> usize {
        visible_width(self.styled_row(entry))
    }
    fn search_text(&self, entry: usize) -> Cow<'_, str> {
        if let Some(parts) = self.label_parts(entry) {
            if parts.decoration.is_empty() {
                return parts.text.into();
            }
            let mut text = String::with_capacity(parts.text.len() + parts.decoration.len());
            parts.compose(&mut text);
            return text.into();
        }
        pere_text::strip_ansi(self.styled_row(entry)).into()
    }
    /// Prepared text and decoration facts, when the provider retains labels.
    fn label_parts(&self, _entry: usize) -> Option<TreeLabelParts<'_>> {
        None
    }
    /// Match prepared parts using the caller's reusable scratch.
    fn search_matches(&self, entry: usize, matcher: &Orderless, scratch: &mut String) -> bool {
        let Some(parts) = self.label_parts(entry) else {
            return matcher.matches(&*self.search_text(entry));
        };
        if parts.decoration.is_empty() {
            return matcher.matches(parts.text);
        }
        parts.compose(scratch);
        matcher.matches(scratch.as_str())
    }
}

/// Immutable facts supplied by an outline for preparing its search labels.
pub(super) trait TreeLabelSnapshot: Send + 'static {
    type Key: Clone + PartialEq;
    type Labels: Send + 'static;

    fn key(&self) -> Self::Key;
    fn prepare(self, permit: &WorkerPermit) -> Result<Self::Labels, String>;
}

/// The tree's single cancellable preparation and its compatibility key.
pub(super) struct TreeLabelWork<S: TreeLabelSnapshot> {
    pending: Option<(S::Key, crate::worker::WorkerJob<S::Labels>)>,
    failed: Option<(S::Key, String)>,
}

impl<S: TreeLabelSnapshot> Default for TreeLabelWork<S> {
    fn default() -> Self {
        Self {
            pending: None,
            failed: None,
        }
    }
}

pub(super) enum TreeLabelResult<T> {
    Pending,
    Ready(T),
    Failed(String),
    Stale,
}

impl<S: TreeLabelSnapshot> TreeLabelWork<S> {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn result_ready(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(_, job)| job.result_ready())
    }

    pub fn cancel(&mut self) {
        self.pending = None;
        self.failed = None;
    }

    pub fn request(&mut self, snapshot: S) -> bool {
        let key = snapshot.key();
        if self.pending.as_ref().is_some_and(|(old, _)| *old == key) {
            return true;
        }
        if self.failed.as_ref().is_some_and(|(old, _)| *old == key) {
            return false;
        }
        self.failed = None;
        self.pending = Some((
            key,
            crate::worker::WorkerJob::spawn_waking("Tree labels", move |permit| {
                snapshot.prepare(permit)
            }),
        ));
        true
    }

    pub fn poll(&mut self, current: &S::Key) -> TreeLabelResult<S::Labels> {
        let Some((key, job)) = &self.pending else {
            return TreeLabelResult::Stale;
        };
        if key != current {
            self.pending = None;
            return TreeLabelResult::Stale;
        }
        let Some(result) = job.poll() else {
            return TreeLabelResult::Pending;
        };
        let (key, _) = self.pending.take().unwrap();
        match result {
            Ok(labels) => TreeLabelResult::Ready(labels),
            Err(error) => {
                self.failed = Some((key, error.clone()));
                TreeLabelResult::Failed(error)
            }
        }
    }

    #[cfg(test)]
    pub fn wait_ready(&mut self) {
        self.pending.as_mut().unwrap().1.wait_ready();
    }
}

/// Optional decoration painted in the existing first tree cell.
#[derive(Clone, Copy, Default)]
pub(crate) struct TreeGutter {
    pub background: Option<[u8; 3]>,
    pub marker: Option<char>,
}

pub(super) fn fold_depth_plan<K: Copy + Eq + Hash>(
    headings: &[(K, usize)],
    current: &Folds<K>,
    command: Command,
) -> Folds<K> {
    let deepest = headings.iter().map(|(_, level)| *level).max().unwrap_or(1);
    let now = current.shown_depth(headings.iter().copied());
    let shown = match command {
        Command::FoldLevel(level) => usize::from(level),
        Command::FoldMoreLevels => (now + 1).min(deepest),
        Command::FoldFewerLevels => now.saturating_sub(1).max(1),
        _ => return current.clone(),
    };
    if shown == 0 {
        Folds::new()
    } else {
        Folds::to_depth(headings.iter().copied(), shown, DepthText::Shown)
    }
}

/// Fold coordinates and eligibility supplied by a buffer's outline.
pub(super) trait OutlineFoldEntries: OutlineLevels {
    type Key: Copy;
    fn fold_key(&self, entry: usize) -> Self::Key;
    fn has_parent(&self, entry: usize) -> bool {
        self.parent(entry, 0..entry).is_some()
    }
    fn foldable(&self, _entry: usize) -> bool {
        true
    }
}

/// Fold every descendant, leaving its root open. A nested leaf has no
/// children; a top-level leaf or absent selection applies to the supplied
/// whole-outline scope. The UI owner applies edits to its existing fold store.
pub(super) fn fold_children<O: OutlineFoldEntries>(
    outline: &O,
    selected: Option<usize>,
    fold: bool,
    in_scope: impl Fn(usize) -> bool,
    mut set: impl FnMut(O::Key, bool),
) -> bool {
    let subtree = selected.map(|index| (index, outline.subtree_end(index)));
    let (root, entries) = match subtree {
        Some((index, end)) if end > index + 1 => (Some(index), index + 1..end),
        Some((index, _)) if outline.has_parent(index) => return false,
        _ => (None, 0..outline.entry_count()),
    };
    if let Some(root) = root {
        set(outline.fold_key(root), false);
    }
    for entry in entries {
        if (root.is_some() || in_scope(entry)) && outline.foldable(entry) {
            set(outline.fold_key(entry), fold);
        }
    }
    true
}

/// Small data questions for adding a buffer's preamble to its outline.
pub(super) trait PreambleEntry: Sized {
    fn start(&self) -> usize;
    fn level(&self) -> usize;
    fn preamble(label: &'static str, start: usize, end: usize, level: usize) -> Self;
    fn shift_parent(&mut self) {}
}

/// Insert an ordinary outline entry before the first parsed entry. Tree rows,
/// isearch and heading pickers then share the same indices and source anchor.
pub(super) fn include_preamble<E: PreambleEntry>(
    entries: &mut Vec<E>,
    mode: &'static pere_core::mode::MajorMode,
    start: usize,
) -> bool {
    let Some(first) = entries.first().filter(|entry| entry.start() > start) else {
        return false;
    };
    let end = first.start();
    let level = entries.iter().map(PreambleEntry::level).min().unwrap();
    let entry = E::preamble(
        mode.outline_presentation().front_matter_label(),
        start,
        end,
        level,
    );
    for entry in entries.iter_mut() {
        entry.shift_parent();
    }
    entries.insert(0, entry);
    true
}

/// Dense fold visibility over the buffer's outline entries.
#[derive(Default)]
pub(super) struct TreeProjection {
    visible: Option<Vec<usize>>,
}
impl TreeProjection {
    /// Rebuild only when contents folds change; drawing and movement use
    /// this dense projection without walking hidden descendants.
    pub fn rebuild(
        &mut self,
        outline: &dyn OutlineLevels,
        mut folded: impl FnMut(usize) -> bool,
    ) -> bool {
        let visible = self.visible.get_or_insert_with(Vec::new);
        let mut written = 0;
        let mut changed = false;
        let mut hidden_below = None;
        for node in 0..outline.entry_count() {
            let level = outline.entry_level(node);
            if hidden_below.is_some_and(|parent| level > parent) {
                continue;
            }
            if let Some(slot) = visible.get_mut(written) {
                changed |= *slot != node;
                *slot = node;
            } else {
                changed = true;
                visible.push(node);
            }
            written += 1;
            hidden_below = folded(node).then_some(level);
        }
        changed |= visible.len() != written;
        visible.truncate(written);
        changed
    }
    pub fn count(&self, nodes: usize) -> usize {
        self.visible.as_ref().map_or(nodes, Vec::len)
    }
    pub fn entry(&self, node: usize) -> usize {
        self.visible.as_ref().map_or(node, |visible| {
            visible
                .partition_point(|candidate| *candidate <= node)
                .saturating_sub(1)
        })
    }
    pub fn node(&self, entry: usize) -> Option<usize> {
        match &self.visible {
            Some(visible) => visible.get(entry).copied(),
            None => Some(entry),
        }
    }
}

/// A preamble entry's shared presentation, independent of tree projection.
/// A mode exposes semantic spans; all outline surfaces share the presentation.
pub(super) trait OutlineLabel {
    fn label(&self, qualified: bool) -> &str;
    fn label_spans(&self, qualified: bool) -> &[pere_syntax::outline::LabelSpan];
    fn is_preamble(&self) -> bool;
}

pub(super) fn write_label(entry: &impl OutlineLabel, qualified: bool, text: &mut String) {
    let label = entry.label(qualified);
    if entry.is_preamble() {
        write_preamble(label, text);
        return;
    }
    let mut start = 0;
    for span in entry.label_spans(qualified) {
        if span.bytes.start < start || label.get(span.bytes.clone()).is_none() {
            continue;
        }
        if start < span.bytes.start {
            text.push_str(faces::OUTLINE_SYMBOL.ansi);
            text.push_str(&label[start..span.bytes.start]);
        }
        let face = match span.role {
            pere_syntax::outline::LabelRole::Keyword => faces::OUTLINE_KEYWORD,
            pere_syntax::outline::LabelRole::Name => faces::OUTLINE_SYMBOL,
        };
        text.push_str(face.ansi);
        text.push_str(&label[span.bytes.clone()]);
        start = span.bytes.end;
    }
    if start < label.len() {
        text.push_str(faces::OUTLINE_SYMBOL.ansi);
        text.push_str(&label[start..]);
    }
    text.push_str("\x1b[0m");
}

pub(super) fn write_preamble(label: &str, text: &mut String) {
    text.push_str(crate::faces::OUTLINE_FRONT_MATTER.ansi);
    text.push_str(label);
    text.push_str("\x1b[0m");
}

pub(super) use crate::source_outline::OutlineExtents;
use crate::source_outline::entries_started_by;

/// In an uncontained gap, select the following entry. Within an enclosing
/// parent, only a following child takes precedence over that parent.
pub(super) fn following_entry(
    outline: &dyn OutlineExtents,
    point: usize,
    enclosing: Option<usize>,
) -> Option<usize> {
    let low = entries_started_by(outline, point);
    let previous = low.checked_sub(1)?;
    if outline.entry_end(previous) >= point {
        return enclosing.or(Some(previous));
    }
    if low < outline.entry_count()
        && enclosing.is_none_or(|parent| outline.entry_level(low) > outline.entry_level(parent))
    {
        Some(low)
    } else {
        enclosing.or(Some(previous))
    }
}

#[derive(Clone, Copy)]
pub(super) struct TreeViewport {
    pub body_start: usize,
    pub height: usize,
    pub width: usize,
}

/// Ownership is explicit even while buffers and windows still share a view object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompanionOwner {
    Buffer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TreeQueryId(u64);

#[derive(Clone, Copy)]
enum TreeSearchReadiness {
    Ready(TreeQueryId),
    Pending(TreeQueryId),
    Failed(TreeQueryId),
}

pub(super) struct Companion {
    pub owner: CompanionOwner,
    pub tree: OutlineTree,
    pub search: Option<TreeSearch>,
    pub shown: bool,
    pub origin: Option<super::Mark>,
    pub previewed: Option<usize>,
    pub accepting: bool,
    pub hide_after_accept: bool,
    query_id: TreeQueryId,
    search_readiness: TreeSearchReadiness,
}
impl Companion {
    pub fn new(count: usize) -> Self {
        Self {
            owner: CompanionOwner::Buffer,
            tree: OutlineTree::new(count),
            search: None,
            shown: false,
            origin: None,
            previewed: None,
            accepting: false,
            hide_after_accept: false,
            query_id: TreeQueryId::default(),
            search_readiness: TreeSearchReadiness::Ready(TreeQueryId::default()),
        }
    }
    pub fn search_ready(&self) -> bool {
        match self.search_readiness {
            TreeSearchReadiness::Ready(id) => id == self.query_id,
            TreeSearchReadiness::Pending(id) | TreeSearchReadiness::Failed(id) => {
                debug_assert_eq!(id, self.query_id);
                false
            }
        }
    }
    pub fn search_pending(&self) -> bool {
        matches!(self.search_readiness, TreeSearchReadiness::Pending(id) if id == self.query_id)
    }
    pub fn query_changed(&mut self) {
        self.query_id.0 = self.query_id.0.wrapping_add(1);
        self.search_readiness = TreeSearchReadiness::Pending(self.query_id);
    }
    pub fn query_ready(&mut self) {
        self.search_readiness = TreeSearchReadiness::Ready(self.query_id);
    }
    pub fn query_failed(&mut self) {
        self.search_readiness = TreeSearchReadiness::Failed(self.query_id);
    }
    /// A node click explicitly requests a preview, even if focus entry
    /// already selected that row without moving contents.
    pub fn click(
        &mut self,
        cell: (usize, usize),
        viewport: TreeViewport,
        end: usize,
        now: Instant,
        consume_double: bool,
    ) -> bool {
        if self.search.is_some() && !self.search_ready() {
            return false;
        }
        let double = self
            .tree
            .click(cell, viewport, end, now, consume_double)
            .is_some();
        if double || self.tree.last_click.is_some() {
            self.previewed = None;
        }
        double
    }
}
impl std::ops::Deref for Companion {
    type Target = OutlineTree;
    fn deref(&self) -> &OutlineTree {
        debug_assert_eq!(self.owner, CompanionOwner::Buffer);
        &self.tree
    }
}
impl std::ops::DerefMut for Companion {
    fn deref_mut(&mut self) -> &mut OutlineTree {
        &mut self.tree
    }
}

/// What tree rows are rendered for: outline generation, tree width, theme
/// generation and heading-display settings.
pub(super) type TreeRowsKey = (u64, usize, u64, Option<crate::render::HeadingDisplay>);

/// One cache configuration; empty slots are rendered only as they enter the viewport.
#[derive(Default, Debug)]
pub(super) struct TreeRows {
    pub lines: Vec<String>,
    key: Option<TreeRowsKey>,
    complete: bool,
    /// Rows rendered since this cache was created.
    #[cfg(test)]
    pub builds: usize,
    /// Batched [`TreeRows::fill`] calls since this cache was created.
    #[cfg(test)]
    pub batches: usize,
}
impl TreeRows {
    #[cfg(test)]
    pub fn from_lines(lines: Vec<String>) -> Self {
        Self {
            lines,
            ..Self::default()
        }
    }
    pub fn configure(
        &mut self,
        count: usize,
        generation: u64,
        width: usize,
        theme: u64,
        headings: Option<crate::render::HeadingDisplay>,
    ) {
        let key = (generation, width, theme, headings);
        if self.key == Some(key) && self.lines.len() == count {
            return;
        }
        self.lines.resize_with(count, String::new);
        self.lines.truncate(count);
        for line in &mut self.lines {
            line.clear();
        }
        self.key = Some(key);
        self.complete = false;
    }
    pub fn complete_for(&self, key: TreeRowsKey, count: usize) -> bool {
        self.complete && self.key == Some(key) && self.lines.len() == count
    }
    pub fn mark_complete(&mut self) {
        self.complete = true;
    }
    pub fn install_complete(&mut self, key: TreeRowsKey, lines: Vec<String>) {
        #[cfg(test)]
        {
            let built = lines.iter().filter(|line| !line.is_empty()).count();
            self.builds += built;
            self.batches += built;
        }
        let old = std::mem::replace(&mut self.lines, lines);
        if !old.is_empty() {
            drop(Retired::new(old));
        }
        self.key = Some(key);
        self.complete = true;
    }
    /// The rows of `rows` whose slots are still empty, in the given order.
    /// Nothing is allocated when every slot is filled.
    pub fn missing(&self, rows: impl IntoIterator<Item = usize>) -> Vec<usize> {
        rows.into_iter()
            .filter(|row| self.lines[*row].is_empty())
            .collect()
    }
    /// Store the texts of `rows`, rendered together in one batch.
    pub fn fill(&mut self, rows: &[usize], texts: impl IntoIterator<Item = String>) {
        let mut filled = 0;
        for (row, text) in rows.iter().zip(texts) {
            self.lines[*row] = text;
            filled += 1;
        }
        debug_assert_eq!(filled, rows.len(), "one text per row");
        #[cfg(test)]
        {
            self.builds += filled;
            self.batches += 1;
        }
    }
    pub fn prepare(&mut self, range: Range<usize>, mut render: impl FnMut(usize, &mut String)) {
        for row in range {
            let text = &mut self.lines[row];
            if text.is_empty() {
                render(row, text);
                #[cfg(test)]
                {
                    self.builds += 1;
                }
            }
        }
    }
}
impl std::ops::Deref for TreeRows {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.lines
    }
}

/// The shared tree painter's selection presentation.
#[derive(Clone, Copy)]
pub(super) enum TreeSelection {
    CurrentLine,
    Marker,
    MarkerPlainRoot,
    None,
}

pub(super) struct TreeDrawing {
    pub focused: bool,
    pub active: bool,
    pub selection: TreeSelection,
}

pub(super) struct OutlineTree {
    pub cursor: usize,
    pub top: usize,
    pub range_start: usize,
    pub range_end: usize,
    pub recenter: RecenterCycle,
    pub last_click: Option<((usize, usize), usize, Instant)>,
    staged_paint: Option<(usize, usize)>,
    accepted_paint: Option<(usize, usize)>,
    staged_extents: Vec<(usize, usize)>,
    accepted_extents: Vec<(usize, usize)>,
}
impl OutlineTree {
    pub fn new(count: usize) -> Self {
        Self {
            cursor: 0,
            top: 0,
            range_start: 0,
            range_end: count,
            recenter: RecenterCycle::default(),
            last_click: None,
            staged_paint: None,
            accepted_paint: None,
            staged_extents: Vec::new(),
            accepted_extents: Vec::new(),
        }
    }
    pub fn transfer_paint_from(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.staged_paint, &mut old.staged_paint);
        std::mem::swap(&mut self.accepted_paint, &mut old.accepted_paint);
        std::mem::swap(&mut self.staged_extents, &mut old.staged_extents);
        std::mem::swap(&mut self.accepted_extents, &mut old.accepted_extents);
    }
    pub fn discard_staged_paint(&mut self) {
        self.staged_paint = None;
    }
    /// Record the existing painter's extents for link-bearing rows only.
    pub fn take_paint_extents(&mut self) -> Vec<(usize, usize)> {
        let mut extents = std::mem::take(&mut self.staged_extents);
        extents.clear();
        extents
    }
    pub fn stage_paint_extents(&mut self, width: usize, extents: Vec<(usize, usize)>) {
        self.staged_paint = Some((self.top, width));
        self.staged_extents = extents;
    }
    pub fn commit_paint_extents(&mut self, presented: bool) {
        if !presented {
            self.accepted_paint = None;
            self.staged_paint = None;
            return;
        }
        if let Some(paint) = self.staged_paint.take() {
            self.accepted_paint = Some(paint);
            std::mem::swap(&mut self.staged_extents, &mut self.accepted_extents);
        }
    }
    pub fn painted_end(&self, row: usize, width: usize) -> Option<usize> {
        (self.accepted_paint == Some((self.top, width))).then_some(())?;
        self.accepted_extents
            .iter()
            .find_map(|&(entry, end)| (entry == row).then_some(end))
    }
    /// The entry painted at a viewport row, excluding chrome and empty rows.
    pub fn row_at(&self, screen_row: usize, viewport: TreeViewport, end: usize) -> Option<usize> {
        let offset = screen_row.checked_sub(viewport.body_start)?;
        if offset >= viewport.height {
            return None;
        }
        let row = self.top.checked_add(offset)?;
        (row >= self.range_start && row < end.min(self.range_end)).then_some(row)
    }
    /// Take a timely second click on the first click's screen cell.
    pub fn double_click(
        &mut self,
        cell: (usize, usize),
        now: Instant,
        consume: bool,
    ) -> Option<usize> {
        let (previous, row, at) = self.last_click?;
        if previous != cell || now.saturating_duration_since(at) > Duration::from_millis(400) {
            self.last_click = None;
            return None;
        }
        self.last_click = if consume {
            None
        } else {
            Some((cell, row, now))
        };
        self.cursor = row;
        Some(row)
    }

    /// Select a visible row; return the first row on a timely second click.
    pub fn click(
        &mut self,
        cell: (usize, usize),
        viewport: TreeViewport,
        end: usize,
        now: Instant,
        consume_double: bool,
    ) -> Option<usize> {
        if let Some(row) = self.double_click(cell, now, consume_double) {
            return Some(row);
        }
        let Some(row) = self.row_at(cell.1, viewport, end) else {
            self.last_click = None;
            return None;
        };
        self.cursor = row;
        self.last_click = Some((cell, row, now));
        None
    }
    /// Draw the visible rows. `focused` is keyboard focus in the tree;
    /// `active` whether its window is the selected one, whose selected row
    /// takes the current-line face, an unselected window's the inactive one.
    pub fn draw<E: TreeEntries>(
        &self,
        entries: &E,
        canvas: &mut impl RowCanvas,
        viewport: TreeViewport,
        search: Option<&TreeSearch>,
        focused: bool,
        active: bool,
    ) {
        self.draw_with_selection(
            entries,
            canvas,
            viewport,
            search,
            TreeDrawing {
                focused,
                active,
                selection: TreeSelection::CurrentLine,
            },
        );
    }

    pub fn draw_with_selection<E: TreeEntries>(
        &self,
        entries: &E,
        canvas: &mut impl RowCanvas,
        viewport: TreeViewport,
        search: Option<&TreeSearch>,
        drawing: TreeDrawing,
    ) -> Option<(usize, usize)> {
        self.draw_recording(entries, canvas, viewport, search, drawing, |_, _| {})
    }

    /// Report each row's painted text extent, which stops before a cut
    /// row's `…`, from the same clipped text operation.
    pub fn draw_recording<E: TreeEntries>(
        &self,
        entries: &E,
        canvas: &mut impl RowCanvas,
        viewport: TreeViewport,
        search: Option<&TreeSearch>,
        drawing: TreeDrawing,
        mut record: impl FnMut(usize, usize),
    ) -> Option<(usize, usize)> {
        let TreeDrawing {
            focused,
            active,
            selection,
        } = drawing;
        let TreeViewport {
            body_start,
            height,
            width,
        } = viewport;
        let matcher = search
            .filter(|_| entries.search_ready())
            .filter(|s| !s.query.is_empty())
            .map(|s| Orderless::new(&s.query));
        let line =
            CurrentLineFrame::always(CurrentLineOptions::TREE, search.is_some()).in_window(active);
        let end = self.range_end.min(entries.entry_count());
        let other_match = entries.match_face().get();
        let mut first_painted = None;
        for row in self.top..(self.top + height).min(end) {
            let y = body_start + row - self.top;
            let text = entries.styled_row(row);
            // A row that does not fit ends with `…`. `painted` covers every
            // drawn cell for faces; the recorded `extent`, which bounds
            // pointer targets, stops before the `…`, so it never targets
            // text the `…` hides.
            let ends = canvas.text_mapped_elided_ends(y, 0, text, width);
            let (painted, extent) = (ends.painted, ends.text);
            record(row, extent);
            if first_painted.is_none() {
                first_painted = Some((row, extent));
            }
            let selected = row == self.cursor;
            let gutter = entries.gutter(row);
            let patch = match_patch_with(selected, other_match);
            if let Some(spans) = entries.prepared_matches(row) {
                canvas.patch_chars(y, spans, patch);
            } else if let Some(matcher) = &matcher {
                canvas.patch_chars(y, &matcher.ranges(&pere_text::strip_ansi(text)), patch);
            }
            if selected {
                match selection {
                    TreeSelection::CurrentLine => line.draw(canvas, y, width),
                    TreeSelection::Marker | TreeSelection::MarkerPlainRoot => {
                        canvas.text_mapped(y, 0, "›", width.min(1));
                    }
                    TreeSelection::None => {}
                }
            } else if gutter.marker == Some('!') {
                canvas.text_mapped(y, 0, "!", width.min(1));
            }
            let face = if !focused {
                Some(&faces::OUTLINE_INACTIVE)
            } else if selected
                && !matches!(selection, TreeSelection::None)
                && !(row == 0 && matches!(selection, TreeSelection::MarkerPlainRoot))
            {
                Some(&faces::OUTLINE_SELECTED_ACTIVE)
            } else {
                None
            };
            if let Some(face) = face {
                canvas.patch(y, 0, painted, Patch::face(face));
            }
            if let Some((start, end)) = entries.hovered_link(row) {
                canvas.patch(
                    y,
                    start.min(painted),
                    end.min(painted),
                    Patch::face(&faces::LINK_HOVER),
                );
            }
            if let Some(background) = gutter.background {
                canvas.patch(
                    y,
                    0,
                    1,
                    Patch {
                        fg: None,
                        bg: Some(background),
                        attrs: 0,
                    },
                );
            }
        }
        first_painted
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TreeSearch {
    pub query: String,
    pub input_cursor: usize,
    pub matches: Vec<usize>,
    pub selected: usize,
    pub origin_cursor: usize,
    pub origin_top: usize,
    pub direction: isize,
}
impl SearchSelection for TreeSearch {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}
impl TreeSearch {
    pub(super) fn refresh_checked<E: TreeEntries + ?Sized>(
        &mut self,
        entries: &E,
        range: Range<usize>,
        origin: usize,
        clamp: bool,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let matcher = Orderless::new(&self.query);
        self.matches.clear();
        let mut scratch = String::new();
        if !clamp || !self.query.is_empty() {
            for row in range {
                check()?;
                if entries.search_matches(row, &matcher, &mut scratch) {
                    self.matches.push(row);
                }
            }
        }
        self.select_from_origin(origin, clamp);
        Ok(())
    }
    pub fn select_from_origin(&mut self, origin: usize, clamp: bool) {
        self.selected = if self.direction < 0 {
            self.matches
                .partition_point(|&row| row <= origin)
                .checked_sub(1)
                .unwrap_or(if clamp {
                    0
                } else {
                    self.matches.len().saturating_sub(1)
                })
        } else {
            let next = self.matches.partition_point(|&row| row < origin);
            if next < self.matches.len() {
                next
            } else if clamp {
                self.matches.len().saturating_sub(1)
            } else {
                0
            }
        };
    }
}

/// Shared lifecycle for search in a summoned outline tree.
pub(super) trait TreeSearchOwner {
    fn search_companion(&mut self) -> Option<&mut Companion>;
    fn search_window(&mut self) -> Option<TreeWindow<'_>>;
    type Snapshot: TreeLabelSnapshot;
    fn label_work(&mut self) -> Option<&mut TreeLabelWork<Self::Snapshot>>;
    fn label_key(&self) -> Option<<Self::Snapshot as TreeLabelSnapshot>::Key>;
    fn label_snapshot(&self, key: <Self::Snapshot as TreeLabelSnapshot>::Key) -> Self::Snapshot;
    fn labels_complete(&self, key: &<Self::Snapshot as TreeLabelSnapshot>::Key) -> bool;
    fn install_labels(
        &mut self,
        key: <Self::Snapshot as TreeLabelSnapshot>::Key,
        labels: <Self::Snapshot as TreeLabelSnapshot>::Labels,
    );
    fn prepare_labels_checked(&mut self, permit: &WorkerPermit) -> Result<(), String>;
    fn with_search_entries<R>(&self, f: impl FnOnce(&dyn TreeEntries, Range<usize>) -> R) -> R;
    fn search_origin(&self, search: &TreeSearch) -> usize;
    fn search_clamps(&self) -> bool;
    fn search_echo(&mut self) -> &mut Option<Echo>;

    fn cancel_label_work(&mut self) {
        if let Some(work) = self.label_work() {
            work.cancel();
        }
    }

    fn refresh_tree_search(&mut self) {
        let Some(companion) = self.search_companion() else {
            return;
        };
        if companion.search.is_none() {
            self.cancel_label_work();
            return;
        }
        companion.query_changed();
        let Some(key) = self.label_key() else { return };
        if self.labels_complete(&key) {
            self.refresh_tree_search_matches(true, None)
                .expect("interactive tree search cannot be cancelled");
        } else {
            let snapshot = self.label_snapshot(key);
            if self
                .label_work()
                .is_some_and(|work| !work.request(snapshot))
                && let Some(companion) = self.search_companion()
            {
                companion.query_failed();
            }
        }
    }

    fn poll_search_labels(&mut self) -> bool {
        if self.label_work().is_none_or(|work| !work.pending()) {
            return false;
        }
        let Some(key) = self.label_key() else {
            return false;
        };
        let Some(work) = self.label_work() else {
            return false;
        };
        match work.poll(&key) {
            TreeLabelResult::Pending => false,
            TreeLabelResult::Ready(labels) => {
                self.install_labels(key, labels);
                self.refresh_tree_search_matches(true, None)
                    .expect("interactive tree search cannot be cancelled");
                true
            }
            TreeLabelResult::Stale => {
                self.refresh_tree_search();
                true
            }
            TreeLabelResult::Failed(error) => {
                if let Some(companion) = self.search_companion() {
                    companion.query_failed();
                }
                *self.search_echo() = Some(format!("Tree search: {error}").into());
                true
            }
        }
    }

    fn refresh_tree_search_matches(
        &mut self,
        preview: bool,
        permit: Option<&WorkerPermit>,
    ) -> Result<(), String> {
        if self
            .search_companion()
            .is_none_or(|tree| tree.search.is_none())
        {
            return Ok(());
        }
        if let Some(permit) = permit {
            self.prepare_labels_checked(permit)?;
        }
        let Some(mut search) = self.search_companion().and_then(|tree| tree.search.take()) else {
            return Ok(());
        };
        let origin = self.search_origin(&search);
        let clamp = self.search_clamps();
        let result = self.with_search_entries(|entries, range| {
            search.refresh_checked(entries, range, origin, clamp, || {
                if let Some(permit) = permit {
                    permit.check()
                } else {
                    Ok(())
                }
            })
        });
        if let Some(companion) = self.search_companion() {
            companion.search = Some(search);
        }
        result?;
        self.publish_tree_search(preview, false);
        Ok(())
    }

    fn publish_tree_search(&mut self, preview: bool, select_origin: bool) {
        if select_origin {
            let Some(search) = self.search_companion().and_then(|tree| tree.search.take()) else {
                return;
            };
            let origin = self.search_origin(&search);
            let clamp = self.search_clamps();
            let mut search = search;
            search.select_from_origin(origin, clamp);
            if let Some(companion) = self.search_companion() {
                companion.search = Some(search);
            }
        }
        let Some(companion) = self.search_companion() else {
            return;
        };
        let row = companion
            .search
            .as_ref()
            .and_then(|search| search.matches.get(search.selected))
            .copied();
        companion.query_ready();
        if preview && let Some(row) = row {
            self.place_tree_search_match(row);
        }
    }
    fn after_search_jump(&mut self) {}
    fn after_search_start(&mut self) {}

    fn start_tree_search(&mut self, reverse: bool) {
        let Some(companion) = self.search_companion() else {
            return;
        };
        companion.query_ready();
        companion.search = Some(TreeSearch {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin_cursor: companion.tree.cursor,
            origin_top: companion.tree.top,
            direction: if reverse { -1 } else { 1 },
        });
        self.after_search_start();
    }

    fn set_tree_search(&mut self, search: Option<TreeSearch>) {
        if search.is_none() {
            self.cancel_label_work();
        }
        if let Some(companion) = self.search_companion() {
            companion.query_ready();
            companion.search = search;
        } else {
            debug_assert!(search.is_none());
        }
    }

    fn clear_tree_search(&mut self) -> Option<TreeSearch> {
        self.cancel_label_work();
        let companion = self.search_companion()?;
        companion.query_ready();
        companion.search.take()
    }

    fn place_tree_search_match(&mut self, row: usize) {
        if let Some(mut window) = self.search_window() {
            window.tree.cursor = row;
            window.place_jump();
        }
        self.after_search_jump();
    }

    fn move_tree_search(&mut self, select: impl FnOnce(&mut TreeSearch) -> bool) {
        let Some(companion) = self.search_companion() else {
            return;
        };
        if !companion.search_ready() {
            return;
        }
        let Some(search) = companion.search.as_mut() else {
            return;
        };
        let moved = select(search);
        if let Some(row) = search.matches.get(search.selected).copied()
            && (moved || companion.tree.cursor != row)
        {
            self.place_tree_search_match(row);
        }
    }

    fn tree_search_step(&mut self, amount: isize, wrap: bool) {
        self.move_tree_search(|search| search.step(amount, wrap));
    }

    fn tree_search_endpoint(&mut self, last: bool) {
        self.move_tree_search(|search| search.select_endpoint(last));
    }

    fn page_tree_search(&mut self, direction: isize) {
        let Some(rows) = self.search_window().map(|window| window.height) else {
            return;
        };
        self.tree_search_step(direction * half_page(rows) as isize, false);
    }

    fn tree_search_named_command(&mut self, command: Command) -> bool {
        let Some(companion) = self.search_companion() else {
            return false;
        };
        let direction = match command {
            Command::IsearchForward | Command::IsearchReverse => {
                companion.tree.recenter.reset();
                let direction = if command == Command::IsearchReverse {
                    -1
                } else {
                    1
                };
                if let Some(search) = &mut companion.search {
                    search.direction = direction;
                    self.tree_search_step(direction, false);
                } else {
                    self.start_tree_search(direction < 0);
                }
                return true;
            }
            Command::PageDown | Command::HalfPageDown | Command::HalfPageUp
                if companion.search.is_some() =>
            {
                companion.tree.recenter.reset();
                if command == Command::HalfPageUp {
                    -1
                } else {
                    1
                }
            }
            _ => return false,
        };
        self.page_tree_search(direction);
        true
    }

    fn apply_tree_search_action(
        &mut self,
        action: SearchKeyAction,
        command: Option<Command>,
        key: Option<KeyEvent>,
    ) {
        match action {
            SearchKeyAction::Recenter => {
                if let Some(mut tree) = self.search_window() {
                    tree.recenter();
                }
            }
            SearchKeyAction::Cancel => {
                if let Some(search) = self.clear_tree_search()
                    && let Some(companion) = self.search_companion()
                {
                    companion.tree.cursor = search.origin_cursor;
                    companion.tree.top = search.origin_top;
                }
            }
            SearchKeyAction::Accept => {
                if self
                    .search_companion()
                    .is_some_and(|tree| tree.search_ready())
                {
                    self.clear_tree_search();
                }
            }
            SearchKeyAction::Direction(direction) => {
                if let Some(search) = self
                    .search_companion()
                    .and_then(|tree| tree.search.as_mut())
                {
                    search.direction = direction as isize;
                }
                self.tree_search_step(direction as isize, false);
            }
            SearchKeyAction::Endpoint(last) => self.tree_search_endpoint(last),
            SearchKeyAction::Step { amount, wrap } => self.tree_search_step(amount, wrap),
            SearchKeyAction::Page(amount) => self.tree_search_step(amount, false),
            SearchKeyAction::Edit | SearchKeyAction::EditCommand(_) => {
                let changed = self
                    .search_companion()
                    .and_then(|tree| tree.search.as_mut())
                    .is_some_and(|search| {
                        if matches!(action, SearchKeyAction::Edit) {
                            key.is_some_and(|key| {
                                search_ui::edit_query(
                                    &mut search.query,
                                    &mut search.input_cursor,
                                    key,
                                ) == QueryEdit::Changed
                            })
                        } else {
                            search_ui::edit_search_query(
                                &mut search.query,
                                &mut search.input_cursor,
                                command,
                                key,
                            ) == QueryEdit::Changed
                        }
                    });
                if changed {
                    self.refresh_tree_search();
                }
            }
            SearchKeyAction::Complete | SearchKeyAction::Ignore => {}
        }
    }
}

pub(super) struct TreeWindow<'a> {
    pub tree: &'a mut OutlineTree,
    pub entries: &'a dyn OutlineLevels,
    pub height: usize,
}
impl PointMotion for TreeWindow<'_> {
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::LIST
    }
    fn window_rows(&self) -> WindowRows {
        WindowRows {
            point: self.tree.cursor,
            top: self.tree.top as isize,
            start: self.tree.range_start,
            end: self.tree.range_end,
            height: self.height,
        }
    }
    fn set_window_rows(&mut self, rows: WindowRows, _moved: Moved) {
        self.tree.cursor = rows.point;
        self.tree.top = rows.top.max(0) as usize;
    }
    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        &mut self.tree.recenter
    }
}
impl OutlineMotion for TreeWindow<'_> {
    fn outline_levels(&self) -> &dyn OutlineLevels {
        self.entries
    }
    fn entry_at_point(&self) -> Option<usize> {
        (self.tree.cursor < self.entries.entry_count()).then_some(self.tree.cursor)
    }
    fn point_on_entry(&self, _entry: usize) -> bool {
        true
    }
    fn entry_row(&self, entry: usize) -> Option<usize> {
        Some(entry)
    }
    fn entry_range(&self) -> Range<usize> {
        self.tree.range_start..self.tree.range_end
    }
    fn go_to_entry(&mut self, entry: usize) {
        self.point_to_row(entry);
    }
}

/// Apply the shared row motions available while a companion tree has focus.
/// Views keep their own companion state, while this adapter owns the motion
/// semantics for both document and source trees.
pub(super) fn named_tree_motion(tree: &mut TreeWindow<'_>, command: Command) -> bool {
    match command {
        Command::NextItem | Command::LineDown => tree.move_point(1),
        Command::PreviousItem | Command::LineUp => tree.move_point(-1),
        Command::NextSibling => tree.sibling_entry(true),
        Command::PreviousSibling => tree.sibling_entry(false),
        Command::UpHeading => tree.up_entry(),
        Command::Start => tree.point_to_start(),
        Command::End => tree.point_to_end(),
        Command::PageDown => tree.apply_move(Move::Page),
        Command::HalfPageDown => tree.apply_move(Move::HalfPages(1)),
        Command::HalfPageUp => tree.apply_move(Move::HalfPages(-1)),
        Command::Recenter => tree.recenter(),
        _ => return false,
    }
    if command != Command::Recenter {
        tree.tree.recenter.reset();
    }
    true
}

impl TreeEntries for Vec<pere_syntax::outline::Symbol> {
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.get(entry).map(|s| s.line)
    }
    fn styled_row(&self, entry: usize) -> &str {
        &self[entry].label
    }
    fn search_text(&self, entry: usize) -> Cow<'_, str> {
        (&self[entry].qualified).into()
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum SearchAction {
    Cancel,
    Accept,
    Step(isize, bool),
    Endpoint(bool),
    Changed,
    Recenter,
    None,
}
impl TreeSearch {
    /// The same search commands, with the existing query editor selected explicitly.
    #[cfg(test)]
    pub fn key(&mut self, key: KeyEvent, editable: bool) -> SearchAction {
        use super::{
            keymap::typed_char,
            search_ui::{selection_key_direction, selection_key_wrap},
        };
        use crossterm::event::{KeyCode, KeyModifiers};
        if key.code == KeyCode::Esc
            || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
        {
            return SearchAction::Cancel;
        }
        if key.code == KeyCode::Enter {
            return SearchAction::Accept;
        }
        if let Some(last) = super::search_ui::selection_key_endpoint(key) {
            return SearchAction::Endpoint(last);
        }
        if editable && key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
            return SearchAction::Recenter;
        }
        if key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('s' | 'r')) {
            self.direction = if key.code == KeyCode::Char('r') {
                -1
            } else {
                1
            };
            return SearchAction::Step(self.direction, false);
        }
        if let Some(direction) = selection_key_direction(key) {
            return SearchAction::Step(direction, selection_key_wrap(key));
        }
        if editable {
            if super::source_view::edit_query(&mut self.query, &mut self.input_cursor, key)
                == super::source_view::QueryEdit::Changed
            {
                return SearchAction::Changed;
            }
        } else if key.code == KeyCode::Backspace {
            self.query.pop();
            return SearchAction::Changed;
        } else if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
            && let Some(ch) = typed_char(key)
        {
            self.query.push(ch);
            return SearchAction::Changed;
        }
        SearchAction::None
    }
}

#[cfg(test)]
pub(super) mod tests;
