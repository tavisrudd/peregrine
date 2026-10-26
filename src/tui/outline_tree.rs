//! One outline tree controller, over the entries a buffer exposes.
use super::canvas::{Patch, RowCanvas};
use super::current_line::{CurrentLineFrame, CurrentLineOptions};
use super::faces;
use super::motion::{
    MotionOptions, Move, Moved, OutlineLevels, OutlineMotion, PointMotion, RecenterCycle,
    WindowRows,
};
use super::search_ui::{match_patch_with, SearchSelection};
#[cfg(test)]
use super::Canvas;
use super::Orderless;
use std::{
    borrow::Cow,
    ops::Range,
    time::{Duration, Instant},
};

pub(super) trait TreeEntries: OutlineLevels {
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
    fn gutter(&self, _entry: usize) -> TreeGutter {
        TreeGutter::default()
    }
    fn label_end(&self, entry: usize) -> usize {
        crate::render::visible_width(self.styled_row(entry))
    }
    fn search_text(&self, entry: usize) -> Cow<'_, str> {
        ov_text::strip_ansi(self.styled_row(entry)).into()
    }
    /// Whether `matcher` matches the entry's search text. A provider that
    /// composes that text may build it in `scratch`, which the caller reuses
    /// across entries, instead of allocating it for each.
    fn search_matches(&self, entry: usize, matcher: &Orderless, _scratch: &mut String) -> bool {
        matcher.matches(&*self.search_text(entry))
    }
}

/// Optional decoration painted in the existing first tree cell.
#[derive(Clone, Copy, Default)]
pub(crate) struct TreeGutter {
    pub background: Option<[u8; 3]>,
    pub marker: Option<char>,
}

pub(super) fn fold_depth_plan(
    headings: &[(usize, usize)],
    current: &crate::folds::Folds,
    command: super::keymap::Command,
) -> crate::folds::Folds {
    use super::keymap::Command;
    use crate::folds::{DepthText, Folds};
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
    fn fold_key(&self, entry: usize) -> usize;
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
pub(super) fn fold_children(
    outline: &impl OutlineFoldEntries,
    selected: Option<usize>,
    fold: bool,
    in_scope: impl Fn(usize) -> bool,
    mut set: impl FnMut(usize, bool),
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
    mode: &'static crate::mode::MajorMode,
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
    fn label_spans(&self, qualified: bool) -> &[crate::source_outline::LabelSpan];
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
            crate::source_outline::LabelRole::Keyword => faces::OUTLINE_KEYWORD,
            crate::source_outline::LabelRole::Name => faces::OUTLINE_SYMBOL,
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
    text.push_str(super::faces::OUTLINE_FRONT_MATTER.ansi);
    text.push_str(label);
    text.push_str("\x1b[0m");
}

use crate::target_selection::entries_started_by;
pub(super) use crate::target_selection::OutlineExtents;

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

pub(super) struct Companion {
    pub owner: CompanionOwner,
    pub tree: OutlineTree,
    pub search: Option<TreeSearch>,
    pub shown: bool,
    pub origin: Option<super::Mark>,
    pub previewed: Option<usize>,
    pub accepting: bool,
    pub hide_after_accept: bool,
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
        }
    }
    /// A node click explicitly requests a preview, even if focus entry
    /// already selected that row without moving contents.
    pub fn click(
        &mut self,
        screen_row: usize,
        viewport: TreeViewport,
        end: usize,
        now: Instant,
        consume_double: bool,
    ) -> bool {
        let double = self
            .tree
            .click(screen_row, viewport, end, now, consume_double);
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
    pub last_click: Option<(usize, Instant)>,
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
        }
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
    /// Select a visible row; report a second click within the double-click interval.
    pub fn click(
        &mut self,
        screen_row: usize,
        viewport: TreeViewport,
        end: usize,
        now: Instant,
        consume_double: bool,
    ) -> bool {
        let Some(row) = self.row_at(screen_row, viewport, end) else {
            self.last_click = None;
            return false;
        };
        self.cursor = row;
        let double = self.last_click.is_some_and(|(previous, at)| {
            previous == row && now.duration_since(at) <= Duration::from_millis(400)
        });
        self.last_click = if double && consume_double {
            None
        } else {
            Some((row, now))
        };
        double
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
    ) {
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
            .filter(|s| !s.query.is_empty())
            .map(|s| Orderless::new(&s.query));
        let line =
            CurrentLineFrame::always(CurrentLineOptions::TREE, search.is_some()).in_window(active);
        let end = self.range_end.min(entries.entry_count());
        let other_match = entries.match_face().get();
        for row in self.top..(self.top + height).min(end) {
            let y = body_start + row - self.top;
            let text = entries.styled_row(row);
            let painted = canvas.text_mapped(y, 0, text, width);
            let selected = row == self.cursor;
            let gutter = entries.gutter(row);
            let patch = match_patch_with(selected, other_match);
            if let Some(spans) = entries.prepared_matches(row) {
                canvas.patch_chars(y, spans, patch);
            } else if let Some(matcher) = &matcher {
                canvas.patch_chars(y, &matcher.ranges(&ov_text::strip_ansi(text)), patch);
            }
            if selected {
                match selection {
                    TreeSelection::CurrentLine => line.draw(canvas, y, width),
                    TreeSelection::Marker => {
                        canvas.text_mapped(y, 0, "›", width.min(1));
                    }
                    TreeSelection::None => {}
                }
            } else if gutter.marker == Some('!') {
                canvas.text_mapped(y, 0, "!", width.min(1));
            }
            let face = if !focused {
                Some(&faces::OUTLINE_INACTIVE)
            } else if selected && !matches!(selection, TreeSelection::None) {
                Some(&faces::OUTLINE_SELECTED_ACTIVE)
            } else {
                None
            };
            if let Some(face) = face {
                canvas.patch(y, 0, painted, Patch::face(face));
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
    /// Search the tree's row text. Documents wrap at an edge; sources clamp
    /// at an edge and keep their opening point as the search origin.
    pub fn refresh<E: TreeEntries>(
        &mut self,
        entries: &E,
        range: Range<usize>,
        origin: usize,
        clamp: bool,
    ) {
        self.refresh_checked(entries, range, origin, clamp, || Ok(()))
            .expect("interactive tree search cannot be cancelled");
    }

    pub(super) fn refresh_checked<E: TreeEntries>(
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
        Ok(())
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
pub(super) fn named_tree_motion(
    tree: &mut TreeWindow<'_>,
    command: super::keymap::Command,
) -> bool {
    use super::keymap::Command as C;
    match command {
        C::NextItem | C::LineDown => tree.move_point(1),
        C::PreviousItem | C::LineUp => tree.move_point(-1),
        C::NextSibling => tree.sibling_entry(true),
        C::PreviousSibling => tree.sibling_entry(false),
        C::UpHeading => tree.up_entry(),
        C::Start => tree.point_to_start(),
        C::End => tree.point_to_end(),
        C::PageDown => tree.apply_move(Move::Page),
        C::HalfPageDown => tree.apply_move(Move::HalfPages(1)),
        C::HalfPageUp => tree.apply_move(Move::HalfPages(-1)),
        C::Recenter => tree.recenter(),
        _ => return false,
    }
    if command != C::Recenter {
        tree.tree.recenter.reset();
    }
    true
}

impl TreeEntries for Vec<crate::source_outline::Symbol> {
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
    pub fn key(&mut self, key: crossterm::event::KeyEvent, editable: bool) -> SearchAction {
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
        } else if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            if let Some(ch) = typed_char(key) {
                self.query.push(ch);
                return SearchAction::Changed;
            }
        }
        SearchAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::super::{App, ScreenPresenter};
    use super::*;
    use crate::target_selection::containing_entry;
    use std::path::Path;

    #[test]
    fn containing_entry_selects_the_innermost_extent_or_none() {
        // outer 1..=8 { inner 2..=4, deeper 3..=3 } gap 9, last 10..=10.
        let entry = |line, end_line, depth| crate::source_outline::Symbol {
            line,
            end_line,
            depth,
            ..Default::default()
        };
        let outline = vec![
            entry(1, 8, 0),
            entry(2, 4, 1),
            entry(3, 3, 2),
            entry(10, 10, 0),
        ];
        let at = |line| containing_entry(&outline, line);
        assert_eq!(at(1), Some(0));
        assert_eq!(at(2), Some(1));
        assert_eq!(at(3), Some(2));
        assert_eq!(at(4), Some(1));
        // After the inner entry ends, its parent still contains the line.
        assert_eq!(at(5), Some(0));
        assert_eq!(at(8), Some(0));
        // A gap belongs to no entry, and the following one is not chosen.
        assert_eq!(at(9), None);
        assert_eq!(at(10), Some(3));
        assert_eq!(at(11), None);
        assert_eq!(
            containing_entry(&Vec::<crate::source_outline::Symbol>::new(), 1),
            None
        );
    }

    #[test]
    fn child_folds_use_the_supplied_scope_when_point_is_outside_entries() {
        let entry = |line, end_line, depth| crate::source_outline::Symbol {
            line,
            end_line,
            depth,
            ..Default::default()
        };
        let outline = vec![entry(2, 5, 0), entry(3, 4, 1), entry(8, 10, 0)];
        for point in [1, 6, 7, 11] {
            for fold in [false, true] {
                let mut edits = Vec::new();
                assert!(fold_children(
                    &outline,
                    containing_entry(&outline, point),
                    fold,
                    |entry| (0..2).contains(&entry),
                    |key, fold| edits.push((key, fold))
                ));
                assert_eq!(edits, [(0, fold), (1, fold)]);
            }
        }
    }

    #[test]
    fn checked_tree_refresh_stops_before_visiting_later_entries() {
        use std::cell::Cell;
        struct Entries(Cell<usize>);
        impl OutlineLevels for Entries {
            fn entry_count(&self) -> usize {
                100_000
            }
            fn entry_level(&self, _: usize) -> usize {
                0
            }
        }
        impl TreeEntries for Entries {
            fn styled_row(&self, _: usize) -> &str {
                self.0.set(self.0.get() + 1);
                "match"
            }
            fn source_anchor(&self, row: usize) -> Option<usize> {
                Some(row)
            }
        }
        let entries = Entries(Cell::new(0));
        let mut search = TreeSearch {
            query: "match".into(),
            input_cursor: 5,
            matches: Vec::new(),
            selected: 0,
            origin_cursor: 0,
            origin_top: 0,
            direction: 1,
        };
        let mut checks = 0;
        let result = search.refresh_checked(&entries, 0..100_000, 0, false, || {
            checks += 1;
            if checks == 4 {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled".into()));
        assert_eq!(entries.0.get(), 3);
        assert_eq!(search.matches, [0, 1, 2]);
    }

    #[test]
    fn warm_document_tree_redraw_does_not_allocate() {
        for width in [100, 54] {
            for (path, text) in [
                ("tree.org", "* Parent\n** Child\n* Other\n"),
                ("tree.md", "# Parent\n## Child\n# Other\n"),
            ] {
                let mut app = App::new(text, Path::new(path), width, 30);
                app.enter_tree();
                let mut canvas = Canvas::default();
                let mut presenter = ScreenPresenter::default();
                let mut output = Vec::with_capacity(65536);
                let mut sweep = || {
                    for _ in 0..20 {
                        app.tree_window().unwrap().move_point(1);
                        canvas.begin_frame(width, 30);
                        app.draw(&mut canvas).unwrap();
                        output.clear();
                        presenter.present(&mut output, &mut canvas).unwrap();
                    }
                };
                sweep();
                let (_, count) = crate::alloc_count::count_allocations(sweep);
                assert_eq!(count, 0, "warm tree redraw allocated for {path} at {width}");
            }
        }
    }

    #[test]
    fn row_cache_keys_invalidate_only_the_prepared_viewport() {
        let mut rows = TreeRows::default();
        let headings = Some(crate::render::HeadingDisplay::default());
        let mut rendered = 0;
        for (generation, width, theme, headings) in [
            (0, 100, 0, None),
            (0, 100, 0, None),
            (1, 100, 0, None),
            (1, 54, 0, None),
            (1, 54, 1, None),
            (1, 54, 1, headings),
        ] {
            rows.configure(120, generation, width, theme, headings);
            rows.prepare(3..8, |_, text| {
                text.push_str("heading");
                rendered += 1;
            });
            assert!(rows[0].is_empty());
            assert!(rows[100].is_empty());
            assert_eq!(rows[3], "heading");
        }
        assert_eq!(rendered, 25, "the identical configuration reused five rows");
    }

    #[test]
    fn focus_attributes_preserve_colors_and_do_not_allocate() {
        use super::super::{canvas::Rect, current_line::cell_background};
        use ov_render::Face;
        struct Entries;
        impl OutlineLevels for Entries {
            fn entry_count(&self) -> usize {
                2
            }
            fn entry_level(&self, _: usize) -> usize {
                0
            }
        }
        impl TreeEntries for Entries {
            fn styled_row(&self, row: usize) -> &str {
                if row == 0 {
                    "\x1b[38;2;81;175;239mSelected\x1b[0m"
                } else {
                    "Other"
                }
            }
            fn source_anchor(&self, row: usize) -> Option<usize> {
                Some(row)
            }
        }
        for width in [30, 54] {
            let tree = OutlineTree::new(2);
            let mut canvas = Canvas::new(width + 2, 4);
            let viewport = TreeViewport {
                body_start: 0,
                height: 2,
                width,
            };
            let mut selected_fg = None;
            let mut paint = |focused, active| {
                canvas.begin_frame(width + 2, 4);
                tree.draw(
                    &Entries,
                    &mut canvas.region(Rect {
                        x: 1,
                        y: 1,
                        width,
                        height: 2,
                    }),
                    viewport,
                    None,
                    focused,
                    active,
                );
                let selected = canvas.row(1)[1];
                let other = canvas.row(2)[1];
                assert_eq!(selected.attrs & Face::BOLD != 0, focused);
                assert_eq!(selected.attrs & Face::UNDERLINE, 0);
                assert_eq!(selected.attrs & Face::DIM != 0, !focused);
                assert_eq!(other.attrs & Face::DIM != 0, !focused);
                assert_eq!(other.attrs & (Face::BOLD | Face::UNDERLINE), 0);
                // An unselected window's tree dims its selected row as the
                // window's contents dim their current line.
                let line = if active {
                    faces::SELECTED_LINE.bg
                } else {
                    faces::SELECTED_LINE_INACTIVE.bg
                };
                assert_ne!(faces::SELECTED_LINE.bg, faces::SELECTED_LINE_INACTIVE.bg);
                assert_eq!(cell_background(&canvas, 1, 1), line);
                assert_eq!(*selected_fg.get_or_insert(selected.fg), selected.fg);
                assert_eq!(canvas.row(1)[0].attrs, 0, "patch stays inside its pane");
                assert_eq!(canvas.row(1)[width + 1].attrs, 0);
            };
            paint(true, true);
            paint(false, true);
            paint(false, false);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for (focused, active) in [(true, true), (false, true), (false, false)] {
                    paint(focused, active);
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn tree_click_ignores_chrome_and_consumes_a_document_double_click() {
        let mut tree = OutlineTree::new(5);
        let view = TreeViewport {
            body_start: 1,
            height: 3,
            width: 54,
        };
        let now = Instant::now();
        assert!(!tree.click(2, view, 5, now, true));
        assert_eq!(tree.cursor, 1);
        assert!(tree.click(2, view, 5, now + Duration::from_millis(100), true));
        assert!(!tree.click(2, view, 5, now + Duration::from_millis(200), true));
        assert!(!tree.click(4, view, 5, now, true));
        assert_eq!(tree.cursor, 1);
        assert!(tree.last_click.is_none());
    }
}
